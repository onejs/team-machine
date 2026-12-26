//! The Team Machine tree: the shipped defaults, the user's `~/.team-machine/config`
//! and a project's `.team-machine`, each a directory of `define*` files. Bun
//! compiles a tree into one JSON document; the engine reads only that document,
//! recompiling when a file under the tree changes.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::config_engine::SourceStamps;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const COMPILE_TIMEOUT: Duration = Duration::from_secs(60);

/// One compiled tree, exactly as `packages/team-machine/src/compile.ts` writes it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct Document {
    #[serde(skip)]
    pub stamp: String,
    #[serde(skip)]
    pub inputs: Vec<PathBuf>,
    #[serde(skip)]
    pub origin: Vec<PathBuf>,
    #[serde(skip)]
    policy_layer: std::sync::OnceLock<tm_policy::Layer>,
    pub roots: Vec<PathBuf>,
    pub sources: Vec<PathBuf>,
    /// engine settings: fleet.ts `settings`, this machine's overlay, and what the
    /// tree derives (machines, accounts, sizes, model efforts), with the local
    /// `settings.json` merged over it.
    pub engine: Value,
    pub transports: BTreeMap<String, Value>,
    pub runners: BTreeMap<String, Value>,
    pub models: BTreeMap<String, Value>,
    pub permissions: BTreeMap<String, Value>,
    pub agents: BTreeMap<String, Agent>,
    #[serde(default)]
    pub automations: BTreeMap<String, Automation>,
    /// every schedule this tree names; null is one it turns off.
    #[serde(default)]
    schedules: BTreeMap<String, Option<Value>>,
    /// repository definitions left out, by file.
    #[serde(default)]
    pub notices: Vec<(PathBuf, String)>,
    pub plugins: Vec<Plugin>,
    pub hooks: Vec<Value>,
    pub rules: BTreeMap<String, PathBuf>,
    pub policy: serde_json::Map<String, Value>,
    pub scripts: BTreeMap<String, Script>,
    pub channels: BTreeMap<String, Value>,
    pub skills: BTreeMap<String, PathBuf>,
    pub instructions: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Plugin {
    pub timeout: u64,
    pub kinds: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub file: PathBuf,
    pub definition: Value,
}

