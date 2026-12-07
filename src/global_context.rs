//! desired-state management for the portable Team Machine context repository.
//!
//! the daemon owns the event watcher, while this module owns the validated
//! snapshot and mutation path used by both the watcher and the cli.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(unix)]
use std::os::fd::{AsRawFd, BorrowedFd};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use crate::context_notice;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};

use crate::machine::{self, Machine};
use crate::paths;

pub const MANIFEST_FILE: &str = "context.toml";
pub const STATE_DIR: &str = "context-state";
const TARGETS_FILE: &str = "targets.json";
const MAX_BUNDLE_FILES: usize = 100_000;
const MAX_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
const BUNDLE_FORMAT: u32 = 3;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitConfig {
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub writer_machine: String,
    #[serde(default)]
    pub auto_commit: bool,
    #[serde(default)]
    pub auto_push: bool,
    #[serde(default)]
    pub auto_deploy: bool,
    #[serde(default)]
    pub debounce_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextTarget {
    pub id: String,
    pub harness: String,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn deserialize_wire_targets<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<ContextTarget>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Target {
        id: String,
        harness: String,
        #[serde(default = "default_true")]
        required: bool,
    }
    Ok(Vec::<Target>::deserialize(deserializer)?
        .into_iter()
        .map(|target| ContextTarget {
            id: target.id,
            harness: target.harness,
            required: target.required,
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalTarget {
    pub id: String,
    pub home: PathBuf,
}

#[derive(Debug, Clone)]
struct ResolvedTarget {
    id: String,
    harness: String,
    home: PathBuf,
    required: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ContextManifest {
    #[serde(default = "default_manifest_version")]
    pub version: u32,
    #[serde(default)]
    pub git: GitConfig,
    #[serde(default)]
    pub targets: Vec<ContextTarget>,
    #[serde(default)]
    pub dependencies: Vec<ContextDependency>,
}

fn default_manifest_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextDependency {
    #[serde(alias = "repo")]
    pub repository: String,
    pub revision: String,
    #[serde(default)]
    pub subdirectory: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotEntry {
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub local_projection: bool,
    pub path: String,
    pub sha256: String,
    pub source: String,
    pub item: String,
    pub set: String,
    pub kind: String,
    pub bytes: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesiredState {
    pub format: u32,
    pub commit: String,
    pub machine_id: String,
    pub selected_sets: Vec<String>,
    pub entries: Vec<SnapshotEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedState {
    pub format: u32,
    pub commit: String,
    pub machine_id: String,
    pub selected_sets: Vec<String>,
    pub entries: Vec<SnapshotEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PreflightEntry {
    path: String,
    sha256: String,
    metadata: String,
    #[serde(default)]
    executable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PreflightCache {
    state: String,
    source_head: String,
    source_dirty: bool,
    desired: Option<String>,
    applied: Option<String>,
    entries: Vec<PreflightEntry>,
    #[serde(default)]
    status: Option<ContextStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnershipRecord {
    pub path: String,
    pub sha256: String,
    pub source: String,
    pub item: String,
    pub set: String,
    pub kind: String,
    pub commit: String,
    #[serde(default)]
    pub executable: bool,
}

/// A bundle file addressed by the logical target id rather than the writer's
/// absolute home path. Peers resolve the target id through their own manifest,
/// so a bundle never writes a writer-local path on another machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleTargetFile {
    pub target_id: String,
    pub relative_path: String,
    pub source: String,
    pub item: String,
    pub set: String,
    pub kind: String,
    pub sha256: String,
    pub bytes: String,
    #[serde(default)]
    pub executable: bool,
}

/// One password-encrypted account credential file carried alongside ordinary
/// context targets. These bytes stay inside Team Machine's private context
/// state on the receiver and are materialized only by `tm account credentials`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleAccountFile {
    pub relative_path: String,
    pub sha256: String,
    pub bytes: String,
}

/// Identity of the session that created a context proposal, captured on the
/// proposing machine so the writer and coordinator know who proposed the edit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProposalProposer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_size: Option<String>,
}

impl ProposalProposer {
    pub fn display_label(&self) -> String {
        let who = match (self.slug.as_deref(), self.session_id.as_deref()) {
            (Some(slug), Some(id)) if slug != id => Some(format!("{slug} ({id})")),
            (Some(slug), _) => Some(slug.to_string()),
            (None, Some(id)) => Some(id.to_string()),
            (None, None) => None,
        };
        let mut details = Vec::new();
        if let Some(agent) = self.agent.as_deref() {
            details.push(agent.to_string());
        }
        if let Some(size) = self.model_size.as_deref() {
            details.push(size.to_string());
        } else if let Some(model) = self.model.as_deref() {
            details.push(model.to_string());
        }
        match (who, details.is_empty()) {
            (Some(who), true) => who,
            (Some(who), false) => format!("{who} [{}]", details.join(", ")),
            (None, false) => format!("[{}]", details.join(", ")),
            (None, true) => "-".to_string(),
        }
    }
}

/// A proposal generated on a peer containing edited file bytes for a context-managed
/// target, intended to be delivered to and accepted on the writer machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextProposal {
    pub id: String,
    pub peer_machine_id: String,
    pub source_path: String,
    pub applied_commit: String,
    pub bytes: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at_ms: u64,
    /// when the peer's file was last written, so the writer can judge whether
    /// the edit is live; absent from older peers, which reads as unknown age.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposer: Option<ProposalProposer>,
}

/// a live edit to a deployed copy is assumed wanted while it is this recent.
pub const RECENT_EDIT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BundlePayload {
    format: u32,
    manifest_version: u32,
    commit: String,
    machine_id: String,
    selected_sets: Vec<String>,
    #[serde(deserialize_with = "deserialize_wire_targets")]
    targets: Vec<ContextTarget>,
    target_files: Vec<BundleTargetFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    account_files: Vec<BundleAccountFile>,
    writer_machine: String,
    signer_machine_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextBundle {
    pub format: u32,
    pub manifest_version: u32,
    pub commit: String,
    pub machine_id: String,
    pub selected_sets: Vec<String>,
    #[serde(deserialize_with = "deserialize_wire_targets")]
    pub targets: Vec<ContextTarget>,
    pub target_files: Vec<BundleTargetFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_files: Vec<BundleAccountFile>,
    pub writer_machine: String,
    pub content_sha256: String,
    pub signer_machine_id: String,
    pub signer_public_key: String,
    pub signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextState {
    Clean,
    SourceDirty,
    SourceStale,
    TargetDrift,
    LocalAhead,
    RemoteAhead,
    Diverged,
    Invalid,
    DeployPending,
    Conflict,
    /// A known machine the writer has never deployed to. Distinct from `Clean`,
    /// which used to swallow it: a peer with no desired and no applied state
    /// reads as up to date only because nothing was ever sent to it.
    NeverDeployed,
}

impl ContextState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::SourceDirty => "source-dirty",
            Self::SourceStale => "source-stale",
            Self::TargetDrift => "target-drift",
            Self::LocalAhead => "local-ahead",
            Self::RemoteAhead => "remote-ahead",
            Self::Diverged => "diverged",
            Self::Invalid => "invalid",
            Self::DeployPending => "deploy-pending",
            Self::Conflict => "conflict",
            Self::NeverDeployed => "never-deployed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ContextStatus {
    pub state: String,
    pub source: String,
    pub desired: Option<String>,
    pub applied: Option<String>,
    pub machine_id: String,
    pub selected_sets: Vec<String>,
    pub paths: Vec<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReconcileOutcome {
    pub status: ContextStatus,
    pub published: Option<String>,
    pub applied: Option<String>,
}

#[derive(Debug, Clone)]
struct SourceFile {
    relative: String,
    bytes: Vec<u8>,
    source: String,
    executable: bool,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub desired: DesiredState,
    files: BTreeMap<String, Vec<u8>>,
    target_roots: Vec<PathBuf>,
    target_ids: BTreeMap<String, PathBuf>,
    codex_homes: Vec<PathBuf>,
    target_harness: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedOverwrite {
    pub target: String,
    pub observed_sha256: String,
    pub approved_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authenticated_as: Option<String>,
}

impl Snapshot {
    pub fn files_len(&self) -> usize {
        self.files.len()
    }
}

pub fn context_repo() -> Result<PathBuf> {
    if let Some(repo) = DELIVERY_SOURCE.with(|source| {
        source
            .borrow()
            .as_ref()
            .map(|source| source.snapshot.clone())
    }) {
        return Ok(repo);
    }
    Ok(paths::state_dir()?.join("context"))
}

pub fn context_state() -> Result<PathBuf> {
    let path = paths::state_dir()?.join(STATE_DIR);
    fs::create_dir_all(&path).with_context(|| format!("create {}", path.display()))?;
    Ok(path)
}

pub fn manifest_path() -> Result<PathBuf> {
    Ok(context_repo()?.join(MANIFEST_FILE))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextWatchPath {
    pub path: PathBuf,
    pub recursive: bool,
    pub filter: Option<PathBuf>,
}

pub fn watch_paths() -> Result<Vec<ContextWatchPath>> {
    let repo = context_repo()?;
    let mut paths = if repo.exists() {
        vec![ContextWatchPath {
            path: repo.clone(),
            recursive: true,
            filter: None,
        }]
    } else {
        vec![ContextWatchPath {
            path: repo.clone(),
            recursive: false,
            filter: Some(repo),
        }]
    };
    let targets = local_target_file()?;
    let applied = machine_state_file("applied", &machine_id()?)?;
    paths.push(ContextWatchPath {
        path: applied.clone(),
        recursive: false,
        filter: Some(applied),
    });
    let target_state = targets
        .parent()
        .context("local context target mapping has no parent")?
        .to_path_buf();
    paths.push(ContextWatchPath {
        path: target_state,
        recursive: false,
        filter: Some(targets),
    });
    if let Ok(manifest) = load_manifest() {
        for target in resolved_targets(&manifest)? {
            if target.harness == "team-machine" {
                continue;
            }
            let relative = if target.harness == "claude" {
                "CLAUDE.md"
            } else {
                "AGENTS.md"
            };
            let path = target.home.join(relative);
            paths.push(ContextWatchPath {
                path: path.parent().unwrap_or(&target.home).to_path_buf(),
                recursive: false,
                filter: Some(path.clone()),
            });
            if path.exists() {
                paths.push(ContextWatchPath {
                    path: path.clone(),
                    recursive: false,
                    filter: Some(path),
                });
            }
        }
    }
    paths.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.recursive.cmp(&b.recursive))
            .then(a.filter.cmp(&b.filter))
    });
    paths.dedup_by(|a, b| a.path == b.path && a.recursive == b.recursive && a.filter == b.filter);
    Ok(paths)
}

fn parse_context_file<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    path: &Path,
) -> Result<tm_machine::config_file::Document<T>> {
    let raw: toml::Value = toml::from_str(std::str::from_utf8(bytes)?).with_context(|| {
        format!(
            "parse {}; run `tm context check` to locate the value to repair",
            path.display()
        )
    })?;
    tm_machine::config_file::parse(serde_json::to_value(raw)?, path)
}

/// real skill directories in a harness skills folder that synced context does not manage.
/// a skill installed by hand reaches one harness on one machine, never the other harnesses
/// or the fleet. symlinked skills belong to installed packages and are left alone.
pub(crate) fn unmanaged_skills() -> Result<Vec<PathBuf>> {
    let Some(applied) = load_applied_for(&machine_id()?)? else {
        return Ok(Vec::new());
    };
    let mut roots = BTreeSet::new();
    let mut managed = BTreeSet::new();
    for entry in applied
        .entries
        .iter()
        .filter(|entry| entry.kind == "skills")
    {
        if let Some(at) = entry.path.find(&format!("/{}/", entry.item)) {
            roots.insert(PathBuf::from(&entry.path[..at]));
            managed.insert(entry.item.as_str());
        }
    }
    let mut unmanaged = Vec::new();
    for root in roots {
        let dir = match fs::read_dir(&root) {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("read {}", root.display())),
        };
        for entry in dir {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type()?.is_dir()
                && !managed.contains(&*name)
                && entry.path().join("SKILL.md").is_file()
            {
                unmanaged.push(entry.path());
            }
        }
    }
    unmanaged.sort();
    Ok(unmanaged)
}

pub(crate) fn check_config_files() -> Result<()> {
    let repo = context_repo()?;
    let manifest = repo.join(MANIFEST_FILE);
    if manifest.is_file() {
        let _ = parse_context_file::<ContextManifest>(&read_source(&manifest)?, &manifest)?;
    }
    Ok(())
}

pub fn load_manifest() -> Result<ContextManifest> {
    let path = manifest_path()?;
    let bytes = read_source(&path)?;
    let manifest: ContextManifest = parse_context_file(&bytes, &path)?.value;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn validate_manifest(manifest: &ContextManifest) -> Result<()> {
    if manifest.version != 1 {
        bail!("unsupported context manifest version {}", manifest.version);
    }
    validate_target_declarations(&manifest.targets)?;
    if !manifest.dependencies.is_empty() {
        bail!(
            "context dependencies are not supported yet; vendor dependency files into the context repository"
        );
    }
    if !manifest.git.remote.trim().is_empty() && manifest.git.branch.trim().is_empty() {
        bail!("context git branch must not be empty");
    }
    Ok(())
}

fn validate_target_declarations(targets: &[ContextTarget]) -> Result<()> {
    if targets.is_empty() {
        bail!("context manifest must declare at least one target");
    }
    let mut ids = BTreeSet::new();
    for target in targets {
        validate_id("target id", &target.id)?;
        if !matches!(
            target.harness.as_str(),
            "team-machine"
                | "claude"
                | "codex"
                | "grok"
                | "gemini"
                | "agy"
                | "muse"
                | "opencode"
                | "pi"
                | "fx"
        ) {
            bail!(
                "target {} has unsupported harness `{}`",
                target.id,
                target.harness
            );
        }
        if !ids.insert(target.id.clone()) {
            bail!("duplicate context target `{}`", target.id);
        }
    }
    Ok(())
}

fn validate_id(kind: &str, id: &str) -> Result<()> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!("{kind} `{id}` is not a safe identifier");
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<()> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        bail!(
            "source path `{}` must stay inside the context repository",
            path.display()
        );
    }
    Ok(())
}

fn validate_portable_path(kind: &str, path: &str) -> Result<()> {
    validate_relative_path(path)?;
    for component in Path::new(path).components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            if is_forbidden_name(&name) {
                bail!("{kind} contains prohibited runtime or secret path `{path}`");
            }
        }
    }
    Ok(())
}

fn reject_secret_content(kind: &str, path: &str, bytes: &[u8]) -> Result<()> {
    let (_, matches) = crate::redaction::redact_bytes_counted(bytes);
    if matches > 0 {
        bail!("{kind} `{path}` contains secret material");
    }
    Ok(())
}

pub fn git_head(repo: &Path) -> Result<String> {
    git(repo, &["rev-parse", "HEAD"]).map(|sha| sha.trim().to_string())
}

/// git in the context checkout. Team Machine owns this repository, so the
/// user's global hooks never run here: a lefthook wrapper without lefthook
/// installed falls back to `swift package`, which leaves a SwiftPM `.build`
/// in the checkout that then fails every context validation.
fn context_git(repo: &Path) -> Command {
    let mut command = tm_machine::git::command("git");
    // t-mvgjoadc-5vh0: the dirty check reads `status` here and must not take
    // index.lock; required locks (add, commit) are unaffected.
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(repo);
    command
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = context_git(repo)
        .args(args)
        .output()
        .with_context(|| format!("spawn git {args:?}"))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[derive(Debug, Clone)]
struct CommittedEntry {
    mode: String,
    sha: String,
}

#[derive(Debug, Clone)]
struct CommittedTreeCache {
    commit: String,
    entries: BTreeMap<String, CommittedEntry>,
}

thread_local! {
    static COMMITTED_TREE: RefCell<Option<CommittedTreeCache>> = const { RefCell::new(None) };
}

fn clear_committed_tree() {
    COMMITTED_TREE.with(|cache| *cache.borrow_mut() = None);
}

/// one `ls-tree` for the whole pinned tree, cached for the delivery commit.
/// per-file `ls-tree`/`show` here cost a fork each and held the writer lock
/// for seconds on large checkouts; a missing entry fails closed.
fn committed_entry(repo: &Path, commit: &str, relative: &str) -> Result<CommittedEntry> {
    if let Some(entry) = COMMITTED_TREE.with(|cache| {
        let cache = cache.borrow();
        cache
            .as_ref()
            .filter(|cached| cached.commit == commit)
            .map(|cached| cached.entries.get(relative).cloned())
    }) {
        return entry.with_context(|| {
            format!("context source is not in pinned commit {commit}: {relative}")
        });
    }
    let output = context_git(repo)
        .args(["ls-tree", "-r", "-z", commit])
        .output()
        .context("list pinned context tree")?;
    if !output.status.success() {
        bail!(
            "git ls-tree {commit} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut entries = BTreeMap::new();
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .context("parse pinned context tree")?;
        let meta = std::str::from_utf8(&record[..tab]).context("parse pinned context tree")?;
        let mut parts = meta.splitn(3, ' ');
        let (Some(mode), Some(_), Some(sha)) = (parts.next(), parts.next(), parts.next()) else {
            bail!("parse pinned context tree");
        };
        let Ok(path) = std::str::from_utf8(&record[tab + 1..]) else {
            continue;
        };
        entries.insert(
            path.to_string(),
            CommittedEntry {
                mode: mode.to_string(),
                sha: sha.to_string(),
            },
        );
    }
    let entry = entries
        .get(relative)
        .cloned()
        .with_context(|| format!("context source is not in pinned commit {commit}: {relative}"))?;
    COMMITTED_TREE.with(|cache| {
        *cache.borrow_mut() = Some(CommittedTreeCache {
            commit: commit.to_string(),
            entries,
        });
    });
    Ok(entry)
}

/// git blob object id of working-tree bytes, matching `git hash-object`.
/// the pinned tree entry decides the object format by its id length.
fn git_blob_id(bytes: &[u8], sha: &str) -> Result<String> {
    if sha.len() == 40 {
        Ok(crate::crypto::git_blob_hash(
            bytes,
            &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY,
        ))
    } else if sha.len() == 64 {
        Ok(crate::crypto::git_blob_hash(
            bytes,
            &aws_lc_rs::digest::SHA256,
        ))
    } else {
        bail!("pinned context tree has an unexpected object id: {sha}")
    }
}

fn source_root() -> Result<PathBuf> {
    let repo = context_repo()?;
    if !repo.is_dir() {
        bail!("context repository is missing: {}", repo.display());
    }
    if !repo.join(".git").exists() {
        bail!(
            "context repository is not a Git checkout: {}",
            repo.display()
        );
    }
    Ok(repo)
}

fn validate_repository_inventory(repo: &Path) -> Result<()> {
    let mut stack = vec![repo.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let child = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if child == repo.join(".git") || child == repo.join("node_modules") {
                continue;
            }
            let metadata = fs::symlink_metadata(&child)?;
            if metadata.file_type().is_symlink() {
                bail!(
                    "context repository may not contain symlink {}",
                    child.display()
                );
            }
            if is_forbidden_name(&name) && !(path == repo && name == "accounts") {
                bail!(
                    "context repository contains prohibited runtime or secret path {}",
                    child.display()
                );
            }
            if child.is_dir() {
                if name == ".build" && is_swiftpm_scratch_build(&child) {
                    bail!(
                        "context repository contains markers matching Swift Package Manager scratch output {}; the creating process is unknown; inspect the producer and keep generated build output outside the context checkout",
                        child.display()
                    );
                }
                stack.push(child);
            } else if metadata.is_file() {
                let relative = child
                    .strip_prefix(repo)
                    .map_err(|_| anyhow!("context inventory escaped repository"))?
                    .to_string_lossy();
                let bytes = read_source(&child)
                    .with_context(|| format!("read context inventory {}", child.display()))?;
                reject_secret_content("context repository file", &relative, &bytes)?;
            }
        }
    }
    crate::account_credentials::validate_context_accounts(repo)?;
    Ok(())
}

fn machine_id() -> Result<String> {
    Ok(Machine::load_or_init()?.id().to_string())
}

/// The context repository is a Team Machine tree. Every file lands at the same
/// path in this machine's tree; `instructions.md` becomes each harness's global
/// instructions and `skills/<name>` each harness's skill; a file under
/// `machines/<id or label>/` reaches only that machine, at the path below it.
fn build_snapshot_with_sets(
    machine: Option<&str>,
    requested_sets: Option<&[String]>,
) -> Result<Snapshot> {
    let repo = source_root()?;
    let manifest = load_manifest()?;
    let machine_id = match machine {
        Some(id) => id.to_string(),
        None => machine_id()?,
    };
    validate_id("machine id", &machine_id)?;
    let label = machine_label(&machine_id);
    let commit = git_head(&repo)?;
    let targets = resolved_targets(&manifest)?;
    if targets.iter().all(|target| !target.required) {
        bail!("context manifest must declare at least one required target");
    }
    let targets = targets
        .into_iter()
        .filter(|target| target.required || target.home.exists())
        .collect::<Vec<_>>();
    let target_roots = targets
        .iter()
        .map(|target| target.home.clone())
        .collect::<Vec<_>>();
    let target_ids = targets
        .iter()
        .map(|target| (target.id.clone(), target.home.clone()))
        .collect();

    let available = repo.join("sets");
    let selected: BTreeSet<String> = if let Some(requested) = requested_sets {
        requested.iter().cloned().collect()
    } else if available.is_dir() {
        load_desired_for(&machine_id)?
            .map(|desired| desired.selected_sets)
            .unwrap_or_default()
            .into_iter()
            .filter(|name| name != "tree" && available.join(name).is_dir())
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut sources = Vec::new();
    for set in &selected {
        validate_id("context set", set)?;
        anyhow::ensure!(set != "tree", "tree is the base context");
        let directory = available.join(set);
        anyhow::ensure!(directory.is_dir(), "unknown context set {set}");
        sources.extend(
            collect_source_files(&repo, &directory)?
                .into_iter()
                .filter_map(|file| (file.relative != "README.md").then_some((file, set.as_str()))),
        );
    }
    for entry in fs::read_dir(&repo)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        // accounts/ is read in place by the account system, never delivered
        if name.starts_with('.')
            || matches!(
                name,
                "node_modules" | "context.toml" | "README.md" | "accounts" | "sets"
            )
        {
            continue;
        }
        sources.extend(
            collect_source_files(&repo, &path)?
                .into_iter()
                .map(|mut file| {
                    file.relative = file.source.clone();
                    (file, "tree")
                }),
        );
    }
    let mut entries = BTreeMap::<String, SnapshotEntry>::new();
    let mut files = BTreeMap::<String, Vec<u8>>::new();
    for (file, set) in sources {
        let relative = match file.relative.strip_prefix("machines/") {
            Some(scoped) => {
                let (owner, rest) = scoped.split_once('/').with_context(|| {
                    format!("{} must sit under machines/<machine>/", file.source)
                })?;
                if owner != machine_id && Some(owner) != label.as_deref() {
                    continue;
                }
                rest.to_string()
            }
            None => file.relative.clone(),
        };
        validate_relative_path(&relative)?;
        let mut deliveries = Vec::new();
        for target in &targets {
            if target.harness == "team-machine" {
                deliveries.push((
                    target,
                    "tree",
                    relative.clone(),
                    target.home.join(&relative),
                ));
                continue;
            }
            if relative == "instructions.md"
                && let Some(path) = destination_for(target, "prompts", "global", "")?
            {
                deliveries.push((target, "prompts", "global".into(), path));
            }
            if let Some(rest) = relative.strip_prefix("skills/")
                && let Some((skill, inner)) = rest.split_once('/')
                && let Some(path) = destination_for(target, "skills", skill, inner)?
            {
                deliveries.push((target, "skills", skill.to_string(), path));
            }
        }
        for (target, kind, item, destination) in deliveries {
            let path_key = destination.to_string_lossy().to_string();
            let bytes = if kind == "skills"
                && target.harness == "claude"
                && relative.ends_with("/SKILL.md")
            {
                crate::bundle::transform_skill_for_claude(&String::from_utf8_lossy(&file.bytes))
                    .into_bytes()
            } else {
                file.bytes.clone()
            };
            let entry = SnapshotEntry {
                target_id: target.id.clone(),
                local_projection: false,
                path: path_key.clone(),
                sha256: sha256_hex(&bytes),
                source: file.source.clone(),
                item,
                set: set.into(),
                kind: kind.to_string(),
                bytes: bytes.len() as u64,
                executable: file.executable,
            };
            if let Some(previous) = entries.get(&path_key)
                && (previous.sha256 != entry.sha256 || previous.executable != entry.executable)
                && (set != "tree" || previous.set == "tree")
            {
                bail!(
                    "duplicate ownership for {} from {} and {}",
                    path_key,
                    previous.source,
                    entry.source
                );
            }
            entries.insert(path_key.clone(), entry);
            files.insert(path_key, bytes);
        }
    }
    for target in targets
        .iter()
        .filter(|t| t.required && t.harness != "team-machine")
    {
        if !entries
            .values()
            .any(|e| e.target_id == target.id && e.kind == "prompts" && e.item == "global")
        {
            bail!("the context tree has no instructions.md for {}", target.id);
        }
    }
    let entries = entries.into_values().collect::<Vec<_>>();
    let mut snapshot = Snapshot {
        desired: DesiredState {
            format: 1,
            commit,
            machine_id,
            selected_sets: std::iter::once("tree".into()).chain(selected).collect(),
            entries,
        },
        files,
        target_roots,
        target_ids,
        codex_homes: targets
            .iter()
            .filter(|target| target.harness == "codex")
            .map(|target| target.home.clone())
            .collect(),
        target_harness: targets
            .iter()
            .map(|target| (target.id.clone(), target.harness.clone()))
            .collect(),
    };
    project_contract(&mut snapshot, false)?;
    Ok(snapshot)
}

/// a machine's label, for `machines/<label>/` folders
fn machine_label(machine_id: &str) -> Option<String> {
    let local = crate::machine::Machine::load_or_init().ok()?;
    if local.id() == machine_id {
        return Some(local.current_label());
    }
    crate::federation::PeerRecord::load_all()
        .ok()?
        .into_iter()
        .find(|peer| peer.machine_id == machine_id)
        .map(|peer| peer.label)
}

fn project_contract(snapshot: &mut Snapshot, lenient: bool) -> Result<()> {
    let Some(global) = snapshot
        .desired
        .entries
        .iter()
        .find(|e| e.kind == "prompts" && e.item == "global")
        .cloned()
    else {
        return Ok(());
    };
    let bytes = snapshot
        .files
        .get(&global.path)
        .context("global contract bytes are missing")?
        .clone();
    if bytes.iter().all(u8::is_ascii_whitespace)
        || bytes.len() > crate::harness_contract::MAX_CONTRACT_BYTES
    {
        bail!("global contract exceeds native instruction limits or is empty");
    }
    let destinations = if lenient {
        crate::harness_contract::destinations_lenient(&snapshot.files)?
    } else {
        crate::harness_contract::destinations(&snapshot.files)?
    };
    for path in destinations {
        let key = path.to_string_lossy().to_string();
        if let Some(existing) = snapshot.desired.entries.iter().find(|e| e.path == key) {
            if existing.sha256 != global.sha256 {
                bail!("conflicting global contract projection {}", path.display());
            }
            continue;
        }
        let mut entry = global.clone();
        entry.path = key.clone();
        entry.local_projection = true;
        entry.target_id.clear();
        snapshot.target_roots.push(
            path.parent()
                .context("global contract path has no parent")?
                .to_path_buf(),
        );
        snapshot.files.insert(key, bytes.clone());
        snapshot.desired.entries.push(entry);
    }
    snapshot.desired.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(())
}

fn local_target_file() -> Result<PathBuf> {
    Ok(context_state()?.join(TARGETS_FILE))
}

fn default_target_homes(targets: &[ContextTarget]) -> Result<BTreeMap<String, PathBuf>> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let grok_home = std::env::var_os("GROK_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".grok"));
    let gemini_home = std::env::var_os("GEMINI_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".gemini").join("config"));
    let mut homes = BTreeMap::from([
        ("team-machine-global".to_string(), paths::config_dir()?),
        ("claude-global".to_string(), home.join(".claude")),
        ("grok-global".to_string(), grok_home),
        ("gemini-global".to_string(), gemini_home.clone()),
        ("agy-global".to_string(), gemini_home),
    ]);
    homes.insert(
        "codex-global".to_string(),
        std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex")),
    );
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    homes.insert("muse-global".to_string(), xdg.join("muse"));
    homes.insert(
        "opencode-global".to_string(),
        std::env::var_os("OPENCODE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| xdg.join("opencode")),
    );
    homes.insert(
        "pi-global".to_string(),
        std::env::var_os("PI_CODING_AGENT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".pi/agent")),
    );
    homes.insert("fx-global".to_string(), home.join(".fx"));
    // the daemon resolves targets every 5s for its context watch; the runtime
    // snapshot rereads only when a configuration file's stamp moves.
    let engine = crate::config_engine::refresh_runtime_global_snapshot()
        .context("cannot resolve required context account targets: global engine is invalid")?;
    use crate::accounts::{AccountAdapter, AccountConfiguration, AccountProvider};
    let mut account_homes = Vec::new();
    let mut profile_homes = BTreeMap::new();
    for name in engine.configured_provider_names() {
        let provider = AccountProvider::parse(&name)?;
        if provider.adapter() == AccountAdapter::Codex {
            for account in engine.configured_account_names(&provider) {
                let root = PathBuf::from(engine.account_home(&provider, &account)?);
                if let Some(profile) = root.file_name().and_then(|s| s.to_str())
                    && profile.starts_with(".codex-")
                {
                    let id = profile.trim_start_matches('.').to_string();
                    if let Some(previous) = profile_homes.insert(id.clone(), root.clone())
                        && previous != root
                    {
                        bail!("ambiguous native Codex profile target {id}");
                    }
                }
                account_homes.push((format!("codex-{account}"), root));
            }
        }
    }
    for (id, root) in profile_homes {
        homes.entry(id).or_insert(root);
    }
    for target in targets
        .iter()
        .filter(|t| t.harness == "codex" && t.id.starts_with("codex-"))
    {
        homes
            .entry(target.id.clone())
            .or_insert_with(|| home.join(format!(".{}", target.id)));
    }
    homes.extend(account_homes);
    Ok(homes)
}

fn resolved_targets(manifest: &ContextManifest) -> Result<Vec<ResolvedTarget>> {
    resolve_target_declarations(&manifest.targets)
}

fn resolve_target_declarations(targets: &[ContextTarget]) -> Result<Vec<ResolvedTarget>> {
    validate_target_declarations(targets)?;
    let mut homes = default_target_homes(targets)?;
    let declared = targets
        .iter()
        .map(|target| target.id.as_str())
        .collect::<BTreeSet<_>>();
    if let Some(local) = read_json::<Vec<LocalTarget>>(&local_target_file()?)? {
        let mut seen = BTreeSet::new();
        for target in local {
            validate_id("target id", &target.id)?;
            if !declared.contains(target.id.as_str()) {
                bail!(
                    "local target mapping `{}` is not declared in context.toml",
                    target.id
                );
            }
            if !seen.insert(target.id.clone()) {
                bail!("duplicate local target mapping `{}`", target.id);
            }
            if !target.home.is_absolute() {
                bail!("local target {} home must be absolute", target.id);
            }
            homes.insert(target.id, target.home);
        }
    }
    let mut resolved = Vec::with_capacity(targets.len());
    for target in targets.iter().cloned() {
        let Some(home) = homes.get(&target.id).cloned() else {
            if target.required {
                bail!("no local home mapping for context target {}", target.id);
            }
            continue;
        };
        if !home.is_absolute() {
            bail!("local target {} home must be absolute", target.id);
        }
        match fs::symlink_metadata(&home) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!(
                    "context target {} home is a symlink: {}",
                    target.id,
                    home.display()
                )
            }
            Ok(metadata) if !metadata.is_dir() => {
                bail!(
                    "context target {} home is not a directory: {}",
                    target.id,
                    home.display()
                )
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect context target home {}", home.display()));
            }
        }
        resolved.push(ResolvedTarget {
            id: target.id,
            harness: target.harness,
            home,
            required: target.required,
        });
    }
    for (index, left) in resolved.iter().enumerate() {
        for right in resolved.iter().skip(index + 1) {
            if left.home == right.home
                || left.home.starts_with(&right.home)
                || right.home.starts_with(&left.home)
            {
                bail!(
                    "context target homes overlap: {} ({}) and {} ({})",
                    left.id,
                    left.home.display(),
                    right.id,
                    right.home.display()
                );
            }
        }
    }
    Ok(resolved)
}

fn collect_source_files(repo: &Path, source: &Path) -> Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    collect_source_files_inner(repo, source, source, &mut files)?;
    files.sort_by(|a, b| a.relative.cmp(&b.relative));
    Ok(files)
}

fn collect_source_files_inner(
    repo: &Path,
    root: &Path,
    path: &Path,
    output: &mut Vec<SourceFile>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect context source {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!("context source may not contain symlink {}", path.display());
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            collect_source_files_inner(repo, root, &child?.path(), output)?;
        }
        return Ok(());
    }
    if !metadata.is_file() {
        bail!("context source contains a special file {}", path.display());
    }
    let relative_root = root
        .strip_prefix(repo)
        .map_err(|_| anyhow!("source escaped context repository"))?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| anyhow!("source escaped context item"))?
        .to_string_lossy()
        .replace('\\', "/");
    let source = if relative.is_empty() {
        relative_root.to_string_lossy().to_string()
    } else if relative_root.as_os_str().is_empty() {
        relative.clone()
    } else {
        format!(
            "{}/{}",
            relative_root.to_string_lossy().replace('\\', "/"),
            relative
        )
    };
    let source_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if is_forbidden_name(source_name) || source.contains("/.team-machine/") {
        bail!(
            "context source contains prohibited runtime or secret path {}",
            path.display()
        );
    }
    let bytes = read_source(path)?;
    reject_secret_content("context source", &source, &bytes)?;
    #[cfg(unix)]
    let executable = metadata.permissions().mode() & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = false;
    if let Some(commit) = delivery_commit() {
        let entry = committed_entry(repo, &commit, &source)?;
        if (entry.mode == "100755") != executable {
            bail!(
                "context source mode changed during delivery: {}",
                path.display()
            );
        }
    }
    output.push(SourceFile {
        relative,
        bytes,
        source,
        executable,
    });
    Ok(())
}

fn is_swiftpm_scratch_build(path: &Path) -> bool {
    // a packageless `swift build` can create this pair of markers before
    // loading the manifest. matching the shape does not establish provenance.
    if !path.is_dir() {
        return false;
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    let mut count = 0;
    let mut saw_tag = false;
    let mut saw_build_system = false;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => return false,
        };
        let entry_path = entry.path();
        if entry_path.is_dir() {
            return false;
        }
        count += 1;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "CACHEDIR.TAG" {
            let bytes = fs::read(&entry_path).unwrap_or_default();
            saw_tag =
                String::from_utf8_lossy(&bytes).contains("created by (Swift Package Manager)");
        } else if name.starts_with(".buildSystem_") {
            saw_build_system = true;
        } else {
            return false;
        }
    }
    count == 2 && saw_tag && saw_build_system
}

fn is_forbidden_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower == ".git"
        || lower == ".ds_store"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || matches!(
            lower.as_str(),
            "auth.json" | "credentials.json" | "secrets.json" | "token.json" | "tokens.json"
        )
        || lower == "machine.json"
        || lower == "accounts"
        || lower == "sessions"
        || lower == "transport"
}

fn destination_for(
    target: &ResolvedTarget,
    kind: &str,
    item: &str,
    relative: &str,
) -> Result<Option<PathBuf>> {
    validate_relative_path(relative)?;
    let base = match (kind, target.harness.as_str()) {
        ("prompts", "claude") if item == "global" => target.home.join("CLAUDE.md"),
        ("prompts", "codex" | "grok" | "gemini" | "agy" | "muse" | "opencode" | "pi" | "fx")
            if item == "global" =>
        {
            target.home.join("AGENTS.md")
        }
        ("skills", "claude" | "codex" | "grok" | "gemini" | "agy") => {
            target.home.join("skills").join(item)
        }
        ("hooks", "claude" | "codex" | "gemini" | "agy") => target.home.join("hooks").join(item),
        ("hooks", "grok") => return Ok(None),
        ("profiles", "team-machine") => target.home.join("profiles").join(item),
        ("workflows", "team-machine") => target.home.join("workflows").join(item),
        ("policies", "team-machine") if item == "global" => target.home.join("policy.toml"),
        ("config", "team-machine") => target.home.clone(),
        ("prompts" | "skills" | "hooks", "team-machine")
        | (
            "profiles" | "workflows" | "policies" | "config",
            "claude" | "codex" | "grok" | "gemini" | "agy",
        ) => {
            return Ok(None);
        }
        (_, "muse" | "opencode" | "pi" | "fx") => return Ok(None),
        _ => bail!("unsupported context item {kind}/{item}"),
    };
    if relative.is_empty() {
        Ok(Some(base))
    } else if base.extension().is_some() {
        bail!("context item {} is a file but contains nested files", item);
    } else {
        Ok(Some(base.join(relative)))
    }
}

pub fn validate_context(machine: Option<&str>) -> Result<Snapshot> {
    validate_context_with_sets(machine, None)
}

fn validate_context_with_sets(machine: Option<&str>, sets: Option<&[String]>) -> Result<Snapshot> {
    let repo = source_root()?;
    verify_delivery_source()?;
    validate_repository_inventory(&repo)?;
    let snapshot = build_snapshot_with_sets(machine, sets)?;
    validate_snapshot_targets(&snapshot)?;
    let local_machine = machine_id()?;
    // the receiving machine validates the engine with its own installed config.
    if snapshot.desired.machine_id == local_machine {
        validate_snapshot_engine(&snapshot, load_applied_for(&local_machine)?.as_ref())?;
    }
    verify_delivery_source()?;
    Ok(snapshot)
}

fn validate_snapshot_targets(snapshot: &Snapshot) -> Result<()> {
    let mut seen = BTreeSet::new();
    for entry in &snapshot.desired.entries {
        if !seen.insert(entry.path.clone()) {
            bail!("duplicate ownership for {}", entry.path);
        }
        let path = Path::new(&entry.path);
        if snapshot
            .target_harness
            .get(&entry.target_id)
            .is_some_and(|harness| harness == "team-machine")
            && let Some(home) = snapshot.target_ids.get(&entry.target_id)
            && let Ok(relative) = path.strip_prefix(home)
            && crate::home_layout::legacy_config_path(relative)
        {
            bail!(
                "context snapshot {} uses legacy configuration at {}; publish the converted tree on the context writer",
                snapshot.desired.commit,
                relative.display()
            );
        }
        if !path.is_absolute() {
            bail!("snapshot destination {} is not absolute", entry.path);
        }
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            bail!("snapshot destination escapes a target: {}", entry.path);
        }
    }
    Ok(())
}

