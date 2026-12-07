//! One-shot daemon-startup recovery after a machine reboot.
//!
//! A reboot kills every wrapper and provider process, so the next boot sees
//! live-dir records whose control socket is dead and whose recorded leader is
//! gone. The normal listing path archives those records and the sessions
//! vanish from `tm list`, requiring a manual native-context resume each.
//!
//! This pass runs once per boot, after the listener is up, and resumes every
//! session that was actually running under its exact Team Machine id through
//! the owned native-resume recipe (`resume_spawn_request` adopts the same id,
//! keeps the recorded runner/options/account/environment, and relaunches via
//! the harness's own resume argv for the recorded provider-native thread id).
//! It never revives finished, exited, coordinator, lifecycle-managed, or
//! desired-stopped sessions, never rotates accounts, and never touches a
//! session that still has a live socket or leader (the daemon-restart case,
//! where the survivor keeps running untouched).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::session::{ScopeFilter, SessionKind, SessionRecord};
use crate::state::State;

/// Marker env carried only by automatic reboot-recovery launches. It lets the
/// adoption boundary tell a recovery resume (which must not revive a lane
/// that finished or stopped while the resume was in flight) from an explicit
/// manual resume (which keeps its existing semantics).
pub(crate) const RECOVERY_AUTO_RESUME_ENV: &str = "TM_RECOVERY_AUTO_RESUME";

/// Test-only override for the OS boot clock, as epoch millis. Isolated
/// fixtures simulate a reboot without rebooting the machine.
#[cfg(debug_assertions)]
const TEST_OS_BOOT_OVERRIDE_ENV: &str = "TM_TEST_RECOVERY_OS_BOOT_MS";

/// What one boot's recovery pass did.
#[derive(Debug, Default)]
pub struct RecoveryReport {
    /// ids resumed under their exact pre-reboot Team Machine id.
    pub resumed: Vec<String>,
    /// (id, error) for candidates whose resume launch failed. their records
    /// stay on disk for the normal reconcile and manual resume paths.
    pub failed: Vec<(String, String)>,
}

/// Milliseconds since epoch when this machine's OS booted. `None` when the
/// platform clock cannot be read. Searched utilities first: the tree has
/// daemon invocation times and simulator boot times but no OS boot identity,
/// so this reads the platform source directly (`kern.boottime` on macOS,
/// `/proc/stat btime` on Linux, following the existing `sysctlbyname` and
/// `/proc` readers in `crates/tm-machine`). Missing boot evidence authorizes
/// nothing, so callers recover zero sessions when this is `None`.
pub(crate) fn os_boot_time_ms() -> Option<u64> {
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var(TEST_OS_BOOT_OVERRIDE_ENV)
        && let Ok(fake) = raw.trim().parse::<u64>()
    {
        return Some(fake);
    }
    platform_boot_time_ms()
}

#[cfg(target_os = "macos")]
pub(crate) fn platform_boot_time_ms() -> Option<u64> {
    let mut boot: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::timeval>();
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&mut boot as *mut libc::timeval).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    timeval_to_ms(boot.tv_sec, i64::from(boot.tv_usec))
}

#[cfg(target_os = "linux")]
pub(crate) fn platform_boot_time_ms() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat_btime(&contents)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn platform_boot_time_ms() -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
fn timeval_to_ms(secs: i64, usecs: i64) -> Option<u64> {
    let secs = u64::try_from(secs).ok()?;
    let sub_ms = u64::try_from(usecs).unwrap_or(0) / 1000;
    secs.checked_mul(1000)?.checked_add(sub_ms)
}

#[cfg(target_os = "linux")]
fn parse_proc_stat_btime(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("btime")
            && let Some(secs) = fields.next().and_then(|raw| raw.parse::<u64>().ok())
        {
            return secs.checked_mul(1000);
        }
    }
    None
}

/// A dispatch-time selection stashed for the boot hook below. `run()` selects
/// before any in-process reader can archive a dead-but-unrecovered record;
/// the hook takes it instead of selecting again.
type Preselection = Mutex<Option<Vec<(SessionRecord, String)>>>;

