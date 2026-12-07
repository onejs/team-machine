//! `tm session interrupt` / `tm session continue`, pause and resume agents
//! (roles.md §3).
//!
//! These ride the raw-input plane the terminal lens already owns: no
//! `SIGSTOP`, no process-group machinery. `interrupt` injects the harness's
//! native interrupt key (ESC/ESC-ESC/^C, `Harness::interrupt_sequence`);
//! `continue` submits the resume text (`continue` by default, or a
//! manager-authored line) through the canonical owner submission contract
//! (`control::inject_send`), so only the listener's confirmed receipt counts
//! as a resume. Both can target one session, a whole scope, or every live
//! worker (pause/resume-the-world).

use anyhow::{Context, Result};
use base64::Engine;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::scope;
use crate::session::{self, ScopeFilter, SessionRecord};

/// What a control verb targets.
#[derive(Debug, Clone)]
pub enum Target {
    /// One session by id or alias.
    Session(String),
    /// Every live worker in a scope (defaults to the cwd scope).
    Scope(Option<String>),
    /// Every live worker on this machine.
    All,
}

#[derive(Debug, Clone)]
pub struct InterruptRequest {
    pub target: Target,
    pub machine: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContinueRequest {
    pub target: Target,
    pub machine: Option<String>,
    /// Resume text; defaults to `continue`.
    pub text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StopRequest {
    pub reason: Option<String>,
    pub target: Target,
    pub machine: Option<String>,
    pub idle_headless: bool,
    pub older_than: Option<String>,
    pub yes: bool,
    /// End only the named session, leaving its spawned tree running.
    pub preserve_children: bool,
    /// Move the stopped sessions' open tasks and live children to this live
    /// session before stopping.
    pub successor: Option<String>,
    /// Stop even though the session owns open tasks or live children.
    pub orphan_ok: bool,
}

#[derive(Debug, Clone)]
pub struct DetachRequest {
    pub session: String,
}

#[derive(Debug, Clone)]
pub struct OrganizeRequest {
    pub session: String,
    pub parent: String,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct OrganizeResult {
    pub session: String,
    pub parent: String,
    pub previous_parent: Option<String>,
}

/// What ending a session does to the sub-agents it spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cascade {
    /// End the whole spawned tree with it. The default, and what every
    /// lifecycle path other than an explicit `--preserve-children` uses.
    Descendants,
    /// End only the target. Its sub-agents are reparented to the top of the
    /// session tree first, so they survive as roots instead of pointing at a
    /// session that no longer exists.
    PreserveChildren,
}

/// Resolve a target to the set of worker records it names.
fn resolve_targets(target: &Target) -> Result<Vec<SessionRecord>> {
    match target {
        Target::Session(id) => {
            let resolved = session::resolve_id(id)?;
            match session::load_record(&resolved) {
                Ok(rec) => Ok(vec![rec]),
                Err(err) => {
                    // live only: stop and interrupt land here for every id
                    // that is not a local session, and a run's exited workers
                    // need no signal (see live_workers_for_workflow_run).
                    let workflow_records = live_workers_for_workflow_run(id)?;
                    if !workflow_records.is_empty() {
                        return Ok(workflow_records);
                    }
                    Err(err)
                }
            }
        }
        Target::Scope(scope_opt) => {
            let cwd = std::env::current_dir().ok();
            let default_scope = cwd.as_deref().map(scope::resolve);
            let scope = scope_opt.clone().or(default_scope);
            Ok(live_workers(ScopeFilter {
                scope: scope.as_deref(),
                all_scopes: false,
                include_exited: false,
            })?)
        }
        Target::All => Ok(live_workers(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?),
    }
}

/// Live sessions carrying `run_id`. Run teardown uses this, not
/// [`workers_for_workflow_run`]: an archived worker's leader is dead by
/// construction, so stopping it is a no-op — and the archived fallback reads
/// every archived record on the machine (tens of thousands of files) on
/// every workflow run.
pub(crate) fn live_workers_for_workflow_run(run_id: &str) -> Result<Vec<SessionRecord>> {
    Ok(session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?
    .into_iter()
    .filter(|r| r.workflow.as_ref().is_some_and(|w| w.run_id == run_id))
    .collect())
}

/// Every session carrying `run_id`, live preferred, archived included.
/// Shared by run-targeted stops; run teardown uses the live-only lookup
/// above so a scheduled workflow never scans the whole archive to stop
/// workers that already exited.
pub(crate) fn workers_for_workflow_run(run_id: &str) -> Result<Vec<SessionRecord>> {
    let matching = live_workers_for_workflow_run(run_id)?;
    if !matching.is_empty() {
        return Ok(matching);
    }
    let all = session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: true,
    })?;
    Ok(all
        .into_iter()
        .filter(|r| r.workflow.as_ref().is_some_and(|w| w.run_id == run_id))
        .collect())
}

/// Whether `id` addresses a workflow run rather than a session: no session
/// record loads, but workers carry it as their run id or a run dir exists
/// for it (a run that never spawned still cancels).
fn resolve_run_target(id: &str) -> bool {
    if session::resolve_id(id)
        .ok()
        .and_then(|resolved| session::load_record(&resolved).ok())
        .is_some()
    {
        return false;
    }
    // cheap checks only: this runs for every stop or interrupt of an id that
    // is not a local session, federated stops for a peer's sessions included,
    // and reading the whole archive here cost seconds per call on a machine
    // with a large one. a run's exited workers do not need stopping.
    crate::commands::workflow::workflow_run_exists(id)
        || live_workers_for_workflow_run(id).is_ok_and(|workers| !workers.is_empty())
}

fn live_workers(filter: ScopeFilter) -> Result<Vec<SessionRecord>> {
    Ok(session::list_records(filter)?
        .into_iter()
        .filter(|r| r.kind == session::SessionKind::Worker && session::is_record_live(r))
        .collect())
}

/// Write raw bytes into a session's PTY master via its control socket.
fn inject_bytes(record: &SessionRecord, bytes: &[u8]) -> Result<()> {
    let socket = session::live_socket_path(&record.id)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    crate::control::term_input(&socket, b64)
        .with_context(|| format!("inject into {}", record.id))?;
    Ok(())
}

fn authorize_targets(
    action: crate::authorization::Action,
    targets: &[SessionRecord],
) -> Result<()> {
    for record in targets {
        crate::authorization::enforce_local(action, &record.id)?;
    }
    Ok(())
}

/// Interrupt every live agent named by `target`. Returns the set of
/// session ids actually interrupted, used by the `tm session interrupt` CLI.
/// Records an interrupt receipt per interrupted session so audits can see
/// who interrupted whom and through which entry path.
pub fn interrupt(target: &Target) -> Result<Vec<String>> {
    let actor = crate::events::ActionActor::current_or_local();
    interrupt_with_actor(
        target,
        &actor,
        crate::events::ActionCause::ORIGIN_INTERNAL_INTERRUPT,
    )
}

pub fn interrupt_with_actor(
    target: &Target,
    actor: &crate::events::ActionActor,
    origin: &'static str,
) -> Result<Vec<String>> {
    let targets = resolve_targets(target)?;
    interrupt_records(target, &targets, actor, origin)
}

/// Inject the interrupt key into already-resolved `targets`. A named session
/// whose bytes cannot be delivered errors naming the target, so the caller
/// never reads a delivery failure as "no live agents"; a broadcast skips
/// undeliverable sessions the way it always has. Only a delivered injection
/// records a receipt. Mirrors `resume_records`.
fn interrupt_records(
    target: &Target,
    targets: &[SessionRecord],
    actor: &crate::events::ActionActor,
    origin: &'static str,
) -> Result<Vec<String>> {
    authorize_targets(crate::authorization::Action::SessionInterrupt, targets)?;
    let mut hit = Vec::new();
    for record in targets {
        match inject_bytes(record, record.harness.interrupt_sequence()) {
            Ok(()) => {
                let _ = crate::events::record_action(
                    &record.id,
                    &record.scope,
                    &record.events_path,
                    crate::events::SessionActionKind::Interrupt,
                    actor.clone(),
                    crate::events::ActionCause::direct_origin(origin),
                    None,
                );
                hit.push(record.id.clone());
            }
            Err(error) if matches!(target, Target::Session(_)) => {
                return Err(error)
                    .with_context(|| format!("cannot interrupt session `{}`", record.id));
            }
            Err(_) => {}
        }
    }
    Ok(hit)
}

/// Resume every live agent named by `target` with `text` (default
/// `continue`). Returns the session ids whose continuation the owner
/// confirmed as a submitted turn. Text that parked in a busy composer
/// without starting a turn is reported through `run_continue`, not here.
/// What one resume actually established: sessions whose continuation the
/// owner confirmed as a submitted turn, and sessions whose text parked in
/// a busy composer without starting one. A refused or otherwise
/// unconfirmed submission is neither: for a single-session target it is an
/// error, for a broadcast it is skipped the way a failed injection was.
#[derive(Debug, Default)]
struct ResumeOutcome {
    continued: Vec<String>,
    queued: Vec<(String, String)>,
}

fn resume_records(
    target: &Target,
    targets: &[SessionRecord],
    text: Option<&str>,
) -> Result<ResumeOutcome> {
    authorize_targets(crate::authorization::Action::SessionInterrupt, targets)?;
    let text = text.unwrap_or("continue");
    let source_session = crate::authorization::current_session();
    let mut outcome = ResumeOutcome::default();
    for record in targets {
        // `continue` rides the canonical owner submission contract, not the
        // raw TermInput plane: only the listener's confirmed receipt proves
        // the provider accepted a new turn. A socket that took the bytes
        // proves nothing when the provider refused or errored, so a refused
        // session must never read back as continued. The raw text goes in
        // with `source_session`; the listener prefixes the team-machine
        // attribution itself, exactly like `send`. No interrupt (a continue
        // must not stop the current turn) and no human-input bypass (a
        // continue must not submit a human's draft along with it).
        let reply = crate::control::inject_send(
            &record.id,
            text,
            true,
            source_session.as_deref(),
            None,
            crate::control::InjectSendOptions::default(),
            record.harness,
        );
        match reply {
            Ok(crate::control::SendReply::Delivered) => {
                outcome.continued.push(record.id.clone());
            }
            // parked composer text is already saved: report the owner's
            // reason as queued so a sender never re-runs and pastes twice
            Ok(
                crate::control::SendReply::QueuedMidTurn(reason)
                | crate::control::SendReply::ParkedUnsubmitted(reason),
            ) => {
                outcome.queued.push((record.id.clone(), reason));
            }
            Ok(refusal) => {
                if matches!(target, Target::Session(_)) {
                    return Err(continue_refused_error(&record.id, &refusal));
                }
            }
            Err(error) if matches!(target, Target::Session(_)) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot continue session `{}`; if it has exited, use `tm session resume {}`",
                        record.id, record.id
                    )
                });
            }
            Err(_) => {}
        }
    }
    Ok(outcome)
}

/// A refused continuation in the sender's own words: the owner contract
/// already established these outcomes, so `continue` reports them instead
/// of claiming a resume. Wording mirrors the `send` CLI for the same
/// replies. Never retries: a refused request stays refused.
fn continue_refused_error(id: &str, reply: &crate::control::SendReply) -> anyhow::Error {
    match reply {
        crate::control::SendReply::Delivered | crate::control::SendReply::QueuedMidTurn(_) => {
            anyhow::anyhow!("target `{id}` confirmed its continuation")
        }
        crate::control::SendReply::LegacyInserted => anyhow::anyhow!(
            "target `{id}` predates the current submit contract; the text is in its composer but was not submitted"
        ),
        crate::control::SendReply::PendingStartup => {
            anyhow::anyhow!("target `{id}` harness is still starting")
        }
        crate::control::SendReply::QuestionRejected(_) => {
            anyhow::anyhow!("target `{id}` is asking a question; refusing to continue over it")
        }
        crate::control::SendReply::HumanInputPending => {
            anyhow::anyhow!("target `{id}` has non-empty unsubmitted human input")
        }
        crate::control::SendReply::SubmissionBusy(reason)
        | crate::control::SendReply::TransportRejected(reason) => anyhow::anyhow!("{reason}"),
        crate::control::SendReply::ParkedUnsubmitted(_) => {
            unreachable!("resume_records reports parked text as queued")
        }
    }
}