fn validate_snapshot_engine(snapshot: &Snapshot, old: Option<&AppliedState>) -> Result<()> {
    let state_dir = paths::config_dir()?;
    let candidate = tempfile::tempdir().context("stage candidate context engine")?;
    crate::config_engine::materialize_global_config(&state_dir, candidate.path())?;
    // stage the same additions and removals as apply, retaining local configuration.
    if let Some(old) = old {
        for entry in &old.entries {
            let path = Path::new(&entry.path);
            if !snapshot.files.contains_key(&entry.path)
                && let Ok(relative) = path.strip_prefix(&state_dir)
            {
                let staged = candidate.path().join(relative);
                if staged.exists() {
                    fs::remove_file(&staged)?;
                    remove_empty_parents(&staged, candidate.path(), &mut Vec::new())?;
                }
            }
        }
    }
    for (path, bytes) in &snapshot.files {
        if let Ok(relative) = Path::new(path).strip_prefix(&state_dir) {
            let staged = candidate.path().join(relative);
            ensure_parent_dirs(&staged)?;
            fs::write(staged, bytes)?;
        }
    }
    let mut report = crate::config_engine::load_from_roots(candidate.path(), None);
    // the loader isolates a broken agent definition so unrelated commands keep
    // working (83a9e8a6b), but delivering one is still a refused candidate.
    let broken_agents: Vec<_> = report
        .snapshot
        .iter()
        .flat_map(|snapshot| snapshot.invalid_agents.values().flatten().cloned())
        .collect();
    if report
        .snapshot
        .take()
        .filter(|_| broken_agents.is_empty())
        .is_none()
    {
        report.errors.extend(broken_agents);
        for error in &mut report.errors {
            if let Ok(relative) = error.path.strip_prefix(candidate.path()) {
                error.path = state_dir.join(relative);
            }
        }
        bail!(
            "candidate context engine is invalid:\n{}",
            crate::config_engine::render_config_errors(&report.errors)
        );
    }
    Ok(())
}

