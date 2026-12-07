//! The shipped `team-machine` package (its define* API, the provider adapters
//! and the default tree) and the invocation of TypeScript modules. Every module
//! runs through the shared Bun workflow runner (`commands/workflow.rs`) with
//! typed JSON in and out.

pub(crate) mod standing;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::commands::workflow::{self, ScriptRunOptions};
use crate::hooks::HookEnvelope;
use crate::hooks::runner::{Decision, Message, Reply};
use crate::windows::BackgroundWindow;

const DEFAULT_TREE: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/default_tree.rs"));

#[derive(Debug, Clone)]
pub(crate) struct ResolvedScript {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScriptContext {
    pub login_home: String,
    pub home: String,
    pub owner_home: String,
    pub state_dir: String,
    pub cwd: String,
    pub platform: &'static str,
    pub arch: &'static str,
    pub use_keychain: bool,
    pub machine: MachineRef,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct MachineRef {
    pub id: String,
    pub label: String,
}

pub(crate) fn script_context(cwd: &Path) -> ScriptContext {
    let login_home = crate::paths::login_home_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| std::env::var("HOME").unwrap_or_else(|_| "/".to_string()));
    let home = std::env::var("HOME").unwrap_or_else(|_| login_home.clone());
    let owner_home = crate::paths::owner_home()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| home.clone());
    let state_dir = crate::paths::home_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| format!("{home}/.team-machine"));
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    let use_keychain = cfg!(all(target_os = "macos", not(test)));
    let machine = crate::machine::Machine::load_or_init()
        .map(|machine| MachineRef {
            id: machine.id().to_string(),
            label: machine.label().to_string(),
        })
        .unwrap_or_default();
    ScriptContext {
        login_home,
        home,
        owner_home,
        state_dir,
        cwd: cwd.to_string_lossy().into_owned(),
        platform,
        arch,
        use_keychain,
        machine,
    }
}

fn validate_harness_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || !trimmed.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        bail!("invalid harness script name `{name}`");
    }
    Ok(trimmed.to_owned())
}

/// Resolve a per-harness script strictly across trusted scopes:
/// 1. `<global_config_dir>/scripts/harness/<name>.ts`
/// 2. shipped default `config/scripts/harness/<name>.ts`
///
/// Never consults a project checkout.
/// The provider adapter for a harness, shipped in the package's `providers/`.
pub(crate) fn resolve_harness(name: &str) -> Result<Option<ResolvedScript>> {
    let name = validate_harness_name(name)?;
    let rel = format!("node_modules/team-machine/providers/{name}.ts");
    let Ok(index) = DEFAULT_TREE.binary_search_by_key(&rel.as_str(), |(path, _)| *path) else {
        return Ok(None);
    };
    Ok(Some(ResolvedScript {
        path: materialize()?.join(&rel),
        sha256: crate::crypto::sha256_hex(DEFAULT_TREE[index].1.as_bytes()),
    }))
}

pub(crate) fn has_account_harness(name: &str) -> bool {
    let Ok(name) = validate_harness_name(name) else {
        return false;
    };
    matches!(
        crate::accounts::AccountProvider::named(&name).adapter(),
        crate::accounts::AccountAdapter::Agy
            | crate::accounts::AccountAdapter::Claude
            | crate::accounts::AccountAdapter::Codex
            | crate::accounts::AccountAdapter::Grok
            | crate::accounts::AccountAdapter::Muse
            | crate::accounts::AccountAdapter::Opencode
    )
}

