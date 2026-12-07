//! The Team Machine tree: the shipped defaults, the user's `~/.team-machine/config`
//! and a project's `.team-machine`, each a directory of `define*` files. Bun
//! compiles a tree into one JSON document; the engine reads only that document,
//! recompiling when a file under the tree changes.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const COMPILE_TIMEOUT: Duration = Duration::from_secs(60);

/// One compiled tree, exactly as `packages/team-machine/src/compile.ts` writes it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(crate) struct Document {
    /// changes whenever a file the document came from does
    #[serde(skip)]
    pub stamp: String,
    /// the original files and folders this revision was built from
    #[serde(skip)]
    pub inputs: Vec<PathBuf>,
    /// the original roots, in the order of `roots` (which are their staged copies)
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
    pub hooks: Vec<Value>,
    pub rules: BTreeMap<String, PathBuf>,
    pub policy: serde_json::Map<String, Value>,
    pub scripts: BTreeMap<String, Script>,
    pub channels: BTreeMap<String, Value>,
    pub skills: BTreeMap<String, PathBuf>,
    pub instructions: Option<PathBuf>,
}

impl Document {
    /// the file a person edits for a staged `path`
    pub(crate) fn original(&self, path: &Path) -> PathBuf {
        self.roots
            .iter()
            .zip(&self.origin)
            .find_map(|(staged, origin)| Some(origin.join(path.strip_prefix(staged).ok()?)))
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// the user's `fleet.ts` (or the shipped one when the tree has none)
    pub(crate) fn fleet_file(&self) -> PathBuf {
        self.origin
            .last()
            .map(|root| root.join("fleet.ts"))
            .unwrap_or_default()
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

/// what Settings lists for a model: shipped or the user's own, and whether it is on
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ModelListing {
    provider: String,
    label: String,
    enabled: bool,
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

/// A tree entry Settings turns on and off: a shipped schedule or any model.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Toggle {
    Schedule,
    Model,
}

impl Toggle {
    pub(crate) fn parse(folder: &str) -> Option<Self> {
        match folder {
            "schedules" => Some(Self::Schedule),
            "models" => Some(Self::Model),
            _ => None,
        }
    }
}

/// Writes `// tm <kind> enabled: <bool>` as the last line of the entry's tree file,
/// creating an override file when the entry is shipped. Returns whether the
/// change still needs a context publish.
pub(crate) fn set_enabled(toggle: Toggle, name: &str, enabled: bool) -> Result<bool> {
    let _lock = crate::global_context::ContextLock::acquire("git")?;
    let tree = global()?;
    let (folder, marker, known) = match toggle {
        Toggle::Schedule => (
            "schedules",
            "// tm schedule enabled: ",
            tree.automations.contains_key(name),
        ),
        Toggle::Model => (
            "models",
            "// tm model enabled: ",
            tree.models.contains_key(name),
        ),
    };
    anyhow::ensure!(known, "unknown {} {name}", folder.trim_end_matches('s'));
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
    let path = local_settings_path()?;
    match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Value::Object(Default::default()))
        }
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// The one lock every writer of `settings.json` holds.
pub(crate) fn settings_lock() -> Result<tm_machine::session_id::FileLock> {
    tm_machine::session_id::FileLock::acquire(&local_settings_path()?.with_extension("lock"))
}

/// Apply `update` to this machine's settings and write them back atomically.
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

/// Fold `change` into a stored merge patch, keeping its removals as `null` so
/// a value the fleet sets stays removed on this machine.
pub(crate) fn compose(patch: &mut Value, change: Value) {
    match (patch, change) {
        (Value::Object(patch), Value::Object(change)) => {
            for (key, value) in change {
                match (patch.get_mut(&key), value) {
                    (Some(existing @ Value::Object(_)), value @ Value::Object(_)) => {
                        compose(existing, value)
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

/// a JSON merge patch (RFC 7386): objects merge key by key, `null` removes a
/// key, and anything else, arrays included, replaces.
pub(crate) fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                if value.is_null() {
                    base.remove(&key);
                } else {
                    merge(base.entry(key).or_insert(Value::Null), value);
                }
            }
        }
        (base, over) => *base = over,
    }
}

/// The merge patch that turns `before` into `after`.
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

/// The user's tree, merged over the shipped defaults and this machine's settings.
pub(crate) fn global() -> Result<Arc<Document>> {
    load_tree(&crate::paths::config_dir()?, FRESH)
}

/// The tree at `root` merged over the shipped defaults and this machine's settings.
pub(crate) fn load_tree(root: &Path, max_age: Duration) -> Result<Arc<Document>> {
    load(
        &[
            crate::scripts::defaults_dir()?,
            crate::home_layout::readable_tree(root)?,
        ],
        Kind::Fleet { local: true },
        max_age,
    )
}

/// Compile the tree at `root` without touching any cache and validate it as
/// the engine would, to prove it loads.
pub(crate) fn check_tree(root: &Path) -> Result<()> {
    let roots = [crate::scripts::defaults_dir()?, root.to_path_buf()];
    let package = crate::scripts::package_dir()?;
    let machine = crate::machine::Machine::load_or_init()?;
    fs::create_dir_all(root.join(REVISIONS))?;
    let stage = tempfile::Builder::new()
        .prefix("check-")
        .tempdir_in(root.join(REVISIONS))?;
    let target = stage.path().join("stage");
    let staged = Inputs::collect(&roots, &package).stage(&target, &package)?;
    let mut document = compile(
        &staged,
        &target,
        machine.id(),
        machine.label(),
        Kind::Fleet { local: false },
    )?;
    document.origin = roots.to_vec();
    crate::config_engine::validate_tree(root, &document)
}

/// The fleet tree without this machine's `settings.json`: the base a local
/// change is diffed against.
pub(crate) fn fleet_base() -> Result<Arc<Document>> {
    load(
        &[crate::scripts::defaults_dir()?, crate::paths::config_dir()?],
        Kind::Fleet { local: false },
        FRESH,
    )
}

/// A project's own tree (`<project>/.team-machine`), compiled alone: a
/// repository adds agents, commands, events and tool-call guards, never fleet
/// rules, models or schedules.
pub(crate) fn project(root: &Path, max_age: Duration) -> Result<Arc<Document>> {
    load(&[root.to_path_buf()], Kind::Project, max_age)
}

/// The repository tree governing `cwd`, found as the engine finds project config.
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
    let mut documents = vec![fleet];
    let mut broken = None;
    if let Some(root) = project_root_for(cwd) {
        match project(&root, FRESH) {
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

/// Ask the tree's `rules/<name>.ts` for a decision.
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
/// how long a loaded tree answers without statting its files again. the daemon
/// reads policy for every session update, and each read walked the whole tree.
const FRESH: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(1)
};
static CACHE: LazyLock<Mutex<HashMap<CacheKey, CacheEntry>>> = LazyLock::new(Default::default);
static LAST_GOOD: LazyLock<Mutex<HashMap<Vec<PathBuf>, Arc<Document>>>> =
    LazyLock::new(Default::default);

/// Drop every in-process compiled tree, so the next read stats the files again.
pub(crate) fn forget() {
    CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

fn last_good(roots: &[PathBuf]) -> Option<Arc<Document>> {
    LAST_GOOD
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(roots)
        .cloned()
}

/// every file and folder of the tree at `root`: what a load that failed
/// watches, so repairing any of them retries it
pub(crate) fn inputs(root: &Path) -> Vec<PathBuf> {
    crate::scripts::package_dir()
        .map(|package| Inputs::collect(&[root.to_path_buf()], &package).watched())
        .unwrap_or_default()
}

fn load(roots: &[PathBuf], kind: Kind, max_age: Duration) -> Result<Arc<Document>> {
    let entry = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry((roots.to_vec(), kind))
        .or_default()
        .clone();
    let mut cached = entry.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, document, checked)) = cached.as_ref()
        && checked.elapsed() < max_age
    {
        return Ok(document.clone());
    }
    let package = crate::scripts::package_dir()?;
    let machine = crate::machine::Machine::load_or_init()?;
    let settings = match kind {
        Kind::Fleet { local: true } => Some(local_settings_path()?),
        _ => None,
    };
    let inputs = Inputs::collect(roots, &package);
    // a machine overlay is chosen by label, so a relabel recompiles
    let identity = format!("{}\0{}", machine.id(), machine.label());
    let stamp = inputs.fingerprint(settings.as_deref(), &package, &identity, kind);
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
            let mut document = compile(&staged_roots, &stage, machine.id(), machine.label(), kind)?;
            if let Some(settings) = &settings
                && settings.exists()
            {
                let bytes = fs::read(settings)?;
                let local: Value = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", settings.display()))?;
                merge(&mut document.engine, local);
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

/// Every file and folder a tree is built from: the compile reads a copy of
/// exactly these, and a change to any of them is a new revision.
struct Inputs {
    roots: Vec<PathBuf>,
    files: Vec<(usize, PathBuf, fs::Metadata)>,
    dirs: Vec<PathBuf>,
}

impl Inputs {
    fn collect(roots: &[PathBuf], package: &Path) -> Self {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            let shipped = root.starts_with(package);
            let mut pending = vec![root.clone()];
            while let Some(directory) = pending.pop() {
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
        kind: Kind,
    ) -> String {
        let mut ctx = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        ctx.update(package.as_os_str().as_encoded_bytes());
        ctx.update(machine.as_bytes());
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

    /// what the engine watches to notice a new revision
    fn watched(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|(_, path, _)| path.clone())
            .chain(self.dirs.iter().cloned())
            .collect()
    }
}

/// what a tree may hold besides folders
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

/// where a fleet tree's compiled revisions live, inside the tree's own folder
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
        command.arg("--project");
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
            "could not start Bun ({}) to load the Team Machine tree. Install Bun from https://bun.com/docs/installation",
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