impl Document {
    pub(crate) fn original(&self, path: &Path) -> PathBuf {
        self.roots
            .iter()
            .zip(&self.origin)
            .find_map(|(staged, origin)| Some(origin.join(path.strip_prefix(staged).ok()?)))
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// Add what a trusted repository runs once for the whole fleet. A name this tree
    /// already defines stays as it is, so a definition can move into a repository
    /// without running twice or stopping in between.
    fn adopt(&mut self, checkout: &Path, repository: &Document) {
        const TAKEN: &str =
            "not used: this name is already defined by your settings or another trusted repository";
        for (id, agent) in &repository.agents {
            if !agent.runs_once() {
                continue;
            }
            let file = repository.original(&agent.file);
            if self.agents.contains_key(id) {
                self.notices.push((file, TAKEN.into()));
                continue;
            }
            let mut agent = Agent {
                file,
                repository: Some(checkout.to_path_buf()),
                ..agent.clone()
            };
            let workspace = &mut agent.definition["workspace"];
            let folder = match workspace["kind"].as_str() {
                Some("project") => Some(checkout.to_path_buf()),
                Some("path") => workspace["path"]
                    .as_str()
                    .map(|path| inside(checkout, path)),
                _ => None,
            };
            if let Some(folder) = folder {
                *workspace = serde_json::json!({ "kind": "path", "path": folder });
            }
            self.agents.insert(id.clone(), agent);
        }
        for (name, hook) in &repository.schedules {
            let Some(hook) = hook else { continue };
            if self.schedules.contains_key(name) {
                let file = checkout.join(format!(".team-machine/schedules/{name}.ts"));
                self.notices.push((file, TAKEN.into()));
                continue;
            }
            let mut hook = hook.clone();
            let folder = inside(checkout, hook["cwd"].as_str().unwrap_or_default());
            hook["cwd"] = folder.to_string_lossy().into();
            self.hooks.push(hook.clone());
            self.schedules.insert(name.clone(), Some(hook));
        }
    }

    pub(crate) fn fleet_file(&self) -> PathBuf {
        self.origin
            .last()
            .map(|root| root.join("fleet.ts"))
            .unwrap_or_default()
    }

    fn fresh_clone(&self) -> Self {
        Self {
            policy_layer: Default::default(),
            ..self.clone()
        }
    }

    fn policy_layer(&self) -> tm_policy::Layer {
        self.policy_layer
            .get_or_init(|| {
                let mut layer = self.policy.clone();
                layer.insert("hooks".into(), Value::Array(self.hooks.clone()));
                tm_policy::Layer::parse(&self.fleet_file(), Value::Object(layer))
            })
            .clone()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Agent {
    pub file: PathBuf,
    pub definition: Value,
    pub instructions: String,
    pub skills: Vec<PathBuf>,
    /// the checkout of the trusted repository that defines it, for one the fleet's tree adopted.
    #[serde(default)]
    pub repository: Option<PathBuf>,
}

impl Agent {
    /// one copy for the whole fleet, so it belongs to the fleet's tree wherever it is defined.
    pub(crate) fn runs_once(&self) -> bool {
        let lifecycle = &self.definition["lifecycle"];
        lifecycle["placement"] == "network" && lifecycle["activation"] != "project-active"
    }
}

/// a path a repository names, from its checkout; `~` and absolute paths stand.
fn inside(checkout: &Path, path: &str) -> PathBuf {
    if path.is_empty() || path == "." {
        checkout.to_path_buf()
    } else if path.starts_with('~') {
        path.into()
    } else {
        checkout.join(path)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Automation {
    title: String,
    description: String,
    model_runs: String,
    enabled: bool,
    source: PathBuf,
    enabled_source: PathBuf,
    every: Option<String>,
    cron: Option<String>,
    machines: Option<Vec<String>>,
    always: bool,
}

pub(crate) fn automations() -> Result<BTreeMap<String, Automation>> {
    let tree = global()?;
    Ok(tree
        .automations
        .iter()
        .map(|(name, spec)| {
            let mut spec = spec.clone();
            let display_path = |file: &Path| {
                if tree
                    .roots
                    .first()
                    .is_some_and(|root| file.starts_with(root))
                {
                    return Path::new("defaults")
                        .join("schedules")
                        .join(format!("{name}.ts"));
                }
                tree.original(file)
            };
            spec.source = display_path(&spec.source);
            spec.enabled_source = display_path(&spec.enabled_source);
            (name.clone(), spec)
        })
        .collect())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ModelListing {
    provider: String,
    label: String,
    enabled: bool,
    #[serde(default)]
    efforts: Vec<ModelEffort>,
    #[serde(default)]
    starts_at: Option<String>,
    #[serde(default)]
    new_chat: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ModelEffort {
    id: String,
    label: String,
    offered: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Setting {
    Enabled { enabled: bool },
    Effort { effort: String, offered: bool },
    Start { starts_at: String },
    NewChat { new_chat: bool },
}

fn set_model(name: &str, change: Setting) -> Result<bool> {
    let _lock = crate::global_context::ContextLock::acquire("git")?;
    let listings = models()?;
    let model = listings.get(name).context("Unknown model.")?;
    let (path, _) = crate::global_context::edit_tree_path(Path::new(
        crate::account_credentials::REGISTRY_SOURCE,
    ))?;
    let mut registry: Value =
        crate::paths::read_json_opt(&path)?.unwrap_or_else(|| serde_json::json!({}));
    let settings = &mut registry["model_settings"];
    let item = &mut settings["models"][name];
    match change {
        Setting::Enabled { enabled } => {
            item["enabled"] = enabled.into();
            if !enabled && model.new_chat {
                settings["start_model"] = listings
                    .iter()
                    .find(|(key, model)| key.as_str() != name && model.enabled)
                    .map(|(key, _)| Value::String(key.clone()))
                    .unwrap_or_default();
            }
        }
        Setting::NewChat { new_chat } => {
            anyhow::ensure!(new_chat && model.enabled, "Choose an offered model.");
            settings["start_model"] = name.into();
        }
        Setting::Start { starts_at } => {
            anyhow::ensure!(
                model.efforts.iter().any(|e| e.id == starts_at && e.offered),
                "Choose an offered effort."
            );
            item["starts_at"] = starts_at.into();
        }
        Setting::Effort { effort, offered } => {
            let index = model
                .efforts
                .iter()
                .position(|e| e.id == effort)
                .context("Unknown effort.")?;
            let visible = |level: &ModelEffort| {
                if level.id == effort {
                    offered
                } else {
                    level.offered
                }
            };
            let (_, nearest) = model
                .efforts
                .iter()
                .enumerate()
                .filter(|(_, level)| visible(level))
                .min_by_key(|(i, _)| i.abs_diff(index))
                .context("Keep at least one effort on.")?;
            if !offered && model.starts_at.as_ref() == Some(&effort) {
                item["starts_at"] = nearest.id.clone().into();
            }
            item["hidden"] = model
                .efforts
                .iter()
                .filter(|e| !visible(e))
                .map(|e| Value::String(e.id.clone()))
                .collect();
        }
    }
    let bytes = serde_json::to_vec_pretty(&registry)?;
    if crate::global_context::manifest_path()?.try_exists()? {
        crate::global_context::publish_registry_change_locked(&[(path, Some(bytes))])?;
    } else {
        crate::paths::atomic_write_private(&path, &bytes)?;
    }
    forget();
    Ok(false)
}

pub(crate) fn models() -> Result<BTreeMap<String, ModelListing>> {
    Ok(global()?
        .models
        .iter()
        .filter_map(|(name, model)| {
            Some((name.clone(), serde_json::from_value(model.clone()).ok()?))
        })
        .collect())
}

pub(crate) fn save_setting(folder: &str, name: &str, change: Setting) -> Result<bool> {
    if folder == "models" {
        return set_model(name, change);
    }
    let Setting::Enabled { enabled } = change else {
        bail!("expected an on/off setting")
    };
    let _lock = crate::global_context::ContextLock::acquire("git")?;
    anyhow::ensure!(
        folder == "schedules" && global()?.automations.contains_key(name),
        "unknown schedule {name}"
    );
    let marker = "// tm schedule enabled: ";
    let relative = PathBuf::from(folder).join(format!("{name}.ts"));
    let (path, publish_required) = crate::global_context::edit_tree_path(&relative)?;
    let previous = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let source = previous.trim_end_matches(['\r', '\n']);
    let last = source.rsplit_once('\n').unwrap_or(("", source));
    let body = if matches!(last.1.strip_prefix(marker), Some("true" | "false")) {
        last.0
    } else {
        source
    };
    let newline = if body.is_empty() { "" } else { "\n" };
    let next = format!("{body}{newline}{marker}{enabled}\n");
    if next != previous {
        crate::paths::atomic_write_private(&path, next.as_bytes())?;
        forget();
    }
    Ok(publish_required)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Script {
    pub file: PathBuf,
    pub definition: Value,
}

/// Values this machine's engine and apps write (accounts added with `tm account`,
/// learned peer labels, the speech dictionary, `tm context set`). Never synced.
pub(crate) fn local_settings_path() -> Result<PathBuf> {
    Ok(crate::paths::home_dir()?.join("settings.json"))
}

pub(crate) fn read_local_settings() -> Result<Value> {
    Ok(crate::paths::read_json_opt(&local_settings_path()?)?
        .unwrap_or_else(|| Value::Object(Default::default())))
}

pub(crate) fn settings_lock() -> Result<tm_machine::session_id::FileLock> {
    tm_machine::session_id::FileLock::acquire(&local_settings_path()?.with_extension("lock"))
}

pub(crate) fn update_local_settings<T>(
    update: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<T>,
) -> Result<T> {
    let path = local_settings_path()?;
    let _lock = settings_lock()?;
    let mut value = read_local_settings()?;
    let object = value
        .as_object_mut()
        .context("settings.json must hold an object")?;
    let result = update(object)?;
    tm_machine::paths::atomic_write_private(&path, &serde_json::to_vec_pretty(&value)?)?;
    forget();
    Ok(result)
}

/// Fold `change` into a stored merge patch over `base`. A removal stays as `null` only for a value
/// the fleet sets; one only this machine had is dropped, since a `null` over nothing is kept as a value.
pub(crate) fn compose(patch: &mut Value, change: Value, base: &Value) {
    match (patch, change) {
        (Value::Object(patch), Value::Object(change)) => {
            for (key, value) in change {
                let under = base.get(&key);
                match (patch.get_mut(&key), value) {
                    (_, Value::Null) if under.is_none() => {
                        patch.remove(&key);
                    }
                    (Some(existing @ Value::Object(_)), value @ Value::Object(_)) => {
                        compose(existing, value, under.unwrap_or(&Value::Null))
                    }
                    (_, value) => {
                        patch.insert(key, value);
                    }
                }
            }
        }
        (patch, change) => *patch = change,
    }
}

/// As in compile.ts, only recorded fleet patches treat nulls inside new objects as removals.
pub(crate) fn merge(base: &mut Value, over: Value, written: bool) {
    if written && over.is_object() && !base.is_object() {
        *base = Value::Object(Default::default());
    }
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                if value.is_null() {
                    base.remove(&key);
                } else {
                    merge(base.entry(key).or_insert(Value::Null), value, written);
                }
            }
        }
        (base, over) => *base = over,
    }
}

pub(crate) fn diff(before: &Value, after: &Value) -> Option<Value> {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => {
            let mut patch = serde_json::Map::new();
            for key in before.keys().filter(|key| !after.contains_key(*key)) {
                patch.insert(key.clone(), Value::Null);
            }
            for (key, value) in after {
                match before.get(key) {
                    Some(previous) => {
                        if let Some(change) = diff(previous, value) {
                            patch.insert(key.clone(), change);
                        }
                    }
                    None => {
                        patch.insert(key.clone(), value.clone());
                    }
                }
            }
            (!patch.is_empty()).then_some(Value::Object(patch))
        }
        (before, after) => (before != after).then(|| after.clone()),
    }
}

pub(crate) fn global() -> Result<Arc<Document>> {
    load_tree(&crate::paths::config_dir()?, None)
}

pub(crate) fn load_tree(
    root: &Path,
    mut sources: Option<&mut SourceStamps>,
) -> Result<Arc<Document>> {
    let fleet = load(
        &[crate::scripts::defaults_dir()?, root.to_path_buf()],
        Kind::Fleet { local: true },
        "",
        sources.as_deref_mut(),
    )?;
    with_repositories(fleet, sources)
}

type Adopted = (String, Instant, Arc<Document>);
static ADOPTED: LazyLock<Mutex<HashMap<Vec<PathBuf>, Adopted>>> = LazyLock::new(Default::default);

/// The fleet's tree with what each trusted repository runs once for the whole fleet,
/// read from the checkouts in `projects.roots`.
fn with_repositories(
    fleet: Arc<Document>,
    mut sources: Option<&mut SourceStamps>,
) -> Result<Arc<Document>> {
    let projects: crate::config_engine::ProjectsSettings = fleet
        .engine
        .get("projects")
        .and_then(|projects| serde_json::from_value(projects.clone()).ok())
        .unwrap_or_default();
    if projects.trusted.is_empty() {
        return Ok(fleet);
    }
    let adopted = || ADOPTED.lock().unwrap_or_else(|error| error.into_inner());
    if sources.is_none()
        && let Some((stamp, checked, document)) = adopted().get(&fleet.origin)
        && *stamp == fleet.stamp
        && checked.elapsed() < FRESH
    {
        return Ok(document.clone());
    }
    let mut merged = None::<Document>;
    for root in &projects.roots {
        let checkout = PathBuf::from(crate::paths::expand_home(&root.to_string_lossy()));
        let bundle = checkout.join(".team-machine");
        if let Some(sources) = sources.as_deref_mut() {
            sources.record(&bundle);
        }
        if !bundle.is_dir()
            || crate::bundle::is_same_dir(&bundle, &crate::paths::home_dir()?)
            || !projects.trusts(&bundle)
        {
            continue;
        }
        let repository = match project(&bundle, Some(&fleet), sources.as_deref_mut()) {
            Ok(document) => document,
            Err(error) => {
                // its agents and schedules keep running from the last tree that compiled.
                tracing::warn!("tree: {}: {error:#}", bundle.display());
                let merged = merged.get_or_insert_with(|| fleet.fresh_clone());
                merged.notices.push((bundle.clone(), format!("{error:#}")));
                match last_staged(&bundle)? {
                    Some(document) => Arc::new(document),
                    None => continue,
                }
            }
        };
        if repository.schedules.is_empty() && !repository.agents.values().any(Agent::runs_once) {
            continue;
        }
        let merged = merged.get_or_insert_with(|| fleet.fresh_clone());
        merged.adopt(&checkout, &repository);
        merged.inputs.extend(repository.inputs.iter().cloned());
        merged.stamp = format!("{}+{}", merged.stamp, repository.stamp);
    }
    let document = merged.map_or_else(|| fleet.clone(), Arc::new);
    adopted().insert(
        fleet.origin.clone(),
        (fleet.stamp.clone(), Instant::now(), document.clone()),
    );
    Ok(document)
}

/// the newest compiled revision of a repository's tree, kept on disk so a restart
/// while its files are broken still finds it.
fn last_staged(bundle: &Path) -> Result<Option<Document>> {
    let roots = vec![bundle.to_path_buf()];
    let stage = stage_path(&roots, Kind::Project, &"0".repeat(20))?;
    let Some(entries) = stage.parent().and_then(|parent| fs::read_dir(parent).ok()) else {
        return Ok(None);
    };
    let newest = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter_map(|path| {
            let modified = fs::metadata(path.join("document.json"))
                .ok()?
                .modified()
                .ok()?;
            Some((modified, path))
        })
        .max();
    Ok(newest.and_then(|(_, path)| {
        let mut document = read_staged(&path)?;
        document.stamp = path.file_name()?.to_string_lossy().into_owned();
        document.origin = roots;
        Some(document)
    }))
}

pub(crate) fn fleet_base() -> Result<Arc<Document>> {
    load(
        &[crate::scripts::defaults_dir()?, crate::paths::config_dir()?],
        Kind::Fleet { local: false },
        "",
        None,
    )
}

/// A project's own tree (`<project>/.team-machine`), compiled alone: a
/// repository adds agents, commands, schedules, events and tool-call guards, never
/// fleet rules or models. Its agents name `fleet`'s models.
pub(crate) fn project(
    root: &Path,
    fleet: Option<&Document>,
    sources: Option<&mut SourceStamps>,
) -> Result<Arc<Document>> {
    let models = fleet
        .iter()
        .flat_map(|fleet| &fleet.models)
        .filter(|(_, model)| model["enabled"] == true)
        .map(|(name, model)| {
            let model = serde_json::json!({ "provider": model["provider"], "id": model["id"] });
            (name.clone(), model)
        })
        .collect::<serde_json::Map<_, _>>();
    load(
        &[root.to_path_buf()],
        Kind::Project,
        &serde_json::to_string(&models)?,
        sources,
    )
}

pub(crate) fn project_root_for(cwd: &Path) -> Option<PathBuf> {
    crate::config_engine::project_config_bundle(cwd)
        .ok()
        .flatten()
}

/// What policy reads for `cwd`: the user's tree, then the repository's. Each
/// layer loads alone: a broken repository file drops only that layer, and a
/// broken fleet edit keeps the last fleet tree that compiled, so guards never
/// lapse while someone fixes a file.
pub(crate) fn policy_layers(cwd: &Path) -> Result<tm_policy::Layers> {
    let fleet = global().or_else(|error| {
        tracing::warn!("tree: {error:#}; guarding with the last tree that compiled");
        last_good(&[crate::scripts::defaults_dir()?, crate::paths::config_dir()?]).ok_or(error)
    })?;
    let mut documents = vec![fleet.clone()];
    let mut broken = None;
    if let Some(root) = project_root_for(cwd) {
        match project(&root, Some(&fleet), None) {
            Ok(document) => documents.push(document),
            Err(error) => {
                tracing::warn!("tree: {}: {error:#}; its guards are off", root.display());
                broken = Some(format!("{} does not load: {error:#}", root.display()));
            }
        }
    }
    let stamp = documents
        .iter()
        .map(|document| document.stamp.as_str())
        .collect::<Vec<_>>()
        .join("+");
    let layers = documents
        .iter()
        .map(|document| document.policy_layer())
        .collect();
    Ok(tm_policy::Layers {
        layers,
        stamp,
        broken,
    })
}

/// The compiled rule file for a decision, from the user's tree or the defaults.
pub(crate) fn rule(name: &str) -> Result<PathBuf> {
    global()?
        .rules
        .get(name)
        .cloned()
        .with_context(|| format!("no rules/{name}.ts in the tree"))
}

pub(crate) fn decide<O: serde::de::DeserializeOwned>(
    name: &str,
    state: &impl Serialize,
    request: &impl Serialize,
    timeout: Duration,
) -> Result<O> {
    let path = rule(name)?;
    let input = serde_json::json!({
        "state": state,
        "request": request,
        "ctx": crate::scripts::script_context(Path::new("/")),
    });
    crate::scripts::run_module_json(&path, input, timeout)
        .with_context(|| format!("rules/{name}.ts"))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Fleet { local: bool },
    Project,
}

type Cached = (String, Arc<Document>, Instant);
type CacheKey = (Vec<PathBuf>, Kind);
type CacheEntry = Arc<Mutex<Option<Cached>>>;
/// how long a loaded tree answers without statting its files again: the daemon reads policy on every session update.
const FRESH: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(15)
};
static CACHE: LazyLock<std::sync::RwLock<HashMap<CacheKey, CacheEntry>>> =
    LazyLock::new(Default::default);
static LAST_GOOD: LazyLock<Mutex<HashMap<Vec<PathBuf>, Arc<Document>>>> =
    LazyLock::new(Default::default);

pub(crate) fn forget() {
    CACHE
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    ADOPTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    crate::config_engine::forget_project_bundle_cache();
}

fn last_good(roots: &[PathBuf]) -> Option<Arc<Document>> {
    LAST_GOOD
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(roots)
        .cloned()
}

fn load(
    roots: &[PathBuf],
    kind: Kind,
    models: &str,
    sources: Option<&mut SourceStamps>,
) -> Result<Arc<Document>> {
    #[cfg(test)]
    if matches!(kind, Kind::Fleet { .. }) {
        let package = crate::scripts::package_dir()?;
        for root in roots.iter().filter(|root| !root.starts_with(&package)) {
            crate::test_env::tree_fixture::convert_if_legacy(root);
        }
    }
    let key = (roots.to_vec(), kind);
    let existing = CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();
    let entry = existing.unwrap_or_else(|| {
        CACHE
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .clone()
    });
    let mut cached = entry.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, document, checked)) = cached.as_ref()
        && sources.is_none()
        && checked.elapsed() < FRESH
    {
        return Ok(document.clone());
    }
    let package = crate::scripts::package_dir()?;
    let machine = crate::machine::Machine::load_or_init()?;
    let settings = match kind {
        Kind::Fleet { local: true } => Some(local_settings_path()?),
        _ => None,
    };
    let inputs = Inputs::collect(roots, &package, sources);
    // a machine overlay is chosen by label, so a relabel recompiles
    let identity = format!("{}\0{}", machine.id(), machine.label());
    let stamp = inputs.fingerprint(settings.as_deref(), &package, &identity, models, kind);
    let watched = inputs.watched();
    if let Some((previous, document, checked)) = cached.as_mut()
        && *previous == stamp
        && document.inputs == watched
    {
        *checked = Instant::now();
        return Ok(document.clone());
    }
    let stage = stage_path(roots, kind, &stamp)?;
    // processes sharing the cache compile the same stamp into the same folder,
    // and a second stager deletes the first one's published copy mid-compile
    let _staging = crate::session_id::FileLock::acquire(&stage.with_extension("lock"))?;
    let mut document = match read_staged(&stage) {
        Some(document) => document,
        None => {
            let staged_roots = inputs.stage(&stage, &package)?;
            if kind == Kind::Project {
                fs::write(stage.join("fleet-models.json"), models)?;
            }
            let mut document = compile(&staged_roots, &stage, machine.id(), machine.label(), kind)?;
            if let Some(settings) = &settings
                && settings.exists()
            {
                let bytes = fs::read(settings)?;
                let local: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", settings.display()))?;
                merge(&mut document.engine, local, false);
            }
            tm_machine::paths::atomic_write_private(
                &stage.join("document.json"),
                &serde_json::to_vec(&document)?,
            )?;
            prune_stages(&stage);
            document
        }
    };
    document.stamp = stamp.clone();
    document.inputs = watched;
    document.origin = roots.to_vec();
    let document = Arc::new(document);
    if matches!(kind, Kind::Fleet { local: true }) {
        LAST_GOOD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(roots.to_vec(), document.clone());
    }
    *cached = Some((stamp, document.clone(), Instant::now()));
    Ok(document)
}

struct Inputs {
    roots: Vec<PathBuf>,
    files: Vec<(usize, PathBuf, fs::Metadata)>,
    dirs: Vec<PathBuf>,
}

impl Inputs {
    fn collect(roots: &[PathBuf], package: &Path, mut sources: Option<&mut SourceStamps>) -> Self {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            let shipped = root.starts_with(package);
            let mut pending = vec![root.clone()];
            while let Some(directory) = pending.pop() {
                // a deploy can replace inputs while bun compiles. keep the observations
                // that selected the staged tree even when compilation fails.
                if let Some(watch) = sources.as_deref_mut() {
                    watch.record_dir(&directory);
                }
                dirs.push(directory.clone());
                let Ok(entries) = fs::read_dir(&directory) else {
                    continue;
                };
                let mut entries = entries.filter_map(|entry| entry.ok()).collect::<Vec<_>>();
                entries.sort_by_key(|entry| entry.file_name());
                for entry in entries {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with('.') || name == "node_modules" {
                        continue;
                    }
                    let path = entry.path();
                    match fs::metadata(&path) {
                        Ok(meta) if meta.is_dir() => pending.push(path),
                        Ok(metadata)
                            if !shipped
                                && TREE_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) =>
                        {
                            if let Some(watch) = sources.as_deref_mut() {
                                watch.record_file(&path, &metadata);
                            }
                            files.push((index, path, metadata))
                        }
                        _ => {}
                    }
                }
            }
        }
        Self {
            roots: roots.to_vec(),
            files,
            dirs,
        }
    }

