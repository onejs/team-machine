//! `tm session respawn <session> --resume --machine <target>`: carry a session to another machine
//! under the same Team Machine id, parent, and slug.
//!
//! The owner stops the session and serves exactly the files a resume needs:
//! its Team Machine record, events, terminal log, summaries, and mailbox, plus
//! the harness's own conversation state. The target pulls them through the
//! coordinator, rewrites home-relative paths, and relaunches with the
//! harness's native resume under the adopted id. The same account and harness
//! version replay the identical prompt prefix, so the provider's prompt cache
//! answers the next turn instead of a cold context (docs/session-machine-move.md).
//!
//! Every step is one [`SessionMoveAction`] on one machine, routed like any
//! other machine action. The daemon drives them in order and puts the session
//! back on its source when a step after the release fails.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accounts::AccountProvider;
use crate::commands::federated::DaemonClient;
use crate::execution_target::{MoveWorkspace, move_workspace, release_for_move};
use crate::harness::Harness;
use crate::session::{self, SessionKind, SessionRecord};

/// One `Bundle` answer. The federation link carries far larger frames, but
/// the cloud capability lane caps a body at 32 MiB and base64 adds a third.
const CHUNK_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SessionMoveAction {
    LaunchReplacement {
        source: Box<ReplacementSource>,
        body: Box<crate::commands::respawn::RespawnDaemonRequest>,
    },
    FinishReplacement {
        predecessor: String,
        successor: String,
        request_id: String,
        mail: Vec<crate::mailbox::Message>,
        activate: bool,
    },
    /// Source: validate the session and describe what the target must match.
    Prepare {
        session_id: String,
        target: String,
        /// The session is about to be replaced by a fresh successor, so a
        /// turn in flight is not lost work and the session need not be idle.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
    /// Target: refuse unless it can run this exact harness, runner, and account.
    Preflight { requirements: Box<MoveRequirements> },
    /// Source: stop the session, hand its cloud row back, freeze the file list.
    Release {
        session_id: String,
        target: String,
        /// The session is about to be replaced by a fresh successor, so a
        /// turn in flight is not lost work and the session need not be idle.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
    /// Source: the frozen file list.
    Manifest { session_id: String },
    /// Source: one byte range of one frozen file.
    Bundle {
        session_id: String,
        file: usize,
        offset: u64,
    },
    /// Target: pull the bundle from `source_machine` and install it.
    Import {
        source_machine: String,
        session_id: String,
        /// Install the native thread into this account's home here instead
        /// of the one it ran under (`tm session respawn --resume --machine --account`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// Source: the target runs the session now; retire the local copy.
    Finalize { session_id: String },
    /// Target: the source retired its copy; the imported session may publish
    /// as this machine's own now. Until this lands the import stays withheld
    /// from the cloud, so an interrupted move never leaves two publishers.
    TargetFinalize { session_id: String },
    /// Source: the move failed after release; relaunch the session here.
    Rollback { session_id: String },
    /// Target: the move failed; drop the imported record. The coordinator
    /// hands ownership back to `source_machine`.
    Abort {
        source_machine: String,
        session_id: String,
    },
}

impl SessionMoveAction {
    /// The longest a release waits for the cloud edge to drain its backlog.
    pub const RELEASE_ACK_CEILING: Duration = Duration::from_secs(240);

    pub(crate) fn replacement_predecessor(&self) -> Option<&str> {
        match self {
            Self::LaunchReplacement { source, .. } => Some(&source.record.id),
            Self::FinishReplacement { predecessor, .. } => Some(predecessor),
            _ => None,
        }
    }

    /// How long the coordinator waits for the machine to answer this step.
    pub fn timeout(&self) -> Duration {
        match self {
            Self::Import { .. } | Self::LaunchReplacement { .. } => Duration::from_secs(660),
            Self::Rollback { .. } => Duration::from_secs(150),
            // the stop or record removal, then a cloud backlog drain of up to
            // the ceiling
            Self::Release { .. } | Self::Abort { .. } => {
                Self::RELEASE_ACK_CEILING + Duration::from_secs(60)
            }
            _ => Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplacementSource {
    record: SessionRecord,
    source_home: String,
    project: Option<crate::projects::ProjectIdentity>,
    worktree: Option<crate::worktree_lifecycle::MovedWorktree>,
    pub(crate) brief: Option<String>,
}

#[derive(Debug)]
pub(crate) struct ReplacementRefused(pub(crate) String);

impl std::fmt::Display for ReplacementRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReplacementRefused {}

impl ReplacementSource {
    pub(crate) fn capture(
        record: &SessionRecord,
        request: &crate::commands::respawn::RespawnDaemonRequest,
    ) -> Result<Self> {
        anyhow::ensure!(
            !cloud_publish_withheld(&record.id),
            "session is already moving"
        );
        let cwd = Path::new(&record.cwd);
        let (project, worktree) = if request.cwd.is_some() {
            (None, None)
        } else {
            crate::execution_target::snapshot_for_move(record)?;
            let mut worktree = crate::worktree_lifecycle::move_worktree(cwd)
                .with_context(|| format!("read source workspace {}", cwd.display()))?;
            if let Some(tree) = &mut worktree {
                tree.capture_changes(cwd, true)?;
                tree.publish(cwd)?;
            }
            (crate::projects::ProjectIdentity::derive(cwd), worktree)
        };
        let brief = match std::fs::read_to_string(crate::paths::launch_brief_path(&record.id)?) {
            Ok(brief) => Some(brief),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            record: record.clone(),
            source_home: home()?.to_string_lossy().into_owned(),
            project,
            worktree,
            brief,
        })
    }

    pub(crate) fn materialize(
        self,
        request: &crate::commands::respawn::RespawnDaemonRequest,
    ) -> Result<SessionRecord> {
        let home = home()?;
        let source_cwd = &self.record.cwd;
        let cwd = if let Some(cwd) = &request.cwd {
            cwd.clone()
        } else {
            let project = target_cwd(source_cwd, &self.source_home, &home, self.project.as_ref())?;
            match (&self.worktree, &request.worktree) {
                (Some(tree), None) => crate::worktree_lifecycle::recreate_moved_worktree(
                    Path::new(&project),
                    &self.record.id,
                    tree,
                )?
                .to_string_lossy()
                .into_owned(),
                _ => project,
            }
        };
        let mut value = serde_json::to_value(&self.record)?;
        rehome_strings(&mut value, &|path| {
            if request.cwd.is_none()
                && let Some(rest) = path.strip_prefix(source_cwd)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return format!("{cwd}{rest}");
            }
            map_home(path, &self.source_home, &home)
        });
        let mut record: SessionRecord = serde_json::from_value(value)?;
        record.cwd = cwd;
        record.machine_id = crate::machine::this_machine_id();
        record.socket_path = crate::paths::socket_path(&record.id)?;
        record.pty_log_path = crate::paths::pty_log_path(&record.scope, &record.id)?;
        record.events_path = crate::paths::events_path(&record.scope, &record.id)?;
        record.summary_path = crate::paths::summary_path(&record.scope, &record.id)?;
        Ok(record)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveRequirements {
    pub session_id: String,
    pub harness: Harness,
    pub runner: String,
    pub cwd: String,
    pub source_home: String,
    /// The cwd's project, so the target lands in its own checkout of it.
    #[serde(default)]
    pub project: Option<crate::projects::ProjectIdentity>,
    #[serde(default)]
    pub(crate) worktree: Option<crate::worktree_lifecycle::MovedWorktree>,
    #[serde(default)]
    pub account: Option<MoveAccount>,
    #[serde(default)]
    pub harness_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveAccount {
    pub provider: String,
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PreflightReport {
    pub cwd: String,
    pub harness_version: String,
    /// What already guarantees the next turn misses the provider cache. Empty
    /// means the resumed prompt prefix is byte-identical.
    #[serde(default)]
    pub cold_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveManifest {
    pub session_id: String,
    pub target: String,
    pub source_home: String,
    #[serde(default)]
    pub project: Option<crate::projects::ProjectIdentity>,
    #[serde(default)]
    pub(crate) worktree: Option<crate::worktree_lifecycle::MovedWorktree>,
    /// The harness home the native files live under on the source (the
    /// account's `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, ...). The target maps it
    /// onto its own home for the same account.
    #[serde(default)]
    pub native_home: Option<String>,
    pub record: SessionRecord,
    pub files: Vec<MoveFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveFile {
    pub role: FileRole,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileRole {
    /// The archived Team Machine record, rewritten for the target.
    Record,
    /// Events, terminal log, summaries, and mailbox.
    State,
    /// The harness's own conversation state.
    Native,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleChunk {
    pub data: String,
    pub eof: bool,
}

// ---- source side ----------------------------------------------------------

pub fn prepare(session_id: &str, target: &str, replace: bool) -> Result<MoveRequirements> {
    let this = crate::machine::this_machine_id().context("machine identity is unavailable")?;
    if target == this {
        bail!("session `{session_id}` already runs on this machine");
    }
    let record = load_movable(session_id, replace)?;
    if cloud_publish_withheld(session_id) {
        bail!("session `{session_id}` is already being moved");
    }
    native_files(&record)?;
    let env = crate::commands::respawn::launch_env_from_record(&record)?;
    Ok(MoveRequirements {
        session_id: record.id.clone(),
        harness: record.harness,
        runner: record.runner.clone().unwrap_or_default(),
        cwd: record.cwd.clone(),
        source_home: home()?.to_string_lossy().into_owned(),
        project: crate::projects::ProjectIdentity::derive(Path::new(&record.cwd)),
        worktree: crate::worktree_lifecycle::move_worktree(Path::new(&record.cwd))?,
        account: move_account(&record),
        harness_version: harness_version(record.harness, env),
    })
}

fn load_movable(session_id: &str, replace: bool) -> Result<SessionRecord> {
    let mut record = session::load_record(session_id)?;
    crate::authorization::refuse_finished_relaunch(&record, false)?;
    if record.state == crate::state::State::Exited || !session::is_record_live_fresh(&record) {
        bail!("session `{session_id}` has exited; only live agents can move");
    }
    session::enrich_derived_from_events(&mut record);
    let id = &record.id;
    if record.kind != SessionKind::Worker {
        bail!(
            "session `{id}` is a {} sidecar, not an agent",
            record.kind.as_str()
        );
    }
    if !record.headless {
        bail!("session `{id}` is attached to a terminal; only detached agents move");
    }
    if harness_resume(&record).is_none() {
        bail!(
            "session `{id}` has no native {} conversation to resume elsewhere",
            record.harness.as_str()
        );
    }
    if record.runner.is_none() {
        bail!("session `{id}` has no captured runner, so the target cannot relaunch it");
    }
    // a session wedged on its account's limit holds no turn in flight, and
    // moving it (with --account) is how it leaves a machine that no longer
    // runs agents.
    if !replace
        && !matches!(
            record.state,
            crate::state::State::Idle | crate::state::State::LimitWedged
        )
    {
        bail!(
            "session `{id}` is {}; move it once it is idle",
            record.state.as_str()
        );
    }
    Ok(record)
}

pub(crate) fn harness_resume(record: &SessionRecord) -> Option<Vec<std::ffi::OsString>> {
    let native = record.harness_session_id.as_deref()?.trim();
    if native.is_empty() || native_home_key(record.harness).is_none() {
        return None;
    }
    let mut argv = crate::commands::resume::harness_resume_argv(record.harness, native)?;
    if record.harness == Harness::Codex {
        // the native thread keeps its previous cwd unless the resume overrides it.
        argv.extend(["--cd".into(), record.cwd.clone().into()]);
    }
    Some(argv)
}

fn move_account(record: &SessionRecord) -> Option<MoveAccount> {
    let account = record.launch_account.as_ref()?;
    let name = account.name.clone()?;
    let email = AccountProvider::parse(&account.provider)
        .ok()
        .and_then(|provider| {
            let cfg = crate::config_engine::runtime_global_snapshot().ok()?;
            crate::accounts::account_identity(cfg.as_ref(), &provider, &name).ok()?
        })
        .and_then(|identity| identity.email);
    Some(MoveAccount {
        provider: account.provider.clone(),
        name,
        email,
    })
}

/// Stop the session and freeze the file list the target will pull. The
/// daemon hands the session's cloud row back before answering.
pub fn release(session_id: &str, target: &str, replace: bool) -> Result<Option<MoveManifest>> {
    let record = load_movable(session_id, replace)?;
    // flag the move before the stop: both the stop and the exiting wrapper
    // spare the session's children while rollback or finalize owns the move.
    if !claim_release(session_id, target)? {
        return Ok(None);
    }
    let record = release_for_move(&record, || stop_for_move(record.clone()))?;
    let cwd = Path::new(&record.cwd);
    let mut worktree = crate::worktree_lifecycle::move_worktree(cwd)?;
    if let Some(tree) = &mut worktree {
        tree.capture_changes(cwd, false)?;
        tree.publish(cwd)?;
    }
    let mut files = Vec::new();
    for (role, path) in tm_files(&record)?.into_iter().chain(
        native_files(&record)?
            .into_iter()
            .map(|path| (FileRole::Native, path)),
    ) {
        let (size, sha256) = digest(&path)?;
        files.push(MoveFile {
            role,
            path: path.to_string_lossy().into_owned(),
            size,
            sha256,
        });
    }
    let manifest = MoveManifest {
        session_id: session_id.to_string(),
        target: target.to_string(),
        source_home: home()?.to_string_lossy().into_owned(),
        project: crate::projects::ProjectIdentity::derive(Path::new(&record.cwd)),
        worktree,
        native_home: native_home(&record)?.map(|path| path.to_string_lossy().into_owned()),
        record,
        files,
    };
    let marker = marker_path(session_id)?;
    std::fs::create_dir_all(marker.parent().context("move marker has no parent")?)?;
    crate::paths::atomic_write_private(&marker, &serde_json::to_vec_pretty(&manifest)?)?;
    Ok(Some(manifest))
}

fn stop_for_move(mut record: SessionRecord) -> Result<SessionRecord> {
    let id = record.id.clone();
    if !session::is_record_live(&record) {
        return Ok(record);
    }
    crate::commands::control_verbs::stop_with_actor(
        &id,
        &crate::events::ActionActor::system("session move"),
        Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
    )
    .with_context(|| format!("stop `{id}` before moving it"))?;
    let started = Instant::now();
    loop {
        record = session::load_record(&id)?;
        if !session::is_record_live(&record) {
            return Ok(record);
        }
        if started.elapsed() > Duration::from_secs(30) {
            bail!("session `{id}` did not stop within 30s");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// the first release owns rollback. a second move gets a busy response before
/// stopping the session or handing its cloud row back.
fn claim_release(session_id: &str, target: &str) -> Result<bool> {
    if cloud_publish_withheld(session_id) {
        return Ok(false);
    }
    let releasing = releasing_path(session_id)?;
    std::fs::create_dir_all(releasing.parent().context("move marker has no parent")?)?;
    // a lapsed flag is a release that died, not a move in progress. a fresh one
    // stays, so `create_new` below still refuses a concurrent claim.
    if releasing.exists() && !is_moving_away(session_id) {
        clear_releasing(session_id)?;
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&releasing)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("claim move `{session_id}`")),
    };
    file.write_all(target.as_bytes())?;
    file.sync_all()?;
    Ok(true)
}

pub fn manifest(session_id: &str) -> Result<MoveManifest> {
    let path = marker_path(session_id)?;
    let bytes = std::fs::read(&path)
        .with_context(|| format!("session `{session_id}` is not released for a move"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn bundle(session_id: &str, file: usize, offset: u64) -> Result<BundleChunk> {
    let manifest = manifest(session_id)?;
    let entry = manifest
        .files
        .get(file)
        .with_context(|| format!("move bundle has no file {file}"))?;
    let mut handle =
        std::fs::File::open(&entry.path).with_context(|| format!("open {}", entry.path))?;
    handle.seek(SeekFrom::Start(offset))?;
    let want = CHUNK_BYTES.min(entry.size.saturating_sub(offset));
    let mut data = vec![0; want as usize];
    handle.read_exact(&mut data)?;
    Ok(BundleChunk {
        data: base64::engine::general_purpose::STANDARD.encode(&data),
        eof: offset + want >= entry.size,
    })
}

/// The target runs the session now. The local copy leaves every listing for
/// `moved/<id>/`, where it stays for recovery. The retirement fence goes down
/// first and never lifts: from here this machine publishes nothing for the
/// session until an import brings it back. The move marker and release flag
/// stay until [`complete_finalize`], so a failed local cleanup between the two
/// leaves the step retryable. Idempotent.
pub fn retire(session_id: &str) -> Result<()> {
    let manifest = manifest(session_id)?;
    write_retired(session_id, &manifest.target)?;
    let cwd = Path::new(&manifest.record.cwd);
    move_workspace(cwd, Some(&manifest.record), MoveWorkspace::Relinquish)?;
    if manifest.worktree.is_some()
        && let Some(root) = crate::git::toplevel(cwd)
    {
        crate::worktree_lifecycle::on_explicit_remove(session_id, &root)?;
    }
    let root = crate::paths::state_dir()?.join("moved").join(session_id);
    let home = home()?;
    for file in &manifest.files {
        let path = Path::new(&file.path);
        let relative = path.strip_prefix(&home).unwrap_or(path);
        let relative = relative.strip_prefix("/").unwrap_or(relative);
        let destination = root.join(relative);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::rename(path, &destination) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error)
                if error.raw_os_error() == Some(libc::EXDEV)
                    || error.kind() == std::io::ErrorKind::CrossesDevices =>
            {
                std::fs::copy(path, &destination)
                    .with_context(|| format!("retire copy {}", path.display()))?;
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(err)
                            .with_context(|| format!("retire remove {}", path.display()));
                    }
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("retire {}", path.display()));
            }
        }
    }
    Ok(())
}

/// The source's local rows are gone: drop the move marker and release flag.
/// The retirement fence outlives both.
pub fn complete_finalize(session_id: &str) -> Result<()> {
    session::forget_load_record_resolution(session_id);
    std::fs::remove_file(marker_path(session_id)?)?;
    clear_releasing(session_id)?;
    Ok(())
}

/// The move failed after release: bring the session back up here on its own
/// native thread, exactly as `tm session resume` would.
pub fn rollback(session_id: &str) -> Result<()> {
    let path = marker_path(session_id)?;
    if path.try_exists()? {
        std::fs::remove_file(&path)?;
    } else if !releasing_path(session_id)?.try_exists()? {
        return Ok(());
    }
    let record = session::load_record(session_id)?;
    move_workspace(
        Path::new(&record.cwd),
        Some(&record),
        MoveWorkspace::Prepare,
    )?;
    if !session::is_record_live(&record) {
        let argv = harness_resume(&record).context("harness has no native resume command")?;
        let request = crate::commands::resume::resume_spawn_request(
            &record,
            argv,
            None,
            record.machine_id.clone(),
            false,
        )?;
        // the relaunch reuses this id: stamp it so the wait ignores the
        // previous attempt's exited record (see `wait_for_ready_since`).
        let relaunched_at_ms = session::now_ms();
        let id = crate::commands::spawn::spawn_one(&request)?;
        crate::commands::spawn::wait_for_ready_since(
            &id,
            Duration::from_secs(90),
            relaunched_at_ms,
        )?;
    }
    // only now: a release that failed after its stop can still have the old
    // wrapper's cascade in flight. from here the relaunched session's own
    // stops must cascade again.
    move_workspace(
        Path::new(&record.cwd),
        Some(&record),
        MoveWorkspace::Complete,
    )?;
    clear_releasing(session_id)
}

fn tm_files(record: &SessionRecord) -> Result<Vec<(FileRole, PathBuf)>> {
    let id = &record.id;
    let scope = &record.scope;
    let archived = crate::paths::archived_record_path(scope, id)?;
    if !archived.is_file() {
        bail!(
            "session `{id}` has no archived record at {}",
            archived.display()
        );
    }
    let mut files = vec![(FileRole::Record, archived)];
    // the timeline cursor stays behind on purpose: without it the target
    // republishes the whole timeline under its own ownership.
    let logs = crate::paths::scope_logs_dir(scope)?;
    for suffix in [
        "events.jsonl",
        "pty.log",
        "run.log",
        "events.delivery-receipts",
    ] {
        files.push((FileRole::State, logs.join(format!("{id}.{suffix}"))));
    }
    let summaries = crate::paths::scope_summaries_dir(scope)?;
    for suffix in ["md", "summaries.jsonl", "consumed"] {
        files.push((FileRole::State, summaries.join(format!("{id}.{suffix}"))));
    }
    files.retain(|(_, path)| path.is_file());
    let mailbox = crate::paths::scope_dir(scope)?.join("mailbox").join(id);
    files.extend(
        walk(&mailbox)?
            .into_iter()
            .map(|path| (FileRole::State, path)),
    );
    Ok(files)
}

/// The env var naming the directory a harness keeps its conversations under.
pub(crate) fn native_home_key(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::Claude => Some("CLAUDE_CONFIG_DIR"),
        Harness::Codex => Some("CODEX_HOME"),
        Harness::Muse => Some("TM_MUSE_HOME"),
        Harness::Grok => Some("GROK_HOME"),
        Harness::Agy => Some("HOME"),
        _ => None,
    }
}

/// The harness home this session launched with; `None` means its default
/// under `$HOME`.
fn native_home(record: &SessionRecord) -> Result<Option<PathBuf>> {
    let key = native_home_key(record.harness).context("harness has no native home")?;
    let env = crate::commands::respawn::launch_env_from_record(record)?;
    Ok(env.get(key).map(PathBuf::from))
}

/// The harness's own conversation state for one native id: what its resume
/// reads, and nothing it rebuilds on its own.
pub(crate) fn native_files(record: &SessionRecord) -> Result<Vec<PathBuf>> {
    native_files_at(
        record,
        native_home(record)?.as_deref(),
        Path::new(&record.cwd),
        true,
    )
}

fn native_files_at(
    record: &SessionRecord,
    launched: Option<&Path>,
    cwd: &Path,
    source: bool,
) -> Result<Vec<PathBuf>> {
    let native = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "." && *id != ".." && !id.contains(['/', '\\']))
        .context("session has no valid native conversation id")?;
    let home = home()?;
    let root = |default: &str| launched.map_or_else(|| home.join(default), Path::to_path_buf);
    let mut required = Vec::new();
    let mut optional = Vec::new();
    match record.harness {
        Harness::Claude => {
            let config = root(".claude");
            let project = config
                .join("projects")
                .join(claude_project_key(&cwd.to_string_lossy()));
            required.push(project.join(format!("{native}.jsonl")));
            optional.push(project.join(native));
            optional.push(config.join("file-history").join(native));
        }
        Harness::Codex => {
            let suffix = format!("-{native}.jsonl");
            let root = launched
                .map(Path::to_path_buf)
                .unwrap_or_else(crate::external_codex::codex_home);
            let mut rollouts = Vec::new();
            for dir in if source {
                &["sessions"][..]
            } else {
                &["sessions", "archived_sessions"][..]
            } {
                rollouts.extend(walk(&root.join(dir))?.into_iter().filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                }));
            }
            if source && rollouts.len() != 1 {
                bail!(
                    "expected one codex rollout for thread {native} in {}, found {}",
                    root.display(),
                    rollouts.len()
                );
            }
            return Ok(rollouts);
        }
        Harness::Muse => {
            let sessions = muse_sessions(launched, &home);
            let dated = walk_dirs(&sessions, 3)
                .into_iter()
                .find(|path| path.file_name().and_then(|name| name.to_str()) == Some(native))
                .with_context(|| format!("no muse session directory for {native}"))?;
            required.push(dated);
            optional.push(sessions.join(".msp-view-v1").join(native));
        }
        Harness::Grok => {
            required.push(
                root(".grok")
                    .join("sessions")
                    .join(crate::activity::encode_session_group(cwd))
                    .join(native),
            );
        }
        Harness::Agy => {
            let cli = root("").join(".gemini/antigravity-cli");
            let db = cli.join("conversations").join(format!("{native}.db"));
            optional.push(db.with_extension("db-wal"));
            required.push(db);
            optional.push(cli.join("brain").join(native));
        }
        other => bail!("the {} harness has no movable native state", other.as_str()),
    }
    let mut files = Vec::new();
    for path in required {
        let entries = walk(&path)?;
        if source && entries.is_empty() {
            bail!(
                "{} resume state for `{}` is missing at {}",
                record.harness.as_str(),
                record.id,
                path.display()
            );
        }
        files.extend(entries);
    }
    for path in optional {
        files.extend(walk(&path)?);
    }
    Ok(files)
}

/// Where Muse keeps its sessions: under an account profile's data root, or
/// the CLI's own default without one.
fn muse_sessions(muse_home: Option<&Path>, home: &Path) -> PathBuf {
    match muse_home {
        Some(muse_home) => muse_home.join("data/muse/sessions"),
        None => home.join(".local/share/muse/sessions"),
    }
}

/// Copy a session's native conversation from the harness home it launched
/// with into `target_env`'s home, so a resume under another account finds the
/// thread. A divergent target copy refuses the transfer. A resume that also runs from `target_cwd`
/// gets the files under the key it will look in (Claude's `projects/<cwd>`,
/// Grok's `sessions/<cwd>`); harnesses that find a thread by id need no
/// rekeying. The originals stay where they are.
pub(crate) fn carry_native_thread_to(
    record: &SessionRecord,
    target_env: &BTreeMap<String, String>,
    target_cwd: &Path,
) -> Result<()> {
    for (path, destination) in plan_native_thread_carry(record, target_env, target_cwd)? {
        let parent = destination
            .parent()
            .context("thread destination has no parent")?;
        std::fs::create_dir_all(parent)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        std::io::copy(&mut std::fs::File::open(&path)?, &mut staged)?;
        staged.as_file().sync_all()?;
        if destination.try_exists()?
            && std::fs::symlink_metadata(&destination)?.is_file()
            && is_older_jsonl(&destination, staged.path())?
        {
            staged.persist(&destination).map_err(|error| error.error)?;
            continue;
        }
        if let Err(error) = staged.persist_noclobber(&destination)
            && (error.error.kind() != std::io::ErrorKind::AlreadyExists
                || !std::fs::symlink_metadata(&destination)?.is_file()
                || !same_bytes(&path, &destination)?)
        {
            return Err(error.error).with_context(|| {
                format!(
                    "install native thread without overwriting {}",
                    destination.display()
                )
            });
        }
    }
    Ok(())
}

/// Decide the copies [`carry_native_thread_to`] would make, without writing
/// anything. The caller plans before the stop, so a divergent target, a bound
/// thread, or a missing one refuses while the session is untouched, then
/// carries after the teardown, when the harness is gone and the planned files
/// are final. Planning twice is load-bearing: a live harness keeps writing
/// until the stop, so only the post-stop plan sees the files the copy reads.
pub(crate) fn plan_native_thread_carry(
    record: &SessionRecord,
    target_env: &BTreeMap<String, String>,
    target_cwd: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let default = match record.harness {
        Harness::Claude => home()?.join(".claude"),
        Harness::Codex => crate::external_codex::codex_home(),
        Harness::Grok => home()?.join(".grok"),
        Harness::Muse => {
            let launched = native_home(record)?;
            let requested = target_env.get("TM_MUSE_HOME").map(PathBuf::from);
            if launched != requested {
                bail!("{}", muse_thread_is_account_bound(&record.id));
            }
            return Ok(Vec::new());
        }
        _ => return Ok(Vec::new()),
    };
    let key = native_home_key(record.harness).context("harness has no native home")?;
    let source = native_home(record)?.unwrap_or_else(|| default.clone());
    let target = target_env.get(key).map(PathBuf::from).unwrap_or(default);
    let source_cwd = Path::new(&record.cwd);
    if source == target && (source_cwd == target_cwd || record.harness == Harness::Codex) {
        return Ok(Vec::new());
    }
    // decide every file before copying any: a divergent target would silently
    // swap turns, so refuse before the caller stops anything.
    let mut expected = BTreeMap::new();
    for path in native_files(record)? {
        let relative = path.strip_prefix(&source)?;
        let relative = rekey_for_cwd(record.harness, relative, source_cwd, target_cwd);
        let destination = target.join(relative);
        expected.insert(destination, path);
    }
    for path in native_files_at(record, Some(&target), target_cwd, false)? {
        if !expected.contains_key(&path) {
            bail!(
                "{} already holds a different copy of session `{}`'s native thread",
                path.display(),
                record.id
            );
        }
    }
    let mut copies = Vec::new();
    for (destination, path) in expected {
        if destination.try_exists()? {
            if std::fs::symlink_metadata(&destination)?.is_file()
                && same_bytes(&path, &destination)?
            {
                continue;
            }
            if !std::fs::symlink_metadata(&destination)?.is_file()
                || !is_older_jsonl(&destination, &path)?
            {
                bail!(
                    "{} already holds a different copy of session `{}`'s native thread than {}",
                    destination.display(),
                    record.id,
                    path.display()
                );
            }
        }
        copies.push((path, destination));
    }
    Ok(copies)
}

fn is_older_jsonl(older: &Path, newer: &Path) -> Result<bool> {
    if older.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return Ok(false);
    }
    let (mut old, mut new) = (std::fs::File::open(older)?, std::fs::File::open(newer)?);
    if old.metadata()?.len() >= new.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let read = old.read(&mut left)?;
        if read == 0 {
            return Ok(true);
        }
        new.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

pub(crate) fn ensure_native_account_switch(record: &SessionRecord) -> Result<()> {
    match record.harness {
        Harness::Claude | Harness::Codex | Harness::Grok => Ok(()),
        Harness::Muse => bail!("{}", muse_thread_is_account_bound(&record.id)),
        harness => bail!(
            "{} session `{}` cannot resume under another account; use a fresh handoff",
            harness.as_str(),
            record.id
        ),
    }
}

/// Whether two files hold the same bytes.
fn same_bytes(a: &Path, b: &Path) -> Result<bool> {
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

/// Where a native file under the harness home lives once the session runs from
/// `target_cwd`: only the cwd-keyed directory name changes.
fn rekey_for_cwd(
    harness: Harness,
    relative: &Path,
    source_cwd: &Path,
    target_cwd: &Path,
) -> PathBuf {
    let (root, from, to) = match harness {
        Harness::Claude => (
            "projects",
            claude_project_key(&source_cwd.to_string_lossy()),
            claude_project_key(&target_cwd.to_string_lossy()),
        ),
        Harness::Grok => (
            "sessions",
            crate::activity::encode_session_group(source_cwd),
            crate::activity::encode_session_group(target_cwd),
        ),
        _ => return relative.to_path_buf(),
    };
    match relative.strip_prefix(Path::new(root).join(from)) {
        Ok(rest) => Path::new(root).join(to).join(rest),
        Err(_) => relative.to_path_buf(),
    }
}

/// Claude groups a project's conversations under the cwd with every
/// character outside `[A-Za-z0-9]` replaced by `-`.
fn claude_project_key(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn harness_version(harness: Harness, env: BTreeMap<String, String>) -> Option<String> {
    let mut command = crate::accounts::real_cli_command(harness.as_str());
    command.arg("--version").envs(env);
    crate::accounts::disable_cli_autoupdate(&mut command, harness);
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.lines().next()?.trim();
    (output.status.success() && !version.is_empty()).then(|| version.to_string())
}

// ---- target side ----------------------------------------------------------

pub fn preflight(requirements: &MoveRequirements) -> Result<PreflightReport> {
    let home = home()?;
    let project_cwd = target_cwd(
        &requirements.cwd,
        &requirements.source_home,
        &home,
        requirements.project.as_ref(),
    )?;
    let cwd = match &requirements.worktree {
        Some(tree) => crate::worktree_lifecycle::moved_worktree_path(
            Path::new(&project_cwd),
            &requirements.session_id,
            tree,
        )?
        .to_string_lossy()
        .into_owned(),
        None => project_cwd.clone(),
    };
    let cwd_metadata = std::fs::metadata(&project_cwd).with_context(|| {
        format!(
            "cannot read move target working directory `{cwd}`; prepare it on the target machine before moving"
        )
    })?;
    if !cwd_metadata.is_dir() {
        bail!("move target working directory `{cwd}` is not a directory");
    }
    if let Ok(record) = session::load_record(&requirements.session_id)
        && session::is_record_live(&record)
    {
        bail!("session `{}` is already live here", requirements.session_id);
    }
    let snapshot = crate::config_engine::runtime_snapshot(Path::new(&project_cwd))?;
    // a move is a launch here, so a builder-only machine refuses it like a pinned run.
    if let Some(reason) = snapshot.machine_refuses_runners() {
        bail!("{reason}");
    }
    let (runner, _) = crate::launch_plan::configured_runner(&snapshot, &requirements.runner)
        .with_context(|| format!("runner `{}` is not configured here", requirements.runner))?;
    if snapshot
        .local_machine_policy()
        .is_some_and(|policy| policy.allowed_accounts.is_some())
    {
        let account = requirements
            .account
            .as_ref()
            .context("machine account policy requires a configured named account for a move")?;
        if let Some(reason) =
            snapshot.machine_account_refusal(Some(&account.provider), Some(&account.name))
        {
            bail!("{reason}");
        }
    }
    let harness = requirements.harness.as_str();
    if Harness::parse(&runner.value.adapter) != Some(requirements.harness)
        && !runner.value.harnesses.contains_key(harness)
    {
        bail!(
            "runner `{}` runs `{}` here, not {harness}",
            requirements.runner,
            runner.value.adapter
        );
    }
    let mut env = BTreeMap::new();
    if let Some(account) = &requirements.account {
        let provider = AccountProvider::parse(&account.provider)?;
        let cfg = crate::config_engine::runtime_global_snapshot()?;
        let missing = || {
            format!(
                "{} account `{}` is not configured here",
                account.provider, account.name
            )
        };
        let status =
            crate::accounts::account_statuses(cfg.as_ref(), &provider, Some(&account.name))
                .with_context(missing)?
                .into_iter()
                .next()
                .with_context(missing)?;
        if status.status == crate::accounts::AccountStatus::SignedOut
            || crate::accounts::snapshot_signed_in(&status) == Some(false)
        {
            bail!(
                "{} account `{}` is signed out here",
                account.provider,
                account.name
            );
        }
        let here = crate::accounts::account_identity(cfg.as_ref(), &provider, &account.name)?
            .and_then(|identity| identity.email);
        if let (Some(source), Some(here)) = (account.email.as_deref(), here.as_deref())
            && !source.eq_ignore_ascii_case(here)
        {
            bail!(
                "{} account `{}` is {here} here but {source} on the source machine",
                account.provider,
                account.name
            );
        }
        env = crate::accounts::account_env(cfg.as_ref(), &provider, &account.name)?;
    }
    let harness_version = harness_version(requirements.harness, env)
        .with_context(|| format!("{harness} is not installed here"))?;
    let mut cold_reasons = Vec::new();
    if requirements.harness_version.as_deref() != Some(harness_version.as_str()) {
        cold_reasons.push(format!(
            "{harness} is {harness_version} here but {} on the source",
            requirements.harness_version.as_deref().unwrap_or("unknown")
        ));
    }
    if cwd != requirements.cwd {
        cold_reasons.push(format!("the working directory becomes {cwd}"));
    }
    Ok(PreflightReport {
        cwd,
        harness_version,
        cold_reasons,
    })
}

/// Pull a released session from its source and install it for adoption.
pub fn import(
    source_machine: &str,
    session_id: &str,
    account: Option<&str>,
) -> Result<SessionRecord> {
    if let Ok(record) = session::load_record(session_id)
        && session::is_record_live(&record)
    {
        bail!("session `{session_id}` is already live here");
    }
    let client = DaemonClient::load_fleet()?;
    let manifest: MoveManifest = step(
        &client,
        source_machine,
        SessionMoveAction::Manifest {
            session_id: session_id.to_string(),
        },
    )?;
    if manifest.session_id != session_id
        || manifest.record.id != session_id
        || crate::machine::this_machine_id().as_deref() != Some(manifest.target.as_str())
    {
        bail!("source move manifest for `{session_id}` names another session or target");
    }
    let home = home()?;
    let source_cwd = manifest.record.cwd.clone();
    let project_cwd = target_cwd(
        &source_cwd,
        &manifest.source_home,
        &home,
        manifest.project.as_ref(),
    )?;
    let target_cwd = match &manifest.worktree {
        Some(tree) => crate::worktree_lifecycle::moved_worktree_path(
            Path::new(&project_cwd),
            session_id,
            tree,
        )?
        .to_string_lossy()
        .into_owned(),
        None => project_cwd.clone(),
    };
    // the same account's harness home here, which need not sit where the
    // plain home mapping would put it.
    let target_native_home = match (&manifest.native_home, &manifest.record.launch_account) {
        (Some(_), Some(launched)) => match (
            account.or(launched.name.as_deref()),
            native_home_key(manifest.record.harness),
        ) {
            (Some(name), Some(key)) => {
                let provider = AccountProvider::parse(&launched.provider)?;
                let cfg = crate::config_engine::runtime_global_snapshot()?;
                crate::accounts::account_env(cfg.as_ref(), &provider, name)?.remove(key)
            }
            _ => None,
        },
        _ => None,
    };
    let rehome = |text: &str| -> String {
        // the session's own directory lands in the target's checkout, which
        // need not sit at the same home-relative path.
        if let Some(rest) = text.strip_prefix(source_cwd.as_str())
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("{target_cwd}{rest}");
        }
        if let (Some(from), Some(to)) = (&manifest.native_home, &target_native_home)
            && let Some(rest) = text.strip_prefix(from.as_str())
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("{to}{rest}");
        }
        map_home(text, &manifest.source_home, &home)
    };
    let rewrite = |path: &str| -> PathBuf {
        let path = path
            .replace(
                &format!("/projects/{}/", claude_project_key(&source_cwd)),
                &format!("/projects/{}/", claude_project_key(&target_cwd)),
            )
            .replace(
                &format!(
                    "/sessions/{}/",
                    crate::activity::encode_session_group(Path::new(&source_cwd))
                ),
                &format!(
                    "/sessions/{}/",
                    crate::activity::encode_session_group(Path::new(&target_cwd))
                ),
            );
        PathBuf::from(rehome(&path))
    };
    // every path this import is about to install, resolved before the first
    // byte lands. the marker goes down first so an import that dies halfway
    // still aborts completely, and while it stands the session stays withheld
    // from the cloud: the edge still holds the source's row, so publishing
    // this copy as the target's own would wedge the writer on a refusal.
    let destinations: Vec<PathBuf> = manifest
        .files
        .iter()
        .map(|file| rewrite(&file.path))
        .collect();
    let imported_marker = imported_path(session_id)?;
    // the fence this import is about to lift, kept so an abort puts it back.
    // a retried import finds the first attempt's marker already holding it.
    let retired_by = match std::fs::read(&imported_marker)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ImportedMarker>(&bytes).ok())
    {
        Some(previous) => previous.retired_by,
        None => retired_owner(session_id)?,
    };
    let marker = ImportedMarker {
        source_machine: source_machine.to_string(),
        session_id: session_id.to_string(),
        scope: manifest.record.scope.clone(),
        files: destinations
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        retired_by,
        worktree: manifest.worktree.as_ref().map(|_| target_cwd.clone()),
    };
    std::fs::create_dir_all(
        imported_marker
            .parent()
            .context("move marker has no parent")?,
    )?;
    crate::paths::atomic_write_private(&imported_marker, &serde_json::to_vec_pretty(&marker)?)?;
    // a session moving back onto a machine that once retired it: this machine
    // owns it again. the import marker above already withholds it, so the
    // fence lifts with no gap.
    clear_retired(session_id)?;
    if let Some(tree) = &manifest.worktree {
        crate::worktree_lifecycle::recreate_moved_worktree(
            Path::new(&project_cwd),
            session_id,
            tree,
        )?;
    }
    let mut record = None;
    for (index, file) in manifest.files.iter().enumerate() {
        let destination = destinations[index].clone();
        let partial = PathBuf::from(format!("{}.tm-move-partial", destination.display()));
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&partial)
            .with_context(|| format!("create {}", partial.display()))?;
        let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let mut offset = 0;
        loop {
            let chunk: BundleChunk = step(
                &client,
                source_machine,
                SessionMoveAction::Bundle {
                    session_id: session_id.to_string(),
                    file: index,
                    offset,
                },
            )?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(chunk.data)?;
            hasher.update(&bytes);
            out.write_all(&bytes)?;
            offset += bytes.len() as u64;
            if chunk.eof {
                break;
            }
        }
        out.sync_all()?;
        let sha256 = crate::crypto::hex(hasher.finish().as_ref());
        if offset != file.size || sha256 != file.sha256 {
            let _ = std::fs::remove_file(&partial);
            bail!(
                "{} arrived corrupt ({offset} bytes, sha256 {sha256})",
                file.path
            );
        }
        if file.role == FileRole::Record {
            let text = std::fs::read_to_string(&partial)?;
            let _ = std::fs::remove_file(&partial);
            let mut value = serde_json::from_str::<Value>(&text)?;
            rehome_strings(&mut value, &rehome);
            let mut moved: SessionRecord = serde_json::from_value(value)?;
            moved.machine_id = crate::machine::this_machine_id();
            moved.socket_path = crate::paths::socket_path(&moved.id)?;
            moved.pty_log_path = crate::paths::pty_log_path(&moved.scope, &moved.id)?;
            moved.events_path = crate::paths::events_path(&moved.scope, &moved.id)?;
            moved.summary_path = crate::paths::summary_path(&moved.scope, &moved.id)?;
            record = Some(moved);
            continue;
        }
        std::fs::rename(&partial, &destination)?;
        crate::retention::register_pty_log(&destination)?;
    }
    let mut moved = record.context("move bundle carried no session record")?;
    if let Some(account) = account {
        switch_launch_account(&mut moved, account);
    }
    session::write_record_at(
        &crate::paths::archived_record_path(&moved.scope, &moved.id)?,
        &moved,
    )?;
    // a local shell can still own a synced workspace that its launch will not prepare.
    move_workspace(Path::new(&moved.cwd), Some(&moved), MoveWorkspace::Prepare)?;
    Ok(moved)
}

/// Why a Muse session cannot continue under another account: its thread holds
/// reasoning the provider encrypted for the account that ran it, and every
/// other account's next turn fails with "reasoning `encrypted_content` was not
/// issued to this caller".
fn muse_thread_is_account_bound(id: &str) -> String {
    format!(
        "muse session `{id}` cannot resume under another account: its thread carries reasoning \
         encrypted for the account that ran it. `tm session respawn {id} --account <account> --handoff \
         <file>` starts it fresh there, or resume it on its own account after the reset"
    )
}

/// Make an imported record belong to the account `tm session respawn --resume --machine --account` named.
/// Its harness home was already rehomed onto that account's; the name and
/// pool are what a resume checks the requested account against.
fn switch_launch_account(record: &mut SessionRecord, account: &str) {
    if let Some(launched) = record.launch_account.as_mut() {
        launched.name = Some(account.to_string());
        launched.pool = vec![account.to_string()];
    }
}

/// What one import installed, written before the first byte lands so an
/// import that dies halfway still aborts completely.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ImportedMarker {
    #[serde(default)]
    worktree: Option<String>,
    source_machine: String,
    session_id: String,
    scope: String,
    /// every destination the import wrote (or was about to write), including
    /// the installed record itself.
    files: Vec<String>,
    /// the machine that owned the session when this machine had retired it
    /// before the import; `abort` restores that fence, because the id is still
    /// theirs when the move back fails.
    #[serde(default)]
    retired_by: Option<String>,
}

pub(crate) fn suspend_failed_execution_imports() -> Result<()> {
    let directory = crate::paths::state_dir()?.join("moves");
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".imported.json"))
        else {
            continue;
        };
        if let Err(error) = suspend_failed_execution_import(id) {
            eprintln!("execution target sweep of failed import {id}: {error:#}");
        }
    }
    Ok(())
}

fn suspend_failed_execution_import(id: &str) -> Result<()> {
    // abort also takes custody before the execution tree lock.
    let _custody = crate::launch_attempt::lock_session_custody(id)?;
    let marker: ImportedMarker = match std::fs::read(imported_path(id)?) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let Some(root) = marker
        .worktree
        .as_deref()
        .filter(|_| marker.session_id == id)
    else {
        return Ok(());
    };
    let Ok(record) = session::load_record_readonly(id) else {
        return Ok(());
    };
    let root = Path::new(root);
    if record.state == crate::state::State::Exited
        && record.failed_to_start()
        && !session::is_record_live_fresh(&record)
        && Path::new(&record.cwd).starts_with(root)
        && !crate::launch_attempt::session_resume_pending(id)?
    {
        crate::execution_target::suspend_failed_move(root, &record)?;
    }
    Ok(())
}

/// Drop everything a failed import installed once the target relaunch is settled.
/// Without the import marker this is just the record, which is all an import
/// that died before installing anything could have left. The marker and its
/// files go even when the record is already gone (an import that died before
/// installing it): with no record nothing is live and nothing can publish.
pub fn abort(session_id: &str) -> Result<()> {
    let _custody = crate::launch_attempt::lock_session_custody(session_id)?;
    if crate::launch_attempt::session_resume_pending(session_id)? {
        bail!("session `{session_id}` is still relaunching here");
    }
    if let Ok(record) = session::load_record_readonly(session_id) {
        if session::is_record_live_fresh(&record) {
            bail!("session `{session_id}` is live here; stop it before aborting the move");
        }
        session::remove_archived_record(&record.scope, session_id)
            .with_context(|| format!("remove imported record `{session_id}`"))?;
    }
    if let Ok(bytes) = std::fs::read(imported_path(session_id)?) {
        if let Ok(marker) = serde_json::from_slice::<ImportedMarker>(&bytes) {
            if let Some(cwd) = &marker.worktree
                && let Some(root) = crate::git::toplevel(Path::new(cwd))
            {
                move_workspace(&root, None, MoveWorkspace::Relinquish)?;
                crate::worktree_lifecycle::on_explicit_remove(session_id, &root)?;
            }
            // first, so the withholding never has a gap: the fence takes over
            // from the import marker removed below.
            if let Some(owner) = &marker.retired_by {
                write_retired(session_id, owner)?;
            }
            for file in &marker.files {
                for candidate in [
                    PathBuf::from(file),
                    PathBuf::from(format!("{file}.tm-move-partial")),
                ] {
                    match std::fs::remove_file(&candidate) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            tracing::warn!(
                                "move abort: cannot remove {}: {error:#}",
                                candidate.display()
                            );
                        }
                    }
                }
            }
        }
        match std::fs::remove_file(imported_path(session_id)?) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove import marker `{session_id}`"));
            }
        }
    }
    session::forget_load_record_resolution(session_id);
    Ok(())
}

