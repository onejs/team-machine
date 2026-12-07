use std::collections::{BTreeMap, HashMap};
use std::fs;
#[cfg(not(test))]
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(not(test))]
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::os::unix::process::CommandExt;

use crate::config::{ArtifactSyncMode, ArtifactsConfig, RcloneDestination};
use crate::harness::Harness;
use crate::session::SessionRecord;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    SessionRecord,
    Transformed,
    Terminal,
    Summaries,
    ProviderRaw,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ArtifactKind::SessionRecord => "session_record",
            ArtifactKind::Transformed => "transformed",
            ArtifactKind::Terminal => "terminal",
            ArtifactKind::Summaries => "summaries",
            ArtifactKind::ProviderRaw => "provider_raw",
        }
    }

    /// Parse a user-facing `--kind` value. `session_record` is intentionally
    /// not selectable: the session record is never synced to a remote.
    pub fn parse_syncable(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "transformed" => Some(ArtifactKind::Transformed),
            "terminal" => Some(ArtifactKind::Terminal),
            "summaries" => Some(ArtifactKind::Summaries),
            "provider_raw" | "provider-raw" => Some(ArtifactKind::ProviderRaw),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactFile {
    pub kind: ArtifactKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub path: PathBuf,
    pub relative_path: String,
}

/// The outcome of the most recent sync attempt for one artifact file. Keyed
/// in [`ArtifactManifest::last_sync`] by the file's stable `relative_path`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub at_ms: u64,
    pub destination: String,
    pub remote_path: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactManifest {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub scope: String,
    pub harness: Harness,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub effective_config: ArtifactsConfig,
    #[serde(default)]
    pub files: Vec<ArtifactFile>,
    /// Last sync attempt per artifact `relative_path`. Preserved across
    /// manifest rebuilds so `artifacts status` can report sync history.
    #[serde(default)]
    pub last_sync: BTreeMap<String, SyncAttempt>,
    /// the session's sync narrowing, loaded from its own file by
    /// [`ArtifactManifest::read_for_sync`]. shown in manifest output but never
    /// read back from a manifest: the narrowing file is the one authority.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub sync_narrowing: Option<SyncNarrowing>,
}

/// a one-way, per-session stop on future remote copies of some artifact
/// kinds, applied after launch by `tm machine artifacts narrow`. every automatic and
/// manual copy path honors it; local files and existing remote objects are
/// left alone. there is deliberately no widening verb.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncNarrowing {
    pub kinds: Vec<ArtifactKind>,
    pub entries: Vec<SyncNarrowingEntry>,
}

/// one audited `tm machine artifacts narrow` call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncNarrowingEntry {
    pub at_ms: u64,
    pub actor: String,
    pub kinds: Vec<ArtifactKind>,
    pub reason: String,
}

impl SyncNarrowing {
    pub fn read(scope: &str, session_id: &str) -> Result<Option<Self>> {
        let path = crate::paths::artifact_sync_narrowing_path(scope, session_id)?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))
                .map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    pub fn covers(&self, kind: ArtifactKind) -> bool {
        self.kinds.contains(&kind)
    }
}

/// narrow a session's future sync by `kinds`, recording who did it and why.
/// kinds only accumulate, so a second call can add but never restore.
pub fn narrow_session_sync(
    record: &SessionRecord,
    kinds: &[ArtifactKind],
    actor: &str,
    reason: &str,
) -> Result<SyncNarrowing> {
    let mut narrowing = SyncNarrowing::read(&record.scope, &record.id)?.unwrap_or_default();
    for kind in kinds {
        if !narrowing.kinds.contains(kind) {
            narrowing.kinds.push(*kind);
        }
    }
    narrowing.entries.push(SyncNarrowingEntry {
        at_ms: crate::events::now_ms(),
        actor: actor.to_string(),
        kinds: kinds.to_vec(),
        reason: reason.to_string(),
    });
    let path = crate::paths::artifact_sync_narrowing_path(&record.scope, &record.id)?;
    let json = serde_json::to_vec_pretty(&narrowing).context("serialize sync narrowing")?;
    crate::paths::atomic_write_private(&path, &json)?;
    Ok(narrowing)
}

impl ArtifactManifest {
    pub fn new(
        session_id: impl Into<String>,
        machine_id: Option<String>,
        scope: impl Into<String>,
        harness: Harness,
        effective_config: ArtifactsConfig,
    ) -> Self {
        let now = crate::events::now_ms();
        Self {
            session_id: session_id.into(),
            machine_id,
            scope: scope.into(),
            harness,
            created_at_ms: now,
            updated_at_ms: now,
            effective_config,
            files: Vec::new(),
            last_sync: BTreeMap::new(),
            sync_narrowing: None,
        }
    }

    pub fn for_record(record: &SessionRecord, effective_config: ArtifactsConfig) -> Result<Self> {
        let mut manifest = Self::new(
            record.id.clone(),
            record.machine_id.clone(),
            record.scope.clone(),
            record.harness,
            effective_config,
        );
        manifest.register_record_files(record)?;
        Ok(manifest)
    }

    pub fn upsert_file(
        &mut self,
        kind: ArtifactKind,
        path: impl Into<PathBuf>,
        source: Option<&str>,
    ) {
        let path = path.into();
        let source = source.map(str::to_string);
        let file = ArtifactFile {
            kind,
            source: source.clone(),
            relative_path: relative_path_for(kind, &path, source.as_deref()),
            path,
        };

        if let Some(existing) = self
            .files
            .iter_mut()
            .find(|existing| existing.kind == kind && existing.source == source)
        {
            *existing = file;
        } else {
            self.files.push(file);
        }
        self.updated_at_ms = crate::events::now_ms();
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let json = serde_json::to_vec_pretty(self).context("serialize artifact manifest")?;
        fs::write(path, json).with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    /// read a manifest together with its session's sync narrowing. every path
    /// that plans copies loads through here, so a narrowing written while the
    /// session runs reaches the next debounced tick and the final sync.
    pub fn read_for_sync(path: &Path) -> Result<Option<Self>> {
        let Some(mut manifest) = Self::read_if_exists(path)? else {
            return Ok(None);
        };
        manifest.sync_narrowing = SyncNarrowing::read(&manifest.scope, &manifest.session_id)?;
        Ok(Some(manifest))
    }

    fn narrowed(&self, kind: ArtifactKind) -> bool {
        self.sync_narrowing
            .as_ref()
            .is_some_and(|narrowing| narrowing.covers(kind))
    }

    pub fn read_if_exists(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))
                .map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    fn register_record_files(&mut self, record: &SessionRecord) -> Result<()> {
        let session_path = if record.exited_at_ms.is_some() {
            crate::paths::archived_record_path(&record.scope, &record.id)?
        } else {
            crate::paths::record_path(&record.id)?
        };
        let capture_terminal = self.effective_config.capture.terminal;
        let capture_summaries = self.effective_config.capture.summaries;

        self.upsert_file(ArtifactKind::SessionRecord, session_path, None);
        self.upsert_file(ArtifactKind::Transformed, record.events_path.clone(), None);
        if capture_terminal {
            self.upsert_file(ArtifactKind::Terminal, record.pty_log_path.clone(), None);
        }
        if capture_summaries {
            self.upsert_file(
                ArtifactKind::Summaries,
                record.summary_path.clone(),
                Some("markdown"),
            );
            self.upsert_file(
                ArtifactKind::Summaries,
                crate::chunks::chunks_path(&record.scope, &record.id)?,
                Some("chunks"),
            );
        }
        Ok(())
    }
}

pub fn write_manifest_for_record(
    record: &SessionRecord,
    effective_config: ArtifactsConfig,
) -> Result<()> {
    let path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let existing = ArtifactManifest::read_if_exists(&path)?;
    let mut manifest = ArtifactManifest::for_record(record, effective_config)?;
    if let Some(existing) = existing {
        manifest.created_at_ms = existing.created_at_ms;
        preserve_dynamic_files(&mut manifest, &existing);
    }
    manifest.write(&path)
}