fn resolve_account_harness(name: &str) -> Result<Option<ResolvedScript>> {
    if !has_account_harness(name) {
        return Ok(None);
    }
    resolve_harness(name)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessVersionResult {
    pub installed: bool,
    pub version: Option<String>,
    #[allow(dead_code)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(crate) enum HarnessLoginResult {
    Command {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, rename = "envRemove")]
        env_remove: Vec<String>,
        cwd: Option<String>,
    },
    Done {
        #[allow(dead_code)]
        done: bool,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessCredentialBlob {
    pub path: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HarnessCredentialsAction {
    Describe,
    Read,
    Validate,
    CheckRestore,
    AfterRestore,
    CleanupKeychain,
}

#[derive(Debug, Default)]
pub(crate) struct HarnessCredentialsRequest<'a> {
    pub action: Option<HarnessCredentialsAction>,
    pub account: Option<&'a str>,
    pub home: Option<&'a Path>,
    pub file: Option<&'a str>,
    pub content_base64: Option<&'a str>,
    pub primary_file: Option<&'a str>,
    pub force: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessCredentialsResult {
    pub profile_home: Option<String>,
    #[serde(default)]
    pub primary_files: Vec<String>,
    #[serde(default)]
    pub companion_files: Vec<String>,
    pub primary: Option<HarnessCredentialBlob>,
    #[serde(default)]
    pub companions: Vec<HarnessCredentialBlob>,
    pub valid: Option<bool>,
    pub error: Option<String>,
    pub skip_reason: Option<String>,
    pub conflict: Option<String>,
    #[serde(default)]
    pub has_keychain_item: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessAccountIdentity {
    pub email: Option<String>,
    pub account_id: Option<String>,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessSignedInResult {
    pub signed_in: Option<bool>,
    pub reason: Option<String>,
    pub identity: Option<HarnessAccountIdentity>,
    #[serde(default)]
    pub cache_files: Vec<String>,
    #[serde(default)]
    pub keychain_checked: bool,
}

/// One account's measured usage from `harness/<name>.ts` `usage`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct HarnessUsageResult {
    pub status: crate::accounts::AccountStatus,
    pub available_primary_percent: Option<f64>,
    pub available_secondary_percent: Option<f64>,
    #[serde(default)]
    pub available_model_week_percent: BTreeMap<String, f64>,
    pub credits_balance: Option<f64>,
    pub available_usage_resets: Option<u64>,
    pub subscription_usage_allowed: Option<bool>,
    pub primary_reset_at_ms: Option<u64>,
    pub secondary_reset_at_ms: Option<u64>,
    pub secondary_window_ms: Option<u64>,
    pub reset_at_ms: Option<u64>,
    pub last_error: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HarnessPreparePurpose {
    Launch,

    #[allow(dead_code)]
    Refresh,
    Env,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HarnessPrepareHomeResult {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_remove: Vec<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub signed_in: Option<bool>,
    pub blocker: Option<String>,
    #[serde(default)]
    pub cache_files: Vec<String>,
    #[serde(default)]
    pub keychain_checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HarnessCacheKey {
    harness: String,
    export_name: &'static str,
    home: String,
    cwd: String,
    purpose: String,
    login_home: String,
    proc_home: String,
    owner_home: String,
    state_dir: String,
    use_keychain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified_nanos: u128,
    ino: u64,
}

struct CachedHarnessValue {
    script_sha256: String,
    files: Vec<(PathBuf, Option<FileStamp>)>,
    keychain_checked: bool,
    cached_at: Instant,
    value: serde_json::Value,
}

const KEYCHAIN_CACHE_TTL: Duration = Duration::from_secs(5);
const HARNESS_SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);

static HARNESS_CACHE: LazyLock<Mutex<HashMap<HarnessCacheKey, CachedHarnessValue>>> =
    LazyLock::new(Default::default);

#[cfg(test)]
static HARNESS_INVOCATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn harness_invocations_count() -> u64 {
    HARNESS_INVOCATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

fn stat_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    Some(FileStamp {
        len: meta.len(),
        modified_nanos,
        ino,
    })
}

fn snapshot_cache_files(
    home: Option<&Path>,
    cache_files: &[String],
) -> Option<Vec<(PathBuf, Option<FileStamp>)>> {
    let mut out = Vec::with_capacity(cache_files.len());
    for entry in cache_files {
        let p = Path::new(entry);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            // never resolve a relative default-home path against process cwd.
            home?.join(p)
        };
        let stamp = stat_file_stamp(&full);
        out.push((full, stamp));
    }
    Some(out)
}

fn cache_entry_valid(entry: &CachedHarnessValue, script_sha256: &str) -> bool {
    if entry.script_sha256 != script_sha256 {
        return false;
    }
    if entry.keychain_checked && entry.cached_at.elapsed() > KEYCHAIN_CACHE_TTL {
        return false;
    }
    entry
        .files
        .iter()
        .all(|(path, expected)| stat_file_stamp(path) == *expected)
}

fn invalidate_harness_cache(harness: &str, home: Option<&Path>) {
    let home_str = home
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Ok(mut cache) = HARNESS_CACHE.lock() {
        cache.retain(|key, _| !(key.harness == harness && key.home == home_str));
    }
}

fn run_harness_raw(
    resolved: &ResolvedScript,
    export_name: &str,
    input: serde_json::Value,
    cwd: &Path,
    timeout: Duration,
) -> Result<serde_json::Value> {
    #[cfg(test)]
    HARNESS_INVOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let empty_env = BTreeMap::new();
    let output = workflow::run_bun_module(
        &resolved.path,
        Some(export_name),
        input,
        &ScriptRunOptions {
            cwd,
            timeout,
            env: &empty_env,
            background: false,
            clean_schedule_env: false,
            scheduled_id: None,
            hook_id: None,
            hook_event: None,
            session_id: None,
        },
        None,
    )?;
    output.result.map_err(|err| anyhow::anyhow!("{err}"))
}

fn decode_harness_output<T: DeserializeOwned>(
    harness: &str,
    export_name: &str,
    value: serde_json::Value,
) -> Result<T> {
    serde_json::from_value(value)
        .with_context(|| format!("decode harness/{harness}.ts `{export_name}` result"))
}

fn default_cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct InstalledHarness {
    pub(crate) installed: bool,
    pub(crate) version: Option<String>,
}

pub(crate) type HarnessVersions = BTreeMap<String, InstalledHarness>;

pub(crate) fn scheduled_harness_versions() -> Option<HarnessVersions> {
    #[derive(Deserialize)]
    struct Receipt {
        versions: Option<HarnessVersions>,
    }

    let path = crate::paths::home_dir()
        .ok()?
        .join("state/harness-update.json");
    let receipt: Receipt = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    receipt.versions
}

pub(crate) fn harness_version(name: &str) -> Result<Option<HarnessVersionResult>> {
    let Some(resolved) = resolve_harness(name)? else {
        return Ok(None);
    };
    let cwd = default_cwd();
    let ctx = script_context(&cwd);
    let value = run_harness_raw(
        &resolved,
        "version",
        serde_json::json!({ "ctx": ctx }),
        &cwd,
        Duration::from_secs(10),
    )?;
    decode_harness_output(name, "version", value).map(Some)
}

pub(crate) fn harness_login(
    name: &str,
    account: &str,
    home: &str,
    env: &BTreeMap<String, String>,
) -> Result<Option<HarnessLoginResult>> {
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(None);
    };
    let cwd = default_cwd();
    let ctx = script_context(&cwd);
    let value = run_harness_raw(
        &resolved,
        "login",
        serde_json::json!({
            "ctx": ctx,
            "account": account,
            "home": home,
            "env": env,
        }),
        &cwd,
        HARNESS_SCRIPT_TIMEOUT,
    )?;
    invalidate_harness_cache(name, Some(Path::new(home)));
    decode_harness_output(name, "login", value).map(Some)
}

pub(crate) fn harness_credentials(
    name: &str,
    req: &HarnessCredentialsRequest<'_>,
) -> Result<Option<HarnessCredentialsResult>> {
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(None);
    };
    let action = req
        .action
        .context("harness credentials action is required")?;
    let cwd = default_cwd();
    let ctx = script_context(&cwd);
    let cache_key = (matches!(action, HarnessCredentialsAction::Describe)
        && req.home.is_none()
        && req.account.is_none())
    .then(|| HarnessCacheKey {
        harness: name.to_owned(),
        export_name: "credentials:describe",
        home: String::new(),
        cwd: ctx.cwd.clone(),
        purpose: String::new(),
        login_home: ctx.login_home.clone(),
        proc_home: ctx.home.clone(),
        owner_home: ctx.owner_home.clone(),
        state_dir: ctx.state_dir.clone(),
        use_keychain: ctx.use_keychain,
    });
    if let Some(key) = &cache_key
        && let Ok(cache) = HARNESS_CACHE.lock()
        && let Some(entry) = cache.get(key)
        && cache_entry_valid(entry, &resolved.sha256)
    {
        return decode_harness_output(name, "credentials", entry.value.clone()).map(Some);
    }
    let value = run_harness_raw(
        &resolved,
        "credentials",
        serde_json::json!({
            "ctx": ctx,
            "action": action,
            "account": req.account,
            "home": req.home.map(|p| p.to_string_lossy().into_owned()),
            "file": req.file,
            "contentBase64": req.content_base64,
            "primaryFile": req.primary_file,
            "force": req.force,
        }),
        &cwd,
        HARNESS_SCRIPT_TIMEOUT,
    )?;
    if matches!(
        action,
        HarnessCredentialsAction::AfterRestore | HarnessCredentialsAction::CleanupKeychain
    ) {
        invalidate_harness_cache(name, req.home);
    }
    let parsed: HarnessCredentialsResult =
        decode_harness_output(name, "credentials", value.clone())?;
    if let Some(key) = cache_key
        && let Ok(mut cache) = HARNESS_CACHE.lock()
    {
        cache.insert(
            key,
            CachedHarnessValue {
                script_sha256: resolved.sha256,
                files: Vec::new(),
                keychain_checked: false,
                cached_at: Instant::now(),
                value,
            },
        );
    }
    Ok(Some(parsed))
}

/// Batch-warm `signedIn` cache entries for multiple homes in ONE Bun process so
/// multi-candidate routing and pool identity deduplication never spawn per item.
pub(crate) fn harness_signed_in_batch(
    name: &str,
    homes: &[&Path],
    cwd: Option<&Path>,
) -> Result<()> {
    if homes.is_empty() {
        return Ok(());
    }
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(());
    };
    let effective_cwd = cwd.map(Path::to_path_buf).unwrap_or_else(default_cwd);
    let ctx = script_context(&effective_cwd);
    let mut pending: Vec<(PathBuf, HarnessCacheKey)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for home in homes {
        let home_str = home.to_string_lossy().into_owned();
        if !seen.insert(home_str.clone()) {
            continue;
        }
        let key = HarnessCacheKey {
            harness: name.to_owned(),
            export_name: "signedIn",
            home: home_str,
            cwd: ctx.cwd.clone(),
            purpose: String::new(),
            login_home: ctx.login_home.clone(),
            proc_home: ctx.home.clone(),
            owner_home: ctx.owner_home.clone(),
            state_dir: ctx.state_dir.clone(),
            use_keychain: ctx.use_keychain,
        };
        let hit = HARNESS_CACHE
            .lock()
            .ok()
            .and_then(|cache| {
                cache
                    .get(&key)
                    .map(|entry| cache_entry_valid(entry, &resolved.sha256))
            })
            .unwrap_or(false);
        if !hit {
            pending.push((home.to_path_buf(), key));
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    #[cfg(test)]
    HARNESS_INVOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let items: Vec<workflow::ScriptBatchItem<'_>> = pending
        .iter()
        .map(|(home, _)| workflow::ScriptBatchItem {
            path: &resolved.path,
            export_name: Some("signedIn"),
            input: serde_json::json!({
                "ctx": &ctx,
                "home": home.to_string_lossy(),
                "env": serde_json::Value::Null,
                "probeCli": false,
            }),
            cwd: &effective_cwd,
        })
        .collect();
    let empty_env = BTreeMap::new();
    let output = workflow::run_bun_batch(
        &items,
        &ScriptRunOptions {
            cwd: &effective_cwd,
            timeout: HARNESS_SCRIPT_TIMEOUT,
            env: &empty_env,
            background: false,
            clean_schedule_env: false,
            scheduled_id: None,
            hook_id: None,
            hook_event: None,
            session_id: None,
        },
    )?;
    let values = match output.result {
        Ok(serde_json::Value::Array(values)) => values,
        Ok(_) => bail!("harness/{name}.ts batch signedIn did not return an array"),
        Err(err) => bail!("{err}"),
    };
    if let Ok(mut cache) = HARNESS_CACHE.lock() {
        for ((home, key), value) in pending.into_iter().zip(values) {
            if let Ok(parsed) =
                decode_harness_output::<HarnessSignedInResult>(name, "signedIn", value.clone())
                && !parsed.cache_files.is_empty()
                && let Some(files) = snapshot_cache_files(Some(&home), &parsed.cache_files)
            {
                cache.insert(
                    key,
                    CachedHarnessValue {
                        script_sha256: resolved.sha256.clone(),
                        files,
                        keychain_checked: parsed.keychain_checked,
                        cached_at: Instant::now(),
                        value,
                    },
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn harness_signed_in(
    name: &str,
    home: Option<&Path>,
    env: Option<&BTreeMap<String, String>>,
    probe_cli: bool,
    cwd: Option<&Path>,
) -> Result<Option<HarnessSignedInResult>> {
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(None);
    };
    let effective_cwd = cwd.map(Path::to_path_buf).unwrap_or_else(default_cwd);
    let ctx = script_context(&effective_cwd);
    let cacheable = !probe_cli && env.is_none();
    let cache_key = cacheable.then(|| HarnessCacheKey {
        harness: name.to_owned(),
        export_name: "signedIn",
        home: home
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cwd: ctx.cwd.clone(),
        purpose: String::new(),
        login_home: ctx.login_home.clone(),
        proc_home: ctx.home.clone(),
        owner_home: ctx.owner_home.clone(),
        state_dir: ctx.state_dir.clone(),
        use_keychain: ctx.use_keychain,
    });
    if let Some(key) = &cache_key
        && let Ok(cache) = HARNESS_CACHE.lock()
        && let Some(entry) = cache.get(key)
        && cache_entry_valid(entry, &resolved.sha256)
    {
        return decode_harness_output(name, "signedIn", entry.value.clone()).map(Some);
    }
    let value = run_harness_raw(
        &resolved,
        "signedIn",
        serde_json::json!({
            "ctx": ctx,
            "home": home.map(|p| p.to_string_lossy().into_owned()),
            "env": env,
            "probeCli": probe_cli,
        }),
        &effective_cwd,
        HARNESS_SCRIPT_TIMEOUT,
    )?;
    let parsed: HarnessSignedInResult = decode_harness_output(name, "signedIn", value.clone())?;
    if let Some(key) = cache_key
        && !parsed.cache_files.is_empty()
        && let Some(files) = snapshot_cache_files(home, &parsed.cache_files)
        && let Ok(mut cache) = HARNESS_CACHE.lock()
    {
        cache.insert(
            key,
            CachedHarnessValue {
                script_sha256: resolved.sha256,
                files,
                keychain_checked: parsed.keychain_checked,
                cached_at: Instant::now(),
                value,
            },
        );
    }
    Ok(Some(parsed))
}

/// A probe may spend a minimal turn or wait on a slow provider, so it gets
/// the longest budget any probe used in Rust.
const HARNESS_USAGE_TIMEOUT: Duration = Duration::from_secs(300);

/// Measure one account's usage through its harness script. `None` when the
/// provider has no account harness.
pub(crate) fn harness_usage(
    name: &str,
    account: &str,
    env: &BTreeMap<String, String>,
    explicit: bool,
) -> Result<Option<HarnessUsageResult>> {
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(None);
    };
    let cwd = default_cwd();
    let value = run_harness_raw(
        &resolved,
        "usage",
        serde_json::json!({
            "ctx": script_context(&cwd),
            "account": account,
            "env": env,
            "explicit": explicit,
        }),
        &cwd,
        HARNESS_USAGE_TIMEOUT,
    )?;
    decode_harness_output(name, "usage", value).map(Some)
}

pub(crate) fn harness_prepare_home(
    name: &str,
    home: Option<&Path>,
    cwd: Option<&Path>,
    purpose: HarnessPreparePurpose,
    readonly: bool,
) -> Result<Option<HarnessPrepareHomeResult>> {
    let Some(resolved) = resolve_account_harness(name)? else {
        return Ok(None);
    };
    let effective_cwd = cwd.map(Path::to_path_buf).unwrap_or_else(default_cwd);
    let ctx = script_context(&effective_cwd);
    let purpose_label = match purpose {
        HarnessPreparePurpose::Launch => "launch",
        HarnessPreparePurpose::Refresh => "refresh",
        HarnessPreparePurpose::Env => "env",
    };
    let cache_key = readonly.then(|| HarnessCacheKey {
        harness: name.to_owned(),
        export_name: "prepareHome",
        home: home
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cwd: ctx.cwd.clone(),
        purpose: purpose_label.to_owned(),
        login_home: ctx.login_home.clone(),
        proc_home: ctx.home.clone(),
        owner_home: ctx.owner_home.clone(),
        state_dir: ctx.state_dir.clone(),
        use_keychain: ctx.use_keychain,
    });
    if let Some(key) = &cache_key
        && let Ok(cache) = HARNESS_CACHE.lock()
        && let Some(entry) = cache.get(key)
        && cache_entry_valid(entry, &resolved.sha256)
    {
        return decode_harness_output(name, "prepareHome", entry.value.clone()).map(Some);
    }
    let value = run_harness_raw(
        &resolved,
        "prepareHome",
        serde_json::json!({
            "ctx": ctx,
            "home": home.map(|p| p.to_string_lossy().into_owned()),
            "cwd": cwd.map(|p| p.to_string_lossy().into_owned()),
            "purpose": purpose,
            "readonly": readonly,
        }),
        &effective_cwd,
        HARNESS_SCRIPT_TIMEOUT,
    )?;
    let parsed: HarnessPrepareHomeResult =
        decode_harness_output(name, "prepareHome", value.clone())?;
    if !readonly {
        invalidate_harness_cache(name, home);
    } else if let Some(key) = cache_key
        && !parsed.cache_files.is_empty()
        && let Some(files) = snapshot_cache_files(home, &parsed.cache_files)
        && let Ok(mut cache) = HARNESS_CACHE.lock()
    {
        cache.insert(
            key,
            CachedHarnessValue {
                script_sha256: resolved.sha256,
                files,
                keychain_checked: parsed.keychain_checked,
                cached_at: Instant::now(),
                value,
            },
        );
    }
    Ok(Some(parsed))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookScriptReply {
    decision: Option<Decision>,
    resume: Option<crate::hooks::resume::ResumeDirective>,
    say: Option<String>,
    #[serde(default)]
    messages: Vec<Message>,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    deferred: bool,
}

pub(crate) struct HookScriptOutcome {
    pub exit: Option<i32>,
    pub reply: Reply,
    pub stdout: String,
    pub stderr: String,
    pub error: Option<String>,
}

pub(crate) struct HookScriptRequest<'a> {
    pub module: &'a Path,
    pub event: &'a HookEnvelope,
    pub cwd: &'a Path,
    pub timeout: Duration,
    pub options: &'a tm_policy::hooks::HookOptions,
    pub window: Option<BackgroundWindow>,
}

pub(crate) fn run_hook(req: HookScriptRequest<'_>) -> Result<HookScriptOutcome> {
    let HookScriptRequest {
        module,
        event,
        cwd,
        timeout,
        options,
        window,
    } = req;
    let is_schedule = event.event == tm_policy::hooks::HookEvent::Schedule;
    let payload = serde_json::json!({
        "event": event,
        "ctx": script_context(cwd),
    });
    let output = workflow::run_bun_module(
        module,
        None,
        payload,
        &ScriptRunOptions {
            cwd,
            timeout,
            env: &options.env,
            background: options.background,
            clean_schedule_env: is_schedule,
            scheduled_id: is_schedule.then_some(event.hook.as_str()),
            hook_id: Some(event.hook.as_str()),
            hook_event: Some(event.event.as_str()),
            session_id: event.session.as_ref().map(|session| session.id.as_str()),
        },
        window,
    )?;
    let value = match output.result {
        Ok(value) => value,
        Err(error) => {
            return Ok(HookScriptOutcome {
                exit: output.exit,
                reply: Reply::default(),
                stdout: String::new(),
                stderr: output.stderr,
                error: Some(error),
            });
        }
    };
    let parsed: HookScriptReply = if value.is_null() {
        HookScriptReply::default()
    } else if value.is_object() {
        match serde_json::from_value(value) {
            Ok(parsed) => parsed,
            Err(error) => {
                return Ok(HookScriptOutcome {
                    exit: Some(1),
                    reply: Reply::default(),
                    stdout: String::new(),
                    stderr: output.stderr,
                    error: Some(format!("invalid script hook response: {error}")),
                });
            }
        }
    } else {
        return Ok(HookScriptOutcome {
            exit: Some(1),
            reply: Reply::default(),
            stdout: String::new(),
            stderr: output.stderr,
            error: Some(format!(
                "{} must return an object or void",
                module.display()
            )),
        });
    };
    Ok(HookScriptOutcome {
        exit: Some(if parsed.deferred { 75 } else { 0 }),
        reply: Reply {
            decision: parsed.decision,
            resume: parsed.resume,
            say: parsed.say,
            messages: parsed.messages,
        },
        stdout: parsed.output.unwrap_or_default(),
        stderr: output.stderr,
        error: None,
    })
}

/// Run a TypeScript module's default export on `input` and decode its JSON result.
/// Always executes in a neutral directory (the module's parent) so a
/// repository's `bunfig.toml` preload cannot run inside the daemon.
pub(crate) fn run_module_json<O: DeserializeOwned>(
    module: &Path,
    input: serde_json::Value,
    timeout: Duration,
) -> Result<O> {
    let cwd = module
        .parent()
        .filter(|path| path.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let empty_env = BTreeMap::new();
    let output = workflow::run_bun_module(
        module,
        None,
        input,
        &ScriptRunOptions {
            cwd: &cwd,
            timeout,
            env: &empty_env,
            background: false,
            clean_schedule_env: false,
            scheduled_id: None,
            hook_id: None,
            hook_event: None,
            session_id: None,
        },
        None,
    )?;
    let value = output
        .result
        .map_err(|err| anyhow::anyhow!("{} failed: {err}", module.display()))?;
    serde_json::from_value(value)
        .with_context(|| format!("decode output from {}", module.display()))
}

/// The shipped package, `node_modules/team-machine` in the materialized cache.
pub(crate) fn package_dir() -> Result<PathBuf> {
    Ok(materialize()?.join("node_modules").join("team-machine"))
}

/// The shipped default tree (the repo's `config/`).
pub(crate) fn defaults_dir() -> Result<PathBuf> {
    Ok(package_dir()?.join("defaults"))
}

fn default_tree_digest() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut ctx = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        ctx.update(b"tm-default-tree-v1\0");
        for (rel, body) in DEFAULT_TREE {
            ctx.update(rel.as_bytes());
            ctx.update(&[0]);
            ctx.update(body.as_bytes());
            ctx.update(&[0xff]);
        }
        crate::crypto::hex(ctx.finish().as_ref())
    })
}

/// Process-private fallback when no state directory exists yet (e.g. isolated
/// tests before `TM_HOME` is created), so defaults never land at a predictable
/// path in shared `/tmp`.
fn private_fallback_cache_dir() -> Result<&'static Path> {
    static FALLBACK: OnceLock<tempfile::TempDir> = OnceLock::new();
    if let Some(dir) = FALLBACK.get() {
        return Ok(dir.path());
    }
    let dir = tempfile::Builder::new()
        .prefix("tm-default-tree-")
        .tempdir()
        .context("create private default scripts cache dir")?;
    Ok(FALLBACK.get_or_init(|| dir).path())
}

fn default_tree_cache_root() -> Result<PathBuf> {
    // tests swap process-global TM_HOME concurrently via EnvGuard, so keep
    // embedded defaults in one process-private TempDir that outlives every test.
    #[cfg(test)]
    let base = private_fallback_cache_dir()?.to_path_buf();
    #[cfg(not(test))]
    let base = match crate::paths::state_dir()
        .ok()
        .filter(|dir| is_trusted_dir(dir))
    {
        Some(dir) => dir.join("cache").join("team-machine"),
        None => private_fallback_cache_dir()?.to_path_buf(),
    };
    Ok(base.join(&default_tree_digest()[..32]))
}

fn is_trusted_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn cached_defaults_verified(target: &Path) -> bool {
    if !is_trusted_dir(target) {
        return false;
    }
    let ready = target.join(".ready");
    let Ok(ready_meta) = fs::symlink_metadata(&ready) else {
        return false;
    };
    if ready_meta.file_type().is_symlink() || !ready_meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if ready_meta.uid() != unsafe { libc::geteuid() } {
            return false;
        }
    }
    fs::read_to_string(&ready).is_ok_and(|stamp| stamp.trim() == default_tree_digest())
}

fn restrict_dir_mode(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The shipped package and default tree on disk, written once per binary.
fn materialize() -> Result<PathBuf> {
    let target = default_tree_cache_root()?;
    if cached_defaults_verified(&target) {
        return Ok(target);
    }
    let parent = target
        .parent()
        .context("default scripts cache has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    if !is_trusted_dir(parent) {
        bail!(
            "default scripts cache parent is untrusted: {}",
            parent.display()
        );
    }
    restrict_dir_mode(parent)?;
    let staging = parent.join(format!(
        ".staging-{}-{}",
        std::process::id(),
        crate::federation::random_hex(6)
    ));
    fs::create_dir_all(&staging).with_context(|| format!("create {}", staging.display()))?;
    restrict_dir_mode(&staging)?;
    let result = (|| -> Result<()> {
        for (rel, body) in DEFAULT_TREE {
            let dest = staging.join(rel);
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
            }
            fs::write(&dest, body).with_context(|| format!("write {}", dest.display()))?;
        }
        fs::write(
            staging.join(".ready"),
            format!("{}\n", default_tree_digest()),
        )
        .context("write default scripts ready marker")?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if target.exists() || fs::symlink_metadata(&target).is_ok() {
        if cached_defaults_verified(&target) {
            let _ = fs::remove_dir_all(&staging);
            return Ok(target);
        }
        // corrupted or untrusted cache entry: refuse symlinks or foreign-owned dirs.
        if !is_trusted_dir(&target) {
            let _ = fs::remove_dir_all(&staging);
            bail!(
                "default scripts cache path is not a trusted directory: {}",
                target.display()
            );
        }
        let _ = fs::remove_dir_all(&target);
    }
    match fs::rename(&staging, &target) {
        Ok(()) => Ok(target),
        Err(_) if cached_defaults_verified(&target) => {
            let _ = fs::remove_dir_all(&staging);
            Ok(target)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error).with_context(|| format!("install default scripts at {}", target.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_scripts_ship_defaults_and_tree_rules_replace_defaults() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();

        // 1. Default agy harness script: signedIn, caching, invalidation.
        let agy_home = home.join("profiles/work/.gemini/antigravity-cli");
        fs::create_dir_all(agy_home.join("cache")).unwrap();
        let before = harness_invocations_count();
        let first = harness_signed_in("agy", Some(&agy_home), None, false, None)
            .unwrap()
            .unwrap();
        assert_eq!(first.signed_in, Some(false));
        assert!(
            first
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("onboarding"))
        );
        assert_eq!(harness_invocations_count(), before + 1);

        // Repeat lookup on unchanged home must hit cache (0 extra Bun spawns).
        let cached = harness_signed_in("agy", Some(&agy_home), None, false, None)
            .unwrap()
            .unwrap();
        assert_eq!(cached.signed_in, Some(false));
        assert_eq!(harness_invocations_count(), before + 1);

        // Writing onboarding + token invalidates cache immediately.
        fs::write(
            agy_home.join("cache/onboarding.json"),
            r#"{"onboardingComplete":true}"#,
        )
        .unwrap();
        fs::write(
            agy_home.join("antigravity-oauth-token"),
            r#"{"token":{"refresh_token":"tok"}}"#,
        )
        .unwrap();
        let after_write = harness_signed_in("agy", Some(&agy_home), None, false, None)
            .unwrap()
            .unwrap();
        assert_eq!(after_write.signed_in, Some(true));
        assert_eq!(harness_invocations_count(), before + 2);

        // prepareHome(readonly=true) computes profile HOME without creating symlinks.
        let prepared = harness_prepare_home(
            "agy",
            Some(&agy_home),
            Some(&home),
            HarnessPreparePurpose::Launch,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            prepared.env.get("HOME").map(String::as_str),
            Some(home.join("profiles/work").to_string_lossy().as_ref())
        );
        assert_eq!(prepared.signed_in, Some(true));
        assert_eq!(prepared.blocker, None);

        // 2. Default claude harness script: workspace trust (including linked worktree),
        // headless gates, oauth token env, setup-token login refusal, unparseable JSON refused.
        let claude_home = home.join("claude-instance");
        fs::create_dir_all(&claude_home).unwrap();
        fs::write(
            claude_home.join(".oauth-token"),
            "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        )
        .unwrap();
        let main = home.join("main-repo");
        let admin = main.join(".git/worktrees/wt");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let worktree = home.join("wt");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();

        let claude_prep = harness_prepare_home(
            "claude",
            Some(&claude_home),
            Some(&worktree),
            HarnessPreparePurpose::Launch,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            claude_prep
                .env
                .get("CLAUDE_CODE_OAUTH_TOKEN")
                .map(String::as_str),
            Some("sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        let cfg: serde_json::Value =
            serde_json::from_slice(&fs::read(claude_home.join(".claude.json")).unwrap()).unwrap();
        for root in [&worktree, &main] {
            let key = root.canonicalize().unwrap().to_string_lossy().into_owned();
            assert_eq!(cfg["projects"][&key]["hasTrustDialogAccepted"], true);
        }
        assert_eq!(cfg["hasCompletedOnboarding"], true);
        assert_eq!(cfg["hasCompletedClaudeInChromeOnboarding"], true);
        let settings: serde_json::Value =
            serde_json::from_slice(&fs::read(claude_home.join("settings.json")).unwrap()).unwrap();
        assert_eq!(settings["skipDangerousModePermissionPrompt"], true);

        // Setup-token profile refuses interactive login.
        let login_err = harness_login(
            "claude",
            "work",
            &claude_home.to_string_lossy(),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(login_err.to_string().contains("setup token"));

        // Unparseable .claude.json is refused and left byte-identical, without
        // leaking secret bytes into errors.
        fs::write(claude_home.join(".claude.json"), b"SECRET_PROBE_VALUE").unwrap();
        let err = harness_prepare_home(
            "claude",
            Some(&claude_home),
            Some(&worktree),
            HarnessPreparePurpose::Launch,
            false,
        )
        .unwrap_err();
        assert!(!err.to_string().contains("SECRET_PROBE_VALUE"));
        assert_eq!(
            fs::read(claude_home.join(".claude.json")).unwrap(),
            b"SECRET_PROBE_VALUE"
        );

        // Malformed credential validation must not echo secret bytes.
        use base64::Engine as _;
        let secret_b64 = base64::engine::general_purpose::STANDARD.encode(b"SECRET_PROBE_VALUE");
        for (harness_name, file_name) in [
            ("agy", "antigravity-oauth-token"),
            ("claude", ".credentials.json"),
        ] {
            let res = harness_credentials(
                harness_name,
                &HarnessCredentialsRequest {
                    action: Some(HarnessCredentialsAction::Validate),
                    file: Some(file_name),
                    content_base64: Some(&secret_b64),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(res.valid, Some(false));
            assert!(
                !res.error
                    .as_deref()
                    .unwrap_or("")
                    .contains("SECRET_PROBE_VALUE"),
                "{harness_name} leaked secret in validation error: {:?}",
                res.error
            );
        }

        // Symlinked .oauth-token must not be followed by prepareHome.
        #[cfg(unix)]
        {
            let sym_home = home.join("claude-symlink-home");
            fs::create_dir_all(&sym_home).unwrap();
            let secret_target = home.join("external-secret");
            fs::write(
                &secret_target,
                "sk-ant-oat01-symlinkedsecretvalue0000000000",
            )
            .unwrap();
            std::os::unix::fs::symlink(&secret_target, sym_home.join(".oauth-token")).unwrap();
            let sym_prep = harness_prepare_home(
                "claude",
                Some(&sym_home),
                None,
                HarnessPreparePurpose::Env,
                true,
            )
            .unwrap()
            .unwrap();
            assert!(!sym_prep.env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        }

        // Batch signedIn warms multiple distinct homes in ONE Bun invocation.
        let batch_homes: Vec<PathBuf> = (0..3)
            .map(|i| {
                let dir = home.join(format!("batch-agy-{i}/.gemini/antigravity-cli"));
                fs::create_dir_all(dir.join("cache")).unwrap();
                fs::write(
                    dir.join("cache/onboarding.json"),
                    r#"{"onboardingComplete":true}"#,
                )
                .unwrap();
                fs::write(
                    dir.join("antigravity-oauth-token"),
                    r#"{"token":{"refresh_token":"tok"}}"#,
                )
                .unwrap();
                dir
            })
            .collect();
        let batch_refs: Vec<&Path> = batch_homes.iter().map(PathBuf::as_path).collect();
        let before_batch = harness_invocations_count();
        harness_signed_in_batch("agy", &batch_refs, None).unwrap();
        assert_eq!(harness_invocations_count(), before_batch + 1);
        for dir in &batch_homes {
            let status = harness_signed_in("agy", Some(dir), None, false, None)
                .unwrap()
                .unwrap();
            assert_eq!(status.signed_in, Some(true));
        }
        assert_eq!(harness_invocations_count(), before_batch + 1);

        // Agy, Codex, Grok, Muse, and OpenCode are all wired through providers/<name>.ts.
        // An account-less describe (e.g. bundle validation) must not poison a subsequent
        // named-account describe with profile_home: None.
        for name in ["agy", "codex", "grok", "muse", "opencode"] {
            assert!(
                has_account_harness(name),
                "{name} should use account harness script"
            );
            let generic = harness_credentials(
                name,
                &HarnessCredentialsRequest {
                    action: Some(HarnessCredentialsAction::Describe),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
            assert!(
                !generic.primary_files.is_empty(),
                "{name} missing primary_files"
            );
            let desc = harness_credentials(
                name,
                &HarnessCredentialsRequest {
                    action: Some(HarnessCredentialsAction::Describe),
                    account: Some("work"),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
            assert!(
                !desc.primary_files.is_empty(),
                "{name} missing primary_files"
            );
            assert!(
                desc.profile_home
                    .as_deref()
                    .is_some_and(|p| p.contains("work")),
                "{name} missing profile_home"
            );
        }

        // a rule file in the user's tree replaces the shipped default.
        #[derive(serde::Deserialize)]
        struct MailVerdict {
            action: String,
            reason: Option<String>,
        }
        let mail_state = serde_json::json!({
            "now_ms": 1000,
            "recipient": {
                "id": "s1", "slug": null, "agent": null, "model": null, "effort": null,
                "state": "idle", "parent_id": null, "human_launched": false,
                "chat_throttle_ms": 60000, "throttle_interval_ms": null,
                "configured_inbox": null, "any_turn_seen": true, "queued": 0,
                "active_child_models": []
            },
            "sender": {
                "origin": "agent", "source": null, "id": "s2", "slug": null, "agent": null,
                "model": null, "effort": null, "is_ancestor": false,
                "in_reply_window": false
            }
        });
        let mail_req = serde_json::json!({
            "priority": "regular",
            "automated": false,
            "body_prefix": "hello"
        });
        let timeout = Duration::from_secs(20);
        let default_verdict: MailVerdict =
            crate::tree::decide("mail-delivery", &mail_state, &mail_req, timeout).unwrap();
        assert_eq!(default_verdict.action, "throttle");

        let rule = home.join("config/rules/mail-delivery.ts");
        fs::create_dir_all(rule.parent().unwrap()).unwrap();
        fs::write(
            &rule,
            "import { defineRule } from 'team-machine'\nexport default defineRule(() => ({ action: 'immediate', reason: 'overridden' }))\n",
        )
        .unwrap();
        let overridden: MailVerdict =
            crate::tree::decide("mail-delivery", &mail_state, &mail_req, timeout).unwrap();
        assert_eq!(overridden.action, "immediate");
        assert_eq!(overridden.reason.as_deref(), Some("overridden"));
    }
}
