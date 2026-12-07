//! `tm machine artifacts <show|destinations|status|sync|narrow|backfill>`
//! — the inspection and manual-sync surface over [`crate::artifacts`].
//!
//! The read-only commands (`show`, `destinations`, `status`) touch manifests
//! and config only. `sync` and `backfill` shell out to rclone. `narrow` writes only the session's
//! sync narrowing.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::artifacts::{ArtifactKind, ArtifactManifest, RcloneCopyPlan, SyncAttempt};
use crate::cli::ArtifactsRequest;
use crate::config::{ArtifactSyncConfig, Config};
use crate::session::{ScopeFilter, SessionRecord};

const BACKFILL_MAX_CONCURRENCY: usize = 6;
const BACKFILL_PROGRESS_EVERY_SESSIONS: usize = 100;
const BACKFILL_MAX_ERROR_LINES: usize = 20;

pub fn run(request: ArtifactsRequest) -> Result<i32> {
    match request {
        ArtifactsRequest::Show { session, json } => show(session, json),
        ArtifactsRequest::Status { session, json } => status(session, json),
        ArtifactsRequest::Destinations { json } => destinations(json),
        ArtifactsRequest::Sync {
            session,
            destination,
            kind,
            dry_run,
        } => sync(session, destination, kind, dry_run),
        ArtifactsRequest::FinalSync { session } => final_sync(session),
        ArtifactsRequest::Narrow {
            session,
            kinds,
            reason,
        } => narrow(session, kinds, reason),
        ArtifactsRequest::Backfill {
            destination,
            kinds,
            concurrency,
            force,
            dry_run,
            scope,
            history,
            legacy_source,
            delete_legacy,
        } => match (history, legacy_source) {
            (true, Some(source)) => super::artifacts_history::migrate_legacy(
                &source,
                scope,
                concurrency,
                dry_run,
                delete_legacy,
            ),
            (true, None) => super::artifacts_history::local(scope, dry_run),
            (false, _) => backfill(destination, kinds, concurrency, force, dry_run, scope),
        },
        ArtifactsRequest::IndexHistory {
            concurrency,
            rebuild,
            dry_run,
        } => super::search::archive::build(concurrency, rebuild, dry_run),
    }
}

fn final_sync(session: String) -> Result<i32> {
    crate::artifacts::sync_final_artifacts_for_session(&session)?;
    Ok(0)
}

fn narrow(session: String, kinds: Vec<ArtifactKind>, reason: String) -> Result<i32> {
    let session_id = crate::session::resolve_id(&session)?;
    let record = crate::session::load_record(&session_id).with_context(|| {
        format!(
            "session {session_id} is not recorded on this machine; narrow it on its host with `tm run --machine <machine> --wait -- tm machine artifacts narrow {session_id} ...`"
        )
    })?;
    let now_ms = crate::session::now_ms();
    let actor = crate::authorization::local_actor(now_ms)?;
    let action = crate::authorization::Action::SessionControl;
    crate::authorization::enforce(
        &actor,
        action,
        &crate::authorization::Resource::local_session_record(
            &record,
            crate::machine::this_machine_id(),
        ),
        now_ms,
    )
    .map_err(|decision| {
        anyhow::anyhow!(
            "actor `{}` cannot perform {} on session `{}`: {}",
            actor.id,
            action.as_str(),
            record.id,
            decision.reason
        )
    })?;
    let narrowing = crate::artifacts::narrow_session_sync(&record, &kinds, &actor.id, &reason)?;
    crate::tm_println!(
        "{}: future artifact sync stopped for {}; local files and existing remote copies are unchanged",
        record.id,
        kind_list(&narrowing.kinds)
    );
    Ok(0)
}

fn kind_list(kinds: &[ArtifactKind]) -> String {
    kinds
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_narrowing(
    out: &mut impl Write,
    narrowing: Option<&crate::artifacts::SyncNarrowing>,
) -> io::Result<()> {
    let Some(narrowing) = narrowing else {
        return Ok(());
    };
    writeln!(
        out,
        "narrowed: {} (no further sync)",
        kind_list(&narrowing.kinds)
    )?;
    for entry in &narrowing.entries {
        writeln!(
            out,
            "  {} by {}: {} ({})",
            humanize_age_ms(crate::events::now_ms(), entry.at_ms),
            entry.actor,
            kind_list(&entry.kinds),
            entry.reason
        )?;
    }
    Ok(())
}

fn show(session: String, json: bool) -> Result<i32> {
    let session_id = crate::session::resolve_id(&session)?;
    let (_record, manifest) = crate::artifacts::manifest_for_session(&session_id)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&manifest)?);
        return Ok(0);
    }
    render_manifest(&manifest)
}