pub fn refresh_manifest_for_record(record: &SessionRecord) -> Result<()> {
    let path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let existing = ArtifactManifest::read_if_exists(&path)?;
    let current_config =
        crate::config::Config::load_for_cwd(crate::session::config_resolution_cwd(record))?
            .artifacts;
    let mut effective_config = existing
        .as_ref()
        .map(|manifest| manifest.effective_config.clone())
        .unwrap_or_else(|| current_config.clone());
    effective_config.sync = current_config.sync;
    let mut manifest = ArtifactManifest::for_record(record, effective_config)?;
    if let Some(existing) = existing {
        manifest.created_at_ms = existing.created_at_ms;
        preserve_dynamic_files(&mut manifest, &existing);
    }
    manifest.write(&path)
}

pub fn register_provider_raw_file(
    session_id: &str,
    provider: &str,
    path: impl Into<PathBuf>,
) -> Result<()> {
    let record = crate::session::load_record(session_id)?;
    let manifest_path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let Some(mut manifest) = ArtifactManifest::read_if_exists(&manifest_path)? else {
        return Ok(());
    };
    if !manifest.effective_config.capture.provider_raw {
        return Ok(());
    }
    manifest.upsert_file(ArtifactKind::ProviderRaw, path, Some(provider));
    manifest.write(&manifest_path)
}

/// Resolve a session's manifest for read-only inspection. Reads the persisted
/// manifest when present; otherwise synthesizes one from the session record so
/// `artifacts show`/`status` still work for sessions recorded before manifests
/// existed. The synthesized manifest is never written back.
pub fn manifest_for_session(session_id: &str) -> Result<(SessionRecord, ArtifactManifest)> {
    let record = crate::session::load_record(session_id)?;
    let path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let mut manifest = match ArtifactManifest::read_if_exists(&path)? {
        Some(manifest) => manifest,
        None => {
            let config = crate::config::Config::load_for_cwd(
                crate::session::config_resolution_cwd(&record),
            )?
            .artifacts;
            ArtifactManifest::for_record(&record, config)?
        }
    };
    manifest.sync_narrowing = SyncNarrowing::read(&record.scope, &record.id)?;
    Ok((record, manifest))
}

fn preserve_dynamic_files(manifest: &mut ArtifactManifest, existing: &ArtifactManifest) {
    for file in existing
        .files
        .iter()
        .filter(|file| file.kind == ArtifactKind::ProviderRaw)
    {
        manifest.upsert_file(file.kind, file.path.clone(), file.source.as_deref());
    }
    // Carry sync bookkeeping forward; a rebuilt manifest must not forget
    // earlier sync attempts.
    manifest.last_sync = existing.last_sync.clone();
}

pub fn finalize_record_artifacts(record: &SessionRecord) -> Result<()> {
    let Some((path, mut manifest)) = prepare_final_manifest(record)? else {
        return Ok(());
    };
    if !manifest.effective_config.sync.enabled {
        return Ok(());
    }

    let plans = match plan_rclone_copies(&manifest, SyncTrigger::Final, None) {
        Ok(plans) => plans,
        Err(error) if manifest.effective_config.sync.required => return Err(error),
        Err(error) => {
            crate::tm_eprintln!("artifact final sync skipped: {error:#}");
            return Ok(());
        }
    };
    if plans.is_empty() {
        return Ok(());
    }

    if manifest.effective_config.sync.required {
        return sync_manifest_recording(&path, &mut manifest, SyncTrigger::Final);
    }

    if let Err(error) = spawn_best_effort_final_sync(record) {
        crate::tm_eprintln!("artifact final sync helper failed to start: {error:#}");
    }
    Ok(())
}

pub fn sync_final_artifacts_for_session(session_id: &str) -> Result<()> {
    let record = crate::session::load_record(session_id)?;
    let Some((path, mut manifest)) = prepare_final_manifest(&record)? else {
        return Ok(());
    };
    if !manifest.effective_config.sync.enabled {
        return Ok(());
    }
    sync_manifest_recording(&path, &mut manifest, SyncTrigger::Final)
}

fn prepare_final_manifest(record: &SessionRecord) -> Result<Option<(PathBuf, ArtifactManifest)>> {
    register_known_provider_raw_files(record);
    if let Err(error) = refresh_manifest_for_record(record) {
        crate::tm_eprintln!("artifact manifest refresh failed: {error:#}");
        return Ok(None);
    }

    let path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let Some(manifest) = ArtifactManifest::read_for_sync(&path)? else {
        return Ok(None);
    };
    Ok(Some((path, manifest)))
}

#[cfg(not(test))]
fn spawn_best_effort_final_sync(record: &SessionRecord) -> Result<()> {
    let exe =
        std::env::current_exe().context("failed to resolve the current Team Machine binary")?;
    let log_path = crate::paths::artifact_sync_log_path(&record.scope, &record.id)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("failed to open {}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .with_context(|| format!("failed to clone {}", log_path.display()))?;

    let mut command = Command::new(exe);
    crate::process_env::mark_detached(&mut command);
    command
        .args(["machine", "artifacts"])
        .arg("final-sync")
        .arg(&record.id)
        .env(crate::headless_cli::NO_WRAP_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));

    let child = command
        .spawn()
        .with_context(|| format!("failed to spawn artifact final sync for {}", record.id))?;
    // detached via setsid but still our child until it exits — reap it so it
    // never lingers as a zombie in a long-lived caller.
    crate::reaper::reap_detached(child);
    Ok(())
}

#[cfg(test)]
fn spawn_best_effort_final_sync(record: &SessionRecord) -> Result<()> {
    let log_path = crate::paths::artifact_sync_log_path(&record.scope, &record.id)?;
    fs::write(
        log_path,
        crate::tm_message!("queued best-effort artifact final sync for {}\n", record.id),
    )?;
    Ok(())
}

/// Plan + run the configured copies for `trigger`, recording the outcome of
/// each attempt into the manifest and persisting the bookkeeping. Preserves
/// the historical "stop on first failure" behavior so a `required` sync still
/// surfaces the first error.
fn sync_manifest_recording(
    manifest_path: &Path,
    manifest: &mut ArtifactManifest,
    trigger: SyncTrigger,
) -> Result<()> {
    let plans = plan_rclone_copies(manifest, trigger, None)?;
    let destination_name = manifest.effective_config.sync.default_destination.clone();
    run_recorded_copies(manifest_path, manifest, &plans, &destination_name)
}