fn boot_preselection() -> &'static Preselection {
    static PRESELECTED: OnceLock<Preselection> = OnceLock::new();
    PRESELECTED.get_or_init(|| Mutex::new(None))
}

/// Stash a dispatch-time selection for the boot hook to take.
pub fn stash_boot_preselection(candidates: Vec<(SessionRecord, String)>) {
    if let Ok(mut slot) = boot_preselection().lock() {
        *slot = Some(candidates);
    }
}

/// Take the stashed dispatch-time selection, if any.
pub fn take_boot_preselection() -> Option<Vec<(SessionRecord, String)>> {
    boot_preselection().lock().ok()?.take()
}

/// Select the sessions lost to this boot while their records are still live
/// on disk. Blocking; call before the first reconcile pass, which archives
/// unreachable records and would otherwise win the race and leave nothing to
/// select. The returned clones carry everything the resume needs, so a later
/// archive cannot strand them.
pub fn select_boot_candidates(boot_started_at_ms: u64) -> Vec<(SessionRecord, String)> {
    let progress = |detail| {
        crate::startup_progress::publish(crate::startup_progress::Phase::Starting, Some(detail));
    };
    progress("reading OS boot time for reboot recovery".into());
    // boot identity first: without it a same-boot unobserved death is
    // indistinguishable from a reboot loss, and a guess recovers nothing.
    let os_boot_ms = match os_boot_time_ms() {
        Some(boot_ms) if boot_ms <= boot_started_at_ms => boot_ms,
        // stderr, not tracing: dispatch-time selection runs before the
        // tracing subscriber exists, and a silent refusal is unauditable.
        Some(boot_ms) => {
            eprintln!(
                "startup recovery: OS boot {boot_ms} postdates this daemon boot; selecting nothing"
            );
            return Vec::new();
        }
        None => {
            eprintln!("startup recovery: OS boot time unreadable; selecting nothing");
            return Vec::new();
        }
    };
    progress("retaining shutdown inventory for reboot recovery".into());
    if let Err(error) = crate::session::retain_reboot_shutdown_snapshot(os_boot_ms) {
        eprintln!("startup recovery: cannot retain shutdown snapshot: {error:#}");
    }
    progress("reading machine identity for reboot recovery".into());
    let local_machine = crate::machine::this_machine_id();
    // stop intent second: an unreadable desired state is unknown intent, and
    // unknown intent authorizes zero recovery launches.
    progress("reading agent stop intent for reboot recovery".into());
    let stopped_agents = match load_stopped_agents(local_machine.as_deref()) {
        Ok(stopped) => stopped,
        Err(error) => {
            eprintln!("startup recovery: desired state unreadable, selecting nothing: {error:#}");
            return Vec::new();
        }
    };
    progress("reading live session records for reboot recovery".into());
    let mut last_read_report = Instant::now();
    let stored = match crate::session::list_stored_live_records_with_progress(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |count| {
            if last_read_report.elapsed() >= Duration::from_secs(1) {
                progress(format!("reboot recovery: read {count} live records"));
                last_read_report = Instant::now();
            }
        },
    ) {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!("startup recovery: cannot list stored sessions: {error:#}");
            return Vec::new();
        }
    };
    // recovery needs the resume id, not display usage or pricing policy.
    let stored_count = stored.len();
    let mut enriched = Vec::with_capacity(stored_count);
    for (index, mut record) in stored.into_iter().enumerate() {
        if record.started_at_ms < os_boot_ms {
            recover_native_identity(&mut record);
        }
        enriched.push(record);
        progress(format!(
            "reboot recovery: {}/{stored_count} sessions",
            index + 1
        ));
    }
    let liveness = |record: &SessionRecord| RecordLiveness {
        socket_live: crate::session::is_record_live(record),
        leader_live: crate::session::record_session_leader_is_live(record),
    };
    let mut candidates = select_for_recovery(
        enriched,
        boot_started_at_ms,
        os_boot_ms,
        local_machine.as_deref(),
        &stopped_agents,
        &liveness,
    );
    // Own the candidates before the first reconcile runs: a resume that has
    // not finished yet must not lose its record to the archiver. The resume
    // pass releases every id when it ends; resumed ids are live again under
    // their exact ids, failed ones return to the normal archive path.
    let claimed = crate::session::claim_sessions_for_recovery(
        &candidates
            .iter()
            .map(|(record, _)| record.id.clone())
            .collect::<Vec<_>>(),
    );
    candidates.retain(|(record, _)| claimed.contains(&record.id));
    if stored_count > 0 {
        tracing::info!(
            stored = stored_count,
            candidates = candidates.len(),
            "startup recovery selection complete"
        );
    }
    candidates
}