/// The owner-confirmed outcome of one continuation, carried end-to-end:
/// local resume -> HTTP reply -> owner federation ack -> coordinator reply
/// -> CLI. Only `Continued` prints as continued; `Queued` prints the exact
/// owner reason. Anything else the owner says (a refusal, a transport
/// failure) is an error at the call site, never a receipt, so a refused
/// request stays refused instead of reading back as a resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinueReceipt {
    Continued,
    Queued { reason: String },
}

/// Run one continuation against the live owner of `session_id` and return
/// the owner's own receipt: only a confirmed submission is `Continued`,
/// parked composer text is `Queued` with the owner's reason, and anything
/// else errors with the owner's wording. Same `resume_records` contract as
/// `resume`, without the lossy reduction to a continued-only id list, so
/// the HTTP and federation replies can carry what the owner actually said.
pub fn resume_single_receipt(session_id: &str, text: Option<&str>) -> Result<ContinueReceipt> {
    let target = Target::Session(session_id.to_string());
    let targets = resolve_targets(&target)?;
    let outcome = resume_records(&target, &targets, text)?;
    if outcome.continued.iter().any(|id| id == session_id) {
        return Ok(ContinueReceipt::Continued);
    }
    if let Some((_, reason)) = outcome.queued.iter().find(|(id, _)| id == session_id) {
        return Ok(ContinueReceipt::Queued {
            reason: reason.clone(),
        });
    }
    anyhow::bail!("session {session_id} is not live")
}

/// The federation ack payload for a continuation: the receipt alone, so the
/// coordinator can re-emit it inside its own HTTP envelope. Mirrors the
/// `Send` lane, which carries the owning daemon's `SendDelivery` the same
/// way instead of treating a successful transport write as delivery.
pub fn continue_receipt_json(receipt: &ContinueReceipt) -> serde_json::Value {
    match receipt {
        ContinueReceipt::Continued => serde_json::json!({ "status": "continued" }),
        ContinueReceipt::Queued { reason } => {
            serde_json::json!({ "status": "queued", "reason": reason })
        }
    }
}

/// The HTTP reply for a continuation: the usual `ok`/`session_id` envelope
/// plus the owner's receipt. Older readers that only look at `ok` keep
/// working; readers that report continued must go through
/// `parse_continue_receipt`, which refuses to guess.
pub fn continue_response_json(session_id: &str, receipt: &ContinueReceipt) -> serde_json::Value {
    let mut body = continue_receipt_json(receipt);
    body["ok"] = serde_json::Value::Bool(true);
    body["session_id"] = serde_json::Value::String(session_id.to_string());
    body
}

/// Read back one continuation receipt, strictly: only `continued` reports
/// continued, `queued` carries the exact owner reason, and a missing or
/// unknown receipt is an error, never a silent continued. There is no
/// legacy fallback: an envelope without a receipt proves the owner never
/// confirmed anything, so claiming continued would resurface the exact bug
/// this receipt exists to fix. Errors never resubmit; the caller's text
/// already reached the owner exactly once.
pub fn parse_continue_receipt(
    session_id: &str,
    value: serde_json::Value,
) -> Result<ContinueReceipt> {
    match value.get("status").and_then(|status| status.as_str()) {
        Some("continued") => Ok(ContinueReceipt::Continued),
        Some("queued") => match value.get("reason").and_then(|reason| reason.as_str()) {
            Some(reason) if !reason.is_empty() => Ok(ContinueReceipt::Queued {
                reason: reason.to_string(),
            }),
            _ => anyhow::bail!(
                "owner queued `{session_id}` without a reason; refusing to report continued without one"
            ),
        },
        Some(other) => anyhow::bail!(
            "owner returned an unknown continuation receipt `{other}` for `{session_id}`"
        ),
        None => anyhow::bail!(
            "daemon did not return a continuation receipt for `{session_id}`; refusing to report continued without one"
        ),
    }
}

/// Hang up a session's live PTY leader (shared by the `tm stop` CLI
/// and the federation lifecycle path). Ending a session
/// also ends every sub-agent it spawned (its transitive `parent_id`
/// descendants) so a parent never leaves orphaned workers behind.
pub fn stop(session_id: &str) -> Result<()> {
    let actor = crate::events::ActionActor::current_or_local();
    stop_with_actor(
        session_id,
        &actor,
        Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
    )
}