fn machine_state_file(kind: &str, machine_id: &str) -> Result<PathBuf> {
    validate_id("machine id", machine_id)?;
    let directory = context_state()?.join(kind);
    fs::create_dir_all(&directory)?;
    Ok(directory.join(format!("{}.json", machine_id)))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).context("serialize context state")?;
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        crate::federation::random_hex(4)
    ));
    let result = (|| -> Result<()> {
        fs::write(&temp, bytes).with_context(|| format!("write {}", temp.display()))?;
        fs::rename(&temp, path).with_context(|| format!("replace {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

thread_local! {
    static DELIVERY_SOURCE: RefCell<Option<DeliveryState>> = const { RefCell::new(None) };
}

struct DeliveryState {
    fd: i32,
    commit: Option<String>,
    repository: PathBuf,
    snapshot: PathBuf,
}

// the exporter holds the ordinary writer lock across generation, publication
// and deployment. children duplicate that descriptor rather than reopening it.
pub(crate) struct DeliverySource {
    _lock: ContextLock,
    _snapshot: Option<tempfile::TempDir>,
}

impl DeliverySource {
    pub(crate) fn enter(
        fd: Option<i32>,
        commit: Option<&str>,
        repository: Option<&Path>,
    ) -> Result<Option<Self>> {
        clear_committed_tree();
        if repository.is_some() && commit.is_none() {
            bail!("an isolated context repository requires an exact source commit");
        }
        let Some(fd) = fd else {
            if commit.is_some() {
                bail!("a pinned context source requires the writer lock");
            }
            return Ok(None);
        };
        if commit.is_some_and(|commit| {
            commit.len() != 40
                || !commit
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        }) {
            bail!("context delivery requires an exact source commit");
        }
        let lock = ContextLock::inherit_git(fd)?;
        let repository = repository.map(Path::to_path_buf).unwrap_or(context_repo()?);
        if let Some(commit) = commit
            && git_head(&repository)? != commit
        {
            bail!("context publication repository moved from its exact source commit {commit}");
        }
        let snapshot = if let Some(commit) = commit {
            let temporary = tempfile::tempdir().context("create committed context snapshot")?;
            let repo = temporary.path().join("context");
            let output = tm_machine::git::command("git")
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "clone",
                    "--quiet",
                    "--no-checkout",
                    "--",
                ])
                .arg(&repository)
                .arg(&repo)
                .output()
                .context("clone committed context snapshot")?;
            if !output.status.success() {
                bail!(
                    "clone committed context snapshot: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            git(&repo, &["checkout", "--quiet", "--detach", commit])?;
            Some(temporary)
        } else {
            None
        };
        DELIVERY_SOURCE.with(|source| {
            *source.borrow_mut() = Some(DeliveryState {
                fd,
                commit: commit.map(str::to_string),
                snapshot: snapshot
                    .as_ref()
                    .map_or_else(|| repository.clone(), |dir| dir.path().join("context")),
                repository,
            });
        });
        let guard = Self {
            _lock: lock,
            _snapshot: snapshot,
        };
        verify_delivery_source()?;
        Ok(Some(guard))
    }
}

impl Drop for DeliverySource {
    fn drop(&mut self) {
        DELIVERY_SOURCE.with(|source| *source.borrow_mut() = None);
        clear_committed_tree();
    }
}

fn delivery_commit() -> Option<String> {
    DELIVERY_SOURCE.with(|source| {
        source
            .borrow()
            .as_ref()
            .and_then(|source| source.commit.clone())
    })
}

fn verify_delivery_source() -> Result<()> {
    if let Some(commit) = delivery_commit() {
        let repo = delivery_repository()?;
        if git_head(&repo)? != commit {
            bail!(
                "context publication repository moved from pinned commit {commit}; refusing further delivery"
            );
        }
    }
    Ok(())
}

fn delivery_repository() -> Result<PathBuf> {
    DELIVERY_SOURCE
        .with(|source| {
            source
                .borrow()
                .as_ref()
                .map(|source| source.repository.clone())
        })
        .map(Ok)
        .unwrap_or_else(source_root)
}

/// select an exact committed base in the private publication repository. no
/// checkout, index or branch in the live editing repository is changed.
pub(crate) fn prepare_delivery_publication() -> Result<String> {
    if delivery_commit().is_none() {
        bail!("preparing isolated publication requires a pinned context source");
    }
    let repo = delivery_repository()?;
    if repo.canonicalize()? == context_repo()?.canonicalize()? {
        bail!("preparing publication requires a private context repository");
    }
    let manifest = load_manifest()?;
    let remote = &manifest.git.remote;
    let branch = &manifest.git.branch;
    if remote.is_empty() {
        bail!("isolated context delivery requires a publication remote");
    }
    // fetch into an explicit ref: a nonstandard remote refspec must not leave
    // a stale tracking tip deciding which committed inputs are published.
    let reference = "refs/team-machine/context-publication-base";
    git(
        &repo,
        &[
            "fetch",
            remote,
            &format!("+refs/heads/{branch}:{reference}"),
        ],
    )?;
    let published = git(&repo, &["rev-parse", reference])?;
    let editing = git_head(&repo)?;
    if git_is_ancestor(&repo, &editing, &published)? {
        return Ok(published);
    }
    if git_is_ancestor(&repo, &published, &editing)? {
        return Ok(editing);
    }
    bail!(
        "context editing history diverged from published {published}; preserve edits, then fetch and reconcile the editing checkout before delivery"
    )
}

fn read_source(path: &Path) -> Result<Vec<u8>> {
    let actual = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if let Some(commit) = delivery_commit() {
        let repo = context_repo()?;
        let relative = path
            .strip_prefix(&repo)
            .context("context source escaped repository")?;
        let key = relative.to_string_lossy().replace('\\', "/");
        let entry = committed_entry(&repo, &commit, &key)?;
        if git_blob_id(&actual, &entry.sha)? != entry.sha {
            bail!("context source changed during delivery: {}", path.display());
        }
        return Ok(actual);
    }
    Ok(actual)
}

pub(crate) struct ContextLock {
    _file: fs::File,
}

impl ContextLock {
    pub(crate) fn acquire(name: &str) -> Result<Self> {
        if name == "git"
            && let Some(fd) =
                DELIVERY_SOURCE.with(|source| source.borrow().as_ref().map(|source| source.fd))
        {
            return Self::inherit_git(fd);
        }
        let path = context_state()?.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("open context lock {}", path.display()))?;
        #[cfg(unix)]
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("lock context state {}", path.display()));
        }
        Ok(Self { _file: file })
    }

    /// like `acquire`, but a contended lock is waited out in announced steps:
    /// a launch that waits on a long `tm context apply` keeps its startup
    /// handshake alive instead of reading as a silent child, and a holder that
    /// never lets go fails naming the lock rather than hanging.
    pub(crate) fn acquire_announcing(name: &str, ceiling: std::time::Duration) -> Result<Self> {
        let path = context_state()?.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("open context lock {}", path.display()))?;
        #[cfg(unix)]
        {
            let started = std::time::Instant::now();
            let mut last_note = None;
            loop {
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    return Ok(Self { _file: file });
                }
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::WouldBlock {
                    return Err(error)
                        .with_context(|| format!("lock context state {}", path.display()));
                }
                if started.elapsed() >= ceiling {
                    bail!(
                        "context lock {} is still held after {:?}; another `tm context` command is running",
                        path.display(),
                        started.elapsed()
                    );
                }
                if last_note.is_none_or(|at: std::time::Instant| at.elapsed().as_secs() >= 2) {
                    crate::note!(
                        "waiting for context lock {name} ({}s)",
                        started.elapsed().as_secs()
                    );
                    last_note = Some(std::time::Instant::now());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        #[cfg(not(unix))]
        {
            let _ = ceiling;
            Ok(Self { _file: file })
        }
    }

    fn inherit_git(fd: i32) -> Result<Self> {
        #[cfg(unix)]
        {
            if fd < 0 || unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
                bail!("context writer lock descriptor is closed");
            }
            let file = fs::File::from(unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?);
            let actual = file.metadata()?;
            let expected = fs::metadata(context_state()?.join("git.lock"))?;
            if actual.dev() != expected.dev() || actual.ino() != expected.ino() || !actual.is_file()
            {
                bail!("context writer lock descriptor names the wrong file");
            }
            // the CLI may spawn helpers; none may retain the writer's descriptor.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("isolate inherited context writer lock");
            }
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("acquire inherited context writer lock");
            }
            // closing a duplicate keeps the parent's lock; LOCK_UN would release it.
            Ok(Self { _file: file })
        }
        #[cfg(not(unix))]
        bail!("inherited context writer locks require Unix (descriptor {fd})");
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

pub fn load_applied() -> Result<Option<AppliedState>> {
    load_applied_for(&machine_id()?)
}

pub(crate) fn migrate_config_ownership(
    root: &Path,
    destinations: &BTreeMap<PathBuf, Vec<PathBuf>>,
    legacy_hashes: &BTreeMap<PathBuf, String>,
) -> Result<()> {
    let machine_path = root.join("machine.json");
    let Some(identity) = read_json::<serde_json::Value>(&machine_path)? else {
        return Ok(());
    };
    let Some(id) = identity.get("id").and_then(serde_json::Value::as_str) else {
        bail!("missing machine id in {}", machine_path.display());
    };
    let _lock = ContextLock::acquire("apply")?;
    let applied_path = machine_state_file("applied", id)?;
    let Some(mut applied) = read_json::<AppliedState>(&applied_path)? else {
        return Ok(());
    };
    let old = entries_by_path(&applied.entries);
    let mut new = old.clone();
    for (destination, sources) in destinations {
        let destination = root.join(destination);
        let key = destination.to_string_lossy().into_owned();
        if old.contains_key(&key) {
            continue;
        }
        let tracked = sources
            .iter()
            .map(|source| {
                let original = root.join(source);
                let entry = old.get(original.to_string_lossy().as_ref())?;
                (legacy_hashes.get(source)? == &entry.sha256).then_some(entry)
            })
            .collect::<Option<Vec<_>>>();
        let Some(tracked) = tracked else { continue };
        let Some(entry) = tracked.first() else {
            continue;
        };
        let bytes = fs::read(&destination)?;
        let mut entry = (*entry).clone();
        entry.path.clone_from(&key);
        entry.sha256 = sha256_hex(&bytes);
        entry.bytes = bytes.len() as u64;
        entry.executable =
            current_executable(&destination)?.context("migrated context target is not a file")?;
        let base = base_file(&entry)?;
        tm_machine::paths::atomic_write_private(&base, &bytes)?;
        for replaced in tracked {
            new.remove(&replaced.path);
        }
        new.insert(key, entry);
    }
    applied.entries = new.into_values().collect();
    write_json(
        &machine_state_file("ownership", id)?,
        &ownership_records(&applied.entries, &applied.commit),
    )?;
    write_json(&applied_path, &applied)
}

pub fn is_applied_target(path: &Path) -> bool {
    let Ok(Some(applied)) = load_applied() else {
        return false;
    };
    let canonical = fs::canonicalize(path).ok();
    applied.entries.iter().any(|entry| {
        let entry_path = Path::new(&entry.path);
        entry_path == path
            || canonical
                .as_ref()
                .is_some_and(|canon| fs::canonicalize(entry_path).ok().as_ref() == Some(canon))
    })
}

pub(crate) fn edit_tree_path(relative: &Path) -> Result<(PathBuf, bool)> {
    let live = crate::paths::config_dir()?;
    let target = live.join(relative);
    let applied = load_applied()?;
    let managed_source = applied.as_ref().and_then(|state| {
        state
            .entries
            .iter()
            .find(|entry| Path::new(&entry.path) == target)
    });
    let repo = context_repo()?;
    let (root, path, publish_required) = if manifest_path()?.try_exists()? {
        let manifest = load_manifest()?;
        anyhow::ensure!(
            manifest.git.writer_machine.is_empty() || manifest.git.writer_machine == machine_id()?,
            "change this setting on the context writer {}",
            manifest.git.writer_machine
        );
        let source = managed_source.map_or(relative, |entry| Path::new(&entry.source));
        validate_relative_path(source.to_str().context("non-UTF-8 context path")?)?;
        let path = repo.join(source);
        (
            repo,
            path,
            !manifest.git.auto_commit || !manifest.git.auto_deploy,
        )
    } else {
        anyhow::ensure!(
            managed_source.is_none(),
            "change this setting on the context writer"
        );
        (live, target, false)
    };
    if let Some(issue) = destination_parent_issue(&path, &[root])? {
        bail!("cannot edit schedule: {issue}");
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => {
            bail!("schedule is not an ordinary file: {}", path.display())
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    Ok((path, publish_required))
}

pub fn load_desired_for(machine: &str) -> Result<Option<DesiredState>> {
    read_json(&machine_state_file("desired", machine)?)
}

pub fn load_applied_for(machine: &str) -> Result<Option<AppliedState>> {
    read_json(&machine_state_file("applied", machine)?)
}

fn write_desired(desired: &DesiredState) -> Result<()> {
    write_json(
        &machine_state_file("desired", &desired.machine_id)?,
        desired,
    )
}

pub fn record_remote_applied(machine: &str, applied: &AppliedState) -> Result<AppliedState> {
    let _lock = ContextLock::acquire("pending")?;
    let desired = load_desired_for(machine)?
        .with_context(|| format!("no desired context is recorded for machine {machine}"))?;
    if desired.machine_id != machine {
        bail!(
            "desired context for {machine} names machine {}",
            desired.machine_id
        );
    }
    if desired.commit != applied.commit {
        bail!(
            "machine {machine} acknowledged context {}, expected {}",
            applied.commit,
            desired.commit
        );
    }
    if applied.machine_id != machine || applied.selected_sets != desired.selected_sets {
        bail!("machine {machine} acknowledged the wrong context selection");
    }
    let canonical = |entry: &SnapshotEntry| {
        (
            entry.target_id.clone(),
            entry.source.clone(),
            entry.sha256.clone(),
            entry.kind.clone(),
            entry.item.clone(),
            entry.set.clone(),
            entry.executable,
            entry.bytes,
        )
    };
    let mut expected = desired
        .entries
        .iter()
        .filter(|e| !e.local_projection)
        .map(canonical)
        .collect::<Vec<_>>();
    let mut reported = applied
        .entries
        .iter()
        .filter(|e| !e.local_projection)
        .map(canonical)
        .collect::<Vec<_>>();
    expected.sort();
    reported.sort();
    if expected != reported {
        bail!("machine {machine} omitted or changed a required context target receipt");
    }
    let globals = desired
        .entries
        .iter()
        .filter(|e| e.kind == "prompts" && e.item == "global")
        .collect::<Vec<_>>();
    for entry in applied.entries.iter().filter(|e| e.local_projection) {
        if !entry.target_id.is_empty()
            || entry.kind != "prompts"
            || entry.item != "global"
            || !globals.iter().any(|global| {
                global.source == entry.source
                    && global.sha256 == entry.sha256
                    && global.set == entry.set
                    && global.bytes == entry.bytes
                    && !entry.executable
            })
        {
            bail!("machine {machine} acknowledged unauthenticated contract projection");
        }
    }
    write_json(&machine_state_file("applied", machine)?, &applied)?;
    Ok(applied.clone())
}

pub fn known_machine_ids() -> Result<Vec<String>> {
    let mut ids = BTreeSet::new();
    ids.insert(machine_id()?);
    let machine_dir = context_repo()?.join("machines");
    if machine_dir.is_dir() {
        for entry in fs::read_dir(machine_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("toml")
                && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            {
                ids.insert(id.to_string());
            }
        }
    }
    for kind in ["desired", "applied"] {
        let dir = context_state()?.join(kind);
        if dir.is_dir() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                    && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
                {
                    ids.insert(id.to_string());
                }
            }
        }
    }
    Ok(ids.into_iter().collect())
}

fn preflight_cache_path(machine: &str) -> Result<PathBuf> {
    machine_state_file("preflight", machine)
}

fn metadata_fingerprint(path: &Path) -> Result<String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok("symlink".to_string()),
        Ok(metadata) if metadata.is_file() => {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            #[cfg(unix)]
            let mode = metadata.permissions().mode() & 0o777;
            #[cfg(not(unix))]
            let mode = 0;
            Ok(format!("file:{}:{modified}:{mode:o}", metadata.len()))
        }
        Ok(_) => Ok("non-file".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("missing".to_string()),
        Err(error) => Err(error).with_context(|| format!("inspect metadata {}", path.display())),
    }
}