    fn fingerprint(
        &self,
        settings: Option<&Path>,
        package: &Path,
        machine: &str,
        models: &str,
        kind: Kind,
    ) -> String {
        let mut ctx = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        ctx.update(package.as_os_str().as_encoded_bytes());
        ctx.update(machine.as_bytes());
        ctx.update(models.as_bytes());
        ctx.update(format!("{kind:?}").as_bytes());
        for root in &self.roots {
            ctx.update(root.as_os_str().as_encoded_bytes());
        }
        let mut stamp = |path: &Path, metadata: Option<&fs::Metadata>| {
            ctx.update(path.as_os_str().as_encoded_bytes());
            if let Some(meta) = metadata {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |time| time.as_nanos());
                ctx.update(&modified.to_le_bytes());
                ctx.update(&meta.len().to_le_bytes());
            }
        };
        for (_, path, metadata) in &self.files {
            stamp(path, Some(metadata));
        }
        if let Some(settings) = settings {
            stamp(settings, fs::metadata(settings).ok().as_ref());
        }
        crate::crypto::hex(ctx.finish().as_ref())
    }

    /// Copy the tree into `stage`, beside a link to the shipped package, and
    /// return the staged roots. The shipped defaults are read in place.
    fn stage(&self, stage: &Path, package: &Path) -> Result<Vec<PathBuf>> {
        let staging = stage.with_extension(format!("{}.tmp", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("node_modules"))?;
        std::os::unix::fs::symlink(package, staging.join("node_modules").join("team-machine"))?;
        let mut roots = Vec::new();
        for (index, root) in self.roots.iter().enumerate() {
            if root.starts_with(package) {
                roots.push(root.clone());
                continue;
            }
            let staged = stage.join(format!("root{index}"));
            fs::create_dir_all(staging.join(format!("root{index}")))?;
            roots.push(staged);
        }
        for (index, file, _) in &self.files {
            let relative = file.strip_prefix(&self.roots[*index])?;
            let target = staging.join(format!("root{index}")).join(relative);
            fs::create_dir_all(target.parent().context("staged file folder")?)?;
            fs::copy(file, &target).with_context(|| format!("stage {}", file.display()))?;
        }
        let _ = fs::remove_dir_all(stage);
        fs::rename(&staging, stage).with_context(|| format!("publish {}", stage.display()))?;
        Ok(roots)
    }

    fn watched(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|(_, path, _)| path.clone())
            .chain(self.dirs.iter().cloned())
            .collect()
    }
}