// both selection and dispatch recover a missing id without deriving display state.
fn recover_native_identity(record: &mut SessionRecord) {
    if record.harness_session_id.is_none() {
        record.harness_session_id = crate::session::durable_harness_session_id(record);
    }
}

/// Read the durable stop intent once for a recovery pass. An absent machine
/// identity keeps the historical empty set; an unreadable store is an error
/// so the caller recovers nothing instead of guessing at intent.
fn load_stopped_agents(local_machine: Option<&str>) -> Result<HashSet<String>> {
    match local_machine {
        Some(machine) => crate::agent_desired_state::agents_in_state(
            machine,
            crate::agent_desired_state::DesiredRuntimeState::Stopped,
        ),
        None => Ok(HashSet::new()),
    }
}

/// Resume previously selected candidates under their exact ids. Releases
/// every claimed id when the pass ends, so failed resumes return to the
/// normal archive path instead of lingering under recovery ownership.
///
/// Every candidate is re-proven against current durable state immediately
/// before dispatch: selection clones go stale, and a finish, exit, or
/// desired stop that lands after selection must not be revived. A refused
/// candidate launches nothing, so its markers stay exactly as found.
pub fn resume_candidates(candidates: Vec<(SessionRecord, String)>) -> RecoveryReport {
    let mut report = RecoveryReport::default();
    let claimed: Vec<String> = candidates
        .iter()
        .map(|(record, _)| record.id.clone())
        .collect();
    tracing::info!(
        count = candidates.len(),
        "startup recovery: resuming sessions lost to reboot under their exact ids"
    );
    let local_machine = crate::machine::this_machine_id();
    let os_boot_ms = match os_boot_time_ms() {
        Some(boot_ms) => boot_ms,
        None => {
            tracing::warn!("startup recovery: OS boot time unreadable at dispatch");
            for (record, _) in &candidates {
                report.failed.push((
                    record.id.clone(),
                    "startup recovery dispatch refused: OS boot time unreadable".to_string(),
                ));
            }
            crate::session::release_sessions_from_recovery(&claimed);
            return report;
        }
    };
    let dispatch_now_ms = crate::session::now_ms();
    let snapshot = crate::reboot_recovery::snapshot().ok();
    for (record, _) in &candidates {
        let dispatch = (|| -> Result<String> {
            let evidence = snapshot.as_ref().filter(|snapshot| {
                snapshot.shutdown.alive_ids.contains(&record.id)
                    && snapshot
                        .shutdown
                        .alive_sessions
                        .iter()
                        .any(|entry| entry.id == record.id)
            });
            let mut awaiting_answer = record.awaiting_answer;
            if let Some(snapshot) = evidence {
                match crate::reboot_recovery::action(snapshot, record)? {
                    crate::reboot_recovery::RebootAction::ReplaceIdle => {
                        return Ok(crate::commands::respawn::restore_after_reboot_on_daemon(
                            record,
                            snapshot,
                            crate::reboot_recovery::RebootAction::ReplaceIdle,
                        )?
                        .new_id);
                    }
                    crate::reboot_recovery::RebootAction::Resume => {
                        awaiting_answer =
                            crate::reboot_recovery::awaiting_answer(snapshot, record)?;
                    }
                }
            } else if record.state == State::Idle
                && os_boot_ms.saturating_sub(record.last_state_change_ms) > 3_600_000
            {
                anyhow::bail!("idle session has no shutdown inventory for a fresh successor");
            }
            crate::commands::respawn::unless_succession_pending(&record.id, || {
                let stopped_agents = load_stopped_agents(local_machine.as_deref())?;
                let (fresh, native_id) = reauthorize_candidate(
                    record,
                    dispatch_now_ms,
                    os_boot_ms,
                    local_machine.as_deref(),
                    &stopped_agents,
                )?;
                if let Some(snapshot) = evidence {
                    if crate::reboot_recovery::action(snapshot, &fresh)?
                        != crate::reboot_recovery::RebootAction::Resume
                    {
                        anyhow::bail!("session needs a fresh successor after reboot");
                    }
                    awaiting_answer = crate::reboot_recovery::awaiting_answer(snapshot, &fresh)?;
                } else {
                    crate::succession::refuse_resume_of_superseded(&fresh)?;
                }
                resume_one(&fresh, &native_id, awaiting_answer)
            })?
            .with_context(|| format!("another respawn of `{}` is in flight", record.id))?
        })();
        match dispatch {
            Ok(id) => {
                tracing::info!(session_id = id, "startup recovery: resumed session");
                report.resumed.push(id);
            }
            Err(error) => {
                tracing::warn!(
                    session_id = record.id,
                    "startup recovery: resume failed: {error:#}"
                );
                report
                    .failed
                    .push((record.id.clone(), format!("{error:#}")));
            }
        }
    }
    if let Some(snapshot) = &snapshot {
        for id in &snapshot.shutdown.alive_ids {
            if claimed.contains(id) {
                continue;
            }
            let Ok(record) = crate::session::load_record_readonly(id) else {
                continue;
            };
            let Ok(action) = crate::reboot_recovery::action(snapshot, &record) else {
                continue;
            };
            match crate::commands::respawn::restore_after_reboot_on_daemon(
                &record, snapshot, action,
            ) {
                Ok(result) => report.resumed.push(result.new_id),
                Err(error) => {
                    tracing::warn!(
                        session_id = id,
                        "startup recovery: resume failed: {error:#}"
                    );
                    report.failed.push((id.clone(), format!("{error:#}")));
                }
            }
        }
    }
    crate::session::release_sessions_from_recovery(&claimed);
    report
}