fn write_preflight_cache(status: &ContextStatus) -> Result<()> {
    let entries = load_applied_for(&status.machine_id)?
        .map(|applied| {
            applied
                .entries
                .into_iter()
                .map(|entry| {
                    Ok(PreflightEntry {
                        metadata: metadata_fingerprint(Path::new(&entry.path))?,
                        path: entry.path,
                        sha256: entry.sha256,
                        executable: entry.executable,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?
        .unwrap_or_default();
    let repo = context_repo()?;
    let source_head = git_head(&repo).unwrap_or_default();
    let cache = PreflightCache {
        state: status.state.clone(),
        source_head,
        source_dirty: source_dirty(&repo).unwrap_or(true),
        desired: status.desired.clone(),
        applied: status.applied.clone(),
        entries,
        status: Some(status.clone()),
    };
    write_json(&preflight_cache_path(&status.machine_id)?, &cache)
}

fn refresh_preflight_cache(machine: &str) -> Result<()> {
    let status = status(Some(machine))?;
    write_preflight_cache(&status)
}

/// Return the owner-computed status maintained by the context watcher.
///
/// The daemon mirrors this into the cloud projection every two seconds, so it
/// must not rescan the checkout and every managed target on each sync pass.
/// Older state files are upgraded once by computing and rewriting the cache.
pub fn projected_status() -> Result<ContextStatus> {
    let machine = machine_id()?;
    if let Some(status) = read_json::<PreflightCache>(&preflight_cache_path(&machine)?)?
        .and_then(|cache| cache.status)
        .filter(|status| status.machine_id == machine)
    {
        return Ok(status);
    }
    let status = status(None)?;
    write_preflight_cache(&status)?;
    Ok(status)
}

fn ownership_records(entries: &[SnapshotEntry], commit: &str) -> Vec<OwnershipRecord> {
    entries
        .iter()
        .map(|entry| OwnershipRecord {
            path: entry.path.clone(),
            sha256: entry.sha256.clone(),
            source: entry.source.clone(),
            item: entry.item.clone(),
            set: entry.set.clone(),
            kind: entry.kind.clone(),
            commit: commit.to_string(),
            executable: entry.executable,
        })
        .collect::<Vec<_>>()
}

fn base_dir() -> Result<PathBuf> {
    let path = context_state()?.join("base");
    fs::create_dir_all(&path)?;
    Ok(path)
}

fn base_file(entry: &SnapshotEntry) -> Result<PathBuf> {
    let key = sha256_hex(entry.path.as_bytes());
    Ok(base_dir()?.join(key))
}

fn current_hash(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(Some("symlink".to_string())),
        Ok(metadata) if metadata.is_file() => Ok(Some(sha256_hex(&fs::read(path)?))),
        Ok(_) => Ok(Some("non-file".to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn current_executable(path: &Path) -> Result<Option<bool>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            #[cfg(unix)]
            let executable = metadata.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let executable = false;
            Ok(Some(executable))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn entry_matches(path: &Path, entry: &SnapshotEntry) -> Result<bool> {
    if entry.kind == "prompts"
        && entry.item == "global"
        && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    {
        let metadata = fs::metadata(path)
            .with_context(|| format!("inspect global contract link {}", path.display()))?;
        if !metadata.is_file() {
            bail!("global contract link is not a file: {}", path.display());
        }
        return Ok(sha256_hex(&fs::read(path)?) == entry.sha256
            && metadata.permissions().mode() & 0o111 == 0);
    }
    Ok(
        current_hash(path)?.as_deref() == Some(entry.sha256.as_str())
            && current_executable(path)? == Some(entry.executable),
    )
}

fn entries_by_path(entries: &[SnapshotEntry]) -> BTreeMap<String, SnapshotEntry> {
    entries
        .iter()
        .cloned()
        .map(|entry| (entry.path.clone(), entry))
        .collect()
}

fn matches_git_head_source(repo: &Path, source: &str, actual_hash: &str) -> bool {
    let output = context_git(repo)
        .args(["show", &format!("HEAD:{source}")])
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        return sha256_hex(&output.stdout) == actual_hash;
    }
    false
}

fn is_known_bundle_hash(actual_hash: &str) -> Result<bool> {
    let bundles_dir = context_state()?.join("bundles");
    if !bundles_dir.is_dir() {
        return Ok(false);
    }
    let mut entries = fs::read_dir(bundles_dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect::<Vec<_>>();
    entries.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).ok()));
    for entry in entries.into_iter().take(30) {
        if let Ok(content) = fs::read_to_string(entry.path())
            && content.contains(actual_hash)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_updatable_target(
    path: &Path,
    prior: Option<&SnapshotEntry>,
    target: &SnapshotEntry,
) -> Result<bool> {
    if current_executable(path)? != Some(target.executable) {
        return Ok(false);
    }

    let actual_hash = match current_hash(path)? {
        Some(h) => h,
        None => return Ok(true),
    };
    // an adopted live edit already holds the bytes this deploy writes.
    if actual_hash == target.sha256 {
        return Ok(true);
    }

    if let Ok(repo) = context_repo()
        && repo.is_dir()
        && matches_git_head_source(&repo, &target.source, &actual_hash)
    {
        return Ok(true);
    }

    if let Some(prior_entry) = prior
        && let Ok(base_path) = base_file(prior_entry)
        && current_hash(&base_path)?.as_deref() == Some(actual_hash.as_str())
    {
        return Ok(true);
    }

    if is_known_bundle_hash(&actual_hash)? {
        return Ok(true);
    }

    Ok(false)
}

fn status_drifted_paths(
    applied: &AppliedState,
    desired: Option<&DesiredState>,
) -> Result<Vec<String>> {
    let desired_entries = desired
        .map(|state| entries_by_path(&state.entries))
        .unwrap_or_default();
    let mut drift = Vec::new();
    for entry in &applied.entries {
        let path = Path::new(&entry.path);
        let matches_applied = entry_matches(path, entry)?;
        let matches_desired = desired_entries
            .get(&entry.path)
            .map(|d| entry_matches(path, d))
            .transpose()?
            .unwrap_or(false);
        if !matches_applied && !matches_desired {
            if let Some(desired_entry) = desired_entries.get(&entry.path)
                && is_updatable_target(path, Some(entry), desired_entry)?
            {
                continue;
            }
            if crate::home_layout::parked_by_tree_migration(path, &entry.sha256) {
                continue;
            }
            drift.push(entry.path.clone());
        }
    }
    Ok(drift)
}

fn drifted_paths(applied: &AppliedState, desired: Option<&DesiredState>) -> Result<Vec<String>> {
    status_drifted_paths(applied, desired)
}

pub(crate) fn source_dirty(repo: &Path) -> Result<bool> {
    Ok(!git(repo, &["status", "--porcelain", "--untracked-files=all"])?.is_empty())
}

pub fn is_source_dirty() -> Result<bool> {
    let repo = context_repo()?;
    if !repo.is_dir() || !repo.join(".git").exists() {
        return Ok(false);
    }
    source_dirty(&repo)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitRelation {
    Same,
    LocalAhead,
    RemoteAhead,
    Diverged,
}

fn git_is_ancestor(repo: &Path, older: &str, newer: &str) -> Result<bool> {
    Ok(context_git(repo)
        .args(["merge-base", "--is-ancestor", older, newer])
        .stderr(Stdio::null())
        .status()
        .context("check context Git ancestry")?
        .success())
}

fn remote_relation(repo: &Path, manifest: &ContextManifest) -> Result<Option<GitRelation>> {
    if manifest.git.remote.trim().is_empty() {
        return Ok(None);
    }
    let remote_ref = format!(
        "refs/remotes/{}/{}",
        manifest.git.remote, manifest.git.branch
    );
    let local = git_head(repo)?;
    let remote = match git(repo, &["rev-parse", &remote_ref]) {
        Ok(remote) => remote,
        Err(_) => return Ok(None),
    };
    if local == remote {
        return Ok(Some(GitRelation::Same));
    }
    if git_is_ancestor(repo, &remote, &local)? {
        return Ok(Some(GitRelation::LocalAhead));
    }
    if git_is_ancestor(repo, &local, &remote)? {
        return Ok(Some(GitRelation::RemoteAhead));
    }
    Ok(Some(GitRelation::Diverged))
}

fn prepare_publication(repo: &Path, manifest: &ContextManifest) -> Result<bool> {
    let remote = &manifest.git.remote;
    let branch = &manifest.git.branch;
    let remote_exists = !remote.trim().is_empty()
        && context_git(repo)
            .args(["remote", "get-url", remote])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    if remote_exists {
        git(repo, &["fetch", remote, branch])?;
        if matches!(
            remote_relation(repo, manifest)?,
            Some(GitRelation::RemoteAhead | GitRelation::Diverged)
        ) {
            bail!("context Git publication is not fast-forwardable; run `tm context update`");
        }
    }
    Ok(remote_exists)
}

pub fn status(machine: Option<&str>) -> Result<ContextStatus> {
    let repo = context_repo()?;
    let local_machine = machine_id()?;
    let id = match machine {
        Some(id) => id.to_string(),
        None => local_machine.clone(),
    };
    let mut applied = load_applied_for(&id)?;
    let validation_result = if repo.exists() {
        Some(validate_context(Some(&id)))
    } else {
        None
    };
    let desired = validation_result
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .map(|snapshot| snapshot.desired.clone())
        .or_else(|| load_desired_for(&id).ok().flatten());
    let selected_sets = desired
        .as_ref()
        .map(|state| state.selected_sets.clone())
        .unwrap_or_default();
    let source_dirty =
        repo.is_dir() && repo.join(".git").exists() && source_dirty(&repo).unwrap_or(true);
    let manifest = load_manifest().ok();
    let source_head = repo.is_dir().then(|| git_head(&repo).ok()).flatten();
    let local_source_mismatch = id == local_machine
        && source_head.as_deref() != desired.as_ref().map(|state| state.commit.as_str());
    let local_is_writer = manifest.as_ref().is_none_or(|manifest| {
        manifest.git.writer_machine.is_empty() || manifest.git.writer_machine == local_machine
    });
    let drift = if id == local_machine {
        applied
            .as_ref()
            .map(|applied| status_drifted_paths(applied, desired.as_ref()))
            .transpose()?
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_paths = drift;
    if !repo.exists() {
        let (state, detail) = match (desired.as_ref(), applied.as_ref()) {
            (None, None) => (
                ContextState::Invalid,
                Some("no context checkout or authenticated bundle has been applied".to_string()),
            ),
            (Some(_), None) => (ContextState::DeployPending, None),
            (None, Some(_)) => (
                ContextState::Invalid,
                Some("applied context exists without desired state".to_string()),
            ),
            (Some(_), Some(_)) if !all_paths.is_empty() => (ContextState::TargetDrift, None),
            (Some(desired), Some(applied)) if desired.commit != applied.commit => {
                (ContextState::DeployPending, None)
            }
            (Some(_), Some(_)) => (ContextState::Clean, None),
        };
        return Ok(ContextStatus {
            state: state.as_str().to_string(),
            source: "authenticated-bundle".to_string(),
            desired: desired.as_ref().map(|state| state.commit.clone()),
            applied: applied.as_ref().map(|state| state.commit.clone()),
            machine_id: id,
            selected_sets,
            paths: all_paths,
            detail,
        });
    }
    if let Some(Err(error)) = validation_result {
        let text = format!("{error:#}");
        return Ok(ContextStatus {
            state: ContextState::Invalid.as_str().to_string(),
            source: repo.to_string_lossy().to_string(),
            desired: desired.as_ref().map(|state| state.commit.clone()),
            applied: applied.as_ref().map(|state| state.commit.clone()),
            machine_id: id,
            selected_sets,
            paths: all_paths,
            detail: Some(text),
        });
    }
    let has_conflict = id == local_machine
        && plan(Some(&id))
            .map(|rows| rows.iter().any(|row| row.starts_with("conflict\t")))
            .unwrap_or(false);
    let applied_history_missing = id == local_machine
        && local_is_writer
        && match (source_head.as_deref(), applied.as_ref()) {
            (Some(head), Some(applied)) if head != applied.commit => {
                !git_is_ancestor(&repo, &applied.commit, head).unwrap_or(false)
            }
            _ => false,
        };
    // a file the applied snapshot owns and desired drops is a pending removal,
    // so its presence keeps desired from being recorded as applied.
    let all_match_desired = desired.as_ref().is_some_and(|d| {
        let wanted: BTreeSet<&str> = d.entries.iter().map(|e| e.path.as_str()).collect();
        !d.entries.is_empty()
            && d.entries
                .iter()
                .all(|entry| entry_matches(Path::new(&entry.path), entry).unwrap_or(false))
            && applied.as_ref().is_none_or(|a| {
                a.entries.iter().all(|entry| {
                    wanted.contains(entry.path.as_str()) || !Path::new(&entry.path).exists()
                })
            })
    });
    if id == local_machine
        && all_match_desired
        && !source_dirty
        && !has_conflict
        && !applied_history_missing
        && all_paths.is_empty()
        && let Some(desired_state) = desired.as_ref()
        && applied.as_ref().map(|a| &a.commit) != Some(&desired_state.commit)
    {
        let new_applied = AppliedState {
            format: desired_state.format,
            commit: desired_state.commit.clone(),
            machine_id: desired_state.machine_id.clone(),
            selected_sets: desired_state.selected_sets.clone(),
            entries: desired_state.entries.clone(),
        };
        let _ = write_json(&machine_state_file("applied", &id)?, &new_applied);
        applied = Some(new_applied);
    }
    let state = if id != local_machine && desired.is_none() && applied.is_none() {
        // A peer the writer has never deployed to. Without this it fell through
        // to `Clean` — the remaining arms all describe the writer's own repo or
        // its own targets, so a peer stuck on stale defaults looked up to date.
        // The local machine keeps its own pre-first-apply states, which say
        // something more specific than "never deployed".
        ContextState::NeverDeployed
    } else if source_dirty && !all_paths.is_empty() {
        ContextState::Diverged
    } else if !all_paths.is_empty() {
        ContextState::TargetDrift
    } else if has_conflict {
        ContextState::Conflict
    } else if source_dirty {
        ContextState::SourceDirty
    } else if all_match_desired {
        ContextState::Clean
    } else if desired.as_ref().map(|state| state.commit.as_str())
        != applied.as_ref().map(|state| state.commit.as_str())
        || (local_source_mismatch && local_is_writer)
    {
        ContextState::DeployPending
    } else if local_source_mismatch {
        ContextState::SourceStale
    } else if repo.is_dir() {
        match manifest
            .as_ref()
            .and_then(|manifest| remote_relation(&repo, manifest).ok().flatten())
        {
            Some(GitRelation::RemoteAhead) => ContextState::RemoteAhead,
            Some(GitRelation::Diverged) => ContextState::Diverged,
            Some(GitRelation::LocalAhead) => ContextState::LocalAhead,
            _ => ContextState::Clean,
        }
    } else {
        ContextState::Clean
    };
    let detail = if applied_history_missing {
        applied.as_ref().map(|applied| format!(
            "editing checkout does not contain or cannot verify applied context {}; save and close editor buffers, preserve staged and uncommitted edits, then fetch the published context and review reconciliation before deploying this checkout",
            applied.commit
        ))
    } else {
        None
    };
    Ok(ContextStatus {
        state: state.as_str().to_string(),
        source: repo.to_string_lossy().to_string(),
        desired: desired.as_ref().map(|state| state.commit.clone()),
        applied: applied.as_ref().map(|state| state.commit.clone()),
        machine_id: id,
        selected_sets,
        paths: all_paths,
        detail,
    })
}

/// Reconcile one event batch from the daemon's native file watcher. This is
/// the only automatic writer path: it adopts a designated Claude edit only on
/// the configured writer, then publishes and deploys according to manifest
/// policy. Other drift remains untouched and visible to the operator.
pub(crate) fn reconcile_watched_change_locked() -> Result<ReconcileOutcome> {
    let manifest = load_manifest()?;
    let current_machine = machine_id()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != current_machine {
        let status = status(None)?;
        write_preflight_cache(&status)?;
        return Ok(ReconcileOutcome {
            status,
            published: None,
            applied: None,
        });
    }
    let mut published = None;
    let mut applied = None;
    let mut current = status(None)?;
    // isolated publication may leave the editing checkout behind. never let
    // its watcher undo a published or applied context before reconciliation.
    let repo = source_root()?;
    let head = git_head(&repo)?;
    let applied_commit = load_applied_for(&current_machine)?.map(|state| state.commit);
    let desired_commit = load_desired_for(&current_machine)?.map(|state| state.commit);
    for commit in [applied_commit, desired_commit].into_iter().flatten() {
        if commit != head && !git_is_ancestor(&repo, &commit, &head)? {
            write_preflight_cache(&current)?;
            return Ok(ReconcileOutcome {
                status: current,
                published,
                applied,
            });
        }
    }
    let adoptable_prompt_edit = current.state == ContextState::TargetDrift.as_str()
        && current.paths.len() == 1
        && current.paths[0].ends_with("CLAUDE.md");
    let should_publish = current.state == ContextState::SourceDirty.as_str()
        || adoptable_prompt_edit
        || (manifest.git.auto_push && current.state == ContextState::LocalAhead.as_str());
    if manifest.git.auto_commit && should_publish {
        let commit = publish_with_options_locked(manifest.git.auto_push, None, false)?;
        published = Some(commit);
        current = status(None)?;
    }
    if manifest.git.auto_deploy
        && !is_paused()
        && current.state == ContextState::DeployPending.as_str()
    {
        applied = Some(apply(None)?.commit);
        current = status(None)?;
    }
    write_preflight_cache(&current)?;
    Ok(ReconcileOutcome {
        status: current,
        published,
        applied,
    })
}

fn destination_parent_issue(path: &Path, target_roots: &[PathBuf]) -> Result<Option<String>> {
    let target_root = target_roots
        .iter()
        .find(|root| path.starts_with(root))
        .with_context(|| {
            format!(
                "destination is outside configured targets: {}",
                path.display()
            )
        })?;
    let parent = path.parent().context("destination has no parent")?;
    let relative = parent
        .strip_prefix(target_root)
        .context("destination parent escaped configured target")?;
    let mut current = target_root.clone();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Ok(Some(format!(
                    "destination parent is a symlink: {}",
                    current.display()
                )));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Ok(Some(format!(
                    "destination parent is not a directory: {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect destination parent {}", current.display()));
            }
        }
    }
    Ok(None)
}

fn ensure_not_conflicting(
    path: &Path,
    prior: Option<&SnapshotEntry>,
    target: Option<&SnapshotEntry>,
) -> Result<()> {
    let actual = current_hash(path)?;
    if actual.is_none() {
        return Ok(());
    }
    if let Some(entry) = prior
        && entry_matches(path, entry)?
    {
        return Ok(());
    }
    match (actual, prior) {
        (Some(hash), _) if hash == "symlink" => {
            bail!(
                "conflict: managed destination is a symlink: {}",
                path.display()
            )
        }
        (Some(_), Some(prior_entry)) => {
            if let Some(target_entry) = target
                && is_updatable_target(path, Some(prior_entry), target_entry)?
            {
                return Ok(());
            }
            bail!("target drifted: {}", path.display())
        }
        (Some(_), None) => bail!("conflict: unowned destination exists: {}", path.display()),
        (None, _) => Ok(()),
    }
}

fn ensure_parent_dirs(path: &Path) -> Result<()> {
    let parent = path.parent().context("destination has no parent")?;
    let protected_root = load_manifest().ok().and_then(|manifest| {
        resolved_targets(&manifest)
            .ok()?
            .into_iter()
            .map(|target| target.home)
            .find(|home| path.starts_with(home))
    });
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        if current.exists() {
            if protected_root
                .as_ref()
                .is_some_and(|root| current.starts_with(root))
                && fs::symlink_metadata(&current)?.file_type().is_symlink()
            {
                bail!("destination parent is a symlink: {}", current.display());
            }
            let metadata = fs::symlink_metadata(&current)?;
            if !metadata.is_dir() && !metadata.file_type().is_symlink() {
                bail!(
                    "destination parent is not a directory: {}",
                    current.display()
                );
            }
        } else {
            fs::create_dir(&current).with_context(|| format!("create {}", current.display()))?;
        }
    }
    Ok(())
}

fn atomic_write_with_mode(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    atomic_write_with_permissions(path, bytes, executable, None)
}

fn atomic_write_with_permissions(
    path: &Path,
    bytes: &[u8],
    executable: bool,
    mode: Option<u32>,
) -> Result<()> {
    ensure_parent_dirs(path)?;
    let mode = mode.unwrap_or(if executable { 0o755 } else { 0o644 });
    crate::paths::atomic_write_with_mode(path, bytes, mode)
}

#[derive(Debug)]
struct FileBackup {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
    executable: bool,
    mode: Option<u32>,
    link: Option<PathBuf>,
    directory: Option<fs::Permissions>,
}

fn backup_file(path: &Path, backups: &mut Vec<FileBackup>) -> Result<()> {
    if backups.iter().any(|backup| backup.path == path) {
        return Ok(());
    }
    let mut link = None;
    let (bytes, executable, mode) = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            #[cfg(unix)]
            let mode = Some(metadata.permissions().mode() & 0o7777);
            #[cfg(not(unix))]
            let mode: Option<u32> = None;
            let executable = mode.is_some_and(|mode| mode & 0o111 != 0);
            (Some(fs::read(path)?), executable, mode)
        }
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if !matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("AGENTS.md" | "CLAUDE.md")
            ) {
                bail!("transaction path is a symlink: {}", path.display());
            }
            link = Some(fs::read_link(path)?);
            (None, false, None)
        }
        Ok(_) => bail!("transaction path is not a regular file: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, false, None),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    backups.push(FileBackup {
        path: path.to_path_buf(),
        bytes,
        executable,
        mode,
        link,
        directory: None,
    });
    Ok(())
}

fn rollback_files(backups: &[FileBackup]) -> Result<()> {
    let mut errors = Vec::new();
    for backup in backups.iter().rev() {
        let result = if let Some(permissions) = &backup.directory {
            fs::create_dir_all(&backup.path)
                .and_then(|()| fs::set_permissions(&backup.path, permissions.clone()))
                .map_err(anyhow::Error::from)
        } else if let Some(link) = &backup.link {
            (|| -> Result<()> {
                match fs::remove_file(&backup.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                std::os::unix::fs::symlink(link, &backup.path)?;
                Ok(())
            })()
        } else {
            match backup.bytes.as_deref() {
                Some(bytes) => atomic_write_with_permissions(
                    &backup.path,
                    bytes,
                    backup.executable,
                    backup.mode,
                ),
                None => match fs::remove_file(&backup.path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error.into()),
                },
            }
        };
        if let Err(error) = result {
            errors.push(format!("{}: {error:#}", backup.path.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("rollback failed: {}", errors.join("; "))
    }
}

fn transactional_write(
    path: &Path,
    bytes: &[u8],
    executable: bool,
    backups: &mut Vec<FileBackup>,
) -> Result<()> {
    backup_file(path, backups)?;
    atomic_write_with_mode(path, bytes, executable)
}

// remove empty managed parents before readers reload the installed engine.
// record directories after their files so rollback restores parents first.
fn remove_empty_parents(path: &Path, root: &Path, backups: &mut Vec<FileBackup>) -> Result<()> {
    let mut dir = path.parent();
    while let Some(current) = dir {
        if current == root || !current.starts_with(root) {
            break;
        }
        let metadata = match fs::symlink_metadata(current) {
            Ok(metadata) if metadata.is_dir() => metadata,
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        };
        if fs::remove_dir(current).is_err() {
            break;
        }
        backups.push(FileBackup {
            path: current.to_path_buf(),
            bytes: None,
            executable: false,
            mode: None,
            link: None,
            directory: Some(metadata.permissions()),
        });
        dir = current.parent();
    }
    Ok(())
}

fn transactional_remove(path: &Path, backups: &mut Vec<FileBackup>) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    backup_file(path, backups)?;
    fs::remove_file(path).with_context(|| format!("remove managed file {}", path.display()))
}

pub fn apply(machine: Option<&str>) -> Result<AppliedState> {
    apply_with_review(machine, &[])
}

pub fn apply_with_review(
    machine: Option<&str>,
    reviews: &[ReviewedOverwrite],
) -> Result<AppliedState> {
    apply_selected(machine, reviews, None)
}

pub(crate) fn apply_selected(
    machine: Option<&str>,
    reviews: &[ReviewedOverwrite],
    sets: Option<&[String]>,
) -> Result<AppliedState> {
    require_writer_applied_history()?;
    let snapshot = validate_context_with_sets(machine, sets)?;
    let bundle = create_bundle(&snapshot)?;
    verify_bundle(&bundle)?;
    let _bundle_path = store_bundle(&bundle)?;
    apply_snapshot(snapshot, &bundle.account_files, reviews)
}

/// Apply an authenticated bundle received from the writer. The bundle carries
/// logical target ids and relative paths, so the receiving machine resolves
/// the signed target declarations through its local untracked mappings before
/// any destination is inspected. Peers do not need a context Git checkout.
pub fn apply_bundle_with_review(
    bundle: &ContextBundle,
    reviews: &[ReviewedOverwrite],
) -> Result<AppliedState> {
    verify_bundle(bundle)?;
    let network = crate::federation::Network::load()?
        .context("context bundle apply requires a paired coordinator")?;
    let local_machine = machine_id()?;
    if bundle.machine_id != local_machine {
        bail!(
            "context bundle targets machine {}, but this machine is {}",
            bundle.machine_id,
            local_machine
        );
    }
    let signer_fingerprint = sha256_hex(bundle.signer_public_key.as_bytes());
    if signer_fingerprint != network.trust_fingerprint {
        bail!("context bundle signer is not the paired coordinator");
    }
    let snapshot = snapshot_from_verified_bundle(bundle, true)?;
    let _bundle_path = store_bundle(bundle)?;
    apply_snapshot(snapshot, &bundle.account_files, reviews)
}

/// Canonical Claude harness settings shared by every machine.
///
/// The context repository carries one file,
/// `config/harness-settings/harness/claude-shared.json`, which the normal
/// config sync materializes to `<state>/harness/claude-shared.json` on every
/// machine. Every apply (local or peer bundle) then merges exactly the keys that
/// file holds into `$HOME/.claude/settings.json` and every
/// `$HOME/.ccs/instances/*/settings.json`, overwriting drift and reporting
/// what changed. One path: apply overwrites local edits and says so. A
/// mid-session /config edit lands only in that instance's file, so the next
/// apply replaces it; to keep a change, edit the canonical file, publish, and
/// deploy. All other keys (per-account tuning such as `modelSettings`) and
/// all credential files (`.claude.json`, `.oauth-token`, `.credentials.json`)
/// are never touched.
pub const CLAUDE_SHARED_SETTINGS_RELATIVE: &str = "harness/claude-shared.json";
const CLAUDE_SHARED_SETTINGS_REQUIRED_KEYS: &[&str] =
    &["model", "effortLevel", "autoCompactWindow"];
/// Env keys deleted from every managed settings file on apply. The canonical
/// file carries no `env` at all (rejected below): one setting,
/// `autoCompactWindow`, owns compaction and the percentage override is gone
/// for good.
const CLAUDE_STRIPPED_ENV_KEYS: &[&str] = &["CLAUDE_AUTOCOMPACT_PCT_OVERRIDE"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSyncUpdate {
    pub path: String,
    pub keys: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSyncReport {
    pub commit: String,
    pub machine_id: String,
    pub homes: Vec<String>,
    pub updated: Vec<SettingsSyncUpdate>,
    pub at_ms: u64,
}

fn claude_shared_settings_path() -> Result<PathBuf> {
    Ok(crate::paths::config_dir()?.join(CLAUDE_SHARED_SETTINGS_RELATIVE))
}

pub(crate) fn global_compact_at() -> Result<Option<u64>> {
    let path = claude_shared_settings_path()?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let settings: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    let limit = settings["autoCompactWindow"]
        .as_u64()
        .filter(|limit| *limit > 0)
        .context("global autoCompactWindow must be a positive integer")?;
    Ok(Some(limit))
}

fn load_shared_settings_canonical(
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>> {
    let path = claude_shared_settings_path()?.to_string_lossy().to_string();
    let Some(bytes) = files.get(&path) else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .with_context(|| format!("parse canonical harness settings {path}"))?;
    let map = value
        .as_object()
        .cloned()
        .with_context(|| format!("canonical harness settings {path} must be a JSON object"))?;
    for key in CLAUDE_SHARED_SETTINGS_REQUIRED_KEYS {
        if !map.contains_key(*key) {
            bail!("canonical harness settings {path} is missing shared key `{key}`");
        }
    }
    if map.contains_key("env") {
        bail!("canonical harness settings {path} cannot sync `env`; each account keeps its own");
    }
    if !map["model"].is_string() || !map["effortLevel"].is_string() {
        bail!("canonical harness settings {path} needs string `model` and `effortLevel`");
    }
    if !map["autoCompactWindow"].is_u64() {
        bail!("canonical harness settings {path} needs a positive integer `autoCompactWindow`");
    }
    Ok(Some(map))
}

fn claude_settings_homes() -> Result<Vec<PathBuf>> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let mut homes = vec![home.join(".claude")];
    let instances = home.join(".ccs").join("instances");
    if instances.is_dir() {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&instances)
            .with_context(|| format!("read {}", instances.display()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_dir()
                    && !path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
            })
            .collect();
        dirs.sort();
        homes.extend(dirs);
    }
    Ok(homes)
}

/// Point every instance home's skills at the managed `$HOME/.claude/skills`.
///
/// Instance homes whose `skills` is already a symlink (the ccs shared layout)
/// resolve to the managed directory and need nothing. A home with its own real
/// `skills` directory gets one symlink per managed skill, replacing a stale
/// copy, while skills the managed directory lacks (home-specific links) stay.
/// A link into the managed directory whose skill was dropped is removed.
/// Returns the instance skill paths that changed.
fn link_managed_skills(homes: &[PathBuf]) -> Result<Vec<String>> {
    let user_home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let managed = user_home.join(".claude").join("skills");
    let mut changed = Vec::new();
    // apply removes the managed directory once its last skill is dropped.
    let names: Vec<std::ffi::OsString> = match fs::read_dir(&managed) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .filter(|name| !name.to_string_lossy().starts_with('.'))
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", managed.display())),
    };
    for home in homes
        .iter()
        .filter(|home| *home != &user_home.join(".claude"))
    {
        let skills = home.join("skills");
        match fs::symlink_metadata(&skills) {
            Ok(meta) if meta.file_type().is_symlink() => continue,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&skills)
                    .with_context(|| format!("create {}", skills.display()))?;
            }
            Err(error) => return Err(error).with_context(|| format!("stat {}", skills.display())),
        }
        for entry in fs::read_dir(&skills).with_context(|| format!("read {}", skills.display()))? {
            let link = entry?.path();
            let dangling = fs::read_link(&link)
                .is_ok_and(|target| target.starts_with(&managed) && !target.exists());
            if dangling {
                fs::remove_file(&link).with_context(|| format!("unlink {}", link.display()))?;
                changed.push(link.to_string_lossy().to_string());
            }
        }
        for name in &names {
            let link = skills.join(name);
            let target = managed.join(name);
            if fs::read_link(&link).is_ok_and(|current| current == target) {
                continue;
            }
            match fs::symlink_metadata(&link) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&link),
                Ok(_) => fs::remove_file(&link),
                Err(_) => Ok(()),
            }
            .with_context(|| format!("replace {}", link.display()))?;
            std::os::unix::fs::symlink(&target, &link)
                .with_context(|| format!("link {}", link.display()))?;
            changed.push(link.to_string_lossy().to_string());
        }
    }
    Ok(changed)
}

fn merge_shared_settings(
    home: &Path,
    canonical: &serde_json::Map<String, serde_json::Value>,
    backups: &mut Vec<FileBackup>,
) -> Result<Option<SettingsSyncUpdate>> {
    let path = home.join("settings.json");
    let created = !path.exists();
    #[cfg(unix)]
    let prior_mode = fs::symlink_metadata(&path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.permissions().mode() & 0o777);
    let existing: serde_json::Map<String, serde_json::Value> = match fs::read(&path) {
        Ok(bytes) => {
            let value: serde_json::Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?;
            value
                .as_object()
                .cloned()
                .with_context(|| format!("{} must be a JSON object", path.display()))?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let mut merged = existing.clone();
    let mut changed = Vec::new();
    for (key, want) in canonical {
        if merged.get(key) != Some(want) {
            merged.insert(key.clone(), want.clone());
            changed.push(key.clone());
        }
    }
    // an instance home (CLAUDE_CONFIG_DIR under ~/.ccs) loads its own global
    // CLAUDE.md, and claude's upward project walk loads ~/.claude/CLAUDE.md a
    // second time as project memory; exclude that walked-up copy.
    if let Some(global) = home
        .parent()
        .filter(|instances| instances.ends_with(".ccs/instances"))
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(|user_home| {
            user_home
                .join(".claude/CLAUDE.md")
                .to_string_lossy()
                .to_string()
        })
    {
        let excludes = merged
            .entry("claudeMdExcludes")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if !excludes.is_array() {
            *excludes = serde_json::Value::Array(Vec::new());
        }
        let list = excludes
            .as_array_mut()
            .expect("claudeMdExcludes is an array");
        if !list
            .iter()
            .any(|entry| entry.as_str() == Some(global.as_str()))
        {
            list.push(serde_json::Value::String(global));
            changed.push("claudeMdExcludes".to_string());
        }
    }
    let mut removed = Vec::new();
    if let Some(env) = merged.get_mut("env").and_then(|env| env.as_object_mut()) {
        for key in CLAUDE_STRIPPED_ENV_KEYS {
            if env.remove(*key).is_some() {
                removed.push(format!("env.{key}"));
            }
        }
    }
    if changed.is_empty() && removed.is_empty() {
        return Ok(None);
    }
    let mut bytes =
        serde_json::to_vec_pretty(&merged).context("serialize merged harness settings")?;
    bytes.push(b'\n');
    backup_file(&path, backups)?;
    atomic_write_with_mode(&path, &bytes, false)?;
    #[cfg(unix)]
    if let Some(mode) = prior_mode
        && mode != 0o644
    {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("restore mode on {}", path.display()))?;
    }
    Ok(Some(SettingsSyncUpdate {
        path: path.to_string_lossy().to_string(),
        keys: changed,
        removed,
        created,
    }))
}

const CODEX_SHARED_SETTINGS_RELATIVE: &str = "harness/codex-shared.toml";

#[derive(Deserialize)]
struct CodexSharedSettings {
    agents: CodexSharedAgents,
    features: CodexSharedFeatures,
}

#[derive(Deserialize)]
struct CodexSharedAgents {
    enabled: bool,
}

#[derive(Deserialize)]
struct CodexSharedFeatures {
    multi_agent: bool,
}

fn parse_codex_shared_settings(bytes: &[u8]) -> Result<CodexSharedSettings> {
    toml::from_str(std::str::from_utf8(bytes).context("codex shared settings are not UTF-8")?)
        .context(
            "codex shared settings require only boolean agents.enabled and features.multi_agent",
        )
}

fn codex_settings_homes(snapshot: &Snapshot) -> Result<BTreeSet<PathBuf>> {
    use crate::accounts::{AccountAdapter, AccountConfiguration, AccountProvider};

    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let mut homes = BTreeSet::from([home.join(".codex")]);
    homes.extend(snapshot.codex_homes.iter().cloned());
    if let Some(path) = std::env::var_os("CODEX_HOME") {
        homes.insert(PathBuf::from(path));
    }
    // read the global engine after its new files are installed in this transaction.
    let report = crate::config_engine::load_from_roots(&paths::config_dir()?, None);
    let engine = report.snapshot.with_context(|| {
        format!(
            "cannot enumerate Codex account homes: global engine is invalid:\n{}",
            crate::config_engine::render_config_errors(&report.errors)
        )
    })?;
    for name in engine.configured_provider_names() {
        let provider = AccountProvider::parse(&name)?;
        if provider.adapter() == AccountAdapter::Codex {
            for account in engine.configured_account_names(&provider) {
                homes.insert(PathBuf::from(engine.account_home(&provider, &account)?));
            }
        }
    }
    for path in crate::harness_contract::destinations(&snapshot.files)? {
        if path.file_name().and_then(|n| n.to_str()) == Some("AGENTS.md")
            && path.parent().is_some_and(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".codex"))
            })
        {
            homes.insert(
                path.parent()
                    .context("Codex contract has no parent")?
                    .to_path_buf(),
            );
        }
    }
    if homes.iter().any(|home| !home.is_absolute()) {
        bail!("Codex settings homes must be absolute paths");
    }
    Ok(homes)
}

fn codex_settings_files(home: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![home.join("config.toml")];
    match fs::read_dir(home) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let kind = entry.file_type()?;
                if entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".config.toml")
                    && (kind.is_file() || kind.is_symlink())
                {
                    files.push(entry.path());
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("read {}", home.display())),
    }
    // base config first, then each existing named profile deterministically.
    files[1..].sort();
    Ok(files)
}