const TREE_EXTENSIONS: &[&str] = &[
    ".ts", ".js", ".mjs", ".md", ".yaml", ".yml", ".json", ".sh", ".pl", ".toml", ".txt",
];

fn stage_path(roots: &[PathBuf], kind: Kind, stamp: &str) -> Result<PathBuf> {
    let joined = roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\0");
    let key = crate::crypto::sha256_hex(format!("{joined}\0{kind:?}").as_bytes());
    // a fleet tree keeps its revisions beside it, in a folder nothing reads as
    // tree; a repository's go to the state dir so its checkout stays clean.
    let parent = match (kind, roots.last()) {
        (Kind::Fleet { .. }, Some(root)) => root.join(REVISIONS),
        _ => crate::paths::home_dir()?.join("cache").join("tree"),
    };
    Ok(parent.join(&key[..20]).join(&stamp[..20]))
}

pub(crate) const REVISIONS: &str = ".revisions";

fn read_staged(stage: &Path) -> Option<Document> {
    serde_json::from_slice(&fs::read(stage.join("document.json")).ok()?).ok()
}

/// keep the three newest revisions of a tree; a running module may still read an older one.
fn prune_stages(current: &Path) {
    let Some(parent) = current.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut stages = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path() != current && entry.path().join("document.json").exists())
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect::<Vec<_>>();
    stages.sort();
    let excess = stages.len().saturating_sub(2);
    for (_, path) in stages.into_iter().take(excess) {
        let _ = fs::remove_dir_all(&path);
        let _ = fs::remove_file(path.with_extension("lock"));
    }
}