/// Run each copy whose source exists, recording the attempt outcome into the
/// manifest. Stops at (and returns) the first failure; the bookkeeping written
/// so far is still flushed.
fn run_recorded_copies(
    manifest_path: &Path,
    manifest: &mut ArtifactManifest,
    plans: &[RcloneCopyPlan],
    destination_name: &str,
) -> Result<()> {
    let mut dirty = false;
    let mut first_error = None;
    for plan in plans {
        if !plan.source.exists() {
            continue;
        }
        // a final sync copies one file at a time, so a narrowing that lands
        // mid-run still stops every copy after it.
        match SyncNarrowing::read(&manifest.scope, &manifest.session_id) {
            Ok(Some(narrowing)) if narrowing.covers(plan.kind) => continue,
            Ok(_) => {}
            Err(error) => {
                first_error = Some(error);
                break;
            }
        }
        let result = run_rclone_copy(plan);
        record_sync_attempt(manifest, plan, destination_name, &result);
        dirty = true;
        if let Err(error) = result {
            first_error = Some(error);
            break;
        }
    }
    if dirty {
        let _ = manifest.write(manifest_path);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Stamp the most recent sync attempt for one artifact into the manifest,
/// keyed by its stable relative path.
pub fn record_sync_attempt(
    manifest: &mut ArtifactManifest,
    plan: &RcloneCopyPlan,
    destination_name: &str,
    result: &Result<()>,
) {
    let (ok, error) = match result {
        Ok(()) => (true, None),
        Err(error) => (false, Some(format!("{error:#}"))),
    };
    manifest.last_sync.insert(
        plan.relative_path.clone(),
        SyncAttempt {
            sha256: None,
            at_ms: crate::events::now_ms(),
            destination: destination_name.to_string(),
            remote_path: plan.destination.clone(),
            ok,
            error,
        },
    );
}

pub fn run_rclone_copy(plan: &RcloneCopyPlan) -> Result<()> {
    run_rclone_copy_inner(plan, false)
}

fn run_rclone_copy_inner(plan: &RcloneCopyPlan, verify: bool) -> Result<()> {
    let redacted_source = redacted_copy_source(plan)?;
    let mut copy_plan = plan.clone();
    if let Some(path) = redacted_source.path() {
        copy_plan.source = path.to_path_buf();
    }
    let status = Command::new(&copy_plan.rclone)
        .args(copy_plan.command_args())
        .status()
        .with_context(|| format!("failed to run rclone for {}", plan.relative_path))?;
    if !status.success() {
        bail!(
            "rclone artifact sync failed for {}: {} exited with {status}",
            plan.relative_path,
            plan.rclone
        );
    }
    if verify {
        use std::io::Read;

        let mut local = fs::File::open(&copy_plan.source)?;
        let mut expected = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let count = local.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            expected.update(&buffer[..count]);
        }
        let mut remote = Command::new(&copy_plan.rclone)
            .args([
                "cat",
                &copy_plan.destination,
                "--retries",
                "1",
                "--timeout",
                "60s",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .context("read back retained artifact")?;
        let mut actual = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let mut output = remote.stdout.take().context("artifact read-back pipe")?;
        let read_result = (|| -> std::io::Result<()> {
            loop {
                let count = output.read(&mut buffer)?;
                if count == 0 {
                    return Ok(());
                }
                actual.update(&buffer[..count]);
            }
        })();
        drop(output);
        let status = remote.wait()?;
        read_result?;
        if !status.success() || expected.finish().as_ref() != actual.finish().as_ref() {
            bail!(
                "artifact read-back verification failed for {}",
                plan.relative_path
            );
        }
    }
    Ok(())
}

pub struct RetentionBackup {
    sync: crate::config::ArtifactSyncConfig,
    remaining_bytes: Option<u64>,
    cache_path: Option<PathBuf>,
    _namespace_lock: Option<fs::File>,
}

const HISTORY_SIZE_DEADLINE: Duration = Duration::from_secs(240);
const HISTORY_CACHE_TTL: Duration = Duration::from_secs(6 * 3600);
const HISTORY_NEAR_RECHECK: Duration = Duration::from_secs(2 * 3600);

#[derive(Clone, Copy)]
pub(crate) struct HistoryDeadline {
    monotonic: Instant,
    wall: SystemTime,
}

impl HistoryDeadline {
    pub(crate) fn after(duration: Duration) -> Self {
        Self {
            monotonic: Instant::now() + duration,
            wall: SystemTime::now() + duration,
        }
    }

    pub(crate) fn remaining(self) -> Duration {
        let monotonic = self.monotonic.saturating_duration_since(Instant::now());
        let wall = self
            .wall
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO);
        monotonic.min(wall)
    }

    pub(crate) fn expired(self) -> bool {
        self.remaining().is_zero()
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct HistoryWork {
    pub(crate) yield_to_quiet: bool,
    pub(crate) deadline: Option<HistoryDeadline>,
}

impl HistoryWork {
    pub(crate) fn deferred(self) -> bool {
        self.deadline.is_some_and(HistoryDeadline::expired)
            || (self.yield_to_quiet && crate::windows::quiet_active())
    }
}

#[derive(Serialize, Deserialize)]
struct HistoryNamespaceCache {
    bytes: u64,
    measured_at_ms: u64,
    #[serde(default)]
    local_added_bytes: u64,
}

impl HistoryNamespaceCache {
    fn estimated_bytes(&self) -> u64 {
        self.bytes.saturating_add(self.local_added_bytes)
    }

    fn fresh_for(&self, max_bytes: u64, now_ms: u64) -> bool {
        let Some(age) = now_ms
            .checked_sub(self.measured_at_ms)
            .map(Duration::from_millis)
        else {
            return false;
        };
        let near_ceiling = max_bytes.saturating_sub(max_bytes / 10);
        let ttl = if self.estimated_bytes() >= near_ceiling {
            HISTORY_NEAR_RECHECK
        } else {
            HISTORY_CACHE_TTL
        };
        age < ttl
    }
}

fn wait_history_command(
    mut child: std::process::Child,
    yield_to_quiet: bool,
    deadline: Option<HistoryDeadline>,
    cancel: Option<&AtomicBool>,
) -> Result<Option<std::process::ExitStatus>> {
    if !yield_to_quiet && deadline.is_none() && cancel.is_none() {
        return Ok(Some(child.wait()?));
    }
    let result = loop {
        if (yield_to_quiet && crate::windows::quiet_active())
            || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            break Ok(None);
        }
        let poll = Duration::from_millis(100);
        let delay = if let Some(deadline) = deadline {
            let remaining = deadline.remaining();
            if remaining.is_zero() {
                break Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "rclone history command exceeded its wall-clock deadline",
                ));
            }
            poll.min(remaining)
        } else {
            poll
        };
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => thread::sleep(delay),
            Err(error) => break Err(error),
        }
    };
    crate::session_resources::end_owned_group_within(&mut child, Duration::ZERO);
    if !matches!(child.try_wait(), Ok(Some(_))) {
        crate::reaper::reap_detached(child);
    }
    Ok(result?)
}

fn history_listing<T: serde::de::DeserializeOwned>(
    rclone: &str,
    args: &[&str],
    yield_to_quiet: bool,
    deadline: HistoryDeadline,
    cancel: Option<&AtomicBool>,
) -> Result<Option<T>> {
    use std::io::{Read, Seek};

    if deadline.expired() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "rclone history command exceeded its wall-clock deadline",
        ))
        .context("measure history backup namespace");
    }
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Ok(None);
    }

    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let child = Command::new(rclone)
        .args(args)
        .args(["--retries", "1", "--timeout", "60s"])
        .stdin(std::process::Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()
        .context("start history backup namespace scan")?;
    let Some(status) = wait_history_command(child, yield_to_quiet, Some(deadline), cancel)
        .context("measure history backup namespace")?
    else {
        return Ok(None);
    };
    if !status.success() {
        stderr.rewind()?;
        let mut message = String::new();
        stderr.take(4096).read_to_string(&mut message)?;
        bail!(
            "cannot measure history backup namespace: {status}: {}",
            message.trim()
        );
    }
    stdout.rewind()?;
    Ok(Some(
        serde_json::from_reader(stdout).context("decode history backup listing")?,
    ))
}

fn measure_history_namespace(
    rclone: &str,
    remote: &str,
    yield_to_quiet: bool,
) -> Result<Option<u64>> {
    measure_history_namespace_with_deadline(
        rclone,
        remote,
        yield_to_quiet,
        HistoryDeadline::after(HISTORY_SIZE_DEADLINE),
    )
}