fn merge_codex_shared_settings(
    path: &Path,
    canonical: &CodexSharedSettings,
    backups: &mut Vec<FileBackup>,
) -> Result<Option<SettingsSyncUpdate>> {
    // backup also rejects symlinks and non-files before parsing or writing.
    backup_file(path, backups)?;
    let created = !path.exists();
    let mut config: toml::Value = match fs::read_to_string(path) {
        Ok(raw) => raw
            .parse()
            .with_context(|| format!("parse {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new().into(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let agents = config
        .as_table_mut()
        .context("codex config must be a table")?
        .entry("agents")
        .or_insert_with(|| toml::Table::new().into())
        .as_table_mut()
        .with_context(|| format!("{}.agents must be a table", path.display()))?;
    let mut changed = Vec::new();
    if agents.get("enabled").and_then(toml::Value::as_bool) != Some(canonical.agents.enabled) {
        agents.insert("enabled".to_string(), canonical.agents.enabled.into());
        changed.push("agents.enabled".to_string());
    }
    let features = config
        .as_table_mut()
        .context("codex config must be a table")?
        .entry("features")
        .or_insert_with(|| toml::Table::new().into())
        .as_table_mut()
        .with_context(|| format!("{}.features must be a table", path.display()))?;
    if features.get("multi_agent").and_then(toml::Value::as_bool)
        != Some(canonical.features.multi_agent)
    {
        features.insert(
            "multi_agent".to_string(),
            canonical.features.multi_agent.into(),
        );
        changed.push("features.multi_agent".to_string());
    }
    if changed.is_empty() {
        return Ok(None);
    }
    let bytes = toml::to_string(&config).context("serialize codex settings")?;
    let mode = backups
        .iter()
        .find(|backup| backup.path == path)
        .and_then(|backup| backup.mode);
    atomic_write_with_permissions(path, bytes.as_bytes(), false, Some(mode.unwrap_or(0o600)))?;
    Ok(Some(SettingsSyncUpdate {
        path: path.to_string_lossy().to_string(),
        keys: changed,
        removed: Vec::new(),
        created,
    }))
}

fn snapshot_from_verified_bundle(bundle: &ContextBundle, lenient: bool) -> Result<Snapshot> {
    let targets = resolve_target_declarations(&bundle.targets)?;
    let target_roots = targets
        .iter()
        .map(|target| target.home.clone())
        .collect::<Vec<_>>();
    let target_ids = targets
        .iter()
        .map(|target| (target.id.clone(), target.home.clone()))
        .collect();
    let mut entries = BTreeMap::new();
    let mut files = BTreeMap::new();
    for target_file in &bundle.target_files {
        validate_id("target id", &target_file.target_id)?;
        validate_relative_path(&target_file.relative_path)?;
        let Some(target) = targets
            .iter()
            .find(|target| target.id == target_file.target_id)
        else {
            let declaration = bundle
                .targets
                .iter()
                .find(|target| target.id == target_file.target_id)
                .context("verified bundle target declaration disappeared")?;
            if declaration.required {
                bail!(
                    "bundle references unavailable required target {}",
                    target_file.target_id
                );
            }
            continue;
        };
        let bytes = BASE64
            .decode(&target_file.bytes)
            .context("decode context bundle file")?;
        if sha256_hex(&bytes) != target_file.sha256 {
            bail!(
                "context bundle file hash mismatch for {}/{}",
                target_file.target_id,
                target_file.relative_path
            );
        }
        let path = target.home.join(&target_file.relative_path);
        let path_string = path.to_string_lossy().to_string();
        if entries.contains_key(&path_string) {
            bail!("context bundle contains duplicate destination {path_string}");
        }
        entries.insert(
            path_string.clone(),
            SnapshotEntry {
                target_id: target.id.clone(),
                local_projection: false,
                path: path_string.clone(),
                sha256: target_file.sha256.clone(),
                source: target_file.source.clone(),
                item: target_file.item.clone(),
                set: target_file.set.clone(),
                kind: target_file.kind.clone(),
                bytes: bytes.len() as u64,
                executable: target_file.executable,
            },
        );
        files.insert(path_string, bytes);
    }
    let mut snapshot = Snapshot {
        desired: DesiredState {
            format: 1,
            commit: bundle.commit.clone(),
            machine_id: bundle.machine_id.clone(),
            selected_sets: bundle.selected_sets.clone(),
            entries: entries.into_values().collect(),
        },
        files,
        target_roots,
        target_ids,
        codex_homes: targets
            .iter()
            .filter(|target| target.harness == "codex")
            .map(|target| target.home.clone())
            .collect(),
        target_harness: targets
            .iter()
            .map(|target| (target.id.clone(), target.harness.clone()))
            .collect(),
    };
    project_contract(&mut snapshot, lenient)?;
    validate_snapshot_targets(&snapshot)?;
    Ok(snapshot)
}

fn apply_snapshot(
    snapshot: Snapshot,
    account_files: &[BundleAccountFile],
    reviews: &[ReviewedOverwrite],
) -> Result<AppliedState> {
    let _lock = ContextLock::acquire("apply")?;
    let old = load_applied_for(&snapshot.desired.machine_id)?;
    let old_entries = old
        .as_ref()
        .map(|state| entries_by_path(&state.entries))
        .unwrap_or_default();
    let new_entries = entries_by_path(&snapshot.desired.entries);
    let mut reviewed_paths = Vec::with_capacity(reviews.len());
    for review in reviews {
        let trimmed = review.target.trim_matches('\'').trim_matches('"');
        let (target_id, relative) = trimmed
            .split_once('/')
            .context("reviewed target must be TARGET_ID/relative/path")?;
        validate_id("reviewed target id", target_id)?;
        validate_portable_path("reviewed target path", relative)?;
        let root = snapshot
            .target_ids
            .get(target_id)
            .with_context(|| format!("unknown reviewed target {target_id}"))?;
        let path = root.join(relative);
        let path_str = path.to_string_lossy();
        if !new_entries.contains_key(path_str.as_ref())
            && !old_entries.contains_key(path_str.as_ref())
        {
            bail!(
                "reviewed target is not selected in this deployment: {}",
                review.target
            );
        }
        if review.observed_sha256.len() != 64
            || !review
                .observed_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            bail!("reviewed sha256 must be a 64-character hexadecimal digest");
        }
        if review.approved_by.is_empty() {
            bail!("review approver is missing");
        }
        if reviewed_paths.contains(&path) {
            bail!("reviewed target is listed twice: {}", review.target);
        }
        reviewed_paths.push(path);
    }
    // the review whose exact bytes and path match a destination, if any
    let matching_review = |path: &str, actual: Option<&str>| -> Option<usize> {
        reviewed_paths
            .iter()
            .position(|reviewed| reviewed == Path::new(path))
            .filter(|&index| actual == Some(reviews[index].observed_sha256.as_str()))
    };
    let mut used_reviews = vec![false; reviews.len()];
    for (path, entry) in &new_entries {
        if let Some(issue) = destination_parent_issue(Path::new(path), &snapshot.target_roots)? {
            bail!("conflict: {issue}");
        }
        if !entry_matches(Path::new(path), entry)? {
            let prior = old_entries.get(path);
            let actual = current_hash(Path::new(path))?;
            let prior_drifted = prior
                .map(|prior| entry_matches(Path::new(path), prior).map(|matches| !matches))
                .transpose()?
                .unwrap_or(false);
            // an unowned destination has no prior entry to drift from; the
            // reviewed hash alone pins the exact bytes being replaced.
            let reviewable = prior_drifted || prior.is_none();
            let matched = matching_review(path, actual.as_deref()).filter(|_| reviewable);
            if let Some(index) = matched {
                used_reviews[index] = true;
            } else if prior.is_none() && crate::home_layout::migrated_tree_path(Path::new(path)) {
                // this machine's own tree migration wrote it; the published tree replaces it
            } else if let Err(error) = ensure_not_conflicting(Path::new(path), prior, Some(entry)) {
                return Err(deploy_conflict_error(
                    &snapshot,
                    path,
                    prior.cloned(),
                    error,
                ));
            }
        }
        if let Some(bytes) = snapshot.files.get(path) {
            if sha256_hex(bytes) != entry.sha256 {
                bail!("snapshot hash changed while building {}", entry.source);
            }
        } else {
            bail!("snapshot is missing bytes for {path}");
        }
    }
    for (path, entry) in &old_entries {
        if !new_entries.contains_key(path) {
            let actual = current_hash(Path::new(path))?;
            let prior_drifted = !entry_matches(Path::new(path), entry)?;
            let matched = matching_review(path, actual.as_deref()).filter(|_| prior_drifted);
            if let Some(index) = matched {
                used_reviews[index] = true;
            } else if let Err(error) = ensure_not_conflicting(Path::new(path), Some(entry), None) {
                return Err(deploy_conflict_error(
                    &snapshot,
                    path,
                    Some(entry.clone()),
                    error,
                ));
            }
        }
    }
    if let Some(index) = used_reviews.iter().position(|used| !used) {
        bail!(
            "reviewed target {} has no matching drift; run `tm context deploy --machine {}` without a review",
            reviews[index].target,
            snapshot.desired.machine_id
        );
    }

    validate_snapshot_engine(&snapshot, old.as_ref())?;

    // the first apply has no previous deployment to differ from. old bytes
    // come from the base copies, which the transaction below replaces.
    let changes = if old.is_some() {
        let harness_of = |entry: &SnapshotEntry| {
            snapshot
                .target_harness
                .get(&entry.target_id)
                .cloned()
                .unwrap_or_default()
        };
        let mut changes = Vec::new();
        for (path, entry) in &new_entries {
            let prior = old_entries.get(path);
            if prior.is_some_and(|prior| prior.sha256 == entry.sha256) {
                continue;
            }
            changes.push(context_notice::ContextChange {
                path: path.clone(),
                target_harness: harness_of(entry),
                broadcast: entry.local_projection,
                kind: entry.kind.clone(),
                item: entry.item.clone(),
                before: prior.and_then(|prior| fs::read(base_file(prior).ok()?).ok()),
                after: snapshot.files.get(path).cloned(),
            });
        }
        for (path, entry) in &old_entries {
            if !new_entries.contains_key(path) {
                changes.push(context_notice::ContextChange {
                    path: path.clone(),
                    target_harness: harness_of(entry),
                    broadcast: entry.local_projection,
                    kind: entry.kind.clone(),
                    item: entry.item.clone(),
                    before: None,
                    after: None,
                });
            }
        }
        changes
    } else {
        Vec::new()
    };

    let applied = AppliedState {
        format: 1,
        commit: snapshot.desired.commit.clone(),
        machine_id: snapshot.desired.machine_id.clone(),
        selected_sets: snapshot.desired.selected_sets.clone(),
        entries: snapshot.desired.entries.clone(),
    };
    let desired_path = machine_state_file("desired", &snapshot.desired.machine_id)?;
    let applied_path = machine_state_file("applied", &applied.machine_id)?;
    let ownership_path = machine_state_file("ownership", &applied.machine_id)?;
    let desired_bytes =
        serde_json::to_vec_pretty(&snapshot.desired).context("serialize desired context state")?;
    let applied_bytes =
        serde_json::to_vec_pretty(&applied).context("serialize applied context state")?;
    let ownership_bytes =
        serde_json::to_vec_pretty(&ownership_records(&applied.entries, &applied.commit))
            .context("serialize context ownership state")?;

    let mut backups = Vec::new();
    let mut account_swap = None;
    let result = (|| -> Result<SettingsSyncReport> {
        for (path, bytes) in &snapshot.files {
            let entry = new_entries
                .get(path)
                .with_context(|| format!("snapshot entry is missing for {path}"))?;
            if !entry_matches(Path::new(path), entry)? {
                transactional_write(Path::new(path), bytes, entry.executable, &mut backups)?;
            }
        }
        let state_dir = paths::state_dir()?;
        for path in old_entries.keys() {
            if !new_entries.contains_key(path) {
                let path = Path::new(path);
                transactional_remove(path, &mut backups)?;
                // prune up to the entry's own target home, so a dropped skill
                // under ~/.claude/skills leaves no empty directory behind.
                let root = snapshot
                    .target_roots
                    .iter()
                    .chain([&state_dir])
                    .filter(|root| path.starts_with(root))
                    .max_by_key(|root| root.components().count());
                if let Some(root) = root {
                    remove_empty_parents(path, root, &mut backups)?;
                }
            }
        }
        for entry in &snapshot.desired.entries {
            let base = base_file(entry)?;
            if let Some(bytes) = snapshot.files.get(&entry.path) {
                transactional_write(&base, bytes, false, &mut backups)?;
            }
        }
        transactional_write(&desired_path, &desired_bytes, false, &mut backups)?;
        transactional_write(&applied_path, &applied_bytes, false, &mut backups)?;
        transactional_write(&ownership_path, &ownership_bytes, false, &mut backups)?;
        for review in reviews {
            let path = context_state()?.join("overwrites").join(format!(
                "{}-{}.json",
                crate::session::now_ms(),
                crate::federation::random_hex(4)
            ));
            ensure_parent_dirs(&path)?;
            let record = serde_json::json!({
                "machine_id": snapshot.desired.machine_id,
                "commit": snapshot.desired.commit,
                "target": review.target,
                "observed_sha256": review.observed_sha256,
                "approved_by": review.approved_by,
                "authenticated_as": review.authenticated_as,
                "at_ms": crate::session::now_ms(),
            });
            transactional_write(
                &path,
                &serde_json::to_vec_pretty(&record)?,
                false,
                &mut backups,
            )?;
        }
        account_swap = Some(crate::account_credentials::install_context_bundle(
            account_files,
        )?);
        let machine_id = snapshot.desired.machine_id.clone();
        let mut homes = claude_settings_homes()?;
        let mut updated = Vec::new();
        if let Some(canonical) = load_shared_settings_canonical(&snapshot.files)? {
            for home in &homes {
                if let Some(update) = merge_shared_settings(home, &canonical, &mut backups)? {
                    updated.push(update);
                }
            }
        }
        for link in link_managed_skills(&homes)? {
            eprintln!("skills sync: updated {link}");
        }
        let codex_canonical = paths::config_dir()?
            .join(CODEX_SHARED_SETTINGS_RELATIVE)
            .to_string_lossy()
            .to_string();
        if let Some(bytes) = snapshot.files.get(&codex_canonical) {
            let canonical = parse_codex_shared_settings(bytes)?;
            for home in codex_settings_homes(&snapshot)? {
                for path in codex_settings_files(&home)? {
                    if let Some(update) =
                        merge_codex_shared_settings(&path, &canonical, &mut backups)?
                    {
                        updated.push(update);
                    }
                }
                homes.push(home);
            }
        }
        let report = SettingsSyncReport {
            commit: snapshot.desired.commit.clone(),
            machine_id: machine_id.clone(),
            homes: homes
                .iter()
                .map(|home| home.to_string_lossy().to_string())
                .collect(),
            updated,
            at_ms: crate::session::now_ms(),
        };
        let report_bytes =
            serde_json::to_vec_pretty(&report).context("serialize settings sync report")?;
        transactional_write(
            &machine_state_file("settings-sync", &machine_id)?,
            &report_bytes,
            false,
            &mut backups,
        )?;
        Ok(report)
    })();
    match result {
        Ok(report) => {
            if let Err(error) = crate::account_credentials::reconcile_installed_snapshots_locked(
                account_swap.as_ref().and_then(|swap| swap.previous_store()),
            ) {
                eprintln!("account credential restore: {error:#}");
            }
            if let Some(swap) = account_swap.take()
                && let Err(error) = swap.commit()
            {
                eprintln!("account credential cleanup: {error:#}");
            }
            if let Err(error) = refresh_preflight_cache(&applied.machine_id) {
                eprintln!("context cache refresh: {error:#}");
            }
            // the deploy is committed; a failed note must not fail it.
            let commit_summary = context_commit_summary(&applied.commit);
            if let Err(error) =
                context_notice::notify(&applied.commit, commit_summary.as_deref(), &changes)
            {
                eprintln!("context notice: {error:#}");
            }
            for update in &report.updated {
                let mut detail = update.keys.join(", ");
                if !update.removed.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str("; ");
                    }
                    detail.push_str(&format!("removed {}", update.removed.join(", ")));
                }
                eprintln!(
                    "settings sync: {} updated ({}){}",
                    update.path,
                    detail,
                    if update.created { " [created]" } else { "" }
                );
            }
            eprintln!(
                "settings sync: {} homes checked, {} updated",
                report.homes.len(),
                report.updated.len()
            );
            Ok(applied)
        }
        Err(error) => {
            let mut rollback_errors = Vec::new();
            if let Some(swap) = account_swap
                && let Err(rollback) = swap.rollback()
            {
                rollback_errors.push(format!("account credential rollback failed: {rollback:#}"));
            }
            if let Err(rollback) = rollback_files(&backups) {
                rollback_errors.push(format!("file rollback failed: {rollback:#}"));
            }
            if !rollback_errors.is_empty() {
                bail!("apply failed: {error:#}; {}", rollback_errors.join("; "));
            }
            Err(error).context("apply context snapshot transaction")
        }
    }
}

fn deploy_conflict_error(
    snapshot: &Snapshot,
    path: &str,
    prior: Option<SnapshotEntry>,
    error: anyhow::Error,
) -> anyhow::Error {
    let message = format!("{error:#}");
    let drifted = message.starts_with("target drifted:");
    let unowned = prior.is_none() && message.starts_with("conflict: unowned destination exists:");
    if !drifted && !unowned {
        return error;
    }
    if drifted && prior.as_ref().is_some_and(|entry| entry.local_projection) {
        let target = crate::activity::shell_quote(path);
        return anyhow!(
            "{error:#}\nOn {} run `tm context propose {target}` to preserve the edit for review. After preserving it, run `tm context restore --from applied {target}` to clear the drift.",
            snapshot.desired.machine_id,
        );
    }
    let Some((target_id, home)) = snapshot
        .target_ids
        .iter()
        .find(|(_, home)| Path::new(path).starts_with(home))
    else {
        return error;
    };
    let Ok(relative) = Path::new(path).strip_prefix(home) else {
        return error;
    };
    let target = format!("{}/{}", target_id, relative.display());
    let Ok(Some(hash)) = current_hash(Path::new(path)) else {
        return error;
    };
    let diff = match prior.as_ref() {
        Some(prior) => match (
            fs::read(base_file(prior).unwrap_or_default()),
            fs::read(path),
        ) {
            (Ok(before), Ok(after)) => simple_unified_diff(&before, &after),
            _ => "(diff unavailable)\n".to_string(),
        },
        // unowned: show what the deploy would write over the reviewed bytes.
        None => match snapshot.files.get(path) {
            Some(desired) => match fs::read(path) {
                Ok(current) => simple_unified_diff(&current, desired),
                Err(_) => "(diff unavailable)\n".to_string(),
            },
            None => "(diff unavailable)\n".to_string(),
        },
    };
    let quoted_target = format!("'{}'", target.replace('\'', "'\\''"));
    if prior.is_some() {
        anyhow!(
            "target drifted: {path}\n{diff}\nTo adopt this edit: tm context adopt --machine {} {quoted_target}\nTo replace these exact bytes after review: tm context deploy --machine {} --overwrite-target {quoted_target} --reviewed-sha256 {hash}",
            snapshot.desired.machine_id,
            snapshot.desired.machine_id,
        )
    } else {
        // adoption needs an applied entry, so only reviewed replacement applies.
        anyhow!(
            "conflict: unowned destination exists: {path}\n{diff}\nTo replace these exact bytes after review: tm context deploy --machine {} --overwrite-target {quoted_target} --reviewed-sha256 {hash}",
            snapshot.desired.machine_id,
        )
    }
}

fn canonical_payload(payload: &BundlePayload) -> Result<Vec<u8>> {
    serde_json::to_vec(payload).context("serialize context bundle payload")
}

fn create_bundle(snapshot: &Snapshot) -> Result<ContextBundle> {
    let machine = Machine::load_or_init()?;
    let manifest = load_manifest()?;
    let targets = resolved_targets(&manifest)?;
    let mut target_files = Vec::with_capacity(snapshot.desired.entries.len());
    for entry in &snapshot.desired.entries {
        if entry.local_projection {
            continue;
        }
        let path = Path::new(&entry.path);
        let target = targets
            .iter()
            .find(|target| path.strip_prefix(&target.home).is_ok())
            .with_context(|| {
                format!("bundle path is outside configured targets: {}", entry.path)
            })?;
        let relative_path = path
            .strip_prefix(&target.home)
            .context("bundle path escaped target home")?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = snapshot
            .files
            .get(&entry.path)
            .with_context(|| format!("snapshot is missing bytes for {}", entry.path))?;
        target_files.push(BundleTargetFile {
            target_id: target.id.clone(),
            relative_path,
            source: entry.source.clone(),
            item: entry.item.clone(),
            set: entry.set.clone(),
            kind: entry.kind.clone(),
            sha256: entry.sha256.clone(),
            bytes: BASE64.encode(bytes),
            executable: entry.executable,
        });
    }
    let account_files = crate::account_credentials::context_bundle_files(&context_repo()?)?;
    let payload = BundlePayload {
        format: BUNDLE_FORMAT,
        manifest_version: manifest.version,
        commit: snapshot.desired.commit.clone(),
        machine_id: snapshot.desired.machine_id.clone(),
        selected_sets: snapshot.desired.selected_sets.clone(),
        targets: manifest.targets,
        target_files,
        account_files,
        writer_machine: manifest.git.writer_machine,
        signer_machine_id: machine.id().to_string(),
    };
    let encoded = canonical_payload(&payload)?;
    let content_sha256 = sha256_hex(&encoded);
    let signature = machine.keypair.sign(&encoded)?;
    Ok(ContextBundle {
        format: payload.format,
        manifest_version: payload.manifest_version,
        commit: payload.commit,
        machine_id: payload.machine_id,
        selected_sets: payload.selected_sets,
        targets: payload.targets,
        target_files: payload.target_files,
        account_files: payload.account_files,
        writer_machine: payload.writer_machine,
        content_sha256,
        signer_machine_id: payload.signer_machine_id,
        signer_public_key: machine.keypair.public,
        signature,
    })
}

pub fn verify_bundle(bundle: &ContextBundle) -> Result<()> {
    if bundle.format != BUNDLE_FORMAT {
        bail!("unsupported context bundle format {}", bundle.format);
    }
    if bundle.manifest_version != 1 {
        bail!(
            "unsupported context bundle manifest version {}",
            bundle.manifest_version
        );
    }
    validate_target_declarations(&bundle.targets)?;
    if !bundle.writer_machine.is_empty() {
        validate_id("context writer machine id", &bundle.writer_machine)?;
    }
    validate_id("signer machine id", &bundle.signer_machine_id)?;
    validate_id("target machine id", &bundle.machine_id)?;
    if bundle.commit.is_empty() || bundle.commit.len() > 128 {
        bail!("context bundle commit is missing or too long");
    }
    for set in &bundle.selected_sets {
        validate_id("context set", set)?;
    }
    let bundle_file_count = bundle
        .target_files
        .len()
        .checked_add(bundle.account_files.len())
        .context("context bundle file count overflow")?;
    if bundle_file_count > MAX_BUNDLE_FILES {
        bail!(
            "context bundle contains {} files, limit is {}",
            bundle_file_count,
            MAX_BUNDLE_FILES
        );
    }
    let mut total_bytes = 0_u64;
    let mut seen = BTreeSet::new();
    let declared_targets = bundle
        .targets
        .iter()
        .map(|target| target.id.as_str())
        .collect::<BTreeSet<_>>();
    for target_file in &bundle.target_files {
        validate_id("target id", &target_file.target_id)?;
        if !declared_targets.contains(target_file.target_id.as_str()) {
            bail!(
                "context bundle file references undeclared target {}",
                target_file.target_id
            );
        }
        validate_portable_path("context bundle target", &target_file.relative_path)?;
        validate_portable_path("context bundle source", &target_file.source)?;
        if target_file.relative_path.is_empty() || target_file.relative_path.contains('\\') {
            bail!(
                "context bundle target path is not canonical: {}/{}",
                target_file.target_id,
                target_file.relative_path
            );
        }
        let key = format!("{}\0{}", target_file.target_id, target_file.relative_path);
        if !seen.insert(key) {
            bail!(
                "context bundle contains duplicate target file {}/{}",
                target_file.target_id,
                target_file.relative_path
            );
        }
        let bytes = BASE64
            .decode(&target_file.bytes)
            .context("decode context bundle file")?;
        reject_secret_content(
            "context bundle target",
            &format!("{}/{}", target_file.target_id, target_file.relative_path),
            &bytes,
        )?;
        if sha256_hex(&bytes) != target_file.sha256 {
            bail!(
                "context bundle file hash mismatch for {}/{}",
                target_file.target_id,
                target_file.relative_path
            );
        }
        total_bytes = total_bytes
            .checked_add(bytes.len() as u64)
            .context("context bundle byte count overflow")?;
        if total_bytes > MAX_BUNDLE_BYTES {
            bail!(
                "context bundle contains more than {} bytes",
                MAX_BUNDLE_BYTES
            );
        }
    }
    for target in bundle
        .targets
        .iter()
        .filter(|t| t.required && t.harness != "team-machine")
    {
        if !bundle
            .target_files
            .iter()
            .any(|f| f.target_id == target.id && f.kind == "prompts" && f.item == "global")
        {
            bail!(
                "context bundle omits required global contract target {}",
                target.id
            );
        }
    }
    crate::account_credentials::validate_context_bundle_files(&bundle.account_files)?;
    for account_file in &bundle.account_files {
        let bytes = BASE64
            .decode(&account_file.bytes)
            .context("decode context account credential file")?;
        total_bytes = total_bytes
            .checked_add(bytes.len() as u64)
            .context("context bundle byte count overflow")?;
        if total_bytes > MAX_BUNDLE_BYTES {
            bail!(
                "context bundle contains more than {} bytes",
                MAX_BUNDLE_BYTES
            );
        }
    }
    let payload = BundlePayload {
        format: bundle.format,
        manifest_version: bundle.manifest_version,
        commit: bundle.commit.clone(),
        machine_id: bundle.machine_id.clone(),
        selected_sets: bundle.selected_sets.clone(),
        targets: bundle.targets.clone(),
        target_files: bundle.target_files.clone(),
        account_files: bundle.account_files.clone(),
        writer_machine: bundle.writer_machine.clone(),
        signer_machine_id: bundle.signer_machine_id.clone(),
    };
    let encoded = canonical_payload(&payload)?;
    if sha256_hex(&encoded) != bundle.content_sha256 {
        bail!("context bundle content hash does not match");
    }
    machine::verify_signature(&bundle.signer_public_key, &encoded, &bundle.signature)
        .context("verify context bundle signature")
}