fn compile(
    roots: &[PathBuf],
    stage: &Path,
    machine: &str,
    label: &str,
    kind: Kind,
) -> Result<Document> {
    let package = stage.join("node_modules").join("team-machine");
    let bun = crate::commands::cloud_writer::bun_program();
    let mut command = std::process::Command::new(&bun);
    command
        .arg("--no-env-file")
        .arg(package.join("src").join("compile.ts"))
        .args(["--machine", machine, "--label", label]);
    if kind == Kind::Project {
        command
            .args(["--project", "--models"])
            .arg(stage.join("fleet-models.json"));
    }
    // a tree runs with nothing the caller holds: no tokens, no inherited environment
    command
        .args(roots)
        .current_dir(stage)
        .env_clear()
        .env(
            "PATH",
            crate::process_env::prepend_mise_shims(std::env::var_os("PATH")).unwrap_or_default(),
        )
        .env("HOME", std::env::var_os("HOME").unwrap_or_default());
    let captured = crate::session_resources::run_captured_with_kill_deadline(
        &mut command,
        &[],
        COMPILE_TIMEOUT,
    )
    .with_context(|| {
        format!(
            "could not start {} to load the Team Machine tree",
            bun.display()
        )
    })?;
    if captured.timed_out {
        bail!(
            "compiling the tree took over {}s",
            COMPILE_TIMEOUT.as_secs()
        );
    }
    let output = captured.output;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    serde_json::from_slice(&output.stdout).context("read the compiled tree")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_load_inserts_into_rwlock_cache_without_deadlocking() {
        let dir = tempfile::tempdir().unwrap();
        forget();
        let first = project(dir.path(), None, None).expect("cold tree load succeeds");
        let second = project(dir.path(), None, None).expect("warm tree load succeeds");
        assert_eq!(first.roots, second.roots);
        assert_eq!(first.stamp, second.stamp);
    }

    #[test]
    fn a_trusted_repository_adds_what_runs_once_for_the_fleet() {
        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let write = |path: PathBuf, body: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("import {{ defineAgent, defineSchedule }} from 'team-machine'\nexport default {body}\n")).unwrap();
        };
        let checkout = home.join("repo");
        let tree = checkout.join(".team-machine");
        write(
            tree.join("agents/brain.ts"),
            "defineAgent({ model: 'sol', scope: 'network' })",
        );
        write(
            tree.join("agents/taken.ts"),
            "defineAgent({ model: 'sol', scope: 'network' })",
        );
        write(
            tree.join("agents/greedy.ts"),
            "defineAgent({ model: 'sol', scope: 'network', permissions: 'admin' })",
        );
        write(
            tree.join("agents/helper.ts"),
            "defineAgent({ model: 'sol' })",
        );
        write(
            tree.join("schedules/nightly.ts"),
            "defineSchedule({ every: '1h', cwd: 'ops', command: ['true'] })",
        );
        write(
            tree.join("schedules/kept.ts"),
            "defineSchedule({ every: '1h', command: ['true'] })",
        );
        write(
            home.join("config/agents/taken.ts"),
            "defineAgent({ model: 'sol', label: 'Fleet', scope: 'network' })",
        );
        write(
            home.join("config/schedules/kept.ts"),
            "defineSchedule({ every: '2h', command: ['true'] })",
        );
        crate::config_engine::trust_repository_for_tests(&checkout);
        let snapshot = |cwd: &Path| {
            forget();
            crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
            crate::config_engine::runtime_snapshot(cwd).unwrap()
        };
        assert!(
            snapshot(&home).resolve_agent("brain").is_none(),
            "only listed checkouts are read"
        );
        update_local_settings(|settings| {
            settings["projects"]["roots"] = serde_json::json!([checkout]);
            Ok(())
        })
        .unwrap();

        // the same single agent from anywhere, the repository's own folder included.
        let anywhere: &Path = &home;
        for cwd in [anywhere, checkout.as_path()] {
            let snapshot = snapshot(cwd);
            let brain = snapshot.resolve_agent("brain").unwrap();
            assert_eq!(brain.qualified_id, "global:brain");
            assert_eq!(
                brain.value.definition.workspace.path.as_deref(),
                Some(checkout.as_path())
            );
            assert_eq!(
                snapshot
                    .resolve_agent("taken")
                    .unwrap()
                    .value
                    .definition
                    .presentation
                    .label,
                "Fleet"
            );
            assert!(snapshot.ensure_agent_usable("brain").is_ok());
            assert!(
                snapshot.ensure_agent_usable("greedy").is_err(),
                "a repository cannot grant itself admin"
            );
            assert_eq!(snapshot.resolve_agent("helper").is_some(), cwd == checkout);
            let schedule = |id: &str| {
                let hooks = snapshot
                    .hooks
                    .iter()
                    .filter(|hook| hook.id == id)
                    .collect::<Vec<_>>();
                assert_eq!(hooks.len(), 1, "{id} runs once");
                crate::hooks::runner::options(&hooks[0].value)
                    .unwrap()
                    .clone()
            };
            assert_eq!(
                schedule("nightly").cwd.as_deref(),
                checkout.join("ops").to_str()
            );
            assert_eq!(schedule("kept").every.unwrap().0, Duration::from_secs(7200));
        }

        // a broken edit keeps the agent; the last tree that compiled is on disk.
        fs::write(tree.join("agents/helper.ts"), "export default nonsense(").unwrap();
        assert!(snapshot(&home).resolve_agent("brain").is_some());
    }

    #[test]
    fn removing_a_setting_leaves_a_null_only_over_the_fleets_value() {
        let base = serde_json::json!({ "accounts": { "shared": {} } });
        let mut patch = serde_json::json!({ "names": { "mc-a": "Kitchen", "mc-b": "Desk" } });
        let change =
            serde_json::json!({ "accounts": { "shared": null }, "names": { "mc-a": null } });
        compose(&mut patch, change, &base);
        assert_eq!(
            patch,
            serde_json::json!({ "accounts": { "shared": null }, "names": { "mc-b": "Desk" } })
        );
    }
}