fn measure_history_namespace_with_deadline(
    rclone: &str,
    remote: &str,
    yield_to_quiet: bool,
    deadline: HistoryDeadline,
) -> Result<Option<u64>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Entry {
        path: String,
        size: i64,
        is_dir: bool,
    }
    #[derive(Deserialize)]
    struct RemoteSize {
        bytes: u64,
        #[serde(default)]
        sizeless: u64,
    }

    let stop = AtomicBool::new(false);
    let Some(root) = history_listing::<Vec<Entry>>(
        rclone,
        &[
            "lsjson",
            remote,
            "--max-depth",
            "1",
            "--no-mimetype",
            "--no-modtime",
        ],
        yield_to_quiet,
        deadline,
        Some(&stop),
    )?
    else {
        return Ok(None);
    };
    let mut bytes = 0u64;
    let mut prefixes = Vec::new();
    for entry in root {
        if entry.is_dir {
            anyhow::ensure!(
                !entry.path.contains('/') && !matches!(entry.path.as_str(), "" | "." | ".."),
                "invalid directory in history backup namespace"
            );
            let separator = if remote.ends_with(':') { "" } else { "/" };
            prefixes.push(format!("{remote}{separator}{}", entry.path));
        } else {
            let size =
                u64::try_from(entry.size).context("history backup object has unknown size")?;
            bytes = bytes.saturating_add(size);
        }
    }

    // recursive object-store listings paginate serially within each prefix.
    const LIST_WORKERS: usize = 8;
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let workers: Vec<_> = (0..prefixes.len().min(LIST_WORKERS))
            .map(|_| {
                scope.spawn(|| -> Result<Option<u64>> {
                    let mut bytes = 0u64;
                    while !stop.load(Ordering::Relaxed)
                        && let Some(prefix) = prefixes.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        if yield_to_quiet && crate::windows::quiet_active() {
                            stop.store(true, Ordering::Relaxed);
                            return Ok(None);
                        }
                        let size = match history_listing::<RemoteSize>(
                            rclone,
                            &["size", prefix, "--json", "--fast-list"],
                            yield_to_quiet,
                            deadline,
                            Some(&stop),
                        ) {
                            Ok(Some(size)) => size,
                            Ok(None) => {
                                stop.store(true, Ordering::Relaxed);
                                return Ok(None);
                            }
                            Err(error) => {
                                stop.store(true, Ordering::Relaxed);
                                return Err(error).with_context(|| {
                                    format!("measure history backup prefix {prefix}")
                                });
                            }
                        };
                        if size.sizeless != 0 {
                            stop.store(true, Ordering::Relaxed);
                            bail!(
                                "history backup prefix {prefix} contains objects with unknown sizes"
                            );
                        }
                        bytes = bytes.saturating_add(size.bytes);
                    }
                    Ok(Some(bytes))
                })
            })
            .collect();
        let mut completed = true;
        for worker in workers {
            match worker.join().expect("history listing worker panicked")? {
                Some(size) => bytes = bytes.saturating_add(size),
                None => completed = false,
            }
        }
        Ok(completed.then_some(bytes))
    })
}

pub fn prepare_retention_backup(yield_to_quiet: bool) -> Result<Option<Option<RetentionBackup>>> {
    let config = crate::config::Config::load()?;
    if !config.artifacts.sync.enabled {
        return Ok(Some(None));
    }
    let sync = config.artifacts.sync;
    let destination = sync
        .destinations
        .get(&sync.default_destination)
        .context("retention backup destination is not configured")?;
    let (remaining_bytes, cache_path, namespace_lock) =
        if let Some(max_bytes) = destination.max_bytes {
            if yield_to_quiet && crate::windows::quiet_active() {
                return Ok(None);
            }
            let remote = destination.remote.trim_end_matches('/');
            let key = crate::federation::sha256_hex(remote.as_bytes());
            let dir = crate::paths::state_dir()?.join("history-backup");
            fs::create_dir_all(&dir)?;
            let lock = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join(format!("{key}.lock")))?;
            if !crate::launch_attempt::flock(&lock, libc::LOCK_EX | libc::LOCK_NB)? {
                if yield_to_quiet {
                    return Ok(None);
                }
                bail!("another history backup is using this destination");
            }

            let cache_path = dir.join(format!("{key}.json"));
            let cached = if yield_to_quiet {
                let now_ms = crate::session::now_ms();
                fs::read(&cache_path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<HistoryNamespaceCache>(&bytes).ok())
                    .filter(|entry| entry.fresh_for(max_bytes, now_ms))
            } else {
                None
            };
            let remaining = if let Some(entry) = cached {
                max_bytes.saturating_sub(entry.estimated_bytes())
            } else {
                if yield_to_quiet && crate::windows::quiet_active() {
                    return Ok(None);
                }
                let Some(bytes) = measure_history_namespace(&sync.rclone, remote, yield_to_quiet)?
                else {
                    return Ok(None);
                };
                let entry = HistoryNamespaceCache {
                    bytes,
                    measured_at_ms: crate::session::now_ms(),
                    local_added_bytes: 0,
                };
                if let Err(error) =
                    crate::paths::atomic_write_private(&cache_path, &serde_json::to_vec(&entry)?)
                {
                    tracing::warn!(%error, "cannot cache history backup namespace");
                }
                max_bytes.saturating_sub(bytes)
            };
            if yield_to_quiet && crate::windows::quiet_active() {
                return Ok(None);
            }
            (Some(remaining), Some(cache_path), Some(lock))
        } else {
            (None, None, None)
        };
    Ok(Some(Some(RetentionBackup {
        sync,
        remaining_bytes,
        cache_path,
        _namespace_lock: namespace_lock,
    })))
}

/// the compact, redacted, gzipped conversation history of one `events.jsonl`,
/// plus what the migration needs to judge whether it replaces provider copies.
pub struct CompactHistory {
    pub gz: Vec<u8>,
    pub harness: String,
    /// the log holds assistant or user prose reported by the harness itself
    /// (transcript, hook or session log), not only text scraped off a PTY.
    pub native_prose: bool,
}

/// normalize one session's event log into compact history. usage and diff
/// detail are dropped; a shell session's PTY rows are command output, not
/// agent conversation, so they are dropped too.
pub fn compact_history(events: impl std::io::BufRead) -> Result<CompactHistory> {
    Ok(
        compact_history_for_retention(events, HistoryWork::default())?
            .expect("history compaction has no deadline or quiet window"),
    )
}

fn compact_history_for_retention(
    events: impl std::io::BufRead,
    work: HistoryWork,
) -> Result<Option<CompactHistory>> {
    use crate::activity::Activity;
    use crate::events::Event;
    use std::io::Write;

    let mut compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    let mut harness = String::new();
    let mut native_prose = false;
    let can_defer = work.yield_to_quiet || work.deadline.is_some();
    let mut next_check = Instant::now();
    for line in events.lines() {
        if can_defer && Instant::now() >= next_check {
            if work.deferred() {
                return Ok(None);
            }
            next_check = Instant::now() + Duration::from_millis(200);
        }
        let line = line?;
        if line.trim().is_empty() {
            compressed.write_all(b"\n")?;
            continue;
        }
        // legacy logs can have concatenated JSON objects on one line without a newline separator.
        for parsed in serde_json::Deserializer::from_str(&line).into_iter::<Event>() {
            let mut event = parsed.context("decode agent history")?;
            match &mut event {
                Event::SessionStart {
                    harness: started, ..
                } if harness.is_empty() => harness = started.clone(),
                Event::Activity {
                    activity: Activity::ModelUsage { .. } | Activity::SessionDiff { .. },
                    ..
                } => {
                    compressed.write_all(b"\n")?;
                    continue;
                }
                Event::Activity { source, .. } if harness == "shell" && source == "pi_pty" => {
                    compressed.write_all(b"\n")?;
                    continue;
                }
                Event::Activity {
                    activity: Activity::FileChange { diff, .. },
                    ..
                } => *diff = None,
                Event::Action { detail, .. } => *detail = None,
                _ => {}
            }
            if let Event::Activity {
                source,
                activity: Activity::AssistantMessage { .. } | Activity::UserMessage { .. },
                ..
            } = &event
            {
                native_prose |= source != "pi_pty";
            }
            let encoded = serde_json::to_vec(&event)?;
            let (redacted, _) = crate::redaction::redact_bytes_counted(&encoded);
            compressed.write_all(&redacted)?;
            compressed.write_all(b"\n")?;
        }
    }
    if work.deferred() {
        return Ok(None);
    }
    Ok(Some(CompactHistory {
        gz: compressed.finish()?,
        harness,
        native_prose,
    }))
}

impl RetentionBackup {
    fn reserve(&mut self, bytes: usize) -> Result<()> {
        if let Some(remaining) = &mut self.remaining_bytes {
            if bytes as u64 > *remaining {
                bail!("history backup byte ceiling reached");
            }
            *remaining -= bytes as u64;
        }
        Ok(())
    }
}

/// copy compressed history to `plan.destination` + `.gz` and read it back.
fn copy_compact_history(bytes: &[u8], plan: &mut RcloneCopyPlan) -> Result<()> {
    let compressed_source = RedactedTempFile {
        path: write_redacted_temp_file("history.jsonl.gz", bytes)?,
    };
    plan.kind = ArtifactKind::ProviderRaw;
    plan.source = compressed_source.path.clone();
    plan.destination.push_str(".gz");
    run_rclone_copy_inner(plan, true)
}