fn store_bundle(bundle: &ContextBundle) -> Result<PathBuf> {
    verify_bundle(bundle)?;
    let dir = context_state()?.join("bundles");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", bundle.content_sha256));
    if !path.exists() {
        write_json(&path, bundle)?;
        prune_bundles(&dir, std::time::SystemTime::now())?;
    }
    Ok(path)
}

/// the writer stores one multi-megabyte bundle per machine per publish, so
/// the directory only grows. a bundle outlives this unless a machine's
/// applied, desired or pending state still names its machine and commit.
const BUNDLE_RETENTION: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

fn prune_bundles(directory: &Path, now: std::time::SystemTime) -> Result<()> {
    let state = directory
        .parent()
        .context("context bundle directory has no parent")?;
    let mut named = BTreeSet::new();
    for kind in ["applied", "desired", "pending"] {
        let records = state.join(kind);
        if !records.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&records)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            // an unreadable record could name any bundle, so nothing is pruned.
            let value: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("parse context record {}", path.display()))?;
            named.insert(bundle_identity(&value));
        }
    }
    let cutoff = now - BUNDLE_RETENTION;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json")
            || entry.metadata()?.modified()? >= cutoff
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?) else {
            continue;
        };
        let identity = bundle_identity(&value);
        if identity.0.is_none() || identity.1.is_none() || named.contains(&identity) {
            continue;
        }
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn bundle_identity(value: &serde_json::Value) -> (Option<String>, Option<String>) {
    let field = |name: &str| {
        value
            .get(name)
            .and_then(|field| field.as_str())
            .map(str::to_owned)
    };
    (field("machine_id"), field("commit"))
}

pub fn stored_bundle_for(machine: &str, commit: &str) -> Result<ContextBundle> {
    validate_id("machine id", machine)?;
    if commit.is_empty() || commit.len() > 128 {
        bail!("context bundle commit is missing or too long");
    }
    let directory = context_state()?.join("bundles");
    let mut matches = Vec::new();
    if directory.is_dir() {
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path)
                .with_context(|| format!("read stored bundle {}", path.display()))?;
            let header: serde_json::Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse stored bundle {}", path.display()))?;
            if header.get("machine_id").and_then(|value| value.as_str()) != Some(machine)
                || header.get("commit").and_then(|value| value.as_str()) != Some(commit)
            {
                continue;
            }
            let bundle: ContextBundle = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse stored bundle {}", path.display()))?;
            verify_bundle(&bundle)
                .with_context(|| format!("verify stored bundle {}", path.display()))?;
            matches.push(bundle);
        }
    }
    matches.sort_by(|left, right| left.content_sha256.cmp(&right.content_sha256));
    matches.dedup_by(|left, right| left.content_sha256 == right.content_sha256);
    match matches.len() {
        0 => bail!("no stored context bundle for machine {machine} at commit {commit}"),
        1 => Ok(matches.remove(0)),
        _ => bail!(
            "multiple stored context bundles match machine {machine} at commit {commit}; refusing an ambiguous rollback"
        ),
    }
}

pub(crate) fn credential_writer() -> Result<String> {
    if let Ok(manifest) = load_manifest()
        && !manifest.git.writer_machine.is_empty()
    {
        return Ok(manifest.git.writer_machine);
    }
    let applied = load_applied()?.context("no applied context state exists")?;
    stored_bundle_writer_for(&machine_id()?, &applied.commit)?
        .context("applied context bundle does not name a writer machine")
}

fn stored_bundle_writer_for(machine: &str, commit: &str) -> Result<Option<String>> {
    validate_id("machine id", machine)?;
    validate_proposal_commit(commit)?;
    let directory = context_state()?.join("bundles");
    let mut writers = BTreeSet::new();
    if directory.is_dir() {
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(header) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            if header.get("machine_id").and_then(|value| value.as_str()) != Some(machine)
                || header.get("commit").and_then(|value| value.as_str()) != Some(commit)
            {
                continue;
            }
            let Ok(bundle) = serde_json::from_slice::<ContextBundle>(&bytes) else {
                continue;
            };
            if verify_bundle(&bundle).is_ok() && !bundle.writer_machine.is_empty() {
                writers.insert(bundle.writer_machine);
            }
        }
    }
    match writers.len() {
        0 => Ok(None),
        1 => Ok(writers.pop_first()),
        _ => bail!(
            "stored context bundles disagree about the writer for machine {machine} at commit {commit}"
        ),
    }
}

fn ensure_bundle_signed_by_local_machine(bundle: &ContextBundle) -> Result<Machine> {
    let machine = Machine::load_or_init()?;
    if bundle.signer_machine_id != machine.id || bundle.signer_public_key != machine.keypair.public
    {
        bail!(
            "stored context bundle was not signed by this writer machine {}",
            machine.id
        );
    }
    Ok(machine)
}

pub fn record_bundle_desired(bundle: &ContextBundle) -> Result<DesiredState> {
    verify_bundle(bundle)?;
    ensure_bundle_signed_by_local_machine(bundle)?;
    let desired = snapshot_from_verified_bundle(bundle, false)?.desired;
    write_desired(&desired)?;
    Ok(desired)
}

pub fn apply_stored_bundle(bundle: &ContextBundle) -> Result<AppliedState> {
    verify_bundle(bundle)?;
    let machine = ensure_bundle_signed_by_local_machine(bundle)?;
    if bundle.machine_id != machine.id {
        bail!(
            "stored context bundle targets machine {}, but this machine is {}",
            bundle.machine_id,
            machine.id
        );
    }
    apply_snapshot(
        snapshot_from_verified_bundle(bundle, true)?,
        &bundle.account_files,
        &[],
    )
}

pub fn proposal_for_target(target: &str) -> Result<ContextProposal> {
    let target = target.trim_matches('\'').trim_matches('"');
    // the path is resolved on the machine that owns the file, so a peer's
    // absolute path cannot be mapped here; only TARGET_ID/relative works.
    let (target_id, relative) = target
        .split_once('/')
        .filter(|(id, _)| !id.is_empty() && !id.starts_with('~'))
        .with_context(|| {
            format!("with --machine, pass TARGET_ID/relative/path, not an absolute path: {target}")
        })?;
    validate_id("target id", target_id)?;
    validate_portable_path("target path", relative)?;
    let applied = load_applied()?.context("no applied context state exists")?;
    let targets = if let Ok(manifest) = load_manifest() {
        resolved_targets(&manifest)?
    } else {
        let bundle = stored_bundle_for(&applied.machine_id, &applied.commit)?;
        resolve_target_declarations(&bundle.targets)?
    };
    let home = targets
        .iter()
        .find(|candidate| candidate.id == target_id)
        .with_context(|| format!("unknown context target {target_id}"))?;
    let path = home.home.join(relative);
    let (proposal, _) = build_proposal(&path, None)?;
    Ok(proposal)
}

fn pending_bundle_file(machine: &str) -> Result<PathBuf> {
    validate_id("machine id", machine)?;
    let directory = context_state()?.join("pending");
    fs::create_dir_all(&directory)?;
    Ok(directory.join(format!("{}.json", machine)))
}

pub fn store_pending_bundle(bundle: &ContextBundle) -> Result<PathBuf> {
    let _lock = ContextLock::acquire("pending")?;
    store_pending_bundle_locked(bundle)
}

fn store_pending_bundle_locked(bundle: &ContextBundle) -> Result<PathBuf> {
    verify_bundle(bundle)?;
    // a fresh publish supersedes any earlier refusal: the peer may have been
    // repaired (or the new content may apply where the old could not), so it
    // earns one new attempt. cleared first so a failure here leaves the
    // previous pending bundle untouched and still retryable.
    clear_refused_bundle(&bundle.machine_id)?;
    let path = pending_bundle_file(&bundle.machine_id)?;
    write_json(&path, bundle)?;
    Ok(path)
}

pub fn load_pending_bundle(machine: &str) -> Result<Option<ContextBundle>> {
    read_json(&pending_bundle_file(machine)?)
}

pub fn clear_pending_bundle(machine: &str) -> Result<()> {
    match fs::remove_file(pending_bundle_file(machine)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("remove pending context bundle"),
    }
}

pub fn clear_pending_bundle_if(bundle: &ContextBundle) -> Result<()> {
    let _lock = ContextLock::acquire("pending")?;
    if load_pending_bundle(&bundle.machine_id)?.as_ref() == Some(bundle) {
        clear_pending_bundle(&bundle.machine_id)?;
    }
    Ok(())
}

pub fn refuse_pending_bundle_if(bundle: &ContextBundle, reason: &str) -> Result<bool> {
    let _lock = ContextLock::acquire("pending")?;
    if load_pending_bundle(&bundle.machine_id)?.as_ref() != Some(bundle) {
        return Ok(false);
    }
    refuse_pending_bundle(&bundle.machine_id, reason)?;
    Ok(true)
}

/// A context bundle the owning peer processed and refused. Pending means "not
/// yet attempted since the peer was unreachable", which is retried on every
/// connect; refused means "attempted and deterministically rejected", which
/// must NOT be retried, or every reconnect re-pushes megabytes the peer will
/// refuse identically (this loop repeatedly stalled the slowest peer's
/// federation link past its write bound and dropped it).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RefusedBundle {
    pub machine_id: String,
    pub commit: String,
    pub reason: String,
    pub refused_at_ms: u64,
}

fn refused_bundle_file(machine: &str) -> Result<PathBuf> {
    validate_id("machine id", machine)?;
    let directory = context_state()?.join("refused");
    fs::create_dir_all(&directory)?;
    Ok(directory.join(format!("{}.json", machine)))
}

pub fn load_refused_bundle(machine: &str) -> Result<Option<RefusedBundle>> {
    read_json(&refused_bundle_file(machine)?)
}

pub fn clear_refused_bundle(machine: &str) -> Result<()> {
    match fs::remove_file(refused_bundle_file(machine)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("remove refused context bundle"),
    }
}

/// Park the pending bundle for `machine` after the peer refused it. The bundle
/// leaves pending so reconnects stop re-pushing it; the refusal (commit +
/// reason) is kept for inspection. A later publish stores a fresh pending
/// bundle, which clears the refusal and retries once against the new content.
pub fn refuse_pending_bundle(machine: &str, reason: &str) -> Result<()> {
    let commit = load_pending_bundle(machine)?
        .map(|bundle| bundle.commit)
        .unwrap_or_default();
    clear_pending_bundle(machine)?;
    write_json(
        &refused_bundle_file(machine)?,
        &RefusedBundle {
            machine_id: machine.to_string(),
            commit,
            reason: reason.to_string(),
            refused_at_ms: crate::session::now_ms(),
        },
    )?;
    Ok(())
}

/// project the applied contract when an account is added after context delivery.
pub(crate) fn project_account_contract(
    provider: &crate::accounts::AccountProvider,
    root: &str,
    register: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let _lock = ContextLock::acquire("apply")?;
    let Some(mut applied) = load_applied()? else {
        return register();
    };
    let Some(path) = crate::harness_contract::account_instruction_path(provider, root)? else {
        return register();
    };
    let globals = applied
        .entries
        .iter()
        .filter(|entry| entry.kind == "prompts" && entry.item == "global")
        .collect::<Vec<_>>();
    let digests = globals
        .iter()
        .map(|entry| &entry.sha256)
        .collect::<BTreeSet<_>>();
    if digests.len() != 1 {
        bail!("applied global contract is missing or ambiguous; run tm context apply");
    }
    let source = globals[0];
    let bytes = crate::harness_contract::read_matching(&base_file(source)?, &source.sha256)?;
    let mut entry = source.clone();
    entry.path = path.to_string_lossy().into_owned();
    entry.local_projection = true;
    entry.target_id.clear();
    let matches = entry_matches(&path, &entry)?;
    if !matches && current_hash(&path)?.is_some() {
        bail!(
            "preserve existing global contract {}; reconcile it before adding this account",
            path.display()
        );
    }
    let mut desired = load_desired_for(&applied.machine_id)?
        .context("no desired context state exists; run tm context apply")?;
    if desired.commit != applied.commit {
        bail!("finish the pending context update before adding this account");
    }
    for entries in [&mut applied.entries, &mut desired.entries] {
        if let Some(existing) = entries.iter().find(|existing| existing.path == entry.path) {
            if existing.kind != entry.kind
                || existing.item != entry.item
                || existing.sha256 != entry.sha256
            {
                bail!("conflicting context ownership for {}", path.display());
            }
        } else {
            entries.push(entry.clone());
            entries.sort_by(|left, right| left.path.cmp(&right.path));
        }
    }
    let mut backups = Vec::new();
    let result = (|| -> Result<()> {
        if !matches {
            transactional_write(&path, &bytes, false, &mut backups)?;
        }
        transactional_write(&base_file(&entry)?, &bytes, false, &mut backups)?;
        for (kind, bytes) in [
            ("desired", serde_json::to_vec_pretty(&desired)?),
            ("applied", serde_json::to_vec_pretty(&applied)?),
            (
                "ownership",
                serde_json::to_vec_pretty(&ownership_records(&applied.entries, &applied.commit))?,
            ),
        ] {
            transactional_write(
                &machine_state_file(kind, &applied.machine_id)?,
                &bytes,
                false,
                &mut backups,
            )?;
        }
        register()?;
        Ok(())
    })();
    if let Err(error) = result {
        rollback_files(&backups).context("rollback account contract projection")?;
        return Err(error).context("project account global contract");
    }
    refresh_preflight_cache(&applied.machine_id)?;
    Ok(())
}

pub fn restore(path: &Path, from: &str) -> Result<()> {
    let applied = load_applied()?.context("no applied context state exists")?;
    let entry = applied
        .entries
        .iter()
        .find(|entry| entry.path == path.to_string_lossy())
        .with_context(|| format!("path is not managed: {}", path.display()))?;
    let bytes = match from {
        "applied" => fs::read(base_file(entry)?).context("read applied context bytes")?,
        "desired" => {
            let snapshot = validate_context(Some(&applied.machine_id))?;
            snapshot
                .files
                .get(&entry.path)
                .cloned()
                .context("desired path is no longer selected")?
        }
        _ => bail!("restore --from must be `applied` or `desired`"),
    };
    atomic_write_with_mode(path, &bytes, entry.executable)
        .with_context(|| format!("restore {}", path.display()))
}

/// a launch found the global contract edited in place. the applied record's
/// authenticated bytes (the base copy) go back, after the edited bytes are
/// saved under the context state `drift/` directory and named on stderr. the
/// context writer is left alone: its watcher adopts a designated edit, and
/// restoring first would lose it. caller holds the apply lock.
pub(crate) fn restore_drifted_contract(path: &Path, entry: &SnapshotEntry) -> Result<()> {
    let writer = context_repo()?.is_dir()
        && load_manifest().is_ok_and(|manifest| {
            manifest.git.writer_machine.is_empty()
                || machine_id().is_ok_and(|id| manifest.git.writer_machine == id)
        });
    if writer {
        bail!("the context writer adopts native edits; see tm context status");
    }
    let applied = crate::harness_contract::read_matching(&base_file(entry)?, &entry.sha256)?;
    let edited = fs::read(path).with_context(|| format!("read edited {}", path.display()))?;
    let name = path.file_name().map_or_else(
        || "contract".to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let saved = context_state()?.join("drift").join(format!(
        "{}-{}-{name}",
        crate::session::now_ms(),
        &sha256_hex(&edited)[..12]
    ));
    fs::create_dir_all(saved.parent().context("drift path has no parent")?)?;
    atomic_write_with_mode(&saved, &edited, false)?;
    atomic_write_with_mode(path, &applied, entry.executable)
        .with_context(|| format!("restore {}", path.display()))?;
    eprintln!(
        "Team Machine: {} was edited in place and no longer matched the applied global contract; restored the applied bytes. The edited file is saved at {}",
        path.display(),
        saved.display()
    );
    Ok(())
}

pub fn adopt(path: &Path) -> Result<()> {
    let _lock = ContextLock::acquire("git")?;
    adopt_locked(path)
}

fn adopt_locked(path: &Path) -> Result<()> {
    let manifest = load_manifest()?;
    let current_machine = machine_id()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != current_machine {
        bail!(
            "only context writer {} may adopt native edits",
            manifest.git.writer_machine
        );
    }
    let applied = load_applied()?.context("no applied context state exists")?;
    let entry = applied
        .entries
        .iter()
        .find(|entry| entry.path == path.to_string_lossy())
        .context("path is not managed by context")?;
    if entry.kind != "prompts" || entry.item != "global" {
        let native = crate::activity::shell_quote(&path.to_string_lossy());
        bail!(
            "path-only adoption supports the global prompt only; preserve this managed edit for review with `tm context propose {native}`, then accept the proposal on the context writer; managed source: {}",
            context_repo()?.join(&entry.source).display()
        );
    }
    let repo = context_repo()?;
    let source = repo.join("instructions.md");
    if source_dirty(&repo)? && sha256_hex(&fs::read(&source)?) != entry.sha256 {
        bail!("source and native prompt both changed: context is diverged");
    }
    let bytes = fs::read(path).with_context(|| format!("read native edit {}", path.display()))?;
    let old_hash = current_hash(path)?;
    if old_hash.as_deref() == Some(entry.sha256.as_str()) {
        bail!("native path is unchanged");
    }
    reject_secret_content("adopted native edit", &entry.source, &bytes)?;
    let backup_bytes = fs::read(&source).ok();
    fs::write(&source, &bytes).with_context(|| format!("adopt into {}", source.display()))?;
    if let Err(validation_err) = validate_context(Some(&current_machine)) {
        if let Some(prev) = backup_bytes {
            let _ = fs::write(&source, prev);
        } else {
            let _ = fs::remove_file(&source);
        }
        return Err(validation_err).context("validate adopted context");
    }
    Ok(())
}

/// a live edit to a deployed copy on the writer is assumed wanted while it is
/// recent: a target its source copies verbatim, edited within the last day,
/// goes back into that source and publishes with it. older drift, or a target
/// whose source also changed, stays for review.
fn adopt_recent_edits(
    repo: &Path,
    applied: &AppliedState,
    drift: &[String],
    machine_id: &str,
) -> Result<()> {
    let mut adopted = Vec::new();
    let result = (|| -> Result<()> {
        for path in drift {
            let entry = applied
                .entries
                .iter()
                .find(|entry| &entry.path == path)
                .with_context(|| format!("drifted path is not applied: {path}"))?;
            let source = repo.join(&entry.source);
            let recent = fs::symlink_metadata(path)
                .ok()
                .filter(|metadata| metadata.is_file())
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age < RECENT_EDIT);
            if !recent || current_hash(&source)?.as_deref() != Some(entry.sha256.as_str()) {
                bail!(
                    "context is diverged or target-drifted: {path} was edited in place {}; edit {} and run `tm context publish`, or restore it with `tm context restore {path} --from applied`",
                    if recent {
                        "and its source changed too"
                    } else {
                        "over a day ago"
                    },
                    source.display()
                );
            }
            let bytes = fs::read(path).with_context(|| format!("read native edit {path}"))?;
            reject_secret_content("adopted native edit", &entry.source, &bytes)?;
            let previous = fs::read(&source)?;
            fs::write(&source, &bytes)
                .with_context(|| format!("adopt into {}", source.display()))?;
            adopted.push((source, previous));
        }
        validate_context(Some(machine_id)).context("validate adopted context")?;
        Ok(())
    })();
    if result.is_err() {
        for (source, previous) in adopted {
            let _ = fs::write(source, previous);
        }
    }
    result
}

pub fn create_proposal(
    path: &Path,
    note: Option<&str>,
) -> Result<(ContextProposal, PathBuf, String)> {
    let (proposal, writer_machine) = build_proposal(path, note)?;
    let dir = context_state()?.join("proposals");
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{}.json", proposal.id));
    let body = serde_json::to_string_pretty(&proposal)?;
    fs::write(&file, body).with_context(|| format!("write {}", file.display()))?;
    Ok((proposal, file, writer_machine))
}

fn capture_current_proposer() -> Option<ProposalProposer> {
    let session_id = std::env::var("TM_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let record = crate::session::load_record(&session_id).ok();
    let Some(record) = record else {
        return Some(ProposalProposer {
            session_id: Some(session_id),
            ..ProposalProposer::default()
        });
    };
    let slug = record
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let agent = record
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = record
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effort = crate::tier_admission::caller_effort(&record);
    let cwd = if record.cwd.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(&record.cwd)
    };
    let model_size = crate::policy::load_model_settings_for(&cwd)
        .ok()
        .and_then(|settings| settings.sizes)
        .and_then(|sizes| {
            let index = crate::policy::model_size_index(&sizes, model.as_deref(), effort)?;
            crate::policy::model_size_names(&sizes)
                .nth(index)
                .map(str::to_string)
        });
    Some(ProposalProposer {
        session_id: Some(record.id),
        slug,
        agent,
        model,
        model_size,
    })
}

fn build_proposal(path: &Path, note: Option<&str>) -> Result<(ContextProposal, String)> {
    let applied = load_applied()?.context("no applied context state exists")?;
    let canon_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let entry = applied
        .entries
        .iter()
        .find(|entry| {
            entry.path == path.to_string_lossy() || entry.path == canon_path.to_string_lossy()
        })
        .with_context(|| format!("path is not managed by context: {}", path.display()))?;
    if !fs::symlink_metadata(path)?.is_file() {
        bail!("managed path is not a regular file: {}", path.display());
    }
    let current = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    reject_secret_content("proposal target", &entry.source, &current)?;
    let hash = sha256_hex(&current);
    let hash12 = &hash[..12];
    let peer_machine_id = machine_id()?;
    let writer_machine = credential_writer()?;
    let id = format!("{peer_machine_id}-{hash12}");
    let proposal = ContextProposal {
        id: id.clone(),
        peer_machine_id: peer_machine_id.clone(),
        source_path: entry.source.clone(),
        applied_commit: applied.commit.clone(),
        bytes: BASE64.encode(&current),
        sha256: hash,
        note: note.map(str::to_string),
        created_at_ms: crate::session::now_ms(),
        modified_at_ms: fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_millis() as u64),
        proposer: capture_current_proposer(),
    };
    Ok((proposal, writer_machine))
}

fn ensure_context_writer() -> Result<()> {
    let manifest = load_manifest()?;
    let current_machine = machine_id()?;
    if manifest.git.writer_machine != current_machine {
        if manifest.git.writer_machine.is_empty() {
            bail!("context manifest does not name a writer machine");
        }
        bail!(
            "only context writer {} may receive proposals",
            manifest.git.writer_machine
        );
    }
    Ok(())
}