/// Re-prove a selected candidate against current durable state immediately
/// before dispatch. Reads the stored record fresh (never the selection
/// clone), re-runs the full eligibility proof including boot identity and
/// stop intent, and re-probes liveness. Anything short of fully eligible is
/// an error and the caller launches nothing, so on-disk markers are
/// preserved untouched. The live-socket exclusion holds here too: a survivor
/// that appeared after selection owns the session.
pub(crate) fn reauthorize_candidate(
    stale: &SessionRecord,
    boot_started_at_ms: u64,
    os_boot_ms: u64,
    local_machine: Option<&str>,
    stopped_agents: &HashSet<String>,
) -> Result<(SessionRecord, String)> {
    let mut fresh = crate::session::load_record(&stale.id).with_context(|| {
        format!(
            "startup recovery: `{}` no longer has a stored record",
            stale.id
        )
    })?;
    recover_native_identity(&mut fresh);
    let native_id = recovery_native_id(
        &fresh,
        boot_started_at_ms,
        os_boot_ms,
        local_machine,
        stopped_agents,
    )
    .with_context(|| {
        format!(
            "startup recovery: `{}` is no longer eligible (finished, exited, managed, or desired-stopped)",
            stale.id
        )
    })?;
    if crate::session::is_record_live(&fresh)
        || crate::session::record_session_leader_is_live(&fresh)
    {
        anyhow::bail!(
            "startup recovery: `{}` became live after selection; leaving the survivor alone",
            stale.id
        );
    }
    Ok((fresh, native_id))
}