/// compact a legacy `events.jsonl` straight from its rclone path.
pub fn compact_remote_history(rclone: &str, remote_events: &str) -> Result<CompactHistory> {
    let mut cat = Command::new(rclone)
        .args(["cat", remote_events, "--retries", "2"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("read legacy history")?;
    let output = cat.stdout.take().context("legacy history pipe")?;
    let history = compact_history(std::io::BufReader::new(output));
    if history.is_err() {
        // a decode failure stops reading mid-object; report it, not the SIGPIPE.
        let _ = cat.kill();
        let _ = cat.wait();
        return history;
    }
    let status = cat.wait()?;
    if !status.success() {
        bail!("rclone cat {remote_events} exited with {status}");
    }
    history
}

/// store a migrated session's compact history at the layout a live backup
/// uses, `<remote>/<session prefix>/logs/events.jsonl.gz`, with read-back.
pub fn store_migrated_history(
    backup: &std::sync::Mutex<RetentionBackup>,
    history: &CompactHistory,
    session_prefix: &str,
) -> Result<()> {
    let mut plan = {
        let mut backup = backup.lock().expect("history backup budget poisoned");
        backup.reserve(history.gz.len())?;
        let destination = backup
            .sync
            .destinations
            .get(&backup.sync.default_destination)
            .context("retention backup destination is not configured")?;
        RcloneCopyPlan {
            kind: ArtifactKind::Transformed,
            source: PathBuf::new(),
            relative_path: "logs/events.jsonl".to_string(),
            destination: format!(
                "{}/{}/logs/events.jsonl",
                destination.remote.trim_end_matches('/'),
                session_prefix.trim_matches('/')
            ),
            rclone: backup.sync.rclone.clone(),
            extra_args: destination.extra_args.clone(),
        }
    };
    copy_compact_history(&history.gz, &mut plan)
}

impl RetentionBackup {
    pub fn rclone(&self) -> &str {
        &self.sync.rclone
    }

    pub fn remaining_bytes(&self) -> Option<u64> {
        self.remaining_bytes
    }

    /// the default destination's remote, where compact history lives.
    pub fn remote(&self) -> Result<&str> {
        Ok(&self
            .sync
            .destinations
            .get(&self.sync.default_destination)
            .context("retention backup destination is not configured")?
            .remote)
    }
}

fn download_retained_history(
    record: &SessionRecord,
    rclone: &str,
    work: HistoryWork,
) -> Result<Option<fs::File>> {
    let (_, manifest) = manifest_for_session(&record.id)?;
    let attempt = manifest
        .last_sync
        .get("logs/events.jsonl")
        .filter(|attempt| attempt.ok && attempt.remote_path.ends_with("/logs/events.jsonl.gz"))
        .context("session has no confirmed compact history backup")?;
    let expected = attempt
        .sha256
        .as_deref()
        .context("retained history has no verified digest")?;
    let compressed = tempfile::tempfile()?;
    if work.deferred() {
        return Ok(None);
    }
    let child = Command::new(rclone)
        .args([
            "cat",
            &attempt.remote_path,
            "--retries",
            "1",
            "--timeout",
            "60s",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(compressed.try_clone()?)
        .process_group(0)
        .spawn()
        .context("read retained session history")?;
    let Some(status) = wait_history_command(child, work.yield_to_quiet, work.deadline, None)
        .context("read retained session history")?
    else {
        return Ok(None);
    };
    if !status.success() {
        bail!("read retained session history failed: {status}");
    }
    use std::io::{Seek, SeekFrom};
    let mut compressed = compressed;
    compressed.seek(SeekFrom::Start(0))?;

    use std::io::Read;
    let mut digest = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut buffer = [0u8; 64 * 1024];
    let mut next_check = Instant::now();
    loop {
        if work.yield_to_quiet && Instant::now() >= next_check {
            if work.deferred() {
                return Ok(None);
            }
            next_check = Instant::now() + Duration::from_millis(200);
        }
        let count = compressed.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    if crate::crypto::hex(digest.finish().as_ref()) != expected {
        bail!("retained session history digest changed");
    }
    compressed.seek(SeekFrom::Start(0))?;
    Ok(Some(compressed))
}

pub(crate) fn restore_retained_events(path: &Path) -> Result<()> {
    if !path.starts_with(crate::paths::state_dir()?.join("scopes")) {
        return Ok(());
    }
    if !crate::retention::read_reaped_marker(path)
        .is_some_and(|marker| marker.state == crate::retention::ReapedMarkerState::Complete)
    {
        return Ok(());
    }
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".events.jsonl"))
        .context("retained event path")?;
    let record = crate::session::load_record(id)?;
    if record.events_path != path {
        bail!("retained event source is outside its owner-scoped path");
    }
    let config = crate::config::Config::load()?;
    let compressed = download_retained_history(
        &record,
        &config.artifacts.sync.rclone,
        HistoryWork::default(),
    )?
    .expect("quiet yielding disabled");
    let parent = path.parent().context("session log directory")?;
    let mut restored = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut flate2::read::GzDecoder::new(compressed), &mut restored)
        .context("decode retained session history")?;
    let cursor = path.with_extension("timeline-cursor.json");
    match fs::remove_file(&cursor) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("remove {}", cursor.display())),
    }
    match restored.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).context("restore retained session history before appending"),
    }
}

pub fn backup_history_before_retention(
    session_id: &str,
    backup: &mut RetentionBackup,
    yield_to_quiet: bool,
) -> Result<bool> {
    let work = HistoryWork {
        yield_to_quiet,
        deadline: None,
    };
    let Some(mut errors) = backup_histories_before_retention(&[session_id], backup, work)? else {
        return Ok(false);
    };
    match errors.remove(session_id) {
        Some(error) => Err(error),
        None => Ok(true),
    }
}

struct StagedHistory {
    manifest: ArtifactManifest,
    manifest_path: PathBuf,
    plan: RcloneCopyPlan,
    sha256: String,
    bytes: u64,
}

enum HistoryStage {
    Ready(Box<StagedHistory>),
    AlreadyRetained,
    Deferred,
}

fn stage_retention_history(
    session_id: &str,
    backup: &mut RetentionBackup,
    stage: &Path,
    work: HistoryWork,
) -> Result<HistoryStage> {
    use std::io::Write;

    let (record, mut manifest) = manifest_for_session(session_id)?;
    if !record.events_path.try_exists()? {
        if !crate::retention::read_reaped_marker(&record.events_path)
            .is_some_and(|marker| marker.state == crate::retention::ReapedMarkerState::Complete)
        {
            bail!("session has no local history or retention marker; retaining local storage");
        }
        return if download_retained_history(&record, &backup.sync.rclone, work)?.is_some() {
            Ok(HistoryStage::AlreadyRetained)
        } else {
            Ok(HistoryStage::Deferred)
        };
    }
    manifest.upsert_file(ArtifactKind::Transformed, &record.events_path, None);
    let [mut plan]: [RcloneCopyPlan; 1] = plan_manual_copies(
        &manifest,
        &backup.sync,
        None,
        Some(ArtifactKind::Transformed),
    )?
    .try_into()
    .map_err(|_| anyhow::anyhow!("expected one history backup for {session_id}"))?;
    let Some(history) = compact_history_for_retention(
        std::io::BufReader::new(fs::File::open(&plan.source)?),
        work,
    )?
    else {
        return Ok(HistoryStage::Deferred);
    };
    plan.destination.push_str(".gz");
    let prefix = format!("{}/", backup.remote()?.trim_end_matches('/'));
    let relative = plan
        .destination
        .strip_prefix(&prefix)
        .context("history backup path")?
        .to_owned();
    if relative.contains(['\r', '\n'])
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        bail!("invalid relative history backup path {relative:?}");
    }
    let manifest_path = crate::paths::artifact_manifest_path(&record.scope, session_id)?;
    let file = stage.join(&relative);
    fs::create_dir_all(file.parent().expect("staged history directory"))?;
    backup.reserve(history.gz.len())?;
    let mut output = fs::File::create_new(&file)?;
    if let Err(error) = output.write_all(&history.gz) {
        let _ = fs::remove_file(&file);
        return Err(error).context("write staged history");
    }
    Ok(HistoryStage::Ready(Box::new(StagedHistory {
        manifest,
        manifest_path,
        plan,
        sha256: crate::federation::sha256_hex(&history.gz),
        bytes: history.gz.len() as u64,
    })))
}