/// a proposal edits a source its own machine selects, and sets differ per
/// machine. the writer records what it deploys to each machine whenever it
/// builds that machine's bundle, so ownership is checked there; the writer's
/// own snapshot would refuse sources only the proposing machine deploys.
fn proposer_entries(proposal: &ContextProposal) -> Result<Vec<SnapshotEntry>> {
    validate_id("proposal peer machine id", &proposal.peer_machine_id)?;
    let desired = load_desired_for(&proposal.peer_machine_id)?.with_context(|| {
        format!(
            "context writer has deployed no context to machine {}",
            proposal.peer_machine_id
        )
    })?;
    Ok(desired.entries)
}

fn validate_proposal_source_path(source_path: &str) -> Result<()> {
    let path = Path::new(source_path);
    if source_path.is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(component, Component::ParentDir)
                || matches!(component, Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(".git"))
        })
    {
        bail!(
            "proposal source path `{source_path}` must be relative and contain no `..` or `.git` component"
        );
    }
    Ok(())
}

fn validate_proposal_commit(commit: &str) -> Result<()> {
    if commit.is_empty()
        || commit.len() > 128
        || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("proposal applied commit must be a hexadecimal Git object id");
    }
    Ok(())
}

fn validate_proposal(proposal: &ContextProposal, owned: &[SnapshotEntry]) -> Result<Vec<u8>> {
    validate_id("proposal id", &proposal.id)?;
    validate_id("proposal peer machine id", &proposal.peer_machine_id)?;
    validate_proposal_source_path(&proposal.source_path)?;
    validate_proposal_commit(&proposal.applied_commit)?;
    if !owned
        .iter()
        .any(|entry| entry.source == proposal.source_path)
    {
        bail!(
            "proposal source path `{}` is not deployed to machine {}",
            proposal.source_path,
            proposal.peer_machine_id
        );
    }
    if proposal.sha256.len() != 64 || !proposal.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("proposal sha256 must be a 64-character hexadecimal digest");
    }
    let bytes = BASE64
        .decode(&proposal.bytes)
        .context("decode proposed bytes")?;
    reject_secret_content("proposal", &proposal.source_path, &bytes)?;
    if bytes.len() as u64 > MAX_BUNDLE_BYTES {
        bail!("proposal contains more than {} bytes", MAX_BUNDLE_BYTES);
    }
    if sha256_hex(&bytes) != proposal.sha256 {
        bail!("corrupted proposal: sha256 mismatch");
    }
    Ok(bytes)
}

pub fn store_proposal(proposal: &ContextProposal) -> Result<String> {
    ensure_context_writer()?;
    validate_proposal(proposal, &proposer_entries(proposal)?)?;
    let dir = context_state()?.join("proposals");
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{}.json", proposal.id));
    let body = serde_json::to_string_pretty(proposal)?;
    fs::write(&file, body).with_context(|| format!("write {}", file.display()))?;
    Ok(proposal.id.clone())
}

pub fn load_proposals() -> Result<Vec<ContextProposal>> {
    let dir = context_state()?.join("proposals");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut proposals = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("json")
            && let Ok(bytes) = fs::read(&path)
            && let Ok(proposal) = serde_json::from_slice::<ContextProposal>(&bytes)
        {
            proposals.push(proposal);
        }
    }
    proposals.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
    Ok(proposals)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalSourceStatus {
    MatchesBase,
    WriterSourceMoved {
        base_sha256: String,
        current_sha256: String,
    },
    SourceMissing,
    BaseCommitUnknown(String),
}

pub fn check_proposal_status(
    repo: &Path,
    proposal: &ContextProposal,
) -> Result<ProposalSourceStatus> {
    validate_proposal_source_path(&proposal.source_path)?;
    validate_proposal_commit(&proposal.applied_commit)?;
    let source = repo.join(&proposal.source_path);
    if !source.exists() {
        return Ok(ProposalSourceStatus::SourceMissing);
    }
    let current_bytes = fs::read(&source)?;
    let current_sha256 = sha256_hex(&current_bytes);

    let base_bytes = match git_show_bytes(repo, &proposal.applied_commit, &proposal.source_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            return Ok(ProposalSourceStatus::BaseCommitUnknown(format!("{e:#}")));
        }
    };
    let base_sha256 = sha256_hex(&base_bytes);

    if current_sha256 == base_sha256 {
        Ok(ProposalSourceStatus::MatchesBase)
    } else {
        Ok(ProposalSourceStatus::WriterSourceMoved {
            base_sha256,
            current_sha256,
        })
    }
}