/// The source retired its copy: the imported session may publish as this
/// machine's own now. Idempotent, so a retried move never fails here.
pub fn target_finalize(session_id: &str) -> Result<()> {
    let path = imported_path(session_id)?;
    if let Ok(bytes) = std::fs::read(&path) {
        let marker: ImportedMarker = serde_json::from_slice(&bytes)?;
        if let Some(cwd) = marker.worktree {
            let record = session::load_record(session_id)?;
            move_workspace(Path::new(&cwd), Some(&record), MoveWorkspace::Complete)?;
        }
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("clear import marker `{session_id}`"));
        }
    }
    Ok(())
}

/// Whether this machine must publish nothing for `session_id`: it is mid-move
/// (released on its source but not yet finalized or rolled back, or imported
/// on its target but not yet finalized there), or the source retired it to
/// another machine for good. Either side publishing as its own while the edge
/// holds the other's row wedges the writer on an ownership refusal. Every
/// projection, stop and outbox writer asks this; the outbox asks inside its
/// append lock, so no writer that raced a transition can slip a row through.
pub fn cloud_publish_withheld(session_id: &str) -> bool {
    if crate::paths::validate_session_id(session_id).is_err() {
        return false;
    }
    if let Some(withheld) = cached_moves_withheld(session_id) {
        return withheld;
    }
    // a release flag lapses like `is_moving_away` says: one left by a release
    // whose rollback died withheld the session's exit from the cloud forever,
    // so the fleet listed it idle long after it was gone.
    marker_path(session_id).is_ok_and(|path| path.exists())
        || is_moving_away(session_id)
        || imported_path(session_id).is_ok_and(|path| path.exists())
        || is_retired(session_id)
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct MovesDirStamp {
    dev: u64,
    ino: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

struct MovesDirCache {
    dir: PathBuf,
    stamp: MovesDirStamp,
    /// sessions with `.json`, `.imported.json`, or `.retired` markers.
    static_withheld: std::collections::HashSet<String>,
    /// sessions with `.releasing` markers (still checked live for TTL expiry).
    releasing: std::collections::HashSet<String>,
}

fn moves_dir_stamp(dir: &Path) -> Option<MovesDirStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(dir).ok()?;
    let mtime = meta.mtime();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)?;
    // only cache a quiet directory so same-second transitions always stat live.
    if now_secs - mtime < 2 {
        return None;
    }
    Some(MovesDirStamp {
        dev: meta.dev(),
        ino: meta.ino(),
        mtime,
        mtime_nsec: meta.mtime_nsec(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

fn cached_moves_withheld(session_id: &str) -> Option<bool> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<MovesDirCache>>> =
        std::sync::OnceLock::new();
    let dir = crate::paths::state_dir().ok()?.join("moves");
    let stamp = match moves_dir_stamp(&dir) {
        Some(stamp) => stamp,
        None => {
            // missing `moves/` dir has zero markers; avoid 4 failed per-session stats.
            if matches!(std::fs::metadata(&dir), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Some(false);
            }
            return None;
        }
    };
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = lock.lock().ok()?;
    let needs_reload = guard
        .as_ref()
        .is_none_or(|cached| cached.dir != dir || cached.stamp != stamp);
    if needs_reload {
        let mut static_withheld = std::collections::HashSet::new();
        let mut releasing = std::collections::HashSet::new();
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name.strip_suffix(".imported.json") {
                static_withheld.insert(id.to_string());
            } else if let Some(id) = name.strip_suffix(".json") {
                static_withheld.insert(id.to_string());
            } else if let Some(id) = name.strip_suffix(".retired") {
                static_withheld.insert(id.to_string());
            } else if let Some(id) = name.strip_suffix(".releasing") {
                releasing.insert(id.to_string());
            }
        }
        *guard = Some(MovesDirCache {
            dir,
            stamp,
            static_withheld,
            releasing,
        });
    }
    let cached = guard.as_ref()?;
    if cached.static_withheld.contains(session_id) {
        return Some(true);
    }
    let has_releasing = cached.releasing.contains(session_id);
    drop(guard);
    Some(has_releasing && is_moving_away(session_id))
}

/// Whether the source finalized `session_id` away: another machine owns it and
/// this one keeps only the recovery files under `moved/<id>/`. Unlike a move in
/// flight this never lapses; an import of the id back onto this machine is the
/// only thing that clears it.
pub fn is_retired(session_id: &str) -> bool {
    retired_path(session_id).is_ok_and(|path| path.exists())
}

// ---- coordinator ------------------------------------------------------------

/// Machines that own a session other than the one its id prefix names. Only
/// the coordinator keeps this: it routes by prefix, and a moved session keeps
/// its id.
fn owners_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("moved-sessions.json"))
}