pub(crate) fn backup_histories_before_retention(
    session_ids: &[&str],
    backup: &mut RetentionBackup,
    work: HistoryWork,
) -> Result<Option<HashMap<String, anyhow::Error>>> {
    let mut errors = HashMap::new();
    if session_ids.is_empty() {
        return Ok(Some(errors));
    }
    let stage = tempfile::tempdir().context("stage retention histories")?;
    let mut staged = Vec::new();
    for &id in session_ids {
        if work.deferred() {
            return Ok(None);
        }
        match stage_retention_history(id, backup, stage.path(), work) {
            Ok(HistoryStage::Ready(history)) => staged.push((id, history)),
            Ok(HistoryStage::AlreadyRetained) => {}
            Ok(HistoryStage::Deferred) => return Ok(None),
            Err(error) => {
                errors.insert(id.to_owned(), error);
            }
        }
    }
    if staged.is_empty() {
        return Ok(Some(errors));
    }

    let destination = &backup.sync.destinations[&backup.sync.default_destination];
    let remote = Path::new(destination.remote.trim_end_matches('/'));
    if work.deferred() {
        return Ok(None);
    }
    let mut stderr = tempfile::tempfile()?;
    let mut command = Command::new(&backup.sync.rclone);
    command
        .arg("copy")
        .arg(stage.path())
        .arg(remote)
        .args([
            "--no-traverse",
            "--checksum",
            "--retries",
            "1",
            "--timeout",
            "60s",
        ])
        .args(&destination.extra_args);
    let child = command
        .stdin(std::process::Stdio::null())
        .stderr(stderr.try_clone()?)
        .process_group(0)
        .spawn()
        .context("start history backup copy")?;
    let Some(status) = wait_history_command(child, work.yield_to_quiet, work.deadline, None)
        .context("wait for history backup copy")?
    else {
        return Ok(None);
    };
    let copy_error = if status.success() {
        None
    } else {
        use std::io::{Read, Seek};

        let _ = stderr.rewind();
        let mut message = String::new();
        let _ = stderr.take(4096).read_to_string(&mut message);
        let detail = message.trim();
        Some(if detail.is_empty() {
            format!("rclone copy verification failed: {status}")
        } else {
            format!("rclone copy verification failed: {status}: {detail}")
        })
    };

    let mut uploaded_bytes = 0u64;
    for (id, history) in staged {
        if work.deferred() {
            break;
        }
        let StagedHistory {
            mut manifest,
            manifest_path,
            plan,
            sha256,
            bytes,
        } = *history;
        let result = match &copy_error {
            None => Ok(()),
            Some(message) => Err(anyhow::anyhow!("{message}")),
        };
        record_sync_attempt(
            &mut manifest,
            &plan,
            &backup.sync.default_destination,
            &result,
        );
        if result.is_ok() {
            manifest
                .last_sync
                .get_mut(&plan.relative_path)
                .expect("recorded sync")
                .sha256 = Some(sha256);
            uploaded_bytes = uploaded_bytes.saturating_add(bytes);
        }
        if let Err(error) = manifest.write(&manifest_path).and(result) {
            errors.insert(id.to_owned(), error);
        }
    }
    if uploaded_bytes > 0
        && let Some(cache_path) = &backup.cache_path
        && let Ok(bytes) = fs::read(cache_path)
        && let Ok(mut entry) = serde_json::from_slice::<HistoryNamespaceCache>(&bytes)
    {
        entry.local_added_bytes = entry.local_added_bytes.saturating_add(uploaded_bytes);
        if let Ok(encoded) = serde_json::to_vec(&entry) {
            let _ = crate::paths::atomic_write_private(cache_path, &encoded);
        }
    }
    Ok(Some(errors))
}

enum RedactedCopySource {
    Original,
    Temp(RedactedTempFile),
}

impl RedactedCopySource {
    fn path(&self) -> Option<&Path> {
        match self {
            RedactedCopySource::Original => None,
            RedactedCopySource::Temp(file) => Some(&file.path),
        }
    }
}

struct RedactedTempFile {
    path: PathBuf,
}

impl Drop for RedactedTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn is_binary_file(path: &Path) -> Result<bool> {
    use std::io::Read as _;

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext = ext.to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "db" | "sqlite"
                | "sqlite3"
                | "wal"
                | "shm"
                | "bin"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "pdf"
                | "zip"
                | "tar"
                | "gz"
                | "tgz"
                | "dylib"
                | "so"
                | "a"
                | "exe"
        ) {
            return Ok(true);
        }
    }
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("failed to open {}", path.display())),
    };
    let mut buf = [0u8; 8192];
    let n = file
        .read(&mut buf)
        .with_context(|| format!("failed to read {}", path.display()))?;
    Ok(buf[..n].contains(&b'\0'))
}

fn redacted_copy_source(plan: &RcloneCopyPlan) -> Result<RedactedCopySource> {
    if plan.kind != ArtifactKind::Terminal && is_binary_file(&plan.source)? {
        return Ok(RedactedCopySource::Original);
    }
    let bytes = if plan.kind == ArtifactKind::Terminal {
        let range = crate::transcript::read_retained(&plan.source)
            .with_context(|| format!("failed to read logical PTY {}", plan.source.display()))?;
        if range.retained_start > 0 {
            bail!(
                "terminal artifact {} is explicitly truncated before logical offset {}; refusing to sync a partial corpus without a boundary marker",
                plan.source.display(),
                range.retained_start
            );
        }
        range.bytes
    } else {
        fs::read(&plan.source)
            .with_context(|| format!("failed to read {}", plan.source.display()))?
    };
    let (redacted, count) = crate::redaction::redact_bytes_counted(&bytes);
    if count == 0 {
        return Ok(RedactedCopySource::Original);
    }
    let path = write_redacted_temp_file(&plan.relative_path, &redacted)?;
    Ok(RedactedCopySource::Temp(RedactedTempFile { path }))
}

fn write_redacted_temp_file(relative_path: &str, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write as _;

    let safe_name = safe_component(relative_path, "artifact");
    let safe_name = safe_name.chars().take(96).collect::<String>();
    let dir = std::env::temp_dir();
    let now = crate::events::now_ms();
    for attempt in 0..100 {
        let path = dir.join(format!(
            "team-machine-redacted-{}-{now}-{attempt}-{safe_name}",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(bytes)
                    .with_context(|| format!("failed to write {}", path.display()))?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to create {}", path.display()));
            }
        }
    }
    bail!("failed to create redacted artifact temp file after repeated collisions")
}

pub struct DebouncedSyncGuard {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DebouncedSyncGuard {
    fn none() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(true)),
            handle: None,
        }
    }
}

impl Drop for DebouncedSyncGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn start_debounced_sync(record: SessionRecord) -> Result<DebouncedSyncGuard> {
    let manifest_path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let Some(manifest) = ArtifactManifest::read_for_sync(&manifest_path)? else {
        return Ok(DebouncedSyncGuard::none());
    };
    if !manifest.effective_config.sync.enabled
        || plan_rclone_copies(&manifest, SyncTrigger::Debounced, None)?.is_empty()
    {
        return Ok(DebouncedSyncGuard::none());
    }

    let interval = Duration::from_millis(manifest.effective_config.sync.debounce_ms.max(25));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            thread::sleep(interval);
            if thread_stop.load(Ordering::SeqCst) {
                break;
            }
            if let Err(error) = sync_debounced_record(&record) {
                crate::tm_eprintln!("artifact debounced sync failed: {error:#}");
            }
        }
    });

    Ok(DebouncedSyncGuard {
        stop,
        handle: Some(handle),
    })
}