pub fn stop_with_actor(
    session_id: &str,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<()> {
    if resolve_run_target(session_id) {
        let workers = workers_for_workflow_run(session_id).unwrap_or_default();
        stop_run_records(session_id, &workers, Cascade::Descendants, actor, reason)?;
        return Ok(());
    }
    let targets = resolve_targets(&Target::Session(session_id.to_string()))?;
    if targets.is_empty() {
        anyhow::bail!("session {session_id} not found");
    }
    stop_records(&targets, Cascade::Descendants, actor, reason)?;
    Ok(())
}

/// Stop one session after a failed spawn without ending the tree under it. A
/// session that never started its turn spawned nothing, so anything parented
/// to its id predates the attempt: an adopted or stable id (the coordinator
/// relaunches onto `coordinator`, resume reuses its id) still has live
/// workers linked, and a cascading stop ends them for a startup failure that
/// was never theirs. Survivors keep running as roots, the way a manual
/// detach-then-stop would leave them.
pub fn stop_with_actor_preserve_children(
    session_id: &str,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<()> {
    if resolve_run_target(session_id) {
        let workers = workers_for_workflow_run(session_id).unwrap_or_default();
        stop_run_records(
            session_id,
            &workers,
            Cascade::PreserveChildren,
            actor,
            reason,
        )?;
        return Ok(());
    }
    let targets = resolve_targets(&Target::Session(session_id.to_string()))?;
    if targets.is_empty() {
        anyhow::bail!("session {session_id} not found");
    }
    stop_records(&targets, Cascade::PreserveChildren, actor, reason)?;
    Ok(())
}

/// Detach a session from its parent so it becomes a root of this repository's
/// session tree: nothing spawns it, so no later ancestor stop can cascade into
/// it or the subtree hanging off it. Returns the parent it was detached from.
pub fn detach(session_id: &str) -> Result<(String, Option<String>)> {
    let actor = crate::authorization::local_actor(crate::session::now_ms())
        .map(crate::events::ActionActor::from)
        .unwrap_or_else(|_| crate::events::ActionActor::current_or_local());
    detach_local_with_authorizer(
        session_id,
        |id| crate::authorization::enforce_local(crate::authorization::Action::SessionControl, id),
        &actor,
    )
}

/// apply one detach to a session record owned by this machine. the HTTP
/// handler authorizes the actor before calling this path, so it passes a
/// no-op authorizer the same way [`reparent_local_with_actor`] does.
pub(crate) fn detach_local_with_actor(
    session_id: &str,
    actor: &crate::events::ActionActor,
) -> Result<(String, Option<String>)> {
    detach_local_with_authorizer(session_id, |_| Ok(()), actor)
}

fn detach_local_with_authorizer(
    session_id: &str,
    authorize: impl FnOnce(&str) -> Result<()>,
    actor: &crate::events::ActionActor,
) -> Result<(String, Option<String>)> {
    let id = session::resolve_id(session_id)?;
    let record = session::load_record(&id)?;
    authorize(&record.id)?;
    let previous = session::detach_parent(&record.id)?;
    let _ = crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Detach,
        actor.clone(),
        crate::events::ActionCause::Direct { reason: None },
        Some(serde_json::json!({ "previous_parent": previous })),
    );
    Ok((record.id, previous))
}

/// apply one coordinator-validated move to a session record owned by this
/// machine. the coordinator serializes and validates the complete fleet parent
/// chain before calling this path; the record lock in [`session::set_parent`]
/// keeps the owner's durable write atomic.
pub(crate) fn reparent_local_with_actor(
    session_id: &str,
    new_parent_id: &str,
    actor: &crate::events::ActionActor,
) -> Result<OrganizeResult> {
    reparent_local_with_authorizer(session_id, new_parent_id, |_| Ok(()), actor)
}

fn reparent_local_with_authorizer(
    session_id: &str,
    new_parent_id: &str,
    authorize: impl FnOnce(&str) -> Result<()>,
    actor: &crate::events::ActionActor,
) -> Result<OrganizeResult> {
    let child_id = session::resolve_id(session_id)?;
    let parent_id = new_parent_id.to_string();
    let child_record = session::load_record(&child_id).with_context(|| {
        format!("child session `{child_id}` was not found on its owning machine")
    })?;
    authorize(&child_record.id)?;
    let previous = session::set_parent(&child_record.id, &parent_id)?;
    let _ = crate::events::record_action(
        &child_record.id,
        &child_record.scope,
        &child_record.events_path,
        crate::events::SessionActionKind::Move,
        actor.clone(),
        crate::events::ActionCause::Direct { reason: None },
        Some(serde_json::json!({
            "previous_parent": previous,
            "new_parent": parent_id,
        })),
    );
    Ok(OrganizeResult {
        session: child_record.id,
        parent: parent_id,
        previous_parent: previous,
    })
}

/// Every record transitively spawned by `root_id` (follows `parent_id` links).
fn descendants_of(root_id: &str, all: &[SessionRecord]) -> Vec<SessionRecord> {
    let edges: Vec<(&str, Option<&str>)> = all
        .iter()
        .map(|r| (r.id.as_str(), r.parent_id.as_deref()))
        .collect();
    let ids: HashSet<String> = crate::session::descendant_depths(root_id, &edges)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    all.iter()
        .filter(|r| ids.contains(&r.id))
        .cloned()
        .collect()
}

/// Every live session transitively spawned by `root_id` (across all scopes —
/// a sub-agent may run in a different cwd than its parent).
pub fn live_descendants(root_id: &str) -> Vec<SessionRecord> {
    let all = session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default();
    descendants_of(root_id, &all)
}

/// [`live_descendants`] for a gate that must not act on a partial census: an
/// unreadable stored record is an error, never an absent child.
///
/// A worker child on another machine leaves no local record, so a lead whose
/// only worker children run elsewhere would read as childless. The durable launch mark says this session has launched
/// workers, so always include the fleet in its census (t-mvs876mj-1mb00). An unreadable
/// fleet is an error, never an empty child set. Sessions that never launched a
/// worker skip the fleet read, so the ordinary census costs nothing new.
pub fn live_descendants_complete(root_id: &str) -> Result<Vec<SessionRecord>> {
    let mut all = session::list_records_complete(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    if session::has_launched_worker(root_id) {
        let fleet = fleet_session_records()
            .context("list the fleet for live children before acting on a worker census")?;
        for record in fleet {
            if all.iter().all(|known| known.id != record.id) {
                all.push(record);
            }
        }
    }
    Ok(descendants_of(root_id, &all))
}

/// `id`'s record as it reads now, when it is still live and its parent chain
/// still reaches `root_id`. A session moved under another parent since the
/// descendant snapshot was taken, or one that exited, comes back `None`, so a
/// cascade never ends a child that now belongs to a live successor (r53264
/// moved r53212 -> r54424, then r53212's stop cascaded into it). The remaining
/// gap is the moment between this read and the hangup, not a whole stop.
fn still_descends_from(root_id: &str, id: &str) -> Option<SessionRecord> {
    let record = session::load_record_readonly(id).ok()?;
    if matches!(record.state, crate::state::State::Exited) {
        return None;
    }
    let mut seen = HashSet::from([record.id.clone()]);
    let mut parent = record.parent_id.clone();
    while let Some(parent_id) = parent {
        if parent_id == root_id {
            return Some(record);
        }
        if !seen.insert(parent_id.clone()) {
            return None;
        }
        parent = session::load_record_readonly(&parent_id)
            .ok()
            .and_then(|ancestor| ancestor.parent_id);
    }
    None
}

/// Hang up every live descendant of `root_id` and return the signalled ids.
pub fn stop_descendants_with_cause(
    root_id: &str,
    root_actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Vec<String> {
    // a session moving to another machine keeps its id, so its children stay
    // linked to it and must outlive the stop on this one.
    if crate::session_move::is_moving_away(root_id) {
        return Vec::new();
    }
    let mut descendants = live_descendants(root_id);
    let edges: Vec<_> = descendants
        .iter()
        .map(|record| (record.id.as_str(), record.parent_id.as_deref()))
        .collect();
    let depths: std::collections::HashMap<_, _> = session::descendant_depths(root_id, &edges)
        .into_iter()
        .collect();
    // Stop leaves first so a child's exit hook cannot independently cascade
    // into its children before this stop records the original ancestor.
    descendants.sort_by_key(|record| std::cmp::Reverse(depths[&record.id]));
    descendants
        .into_iter()
        // the snapshot is stale by the time a later descendant's turn comes:
        // each hangup waits on its process, and a `tm session respawn --resume --machine` can land in that
        // window. act on the record as it reads now, and only while it still
        // descends from `root_id`.
        .filter_map(|snapshot| still_descends_from(root_id, &snapshot.id))
        .filter(|rec| {
            if rec.pid == 0 {
                return false;
            }
            let cause = crate::events::ActionCause::Cascade {
                ancestor_id: root_id.to_string(),
                root_actor: root_actor.clone(),
                reason: reason.map(str::to_string),
            };
            let _ = crate::events::record_action(
                &rec.id,
                &rec.scope,
                &rec.events_path,
                crate::events::SessionActionKind::Stop,
                root_actor.clone(),
                cause,
                None,
            );
            hangup_session_leader(
                &rec.id,
                rec.pid,
                crate::process_env::proven_session_wrapper(rec),
            )
            .is_ok()
        })
        .map(|rec| rec.id)
        .collect()
}

/// The sub-agents a preserve-children stop keeps: `root_id`'s direct worker
/// children.
fn preservable_children(root_id: &str) -> Vec<SessionRecord> {
    live_descendants(root_id)
        .into_iter()
        .filter(|rec| {
            rec.parent_id.as_deref() == Some(root_id) && rec.kind == session::SessionKind::Worker
        })
        .collect()
}

/// move `root_id`'s surviving sub-agents to the top of the session tree.
///
/// The write has to be durable before the parent is signalled, and it has to
/// be the `parent_id` link itself rather than a flag this function remembers:
/// `tm _session`'s own exit path runs [`stop_descendants_with_cause`] again when the agent
/// exits (`pty.rs`), and the daemon walks the same links. Cutting the link is
/// what makes every one of those paths agree the children are no longer part
/// of this tree. Their own subtrees follow automatically, since a grandchild
/// is only reachable through the child that now roots it.
fn preserve_children_of(root_id: &str) -> Result<Vec<String>> {
    let mut preserved = Vec::new();
    for child in preservable_children(root_id) {
        session::detach_parent(&child.id).with_context(|| {
            format!(
                "detach {} from {root_id} before stopping its parent",
                child.id
            )
        })?;
        preserved.push(child.id);
    }
    Ok(preserved)
}

/// What a stop actually did: the sessions it ended, the workflow runs it
/// canceled, the sub-agents it left running as roots, and already-stopped
/// sessions dismissed.
#[derive(Debug, Default, Clone)]
pub struct StopOutcome {
    pub stopped: Vec<String>,
    pub stopped_runs: Vec<String>,
    pub preserved: Vec<String>,
    pub already_stopped: Vec<String>,
    pub cancelled_waits: Vec<String>,
}

/// Stop every live agent named by `target`. `cascade` decides what happens to
/// each one's spawned descendants — shared by the CLI `stop` verb.
pub fn stop_target(target: &Target, cascade: Cascade) -> Result<StopOutcome> {
    let actor = crate::events::ActionActor::current_or_local();
    stop_target_with_actor(
        target,
        cascade,
        &actor,
        Some(crate::events::ActionCause::ORIGIN_CLI_STOP),
    )
}

pub fn stop_target_with_actor(
    target: &Target,
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<StopOutcome> {
    // a workflow run id addresses the run, not its current workers: signal
    // the run (no future spawns) and stop its workers as one action.
    // stopping a run's workers without signaling it just lets the engine
    // spawn replacements, which is how a stopped run kept going.
    if let Target::Session(id) = target
        && resolve_run_target(id)
    {
        return stop_workflow_run_target(id, cascade, actor, reason);
    }
    let targets = resolve_targets(target)?;
    authorize_targets(crate::authorization::Action::SessionStop, &targets)?;
    stop_records(&targets, cascade, actor, reason)
}

/// Stop a workflow run: signal it (no future spawns), then stop its workers
/// through the normal cascaded path. Authorization matches a worker stop:
/// the run acts through its workers, so the workers' stop permission
/// governs the run.
fn stop_workflow_run_target(
    run_id: &str,
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<StopOutcome> {
    let workers = workers_for_workflow_run(run_id).unwrap_or_default();
    authorize_targets(crate::authorization::Action::SessionStop, &workers)?;
    stop_run_records(run_id, &workers, cascade, actor, reason)
}

/// Signal a run and stop its workers. Shared by the authorized target path
/// and the single-session path (whose callers authorize or are trusted
/// internal stops).
fn stop_run_records(
    run_id: &str,
    workers: &[SessionRecord],
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<StopOutcome> {
    crate::commands::workflow::signal_workflow_run(run_id)?;
    let mut outcome = stop_records(workers, cascade, actor, reason)?;
    outcome.stopped_runs.push(run_id.to_string());
    Ok(outcome)
}

/// record stop intent on a dead session so automatic recovery still honors it.
fn reconcile_stopped_record(
    record: &SessionRecord,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) {
    let cause = crate::events::ActionCause::Direct {
        reason: reason.map(str::to_string),
    };
    let _ = crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Stop,
        actor.clone(),
        cause,
        None,
    );
    if let Ok(live_path) = crate::paths::record_path(&record.id) {
        session::archive_unreachable_live_record(&live_path, record);
    }
}

/// a stale record has no wrapper to finish cleanup. launch the same cleanup
/// path in a separate process so the stop response is never held by simctl.
fn cleanup_stale_session(record: &SessionRecord) -> Result<()> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(crate::session_resources::cleanup_log_path(record))?;
    let child = std::process::Command::new(std::env::current_exe()?)
        .args(["_cleanup-session", &record.id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log)
        .spawn()
        .with_context(|| format!("launch resource cleanup for {}", record.id))?;
    // the daemon's idle reaper stops stale records too; an unreaped child
    // would sit as a zombie in that long-lived process.
    crate::reaper::reap_detached(child);
    Ok(())
}

pub fn run_cleanup_session(id: &str) -> Result<i32> {
    let record = session::load_record(id)?;
    // the entrypoint exists for records with no live leader left to end.
    // refuse a record that still reads live with a live leader, so a hand
    // invocation cannot yank a running session's build dirs and browsers out
    // from under it. liveness here mirrors `confirm_session_stopped`: a dead
    // leader means `stop` has converged and leftover resources are fair game,
    // which is also the state `stop`'s own detached spawns observe.
    if session::is_record_live_fresh(&record) && session::pid_is_live(record.pid) {
        anyhow::bail!("session `{id}` still reads live; stop it first");
    }
    let cleanup = crate::session_resources::cleanup_session_resources(
        &record,
        &crate::session_resources::live_session_ids(),
    );
    crate::session_resources::log_cleanup(&record, &cleanup);
    Ok(0)
}

fn stop_records(
    targets: &[SessionRecord],
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
) -> Result<StopOutcome> {
    let mut outcome = StopOutcome::default();
    let hit = &mut outcome.stopped;
    let mut failed = Vec::new();
    let mut ending_ids = HashSet::new();
    for record in targets {
        ending_ids.insert(record.id.clone());
        if cascade == Cascade::Descendants {
            ending_ids.extend(
                live_descendants(&record.id)
                    .into_iter()
                    .map(|child| child.id),
            );
        }
    }
    let pending_waits = crate::commands::wait::running_job_ids_for_sessions(&ending_ids)?;
    for record in targets {
        // A session the stop must converge before reporting: only an
        // already-archived record or one still inside startup is a no-op. A
        // corpse (no socket, no processes, past startup) reconciles to
        // exited; a session whose socket is gone but which still owns live
        // processes is unreachable, not stopped — it falls through to the
        // identity kill below, then archives, so the record cannot read idle
        // forever while its processes burn.
        let mut archive_after_kill = false;
        let mut has_owned_process = false;
        if !session::is_record_live_fresh(record) {
            // the control socket is gone, the record is past startup, and
            // no process carries this session's identity: a corpse, not a
            // live session. A recycled numeric pid must not count as alive
            // (`kill(pid, 0)` proves nothing about identity). Reconcile it
            // through the same archive the list repair pass uses, so this
            // stop takes effect instead of reporting success while the
            // record keeps reading live.
            has_owned_process = crate::process_env::session_has_live_process(&record.id);
            let corpse = !matches!(record.state, crate::state::State::Exited)
                && !session::is_record_young(record)
                && !has_owned_process;
            if corpse {
                reconcile_stopped_record(record, actor, reason);
                cleanup_stale_session(record)?;
                eprintln!(
                    "resource cleanup log: {}",
                    crate::session_resources::cleanup_log_path(record).display()
                );
                outcome.already_stopped.push(record.id.clone());
                continue;
            }
            if (matches!(record.state, crate::state::State::Exited) && !has_owned_process)
                || session::is_record_young(record)
                || (record.pid == 0 && !has_owned_process)
            {
                // already archived, still starting, or no leader pid to
                // signal: nothing for this stop to end.
                outcome.already_stopped.push(record.id.clone());
                continue;
            }
            archive_after_kill = true;
        }
        // move children before signalling anything. a child still linked to this
        // session when its wrapper exits is taken down by the run-lifecycle
        // cascade, which never sees this request.
        if cascade == Cascade::PreserveChildren {
            outcome.preserved.extend(preserve_children_of(&record.id)?);
        }
        // report the cascade. stopping a parent ends its whole spawned tree,
        // and returning only the named target made that invisible: stopping
        // one session silently took two mid-task workers with it (p4642 ->
        // p4915/p4912, 2026-07-24) and nothing in the output said so.
        for id in stop_descendants_with_cause(&record.id, actor, reason) {
            if !hit.contains(&id) {
                hit.push(id);
            }
        }
        if record.pid != 0
            || has_owned_process
            || crate::process_env::session_has_live_process(&record.id)
        {
            let cause = crate::events::ActionCause::Direct {
                reason: reason.map(str::to_string),
            };
            let _ = crate::events::record_action(
                &record.id,
                &record.scope,
                &record.events_path,
                crate::events::SessionActionKind::Stop,
                actor.clone(),
                cause,
                None,
            );
            let stop_result = if record.pid != 0 {
                hangup_session_leader(
                    &record.id,
                    record.pid,
                    crate::process_env::proven_session_wrapper(record),
                )
            } else if crate::pty::shutdown_session_processes(&record.id)
                && crate::process_env::session_owned_pids(&record.id).is_empty()
            {
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "session {} still has live processes after identity shutdown",
                    record.id
                ))
            };
            match stop_result {
                Ok(()) => match confirm_session_stopped(&record.id) {
                    Ok(()) => {
                        hit.push(record.id.clone());
                        eprintln!(
                            "resource cleanup log: {}",
                            crate::session_resources::cleanup_log_path(record).display()
                        );
                        if archive_after_kill {
                            // the socket was already gone before this kill, so
                            // no wrapper teardown will file the exit: retire
                            // the wedged wrapper and archive the converged
                            // record now, or the fleet keeps reading the
                            // pre-stop state.
                            if let Ok(current) = session::load_record(&record.id) {
                                if let Some(wrapper) =
                                    crate::process_env::proven_session_wrapper(&current)
                                    && session::pid_is_live(wrapper)
                                {
                                    crate::pty::shutdown_process_if(wrapper, || {
                                        crate::process_env::process_is_session_wrapper(wrapper)
                                    });
                                }
                                if let Ok(live_path) = crate::paths::record_path(&record.id) {
                                    session::archive_unreachable_live_record(&live_path, &current);
                                }
                            }
                            cleanup_stale_session(record)?;
                        }
                    }
                    Err(error) => failed.push(format!("{} ({error})", record.id)),
                },
                Err(error) => failed.push(format!("{} ({error})", record.id)),
            }
        }
    }
    let mut cancelled_waits = Vec::new();
    for id in hit.iter().chain(outcome.already_stopped.iter()) {
        match crate::commands::wait::cancel_jobs_for_session(id) {
            Ok(cancelled) => {
                for job in cancelled {
                    if !cancelled_waits.contains(&job.id) {
                        cancelled_waits.push(job.id);
                    }
                }
            }
            Err(error) => eprintln!("could not cancel waits for {id}: {error:#}"),
        }
    }
    for job_id in pending_waits {
        if !cancelled_waits.contains(&job_id)
            && crate::commands::wait::load_job(&job_id)
                .is_ok_and(|job| job.state == crate::commands::wait::WaitState::Cancelled)
        {
            cancelled_waits.push(job_id);
        }
    }
    outcome.cancelled_waits = cancelled_waits;
    if !failed.is_empty() {
        anyhow::bail!(
            "stopped {} agent(s), but failed to stop {}: {}",
            hit.len(),
            failed.len(),
            failed.join(", ")
        );
    }
    Ok(outcome)
}

/// Copy-pasteable Team Machine commands that bring each stopped session back
/// on its own provider-native thread.
///
/// `respawn --resume` already covers a detached worker, but an interactive
/// session lives in the user's terminal where Team Machine cannot relaunch it. The
/// `tm session resume` owns provider selection, the native thread id, cwd, account, and
/// Team Machine id reuse. The hint must stay on that public path instead of
/// teaching the user to bypass it with provider-specific commands.
pub fn resume_hints(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter_map(|id| {
            let mut record = session::load_record(id).ok()?;
            session::enrich_derived_from_events(&mut record);
            let native = record
                .harness_session_id
                .as_deref()
                .map(str::trim)
                .filter(|native| !native.is_empty())?;
            crate::commands::resume::harness_resume_argv(record.harness, native)?;
            Some(format!("tm session resume {}", record.id))
        })
        .collect()
}

fn confirm_session_stopped(session_id: &str) -> Result<()> {
    let timeout = Duration::from_secs(8);
    let started = Instant::now();
    while started.elapsed() < timeout {
        match session::load_record(session_id) {
            Ok(record)
                if session::is_record_live_fresh(&record) && session::pid_is_live(record.pid) =>
            {
                std::thread::sleep(Duration::from_millis(150));
            }
            _ => return Ok(()),
        }
    }
    anyhow::bail!("session `{session_id}` is still live after {timeout:?}")
}

fn idle_headless_cleanup_candidates(
    target: &Target,
    older_than_ms: u64,
) -> Result<Vec<SessionRecord>> {
    let now = session::now_ms();
    Ok(resolve_targets(target)?
        .into_iter()
        .filter(|record| {
            session::is_idle_headless_cleanup_eligible(record)
                && record.state == crate::state::State::Idle
                && !record.awaiting_answer
                && now.saturating_sub(record.last_state_change_ms) >= older_than_ms
        })
        .collect())
}

fn stop_idle_headless(
    target: &Target,
    older_than_ms: u64,
    actor: &crate::events::ActionActor,
    intent: &OrdinaryStopIntent,
) -> Result<Vec<String>> {
    let targets = idle_headless_cleanup_candidates(target, older_than_ms)?;
    // --yes confirms the reaping, not the orphaning: an idle lead's open
    // tasks and children get the same guard as a named stop.
    let transfer = enforce_ordinary_stop(&targets, Cascade::Descendants, actor, intent, false)?;
    if let Some(summary) = transfer {
        print_transfer_summary(&summary);
    }
    let reason = format!("idle headless cleanup older than {older_than_ms}ms");
    Ok(stop_records(&targets, Cascade::Descendants, actor, Some(&reason))?.stopped)
}

fn hangup_session_leader(session_id: &str, pid: u32, proven_wrapper: Option<u32>) -> Result<()> {
    if pid == 0 {
        anyhow::bail!("process id must be non-zero");
    }
    i32::try_from(pid).context("session pid exceeds platform pid_t")?;
    if crate::pty::shutdown_live_session_leader(session_id, pid, proven_wrapper) {
        return Ok(());
    }
    // the recorded leader can exit before its wrapper finishes teardown. stop
    // the remaining processes by their live session identity instead of
    // treating the stale numeric pid as the whole session.
    if crate::pty::shutdown_session_processes(session_id)
        && crate::process_env::session_owned_pids(session_id).is_empty()
    {
        return Ok(());
    }
    if session::load_record(session_id).is_ok_and(|record| !session::is_record_live_fresh(&record))
    {
        return Ok(());
    }
    // the agent is gone but its wrapper never finalized, so the lingering
    // control socket keeps reporting the session live and there is no owned
    // process left to signal (closed lid, wedged `child.wait()`). Hang up the
    // wrapper itself, which is the same teardown a closed terminal performs.
    // Waiting for the daemon's orphan reaper instead leaves a stop the user
    // asked for looking like it failed.
    if let Some(wrapper) = proven_wrapper
        && !session::pid_is_live(pid)
    {
        terminate_wrapper_for_stop(session_id, wrapper);
        return Ok(());
    }
    anyhow::bail!(
        "session {session_id} did not stop; pid {pid} is still live or belongs to another session"
    )
}

/// end the wrapper of a session whose leader is already dead. the wrapper
/// traps SIGTERM for graceful teardown, so an unbounded wait here waits on
/// the same simctl/process scans `stop` no longer runs inline: an
/// interrupt-then-stop on stowe-64 measured 3.4s in this leg. TERM first so
/// a nearly-finished teardown still completes itself; after a short grace,
/// hand resource cleanup to the detached entrypoint (idempotent, same log)
/// and SIGKILL, so `stop` returns promptly even when the wrapper is wedged
/// mid-scan. record finalize converges through the daemon's orphan reaper.
fn terminate_wrapper_for_stop(session_id: &str, wrapper: u32) {
    let Ok(target) = i32::try_from(wrapper) else {
        return;
    };
    if !crate::process_env::process_is_session_wrapper(wrapper) {
        return;
    }
    unsafe {
        libc::kill(target, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while session::pid_is_live(wrapper) {
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if session::pid_is_live(wrapper) && crate::process_env::process_is_session_wrapper(wrapper) {
        // still up: its teardown is stuck in a slow scan or wedged. end it
        // first so the detached scan below never overlaps a live teardown,
        // then hand resource cleanup over. record finalize converges through
        // the daemon's orphan reaper.
        unsafe {
            libc::kill(target, libc::SIGKILL);
        }
        if let Ok(record) = session::load_record(session_id) {
            let _ = cleanup_stale_session(&record);
        }
    }
}

pub fn run_interrupt(request: InterruptRequest) -> Result<i32> {
    ensure_machine_target(&request.target, request.machine.as_deref())?;
    let actor = crate::authorization::local_actor(session::now_ms())
        .map(crate::events::ActionActor::from)
        .unwrap_or_else(|_| crate::events::ActionActor::current_or_local());
    // a resolved local target owns the injection, including delivery failures.
    // retrying those through the daemon would inject the key a second time.
    let hit = match resolve_targets(&request.target) {
        Ok(targets) => interrupt_records(
            &request.target,
            &targets,
            &actor,
            crate::events::ActionCause::ORIGIN_CLI_INTERRUPT,
        )?,
        Err(local_err) => match remote_session_id(&request.target) {
            Some(id) => {
                crate::commands::federated::session_lookup_context(
                    remote_post(
                        &id,
                        request.machine.as_deref(),
                        "interrupt",
                        serde_json::json!({}),
                    ),
                    &id,
                    Some(&local_err),
                )?;
                vec![id]
            }
            None => return Err(local_err),
        },
    };
    if hit.is_empty() {
        println!("no live agents to interrupt");
    } else {
        for id in &hit {
            println!("interrupted {id}");
        }
        println!("interrupted {} agent(s)", hit.len());
    }
    Ok(0)
}

pub fn run_continue(request: ContinueRequest) -> Result<i32> {
    ensure_machine_target(&request.target, request.machine.as_deref())?;
    // a resolved local target owns the submission, including partial failures.
    // retrying those through the daemon could submit the body a second time.
    let outcome = match resolve_targets(&request.target) {
        Ok(targets) => resume_records(&request.target, &targets, request.text.as_deref())?,
        Err(local_err) => match remote_session_id(&request.target) {
            Some(id) => {
                // the daemon's reply carries the owner's own receipt; only a
                // confirmed submission reads back as continued. a missing or
                // unknown receipt errors here instead of falling back to a
                // success, and nothing resubmits: the owner's text is already
                // exactly where the owner put it.
                let reply: serde_json::Value = crate::commands::federated::session_lookup_context(
                    remote_post(
                        &id,
                        request.machine.as_deref(),
                        "continue",
                        serde_json::json!({ "text": request.text }),
                    ),
                    &id,
                    Some(&local_err),
                )?;
                match parse_continue_receipt(&id, reply)? {
                    ContinueReceipt::Continued => ResumeOutcome {
                        continued: vec![id],
                        queued: Vec::new(),
                    },
                    ContinueReceipt::Queued { reason } => ResumeOutcome {
                        continued: Vec::new(),
                        queued: vec![(id, reason)],
                    },
                }
            }
            None => return Err(local_err),
        },
    };
    // only confirmed submissions read back as continued. text that parked in
    // a busy composer started no turn, so it reports as queued, never as a
    // resume; accepted input is not successful completion.
    if outcome.continued.is_empty() && outcome.queued.is_empty() {
        println!("no live agents to continue");
    } else {
        for id in &outcome.continued {
            println!("continued {id}");
        }
        for (id, reason) in &outcome.queued {
            println!("queued {id} in its composer: {reason}");
        }
        if !outcome.continued.is_empty() {
            println!("continued {} agent(s)", outcome.continued.len());
        }
        if !outcome.queued.is_empty() {
            println!(
                "queued {} agent(s); no new turn started",
                outcome.queued.len()
            );
        }
    }
    Ok(0)
}

/// Explicit intent for an ordinary stop: how the caller answers the
/// orphaning guard ([`enforce_ordinary_stop`]). Internal stops (failed-spawn
/// cleanup, workflow reaping, the daemon reaper, shutdown) never pass through
/// the guard, so they never need one.
#[derive(Debug, Clone, Default)]
pub struct OrdinaryStopIntent {
    /// Move the stopped sessions' open tasks and live children to this live
    /// session before stopping.
    pub successor: Option<String>,
    /// Stop anyway, abandoning open tasks and live children on purpose.
    pub orphan_ok: bool,
}

pub(crate) type SuccessorAuthority<'a> = dyn Fn(&crate::git_operations::ManagedWorktree, &str, &str) -> Result<crate::authorization::Actor>
    + 'a;

/// What an ordinary stop would silently abandon: open (claimed or
/// assigned, non-terminal) tasks and live sessions the cascade would end.
#[derive(Debug, Default)]
pub(crate) struct StopBlockers {
    /// (owning session, task id), sorted by task id.
    pub tasks: Vec<(String, String)>,
    /// live sessions the cascade would end, sorted.
    pub children: Vec<String>,
}

impl StopBlockers {
    fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.children.is_empty()
    }
}

/// Enumerate what stopping `targets` would abandon. With a descendants
/// cascade the owners include live descendants (the cascade ends them,
/// orphaning their tasks too); a preserve-children stop keeps its subtree
/// alive, so only the targets' own tasks count. Reads the same live listing
/// the cascade itself acts on, so the guard and the kill agree on the set.
pub(crate) fn stop_blockers(targets: &[SessionRecord], cascade: Cascade) -> Result<StopBlockers> {
    stop_blockers_inner(targets, cascade, None)
}

/// [`stop_blockers`], skipping subtrees a successor already adopted: the
/// fleet snapshot can lag the coordinator's move acks, so adopted children
/// still reading under the stopped tree must not refuse the stop they were
/// moved to allow. Anything else still under the tree refuses honestly.
fn stop_blockers_inner(
    targets: &[SessionRecord],
    cascade: Cascade,
    moved: Option<&HashSet<String>>,
) -> Result<StopBlockers> {
    let mut blockers = StopBlockers::default();
    let mut holders: Vec<SessionRecord> = targets.to_vec();
    if cascade == Cascade::Descendants {
        let all = session::list_records(ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        })?;
        let mut seen = HashSet::new();
        for target in targets {
            for child in descendants_of(&target.id, &all) {
                if seen.insert(child.id.clone()) {
                    blockers.children.push(child.id.clone());
                    holders.push(child);
                }
            }
        }
        // descendants on other machines are invisible to the local listing
        // but the cross-machine cascade ends them right after the roots
        // stop, so a root with only remote children must refuse here,
        // before anything stops, instead of orphaning them when the owning
        // daemon's guard refuses. unknown fleet evidence is not an empty
        // child set: the read must succeed before anything stops. the fleet
        // pass only adds ids: local rows dedupe against what the pass above
        // already counted, and a remote descendant's own tasks stay its
        // owner's guard to refuse on at cascade time, since the child
        // blocker already forces intent here. an empty target set reads
        // nothing: stopping nothing stays a no-op when the fleet is down.
        if !targets.is_empty() {
            let fleet = fleet_session_records()
                .context("list the fleet to find children the stop would orphan")?;
            for target in targets {
                for child in descendants_of(&target.id, &fleet) {
                    if matches!(child.state, crate::state::State::Exited) {
                        continue;
                    }
                    if let Some(moved) = moved
                        && moved_subtree_root(&child.id, &fleet, moved)
                    {
                        continue;
                    }
                    if seen.insert(child.id.clone()) {
                        blockers.children.push(child.id.clone());
                    }
                }
            }
        }
    }
    let mut seen_tasks = HashSet::new();
    for holder in &holders {
        let owned = crate::tasks::active_ownership_for_stop(
            crate::session::relaunch_cwd(holder),
            &holder.id,
        )?;
        for (_, record) in owned {
            if seen_tasks.insert(record.id.clone()) {
                blockers.tasks.push((holder.id.clone(), record.id));
            }
        }
    }
    blockers.tasks.sort_by(|a, b| a.1.cmp(&b.1));
    blockers.children.sort();
    Ok(blockers)
}

/// Join ids for a refusal, bounding the list so a lead with a hundred tasks
/// does not paste a hundred ids.
fn join_ids(ids: &[String], max: usize) -> String {
    if ids.len() <= max {
        ids.join(", ")
    } else {
        format!("{}, and {} more", ids[..max].join(", "), ids.len() - max)
    }
}

#[derive(Debug)]
pub(crate) struct StopRefusal(String);

impl std::fmt::Display for StopRefusal {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for StopRefusal {}

fn orphaning_refusal(
    targets: &[SessionRecord],
    blockers: &StopBlockers,
    federated: bool,
) -> StopRefusal {
    let target_ids: Vec<String> = targets.iter().map(|target| target.id.clone()).collect();
    let mut parts = Vec::new();
    if !blockers.tasks.is_empty() {
        let ids: Vec<String> = blockers
            .tasks
            .iter()
            .map(|(_, task)| task.clone())
            .collect();
        parts.push(format!(
            "{} open task{} [{}]",
            blockers.tasks.len(),
            if blockers.tasks.len() == 1 { "" } else { "s" },
            join_ids(&ids, 5)
        ));
    }
    if !blockers.children.is_empty() {
        parts.push(format!(
            "{} live child{} [{}]",
            blockers.children.len(),
            if blockers.children.len() == 1 {
                ""
            } else {
                "ren"
            },
            join_ids(&blockers.children, 5)
        ));
    }
    let head = if federated {
        "refusing federated stop of"
    } else {
        "refusing to stop"
    };
    StopRefusal(format!(
        "{head} {}: stopping would orphan {}. Pass --successor <session> to move its tasks and children to a live successor first, or --orphan-ok to stop it anyway. To move a lead to another model or account without a gap, use `tm session respawn --runner/--account` instead of stopping it.",
        join_ids(&target_ids, 5),
        parts.join(" and ")
    ))
}

/// What a `--successor` stop moved before stopping.
#[derive(Debug, Default)]
pub(crate) struct SuccessorTransfer {
    pub successor: String,
    pub tasks_moved: Vec<String>,
    pub children_moved: Vec<String>,
    custody: crate::worktree_lifecycle::SuccessorCustody,
}

impl SuccessorTransfer {
    pub(crate) fn revalidate(&self, targets: &[SessionRecord]) -> Result<()> {
        resolve_successor(targets, &self.successor)?;
        self.custody.revalidate(targets, &self.successor)
    }
}

/// Refuse an ordinary stop that would silently abandon live work, unless the
/// caller names a successor to inherit it or explicitly accepts the loss.
///
/// A person at a terminal or on the app stops deliberately and is never
/// refused; the guard targets agent-issued ordinary stops, the shape that
/// orphaned five lane leads' tasks and lanes (t-mvf65550-fnq0). Internal
/// stops never reach this function, so failed-spawn cleanup, workflow
/// reaping and shutdown paths are untouched. The child check spans the
/// fleet, so a root with only remote children refuses before anything
/// stops instead of orphaning them when the owning daemon refuses. An
/// unreadable fleet errors the same way: unknown inventory is not an
/// empty child set, so nothing stops until the read succeeds.
/// Refusal changes nothing and records nothing: the stop's receipts keep
/// their exact provenance when it does proceed.
pub(crate) fn enforce_ordinary_stop(
    targets: &[SessionRecord],
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    intent: &OrdinaryStopIntent,
    federated: bool,
) -> Result<Option<SuccessorTransfer>> {
    enforce_stop_with_authority(targets, cascade, actor, intent, federated, None)
}

fn enforce_stop_with_authority(
    targets: &[SessionRecord],
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    intent: &OrdinaryStopIntent,
    federated: bool,
    authority: Option<&SuccessorAuthority<'_>>,
) -> Result<Option<SuccessorTransfer>> {
    if actor.speaks_for_a_person() && intent.successor.is_none() {
        return Ok(None);
    }
    if intent.orphan_ok {
        for target in targets {
            eprintln!(
                "stopping {} with --orphan-ok: its open tasks and live children, if any, will be orphaned",
                target.id
            );
        }
        return Ok(None);
    }
    let blockers = stop_blockers(targets, cascade)?;
    if blockers.is_empty() && intent.successor.is_none() {
        return Ok(None);
    }
    let Some(successor) = intent.successor.as_deref() else {
        return Err(orphaning_refusal(targets, &blockers, federated).into());
    };
    let transfer = transfer_to_successor_with_authority(targets, successor, None, authority, true)?;
    // a task owned or a child spawned between the transfer and the stop
    // below must not slip through silently: re-enumerate and refuse on
    // anything new. the transferred work stays owned; retrying converges.
    // adopted subtrees are excluded because the fleet snapshot can lag
    // their coordinator-confirmed moves; anything still under the tree
    // that was not moved refuses, so a --successor stop never reports
    // complete while remote children remain under the old parent.
    let moved: HashSet<String> = transfer.children_moved.iter().cloned().collect();
    let fresh = stop_blockers_inner(targets, cascade, Some(&moved))?;
    if !fresh.is_empty() {
        let refusal = orphaning_refusal(targets, &fresh, federated);
        return Err(StopRefusal(format!(
            "{refusal}\nNew tasks or children appeared during transfer to {}. Retry to move them too.",
            transfer.successor
        )).into());
    }
    // custody is checked before any transfers and again after their awaits.
    // a changed or newly acquired tree refuses while the original is alive.
    transfer.revalidate(targets)?;
    Ok(Some(transfer))
}

/// Roll back claim transfers newest-first. Returns the failures so the
/// caller can report them alongside the error that triggered the rollback.
fn rollback_transfers(transfers: &[crate::tasks::ClaimTransfer]) -> Vec<String> {
    let mut failed = Vec::new();
    for transfer in transfers.iter().rev() {
        if let Err(error) = crate::tasks::rollback_claim_transfer(transfer) {
            failed.push(format!("{error:#}"));
        }
    }
    failed
}

/// Roll back assignment transfers newest-first, preserving the exact claim
/// suffix above when only claims moved.
fn rollback_assignee_transfers(transfers: &[crate::tasks::AssigneeTransfer]) -> Vec<String> {
    let mut failed = Vec::new();
    for transfer in transfers.iter().rev() {
        if let Err(error) = crate::tasks::rollback_assignee_transfer(transfer) {
            failed.push(format!("{error:#}"));
        }
    }
    failed
}

/// Roll back both transfer kinds and render the failure suffix. Claims and
/// assignments touch disjoint fields, so separate newest-first passes are
/// safe; concurrent edits stay with their writer either way.
pub(crate) fn rollback_task_transfers(
    claims: &[crate::tasks::ClaimTransfer],
    assignees: &[crate::tasks::AssigneeTransfer],
) -> String {
    let failed_claims = rollback_transfers(claims);
    let failed_assignees = rollback_assignee_transfers(assignees);
    let mut suffix = String::new();
    if !failed_claims.is_empty() {
        suffix.push_str(&format!(
            "; claim rollback also failed: {}",
            failed_claims.join("; ")
        ));
    }
    if !failed_assignees.is_empty() {
        suffix.push_str(&format!(
            "; assignment rollback also failed: {}",
            failed_assignees.join("; ")
        ));
    }
    suffix
}

/// Move every target's open tasks, then its live children, under `successor`.
/// Claims move first so a later child-move failure can roll all of them back
/// and leave nothing half-succeeded; children move through the same
/// coordinator-validated adoption a respawn uses. Any failure stops nothing.
/// An assigned-but-unclaimed task moves as an assignment only, never as a
/// silent claim; a task both claimed and assigned moves both in one task write.
pub(crate) fn transfer_to_successor(
    targets: &[SessionRecord],
    successor: &str,
    succession: Option<&str>,
) -> Result<SuccessorTransfer> {
    transfer_to_successor_with_authority(targets, successor, succession, None, false)
}

fn transfer_to_successor_with_authority(
    targets: &[SessionRecord],
    successor: &str,
    succession: Option<&str>,
    authority: Option<&SuccessorAuthority<'_>>,
    stopping: bool,
) -> Result<SuccessorTransfer> {
    let mut laps = crate::commands::spawn::Laps::new(
        "successor transfer",
        targets.first().map(|target| target.id.as_str()),
    );
    let (successor, remote_machine) = resolve_successor(targets, successor)?;
    laps.lap("resolve_successor");
    if let (Some(machine), Some(authority)) = (remote_machine, authority) {
        crate::worktree_lifecycle::adopt_trees_for_remote_successor(
            targets,
            &successor,
            machine.as_str(),
            authority,
        )?;
    }
    let custody = if stopping {
        crate::worktree_lifecycle::SuccessorCustody::verify_for_stop(targets, &successor)?
    } else {
        crate::worktree_lifecycle::SuccessorCustody::verify(targets, &successor)?
    };
    laps.lap("custody_verify");
    let mut claim_transfers: Vec<crate::tasks::ClaimTransfer> = Vec::new();
    let mut assignee_transfers: Vec<crate::tasks::AssigneeTransfer> = Vec::new();
    let mut tasks_moved = Vec::new();
    for target in targets {
        let mut task_laps = crate::commands::spawn::Laps::new("successor tasks", Some(&target.id));
        let owned = crate::tasks::active_ownership_for_session(
            crate::session::relaunch_cwd(target),
            &target.id,
        )?;
        task_laps.lap("census");
        for (dir, record) in &owned {
            match crate::tasks::transfer_ownership(
                dir,
                record,
                &target.id,
                &successor,
                succession,
                &mut claim_transfers,
                &mut assignee_transfers,
            ) {
                Ok(true) => tasks_moved.push(record.id.clone()),
                Ok(false) => {}
                Err(error) => {
                    let suffix = rollback_task_transfers(&claim_transfers, &assignee_transfers);
                    anyhow::bail!(
                        "move open tasks of {} to successor `{successor}`: {error:#}{suffix} (nothing was stopped)",
                        target.id,
                    );
                }
            }
        }
        task_laps.lap("transfer");
    }
    laps.lap("tasks");
    let mut children_moved = Vec::new();
    for target in targets {
        match crate::commands::respawn::adopt_children(&target.id, &successor) {
            Ok(mut moved) => children_moved.append(&mut moved),
            Err(error) => {
                let suffix = rollback_task_transfers(&claim_transfers, &assignee_transfers);
                anyhow::bail!(
                    "move live children of {} to successor `{successor}`: {error:#}{suffix} (nothing was stopped)",
                    target.id,
                );
            }
        }
    }
    laps.lap("children");
    tasks_moved.sort();
    children_moved.sort();
    // the successor learns now what it inherited, not from `tm finish` refusing at the end.
    if !tasks_moved.is_empty() || !children_moved.is_empty() {
        let from = targets
            .iter()
            .map(|target| target.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let mut line = format!("[team-machine] you are the successor of {from}.");
        if !tasks_moved.is_empty() {
            line.push_str(&format!(
                " {} open task(s) are now yours: {}. Read them with `tm task show <id>`.",
                tasks_moved.len(),
                tasks_moved.join(", ")
            ));
        }
        if !children_moved.is_empty() {
            line.push_str(&format!(
                " Child sessions now under you: {}.",
                children_moved.join(", ")
            ));
        }
        let key = format!("successor:{from}:{successor}");
        if let Err(error) =
            crate::commands::handoff::resolve_recipient(&successor).and_then(|recipient| {
                crate::commands::handoff::deliver_handoff_mail(
                    &recipient,
                    "team-machine",
                    &line,
                    Some(&key),
                )
            })
        {
            tracing::warn!(%successor, "successor not told what it inherited: {error:#}");
        }
    }
    Ok(SuccessorTransfer {
        successor,
        tasks_moved,
        children_moved,
        custody,
    })
}

/// The canonical id of a successor that may inherit a stop's orphaned work:
/// a live session that is neither the target nor under it (either would die
/// in the cascade it inherits). Local records decide locally; anything else
/// must show up live in the fleet. Anything unresolvable refuses: a stop
/// never fabricates a successor.
fn resolve_successor(
    targets: &[SessionRecord],
    successor: &str,
) -> Result<(String, Option<String>)> {
    let resolved = session::resolve_id(successor).unwrap_or_else(|_| successor.to_string());
    if targets.iter().any(|target| target.id == resolved) {
        anyhow::bail!(
            "successor `{successor}` is the session being stopped; name a different live session to inherit its tasks and children (nothing was stopped)"
        );
    }
    let all = session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default();
    let descendant_ids: HashSet<String> = targets
        .iter()
        .flat_map(|target| descendants_of(&target.id, &all))
        .map(|record| record.id)
        .collect();
    if descendant_ids.contains(&resolved) {
        anyhow::bail!(
            "successor `{successor}` is a child of the stopped session and would die in its cascade; name a live session outside the stopped tree (nothing was stopped)"
        );
    }
    if let Ok(record) = session::load_record(&resolved) {
        if !session::is_record_live_fresh(&record) {
            anyhow::bail!(
                "successor `{successor}` is not live; name a live session to inherit the work (nothing was stopped)"
            );
        }
        return Ok((record.id, None));
    }
    // no local record: a live session on another machine shows in the fleet.
    let rows: Vec<serde_json::Value> = match fleet_session_rows() {
        Ok(rows) => rows,
        Err(error) => anyhow::bail!(
            "successor `{successor}` is not a local session and the fleet is unreachable ({error:#}); name a live local session (nothing was stopped)"
        ),
    };
    let Some(row) = rows
        .iter()
        .find(|row| row["id"].as_str() == Some(resolved.as_str()))
        .or_else(|| {
            let mut matches = rows
                .iter()
                .filter(|row| row["slug"].as_str() == Some(successor));
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        })
    else {
        anyhow::bail!(
            "successor `{successor}` is not a live session locally or in the fleet; name one (nothing was stopped)"
        );
    };
    let resolved = row["id"]
        .as_str()
        .context("fleet successor has no session id")?;
    if targets.iter().any(|target| target.id == resolved) {
        anyhow::bail!("successor `{successor}` is the session being stopped (nothing was stopped)");
    }
    if row["state"].as_str() == Some("exited") {
        anyhow::bail!(
            "successor `{successor}` has exited; name a live session to inherit the work (nothing was stopped)"
        );
    }
    // a fleet successor outside the local tree can still sit under the target
    // on another machine: walk its parent chain in the fleet rows.
    let parent_of: HashMap<&str, &str> = rows
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row["parent_id"].as_str()?)))
        .collect();
    let mut cursor = resolved;
    for _ in 0..1024 {
        let Some(parent) = parent_of.get(cursor) else {
            break;
        };
        if targets.iter().any(|target| target.id == *parent) {
            anyhow::bail!(
                "successor `{successor}` is a child of the stopped session and would die in its cascade; name a live session outside the stopped tree (nothing was stopped)"
            );
        }
        cursor = parent;
    }
    let machine = row["machine_id"]
        .as_str()
        .context("fleet successor has no owner machine")?;
    Ok((resolved.to_string(), Some(machine.to_string())))
}

/// Every non-exited session row in the fleet, for successor validation. Reads
/// the same listing a respawn reads for its own child adoption.
fn fleet_session_rows() -> Result<Vec<serde_json::Value>> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    client
        .get_json("/api/sessions?all=true&ended=false")
        .context("list the fleet to validate the successor")
}

fn print_transfer_summary(summary: &SuccessorTransfer) {
    let mut parts = Vec::new();
    if !summary.tasks_moved.is_empty() {
        parts.push(format!(
            "{} task{} [{}]",
            summary.tasks_moved.len(),
            if summary.tasks_moved.len() == 1 {
                ""
            } else {
                "s"
            },
            join_ids(&summary.tasks_moved, 5)
        ));
    }
    if !summary.children_moved.is_empty() {
        parts.push(format!(
            "{} child session{} [{}]",
            summary.children_moved.len(),
            if summary.children_moved.len() == 1 {
                ""
            } else {
                "s"
            },
            join_ids(&summary.children_moved, 5)
        ));
    }
    if !parts.is_empty() {
        println!(
            "moved {} to successor {}",
            parts.join(" and "),
            summary.successor
        );
    }
}

/// Ordinary stop of a target set: authorize (unchanged), refuse orphaning
/// stops without explicit intent, transfer to a named successor, then stop
/// exactly as before. Internal callers keep using [`stop_target_with_actor`]
/// directly and never see the guard.
pub(crate) fn stop_target_ordinary(
    target: &Target,
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
    intent: &OrdinaryStopIntent,
) -> Result<(StopOutcome, Option<SuccessorTransfer>)> {
    if let Target::Session(id) = target
        && resolve_run_target(id)
    {
        let workers = workers_for_workflow_run(id).unwrap_or_default();
        authorize_targets(crate::authorization::Action::SessionStop, &workers)?;
        let transfer = enforce_ordinary_stop(&workers, cascade, actor, intent, false)?;
        let outcome = stop_run_records(id, &workers, cascade, actor, reason)?;
        return Ok((outcome, transfer));
    }
    let targets = resolve_targets(target)?;
    authorize_targets(crate::authorization::Action::SessionStop, &targets)?;
    let transfer = enforce_ordinary_stop(&targets, cascade, actor, intent, false)?;
    let outcome = stop_records(&targets, cascade, actor, reason)?;
    Ok((outcome, transfer))
}

/// Ordinary stop of one session id (daemon endpoint + federated lifecycle):
/// the same guard as [`stop_target_ordinary`] over the single-session
/// resolve [`stop_with_actor`] uses, including its workflow-run branch and
/// its trust in the caller for authorization. `federated` selects the
/// refusal wording for a lifecycle stop.
pub(crate) fn stop_session_ordinary(
    session_id: &str,
    cascade: Cascade,
    actor: &crate::events::ActionActor,
    reason: Option<&str>,
    intent: &OrdinaryStopIntent,
    federated: bool,
    authority: Option<&SuccessorAuthority<'_>>,
) -> Result<Option<SuccessorTransfer>> {
    if resolve_run_target(session_id) {
        let workers = workers_for_workflow_run(session_id).unwrap_or_default();
        let transfer =
            enforce_stop_with_authority(&workers, cascade, actor, intent, federated, authority)?;
        stop_run_records(session_id, &workers, cascade, actor, reason)?;
        return Ok(transfer);
    }
    let targets = resolve_targets(&Target::Session(session_id.to_string()))?;
    if targets.is_empty() {
        anyhow::bail!("session {session_id} not found");
    }
    let transfer =
        enforce_stop_with_authority(&targets, cascade, actor, intent, federated, authority)?;
    stop_records(&targets, cascade, actor, reason)?;
    Ok(transfer)
}

pub fn run_stop(request: StopRequest) -> Result<i32> {
    let mut request = request;
    if let Target::Session(id) = &request.target
        && crate::launch_receipt::is_launch_token(id)
    {
        match crate::commands::status::cancel_launch_token(id)? {
            crate::commands::status::TokenCancel::Session(session_id) => {
                request.target = Target::Session(session_id);
            }
            crate::commands::status::TokenCancel::Fenced => return Ok(0),
        }
    }
    ensure_machine_target(&request.target, request.machine.as_deref())?;
    let actor = crate::authorization::local_actor(session::now_ms())
        .map(crate::events::ActionActor::from)
        .unwrap_or_else(|_| crate::events::ActionActor::current_or_local());
    let intent = OrdinaryStopIntent {
        successor: request.successor.clone(),
        orphan_ok: request.orphan_ok,
    };
    if request.idle_headless {
        let older_than = request.older_than.as_deref().unwrap_or("2h");
        let older_than_ms = crate::timeutil::parse_duration_ms(older_than)?;
        if request.yes {
            let hit = stop_idle_headless(&request.target, older_than_ms, &actor, &intent)?;
            if hit.is_empty() {
                println!("no idle headless agents older than {older_than} to stop");
            } else {
                for id in &hit {
                    println!("stopped {id}");
                }
                println!("stopped {} idle headless agent(s)", hit.len());
            }
            return Ok(0);
        }

        let candidates = idle_headless_cleanup_candidates(&request.target, older_than_ms)?;
        if candidates.is_empty() {
            println!("no idle headless agents older than {older_than}");
        } else {
            println!("idle headless agents older than {older_than}:");
            for record in &candidates {
                let age = crate::commands::format_age(
                    session::now_ms().saturating_sub(record.last_state_change_ms),
                );
                let title = record.title.as_deref().unwrap_or("untitled");
                println!("{}  idle_for={}  {}", record.id, age, title);
            }
            println!("dry run: rerun with --yes to stop these agents");
        }
        return Ok(0);
    }

    let cascade = if request.preserve_children {
        Cascade::PreserveChildren
    } else {
        Cascade::Descendants
    };
    // a named successor adopts the subtree on the owner; its old fleet
    // projection must never trigger another stop. otherwise snapshot before
    // stopping so the roots still appear with their machines.
    let fleet = (cascade == Cascade::Descendants
        && (intent.successor.is_none() || intent.orphan_ok))
        .then(fleet_session_records);
    let reason = request
        .reason
        .as_deref()
        .or(Some(crate::events::ActionCause::ORIGIN_CLI_STOP));
    let remote_successor = !intent.orphan_ok
        && intent.successor.as_deref().is_some_and(|successor| {
            session::resolve_id(successor)
                .and_then(|id| session::load_record(&id))
                .is_err()
        });
    // the daemon can verify the remote successor's worktree authority.
    let resolve_stop_on_owner = remote_successor
        && matches!(&request.target, Target::Session(id) if !resolve_run_target(id)
            && (!request.preserve_children || session::resolve_id(id)
                .and_then(|id| session::load_record(&id))
                .is_ok()));
    let local = if resolve_stop_on_owner {
        Err(anyhow::anyhow!("successor must be verified by the daemon"))
    } else {
        stop_target_ordinary(&request.target, cascade, &actor, reason, &intent)
    };
    let (outcome, transfer) = match local {
        Ok((outcome, transfer)) => (outcome, transfer),
        // a peer preserving children uses a different action without successor intent.
        Err(local_err) if request.preserve_children && !resolve_stop_on_owner => {
            return Err(local_err);
        }
        Err(local_err) => match remote_session_id(&request.target) {
            Some(id) if resolve_stop_on_owner || session::load_record(&id).is_err() => {
                let client = crate::commands::federated::DaemonClient::load_for_session(&id)?;
                let mut path = stop_path_with_intent(&id, &intent, reason);
                if request.preserve_children {
                    path.push_str("&preserve_children=true");
                }
                crate::commands::federated::ensure_session_machine_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                )?;
                // a missed acknowledgement or lost link means the owner may
                // have stopped the session: ask the owner's record once, with
                // a short bound, and report what it says. never replay the stop.
                let mut already_stopped = Vec::new();
                if let Err(error) = client.post_empty(&path) {
                    if !crate::commands::federated::is_retryable_stop_transport_error(&error) {
                        return Err(crate::commands::federated::stop_request_error(
                            error, &id, &local_err,
                        ));
                    }
                    match unacknowledged_stop_state(&client, &id) {
                        UnacknowledgedStop::Exited => already_stopped.push(id.clone()),
                        other => {
                            return Err(error.context(format!(
                                "stop of `{id}` is unconfirmed: {other} (local lookup failed: {local_err:#}); rerun `tm stop {id}`, which is safe to repeat"
                            )));
                        }
                    }
                }
                (
                    StopOutcome {
                        stopped: if already_stopped.is_empty() {
                            vec![id]
                        } else {
                            Vec::new()
                        },
                        stopped_runs: Vec::new(),
                        preserved: Vec::new(),
                        already_stopped,
                        cancelled_waits: Vec::new(),
                    },
                    None,
                )
            }
            _ => return Err(local_err),
        },
    };
    if let Some(summary) = transfer {
        print_transfer_summary(&summary);
    }
    let mut hit = outcome.stopped;
    let mut remote_failed = Vec::new();
    if let Some(fleet) = fleet {
        let roots: Vec<String> = hit
            .iter()
            .chain(outcome.already_stopped.iter())
            .cloned()
            .collect();
        match fleet {
            Ok(fleet) => {
                let this_machine = crate::machine::this_machine_id();
                for id in cross_machine_subtree_roots(&roots, &fleet, this_machine.as_deref()) {
                    if hit.contains(&id) {
                        continue;
                    }
                    // the owning daemon cascades its own part of the tree.
                    // intent travels with the request so the owner's guard
                    // sees the same --successor/--orphan-ok the caller passed.
                    let stopped = crate::commands::federated::DaemonClient::load_for_session(&id)
                        .and_then(|client| {
                            client.post_empty(&stop_path_with_intent(
                                &id,
                                &intent,
                                request.reason.as_deref(),
                            ))
                        });
                    match stopped {
                        Ok(()) => hit.push(id),
                        Err(error)
                            if crate::commands::federated::is_retryable_stop_transport_error(
                                &error,
                            ) =>
                        {
                            // the owner did not acknowledge; its record says whether
                            // the stop ran.
                            let state =
                                crate::commands::federated::DaemonClient::load_for_session(&id)
                                    .map(|client| unacknowledged_stop_state(&client, &id));
                            match state {
                                Ok(UnacknowledgedStop::Exited) => hit.push(id),
                                Ok(other) => remote_failed
                                    .push(format!("{id} (unconfirmed: {other}; {error:#})")),
                                Err(_) => remote_failed.push(format!(
                                    "{id} (unconfirmed: owner record unreadable; {error:#})"
                                )),
                            }
                        }
                        Err(error) => remote_failed.push(format!("{id} ({error:#})")),
                    }
                }
            }
            Err(error) => remote_failed.push(format!(
                "descendants on other machines (fleet unreadable: {error:#})"
            )),
        }
    }
    for run_id in &outcome.stopped_runs {
        println!("stopped workflow run {run_id} (canceled; it will spawn nothing more)");
    }
    for id in &outcome.already_stopped {
        println!("session {id} is already stopped (resumable with tm session resume {id})");
    }
    for id in &outcome.preserved {
        println!("preserved {id} (now a root session)");
    }
    for job_id in &outcome.cancelled_waits {
        println!("cancelled wait job {job_id}");
    }
    if hit.is_empty() {
        if outcome.already_stopped.is_empty() {
            println!("no live agents to stop");
        }
    } else {
        for id in &hit {
            println!("stopped {id}");
        }
        println!("stopped {} agent(s)", hit.len());
        let hints = resume_hints(&hit);
        if !hints.is_empty() {
            println!(
                "\nbring them back on their existing threads (keeps the conversation and the provider prompt cache):"
            );
            for hint in &hints {
                println!("  {hint}");
            }
        }
    }
    if !remote_failed.is_empty() {
        anyhow::bail!(
            "stopped {} agent(s), but failed to stop {}",
            hit.len(),
            remote_failed.join(", ")
        );
    }
    Ok(0)
}

/// What the owning daemon's record says after a stop request went
/// unacknowledged.
enum UnacknowledgedStop {
    /// the owner's record is exited: the stop (or the session itself) finished.
    Exited,
    /// the owner answered and the session is not exited, so cleanup has not
    /// been seen to run.
    Running(String),
    /// the owner could not be read either.
    Unreadable(String),
}

impl std::fmt::Display for UnacknowledgedStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exited => f.write_str("the owner's record reports it exited"),
            Self::Running(state) => write!(
                f,
                "the owner is reachable and its record still reports state `{state}`, so no cleanup is confirmed"
            ),
            Self::Unreadable(error) => write!(
                f,
                "the owner's record could not be read to tell whether it stopped ({error})"
            ),
        }
    }
}