fn render_manifest(manifest: &ArtifactManifest) -> Result<i32> {
    let mut out = io::stdout().lock();
    writeln!(out, "## artifacts {}", manifest.session_id)?;
    writeln!(out, "scope:   {}", manifest.scope)?;
    writeln!(out, "harness: {}", manifest.harness.as_str())?;
    if let Some(machine) = &manifest.machine_id {
        writeln!(out, "machine: {machine}")?;
    }

    let sync = &manifest.effective_config.sync;
    writeln!(out)?;
    writeln!(
        out,
        "sync:    {} (destination `{}`)",
        if sync.enabled { "enabled" } else { "disabled" },
        sync.default_destination
    )?;
    writeln!(
        out,
        "modes:   transformed={:?} terminal={:?} provider_raw={:?} summaries={:?}",
        sync.transformed, sync.terminal, sync.provider_raw, sync.summaries
    )?;
    render_narrowing(&mut out, manifest.sync_narrowing.as_ref())?;

    writeln!(out)?;
    writeln!(out, "## {} artifact file(s)", manifest.files.len())?;
    for file in &manifest.files {
        let exists = if file.path.exists() {
            "present"
        } else {
            "missing"
        };
        let source = file
            .source
            .as_deref()
            .map(|source| format!(" [{source}]"))
            .unwrap_or_default();
        writeln!(
            out,
            "  {:<14} {:<7} {}{}",
            file.kind.as_str(),
            exists,
            file.relative_path,
            source
        )?;
        writeln!(out, "                 → {}", file.path.display())?;
    }
    out.flush()?;
    Ok(0)
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ArtifactStatusRow {
    pub kind: String,
    pub relative_path: String,
    pub local_path: String,
    pub present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<SyncAttempt>,
}

#[derive(Debug, Serialize)]
struct StatusReport {
    session_id: String,
    scope: String,
    sync_enabled: bool,
    default_destination: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sync_narrowing: Option<crate::artifacts::SyncNarrowing>,
    artifacts: Vec<ArtifactStatusRow>,
}

/// Join each registered artifact to its last sync attempt (by relative path)
/// and local existence. Pure so the join is unit-testable without rclone.
pub fn status_rows(manifest: &ArtifactManifest) -> Vec<ArtifactStatusRow> {
    manifest
        .files
        .iter()
        .map(|file| ArtifactStatusRow {
            kind: file.kind.as_str().to_string(),
            relative_path: file.relative_path.clone(),
            local_path: file.path.display().to_string(),
            present: file.path.exists(),
            last_sync: manifest.last_sync.get(&file.relative_path).cloned(),
        })
        .collect()
}

fn status(session: String, json: bool) -> Result<i32> {
    let session_id = crate::session::resolve_id(&session)?;
    let (_record, manifest) = crate::artifacts::manifest_for_session(&session_id)?;
    let rows = status_rows(&manifest);
    let sync = &manifest.effective_config.sync;

    if json {
        let report = StatusReport {
            session_id: manifest.session_id.clone(),
            scope: manifest.scope.clone(),
            sync_enabled: sync.enabled,
            default_destination: sync.default_destination.clone(),
            sync_narrowing: manifest.sync_narrowing.clone(),
            artifacts: rows,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }

    let now = crate::events::now_ms();
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "## artifacts status {} (scope {})",
        manifest.session_id, manifest.scope
    )?;
    writeln!(
        out,
        "sync: {} (destination `{}`)",
        if sync.enabled { "enabled" } else { "disabled" },
        sync.default_destination
    )?;
    render_narrowing(&mut out, manifest.sync_narrowing.as_ref())?;
    for row in &rows {
        let presence = if row.present { "present" } else { "missing" };
        let sync_state = match &row.last_sync {
            None => "never synced".to_string(),
            Some(attempt) if attempt.ok => format!(
                "synced {} → {}",
                humanize_age_ms(now, attempt.at_ms),
                attempt.remote_path
            ),
            Some(attempt) => format!(
                "FAILED {} → {} ({})",
                humanize_age_ms(now, attempt.at_ms),
                attempt.remote_path,
                attempt.error.as_deref().unwrap_or("error")
            ),
        };
        writeln!(out, "  {:<14} {:<7} {}", row.kind, presence, sync_state)?;
    }
    out.flush()?;
    Ok(0)
}

/// Render an age as a coarse "Ns/Nm/Nh/Nd ago" — there is no date crate in the
/// tree and an approximate age is enough for status output.
fn humanize_age_ms(now_ms: u64, then_ms: u64) -> String {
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

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DestinationView {
    pub name: String,
    pub remote: String,
    pub prefix: String,
    pub extra_args: Vec<String>,
    pub default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct DestinationsReport {
    enabled: bool,
    default_destination: String,
    rclone: String,
    destinations: Vec<DestinationView>,
}

/// Build the per-destination view from a layered sync config. Pure so the
/// projection (including the `default` marker) is unit-testable without a
/// filesystem.
pub fn destination_views(sync: &ArtifactSyncConfig) -> Vec<DestinationView> {
    sync.destinations
        .iter()
        .map(|(name, destination)| DestinationView {
            name: name.clone(),
            remote: destination.remote.clone(),
            prefix: destination.prefix.clone(),
            extra_args: destination.extra_args.clone(),
            default: *name == sync.default_destination,
            max_bytes: destination.max_bytes,
        })
        .collect()
}

fn destinations(json: bool) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let config = Config::load_for_cwd(&cwd)?;
    let sync = &config.artifacts.sync;
    let views = destination_views(sync);

    if json {
        let report = DestinationsReport {
            enabled: sync.enabled,
            default_destination: sync.default_destination.clone(),
            rclone: sync.rclone.clone(),
            destinations: views,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }

    let mut out = io::stdout().lock();
    writeln!(
        out,
        "## {} artifact destination(s) — sync {}",
        views.len(),
        if sync.enabled { "enabled" } else { "disabled" }
    )?;
    if views.is_empty() {
        writeln!(out, "(no destinations configured)")?;
    }
    for view in &views {
        let marker = if view.default { " (default)" } else { "" };
        writeln!(out, "  {}{marker}", view.name)?;
        writeln!(out, "    remote: {}", view.remote)?;
        writeln!(out, "    prefix: {}", view.prefix)?;
        if let Some(max_bytes) = view.max_bytes {
            writeln!(out, "    ceiling: {max_bytes} bytes")?;
        }
        if !view.extra_args.is_empty() {
            writeln!(out, "    args:   {}", view.extra_args.join(" "))?;
        }
    }
    out.flush()?;
    Ok(0)
}

fn sync(
    session: String,
    destination: Option<String>,
    kind: Option<ArtifactKind>,
    dry_run: bool,
) -> Result<i32> {
    let session_id = crate::session::resolve_id(&session)?;
    let (record, mut manifest) = crate::artifacts::manifest_for_session(&session_id)?;
    // Resolve destinations from the *current* layered config (for the session's
    // cwd), not the manifest's frozen effective_config, so a recovery sync can
    // target destinations added after the session ran.
    let sync_config = Config::load_for_cwd(crate::session::config_resolution_cwd(&record))?
        .artifacts
        .sync;
    let plans = crate::artifacts::plan_manual_copies(
        &manifest,
        &sync_config,
        destination.as_deref(),
        kind,
    )?;

    let destination_name = destination
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&sync_config.default_destination)
        .to_string();

    let mut out = io::stdout().lock();
    if plans.is_empty() {
        crate::tm_writeln!(
            out,
            "no artifacts to sync for {session_id} (destination `{destination_name}`)"
        )?;
        out.flush()?;
        return Ok(0);
    }

    if dry_run {
        writeln!(
            out,
            "[dry-run] would sync {} artifact(s) to `{destination_name}`:",
            plans.len()
        )?;
        for plan in &plans {
            let presence = if plan.source.exists() {
                ""
            } else {
                " (missing locally — would be skipped)"
            };
            writeln!(
                out,
                "  {:<14} {} → {}{presence}",
                plan.kind.as_str(),
                plan.source.display(),
                plan.destination
            )?;
        }
        out.flush()?;
        return Ok(0);
    }

    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    for plan in &plans {
        if !plan.source.exists() {
            writeln!(
                out,
                "  skip {:<14} {} (missing locally)",
                plan.kind.as_str(),
                plan.relative_path
            )?;
            skipped += 1;
            continue;
        }
        let result = crate::artifacts::run_rclone_copy(plan);
        crate::artifacts::record_sync_attempt(&mut manifest, plan, &destination_name, &result);
        match &result {
            Ok(()) => {
                writeln!(
                    out,
                    "  sync {:<14} {} → {}",
                    plan.kind.as_str(),
                    plan.relative_path,
                    plan.destination
                )?;
                copied += 1;
            }
            Err(error) => {
                writeln!(
                    out,
                    "  fail {:<14} {}: {error:#}",
                    plan.kind.as_str(),
                    plan.relative_path
                )?;
                failed += 1;
            }
        }
    }

    // Persist the sync bookkeeping so `artifacts status` can report it.
    let manifest_path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
    if let Err(error) = manifest.write(&manifest_path) {
        writeln!(
            out,
            "  warning: failed to record sync bookkeeping: {error:#}"
        )?;
    }

    crate::tm_writeln!(
        out,
        "synced {copied} artifact(s) to `{destination_name}` ({skipped} skipped, {failed} failed)"
    )?;
    out.flush()?;
    if failed > 0 {
        anyhow::bail!("{failed} artifact(s) failed to sync to `{destination_name}`");
    }
    Ok(0)
}

#[derive(Debug, Clone)]
struct BackfillOptions {
    destination: Option<String>,
    kinds: Vec<ArtifactKind>,
    sync_config: ArtifactSyncConfig,
    force: bool,
    dry_run: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct BackfillStats {
    sessions: usize,
    candidates: usize,
    copied: usize,
    skipped_synced: usize,
    skipped_missing: usize,
    failed: usize,
    session_errors: usize,
}

impl BackfillStats {
    fn add(&mut self, other: Self) {
        self.sessions += other.sessions;
        self.candidates += other.candidates;
        self.copied += other.copied;
        self.skipped_synced += other.skipped_synced;
        self.skipped_missing += other.skipped_missing;
        self.failed += other.failed;
        self.session_errors += other.session_errors;
    }
}

#[derive(Debug, Default)]
struct BackfillOutcome {
    stats: BackfillStats,
    errors: Vec<String>,
}

struct BackfillShared {
    queue: VecDeque<SessionRecord>,
    total: usize,
    stats: BackfillStats,
    errors: Vec<String>,
}

fn backfill(
    destination: Option<String>,
    kinds: Vec<ArtifactKind>,
    concurrency: usize,
    force: bool,
    dry_run: bool,
    scope: Option<String>,
) -> Result<i32> {
    if concurrency == 0 || concurrency > BACKFILL_MAX_CONCURRENCY {
        bail!("artifact backfill concurrency must be between 1 and {BACKFILL_MAX_CONCURRENCY}");
    }

    let sync_config = Config::load_for_cwd(&std::env::current_dir()?)?
        .artifacts
        .sync;
    let kinds = selected_backfill_kinds(kinds);
    let mut records = crate::session::list_records(ScopeFilter {
        scope: scope.as_deref(),
        all_scopes: scope.is_none(),
        include_exited: true,
    })?;
    let mut seen = BTreeSet::new();
    records.retain(|record| seen.insert(record.id.clone()));

    let destination_label = destination
        .as_deref()
        .map(|name| format!("`{name}`"))
        .unwrap_or_else(|| {
            format!(
                "current configured default `{}`",
                sync_config.default_destination
            )
        });
    let kinds_label = kinds
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let total = records.len();
    {
        let mut out = io::stdout().lock();
        let dry_run_label = if dry_run { " [dry-run]" } else { "" };
        crate::tm_writeln!(
            out,
            "artifact backfill{dry_run_label}: {total} session(s), destination {destination_label}, kinds {kinds_label}, concurrency {concurrency}"
        )?;
        if force {
            crate::tm_writeln!(
                out,
                "force enabled: previously successful syncs will be retried"
            )?;
        }
        out.flush()?;
    }

    if total == 0 {
        return Ok(0);
    }

    let shared = Arc::new(Mutex::new(BackfillShared {
        queue: records.into_iter().collect(),
        total,
        stats: BackfillStats::default(),
        errors: Vec::new(),
    }));
    let options = Arc::new(BackfillOptions {
        destination,
        kinds,
        sync_config,
        force,
        dry_run,
    });
    let workers = concurrency.min(total);

    thread::scope(|scope| {
        for _ in 0..workers {
            let shared = Arc::clone(&shared);
            let options = Arc::clone(&options);
            scope.spawn(move || {
                loop {
                    let record = {
                        let mut guard = shared.lock().expect("backfill queue mutex poisoned");
                        guard.queue.pop_front()
                    };
                    let Some(record) = record else {
                        break;
                    };

                    let outcome = match backfill_record(&record, &options) {
                        Ok(outcome) => outcome,
                        Err(error) => BackfillOutcome {
                            stats: BackfillStats {
                                sessions: 1,
                                session_errors: 1,
                                ..BackfillStats::default()
                            },
                            errors: vec![format!("{}: {error:#}", record.id)],
                        },
                    };

                    let mut guard = shared.lock().expect("backfill stats mutex poisoned");
                    guard.stats.add(outcome.stats);
                    merge_error_lines(&mut guard.errors, outcome.errors);
                    if should_print_backfill_progress(guard.stats.sessions, guard.total) {
                        print_backfill_progress(guard.stats, guard.total, options.dry_run);
                    }
                }
            });
        }
    });

    let guard = shared.lock().expect("backfill final stats mutex poisoned");
    print_backfill_final(guard.stats, guard.total, options.dry_run, &guard.errors)?;
    if guard.stats.failed > 0 || guard.stats.session_errors > 0 {
        return Ok(1);
    }
    Ok(0)
}

fn selected_backfill_kinds(kinds: Vec<ArtifactKind>) -> Vec<ArtifactKind> {
    if kinds.is_empty() {
        return vec![
            ArtifactKind::Transformed,
            ArtifactKind::Summaries,
            ArtifactKind::ProviderRaw,
        ];
    }
    let mut selected = Vec::new();
    for kind in kinds {
        if kind != ArtifactKind::SessionRecord && !selected.contains(&kind) {
            selected.push(kind);
        }
    }
    selected
}

fn backfill_record(record: &SessionRecord, options: &BackfillOptions) -> Result<BackfillOutcome> {
    let (record, mut manifest) = crate::artifacts::manifest_for_session(&record.id)
        .with_context(|| format!("load artifact manifest for {}", record.id))?;
    let sync_config = &options.sync_config;
    let destination_name = resolved_destination_name(sync_config, options.destination.as_deref());
    let mut plans = Vec::new();
    for kind in &options.kinds {
        plans.extend(crate::artifacts::plan_manual_copies(
            &manifest,
            sync_config,
            options.destination.as_deref(),
            Some(*kind),
        )?);
    }

    let mut outcome = BackfillOutcome {
        stats: BackfillStats {
            sessions: 1,
            ..BackfillStats::default()
        },
        errors: Vec::new(),
    };
    let mut dirty = false;
    for plan in &plans {
        if !plan.source.exists() {
            outcome.stats.skipped_missing += 1;
            continue;
        }
        if !options.force && already_synced_to_plan(&manifest, plan, &destination_name) {
            outcome.stats.skipped_synced += 1;
            continue;
        }

        outcome.stats.candidates += 1;
        if options.dry_run {
            continue;
        }

        let result = crate::artifacts::run_rclone_copy(plan);
        crate::artifacts::record_sync_attempt(&mut manifest, plan, &destination_name, &result);
        dirty = true;
        match result {
            Ok(()) => outcome.stats.copied += 1,
            Err(error) => {
                outcome.stats.failed += 1;
                push_error_line(
                    &mut outcome.errors,
                    format!("{} {}: {error:#}", record.id, plan.relative_path),
                );
            }
        }
    }

    if dirty {
        let manifest_path = crate::paths::artifact_manifest_path(&record.scope, &record.id)?;
        if let Err(error) = manifest.write(&manifest_path) {
            outcome.stats.session_errors += 1;
            push_error_line(
                &mut outcome.errors,
                format!(
                    "{}: failed to record sync bookkeeping at {}: {error:#}",
                    record.id,
                    manifest_path.display()
                ),
            );
        }
    }

    Ok(outcome)
}

fn resolved_destination_name(sync: &ArtifactSyncConfig, destination: Option<&str>) -> String {
    destination
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&sync.default_destination)
        .to_string()
}

fn already_synced_to_plan(
    manifest: &ArtifactManifest,
    plan: &RcloneCopyPlan,
    destination_name: &str,
) -> bool {
    manifest
        .last_sync
        .get(&plan.relative_path)
        .is_some_and(|attempt| {
            attempt.ok
                && attempt.destination == destination_name
                && attempt.remote_path == plan.destination
        })
}

fn should_print_backfill_progress(done: usize, total: usize) -> bool {
    done == total || done.is_multiple_of(BACKFILL_PROGRESS_EVERY_SESSIONS)
}

fn print_backfill_progress(stats: BackfillStats, total: usize, dry_run: bool) {
    let mut out = io::stdout().lock();
    let action = if dry_run { "would copy" } else { "copied" };
    let done = stats.sessions;
    let action_count = if dry_run {
        stats.candidates
    } else {
        stats.copied
    };
    let _ = crate::tm_writeln!(
        out,
        "backfill progress: {done}/{total} session(s); {action} {action_count}, already synced {}, missing {}, failed {}, session errors {}",
        stats.skipped_synced,
        stats.skipped_missing,
        stats.failed,
        stats.session_errors
    );
    let _ = out.flush();
}

fn print_backfill_final(
    stats: BackfillStats,
    total: usize,
    dry_run: bool,
    errors: &[String],
) -> Result<()> {
    let mut out = io::stdout().lock();
    let action = if dry_run { "would copy" } else { "copied" };
    let action_count = if dry_run {
        stats.candidates
    } else {
        stats.copied
    };
    crate::tm_writeln!(
        out,
        "backfill complete: {}/{} session(s); {action} {action_count}, already synced {}, missing {}, failed {}, session errors {}",
        stats.sessions,
        total,
        stats.skipped_synced,
        stats.skipped_missing,
        stats.failed,
        stats.session_errors
    )?;
    if !errors.is_empty() {
        crate::tm_writeln!(out, "first {} error(s):", errors.len())?;
        for error in errors {
            writeln!(out, "  - {error}")?;
        }
    }
    out.flush()?;
    Ok(())
}

fn push_error_line(errors: &mut Vec<String>, error: String) {
    if errors.len() < BACKFILL_MAX_ERROR_LINES {
        errors.push(error);
    }
}

fn merge_error_lines(target: &mut Vec<String>, source: Vec<String>) {
    for error in source {
        push_error_line(target, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_synced_requires_successful_same_destination_and_remote() {
        use crate::config::ArtifactsConfig;
        use crate::harness::Harness;

        let mut manifest = ArtifactManifest::new(
            "ab-test",
            None,
            "repo",
            Harness::Codex,
            ArtifactsConfig::default(),
        );
        let plan = RcloneCopyPlan {
            kind: ArtifactKind::Transformed,
            source: "/tmp/events.jsonl".into(),
            relative_path: "logs/events.jsonl".to_string(),
            destination: "r2:bucket/team-machine/logs/events.jsonl".to_string(),
            rclone: "rclone".to_string(),
            extra_args: Vec::new(),
        };

        manifest.last_sync.insert(
            plan.relative_path.clone(),
            SyncAttempt {
                sha256: None,
                at_ms: 1_700_000_000_000,
                destination: "r2".to_string(),
                remote_path: plan.destination.clone(),
                ok: true,
                error: None,
            },
        );

        assert!(already_synced_to_plan(&manifest, &plan, "r2"));
        assert!(!already_synced_to_plan(&manifest, &plan, "gdrive"));

        manifest
            .last_sync
            .get_mut(&plan.relative_path)
            .expect("sync attempt")
            .ok = false;
        assert!(!already_synced_to_plan(&manifest, &plan, "r2"));

        manifest
            .last_sync
            .get_mut(&plan.relative_path)
            .expect("sync attempt")
            .ok = true;
        manifest
            .last_sync
            .get_mut(&plan.relative_path)
            .expect("sync attempt")
            .remote_path = "r2:bucket/other/events.jsonl".to_string();
        assert!(!already_synced_to_plan(&manifest, &plan, "r2"));
    }
}