fn sync_debounced_record(record: &SessionRecord) -> Result<()> {
    register_known_provider_raw_files(record);
    refresh_manifest_for_record(record)?;
    let manifest_path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    let Some(mut manifest) = ArtifactManifest::read_for_sync(&manifest_path)? else {
        return Ok(());
    };
    sync_manifest_recording(&manifest_path, &mut manifest, SyncTrigger::Debounced)
}

fn register_known_provider_raw_files(record: &SessionRecord) {
    if record.harness != Harness::Pi {
        return;
    }
    let Ok(dir) = crate::paths::raw_session_dir(&record.scope, &record.id) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            let _ = register_provider_raw_file(&record.id, "pi", path);
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTrigger {
    Final,
    Debounced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcloneCopyPlan {
    pub kind: ArtifactKind,
    pub source: PathBuf,
    pub relative_path: String,
    pub destination: String,
    pub rclone: String,
    pub extra_args: Vec<String>,
}

impl RcloneCopyPlan {
    pub fn command_args(&self) -> Vec<String> {
        let mut args = vec!["copyto".to_string()];
        args.extend(self.extra_args.clone());
        args.push(self.source.to_string_lossy().to_string());
        args.push(self.destination.clone());
        args
    }
}

pub fn plan_rclone_copies(
    manifest: &ArtifactManifest,
    trigger: SyncTrigger,
    destination_override: Option<&str>,
) -> Result<Vec<RcloneCopyPlan>> {
    let sync = &manifest.effective_config.sync;
    if !sync.enabled {
        return Ok(Vec::new());
    }

    let destination_name = destination_override
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&sync.default_destination);
    let destination = sync.destinations.get(destination_name).with_context(|| {
        format!("artifact sync destination `{destination_name}` is not configured")
    })?;
    if destination.remote.trim().is_empty() {
        bail!("artifact sync destination `{destination_name}` has no rclone remote");
    }

    let mut plans = Vec::new();
    for file in &manifest.files {
        let mode = sync_mode_for_file(sync, file.kind);
        if !mode_matches_trigger(mode, trigger) || manifest.narrowed(file.kind) {
            continue;
        }
        plans.push(build_plan(manifest, destination, sync, file));
    }
    Ok(plans)
}

/// Plan copies for an explicit `tm machine artifacts sync`. Unlike the automatic
/// planner this ignores per-kind sync modes and the `enabled` flag — a manual
/// sync is a deliberate recovery/debug push — but it still resolves the same
/// remote paths. `kind_filter` restricts the push to a single artifact class
/// and the session record is never included.
///
/// `sync` is the caller's *current* layered sync config (not the manifest's
/// frozen `effective_config`), so a manual sync can target destinations and an
/// rclone binary configured after the session ran — the common recovery case.
/// The manifest still provides the file list and the prefix-expansion identity
/// (machine id, scope, session id, harness).
pub fn plan_manual_copies(
    manifest: &ArtifactManifest,
    sync: &crate::config::ArtifactSyncConfig,
    destination_override: Option<&str>,
    kind_filter: Option<ArtifactKind>,
) -> Result<Vec<RcloneCopyPlan>> {
    let destination_name = destination_override
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&sync.default_destination);
    let destination = sync.destinations.get(destination_name).with_context(|| {
        format!("artifact sync destination `{destination_name}` is not configured")
    })?;
    if destination.remote.trim().is_empty() {
        bail!("artifact sync destination `{destination_name}` has no rclone remote");
    }

    let mut plans = Vec::new();
    for file in &manifest.files {
        if file.kind == ArtifactKind::SessionRecord || manifest.narrowed(file.kind) {
            continue;
        }
        if let Some(kind) = kind_filter
            && file.kind != kind
        {
            continue;
        }
        plans.push(build_plan(manifest, destination, sync, file));
    }
    Ok(plans)
}

fn build_plan(
    manifest: &ArtifactManifest,
    destination: &RcloneDestination,
    sync: &crate::config::ArtifactSyncConfig,
    file: &ArtifactFile,
) -> RcloneCopyPlan {
    RcloneCopyPlan {
        kind: file.kind,
        source: file.path.clone(),
        relative_path: file.relative_path.clone(),
        destination: remote_artifact_path(manifest, destination, file),
        rclone: sync.rclone.clone(),
        extra_args: destination.extra_args.clone(),
    }
}

fn sync_mode_for_file(
    sync: &crate::config::ArtifactSyncConfig,
    kind: ArtifactKind,
) -> ArtifactSyncMode {
    match kind {
        ArtifactKind::SessionRecord => ArtifactSyncMode::Off,
        ArtifactKind::Transformed => sync.transformed.clone(),
        ArtifactKind::Terminal => sync.terminal.clone(),
        ArtifactKind::Summaries => sync.summaries.clone(),
        ArtifactKind::ProviderRaw => sync.provider_raw.clone(),
    }
}

fn mode_matches_trigger(mode: ArtifactSyncMode, trigger: SyncTrigger) -> bool {
    match trigger {
        SyncTrigger::Final => matches!(mode, ArtifactSyncMode::Final | ArtifactSyncMode::Debounced),
        SyncTrigger::Debounced => matches!(mode, ArtifactSyncMode::Debounced),
    }
}

fn remote_artifact_path(
    manifest: &ArtifactManifest,
    destination: &RcloneDestination,
    file: &ArtifactFile,
) -> String {
    let prefix = expand_prefix(manifest, &destination.prefix)
        .trim_matches('/')
        .to_string();
    let remote = destination.remote.trim_end_matches('/');
    let relative = file.relative_path.trim_start_matches('/');
    if prefix.is_empty() {
        format!("{remote}/{relative}")
    } else {
        format!("{remote}/{prefix}/{relative}")
    }
}

fn expand_prefix(manifest: &ArtifactManifest, prefix: &str) -> String {
    prefix
        .replace(
            "{machine_id}",
            &safe_component(manifest.machine_id.as_deref().unwrap_or("local"), "local"),
        )
        .replace("{scope}", &safe_component(&manifest.scope, "scope"))
        .replace("{project}", &safe_component(&manifest.scope, "scope"))
        .replace(
            "{session_id}",
            &safe_component(&manifest.session_id, "session"),
        )
        .replace("{harness}", manifest.harness.as_str())
}

fn relative_path_for(kind: ArtifactKind, path: &Path, source: Option<&str>) -> String {
    match kind {
        ArtifactKind::SessionRecord => "session.json".to_string(),
        ArtifactKind::Transformed => "logs/events.jsonl".to_string(),
        ArtifactKind::Terminal => "logs/pty.log".to_string(),
        ArtifactKind::Summaries => match source {
            Some(source) => match path.extension().and_then(|extension| extension.to_str()) {
                Some(extension) if !extension.is_empty() => {
                    format!(
                        "summaries/{}.{}",
                        safe_component(source, "summary"),
                        extension
                    )
                }
                _ => format!("summaries/{}", safe_component(source, "summary")),
            },
            None => format!("summaries/{}", file_name(path, "summary.md")),
        },
        ArtifactKind::ProviderRaw => format!(
            "raw/{}/{}",
            safe_component(source.unwrap_or("provider"), "provider"),
            file_name(path, "session.jsonl")
        ),
    }
}

fn file_name(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| safe_component(name, fallback))
        .unwrap_or_else(|| fallback.to_string())
}