const UNACKNOWLEDGED_STOP_READ: Duration = Duration::from_secs(8);

fn unacknowledged_stop_state(
    client: &crate::commands::federated::DaemonClient,
    id: &str,
) -> UnacknowledgedStop {
    let path = crate::commands::federated::session_path(id, "");
    match client.get_json_with_timeout::<serde_json::Value>(&path, UNACKNOWLEDGED_STOP_READ) {
        Ok(view) => classify_owner_record(&view),
        Err(error) => UnacknowledgedStop::Unreadable(format!("{error:#}")),
    }
}

fn classify_owner_record(view: &serde_json::Value) -> UnacknowledgedStop {
    match view.get("state").and_then(|state| state.as_str()) {
        Some("exited") => UnacknowledgedStop::Exited,
        Some(state) => UnacknowledgedStop::Running(state.to_string()),
        None => UnacknowledgedStop::Unreadable("record has no state".to_string()),
    }
}

/// Every non-exited session the fleet knows, with its owning machine.
fn fleet_session_records() -> Result<Vec<SessionRecord>> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let values: Vec<serde_json::Value> =
        client.get_json("/api/sessions?all=true&ended=false&kind=all")?;
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).map_err(Into::into))
        .collect()
}

/// The daemon stop path carrying the caller's explicit intent, so a remote
/// owner's guard sees the same `--successor`/`--orphan-ok` the caller passed
/// instead of refusing a stop the caller already approved. Without intent the
/// path is byte-identical to before.
fn stop_path_with_intent(id: &str, intent: &OrdinaryStopIntent, reason: Option<&str>) -> String {
    let path = crate::commands::federated::session_path(id, "stop");
    let mut query = Vec::new();
    if let Some(reason) = reason {
        query.push(format!(
            "reason={}",
            crate::url_encoding::encode(reason, false)
        ));
    }
    if intent.orphan_ok {
        query.push("orphan_ok=true".to_string());
    }
    if let Some(successor) = intent.successor.as_deref() {
        query.push(format!(
            "successor={}",
            crate::url_encoding::encode(successor, false)
        ));
    }
    if query.is_empty() {
        path
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

/// Whether a cross-machine cascade root sits in a subtree a successor already
/// adopted: the fleet snapshot predates the adoption, so adopted children
/// still read as descendants of the stopped tree. Their subtrees follow them
/// under the successor and must not be stopped.
fn moved_subtree_root(id: &str, fleet: &[SessionRecord], moved: &HashSet<String>) -> bool {
    if moved.is_empty() {
        return false;
    }
    let parent_of: HashMap<&str, &str> = fleet
        .iter()
        .filter_map(|record| Some((record.id.as_str(), record.parent_id.as_deref()?)))
        .collect();
    let mut cursor = id;
    for _ in 0..1024 {
        if moved.contains(cursor) {
            return true;
        }
        let Some(parent) = parent_of.get(cursor) else {
            return false;
        };
        cursor = parent;
    }
    false
}

/// The descendants of `roots` that top a part of the tree on another machine:
/// each runs on a different machine than its parent. Stopping one through its
/// owning daemon ends that machine's part, whose local cascade cannot reach
/// past it. A record with no machine is this machine's.
fn cross_machine_subtree_roots(
    roots: &[String],
    fleet: &[SessionRecord],
    this_machine: Option<&str>,
) -> Vec<String> {
    let machine_of = |id: &str| {
        fleet
            .iter()
            .find(|record| record.id == id)
            .map(|record| record.machine_id.as_deref().or(this_machine))
    };
    let mut out = Vec::new();
    for root in roots {
        if crate::session_move::is_moving_away(root) {
            continue;
        }
        for child in descendants_of(root, fleet) {
            if matches!(child.state, crate::state::State::Exited) || out.contains(&child.id) {
                continue;
            }
            let own = child.machine_id.as_deref().or(this_machine);
            let parent = child.parent_id.as_deref().and_then(machine_of).flatten();
            if own != parent {
                out.push(child.id);
            }
        }
    }
    out
}

pub fn run_detach(request: DetachRequest) -> Result<i32> {
    // a session on another machine detaches through the daemon, which routes
    // it to the owner the same way stop and move do. that route needs only
    // session.control, so nothing is read from the fleet first.
    let local = session::resolve_id(&request.session)
        .ok()
        .is_some_and(|id| session::load_record(&id).is_ok());
    if !local {
        let client = crate::commands::federated::DaemonClient::load_for_session(&request.session)?;
        let record: serde_json::Value = crate::commands::federated::session_lookup_context(
            client.post_json(
                &crate::commands::federated::session_path(&request.session, "detach"),
                &serde_json::json!({}),
            ),
            &request.session,
            None,
        )?;
        let id = record
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap_or(&request.session);
        println!("detached {id}; it is now a root session");
        return Ok(0);
    }
    let (id, previous) = detach(&request.session)?;
    match previous {
        Some(parent) => println!("detached {id} from {parent}; it is now a root session"),
        None => println!("{id} is already a root session"),
    }
    Ok(0)
}

pub fn run_organize(request: OrganizeRequest) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load()?;
    let result: OrganizeResult = client.post_json(
        &crate::commands::federated::session_path(&request.session, "organize"),
        &serde_json::json!({ "parent": request.parent }),
    )?;
    if request.json {
        println!(
            "{}",
            serde_json::to_string(&result).context("serialize move receipt")?
        );
        return Ok(0);
    }
    match result.previous_parent {
        Some(old_parent) if old_parent == result.parent => {
            println!(
                "{} is already parented to {}",
                result.session, result.parent
            );
        }
        Some(old_parent) => {
            println!(
                "reparented {} under {} (was parented to {old_parent})",
                result.session, result.parent
            );
        }
        None => {
            println!(
                "reparented {} under {} (was a root session)",
                result.session, result.parent
            );
        }
    }
    Ok(0)
}

fn remote_session_id(target: &Target) -> Option<String> {
    match target {
        Target::Session(id) => Some(session::resolve_id(id).unwrap_or_else(|_| id.clone())),
        Target::Scope(_) | Target::All => None,
    }
}

fn ensure_machine_target(target: &Target, machine: Option<&str>) -> Result<()> {
    let Some(machine) = machine else {
        return Ok(());
    };
    let Target::Session(id) = target else {
        anyhow::bail!("--machine only applies to an explicit session target");
    };
    let id = session::resolve_id(id).unwrap_or_else(|_| id.clone());
    if let Ok(record) = session::load_record(&id) {
        let view = serde_json::to_value(&record)?;
        crate::commands::federated::ensure_machine(&view, Some(machine))?;
    }
    Ok(())
}

fn remote_post(
    id: &str,
    machine: Option<&str>,
    suffix: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value> {
    let client = crate::commands::federated::DaemonClient::load_for_session(id)?;
    crate::commands::federated::ensure_session_machine_with_client(&client, id, machine)?;
    let path = crate::commands::federated::session_path(id, suffix);
    client.post_json(&path, &body)
}

#[cfg(test)]
mod tests {
    use super::hangup_session_leader;
    use crate::session::ScopeFilter;

    fn with_temp_home<T>(body: impl FnOnce(&std::path::Path) -> T) -> T {
        let mut env = crate::test_env::EnvGuard::new();
        let home = env.set_isolated_home();
        env.remove_var("TM_LAUNCH_RECEIPT");
        body(&home)
    }

    fn test_binding() -> crate::session::SessionBinding {
        crate::session::SessionBinding {
            permissions: Some("global:test".to_string()),
            ..Default::default()
        }
    }

    fn create_test_session(
        id: &str,
        kind: crate::session::SessionKind,
        parent_id: Option<&str>,
    ) -> crate::session::SessionRecord {
        let cwd = tempfile::tempdir().expect("cwd");
        let (record, _guard) = crate::session::create_record_full(
            id.to_string(),
            std::process::id(),
            &[std::ffi::OsString::from("codex")],
            cwd.path().to_path_buf(),
            "repo".to_string(),
            crate::harness::Harness::Codex,
            kind,
            test_binding(),
            parent_id.map(str::to_string),
        )
        .expect("create test session record");
        record
    }

    fn move_session(child: &str, parent: &str) -> anyhow::Result<super::OrganizeResult> {
        super::reparent_local_with_authorizer(
            child,
            parent,
            |_| Ok(()),
            &crate::events::ActionActor::system("test"),
        )
    }

    #[test]
    fn local_handoff_durably_moves_children_and_rolls_back_on_refusal() {
        {
            with_temp_home(|_| {
                let p1 = create_test_session("ab-p1", crate::session::SessionKind::Worker, None);
                let p2 = create_test_session("ab-p2", crate::session::SessionKind::Worker, None);
                let child =
                    create_test_session("ab-c", crate::session::SessionKind::Worker, Some(&p1.id));
                let grandchild = create_test_session(
                    "ab-g",
                    crate::session::SessionKind::Worker,
                    Some(&child.id),
                );

                // verify initial hierarchy
                let all = crate::session::list_records(ScopeFilter {
                    scope: None,
                    all_scopes: true,
                    include_exited: true,
                })
                .expect("list records");
                let p1_descendants = super::descendants_of(&p1.id, &all);
                assert_eq!(p1_descendants.len(), 2);
                assert!(p1_descendants.iter().any(|r| r.id == child.id));
                assert!(p1_descendants.iter().any(|r| r.id == grandchild.id));

                let p2_descendants = super::descendants_of(&p2.id, &all);
                assert_eq!(p2_descendants.len(), 0);

                let moved = move_session(&child.id, &p2.id).expect("move child to p2");
                assert_eq!(moved.session, child.id);
                assert_eq!(moved.parent, p2.id);
                assert_eq!(moved.previous_parent, Some(p1.id.clone()));

                // verify durable record update
                let reloaded = crate::session::load_record(&child.id).expect("reload child");
                assert_eq!(reloaded.parent_id.as_deref(), Some(p2.id.as_str()));

                // the local write refuses a cycle through any depth of the chain
                for descendant in [&grandchild.id, &child.id] {
                    let refused = move_session(&p2.id, descendant).expect_err("cycle must refuse");
                    assert!(format!("{refused:#}").contains("cycle"), "{refused:#}");
                }
                let reloaded = crate::session::load_record(&p2.id).expect("reload p2");
                assert_eq!(reloaded.parent_id, None);

                // verify stop cascade discovery updated
                let all_after = crate::session::list_records(ScopeFilter {
                    scope: None,
                    all_scopes: true,
                    include_exited: true,
                })
                .expect("list records after");

                let p1_descendants_after = super::descendants_of(&p1.id, &all_after);
                assert_eq!(
                    p1_descendants_after.len(),
                    0,
                    "p1 no longer cascades into child or grandchild"
                );

                let p2_descendants_after = super::descendants_of(&p2.id, &all_after);
                assert_eq!(
                    p2_descendants_after.len(),
                    2,
                    "p2 now cascades into child and grandchild"
                );
                assert!(p2_descendants_after.iter().any(|r| r.id == child.id));
                assert!(p2_descendants_after.iter().any(|r| r.id == grandchild.id));
            });
        }

        // Claims move first so a child-move failure can roll them back: without
        // a daemon the fleet adoption fails and the target keeps its claims.
        {
            with_temp_home(|_| {
                let worker = crate::session::SessionKind::Worker;
                let target = create_test_session("ab-guard-rt", worker, None);
                create_test_session("ab-guard-rc", worker, Some(&target.id));
                let successor = create_test_session("ab-guard-rs", worker, None);
                let _live = FakeLiveSocket::serve(&successor.socket_path);
                let task = claim_task_for(&target.id);
                let error = super::transfer_to_successor(
                    std::slice::from_ref(&target),
                    &successor.id,
                    None,
                )
                .expect_err("adoption without a daemon must fail");
                let message = format!("{error:#}");
                assert!(
                    message.contains("move live children"),
                    "failure must name the child move: {message}"
                );
                assert!(
                    message.contains("nothing was stopped"),
                    "failure must promise nothing stopped: {message}"
                );
                assert_eq!(
                    task_holder(&task).as_deref(),
                    Some(target.id.as_str()),
                    "the moved claim must roll back to the target"
                );
            });
        }
    }

    use std::io::{BufRead, BufReader};

    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn mark_session_owned(command: &mut Command, session_id: &str) {
        command
            .env("TM_SESSION", session_id)
            .env_remove(crate::process_env::PROCESS_LIFETIME_ENV);
        if let Some(machine_id) = crate::machine::this_machine_id() {
            command.env(crate::process_env::PROCESS_MACHINE_ENV, machine_id);
        }
    }

    const OWNED_PROCESS_FIXTURE_ENV: &str = "TM_TEST_CONTROL_OWNED_PROCESS";

    // re-exec the test binary, as the pty ownership fixtures do: interpreter
    // shims can reject their config under an isolated HOME, and platform
    // binaries can hide the environment needed to prove ownership on macOS.
    #[test]
    fn owned_process_fixture() {
        use std::io::Write;

        let Ok(mode) = std::env::var(OWNED_PROCESS_FIXTURE_ENV) else {
            return;
        };
        let ignore_sighup = mode == "ignore-sighup";
        if ignore_sighup {
            // safety: this is a disposable fixture process with no signal handler.
            assert_ne!(
                unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) },
                libc::SIG_ERR
            );
        }
        // stderr is the readiness pipe; libtest writes its framing to stdout.
        std::io::stderr().write_all(b"ready\n").unwrap();
        std::thread::sleep(Duration::from_secs(if ignore_sighup { 60 } else { 30 }));
    }

    struct OwnedProcessFixture(std::process::Child);

    impl Drop for OwnedProcessFixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_owned_process_fixture(session_id: &str, ignore_sighup: bool) -> OwnedProcessFixture {
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args([
                "--exact",
                "commands::control_verbs::tests::owned_process_fixture",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(
                OWNED_PROCESS_FIXTURE_ENV,
                if ignore_sighup {
                    "ignore-sighup"
                } else {
                    "survivor"
                },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        mark_session_owned(&mut command, session_id);
        if ignore_sighup {
            // safety: setsid gives this fixture the same group shape as a PTY child.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut fixture =
            OwnedProcessFixture(command.spawn().expect("spawn owned process fixture"));
        let mut ready = String::new();
        BufReader::new(fixture.0.stderr.take().expect("fixture readiness pipe"))
            .read_line(&mut ready)
            .expect("read fixture ready line");
        assert_eq!(
            ready.trim(),
            "ready",
            "owned process fixture startup failed: {:?}",
            fixture.0.try_wait().expect("fixture startup status")
        );
        fixture
    }

    #[test]
    fn stop_terminates_agents_that_ignore_sighup() {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let session_id = format!("ab-test-stop-{}", std::process::id());
        let mut fixture = spawn_owned_process_fixture(&session_id, true);
        let child = &mut fixture.0;
        let pgid = i32::try_from(child.id()).expect("fixture pid fits i32");

        let hup_result = unsafe { libc::kill(-pgid, libc::SIGHUP) };
        assert_eq!(hup_result, 0, "fixture SIGHUP delivery failed");
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            child.try_wait().expect("poll after SIGHUP").is_none(),
            "fixture must ignore SIGHUP for this regression test"
        );

        let started = Instant::now();
        hangup_session_leader(&session_id, child.id(), None).expect("hang up session leader");
        let exited = wait_for_exit(child, Duration::from_secs(13));
        if !exited {
            let _ = unsafe { libc::kill(-pgid, libc::SIGKILL) };
            let _ = child.wait();
        }
        assert!(exited, "SIGTERM should terminate the PTY leader");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "explicit stop should not wait through the SIGHUP grace period"
        );
    }

    /// The reported federated-stop leak: a session whose PTY child is a
    /// code-signing-restricted binary reports no environment to any unentitled
    /// caller, so ownership had to come from the wrapper that forked it.

    /// A wrapper whose agent died but which never finalized keeps its control
    /// socket open, so the session reads live forever with no owned process
    /// left to signal. `stop` has to end the wrapper rather than report that
    /// nothing could be stopped.

    fn wait_for_exit(child: &mut std::process::Child, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            if child.try_wait().expect("poll child exit").is_some() {
                return true;
            }
            if started.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn agent_actor(id: &str) -> crate::events::ActionActor {
        crate::events::ActionActor::agent_session(id)
    }

    fn no_intent() -> super::OrdinaryStopIntent {
        super::OrdinaryStopIntent::default()
    }

    /// Claim a global-lane task for `holder`, returning the task id. The
    /// global lane is scanned for every session, so no project checkout is
    /// needed to fixture open work.
    fn claim_task_for(holder: &str) -> String {
        let dir = crate::paths::global_tasks_dir().expect("global tasks dir");
        let record = crate::tasks::create(
            &dir,
            None,
            crate::tasks::TaskPatch {
                title: Some(format!("work for {holder}")),
                ..Default::default()
            },
        )
        .expect("create task");
        crate::tasks::claim_unheld(&dir, &record.id, holder, None).expect("claim task");
        record.id
    }

    fn task_holder(task_id: &str) -> Option<String> {
        let dir = crate::paths::global_tasks_dir().expect("global tasks dir");
        crate::tasks::load_record(&dir, task_id)
            .expect("load task")
            .claimed_by
    }

    /// Answer control-socket probes for `socket_path` the way a live wrapper
    /// does, so the record reads live. Dropped at the end of the test.
    struct FakeLiveSocket {
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
        path: std::path::PathBuf,
    }

    impl FakeLiveSocket {
        fn serve(socket_path: &std::path::Path) -> Self {
            let _ = std::fs::remove_file(socket_path);
            let listener = std::os::unix::net::UnixListener::bind(socket_path)
                .expect("bind fake control socket");
            listener
                .set_nonblocking(true)
                .expect("nonblocking fake socket");
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = stop.clone();
            let thread = std::thread::spawn(move || {
                use std::io::{BufRead, BufReader, Write};
                while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() {
                        let _ = (&stream).write_all(b"ok\n");
                    }
                }
            });
            Self {
                stop,
                thread: Some(thread),
                path: socket_path.to_path_buf(),
            }
        }
    }

    impl Drop for FakeLiveSocket {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn agent_stop_requires_authority_over_the_task_and_children() {
        // t-mvf65550-fnq0: an agent stopping a session that owns open tasks is
        // refused, and the refusal names both escape hatches plus the gapless
        // way to move a lead.
        {
            with_temp_home(|_| {
                crate::test_loopback::serve_empty_fleet();
                let worker = crate::session::SessionKind::Worker;
                let target = create_test_session("ab-guard-task", worker, None);
                let task = claim_task_for(&target.id);
                let error = super::enforce_ordinary_stop(
                    std::slice::from_ref(&target),
                    super::Cascade::Descendants,
                    &agent_actor("ab-caller"),
                    &no_intent(),
                    false,
                )
                .expect_err("agent stop of a task owner must refuse");
                let message = format!("{error:#}");
                for token in [
                    "refusing to stop",
                    &target.id,
                    &task,
                    "--successor",
                    "--orphan-ok",
                    "tm session respawn --runner/--account",
                ] {
                    assert!(
                        message.contains(token),
                        "refusal must name {token}: {message}"
                    );
                }
                assert_eq!(task_holder(&task).as_deref(), Some(target.id.as_str()));
            });
        }

        {
            with_temp_home(|_| {
                crate::test_loopback::serve_empty_fleet();
                let worker = crate::session::SessionKind::Worker;
                let target = create_test_session("ab-guard-parent", worker, None);
                let child = create_test_session("ab-guard-child", worker, Some(&target.id));
                let error = super::enforce_ordinary_stop(
                    std::slice::from_ref(&target),
                    super::Cascade::Descendants,
                    &agent_actor("ab-caller"),
                    &no_intent(),
                    false,
                )
                .expect_err("agent stop of a parent must refuse");
                let message = format!("{error:#}");
                assert!(
                    message.contains("1 live child [ab-guard-child]"),
                    "refusal must name the child: {message}"
                );
                assert_eq!(child.id, "ab-guard-child");
            });
        }
    }
}