fn load_owners() -> BTreeMap<String, String> {
    owners_path()
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn moved_owner(session_id: &str) -> Option<String> {
    load_owners().remove(session_id)
}

/// Record that `machine_id` owns `session_id` now. `prefix_owner` is the
/// machine its id names; landing back there needs no entry.
pub fn set_owner(session_id: &str, machine_id: &str, prefix_owner: Option<&str>) -> Result<()> {
    static OWNER_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _write = OWNER_WRITES.lock().expect("move owner lock poisoned");
    let mut owners = load_owners();
    if prefix_owner == Some(machine_id) {
        owners.remove(session_id);
    } else {
        owners.insert(session_id.to_string(), machine_id.to_string());
    }
    crate::paths::atomic_write_private(&owners_path()?, &serde_json::to_vec_pretty(&owners)?)
}

// ---- cli --------------------------------------------------------------------

/// the driver must outlive release: stopping a session cancels its waits and
/// revokes its bearer, including a detached watcher driving its own move.
pub(crate) fn ensure_move_driver_survives(
    session_id: &str,
    caller: Option<&str>,
    wait_target: Option<&str>,
) -> Result<()> {
    if caller == Some(session_id) || wait_target == Some(session_id) {
        bail!(
            "cannot drive the move of `{session_id}` from that session or a wait targeting it: \
             release stops the session and cancels its waits. Have its parent or an external \
             operator run `tm session respawn {session_id} --resume --machine <target>`"
        );
    }
    Ok(())
}

/// Move `session` (and with `tree`, every descendant) to `machine`.
pub fn run(
    session_ref: &str,
    machine_ref: &str,
    account: Option<&str>,
    tree: bool,
    json: bool,
    quiet: bool,
) -> Result<()> {
    let client = DaemonClient::load_coordinator()?;
    let daemon = DaemonClient::load()?;
    let target = crate::commands::federated::resolve_machine_id(machine_ref)?
        .with_context(|| format!("no machine matches `{machine_ref}`"))?;
    let root = fleet_record(&client, session_ref)?;
    let mut order = vec![root.id.clone()];
    if tree {
        let sessions: Vec<Value> = client.get_json("/api/sessions?all=true&kind=worker")?;
        let mut index = 0;
        while index < order.len() {
            let parent = order[index].clone();
            order.extend(
                sessions
                    .iter()
                    .filter(|session| {
                        session.get("parent_id").and_then(Value::as_str) == Some(parent.as_str())
                    })
                    .filter_map(|session| session.get("id").and_then(Value::as_str))
                    .map(str::to_string),
            );
            index += 1;
        }
    }
    // validate the entire tree before releasing any member, including a caller
    // below the root or an external caller's wait targeting a moved member.
    let caller = crate::authorization::current_session();
    let wait_target = std::env::var("TM_WAIT_SESSION").ok();
    let mut records = Vec::new();
    for id in &order {
        let record = if *id == root.id {
            root.clone()
        } else {
            fleet_record(&client, id)?
        };
        if record.machine_id.as_deref() != Some(target.as_str()) {
            ensure_move_driver_survives(id, caller.as_deref(), wait_target.as_deref())?;
        }
        records.push(record);
    }
    let mut moved = Vec::new();
    for record in &records {
        let id = &record.id;
        let source = record
            .machine_id
            .clone()
            .with_context(|| format!("session `{id}` has no owning machine"))?;
        if source == target {
            continue;
        }
        let report = request_move(&daemon, id, &target, account, false).with_context(|| {
            if moved.is_empty() {
                format!("move `{id}`")
            } else {
                format!("move `{id}` (already moved: {})", moved.join(", "))
            }
        })?;
        let Some(report) = report.preflight else {
            continue;
        };
        if quiet {
            println!("{id}");
        } else if !json {
            let cache = if report.cold_reasons.is_empty() {
                "same harness and paths, the next turn reads the prompt cache".to_string()
            } else {
                format!(
                    "the next turn starts cold: {}",
                    report.cold_reasons.join("; ")
                )
            };
            println!(
                "moved {} ({id}) to {machine_ref} on {} {}; {cache}",
                record.slug.as_deref().unwrap_or(id),
                record.harness.as_str(),
                report.harness_version
            );
        }
        moved.push(id.clone());
    }
    if json {
        println!(
            "{}",
            serde_json::json!({ "machine_id": target, "moved": moved })
        );
    }
    Ok(())
}

fn fleet_record(client: &DaemonClient, session_ref: &str) -> Result<SessionRecord> {
    let view = crate::commands::federated::get_session_view_with_client(client, session_ref, None)?;
    let record = view.get("record").cloned().unwrap_or(view);
    serde_json::from_value(record).context("decode fleet session record")
}

pub(crate) const MOVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(1_800);

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveToMachineBody {
    pub machine_id: String,
    pub account: Option<String>,
    /// A fresh successor replaces the session on the target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct MoveToMachineResult {
    pub preflight: Option<PreflightReport>,
}

fn request_move(
    daemon: &DaemonClient,
    session_id: &str,
    target: &str,
    account: Option<&str>,
    replace: bool,
) -> Result<MoveToMachineResult> {
    daemon.post_json_with_timeout(
        &crate::commands::federated::session_path(session_id, "move-to-machine"),
        &MoveToMachineBody {
            machine_id: target.to_string(),
            account: account.map(str::to_string),
            replace,
        },
        MOVE_REQUEST_TIMEOUT,
    )
}

pub(crate) async fn run_machine_move(
    state: &crate::serve::AppState,
    actor: &crate::authorization::Actor,
    record: &SessionRecord,
    source: &str,
    target: &str,
    account: Option<&str>,
    replace: bool,
) -> Result<PreflightReport> {
    use crate::serve::resume_moved_session;

    let id = record.id.clone();
    let mut requirements: MoveRequirements = serde_json::from_value(
        move_step(
            state,
            actor,
            source,
            SessionMoveAction::Prepare {
                session_id: id.clone(),
                target: target.to_string(),
                replace,
            },
        )
        .await?,
    )?;
    // another account's quota is not this session's: the target checks the
    // account it will run under, whose identity the source cannot vouch for.
    if let Some(name) = account {
        if record.harness == Harness::Muse
            && record
                .launch_account
                .as_ref()
                .and_then(|launched| launched.name.as_deref())
                != Some(name)
        {
            bail!("{}", muse_thread_is_account_bound(&id));
        }
        requirements.account = Some(MoveAccount {
            provider: record
                .launch_account
                .as_ref()
                .map(|launched| launched.provider.clone())
                .context("--account needs a session launched under a named account")?,
            name: name.to_string(),
            email: None,
        });
    }
    let report: PreflightReport = serde_json::from_value(
        move_step(
            state,
            actor,
            target,
            SessionMoveAction::Preflight {
                requirements: Box::new(requirements),
            },
        )
        .await?,
    )?;
    let release = move_step(
        state,
        actor,
        source,
        SessionMoveAction::Release {
            session_id: id.clone(),
            target: target.to_string(),
            replace,
        },
    )
    .await;
    if release.as_ref().is_ok_and(|value| value["busy"] == true) {
        bail!("session `{id}` is already being moved");
    }
    if let Err(error) = release {
        // release may have stopped the session before it failed.
        return Err(
            match move_step(
                state,
                actor,
                source,
                SessionMoveAction::Rollback {
                    session_id: id.clone(),
                },
            )
            .await
            {
                Ok(_) => error.context("the session stays on its source"),
                Err(rollback) => error.context(format!(
                    "and relaunching it on its source failed ({rollback:#}); \
                     `tm session resume --machine {source} {id}` relaunches it"
                )),
            },
        );
    }
    let landed = async {
        let moved = serde_json::from_value(
            move_step(
                state,
                actor,
                target,
                SessionMoveAction::Import {
                    source_machine: source.to_string(),
                    session_id: id.clone(),
                    account: account.map(str::to_string),
                },
            )
            .await?,
        )?;
        resume_moved_session(state, actor, target, account, moved).await
    }
    .await;
    if let Err(error) = landed {
        // relaunch on the source only once the target has let go: a start
        // reported as failed can still come up on the target, and a rollback
        // past a refused abort ran the session on both machines.
        if let Err(abort) = move_step(
            state,
            actor,
            target,
            SessionMoveAction::Abort {
                source_machine: source.to_string(),
                session_id: id.clone(),
            },
        )
        .await
        {
            return Err(error.context(format!(
                "could not abort the move on {target} ({abort:#}). The source copy is intact. \
                 Check the target with `tm show --machine {target} {id}` before retrying."
            )));
        }
        let rollback = move_step(
            state,
            actor,
            source,
            SessionMoveAction::Rollback {
                session_id: id.clone(),
            },
        )
        .await;
        return Err(match rollback {
            Ok(_) => error.context("the session is running on its source again"),
            Err(rollback) => error.context(format!(
                "and relaunching it on {source} failed ({rollback:#}); its files are intact, \
                 `tm session resume --machine {source} {id}` relaunches it"
            )),
        });
    }
    move_step(
        state,
        actor,
        source,
        SessionMoveAction::Finalize {
            session_id: id.clone(),
        },
    )
    .await
    .with_context(|| {
        format!(
            "`{id}` runs on {target} now, but finalizing on {source} failed: {source} \
             publishes nothing for it, and its `moves/{id}.json` marker stays in its state \
             dir, unused and safe to delete once its old rows are gone"
        )
    })?;
    // last: the import stays withheld from the cloud until the source retires
    // its copy, so only now may the target publish the session as its own.
    move_step(
        state,
        actor,
        target,
        SessionMoveAction::TargetFinalize {
            session_id: id.clone(),
        },
    )
    .await
    .with_context(|| {
        format!(
            "`{id}` runs on {target} now, but it stays withheld from cloud publish: \
             delete `moves/{id}.imported.json` in {target}'s state dir once its old copy \
             on {source} is retired"
        )
    })?;
    Ok(report)
}

async fn move_step(
    state: &crate::serve::AppState,
    actor: &crate::authorization::Actor,
    machine: &str,
    action: SessionMoveAction,
) -> Result<Value> {
    crate::serve::run_session_move_step(state, actor, machine.to_string(), action)
        .await
        .map_err(|error| anyhow::anyhow!(error.message))
}

fn step<T: serde::de::DeserializeOwned>(
    client: &DaemonClient,
    machine_id: &str,
    action: SessionMoveAction,
) -> Result<T> {
    let timeout = action.timeout() + Duration::from_secs(10);
    client.post_json_with_timeout(
        &format!("/api/machines/{machine_id}/session-move"),
        &action,
        timeout,
    )
}

// ---- shared ---------------------------------------------------------------

fn marker_path(session_id: &str) -> Result<PathBuf> {
    crate::paths::validate_session_id(session_id)?;
    Ok(crate::paths::state_dir()?
        .join("moves")
        .join(format!("{session_id}.json")))
}

fn releasing_path(session_id: &str) -> Result<PathBuf> {
    Ok(marker_path(session_id)?.with_extension("releasing"))
}

/// The target-side marker an import writes before installing anything and
/// `abort`/`target_finalize` remove. Same directory as the source-side
/// manifest, a different extension so the two never collide.
fn imported_path(session_id: &str) -> Result<PathBuf> {
    Ok(marker_path(session_id)?.with_extension("imported.json"))
}

/// The source-side fence a finalize leaves behind, naming the machine that
/// owns the session now. Same directory as the other markers.
fn retired_path(session_id: &str) -> Result<PathBuf> {
    Ok(marker_path(session_id)?.with_extension("retired"))
}

fn write_retired(session_id: &str, owner: &str) -> Result<()> {
    let fence = retired_path(session_id)?;
    std::fs::create_dir_all(fence.parent().context("move marker has no parent")?)?;
    crate::paths::atomic_write_private(&fence, owner.as_bytes())
}

/// The machine the fence names, when this machine retired the session.
fn retired_owner(session_id: &str) -> Result<Option<String>> {
    match std::fs::read_to_string(retired_path(session_id)?) {
        Ok(owner) => Ok(Some(owner)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read retirement of `{session_id}`")),
    }
}

fn clear_retired(session_id: &str) -> Result<()> {
    match std::fs::remove_file(retired_path(session_id)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// How long a release flag spares a session's children. The explicit stop
/// cascades before release's 30s stop wait ends; the exiting wrapper cascades
/// after its own finalize, normally seconds later. A flag older than this is
/// left over from a release that died, and a later real stop must cascade
/// again. A flag dated in the future (clock skew) reads as not moving.
const RELEASING_TTL: Duration = Duration::from_secs(120);

/// Whether this machine is stopping `session_id` to hand it to another one.
/// Its children stay.
pub fn is_moving_away(session_id: &str) -> bool {
    releasing_path(session_id)
        .and_then(|path| Ok(std::fs::metadata(path)?.modified()?.elapsed()?))
        .is_ok_and(|age| age < RELEASING_TTL)
}

fn clear_releasing(session_id: &str) -> Result<()> {
    match std::fs::remove_file(releasing_path(session_id)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn home() -> Result<PathBuf> {
    crate::paths::login_home_dir()
}

/// Where a moved session runs here: this machine's own checkout of the
/// session's project (or its worktree here), the same mapping `tm run
/// --machine` applies, else the home-mapped path for a cwd with no project.
fn target_cwd(
    cwd: &str,
    source_home: &str,
    home: &Path,
    project: Option<&crate::projects::ProjectIdentity>,
) -> Result<String> {
    let mapped = PathBuf::from(map_home(cwd, source_home, home));
    let mapped = crate::projects::map_spawn_cwd_onto_local_checkout(Some(mapped), project)?;
    let mapped = mapped.context("move target working directory is unresolved")?;
    let mapped = if project.is_some_and(|project| project.from_worktree) {
        crate::git::primary_worktree(&mapped)
            .context("move target project checkout is unresolved")?
    } else {
        mapped
    };
    Ok(mapped.to_string_lossy().into_owned())
}

/// `/Users/alex/x` on a machine whose home is `/Users/macbookpro` is
/// `/Users/macbookpro/x`. Paths outside the source home stay as they are.
fn map_home(path: &str, source_home: &str, home: &Path) -> String {
    match path.strip_prefix(source_home) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.display())
        }
        _ => path.to_string(),
    }
}

/// Apply `rehome` to every absolute path string inside a JSON value.
fn rehome_strings(value: &mut Value, rehome: &dyn Fn(&str) -> String) {
    match value {
        Value::String(text) if text.starts_with('/') => *text = rehome(text),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rehome_strings(item, rehome)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| rehome_strings(item, rehome)),
        _ => {}
    }
}

fn digest(path: &Path) -> Result<(u64, String)> {
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher =
        crate::crypto::HashWriter(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256));
    let size = std::io::copy(&mut file, &mut hasher)?;
    Ok((size, crate::crypto::hex(hasher.0.finish().as_ref())))
}

/// Every regular file at or under `path`.
fn walk(path: &Path) -> Result<Vec<PathBuf>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    };
    if meta.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !meta.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<_> = std::fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<_>>()?;
    entries.sort();
    let mut files = Vec::new();
    for entry in entries {
        files.extend(walk(&entry)?);
    }
    Ok(files)
}