fn safe_component(input: &str, fallback: &str) -> String {
    let sanitized = input
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => ch,
            _ => '_',
        })
        .collect::<String>();
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_scan_deadline_kills_the_group_and_reaps_the_leader() {
        use std::io::{BufRead, BufReader};
        use std::os::fd::AsRawFd;

        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & echo ready; wait"])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        stdout.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");

        let error = wait_history_command(
            child,
            false,
            Some(HistoryDeadline::after(Duration::from_millis(25))),
            None,
        )
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::TimedOut,
        );
        let mut pipe = libc::pollfd {
            fd: stdout.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut pipe, 1, 500) }, 1);
        assert_ne!(
            pipe.revents & libc::POLLHUP,
            0,
            "the descendant still holds stdout"
        );
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn redacted_artifacts_preserve_clean_input_and_refuse_incomplete_or_unsafe_sources() {
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let source = dir.path().join("events.jsonl");
            std::fs::write(&source, "{\"text\":\"normal transcript\"}\n").expect("write source");
            let plan = RcloneCopyPlan {
                kind: ArtifactKind::Transformed,
                source,
                relative_path: "logs/events.jsonl".to_string(),
                destination: "remote:bucket/logs/events.jsonl".to_string(),
                rclone: "rclone".to_string(),
                extra_args: vec![],
            };

            assert!(matches!(
                redacted_copy_source(&plan).expect("clean source"),
                RedactedCopySource::Original
            ));
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let secret = "sk-1234567890abcdefghijklmnopqrstuvwxyz";
            // Create an SQLite file containing a secret pattern in binary payload
            let db_source = dir.path().join("conversation.db");
            let mut data = b"SQLite format 3\0".to_vec();
            data.extend_from_slice(secret.as_bytes());
            std::fs::write(&db_source, &data).expect("write db");

            let plan = RcloneCopyPlan {
                kind: ArtifactKind::ProviderRaw,
                source: db_source.clone(),
                relative_path: "raw/agy/conversation.db".to_string(),
                destination: "remote:bucket/raw/agy/conversation.db".to_string(),
                rclone: "rclone".to_string(),
                extra_args: vec![],
            };

            // Must return Original directly, preserving binary integrity without reading or rewriting
            assert!(matches!(
                redacted_copy_source(&plan).expect("binary source"),
                RedactedCopySource::Original
            ));

            // Also test non-extension binary file with null byte
            let bin_source = dir.path().join("unknown_blob");
            let mut bin_data = vec![0u8; 100];
            bin_data.extend_from_slice(secret.as_bytes());
            std::fs::write(&bin_source, &bin_data).expect("write bin");

            let bin_plan = RcloneCopyPlan {
                kind: ArtifactKind::ProviderRaw,
                source: bin_source,
                relative_path: "raw/other/unknown_blob".to_string(),
                destination: "remote:bucket/raw/other/unknown_blob".to_string(),
                rclone: "rclone".to_string(),
                extra_args: vec![],
            };

            assert!(matches!(
                redacted_copy_source(&bin_plan).expect("binary blob"),
                RedactedCopySource::Original
            ));
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let source = dir.path().join("session.pty.log");
            let transcript =
                crate::transcript::Transcript::create_with_max_bytes(source.clone(), 16)
                    .expect("transcript");
            transcript.write(b"abcdefghijkl");
            let plan = RcloneCopyPlan {
                kind: ArtifactKind::Terminal,
                source,
                relative_path: "logs/pty.log".to_string(),
                destination: "remote:bucket/logs/pty.log".to_string(),
                rclone: "rclone".to_string(),
                extra_args: vec![],
            };

            let Err(error) = redacted_copy_source(&plan) else {
                panic!("partial corpus must be loud");
            };
            assert!(error.to_string().contains("explicitly truncated"));
            assert!(error.to_string().contains("logical offset 4"));
        }
    }

    #[test]
    fn compact_history_splits_concatenated_json_events_on_one_line() {
        let input = concat!(
            r#"{"kind":"session_start","ts_ms":1,"id":"s1","pid":1,"command":["claude"],"cwd":"/tmp","harness":"claude"}"#,
            r#"{"kind":"state","ts_ms":2,"state":"idle","awaiting_answer":false,"machine_id":"mc-test"}"#,
            "\n",
        );
        let compact = compact_history(std::io::Cursor::new(input)).expect("compact concatenated");
        assert_eq!(compact.harness, "claude");
        let mut decoder = flate2::read::GzDecoder::new(&compact.gz[..]);
        let mut decoded = String::new();
        std::io::Read::read_to_string(&mut decoder, &mut decoded).expect("gunzip");
        use crate::events::Event;
        let events: Vec<Event> = decoded
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid line"))
            .collect();
        assert!(matches!(
            events.as_slice(),
            [
                Event::SessionStart { ts_ms: 1, .. },
                Event::State { ts_ms: 2, .. },
            ]
        ));

        let truncated = format!("{}{{", input.trim_end());
        assert!(compact_history(std::io::Cursor::new(truncated)).is_err());
    }

    #[test]
    fn measure_history_namespace_kills_workers_at_deadline() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let pids = dir.path().join("pids");
        let rclone = dir.path().join("rclone");
        fs::write(
            &rclone,
            format!(
                "#!/bin/sh\nif [ \"$1\" = lsjson ]; then\n  printf '[{{\"Path\":\"a\",\"Size\":-1,\"IsDir\":true}},{{\"Path\":\"b\",\"Size\":-1,\"IsDir\":true}}]\\n'\n  exit 0\nfi\necho \"$$\" >> '{}'\nexec sleep 30\n",
                pids.display()
            ),
        )
        .expect("write rclone");
        fs::set_permissions(&rclone, fs::Permissions::from_mode(0o700)).expect("chmod rclone");

        let start = Instant::now();
        let error = measure_history_namespace_with_deadline(
            rclone.to_str().expect("utf8 path"),
            "r2:example-bucket/agent-history",
            false,
            HistoryDeadline::after(Duration::from_millis(200)),
        )
        .expect_err("deadline should abort slow rclone children");
        assert!(format!("{error:#}").contains("deadline"), "{error:#}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "elapsed {:?}",
            start.elapsed()
        );
        for line in fs::read_to_string(&pids).expect("pids").lines() {
            let pid: i32 = line.parse().expect("pid");
            assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "pid {pid} still alive");
        }
    }

    #[test]
    fn prepare_retention_backup_caches_below_max_bytes_and_tracks_uploads() {
        use std::os::unix::fs::PermissionsExt;

        let (_env, home) = crate::test_env::EnvGuard::isolated_home();
        let calls = home.join("rclone-calls");
        let rclone = home.join("rclone");
        fs::write(
            &rclone,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1\" in\n  lsjson) printf '[]\\n' ;;\n  copy) mkdir -p \"$3\" && cp -R \"$2/.\" \"$3\" ;;\n  *) exit 1 ;;\nesac\n",
                calls.display()
            ),
        )
        .expect("write rclone");
        fs::set_permissions(&rclone, fs::Permissions::from_mode(0o700)).expect("chmod rclone");
        fs::write(
            crate::config::config_path().expect("config path"),
            serde_json::to_vec(&serde_json::json!({
                "artifacts": {
                    "sync": {
                        "enabled": true,
                        "rclone": rclone,
                        "default_destination": "test",
                        "destinations": {
                            "test": {
                                "remote": "test:bucket/agent-history",
                                "max_bytes": 1000
                            }
                        }
                    }
                }
            }))
            .expect("encode config"),
        )
        .expect("write config");

        let first = prepare_retention_backup(true)
            .expect("first prepare")
            .expect("not quiet")
            .expect("enabled");
        assert_eq!(first.remaining_bytes(), Some(1000));
        drop(first);

        let second = prepare_retention_backup(true)
            .expect("second prepare")
            .expect("not quiet")
            .expect("enabled");
        assert_eq!(second.remaining_bytes(), Some(1000));
        drop(second);

        let recorded = fs::read_to_string(&calls).expect("calls");
        assert_eq!(
            recorded.lines().count(),
            1,
            "second quiet pass should reuse cached measurement: {recorded}"
        );

        let key = crate::federation::sha256_hex(b"test:bucket/agent-history");
        let cache_path = crate::paths::state_dir()
            .expect("state dir")
            .join("history-backup")
            .join(format!("{key}.json"));
        let near = HistoryNamespaceCache {
            bytes: 950,
            measured_at_ms: crate::session::now_ms().saturating_sub(3 * 3600 * 1000),
            local_added_bytes: 0,
        };
        fs::write(&cache_path, serde_json::to_vec(&near).expect("encode near"))
            .expect("write near");
        let third = prepare_retention_backup(true)
            .expect("third prepare")
            .expect("not quiet")
            .expect("enabled");
        assert_eq!(third.remaining_bytes(), Some(1000));
        drop(third);

        let recorded = fs::read_to_string(&calls).expect("calls after near recheck");
        assert_eq!(
            recorded.lines().count(),
            2,
            "near-ceiling cache older than 2h should trigger re-measurement: {recorded}"
        );
    }
}