/// Adoption-time refusal for an automatic recovery resume that went stale
/// between dispatch and record creation. Only recovery launches carry the
/// marker env; explicit manual resumes keep their existing semantics. A
/// refusal bails before any record is written, so finish and stop markers
/// survive. An unreadable desired state refuses rather than guesses.
pub(crate) fn refuse_stale_auto_adoption(record: &SessionRecord) -> Result<()> {
    if record.finished_at_ms.is_some() {
        anyhow::bail!(
            "startup recovery: `{}` finished while its resume was in flight; leaving it finished",
            record.id
        );
    }
    if record.exited_at_ms.is_some() || matches!(record.state, State::Exited) {
        anyhow::bail!(
            "startup recovery: `{}` exited while its resume was in flight; leaving it exited",
            record.id
        );
    }
    if let Some(agent) = record.agent.as_deref() {
        let stopped = load_stopped_agents(crate::machine::this_machine_id().as_deref())?;
        if stopped.contains(agent) {
            anyhow::bail!(
                "startup recovery: `{}` was desired-stopped while its resume was in flight",
                record.id
            );
        }
    }
    Ok(())
}

/// Probed liveness for one stored record.
pub(crate) struct RecordLiveness {
    pub socket_live: bool,
    pub leader_live: bool,
}

/// The reboot signature plus the durable evidence authorizing a resume, in
/// selection order: still-alive sessions (the daemon-restart case) are left
/// running, everything else must prove it ran and is resumable.
pub(crate) fn select_for_recovery(
    records: Vec<SessionRecord>,
    boot_started_at_ms: u64,
    os_boot_ms: u64,
    local_machine: Option<&str>,
    stopped_agents: &HashSet<String>,
    liveness: &dyn Fn(&SessionRecord) -> RecordLiveness,
) -> Vec<(SessionRecord, String)> {
    let mut out = Vec::new();
    for record in records {
        let Some(native_id) = recovery_native_id(
            &record,
            boot_started_at_ms,
            os_boot_ms,
            local_machine,
            stopped_agents,
        ) else {
            continue;
        };
        let live = liveness(&record);
        // a live socket or leader means the session survived this restart
        // (plain daemon restart): never resume past a survivor.
        if live.socket_live || live.leader_live {
            continue;
        }
        out.push((record, native_id));
    }
    out
}

/// The durable evidence authorizing recovery of one record, returning the
/// preserved provider-native thread id. `None` means leave the record to its
/// existing owner (still-running session, coordinator/lifecycle reconciler,
/// desired-state stop, or the normal archive path).
pub(crate) fn recovery_native_id(
    record: &SessionRecord,
    boot_started_at_ms: u64,
    os_boot_ms: u64,
    local_machine: Option<&str>,
    stopped_agents: &HashSet<String>,
) -> Option<String> {
    if !matches!(record.kind, SessionKind::Worker) {
        return None;
    }
    // inconsistent clocks authorize nothing: the OS boot must not postdate
    // the daemon invocation that claims to follow it.
    if os_boot_ms > boot_started_at_ms {
        return None;
    }
    // only sessions that predate this boot; anything spawned after it belongs
    // to the normal startup race windows, not to the reboot.
    if record.started_at_ms >= boot_started_at_ms {
        return None;
    }
    // only sessions that started before this OS boot: a dead record from the
    // same boot died unobserved under a live machine (an ordinary daemon
    // restart), not in a reboot, so the normal archive path owns it.
    if record.started_at_ms >= os_boot_ms {
        return None;
    }
    if record.exited_at_ms.is_some() || matches!(record.state, State::Exited) {
        return None;
    }
    // never revive a finished lane; a human or the finish backstop closed it.
    if record.finished_at_ms.is_some() {
        return None;
    }
    if record.lifecycle_managed {
        return None;
    }
    if let Some(agent) = record.agent.as_deref()
        && stopped_agents.contains(agent)
    {
        return None;
    }
    if let (Some(owner), Some(local)) = (record.machine_id.as_deref(), local_machine)
        && owner != local
    {
        return None;
    }
    let native_id = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    // the session must have a captured runner and a native resume command for
    // its harness, otherwise the owned resume recipe cannot relaunch it.
    if record
        .runner
        .as_deref()
        .is_none_or(|runner| runner.trim().is_empty())
    {
        return None;
    }
    crate::commands::resume::harness_resume_argv(record.harness, native_id)?;
    Some(native_id.to_string())
}