fn git_show_bytes(repo: &Path, commit: &str, relative_path: &str) -> Result<Vec<u8>> {
    validate_proposal_commit(commit)?;
    validate_proposal_source_path(relative_path)?;
    let spec = format!("{commit}:{relative_path}");
    let output = context_git(repo)
        .args(["show", "--end-of-options", &spec])
        .output()
        .with_context(|| format!("git show {spec}"))?;
    if !output.status.success() {
        bail!(
            "git show {spec} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalView {
    pub id: String,
    pub peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposer: Option<ProposalProposer>,
    pub path: String,
    pub based_on_commit: String,
    pub age: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn list_proposals_view() -> Result<Vec<ProposalView>> {
    ensure_context_writer()?;
    let repo = context_repo()?;
    let proposals = load_proposals()?;
    let now_ms = crate::session::now_ms();
    let known_machines = crate::federation::PeerRecord::load_all().unwrap_or_default();
    let mut views = Vec::with_capacity(proposals.len());
    for p in proposals {
        // one proposal gone stale (its path renamed away on the peer) is
        // listed with the reason, so the others stay readable and it can be
        // rejected.
        let status = match proposer_entries(&p).and_then(|owned| validate_proposal(&p, &owned)) {
            Err(error) => format!("unusable: {error:#}"),
            Ok(_) => match check_proposal_status(&repo, &p)? {
                ProposalSourceStatus::MatchesBase => "matches base".to_string(),
                ProposalSourceStatus::WriterSourceMoved { .. } => {
                    "writer source moved since".to_string()
                }
                ProposalSourceStatus::SourceMissing => "writer source missing".to_string(),
                ProposalSourceStatus::BaseCommitUnknown(_) => "base commit unknown".to_string(),
            },
        };
        let peer_label = known_machines
            .iter()
            .find(|m| m.machine_id == p.peer_machine_id)
            .map(|m| m.label.clone())
            .unwrap_or_else(|| p.peer_machine_id.clone());
        let age = humanize_age(now_ms, p.created_at_ms);
        let based_on_commit = if p.applied_commit.len() > 12 {
            p.applied_commit[..12].to_string()
        } else {
            p.applied_commit.clone()
        };
        views.push(ProposalView {
            id: p.id,
            peer: peer_label,
            proposer: p.proposer,
            path: p.source_path,
            based_on_commit,
            age,
            status,
            note: p.note,
        });
    }
    Ok(views)
}

fn humanize_age(now_ms: u64, then_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptOutcome {
    pub id: String,
    pub source_path: String,
}

fn find_proposal(id_query: &str) -> Result<(ContextProposal, Vec<u8>)> {
    let proposal = match_proposal(id_query)?;
    let bytes = validate_proposal(&proposal, &proposer_entries(&proposal)?)?;
    Ok((proposal, bytes))
}

fn match_proposal(id_query: &str) -> Result<ContextProposal> {
    ensure_context_writer()?;
    let proposals = load_proposals()?;
    let matches: Vec<_> = proposals
        .into_iter()
        .filter(|p| {
            p.id == id_query
                || p.id.starts_with(id_query)
                || p.sha256.starts_with(id_query)
                || p.id
                    .split('-')
                    .next_back()
                    .is_some_and(|h| h.starts_with(id_query))
        })
        .collect();
    if matches.is_empty() {
        bail!("no proposal matching `{id_query}`");
    }
    if matches.len() > 1 {
        bail!("multiple proposals match `{id_query}`; specify a longer id");
    }
    let proposal = matches.into_iter().next().unwrap();
    validate_id("proposal id", &proposal.id)?;
    Ok(proposal)
}

pub fn accept_proposal(id_query: &str, force: bool) -> Result<AcceptOutcome> {
    let _lock = ContextLock::acquire("git")?;
    let (proposal, proposed_bytes) = find_proposal(id_query)?;
    let current_machine = machine_id()?;
    let repo = context_repo()?;
    let source = repo.join(&proposal.source_path);

    let status = check_proposal_status(&repo, &proposal)?;
    if status != ProposalSourceStatus::MatchesBase && !force {
        match &status {
            ProposalSourceStatus::WriterSourceMoved {
                base_sha256,
                current_sha256,
            } => bail!(
                "writer source moved since base commit {} (base sha256: {}, current writer sha256: {}); inspect `tm context diff` and re-propose, or pass --force",
                proposal.applied_commit,
                base_sha256,
                current_sha256
            ),
            ProposalSourceStatus::SourceMissing => bail!(
                "writer source is missing for proposal base commit {}; restore the source or pass --force",
                proposal.applied_commit
            ),
            ProposalSourceStatus::BaseCommitUnknown(error) => bail!(
                "proposal base commit {} is unknown ({error}); fetch the base or pass --force",
                proposal.applied_commit
            ),
            ProposalSourceStatus::MatchesBase => unreachable!(),
        }
    }

    let backup_bytes = if source.exists() {
        Some(fs::read(&source)?)
    } else {
        None
    };

    if let Some(parent) = source.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&source, &proposed_bytes)
        .with_context(|| format!("write into {}", source.display()))?;

    if let Err(validation_err) = validate_context(Some(&current_machine)) {
        if let Some(prev) = backup_bytes {
            let _ = fs::write(&source, prev);
        } else {
            let _ = fs::remove_file(&source);
        }
        let dir = context_state()?.join("proposals");
        let file = dir.join(format!("{}.json", proposal.id));
        if file.exists() {
            let _ = fs::remove_file(&file);
        }
        return Err(validation_err).context("validate context after accept");
    }

    let dir = context_state()?.join("proposals");
    let file = dir.join(format!("{}.json", proposal.id));
    if file.exists() {
        let _ = fs::remove_file(&file);
    }

    Ok(AcceptOutcome {
        id: proposal.id,
        source_path: proposal.source_path,
    })
}

pub fn reject_proposal(id_query: &str) -> Result<String> {
    // rejecting deletes, so a proposal that no longer validates is still removable.
    let proposal = match_proposal(id_query)?;
    let dir = context_state()?.join("proposals");
    let file = dir.join(format!("{}.json", proposal.id));
    if file.exists() {
        fs::remove_file(&file).with_context(|| format!("remove proposal {}", file.display()))?;
    }
    Ok(proposal.id)
}

fn simple_unified_diff(before: &[u8], after: &[u8]) -> String {
    match crate::context_notice::changed_lines(
        &String::from_utf8_lossy(before),
        &String::from_utf8_lossy(after),
        200,
    ) {
        Some(rows) => rows.iter().map(|row| format!("{row}\n")).collect(),
        None => "(more than 200 lines changed)\n".to_string(),
    }
}

pub fn diff(path: Option<&Path>) -> Result<String> {
    let _ = status(None);
    let applied = load_applied()?.context("no applied context state exists")?;
    let entries = if let Some(path) = path {
        let entries = applied
            .entries
            .iter()
            .filter(|entry| entry.path == path.to_string_lossy())
            .cloned()
            .collect::<Vec<_>>();
        if entries.is_empty() {
            bail!("path is not managed by context: {}", path.display());
        }
        entries
    } else {
        applied.entries.clone()
    };
    let mut out = String::new();
    for entry in entries {
        let path = Path::new(&entry.path);
        let actual = current_hash(path)?.unwrap_or_else(|| "missing".to_string());
        let actual_executable = current_executable(path)?;
        if actual != entry.sha256 || actual_executable != Some(entry.executable) {
            out.push_str(&format!(
                "{}\napplied: {} executable={}\nlocal:   {} executable={}\n\n",
                entry.path,
                entry.sha256,
                entry.executable,
                actual,
                actual_executable
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            ));
            if let Ok(base) = fs::read(base_file(&entry)?)
                && let Ok(current) = fs::read(path)
            {
                out.push_str(&simple_unified_diff(&base, &current));
            }
        }
    }
    Ok(out)
}

pub fn plan(machine: Option<&str>) -> Result<Vec<String>> {
    plan_selected(machine, None)
}

pub(crate) fn plan_selected(machine: Option<&str>, sets: Option<&[String]>) -> Result<Vec<String>> {
    let snapshot = validate_context_with_sets(machine, sets)?;
    let old = load_applied_for(&snapshot.desired.machine_id)?;
    let old_entries = old
        .as_ref()
        .map(|state| entries_by_path(&state.entries))
        .unwrap_or_default();
    let new_entries = entries_by_path(&snapshot.desired.entries);
    let mut output = Vec::new();
    for (path, entry) in &new_entries {
        let path_ref = Path::new(path);
        let action = if destination_parent_issue(path_ref, &snapshot.target_roots)?.is_some() {
            "conflict"
        } else {
            match current_hash(path_ref)? {
                None => "create",
                Some(_) if entry_matches(path_ref, entry)? => "unchanged",
                Some(_)
                    if old_entries
                        .get(path)
                        .map(|old| entry_matches(path_ref, old))
                        .transpose()?
                        .unwrap_or(false)
                        || is_updatable_target(path_ref, old_entries.get(path), entry)? =>
                {
                    "update"
                }
                // this machine's own tree migration wrote it; the published tree replaces it
                Some(_)
                    if !old_entries.contains_key(path)
                        && crate::home_layout::migrated_tree_path(path_ref) =>
                {
                    "update"
                }
                Some(_) => "conflict",
            }
        };
        output.push(format!("{action}\t{}", path));
    }
    for path in old_entries.keys() {
        if !new_entries.contains_key(path) {
            output.push(format!("remove\t{path}"));
        }
    }
    Ok(output)
}

pub(crate) fn publish_account_change(files: &[(PathBuf, Option<Vec<u8>>)]) -> Result<String> {
    let _git = ContextLock::acquire("git")?;
    publish_account_change_locked(files)
}

pub(crate) fn publish_account_change_locked(
    files: &[(PathBuf, Option<Vec<u8>>)],
) -> Result<String> {
    let repo = context_repo()?;
    let registry = format!(
        ":(exclude,literal){}",
        crate::account_credentials::REGISTRY_SOURCE
    );
    if !git(
        &repo,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ".",
            ":(exclude)accounts",
            &registry,
        ],
    )?
    .trim()
    .is_empty()
    {
        bail!("context has other unpublished edits; publish them before changing fleet accounts");
    }
    let mut backups = Vec::new();
    let result = (|| -> Result<()> {
        for (path, bytes) in files {
            if let Some(issue) = destination_parent_issue(path, std::slice::from_ref(&repo))? {
                bail!("unsafe context account path: {issue}");
            }
            if let Some(bytes) = bytes {
                backup_file(path, &mut backups)?;
                paths::atomic_write_private(path, bytes)?;
            } else if path.try_exists()? {
                transactional_remove(path, &mut backups)?;
            }
        }
        validate_context(None)?;
        Ok(())
    })();
    if let Err(error) = result {
        rollback_files(&backups).context("roll back unpublished account changes")?;
        return Err(error);
    }
    publish_with_options_locked(true, None, false).context("publish staged account changes")
}

const DEFAULT_PUBLISH_MESSAGE: &str = "chore(context): publish desired context";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextPauseState {
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at_ms: u64,
}

fn pause_state_path() -> Result<PathBuf> {
    Ok(context_state()?.join("paused.json"))
}

pub fn pause_state() -> Result<Option<ContextPauseState>> {
    let path = pause_state_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let state: ContextPauseState =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(state.paused.then_some(state))
}

pub fn is_paused() -> bool {
    pause_state().ok().flatten().is_some()
}

pub fn pause(reason: Option<&str>) -> Result<ContextPauseState> {
    let path = pause_state_path()?;
    ensure_parent_dirs(&path)?;
    let state = ContextPauseState {
        paused: true,
        reason: reason
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        at_ms: crate::session::now_ms(),
    };
    let bytes = serde_json::to_vec_pretty(&state).context("serialize context pause state")?;
    fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    Ok(state)
}

pub fn resume() -> Result<bool> {
    let path = pause_state_path()?;
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    Ok(true)
}

fn context_commit_summary(commit: &str) -> Option<String> {
    let repo = delivery_repository().ok()?;
    if !repo.is_dir() {
        return None;
    }
    let output = context_git(&repo)
        .args(["log", "-1", "--format=%s", commit])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let subject = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!subject.is_empty() && subject != DEFAULT_PUBLISH_MESSAGE).then_some(subject)
}

pub fn publish() -> Result<String> {
    publish_with_options(true)
}

pub fn publish_with_message(message: Option<&str>) -> Result<String> {
    publish_with_options_and_message(true, message, true)
}

fn publish_with_options(push_remote: bool) -> Result<String> {
    publish_with_options_and_message(push_remote, None, false)
}

fn publish_with_options_and_message(
    push_remote: bool,
    message: Option<&str>,
    require_message_if_dirty: bool,
) -> Result<String> {
    let _lock = ContextLock::acquire("git")?;
    publish_with_options_locked(push_remote, message, require_message_if_dirty)
}

fn publish_with_options_locked(
    push_remote: bool,
    message: Option<&str>,
    require_message_if_dirty: bool,
) -> Result<String> {
    let repo = delivery_repository()?;
    let manifest = load_manifest()?;
    let machine_id = machine_id()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != machine_id {
        bail!(
            "automatic context publication is restricted to writer machine {}",
            manifest.git.writer_machine
        );
    }
    let branch = &manifest.git.branch;
    let remote = &manifest.git.remote;
    let remote_exists = prepare_publication(&repo, &manifest)?;

    if !remote_exists && delivery_commit().is_none() {
        prepare_local_writer_history(&repo, &manifest)?;
    }

    if delivery_commit().is_some() && push_remote && !remote_exists {
        bail!(
            "pinned context publication requires a configured remote; the private candidate was not published"
        );
    }

    if let Some(applied) = load_applied()?.as_ref() {
        let snapshot = validate_context(Some(&machine_id))?;
        let drift = drifted_paths(applied, Some(&snapshot.desired))?;
        if !drift.is_empty() {
            let source = context_repo()?.join("instructions.md");
            let source_hash = current_hash(&source)?;
            let applied_source_hash = applied
                .entries
                .iter()
                .find(|entry| entry.source == "instructions.md")
                .map(|entry| entry.sha256.as_str());
            let native_hash = if drift.len() == 1 {
                current_hash(Path::new(&drift[0]))?
            } else {
                None
            };
            let adoptable = drift.len() == 1
                && drift[0].ends_with("CLAUDE.md")
                && source_hash.as_deref() == applied_source_hash;
            let already_adopted =
                drift.len() == 1 && drift[0].ends_with("CLAUDE.md") && source_hash == native_hash;
            if adoptable && delivery_commit().is_none() {
                adopt_locked(Path::new(&drift[0]))?;
            } else if !already_adopted {
                if delivery_commit().is_some() {
                    bail!("context is diverged or target-drifted; inspect with `tm context diff`");
                }
                adopt_recent_edits(&repo, applied, &drift, &machine_id)?;
            }
        }
    }

    validate_context(Some(&machine_id))?;
    if delivery_commit().is_some() {
        verify_delivery_source()?;
    } else if source_dirty(&repo)? {
        let commit_message = match message.map(str::trim).filter(|text| !text.is_empty()) {
            Some(summary) => summary,
            None if require_message_if_dirty => {
                bail!(
                    "context has uncommitted changes; pass -m \"<summary>\" to summarize the change for live agents"
                );
            }
            None => DEFAULT_PUBLISH_MESSAGE,
        };
        git(&repo, &["add", "--all", "--", "."])?;
        let commit_output = context_git(&repo)
            .args(["commit", "-m", commit_message])
            .output()
            .context("commit context repository")?;
        if !commit_output.status.success() {
            bail!(
                "git commit failed: {}",
                String::from_utf8_lossy(&commit_output.stderr).trim()
            );
        }
    }
    let commit = git_head(&repo)?;
    let published = validate_context(Some(&machine_id))?;
    verify_delivery_source()?;
    if remote_exists && push_remote {
        git(&repo, &["push", remote, &format!("{commit}:{branch}")])?;
    }
    write_desired(&published.desired)?;
    if manifest.git.auto_deploy {
        if is_paused() {
            eprintln!(
                "context deploys are paused; skipping auto-deploy (run `tm context resume` then `tm context deploy --all` when ready)"
            );
        } else {
            apply(None).context("deploy published context")?;
        }
    }
    Ok(commit)
}

fn fast_forward_checkout(repo: &Path, local: &str, target: &str, merge_ref: &str) -> Result<()> {
    if local == target {
        return Ok(());
    }
    let ancestor = context_git(repo)
        .args(["merge-base", "--is-ancestor", local, target])
        .status()
        .context("check context fast-forward")?;
    if !ancestor.success() {
        bail!("context histories diverged; automatic update only permits fast-forward");
    }
    git(repo, &["merge", "--ff-only", merge_ref])?;
    Ok(())
}

/// published tip for a local-only writer: the manifest names a remote the
/// checkout does not have, and delivery keeps the durable published history in
/// `context-state/local-publication.git`. a configured remote stays
/// authoritative when present; anything else missing or ambiguous fails.
fn local_publication_tip(repo: &Path, manifest: &ContextManifest) -> Result<String> {
    let current_machine = machine_id()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != current_machine {
        bail!(
            "context git remote `{}` is not configured in this checkout; non-writer update requires the configured remote",
            manifest.git.remote
        );
    }
    if !git(repo, &["remote"])?.is_empty() {
        bail!(
            "context git remote `{}` is not configured, but this checkout has other remotes; preserve the writer and inspect its Git configuration",
            manifest.git.remote
        );
    }
    let store = context_state()?.join("local-publication.git");
    if store.is_symlink() {
        bail!(
            "local context publication store must not be a symlink: {}",
            store.display()
        );
    }
    if !store.exists() {
        bail!(
            "local context publication history is missing ({}); deliver context before updating this local-only writer",
            store.display()
        );
    }
    let branch = &manifest.git.branch;
    git(repo, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    // fetch into an explicit ref, never a remote-tracking branch: there is no
    // remote here, and a stale tracking tip must not decide the sync target.
    let reference = "refs/team-machine/context-local-update";
    git(
        repo,
        &[
            "fetch",
            "--no-tags",
            store
                .to_str()
                .context("local publication path is not unicode")?,
            &format!("+refs/heads/{branch}:{reference}"),
        ],
    )
    .with_context(|| {
        format!(
            "fetch published context {branch} from local publication history {}",
            store.display()
        )
    })?;
    git(repo, &["rev-parse", reference])
}

/// A local-only writer may lag an isolated runtime publication. An identical
/// tree advances the ref without touching the index or any editor's files. A
/// clean checkout also fast-forwards to a newer published tree, or merges
/// published-only generated execution commits when the merge is clean. Any
/// other history needs author reconciliation.
fn prepare_local_writer_history(repo: &Path, manifest: &ContextManifest) -> Result<()> {
    let store = context_state()?.join("local-publication.git");
    if !store.exists() && !store.is_symlink() {
        return Ok(());
    }
    let published = local_publication_tip(repo, manifest)?;
    let head = git_head(repo)?;
    if head == published || git_is_ancestor(repo, &published, &head)? {
        return Ok(());
    }
    if git_is_ancestor(repo, &head, &published)? {
        if git(repo, &["rev-parse", &format!("{head}^{{tree}}")])?
            == git(repo, &["rev-parse", &format!("{published}^{{tree}}")])?
        {
            git(repo, &["update-ref", "HEAD", &published, &head])?;
            return Ok(());
        }
        if source_dirty(repo)? {
            bail!(
                "context writer differs from published history; preserve edits and reconcile the checkout before publishing"
            );
        }
        git(repo, &["merge", "--ff-only", &published])?;
        return Ok(());
    }
    if !source_dirty(repo)?
        && published_only_generated(repo, &head, &published)
        && merge_tree_clean(repo, &head, &published)
    {
        git(repo, &["merge", "--no-edit", &published])?;
        return Ok(());
    }
    bail!(
        "context writer differs from published history; preserve edits and reconcile the checkout before publishing"
    )
}

/// every commit the writer lacks must be a runtime-generated execution
/// publication (`scripts/deliver-context.py`); anything else needs an author.
/// unknown git state fails closed into manual reconciliation.
fn published_only_generated(repo: &Path, head: &str, published: &str) -> bool {
    let range = format!("{head}..{published}");
    let Ok(subjects) = git(repo, &["log", "--format=%s", &range]) else {
        return false;
    };
    !subjects.is_empty()
        && subjects.lines().all(|subject| {
            subject
                .strip_prefix("chore(context): generate execution from ")
                .is_some_and(|source| {
                    source.len() == 40 && source.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
}

/// ask git whether the merge is clean without changing the working tree,
/// index or refs. merge-tree's exit status also covers non-text conflicts.
fn merge_tree_clean(repo: &Path, head: &str, published: &str) -> bool {
    git(repo, &["merge-tree", "--write-tree", head, published]).is_ok()
}

/// Never build a direct writer deployment from history older than its own
/// applied bundle. Isolated delivery already pins and reconciles its source.
fn require_writer_applied_history() -> Result<()> {
    if delivery_commit().is_some() {
        return Ok(());
    }
    let manifest = load_manifest()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != machine_id()? {
        return Ok(());
    }
    if let Some(applied) = load_applied()? {
        let repo = source_root()?;
        let head = git_head(&repo)?;
        if head != applied.commit && !git_is_ancestor(&repo, &applied.commit, &head)? {
            bail!(
                "context writer does not contain applied history {}; preserve edits and reconcile the checkout before deploying",
                applied.commit
            );
        }
    }
    Ok(())
}

pub fn update() -> Result<String> {
    let _lock = ContextLock::acquire("git")?;
    let repo = source_root()?;
    let manifest = load_manifest()?;
    let current_machine = machine_id()?;
    let current_is_writer =
        manifest.git.writer_machine.is_empty() || manifest.git.writer_machine == current_machine;
    if source_dirty(&repo)? {
        bail!("context checkout is dirty; update requires a clean source checkout");
    }
    if let Some(applied) = load_applied()? {
        let desired = load_desired_for(&current_machine)?.or_else(|| {
            validate_context(Some(&current_machine))
                .ok()
                .map(|s| s.desired)
        });
        if !drifted_paths(&applied, desired.as_ref())?.is_empty() {
            bail!("managed target drift blocks context update; reconcile it first");
        }
    }
    if manifest.git.remote.trim().is_empty() {
        bail!("context git remote is not configured");
    }
    let remote_exists = context_git(&repo)
        .args(["remote", "get-url", &manifest.git.remote])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if remote_exists {
        git(
            &repo,
            &["fetch", &manifest.git.remote, &manifest.git.branch],
        )?;
        let remote_ref = format!("{}/{}", manifest.git.remote, manifest.git.branch);
        let local = git_head(&repo)?;
        let remote = git(&repo, &["rev-parse", &remote_ref])?;
        fast_forward_checkout(&repo, &local, &remote, &remote_ref)?;
    } else {
        let published = local_publication_tip(&repo, &manifest)?;
        let local = git_head(&repo)?;
        fast_forward_checkout(&repo, &local, &published, &published)?;
    }
    let commit = git_head(&repo)?;
    if current_is_writer {
        let snapshot = validate_context(Some(&current_machine))?;
        write_desired(&snapshot.desired)?;
        if manifest.git.auto_deploy {
            if is_paused() {
                eprintln!(
                    "context deploys are paused; skipping auto-deploy (run `tm context resume` then `tm context deploy --all` when ready)"
                );
            } else {
                apply(None).context("deploy updated context")?;
            }
        }
    }
    Ok(commit)
}

pub fn authority_transfer(to: &str) -> Result<String> {
    let _lock = ContextLock::acquire("git")?;
    validate_id("machine id", to)?;
    let repo = source_root()?;
    let mut manifest = load_manifest()?;
    let current_machine = machine_id()?;
    if !manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != current_machine {
        bail!(
            "only context writer {} may transfer authority",
            manifest.git.writer_machine
        );
    }
    if source_dirty(&repo)? {
        bail!("context checkout must be clean before transferring writer authority");
    }
    let remote_exists = prepare_publication(&repo, &manifest)?;
    manifest.git.writer_machine = to.to_string();
    let path = manifest_path()?;
    let mut document = parse_context_file(&read_source(&path)?, &path)?;
    document.value = manifest.clone();
    let text =
        toml::to_string_pretty(&document.updated()?).context("serialize context manifest")?;
    fs::write(manifest_path()?, text).context("write context manifest")?;
    git(&repo, &["add", "--", MANIFEST_FILE])?;
    let commit_output = context_git(&repo)
        .args([
            "commit",
            "-m",
            &format!("chore(context): transfer writer authority to {to}"),
        ])
        .output()
        .context("commit context authority transfer")?;
    if !commit_output.status.success() {
        bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit_output.stderr).trim()
        );
    }
    let commit = git_head(&repo)?;
    if remote_exists {
        git(
            &repo,
            &[
                "push",
                &manifest.git.remote,
                &format!("HEAD:{}", manifest.git.branch),
            ],
        )?;
    }
    let snapshot = validate_context(Some(&current_machine))?;
    write_desired(&snapshot.desired)?;
    Ok(commit)
}

pub(crate) fn prepare_context_fanout(
    machines: impl IntoIterator<Item = String>,
    previous: Option<&str>,
    local_machine: &str,
) -> Result<Option<(String, Vec<String>, bool)>> {
    let lock = ContextLock::acquire("git")?;
    let Some(applied) = load_applied()? else {
        return Ok(None);
    };
    if previous == Some(&applied.commit) {
        return Ok(None);
    }
    let source = context_repo()?;
    let temporary = tempfile::tempdir().context("create context fanout snapshot")?;
    let snapshot = temporary.path().join("context");
    let source_arg = source.to_str().context("context path is not utf-8")?;
    let snapshot_arg = snapshot.to_str().context("snapshot path is not utf-8")?;
    git(
        &source,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--",
            source_arg,
            snapshot_arg,
        ],
    )?;
    if git(
        &snapshot,
        &["cat-file", "-e", &format!("{}^{{commit}}", applied.commit)],
    )
    .is_err()
    {
        let remote = load_manifest()?.git.remote;
        let url = git(&source, &["remote", "get-url", &remote])?;
        git(&snapshot, &["fetch", "--quiet", &url, &applied.commit])?;
    }
    git(
        &snapshot,
        &["checkout", "--quiet", "--detach", &applied.commit],
    )?;
    let _source = DeliverySource::enter(
        Some(lock._file.as_raw_fd()),
        Some(&applied.commit),
        Some(&snapshot),
    )?;
    let manifest = load_manifest()?;
    if !manifest.git.auto_deploy
        || (!manifest.git.writer_machine.is_empty() && manifest.git.writer_machine != local_machine)
    {
        return Ok(None);
    }
    let mut pending = Vec::new();
    let mut complete = true;
    for machine in machines {
        let result = (|| -> Result<bool> {
            let _pending_lock = ContextLock::acquire("pending")?;
            if load_applied_for(&machine)?.is_some_and(|peer| peer.commit == applied.commit) {
                clear_pending_bundle(&machine)?;
                return Ok(false);
            }
            if load_refused_bundle(&machine)?
                .is_some_and(|refusal| refusal.commit == applied.commit)
            {
                return Ok(false);
            }
            let queued = load_pending_bundle(&machine)?;
            if !queued
                .as_ref()
                .is_some_and(|bundle| bundle.commit == applied.commit)
            {
                store_pending_bundle_locked(&bundle_for(Some(&machine))?)?;
            }
            Ok(true)
        })();
        match result {
            Ok(true) => pending.push(machine),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(peer = %machine, "prepare context bundle failed: {error:#}");
                complete = false;
            }
        }
    }
    Ok(Some((applied.commit, pending, complete)))
}

pub fn bundle_for(machine: Option<&str>) -> Result<ContextBundle> {
    require_writer_applied_history()?;
    let snapshot = validate_context(machine)?;
    write_desired(&snapshot.desired)?;
    let bundle = create_bundle(&snapshot)?;
    store_bundle(&bundle)?;
    Ok(bundle)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::crypto::sha256_hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _guard: crate::test_env::EnvGuard,
        _state: tempfile::TempDir,
        home: tempfile::TempDir,
    }

    fn git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_output(repo: &Path, args: &[&str]) -> String {
        super::git(repo, args).unwrap()
    }

    fn fixture() -> Fixture {
        let mut guard = crate::test_env::EnvGuard::new();
        let state = tempfile::tempdir().unwrap();
        fs::create_dir(state.path().join("config")).unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        guard.set_var("TM_HOME", state.path());
        guard.set_var("HOME", home.path());
        // harness homes resolve from ambient env; clear every override so the
        // fixture cannot read or write the developer's real account dirs.
        for key in [
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "GROK_HOME",
            "GEMINI_HOME",
            "XDG_CONFIG_HOME",
            "OPENCODE_CONFIG_DIR",
            "PI_CODING_AGENT_DIR",
        ] {
            guard.remove_var(key);
        }
        let repo = state.path().join("context");
        std::fs::create_dir_all(repo.join("skills/team-machine")).unwrap();
        std::fs::write(repo.join("instructions.md"), "global\n").unwrap();
        std::fs::write(repo.join("skills/team-machine/SKILL.md"), "skill\n").unwrap();
        std::fs::write(
            repo.join("context.toml"),
            "version = 1\n[[targets]]\nid = \"claude-global\"\nharness = \"claude\"\nrequired = true\n\n[[targets]]\nid = \"codex-global\"\nharness = \"codex\"\nrequired = true\n",
        )
        .unwrap();
        std::fs::create_dir_all(state.path().join(STATE_DIR)).unwrap();
        std::fs::write(
            state.path().join(STATE_DIR).join(TARGETS_FILE),
            serde_json::to_vec(&vec![
                LocalTarget {
                    id: "claude-global".to_string(),
                    home: home.path().join(".claude"),
                },
                LocalTarget {
                    id: "codex-global".to_string(),
                    home: home.path().join(".codex"),
                },
            ])
            .unwrap(),
        )
        .unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "initial"]);
        Fixture {
            _guard: guard,
            _state: state,
            home,
        }
    }

    #[test]
    fn published_context_fans_out_from_committed_state_and_preserves_newer_pending() {
        let _fixture = fixture();
        let repo = context_repo().unwrap();
        let local = machine_id().unwrap();
        let manifest = repo.join("context.toml");
        let original = fs::read_to_string(&manifest).unwrap();
        fs::write(
            &manifest,
            original.replace("version = 1\n", "version = 1\n[git]\nauto_deploy = true\n"),
        )
        .unwrap();
        let first = publish_with_options(false).unwrap();
        fs::write(repo.join("instructions.md"), "held editor change\n").unwrap();
        let (commit, pending, complete) =
            prepare_context_fanout(["peer".to_string()], None, &local)
                .unwrap()
                .unwrap();
        assert_eq!(commit, first);
        assert!(complete);
        assert_eq!(pending, ["peer"]);
        let old = load_pending_bundle("peer").unwrap().unwrap();
        assert_eq!(old.commit, first);
        assert!(old.target_files.iter().any(|file| {
            file.source == "instructions.md" && file.sha256 == sha256_hex(b"global\n")
        }));
        assert_eq!(
            fs::read(repo.join("instructions.md")).unwrap(),
            b"held editor change\n"
        );
        assert!(
            prepare_context_fanout(["peer".to_string()], Some(&first), &local)
                .unwrap()
                .is_none()
        );

        let second = publish_with_options(false).unwrap();
        prepare_context_fanout(["peer".to_string()], None, &local)
            .unwrap()
            .unwrap();
        clear_pending_bundle_if(&old).unwrap();
        assert!(!refuse_pending_bundle_if(&old, "old refusal").unwrap());
        let newer = load_pending_bundle("peer").unwrap().unwrap();
        assert_eq!(newer.commit, second);
        assert_ne!(first, second);
        let receipt = AppliedState {
            format: newer.format,
            commit: newer.commit.clone(),
            machine_id: "peer".to_string(),
            selected_sets: newer.selected_sets.clone(),
            entries: load_desired_for("peer").unwrap().unwrap().entries,
        };
        record_remote_applied("peer", &receipt).unwrap();
        let (_, pending, complete) = prepare_context_fanout(["peer".to_string()], None, &local)
            .unwrap()
            .unwrap();
        assert!(pending.is_empty());
        assert!(complete);
        assert!(load_pending_bundle("peer").unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn drift_is_preserved_and_blocks_apply() {
        let fixture = fixture();
        let home = &fixture.home;
        apply(None).unwrap();
        fs::write(home.path().join(".claude/CLAUDE.md"), "local\n").unwrap();
        let status = status(None).unwrap();
        assert_eq!(status.state, "target-drift");
        assert!(apply(None).is_err());
        assert_eq!(
            fs::read_to_string(home.path().join(".claude/CLAUDE.md")).unwrap(),
            "local\n"
        );
    }

    #[test]
    fn a_file_the_tree_migration_parked_unedited_is_not_drift() {
        let _fixture = fixture();
        let repo = context_repo().unwrap();
        fs::write(
            repo.join("context.toml"),
            "version = 1\n[[targets]]\nid = \"claude-global\"\nharness = \"claude\"\nrequired = true\n\n[[targets]]\nid = \"codex-global\"\nharness = \"codex\"\nrequired = true\n\n[[targets]]\nid = \"team-machine-global\"\nharness = \"team-machine\"\nrequired = true\n",
        )
        .unwrap();
        fs::write(repo.join("notes.txt"), "owned\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "a machine file"]);
        apply(None).unwrap();
        let config = crate::paths::config_dir().unwrap();
        let parked = config.join(".pre-tree");
        fs::create_dir_all(&parked).unwrap();
        fs::rename(config.join("notes.txt"), parked.join("notes.txt")).unwrap();
        assert_ne!(status(None).unwrap().state, "target-drift");
        fs::write(parked.join("notes.txt"), "edited before the migration\n").unwrap();
        assert_eq!(status(None).unwrap().state, "target-drift");
    }

    #[test]
    fn status_keeps_a_dropped_file_pending_until_apply_removes_it() {
        let fixture = fixture();
        let repo = context_repo().unwrap();
        let first = apply(None).unwrap().commit;
        let skill = fixture
            .home
            .path()
            .join(".claude/skills/team-machine/SKILL.md");
        assert!(skill.exists());
        git(&repo, &["rm", "-rq", "skills/team-machine"]);
        git(&repo, &["commit", "-qm", "drop the skill"]);
        let pending = status(None).unwrap();
        assert_eq!(pending.state, "deploy-pending");
        assert_eq!(pending.applied.as_deref(), Some(first.as_str()));
        apply(None).unwrap();
        assert!(!skill.exists());
        assert_eq!(status(None).unwrap().state, "clean");
    }

    #[test]
    fn required_contract_bundle_and_receipt_cannot_omit_a_target() {
        let _fixture = fixture();
        let snapshot = validate_context(Some("peer")).unwrap();
        write_desired(&snapshot.desired).unwrap();
        let mut bundle = create_bundle(&snapshot).unwrap();
        bundle
            .target_files
            .retain(|e| !(e.target_id == "codex-global" && e.kind == "prompts"));
        let error = verify_bundle(&bundle).unwrap_err().to_string();
        assert!(
            error.contains("omits required global contract target codex-global"),
            "{error}"
        );

        let receipt = AppliedState {
            format: snapshot.desired.format,
            commit: snapshot.desired.commit,
            machine_id: snapshot.desired.machine_id,
            selected_sets: snapshot.desired.selected_sets,
            entries: snapshot.desired.entries,
        };
        record_remote_applied("peer", &receipt).unwrap();
        let mut missing = receipt.clone();
        missing
            .entries
            .retain(|e| !(e.target_id == "codex-global" && e.kind == "prompts"));
        let error = record_remote_applied("peer", &missing)
            .unwrap_err()
            .to_string();
        assert!(error.contains("required context target receipt"), "{error}");
        assert_eq!(
            load_applied_for("peer").unwrap().unwrap().entries.len(),
            receipt.entries.len()
        );
        let mut foreign = receipt.clone();
        let projection = foreign
            .entries
            .iter_mut()
            .find(|e| e.local_projection)
            .unwrap();
        projection.sha256 = sha256_hex(b"foreign");
        let error = record_remote_applied("peer", &foreign)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unauthenticated contract projection"),
            "{error}"
        );
    }

    #[test]
    fn unowned_destination_conflict_is_reported_before_mutation() {
        let fixture = fixture();
        let skill_path = fixture
            .home
            .path()
            .join(".claude/skills/team-machine/SKILL.md");
        fs::create_dir_all(skill_path.parent().unwrap()).unwrap();
        fs::write(&skill_path, b"user-owned\n").unwrap();
        assert_eq!(status(None).unwrap().state, "conflict");
        let error = apply(None).unwrap_err().to_string();
        assert!(error.contains("unowned destination") || error.contains("conflict"));
        assert_eq!(fs::read(skill_path).unwrap(), b"user-owned\n");
    }

    #[cfg(unix)]

    fn publication_fixture() -> Fixture {
        let fixture = fixture();
        let repo = context_repo().unwrap();
        let mut manifest = load_manifest().unwrap();
        manifest.git.remote = "origin".to_string();
        manifest.git.branch = "main".to_string();
        fs::write(
            repo.join(MANIFEST_FILE),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        git(&repo, &["commit", "-qam", "configure test publication"]);
        fixture
    }

    #[test]
    fn writer_authority_transfer_is_committed_by_the_current_writer() {
        let _fixture = fixture();
        let repo = context_repo().unwrap();
        let current = machine_id().unwrap();
        let mut manifest = load_manifest().unwrap();
        manifest.git.writer_machine = current.clone();
        fs::write(
            manifest_path().unwrap(),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        git(&repo, &["add", MANIFEST_FILE]);
        git(&repo, &["commit", "-qm", "assign initial writer"]);

        let commit = authority_transfer("mc-next-writer").unwrap();
        assert_eq!(commit, git_output(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(
            load_manifest().unwrap().git.writer_machine,
            "mc-next-writer"
        );
        assert!(
            authority_transfer("mc-third-writer")
                .unwrap_err()
                .to_string()
                .contains("only context writer")
        );
    }

    #[test]
    fn proposal_lifecycle_create_store_list_accept() {
        let fixture = fixture();
        let current = machine_id().unwrap();
        let mut manifest = load_manifest().unwrap();
        manifest.git.writer_machine = current.clone();
        fs::write(
            manifest_path().unwrap(),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        apply(None).unwrap();
        let target_file = fixture.home.path().join(".claude/CLAUDE.md");
        assert!(target_file.exists());

        fs::write(&target_file, "global\ncustom peer edit\n").unwrap();

        let (proposal, file, writer_machine) =
            create_proposal(&target_file, Some("added custom edit")).unwrap();
        assert_eq!(writer_machine, current);
        assert!(file.exists());
        assert_eq!(proposal.note.as_deref(), Some("added custom edit"));

        let views = list_proposals_view().unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, proposal.id);
        assert_eq!(views[0].status, "matches base");
        assert_eq!(views[0].note.as_deref(), Some("added custom edit"));

        // Accept the proposal
        let outcome = accept_proposal(&proposal.id, false).unwrap();
        assert_eq!(outcome.id, proposal.id);
        assert_eq!(outcome.source_path, "instructions.md");

        // Repo source now has the edit
        let repo = context_repo().unwrap();
        let accepted_content = fs::read_to_string(repo.join("instructions.md")).unwrap();
        assert_eq!(accepted_content, "global\ncustom peer edit\n");

        // Proposal file is deleted
        assert!(!file.exists());
        assert!(list_proposals_view().unwrap().is_empty());
    }

    #[test]
    fn proposal_operations_restricted_to_writer() {
        let fixture = fixture();
        let current = machine_id().unwrap();
        let mut manifest = load_manifest().unwrap();
        manifest.git.writer_machine = current.clone();
        fs::write(
            manifest_path().unwrap(),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        apply(None).unwrap();
        let target_file = fixture.home.path().join(".claude/CLAUDE.md");
        fs::write(&target_file, "global\nsome edit\n").unwrap();
        let (proposal, _, _) = create_proposal(&target_file, None).unwrap();

        // Change writer to someone else
        manifest.git.writer_machine = "mc-other-writer".to_string();
        fs::write(
            manifest_path().unwrap(),
            toml::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        assert!(
            list_proposals_view()
                .unwrap_err()
                .to_string()
                .contains("only context writer mc-other-writer")
        );
        assert!(
            accept_proposal(&proposal.id, false)
                .unwrap_err()
                .to_string()
                .contains("only context writer mc-other-writer")
        );
        assert!(
            reject_proposal(&proposal.id)
                .unwrap_err()
                .to_string()
                .contains("only context writer mc-other-writer")
        );
    }

    fn seed_local_publication(repo: &Path, state: &Path) -> PathBuf {
        let store = state.join(STATE_DIR).join("local-publication.git");
        git(
            repo,
            &[
                "clone",
                "-q",
                "--bare",
                repo.to_str().unwrap(),
                store.to_str().unwrap(),
            ],
        );
        let head = git_output(repo, &["rev-parse", "HEAD"]);
        git(&store, &["update-ref", "refs/heads/main", &head]);
        git(&store, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        store
    }

    fn publish_ahead(store: &Path, state: &Path, name: &str, body: &str) -> String {
        let sibling = state.join(name);
        git(
            store,
            &[
                "clone",
                "-q",
                store.to_str().unwrap(),
                sibling.to_str().unwrap(),
            ],
        );
        git(&sibling, &["config", "user.email", "test@example.com"]);
        git(&sibling, &["config", "user.name", "test"]);
        fs::write(sibling.join("instructions.md"), body).unwrap();
        git(&sibling, &["add", "instructions.md"]);
        git(&sibling, &["commit", "-qm", "published context"]);
        git(&sibling, &["push", "-q", "origin", "HEAD:main"]);
        git_output(&sibling, &["rev-parse", "HEAD"])
    }

    #[test]
    fn local_writer_preserves_edits_when_reconciling_published_history() {
        let fixture = publication_fixture();
        let repo = context_repo().unwrap();
        let state = fixture._state.path();
        let store = seed_local_publication(&repo, state);
        let sibling = state.join("same-tree");
        git(
            &store,
            &[
                "clone",
                "-q",
                store.to_str().unwrap(),
                sibling.to_str().unwrap(),
            ],
        );
        git(&sibling, &["config", "user.email", "test@example.com"]);
        git(&sibling, &["config", "user.name", "test"]);
        git(
            &sibling,
            &["commit", "--allow-empty", "-qm", "published history"],
        );
        git(&sibling, &["push", "-q", "origin", "HEAD:main"]);
        let published = git_output(&sibling, &["rev-parse", "HEAD"]);
        let prompt = repo.join("instructions.md");
        fs::write(&prompt, "staged edit\n").unwrap();
        git(&repo, &["add", "instructions.md"]);
        fs::write(&prompt, "unstaged edit\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        prepare_local_writer_history(&repo, &load_manifest().unwrap()).unwrap();
        assert_eq!(git_output(&repo, &["rev-parse", "HEAD"]), published);
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(&prompt).unwrap(), b"unstaged edit\n");

        let author = publish().unwrap();
        assert_eq!(git_output(&repo, &["rev-parse", "HEAD^"]), published);
        assert_eq!(fs::read(&prompt).unwrap(), b"unstaged edit\n");
        publish_ahead(
            &store,
            state,
            "conflicting-publication",
            "other publication\n",
        );
        fs::write(&prompt, "held after divergence\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        let error = publish().unwrap_err().to_string();
        assert!(error.contains("differs from published history"), "{error}");
        assert_eq!(git_output(&repo, &["rev-parse", "HEAD"]), author);
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(&prompt).unwrap(), b"held after divergence\n");
    }
}