/// Directories exactly `depth + 1` levels under `root` (`YYYY/MM/DD/<id>`).
fn walk_dirs(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut level = vec![root.to_path_buf()];
    for _ in 0..=depth {
        level = level
            .iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
            .filter(|path| path.is_dir())
            .collect();
    }
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respawn_account_switch_carries_claude_thread_without_losing_turns() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let oss = dir.path().join("oss");
        let project = work.join("projects").join(claude_project_key("/tmp/proj"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("n1.jsonl"), "thread").unwrap();
        let record: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "c1",
            "pid": 1,
            "command": ["claude"],
            "cwd": "/tmp/proj",
            "scope": "proj",
            "harness": "claude",
            "harness_session_id": "n1",
            "claude_config_dir": work.to_str().unwrap(),
            "state": "exited",
            "started_at_ms": 1,
            "socket_path": "/tmp/definitely-not-a-socket.sock",
            "pty_log_path": "/tmp/x.pty.log",
            "events_path": "/tmp/x.events.jsonl",
            "summary_path": "/tmp/x.md",
        }))
        .unwrap();
        let target = BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            oss.to_str().unwrap().to_string(),
        )]);

        carry_native_thread_to(&record, &target, Path::new(&record.cwd)).unwrap();
        let carried = oss
            .join("projects")
            .join(claude_project_key("/tmp/proj"))
            .join("n1.jsonl");
        assert_eq!(std::fs::read_to_string(&carried).unwrap(), "thread");

        carry_native_thread_to(&record, &target, Path::new(&record.cwd)).unwrap();

        std::fs::write(project.join("n1.jsonl"), "thread plus more").unwrap();
        carry_native_thread_to(&record, &target, Path::new(&record.cwd)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&carried).unwrap(),
            "thread plus more"
        );

        std::fs::write(&carried, "thread plus more and newer").unwrap();
        assert!(carry_native_thread_to(&record, &target, Path::new(&record.cwd)).is_err());
        assert_eq!(
            std::fs::read_to_string(&carried).unwrap(),
            "thread plus more and newer"
        );

        std::fs::write(&carried, "target").unwrap();
        let error = carry_native_thread_to(&record, &target, Path::new(&record.cwd))
            .unwrap_err()
            .to_string();
        assert!(error.contains("already holds a different copy"), "{error}");
        assert_eq!(
            std::fs::read_to_string(project.join("n1.jsonl")).unwrap(),
            "thread plus more"
        );
        assert_eq!(std::fs::read_to_string(&carried).unwrap(), "target");
    }

    #[test]
    fn abort_removes_everything_the_import_installed() {
        let _home = crate::machine::TempStateHome::new();
        let id = "m1abort";
        let scope = "example-app";
        let record_path = crate::paths::archived_record_path(scope, id).unwrap();
        std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        std::fs::write(
            &record_path,
            serde_json::json!({
                "id": id,
                "pid": 1,
                "command": ["claude"],
                "cwd": "/tmp/proj",
                "scope": scope,
                "harness": "claude",
                "state": "exited",
                "started_at_ms": 1,
                "socket_path": "/tmp/definitely-not-a-socket.sock",
                "pty_log_path": "/tmp/x.pty.log",
                "events_path": "/tmp/x.events.jsonl",
                "summary_path": "/tmp/x.md",
            })
            .to_string(),
        )
        .unwrap();
        let logs = crate::paths::scope_logs_dir(scope).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let events = logs.join(format!("{id}.events.jsonl"));
        std::fs::write(&events, "{}\n").unwrap();
        let mailbox_file = crate::paths::scope_dir(scope)
            .unwrap()
            .join("mailbox")
            .join(id)
            .join("m.json");
        std::fs::create_dir_all(mailbox_file.parent().unwrap()).unwrap();
        std::fs::write(&mailbox_file, "{}").unwrap();
        // what the import wrote when it installed the record, alongside it
        let marker = crate::paths::state_dir()
            .unwrap()
            .join("moves")
            .join(format!("{id}.imported.json"));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(
            &marker,
            serde_json::json!({
                "source_machine": "mc-source",
                "session_id": id,
                "scope": scope,
                "files": [
                    events.to_string_lossy(),
                    mailbox_file.to_string_lossy(),
                ],
            })
            .to_string(),
        )
        .unwrap();

        abort(id).unwrap();

        assert!(!record_path.exists(), "imported record stays");
        assert!(!events.exists(), "imported log stays");
        assert!(!mailbox_file.exists(), "imported mailbox stays");
        assert!(!marker.exists(), "import marker stays");

        // an import that died before installing the record leaves the marker
        // and a half-written partial: abort still removes both.
        let early = "m1abortearly";
        let dest = logs.join(format!("{early}.events.jsonl"));
        let partial = PathBuf::from(format!("{}.tm-move-partial", dest.display()));
        std::fs::write(&partial, "half").unwrap();
        let early_marker = crate::paths::state_dir()
            .unwrap()
            .join("moves")
            .join(format!("{early}.imported.json"));
        std::fs::write(
            &early_marker,
            serde_json::json!({
                "source_machine": "mc-source",
                "session_id": early,
                "scope": scope,
                "files": [dest.to_string_lossy()],
            })
            .to_string(),
        )
        .unwrap();

        abort(early).unwrap();

        assert!(!partial.exists(), "half-written partial stays");
        assert!(!early_marker.exists(), "early import marker stays");
    }

    #[test]
    fn session_release_is_exclusive_and_requires_durable_source_removal() {
        {
            let _home = crate::machine::TempStateHome::new();
            let id = "m9releaseclaim";
            let gate = std::sync::Arc::new(std::sync::Barrier::new(3));
            let first = std::thread::spawn({
                let gate = gate.clone();
                move || {
                    gate.wait();
                    claim_release(id, "mc-first").unwrap()
                }
            });
            let second = std::thread::spawn({
                let gate = gate.clone();
                move || {
                    gate.wait();
                    claim_release(id, "mc-second").unwrap()
                }
            });
            gate.wait();
            let first_won = first.join().unwrap();
            let second_won = second.join().unwrap();
            assert_ne!(first_won, second_won);
            assert_eq!(
                std::fs::read_to_string(releasing_path(id).unwrap()).unwrap(),
                if first_won { "mc-first" } else { "mc-second" }
            );
            clear_releasing(id).unwrap();
            assert!(claim_release(id, "mc-third").unwrap());
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let id = "s-finalize-fail";
            let state_dir = crate::paths::state_dir().unwrap();

            // Create a file in a subfolder and make the subfolder read-only
            let unremovable_dir = state_dir.join("protected_dir");
            std::fs::create_dir_all(&unremovable_dir).unwrap();
            let protected_file = unremovable_dir.join("test_file.txt");
            std::fs::write(&protected_file, b"cannot be retired").unwrap();

            let (size, sha) = digest(&protected_file).unwrap();
            let manifest = MoveManifest {
                session_id: id.to_string(),
                target: "mc-target".to_string(),
                source_home: home().unwrap().to_string_lossy().into_owned(),
                project: None,
                native_home: None,
                worktree: None,
                record: serde_json::from_value(serde_json::json!({
                    "id": id,
                    "pid": 1,
                    "command": ["sh"],
                    "cwd": "/tmp",
                    "scope": "p",
                    "harness": "shell",
                    "state": "exited",
                    "started_at_ms": 1,
                    "socket_path": "/tmp/sock",
                    "pty_log_path": "/tmp/pty",
                    "events_path": "/tmp/ev",
                    "summary_path": "/tmp/sum",
                }))
                .unwrap(),
                files: vec![MoveFile {
                    role: FileRole::State,
                    path: protected_file.to_string_lossy().into_owned(),
                    size,
                    sha256: sha,
                }],
            };

            let marker = marker_path(id).unwrap();
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            std::fs::write(&marker, serde_json::to_vec(&manifest).unwrap()).unwrap();

            let releasing = releasing_path(id).unwrap();
            std::fs::write(&releasing, "mc-target").unwrap();

            // Make parent directory read-only (0555) so rename/unlinking of protected_file fails
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&unremovable_dir, std::fs::Permissions::from_mode(0o555))
                    .unwrap();
            }

            // Finalize must fail loudly rather than reporting success
            let err = retire(id).expect_err("retire must fail when source file cannot be retired");
            assert!(
                err.to_string().contains("retire"),
                "expected retire error, got: {err:#}"
            );

            // Move marker and releasing flag must still stand, keeping cloud publish withheld
            assert!(
                marker.exists(),
                "manifest marker must stay when finalize fails"
            );
            assert!(
                releasing.exists(),
                "releasing flag must stay when finalize fails"
            );
            assert!(
                cloud_publish_withheld(id),
                "cloud publish must remain withheld after finalize failure"
            );

            // Restore permissions for cleanup
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &unremovable_dir,
                    std::fs::Permissions::from_mode(0o755),
                );
            }
        }
    }
}