/// Relaunch one reboot-lost session through the owned native-resume recipe,
/// adopting its exact Team Machine id. No account rotation, no option
/// changes, no pre-stop: candidacy already proved nothing is live.
fn resume_one(record: &SessionRecord, native_id: &str, awaiting_answer: bool) -> Result<String> {
    // a live holder would park the new process in a resume picker instead of
    // the conversation; candidacy proved socket and leader dead, so a held
    // lock here only refuses rather than stopping anything.
    if crate::commands::respawn::resume_needs_pre_stop(record.harness, true) {
        crate::commands::respawn::ensure_no_muse_holder(&record.id, record.harness, true)?;
    }
    let argv = crate::commands::resume::harness_resume_argv(record.harness, native_id)
        .with_context(|| {
            format!(
                "no native resume command for harness `{}`",
                record.harness.as_str()
            )
        })?;
    let mut request =
        crate::commands::resume::resume_spawn_request(record, argv, None, None, true)?;
    if awaiting_answer || record.awaiting_answer || crate::pause::is_paused(record)? {
        request.prompt_override = None;
    }
    // mark this launch as an automatic recovery so the adoption boundary can
    // refuse it if the lane finished or stopped while the resume was in
    // flight. explicit manual resumes never carry this marker.
    request
        .env
        .insert(RECOVERY_AUTO_RESUME_ENV.to_string(), "1".to_string());
    let cwd = crate::session::relaunch_cwd(record).to_path_buf();
    let machine_id = crate::machine::this_machine_id();
    let mut actor = crate::authorization::principal_actor(
        crate::config_engine::PrincipalKind::LocalCli,
        None,
        &cwd,
        crate::session::now_ms(),
    )?;
    // recovery keeps the configured local authority without claiming a person requested it.
    actor.kind = crate::authorization::ActorKind::Service;
    actor
        .grants
        .retain(|grant| grant.action != crate::authorization::Action::PolicyWrite.as_str());
    actor.id = format!(
        "startup-recovery@{}",
        machine_id.as_deref().unwrap_or("local")
    );
    let token = crate::session::mint_launch_token();
    let pending = crate::launch_attempt::begin_for_session(&token, Some(&record.id))?;
    pending.attribute(&actor, "startup_recovery", Some(&record.id))?;
    request.launch_token = Some(token);
    let result = (|| {
        let decision = crate::hooks::resume::ResumeDecision::evaluate(record, &actor)?;
        let workspace = decision.workspace(record, None)?;
        request.cwd = Some(workspace.cwd.clone());
        let resolved = crate::commands::spawn::resolved_spawn_request_for_actor(
            &request,
            true,
            &actor,
            machine_id.as_deref(),
        )?;
        crate::session_move::carry_native_thread_to(record, &resolved.env, &workspace.cwd)?;
        crate::commands::resume::stage_resume_note(record, workspace.note.as_deref())?;
        let announced = Arc::new(Mutex::new(None));
        let id = crate::commands::spawn::spawn_detached_with_pending(
            &resolved,
            Instant::now(),
            &announced,
        )?;
        if id != record.id {
            anyhow::bail!(
                "resume contract violation: `{}` relaunched as `{id}` instead of reusing its Team Machine id",
                record.id
            );
        }
        Ok(id)
    })();
    pending.finish(&result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: u64 = 1_791_000_000_000;

    fn record(fields: serde_json::Value) -> SessionRecord {
        let mut base = serde_json::json!({
            "id": "ab-rbot1",
            "pid": 99999,
            "command": ["claude"],
            "cwd": "/tmp/rsi-reboot-proof",
            "scope": "rsi-proof",
            "harness": "claude",
            "runner": "claude",
            "kind": "worker",
            "state": "running",
            "awaiting_answer": false,
            "started_at_ms": BOOT - 3_600_000,
            "last_state_change_ms": BOOT - 3_600_000,
            "socket_path": "/tmp/rsi-reboot-proof/ab-rbot1.sock",
            "pty_log_path": "/tmp/rsi-reboot-proof/ab-rbot1.pty.log",
            "events_path": "/tmp/rsi-reboot-proof/ab-rbot1.events.jsonl",
            "summary_path": "/tmp/rsi-reboot-proof/ab-rbot1.md",
            "harness_session_id": "claude-native-uuid-1",
            "headless": true,
        });
        for (key, value) in fields.as_object().expect("fields") {
            base[key] = value.clone();
        }
        serde_json::from_value(base).expect("record")
    }

    fn dead(_: &SessionRecord) -> RecordLiveness {
        RecordLiveness {
            socket_live: false,
            leader_live: false,
        }
    }

    fn select(
        records: Vec<SessionRecord>,
        liveness: &dyn Fn(&SessionRecord) -> RecordLiveness,
    ) -> Vec<(SessionRecord, String)> {
        select_for_recovery(
            records,
            BOOT,
            OS_BOOT_PRIOR,
            Some("mc-local"),
            &HashSet::new(),
            liveness,
        )
    }

    #[test]
    fn reboot_recovery_checks_current_stop_intent_before_dispatch() {
        {
            for fields in [
                serde_json::json!({ "finished_at_ms": BOOT - 1000 }),
                serde_json::json!({ "state": "exited" }),
                serde_json::json!({ "exited_at_ms": BOOT - 1000 }),
            ] {
                assert!(select(vec![record(fields)], &dead).is_empty());
            }
        }

        {
            // end-to-end selection through the same stored-live listing,
            // event enrichment, and socket/leader probes the daemon runs: a
            // worker that ran (native id, runner) and died with the machine
            // comes back as a candidate instead of vanishing into the archive.
            crate::test_env::with_temp_team_machine_home(|home| {
                let sessions = home.join("sessions");
                std::fs::create_dir_all(&sessions).unwrap();
                let mut stored = record(serde_json::json!({
                    "id": "ab-persist",
                    // pid 0 is never live; the socket path never answers.
                    "pid": 0,
                    // predates every real OS boot, so the boot-identity proof
                    // holds without depending on this machine's boot time.
                    "started_at_ms": 1,
                    "socket_path": home.join("ab-persist.sock").to_string_lossy(),
                    "events_path": home.join("ab-persist.events.jsonl").to_string_lossy(),
                }));
                stored.harness_session_id = None;
                stored.events_path = crate::paths::events_path(&stored.scope, &stored.id).unwrap();
                let event_log =
                    crate::events::EventLog::create(stored.events_path.clone()).unwrap();
                event_log
                    .write(&crate::events::Event::Activity {
                        ts_ms: 2,
                        turn_id: None,
                        source: "claude_hook".to_string(),
                        confidence: crate::events::Confidence::Exact,
                        activity: crate::activity::Activity::UserMessage {
                            text: "resume this conversation".to_string(),
                            session_id: Some("claude-native-uuid-9".to_string()),
                            message_id: None,
                        },
                    })
                    .unwrap();
                let body = serde_json::to_vec(&stored).unwrap();
                std::fs::write(sessions.join("ab-persist.json"), &body).unwrap();
                let os_boot = os_boot_time_ms().unwrap();
                let snapshot_path = crate::paths::shutdown_snapshot_path().unwrap();
                crate::session::write_shutdown_snapshot(
                    vec![crate::session::ShutdownSession {
                        id: stored.id.clone(),
                        state: State::Idle,
                        last_state_change_ms: os_boot - 3_600_001,
                        awaiting_answer: false,
                    }],
                    false,
                );
                let mut snapshot: crate::session::ShutdownSnapshot =
                    serde_json::from_slice(&std::fs::read(&snapshot_path).unwrap()).unwrap();
                snapshot.shutdown_ts_ms = os_boot - 1;
                crate::paths::atomic_write_private(
                    &snapshot_path,
                    &serde_json::to_vec(&snapshot).unwrap(),
                )
                .unwrap();
                let mut unrelated = stored.clone();
                unrelated.id = "ab-unrelated".to_string();
                std::fs::write(
                    sessions.join("ab-unrelated.json"),
                    serde_json::to_vec(&unrelated).unwrap(),
                )
                .unwrap();
                let listed = crate::session::list_records(ScopeFilter {
                    scope: None,
                    all_scopes: true,
                    include_exited: false,
                })
                .unwrap();
                assert!(listed.iter().any(|record| record.id == stored.id));
                assert!(!sessions.join("ab-unrelated.json").exists());
                assert!(!matches!(
                    crate::session::load_record(&stored.id).unwrap().state,
                    State::Exited
                ));
                assert_eq!(
                    crate::session::durable_harness_session_id(&stored).as_deref(),
                    Some("claude-native-uuid-9"),
                );
                let boot = crate::session::now_ms();
                let candidates = select_boot_candidates(boot);
                assert_eq!(candidates.len(), 1);
                assert_eq!(candidates[0].0.id, "ab-persist");
                assert_eq!(candidates[0].1, "claude-native-uuid-9");
                crate::session::consume_shutdown_snapshot_before(boot);
                assert!(!snapshot_path.exists());
                let retained: crate::session::RebootShutdownSnapshot = serde_json::from_slice(
                    &std::fs::read(home.join("reboot-shutdown.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(retained.os_boot_ms, os_boot);
                assert_eq!(retained.shutdown.alive_ids, vec!["ab-persist"]);
                assert_eq!(retained.shutdown.alive_sessions[0].state, State::Idle);
                assert_eq!(
                    retained.shutdown.alive_sessions[0].last_state_change_ms,
                    os_boot - 3_600_001
                );
                let same_boot = crate::session::ShutdownSnapshot {
                    shutdown_began: false,
                    shutdown_ts_ms: os_boot,
                    alive_ids: vec!["ab-other".to_string()],
                    alive_sessions: Vec::new(),
                };
                crate::paths::atomic_write_private(
                    &snapshot_path,
                    &serde_json::to_vec(&same_boot).unwrap(),
                )
                .unwrap();
                crate::session::retain_reboot_shutdown_snapshot(os_boot).unwrap();
                let unchanged: crate::session::RebootShutdownSnapshot = serde_json::from_slice(
                    &std::fs::read(home.join("reboot-shutdown.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(unchanged.shutdown.alive_ids, vec!["ab-persist"]);
                let legacy: crate::session::ShutdownSnapshot = serde_json::from_value(
                    serde_json::json!({"shutdown_ts_ms": os_boot - 1, "alive_ids": ["ab-persist"]}),
                )
                .unwrap();
                assert!(legacy.alive_sessions.is_empty());
                let progress =
                    crate::startup_progress::load().expect("recovery publishes boot progress");
                assert_eq!(progress.pid, std::process::id());
                assert_eq!(progress.phase, crate::startup_progress::Phase::Starting);
                assert!(progress.step >= 2);
                assert!(progress.updated_ms >= boot);
                let (fresh, native_id) = reauthorize_candidate(
                    &candidates[0].0,
                    boot,
                    os_boot_time_ms().unwrap(),
                    crate::machine::this_machine_id().as_deref(),
                    &HashSet::new(),
                )
                .expect("event-only resume identity survives the dispatch recheck");
                assert_eq!(native_id, "claude-native-uuid-9");
                assert_eq!(
                    fresh.harness_session_id.as_deref(),
                    Some(native_id.as_str())
                );
                assert!(
                    fresh.title.is_none(),
                    "recovery leaves display identity to its owner"
                );
                // selection claims; release so no other lib test inherits it.
                crate::session::release_sessions_from_recovery(&["ab-persist".to_string()]);
            });
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                let sessions = home.join("sessions");
                std::fs::create_dir_all(&sessions).unwrap();
                let path = sessions.join("ab-stop-race.json");
                let stored = record(serde_json::json!({
                    "id": "ab-stop-race",
                    "pid": 0,
                    "agent": "some:agent",
                    "socket_path": home.join("ab-stop-race.sock").to_string_lossy(),
                    "events_path": home.join("ab-stop-race.events.jsonl").to_string_lossy(),
                }));
                std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
                let stopped: HashSet<String> = ["some:agent".to_string()].into_iter().collect();
                let outcome =
                    reauthorize_candidate(&stored, BOOT, OS_BOOT_PRIOR, Some("mc-local"), &stopped);
                assert!(
                    outcome.is_err(),
                    "desired-stopped candidate must not dispatch"
                );
                crate::session::release_sessions_from_recovery(&["ab-stop-race".to_string()]);
            });
        }
    }

    const OS_BOOT_PRIOR: u64 = BOOT - 60_000;
}
