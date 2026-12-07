//! `tm finish` (alias `tm finish`): a spawned agent's end of life.
//!
//! A child calls this as its last act. It records the final result (or a
//! handoff content), notifies the parent once, marks the session finished, and
//! frees the session's simulators and automation browsers immediately. An
//! eligible self-finish (a headless worker with no live worker children and
//! no agent opt-out) ends its session at once; anything else closes after a
//! short grace window, unless a human attaches or a message lands first —
//! either cancels the close and the session stays open. A finished session
//! stays resumable (`tm session resume <id>`).
//!
//! Children that never call finish are covered by the daemon backstop
//! (`serve.rs`): an idle child with no children, no pending question, no
//! human attached, no owned running service, and no recent CPU work in its
//! descendant process tree is finished the same way.
//! Top-level sessions are never auto-finished.

use anyhow::{Context, Result};

use crate::session::{self, SessionRecord};

#[derive(Debug, Clone)]
pub struct FinishRequest {
    /// Session to finish. Defaults to the caller's own session.
    pub session: Option<String>,
    /// Final result text, recorded in the event log and sent to the parent.
    pub message: Option<String>,
    /// Handoff file whose content is recorded and sent to the parent.
    pub handoff: Option<String>,
    /// Grace before the daemon closes the session (`30s`, `5m`, ...).
    /// `None` means the default.
    pub grace: Option<String>,
    pub force: bool,
    /// Who asked for the finish, when that is not this process's own session:
    /// a finish routed to the owning daemon carries the caller's attribution
    /// so the parent notice and the recorded action read exactly like a
    /// finish run locally by that caller. `None` means the caller is this
    /// process (the ambient `TM_SESSION`).
    pub caller: Option<crate::events::ActionActor>,
}

/// full result text is the parent's durable copy, but the injected prompt is
/// trimmed: a finishing child should not burn the parent's whole window.
const NOTICE_BODY_LIMIT: usize = 4000;

/// a handoff is what the parent or a successor reads first: goal, branch, next
/// step, open blockers. past this size it has become a ledger that every later
/// turn re-reads at full context, so finish refuses it rather than trimming it.
const HANDOFF_FILE_LIMIT: u64 = 4096;

/// refuse a handoff file that is unreadable or over [`HANDOFF_FILE_LIMIT`].
pub(crate) fn check_handoff_file(path: &str) -> Result<()> {
    read_handoff_file(path).map(|_| ())
}

/// a handoff is read when finish runs, so a file in a directory every session
/// writes to can be replaced between the write and the finish, and the parent
/// receives another session's handoff. refuse a file sitting directly in such a
/// directory unless it names the finishing session; a nested per-session
/// directory (a harness scratchpad) is private. `-m` carries the text with no
/// file at all.
fn check_handoff_path_is_private(path: &str, session_id: &str) -> Result<()> {
    let expanded = crate::paths::expand_home(path);
    let resolved = std::fs::canonicalize(&expanded).unwrap_or_else(|_| expanded.clone().into());
    let Some(parent) = resolved.parent() else {
        return Ok(());
    };
    let shared_roots = ["/tmp", "/var/tmp"]
        .into_iter()
        .map(std::path::PathBuf::from)
        .chain(std::iter::once(std::env::temp_dir()))
        .filter_map(|root| std::fs::canonicalize(&root).ok())
        .collect::<Vec<_>>();
    // claude's per-user temp root (/tmp/claude-<uid>) is shared by all of
    // that user's sessions; only its per-conversation children are private.
    let claude_user_root = parent
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("claude-"))
        && parent
            .parent()
            .is_some_and(|grand| shared_roots.iter().any(|root| root == grand));
    let in_shared_root = claude_user_root || shared_roots.iter().any(|root| root == parent);
    if in_shared_root && !resolved.to_string_lossy().contains(session_id) {
        anyhow::bail!(
            "nothing was finished: handoff {} is in a shared temp directory, where another session \
             can overwrite it before you finish. put the text in `tm finish -m \"<handoff>\"`, or \
             write the file under a path containing your session id ({session_id})",
            shown_handoff(path)
        );
    }
    Ok(())
}

// the refusal leads with its verdict and quotes at most a short prefix of the
// argument: an agent that passes its handoff text as the path and trims the
// output would otherwise see only its own words and believe it finished.
fn shown_handoff(path: &str) -> String {
    const SHOWN: usize = 60;
    match path.char_indices().nth(SHOWN) {
        Some((cut, _)) => format!("`{}…`", &path[..cut]),
        None => format!("`{path}`"),
    }
}

fn read_handoff_file(path: &str) -> Result<String> {
    use std::io::Read;

    let expanded = crate::paths::expand_home(path);
    let mut bytes = Vec::new();
    std::fs::File::open(&expanded)
        .and_then(|file| file.take(HANDOFF_FILE_LIMIT + 1).read_to_end(&mut bytes))
        .with_context(|| {
            format!(
                "nothing was finished: --handoff takes a file path, and {} is not a readable file. \
                 pass the text itself with `tm finish -m \"<handoff>\"`",
                shown_handoff(path)
            )
        })?;
    let size = bytes.len() as u64;
    if size > HANDOFF_FILE_LIMIT {
        anyhow::bail!(
            "nothing was finished: handoff {} is at least {size} bytes; the limit is {HANDOFF_FILE_LIMIT}. \
             keep it to goal, branch, next step and open blockers; evidence belongs in commits and docs",
            shown_handoff(path)
        );
    }
    String::from_utf8(bytes).with_context(|| {
        format!(
            "nothing was finished: handoff {} is not UTF-8",
            shown_handoff(path)
        )
    })
}

/// Whether a session that finishes itself ends now instead of lingering
/// through the default grace: a headless worker with no live worker children
/// of its own and no agent opt-out. A finished worker's harness sitting alive
/// through the grace only invites a withdraw (grace activity clears the mark)
/// and then lingers idle, so an eligible self-finish stops its leader at
/// mark time and the sweep finalizes the record. Only an agent key resolving
/// `auto_reap: false` vetoes; a session without an agent key has no
/// definition saying otherwise. Evaluated once at mark time; the closer
/// rechecks activity, presence, preservation and live worker children, so a
/// lead with children is held open there rather than closed by grace.
pub(crate) fn self_finish_exit_eligible(
    record: &SessionRecord,
    has_live_worker_child: bool,
) -> bool {
    matches!(record.kind, session::SessionKind::Worker)
        && record.headless
        && !has_live_worker_child
        && session::agent_auto_reap_optin(record) != Some(false)
}

/// Whether `id` has a direct worker child whose record has not exited. A
/// corpse record vetoes until it reconciles; that only ever delays a close.
/// A census that cannot be read in full answers `true`: a destructive gate
/// treats a child it could not see as present.
pub(crate) fn has_live_worker_child(id: &str) -> bool {
    live_worker_child_ids(id).map_or(true, |children| !children.is_empty())
}

/// The direct worker children of `id` whose records have not exited; the
/// census behind [`has_live_worker_child`], kept so a finish can name them.
fn live_worker_child_ids(id: &str) -> Result<Vec<String>> {
    Ok(
        crate::commands::control_verbs::live_descendants_complete(id)?
            .into_iter()
            .filter(|child| {
                child.parent_id.as_deref() == Some(id)
                    && matches!(child.kind, session::SessionKind::Worker)
            })
            .map(|child| child.id)
            .collect(),
    )
}

/// session close signals every process carrying the session's `TM_SESSION`,
/// and `setsid` does not change the environment. a process reparented to init
/// is one the session deliberately detached; unless it set
/// `TM_PROCESS_LIFETIME=independent` it dies with the session, so say so while
/// the finisher can still relaunch it marked.
fn warn_detached_processes(session_id: &str) {
    let own_pid = std::process::id();
    let detached = crate::process_env::session_owned_pids(session_id)
        .into_iter()
        .filter(|pid| *pid != own_pid)
        .filter(|pid| crate::process_env::parent_pid(*pid) == Some(1))
        .collect::<Vec<_>>();
    if detached.is_empty() {
        return;
    }
    eprintln!(
        "warning: detached processes {detached:?} carry this session's TM_SESSION and will be \
         killed when it closes. a process meant to outlive the session must be launched with \
         {}={} (docs/supervised-processes.md rule 4); relaunch it marked, or `tm wait --exec` it",
        crate::process_env::PROCESS_LIFETIME_ENV,
        crate::process_env::PROCESS_LIFETIME_INDEPENDENT,
    );
}

/// an explicit finish acknowledges the preceding conversation. new input
/// and attached clients still cancel the close during its grace window.
fn note_recent_human_conversation(record: &SessionRecord, now_ms: u64) -> Result<()> {
    let since = now_ms.saturating_sub(crate::events::HUMAN_CONVERSATION_MS);
    if let Some(at) = crate::events::human_send_since(&record.events_path, since)? {
        eprintln!(
            "recent app message to {} {} ago; proceeding with the explicit finish",
            record.id,
            crate::commands::format_age(now_ms.saturating_sub(at))
        );
    }
    Ok(())
}

fn check_finish_ownership(
    record: &SessionRecord,
    actor: &crate::events::ActionActor,
) -> Result<()> {
    if !actor.is_human()
        && matches!(record.kind, session::SessionKind::Worker)
        && record.parent_id.is_none()
        && record.spawner_id.is_none()
        && !record.lifecycle_managed
        // a launch the wrapper verified as an agent session or service was not
        // typed by a person. local_cli stays human: a bare shell is
        // indistinguishable from a person's terminal, and an unstamped legacy
        // record has no provenance to say otherwise.
        && !matches!(
            record.launch_actor_kind,
            Some(
                crate::authorization::ActorKind::AgentSession
                    | crate::authorization::ActorKind::Service
            )
        )
    {
        anyhow::bail!(
            "session {} is human-started; an agent cannot finish this conversation. \
             answer the user and leave the session open; nothing was finished",
            record.id
        );
    }
    Ok(())
}

fn check_finish_tasks(
    record: &SessionRecord,
    actor: &crate::events::ActionActor,
    force: bool,
) -> Result<Vec<crate::tasks::TaskRecord>> {
    if actor.speaks_for_a_person() {
        return Ok(Vec::new());
    }
    let tasks = crate::commands::tasks::open_tasks_for_finish(record, !force)?;
    let held: Vec<_> = tasks
        .iter()
        .filter(|task| task.claimed_by.as_deref() == Some(record.id.as_str()))
        .map(|task| task.id.as_str())
        .collect();
    anyhow::ensure!(
        held.is_empty(),
        "session {} still owns open tasks: {}. close verified completed work or transfer unfinished work to a live owner before finishing. \
         `--unassign` leaves the claim in place; nothing was finished",
        record.id,
        held.join(", ")
    );
    Ok(tasks)
}

fn hand_off_open_tasks(
    record: &SessionRecord,
    request: &FinishRequest,
    handoff_content: Option<&str>,
    tasks: Vec<crate::tasks::TaskRecord>,
) -> Result<bool> {
    use crate::commands::handoff;

    let mut owners = std::collections::HashMap::new();
    let mut needs_owner = Vec::new();
    let mut assignments = Vec::new();
    let cwd = std::path::Path::new(&record.cwd);
    for task in tasks {
        let live_owners: Vec<_> = task
            .claimed_by
            .iter()
            .chain(&task.assignees)
            .filter(|owner| *owner != &record.id && Some(*owner) != record.slug.as_ref())
            .filter(|owner| {
                *owners.entry(owner.to_string()).or_insert_with(|| {
                    let id = session::resolve_id(owner).unwrap_or_else(|_| owner.to_string());
                    id != record.id
                        && handoff::resolve_recipient(&id)
                            .is_ok_and(|recipient| recipient.live && !recipient.finishing)
                })
            })
            .collect();
        if task.assignees.contains(&record.id) {
            let (dir, id) = crate::tasks::locate_for_read(cwd, &task.id)?;
            // another finisher can be removing its assignment at the same time.
            if !live_owners.is_empty()
                && return_assignment(&dir, &id, &record.id, None, |current| {
                    current
                        .claimed_by
                        .iter()
                        .chain(&current.assignees)
                        .any(|owner| live_owners.contains(&owner))
                })?
            {
                continue;
            }
            assignments.push((dir, id, task.parent_id));
        } else if !live_owners.is_empty() {
            continue;
        }
        needs_owner.push(task.id);
    }

    if needs_owner.is_empty() {
        return Ok(false);
    }
    needs_owner.sort_unstable();
    let lead = notice_parent(record)
        .into_iter()
        .chain(record.spawner_id.iter().cloned())
        .filter_map(|id| handoff::resolve_recipient(&id).ok())
        .find(|lead| lead.live && !lead.finishing)
        .with_context(|| {
            format!(
                "open tasks {} need a live owner or lead before finishing",
                needs_owner.join(", ")
            )
        })?;
    // queue before releasing the last assignment or marking finished.
    let notice = render_finish_notice(record, request, handoff_content, &needs_owner);
    let key = finish_notice_key(&record.id, &notice);
    handoff::deliver_handoff_mail(&lead, &record.id, &notice, Some(&key)).with_context(|| {
        format!(
            "could not hand off open tasks to {}; nothing was finished",
            lead.id
        )
    })?;
    println!(
        "notified lead {} about open tasks {}",
        lead.id,
        needs_owner.join(", ")
    );

    for (dir, id, ancestor) in assignments {
        let owner = (!slot_staffed(&dir, ancestor)).then_some(lead.id.as_str());
        return_assignment(&dir, &id, &record.id, owner, |_| true)?;
    }
    Ok(true)
}

fn return_assignment(
    dir: &std::path::Path,
    id: &str,
    from: &str,
    to: Option<&str>,
    can_release: impl Fn(&crate::tasks::TaskRecord) -> bool,
) -> Result<bool> {
    let skipped = std::cell::Cell::new(None);
    let result = crate::tasks::apply_patch_when(
        dir,
        id,
        crate::tasks::TaskPatch {
            add_assignees: to.into_iter().map(str::to_owned).collect(),
            remove_assignees: vec![from.to_owned()],
            ..Default::default()
        },
        |current| {
            if current.status.is_terminal() || !current.assignees.iter().any(|id| id == from) {
                skipped.set(Some(true));
                anyhow::bail!("task {id} was released");
            }
            anyhow::ensure!(
                current.claimed_by.as_deref() != Some(from),
                "task {id} is now claimed by {from}"
            );
            if !can_release(current) {
                skipped.set(Some(false));
                anyhow::bail!("task {id} needs an owner");
            }
            Ok(())
        },
    );
    match result {
        Ok(_) => {
            match to {
                Some(owner) => println!("returned {id} to {owner}"),
                None => println!("released assignment on {id}"),
            }
            Ok(true)
        }
        Err(error) => skipped.get().ok_or(error),
    }
}

fn slot_staffed(dir: &std::path::Path, mut ancestor: Option<String>) -> bool {
    // assigning a series or piece to the lead prevents its slots from restaffing.
    for _ in 0..2 {
        let Some(record) = ancestor
            .as_deref()
            .and_then(|id| crate::tasks::load_record_for_read(dir, id).ok())
        else {
            break;
        };
        if record.slot_rule().is_some() {
            return true;
        }
        ancestor = record.parent_id;
    }
    false
}

/// A finishing worker must not abandon unpublished work: `tm stop
/// --successor` already verifies worktree adoption, but finish runs without
/// one, and the exit release would snapshot exactly these trees ownerless.
/// Refuse while a tree holds uncommitted or unpublished work with no other
/// live holder and no open task naming it. A person finishing deliberately
/// is never refused, matching the task guard above.
fn check_finish_custody(record: &SessionRecord, actor: &crate::events::ActionActor) -> Result<()> {
    if actor.speaks_for_a_person() {
        return Ok(());
    }
    let blockers = crate::worktree_lifecycle::finish_custody_blockers(record)?;
    anyhow::ensure!(
        blockers.is_empty(),
        "session {} still holds work with no live owner or linked task: {}. \
         commit and push the work, or have another live session that will keep it run \
         `tm git worktree adopt <path>` for each listed tree; this session's own adoption never \
         counts because its hold ends when it finishes. If the edits are not yours to land, \
         hand the tree to the live session or person who owns them, or use `tm git worktree remove <path>` \
         to archive this session's own checkout when no other holder needs it. Mentioning a tree in a task \
         does not register a worktree hold; nothing was finished",
        record.id,
        blockers.join("; "),
    );
    Ok(())
}

/// the wait job ids a result names: each `w-` followed by a run of id characters.
fn named_wait_ids(result: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    for (start, _) in result.match_indices("w-") {
        if result[..start].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '-') {
            continue;
        }
        let rest = &result[start..];
        let len = 2 + rest[2..]
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .unwrap_or(rest.len() - 2);
        ids.push(rest[..len].trim_end_matches('-'));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Who hears a session's finish: its parent, or its launcher when the parent
/// is a folder (a shell or plain command session, which reads no mail).
fn notice_parent(record: &SessionRecord) -> Option<String> {
    let parent = record.parent_id.as_deref();
    if parent.is_some_and(|parent| !reads_mail(parent)) {
        return record.spawner_id.clone();
    }
    parent.or(record.spawner_id.as_deref()).map(str::to_string)
}

fn reads_mail(id: &str) -> bool {
    let (agent, harness) = match session::load_record(id) {
        Ok(record) => (record.agent.is_some(), Some(record.harness)),
        Err(_) => match crate::commands::federated::get_session_view(id, None) {
            Ok(view) => (
                view.get("agent").is_some_and(|agent| !agent.is_null()),
                view.get("harness")
                    .and_then(|harness| serde_json::from_value(harness.clone()).ok()),
            ),
            Err(_) => return true,
        },
    };
    agent || harness.is_none_or(crate::harness::Harness::has_conversation_turns)
}

/// A wait the finishing session names in its result is the lane's pending
/// watcher: move it to the live parent before cleanup cancels the rest, so the
/// successor inherits it. Cleanup cancels every wait left on the finishing
/// session, so a named wait that cannot be read or moved refuses the finish
/// before anything is marked; the finisher fixes the target or drops the name.
/// Each named id is read on its own, so an unreadable record is an error
/// rather than a job the scan silently skipped.
fn hand_off_named_waits(record: &SessionRecord, result: Option<&str>) -> Result<()> {
    let Some(result) = result else { return Ok(()) };
    let notified = notice_parent(record);
    let Some(parent_id) = notified.as_deref() else {
        return Ok(());
    };
    for id in named_wait_ids(result) {
        let job = crate::commands::wait::load_named_job(id)
            .with_context(|| format!("could not read named wait job {id}; nothing was finished"))?;
        let Some(job) = job else { continue };
        if job.state != crate::commands::wait::WaitState::Running {
            continue;
        }
        let owned_target = job.session.as_deref() == Some(record.id.as_str());
        let pretargeted_parent = job.session.as_deref() == Some(parent_id)
            && crate::commands::wait::armed_by(&job.id, &record.id)?;
        if !owned_target && !pretargeted_parent {
            continue;
        }
        crate::commands::wait::transfer_to_live_successor(&job.id, parent_id).with_context(
            || {
                format!(
                    "could not transfer wait job {} to {parent_id}; finishing would cancel it. \
                     fix the target or leave the job out of the result; nothing was finished",
                    job.id
                )
            },
        )?;
        println!("transferred wait job {} to {parent_id}", job.id);
    }
    Ok(())
}

pub fn run_finish(mut request: FinishRequest) -> Result<i32> {
    // agents read "finish with tm finish --handoff" as the result itself and
    // pass their text there. text with whitespace that names no file is that
    // result, so it goes out as the message; a mistyped path still refuses.
    if let Some(text) = request.handoff.take_if(|value| {
        value.trim().contains(char::is_whitespace)
            && std::fs::symlink_metadata(crate::paths::expand_home(value)).is_err()
    }) {
        request.message = Some(match request.message.take() {
            Some(message) if !message.trim().is_empty() => format!("{message}\n\n{text}"),
            _ => text,
        });
    }
    // a worker that finishes bare and prints its verdict afterwards sends its
    // parent "(no result recorded)": the notice is built at finish, before the
    // verdict exists (r48967, a Muse reviewer). finishing yourself carries the
    // result; finishing another session may stay bare.
    let blank = |value: &Option<String>| value.as_deref().is_none_or(|v| v.trim().is_empty());
    if request.session.is_none() && blank(&request.message) && blank(&request.handoff) {
        anyhow::bail!(
            "finish carries your result: tm finish -m \"<result>\" (or --handoff <path under your session id>), \
             so your parent gets it; nothing was finished"
        );
    }
    let session_arg = request
        .session
        .clone()
        .or_else(crate::authorization::current_session)
        .context("finish needs a session: run it from inside tm or pass one")?;
    // A reference that resolves to no local record belongs to a peer: the
    // finish has to run where the session lives, exactly as `tm stop` routes a
    // non-local target through the daemon to its owner.
    let id = session::resolve_id(&session_arg).unwrap_or_else(|_| session_arg.clone());
    let Some(record) = local_finish_record(&id) else {
        return run_remote_finish(&id, &request);
    };
    crate::authorization::enforce_local(crate::authorization::Action::SessionControl, &id)?;
    if matches!(record.state, crate::state::State::Exited) {
        anyhow::bail!("session {} already exited", record.id);
    }
    let actor = request
        .caller
        .clone()
        .unwrap_or_else(crate::events::ActionActor::current_or_local);
    // a refused self-finish stays on the record: a caller that stopped reading
    // before the refusal (a Codex exec yield shorter than the finish) hears it
    // from idle maintenance instead of idling as if it had finished.
    let self_finish = request.session.is_none();
    let actor_is_self = matches!(
        &actor,
        crate::events::ActionActor::Principal {
            actor_kind: crate::authorization::ActorKind::AgentSession,
            id: actor_id,
            ..
        } if actor_id == &record.id
    );
    if (self_finish || actor_is_self)
        && !actor.speaks_for_a_person()
        && (record.provider_limit_wedge.is_some()
            || record.state == crate::state::State::LimitWedged)
    {
        anyhow::bail!(
            "nothing was finished: {} is parked on a provider usage limit; end your turn without calling `tm finish` so Team Machine keeps the session parked and resumes it on reset",
            record.id
        );
    }
    let refused = |error: anyhow::Error| {
        if self_finish {
            let refusal = session::FinishRefusal {
                at_ms: session::now_ms(),
                reason: format!("{error:#}"),
            };
            let _ = session::mutate_record(&record.id, |current| {
                current.finish_refusal = Some(refusal.clone());
                true
            });
        }
        error
    };
    check_finish_ownership(&record, &actor).map_err(&refused)?;
    if self_finish && !request.force && !actor.speaks_for_a_person() {
        match crate::task_slots::continue_slot_worker(&record) {
            Ok(Some(next)) => {
                println!("not finished: your lane has more work for you. {next}");
                return Ok(0);
            }
            Ok(None) => {}
            Err(error) => eprintln!("note: could not look for your lane's next work: {error:#}"),
        }
    }
    let open_tasks = check_finish_tasks(&record, &actor, request.force).map_err(&refused)?;
    // a remote-shell tree is a mirror: files sync to the Mac at once but the
    // Mac branch only catches up to the host's commits when the adapter
    // verifies or finishes, so a clean pushed tree reads as uncommitted until
    // then. preflight joins heads and verifies clean trees without ending
    // them; commit tears them down only after every finish check passes.
    let mut execution_finish = if record.finished_at_ms.is_none() || record.finish_backstop {
        Some(crate::execution_target::preflight_finish(&record).map_err(&refused)?)
    } else {
        None
    };
    if let Some(finish) = execution_finish.as_mut() {
        finish.restore_on_drop = true;
    }
    check_finish_custody(&record, &actor).map_err(&refused)?;
    if crate::authorization::current_session().is_some() {
        note_recent_human_conversation(&record, session::now_ms())?;
    }
    warn_detached_processes(&record.id);
    if let Some(finished_at) = record.finished_at_ms
        && !record.finish_backstop
    {
        match crate::commands::wait::cancel_jobs_for_session(&record.id) {
            Ok(cancelled) => {
                for job in cancelled {
                    println!("cancelled wait job {}", job.id);
                }
            }
            Err(error) => eprintln!("could not cancel waits for {}: {error:#}", record.id),
        }
        if let Some(grace) = record.finish_grace_ms.or_else(configured_finish_grace_ms) {
            let closes_in = grace.saturating_sub(session::now_ms().saturating_sub(finished_at));
            println!(
                "session {} already finished; closes in {}",
                record.id,
                crate::commands::format_age(closes_in)
            );
        } else {
            println!("session {} already finished", record.id);
        }
        return Ok(0);
    }
    let grace_ms = request
        .grace
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?;
    // the close waits for live worker children (serve.rs finish_close_session),
    // so they are named as of this read instead of promising the grace. an
    // unreadable census holds the close too: stopping the leader while live
    // children hang off it orphans them.
    let worker_kids = live_worker_child_ids(&record.id);
    let child_hold = worker_kids.as_ref().map_or(true, |ids| !ids.is_empty());
    // an eligible self-finish ends now instead of lingering through the
    // default grace. explicit targets (a session arg, including every
    // daemon-side and federated finish) and explicit graces keep it.
    let grace_ms = if grace_ms.is_none()
        && request.session.is_none()
        && self_finish_exit_eligible(&record, child_hold)
    {
        Some(0)
    } else {
        grace_ms
    };
    // capture on the owning machine before marking finished, so retries never
    // depend on a file that the parent cannot read or cleanup may remove.
    let handoff_content = request
        .handoff
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .map(|path| {
            check_handoff_path_is_private(path, &record.id)?;
            read_handoff_file(path)
        })
        .transpose()
        .map_err(&refused)?;
    hand_off_named_waits(
        &record,
        handoff_content.as_deref().or(request.message.as_deref()),
    )
    .map_err(&refused)?;
    let immediate_exit = !child_hold && grace_ms == Some(0);
    if immediate_exit && let Some(finish) = execution_finish.as_mut() {
        finish.commit().map_err(&refused)?;
    }
    let finished = session::with_record_lock(&record.id, || -> Result<_> {
        let current = session::load_record_readonly(&record.id)?;
        if current.finished_at_ms.is_some() && !current.finish_backstop {
            return Ok(None);
        }
        let notified =
            hand_off_open_tasks(&current, &request, handoff_content.as_deref(), open_tasks)?;
        let now = session::now_ms().max(current.finished_at_ms.unwrap_or(0).saturating_add(1));
        session::mutate_record(&record.id, |current| {
            current.finished_at_ms = Some(now);
            current.finish_grace_ms = grace_ms;
            current.finish_backstop = false;
            current.finish_notified_at_ms = notified.then_some(now);
            current.finish_refusal = None;
            current.finish_result = handoff_content
                .clone()
                .or_else(|| request.message.clone())
                .filter(|result| !result.trim().is_empty());
        })?;
        Ok(Some((now, notified)))
    })?
    .map_err(&refused)?;
    let Some((now, open_tasks_notified)) = finished else {
        println!("session {} already finished", record.id);
        return Ok(0);
    };
    if let Some(finish) = execution_finish.as_mut() {
        finish.restore_on_drop = false;
    }
    let _ = crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Finish,
        actor.clone(),
        crate::events::ActionCause::Direct { reason: None },
        Some(serde_json::json!({
            "message": request.message,
            "handoff": request.handoff,
            "handoff_content": handoff_content,
            "grace_ms": grace_ms,
        })),
    );

    match crate::commands::wait::cancel_jobs_for_session(&record.id) {
        Ok(cancelled) => {
            for job in cancelled {
                println!("cancelled wait job {}", job.id);
            }
        }
        Err(error) => eprintln!("could not cancel waits for {}: {error:#}", record.id),
    }

    let live_ids = crate::session_resources::live_session_ids();
    let cleanup = crate::session_resources::cleanup_session_resources(&record, &live_ids);
    for udid in &cleanup.sims_shutdown {
        println!("shut down simulator {udid}");
    }
    for pid in &cleanup.browsers_killed {
        println!("terminated automation browser pid={pid}");
    }
    for name in &cleanup.tmp_removed {
        println!("removed temp build dir /tmp/{name}");
    }
    for removal in &cleanup.claude_scratch_removed {
        println!(
            "removed claude scratch dir {} for session {} ({})",
            removal.path.display(),
            removal.session_id,
            crate::session_resources::format_size_bytes(removal.size_bytes),
        );
    }
    if let Some(repo_root) =
        crate::policy::find_primary_repo_root(std::path::Path::new(&record.cwd))
    {
        let _ = crate::policy::prune_dirty_owners(&repo_root, None);
    }
    for error in &cleanup.sim_errors {
        eprintln!("warning: {error}");
    }
    for pid in &cleanup.browsers_survived {
        eprintln!("warning: automation browser pid={pid} survived termination");
    }
    for error in &cleanup.tmp_errors {
        eprintln!("warning: {error}");
    }
    for error in &cleanup.claude_scratch_errors {
        eprintln!("warning: {error}");
    }

    if record.finish_backstop && !open_tasks_notified {
        // the backstop notice goes out only when its grace closes; withdraw
        // it only if it already did.
        if let Some(provisional_at) = record.finished_at_ms
            && record.finish_notified_at_ms.is_some()
            && let Err(error) = daemon_notify_backstop_withdrawn(&record, provisional_at)
        {
            eprintln!("warning: could not withdraw provisional finish notice: {error:#}");
        }
        // Keep the correction and actual result in mailbox order. A live
        // injection here could overtake the correction's durable delivery.
        let mut completed = record.clone();
        completed.finished_at_ms = Some(now);
        completed.finish_backstop = false;
        daemon_complete_finish_notify(&completed)?;
        session::mutate_record(&record.id, |current| {
            if current.finished_at_ms == Some(now) {
                current.finish_notified_at_ms = Some(now);
            }
        })?;
    } else if !open_tasks_notified {
        notify_parent(&record, &request, handoff_content.as_deref(), now)?;
    }

    if child_hold {
        match worker_kids.ok().filter(|ids| !ids.is_empty()) {
            Some(children) => println!(
                "finished {} (close held while worker child(ren) {} stay live; it closes after they end, resumable with `tm session resume {}`)",
                record.id,
                children.join(", "),
                record.id
            ),
            None => println!(
                "finished {} (close held while its worker children stay live; it closes after they end, resumable with `tm session resume {}`)",
                record.id, record.id
            ),
        }
    } else if grace_ms == Some(0) {
        // an eligible self-finish ends the session now so it drops from live
        // listings instead of sitting through a grace its own activity can
        // withdraw. the sweep finalizes the record either way.
        println!(
            "finished {} (ended; resumable with `tm session resume {}`)",
            record.id, record.id
        );
        {
            use std::io::Write as _;
            let _ = std::io::stdout().flush();
        }
        // a resume that arrived while this finish ran (notify, handoff reads)
        // clears the mark; the live leader is then a new turn this late finish
        // must not end.
        if session::load_record(&record.id)
            .map_or(true, |current| current.finished_at_ms != Some(now))
        {
            return Ok(0);
        }
        let wrapper = crate::process_env::proven_session_wrapper(&record);
        // the finish signal is ours, so attribute it before sending: without a
        // stop receipt the pty exit reads the term as an external kill.
        if let Err(error) = crate::events::record_action(
            &record.id,
            &record.scope,
            &record.events_path,
            crate::events::SessionActionKind::Stop,
            actor,
            crate::events::ActionCause::Direct {
                reason: Some("self finish without grace".to_string()),
            },
            Some(serde_json::json!({
                "finished_at_ms": now,
                "sender_pid": std::process::id(),
                "leader_pid": record.pid,
                "wrapper_pid": wrapper,
            })),
        ) {
            eprintln!(
                "warning: left {} running, could not record its stop: {error:#}",
                record.id
            );
            return Ok(0);
        }
        crate::pty::shutdown_live_session_leader(&record.id, record.pid, wrapper);
    } else if let Some(grace) = grace_ms.or_else(configured_finish_grace_ms) {
        println!(
            "finished {} (closes in {}, resumable with `tm session resume {}`)",
            record.id,
            crate::commands::format_age(grace),
            record.id
        );
    } else {
        println!(
            "finished {} (resumable with `tm session resume {}`)",
            record.id, record.id
        );
    }
    Ok(0)
}

fn configured_finish_grace_ms() -> Option<u64> {
    crate::config_engine::runtime_global_snapshot()
        .ok()?
        .engine
        .as_ref()?
        .value
        .session
        .finish_grace_ms
}

/// The local record a finish would run against, or `None` when this machine
/// does not hold the session and the finish must route to its owner. This is
/// the whole local/remote decision: the records are the authority, exactly as
/// they are for `tm stop`.
fn local_finish_record(id: &str) -> Option<SessionRecord> {
    session::load_record(id).ok()
}

/// The attribution of whoever asked for a finish, when it is not this
/// process's own session: the verified actor when it names a session,
/// otherwise the session id a machine-authenticated caller reported. Mirrors
/// the local finish, where the ambient `TM_SESSION` names the caller, so the
/// parent notice and the recorded action read the same however it arrived.
pub(crate) fn caller_actor(
    actor: &crate::authorization::Actor,
    claimed: Option<&str>,
) -> Option<crate::events::ActionActor> {
    if actor.kind == crate::authorization::ActorKind::AgentSession {
        return Some(crate::events::ActionActor::from(actor));
    }
    claimed
        .map(str::trim)
        .filter(|caller| !caller.is_empty())
        .map(crate::events::ActionActor::agent_session)
}

/// Route a finish to the daemon that owns the session. A target with no local
/// record is a peer's: the daemon carries the message, handoff, and the
/// caller's own session identity to the owner, which then runs the same finish
/// logic it would run for a local call.
fn run_remote_finish(id: &str, request: &FinishRequest) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_for_session(id)
        .context("finish needs the daemon that owns the session")?;
    // Prove the route reaches the session before mutating, so a bad reference
    // fails with the daemon's message instead of a request that applied nowhere.
    crate::commands::federated::session_lookup_context(
        crate::commands::federated::get_session_view_with_client(&client, id, None),
        id,
        None,
    )?;
    let path = crate::commands::federated::session_path(id, "finish");
    let _: serde_json::Value = client
        .post_json(
            &path,
            &serde_json::json!({
                "message": request.message,
                "handoff": request.handoff,
                "grace": request.grace,
                "force": request.force,
                "caller": crate::authorization::current_session(),
            }),
        )
        .with_context(|| format!("finish of `{id}` was not confirmed by its owning daemon"))?;
    let grace = request
        .grace
        .as_deref()
        .map(crate::timeutil::parse_duration_ms)
        .transpose()?;
    if let Some(grace) = grace {
        println!(
            "finished {} on its machine (closes in {}, resumable with `tm session resume {}`)",
            id,
            crate::commands::format_age(grace),
            id
        );
    } else {
        println!("finished {id} on its machine (resumable with `tm session resume {id}`)");
    }
    Ok(0)
}

/// The session id behind an attribution actor, when it names one: the notice
/// suppression (a parent finishing its own child needs no notice) only applies
/// to a session caller.
fn caller_session_id(actor: &crate::events::ActionActor) -> Option<String> {
    match actor {
        crate::events::ActionActor::Principal {
            actor_kind: crate::authorization::ActorKind::AgentSession,
            id,
            ..
        } => Some(id.clone()),
        _ => None,
    }
}

/// tell the current parent or independent launcher once, live or queued. it gets one
/// injection and no durable mail; anything else (offline, failed inject, or a
/// held send the daemon already queued itself) gets one durable mail and no
/// inject. writing both is the duplicate every manager saw: the parent woke
/// for the live notice, then the idle nudge submitted the durable copy as
/// queued mail a few seconds later. a missing parent still marks notified —
/// there is nobody to retry for.
fn notify_parent(
    record: &SessionRecord,
    request: &FinishRequest,
    handoff_content: Option<&str>,
    now_ms: u64,
) -> Result<()> {
    let notified = notice_parent(record);
    let Some(parent_id) = notified.as_deref() else {
        println!("no launcher to notify");
        return Ok(());
    };
    let recipient = match crate::commands::handoff::resolve_recipient(parent_id) {
        Ok(recipient) => recipient,
        Err(_) => {
            println!("parent {parent_id} is gone; result recorded, nobody to notify");
            session::mutate_record(&record.id, |current| {
                current.finish_notified_at_ms = Some(now_ms);
            })?;
            return Ok(());
        }
    };
    // the daemon attributes a live send to the verified caller, which is the
    // finishing session itself or whoever finished it (usually its parent).
    let caller = match request.caller.as_ref().and_then(caller_session_id) {
        Some(caller) => Some(caller),
        None => crate::authorization::current_session()
            .and_then(|caller| session::resolve_id(&caller).ok()),
    };
    if caller.as_deref() == Some(recipient.id.as_str()) {
        println!("finished by parent {parent_id}; no notice needed");
        session::mutate_record(&record.id, |current| {
            current.finish_notified_at_ms = Some(now_ms);
        })?;
        return Ok(());
    }
    let notice = render_finish_notice(record, request, handoff_content, &[]);
    let key = finish_notice_key(&record.id, &notice);
    if record.finish_notice_muted && !crate::tasks::board::is_blocker(&notice, Some(&key)) {
        println!("finish notice to {parent_id} is muted; result recorded (`tm wait`, `tm show`)");
        session::mutate_record(&record.id, |current| {
            current.finish_notified_at_ms = Some(now_ms);
        })?;
        return Ok(());
    }
    if recipient.live {
        let source = caller.as_deref().unwrap_or(&record.id);
        // a finish notice is the result the parent launched this child for,
        // so it may wake a cold parent, while still joining its throttle window.
        match crate::commands::handoff::inject_handoff(
            &recipient,
            source,
            &notice,
            true,
            Some(&key),
        ) {
            Ok(delivery) if !needs_durable_fallback(&delivery) => {
                session::mutate_record(&record.id, |current| {
                    current.finish_notified_at_ms = Some(now_ms);
                })?;
                if matches!(delivery, crate::delivery::SendDelivery::TaskNote { .. }) {
                    println!("{}", delivery.human_line(parent_id));
                } else {
                    println!("notified parent {parent_id} (live)");
                }
                return Ok(());
            }
            Ok(delivery) => {
                eprintln!(
                    "warning: live notify of {parent_id} came back {}; falling back to durable mail",
                    delivery.human_line(parent_id)
                );
            }
            Err(error) => {
                eprintln!(
                    "warning: live notify of {parent_id} failed ({error:#}); falling back to durable mail"
                );
            }
        }
    }
    if let Err(error) =
        crate::commands::handoff::deliver_handoff_mail(&recipient, &record.id, &notice, Some(&key))
    {
        eprintln!("warning: could not notify parent {parent_id}: {error:#}");
        return Ok(());
    }
    session::mutate_record(&record.id, |current| {
        current.finish_notified_at_ms = Some(now_ms);
    })?;
    println!("notified parent {parent_id}");
    Ok(())
}

/// a live inject that already put the words in the parent's input path — or
/// queued them durably itself — needs no durable mail on top. only an inject
/// that recorded nothing (`Offline`, self-target, or a `ColdTarget` refusal a
/// hop returned although the finish notice asks to wake a cold parent) falls
/// back to it. an `Err` never recorded anything either; the caller treats it
/// the same way.
pub(crate) fn needs_durable_fallback(delivery: &crate::delivery::SendDelivery) -> bool {
    matches!(
        delivery,
        crate::delivery::SendDelivery::Offline { .. }
            | crate::delivery::SendDelivery::RejectedSelf { .. }
            | crate::delivery::SendDelivery::ColdTarget { .. }
    )
}

fn render_finish_notice(
    record: &SessionRecord,
    request: &FinishRequest,
    handoff_content: Option<&str>,
    open_tasks: &[String],
) -> String {
    let name = record.slug.as_deref().unwrap_or(record.id.as_str());
    let mut out = format!("[team-machine] {name} finished");
    if let Some(handoff) = request
        .handoff
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        out.push_str(&format!(" (handoff: {handoff})"));
    }
    out.push('\n');
    if !open_tasks.is_empty() {
        out.push_str(&format!(
            "Blocker: Please take ownership of open tasks {}.\n\n",
            open_tasks.join(", ")
        ));
    }
    out.push_str(&finish_result_body(
        request.message.as_deref(),
        handoff_content,
        || no_result_body(record, "(no result recorded)"),
    ));
    out.push_str(&format!(
        "\nsession resumable with `tm session resume {}`",
        record.id
    ));
    out
}

/// messages may be trimmed, but capped handoffs must reach the parent intact.
fn finish_result_body(
    message: Option<&str>,
    handoff_content: Option<&str>,
    missing_result: impl FnOnce() -> String,
) -> String {
    let mut body = message
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(truncate_body)
        .unwrap_or_default();
    if let Some(content) = handoff_content {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str("Handoff:\n");
        body.push_str(content);
    } else if body.is_empty() {
        body = missing_result();
    }
    body
}

/// a finish with no recorded result still owes the parent what the worker
/// said: reviewers often print their verdict and finish without a message,
/// and the parent would otherwise have to dig it out of the raw terminal.
/// the last assistant message is labelled, since it may not be the result.
fn no_result_body(record: &SessionRecord, label: &str) -> String {
    let last = crate::events::read_all(&record.events_path)
        .ok()
        .and_then(|events| {
            let turns = crate::turns::build_turns(&events);
            crate::turns::extract_final_output(&record.id, &turns)
        })
        .filter(|output| output.kind == "assistant_message" && !output.text.trim().is_empty());
    match last {
        Some(output) => format!(
            "{label} Its last message:\n{}",
            truncate_body(output.text.trim())
        ),
        None => label.to_string(),
    }
}

fn truncate_body(message: &str) -> String {
    if message.len() <= NOTICE_BODY_LIMIT {
        return message.to_string();
    }
    let mut end = NOTICE_BODY_LIMIT;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n…(trimmed, full result in the finished session's event log)…",
        &message[..end]
    )
}

/// the daemon's half of once-notify: a finish whose CLI died between marking
/// and notifying, or a backstop mark, still reaches its parent. `Ok` means
/// notified or nobody left to notify (the caller marks it); `Err` means retry
/// on a later sweep. durable mail only — the parent's idle nudge presents
/// held mail, so the sweep never injects live turns into a session.
pub(crate) fn daemon_complete_finish_notify(record: &SessionRecord) -> Result<()> {
    let notified = notice_parent(record);
    let Some(parent_id) = notified.as_deref() else {
        return Ok(());
    };
    let Ok(recipient) = crate::commands::handoff::resolve_recipient(parent_id) else {
        return Ok(());
    };
    let notice = daemon_finish_notice(record);
    let key = finish_notice_key(&record.id, &notice);
    let events = crate::events::read_all(&record.events_path).unwrap_or_default();
    if startup_failure_reason(record, &events).is_some() {
        crate::commands::handoff::deliver_notice(
            &recipient,
            &record.id,
            &notice,
            Some(&key),
            crate::mailbox::NoticeDelivery::Routine,
        )?;
        return Ok(());
    }
    // the mute is the parent's, set any time before this sweep: read it fresh.
    if !crate::tasks::board::is_blocker(&notice, Some(&key))
        && crate::session::load_record(&record.id).map_or(record.finish_notice_muted, |current| {
            current.finish_notice_muted
        })
    {
        return Ok(());
    }
    crate::commands::handoff::deliver_handoff_mail(&recipient, &record.id, &notice, Some(&key))?;
    Ok(())
}

/// A provisional backstop notice can be withdrawn during the grace window.
/// Deliver the correction durably so the parent sees it even when asleep;
/// the worker's later real finish uses a new mark and reaches it separately.
pub(crate) fn daemon_notify_backstop_withdrawn(
    record: &SessionRecord,
    finished_at_ms: u64,
) -> Result<()> {
    let notified = notice_parent(record);
    let Some(parent_id) = notified.as_deref() else {
        return Ok(());
    };
    let Ok(recipient) = crate::commands::handoff::resolve_recipient(parent_id) else {
        return Ok(());
    };
    if record.finish_notice_muted {
        return Ok(());
    }
    let name = record.slug.as_deref().unwrap_or(record.id.as_str());
    let notice = format!(
        "[team-machine] {name} is still working\nThe automatic finish notice was withdrawn after new activity. Wait for this session's own finish result."
    );
    crate::commands::handoff::deliver_handoff_mail(
        &recipient,
        &record.id,
        &notice,
        Some(&format!("finish-withdrawn:{}:{finished_at_ms}", record.id)),
    )?;
    Ok(())
}

/// The newest turn's failure reason, when that turn failed: a worker whose
/// model call died is otherwise indistinguishable from one that went quiet.
fn failed_turn_reason(events: &[crate::events::Event]) -> Option<String> {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            crate::events::Event::TurnEnd { status, error, .. } => {
                Some((*status == crate::events::TurnStatus::Errored).then(|| {
                    error
                        .clone()
                        .unwrap_or_else(|| "no reason reported".to_string())
                }))
            }
            _ => None,
        })
        .flatten()
}

fn is_session_limit_wedge(
    wedge: &crate::session::ProviderLimitWedge,
    record: &crate::session::SessionRecord,
    now_ms: u64,
) -> bool {
    let lower = wedge.reason.to_ascii_lowercase();
    if lower.contains("session limit") {
        return true;
    }
    if let Some(reset_at) = wedge.reset_at_ms
        && reset_at > now_ms
        && reset_at.saturating_sub(now_ms) <= 6 * 3600 * 1000
    {
        return true;
    }
    if let Some(account) = &record.launch_account
        && let Some(status) = crate::accounts::launch_account_status(account)
        && status == crate::accounts::AccountStatus::RateLimited
    {
        return true;
    }
    false
}

pub(crate) fn format_provider_limit_alert(
    wedge: &crate::session::ProviderLimitWedge,
    record: &crate::session::SessionRecord,
    now_ms: u64,
) -> (String, String) {
    let is_session = is_session_limit_wedge(wedge, record, now_ms);
    let limit_kind = if is_session {
        "a session limit"
    } else {
        "a hard limit"
    };
    let reset = wedge
        .reset_at_ms
        .map(|at| format!(" Reset: {}.", crate::timeutil::format_timestamp_utc(at)))
        .unwrap_or_default();
    let account = record
        .launch_account
        .as_ref()
        .and_then(|account| account.name.as_deref())
        .map(|account| format!(" account `{account}`"))
        .unwrap_or_default();
    let label = record
        .slug
        .as_deref()
        .map(|slug| format!("{slug} ({})", record.id))
        .unwrap_or_else(|| record.id.clone());
    let message = format!(
        "Worker {label} cannot continue because its provider{account} hit {limit_kind}.{reset} Incoming messages are queued until service resumes. Leave it held for the owner to reset the account; only the owner's permission or configured recovery moves it."
    );
    let title = if is_session {
        "Agent provider session limit reached".to_string()
    } else {
        "Agent provider limit reached".to_string()
    };
    (title, message)
}

/// One notice text, one delivery: the key is the session plus a digest of the
/// rendered notice, so the CLI, the backstop, the retry sweep and a resumed
/// worker finishing again with an unchanged result all key alike, and the
/// receiving daemon's mailbox (pending and consumed) accepts the text once.
fn finish_notice_key(session_id: &str, notice: &str) -> String {
    let digest = crate::federation::sha256_hex(notice.as_bytes());
    format!("finish:{session_id}:{}", &digest[..16])
}

/// the backstop's notice reuses the recorded result when the CLI wrote one
/// before dying mid-notify, and says so when the backstop marked the session
/// itself (no result was ever recorded). the backstop records its own
/// result-less mark first, so newest-first would always find that one and
/// claim nothing was recorded: prefer the newest mark that carries a result.
/// why this session failed to start, when its launch never delivered a prompt
fn startup_failure_reason<'a>(
    record: &'a SessionRecord,
    events: &'a [crate::events::Event],
) -> Option<&'a str> {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            crate::events::Event::Action {
                action: crate::events::SessionActionKind::Finish,
                detail: Some(detail),
                ..
            } if detail
                .get("startup_failure")
                .and_then(|value| value.as_bool())
                == Some(true) =>
            {
                detail.get("message").and_then(|value| value.as_str())
            }
            _ => None,
        })
        .or_else(|| {
            record.failed_to_start().then(|| {
                record
                    .exit_reason
                    .as_deref()
                    .unwrap_or("no reason recorded")
            })
        })
}

fn daemon_finish_notice(record: &SessionRecord) -> String {
    let name = record.slug.as_deref().unwrap_or(record.id.as_str());
    let events = crate::events::read_all(&record.events_path).unwrap_or_default();
    if let Some(reason) = startup_failure_reason(record, &events) {
        return format!(
            "[team-machine] {name} failed to start\n{reason}\ninspect with `tm show turns {}`",
            record.id
        );
    }
    let failed_turn = failed_turn_reason(&events);
    let marks: Vec<serde_json::Value> = events
        .into_iter()
        .rev()
        .filter_map(|event| match event {
            crate::events::Event::Action {
                action: crate::events::SessionActionKind::Finish,
                detail: Some(detail),
                ..
            } => Some(detail),
            _ => None,
        })
        .collect();
    let recorded = marks
        .iter()
        .find(|detail| {
            detail
                .get("message")
                .and_then(|message| message.as_str())
                .is_some_and(|message| !message.trim().is_empty())
                || detail
                    .get("handoff")
                    .and_then(|handoff| handoff.as_str())
                    .is_some_and(|handoff| !handoff.is_empty())
        })
        .or(marks.first())
        .cloned();
    let mut out = format!("[team-machine] {name} finished");
    if let Some(detail) = recorded.as_ref()
        && let Some(handoff) = detail
            .get("handoff")
            .and_then(|h| h.as_str())
            .filter(|h| !h.is_empty())
    {
        out.push_str(&format!(" (handoff: {handoff})"));
    }
    out.push('\n');
    out.push_str(&finish_result_body(
        recorded
            .as_ref()
            .and_then(|detail| detail.get("message"))
            .and_then(|m| m.as_str()),
        recorded
            .as_ref()
            .and_then(|detail| detail.get("handoff_content"))
            .and_then(|h| h.as_str()),
        || match failed_turn {
            Some(reason) => format!(
                "(no result recorded; its last turn failed: {reason}; marked by the finish backstop)"
            ),
            None => no_result_body(record, "(no result recorded; marked by the finish backstop)"),
        },
    ));
    out.push_str(&format!(
        "\nsession resumable with `tm session resume {}`",
        record.id
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> SessionRecord {
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            id: "r551".to_string(),
            machine_id: None,
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: 0,
            command: Vec::new(),
            cwd: String::new(),
            scope: String::new(),
            harness: crate::harness::Harness::Shell,
            kind: crate::session::SessionKind::Worker,
            headless: true,
            wrapper_protocol_version: None,
            build_sha_short: None,
            build_dirty: false,
            agent: None,
            permissions: None,
            permission_override: None,
            authorization_token_hash: None,
            runner: None,
            runner_mode: None,
            runner_options: std::collections::BTreeMap::new(),
            runner_schema: None,
            agent_commands: Vec::new(),
            config_revision: None,
            launch_receipt: None,
            config_context: None,
            lifecycle_managed: false,
            roster_hidden: Some(false),
            team_run_id: None,
            parent_id: Some("p1".to_string()),
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: crate::state::State::Idle,
            input_ready_at_ms: None,
            awaiting_answer: false,
            pending_question: None,
            provider_limit_wedge: None,
            awaiting_since_ms: None,
            latest_summary: None,
            activity_status: None,
            last_action: None,
            last_action_ts_ms: None,
            last_agent_message_ts_ms: None,
            title: None,
            slug: Some("port-legacy-tests".to_string()),
            slug_pinned: true,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 0,
            last_state_change_ms: 0,
            socket_path: std::path::PathBuf::new(),
            pty_log_path: std::path::PathBuf::new(),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: std::path::PathBuf::new(),
            summary_path: std::path::PathBuf::new(),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: std::collections::BTreeMap::new(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_notice_muted: false,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    #[test]
    fn finish_preserves_owner_lifecycle_and_cancels_its_waits() {
        {
            let agent = crate::events::ActionActor::agent_session("caller");
            let mut root = record();
            root.parent_id = None;
            assert!(check_finish_ownership(&root, &agent).is_err());
            assert!(check_finish_ownership(&record(), &agent).is_ok());
            root.spawner_id = Some("independent-launcher".to_string());
            assert!(check_finish_ownership(&root, &agent).is_ok());
            root.spawner_id = None;
            root.lifecycle_managed = true;
            assert!(check_finish_ownership(&root, &agent).is_ok());
            root.lifecycle_managed = false;
            let human = crate::events::ActionActor::from(test_actor(
                crate::authorization::ActorKind::LocalCli,
                "operator",
            ));
            assert!(check_finish_ownership(&root, &human).is_ok());
        }

        {
            let mut env = crate::test_env::EnvGuard::temp_state_home();
            env.0.remove_var("TM_SESSION");
            env.0.remove_var("TM_TOKEN");
            let dir = env.1.path().to_path_buf();
            finish_test_permissions(&dir);
            let (mut record, _guard) = crate::session::create_record_full(
                format!("ab-wedge-finish-{}", std::process::id()),
                std::process::id(),
                &["claude".into()],
                dir,
                "wedge-finish".into(),
                crate::harness::Harness::Claude,
                crate::session::SessionKind::Worker,
                crate::session::SessionBinding {
                    permissions: Some("global:worker".into()),
                    ..Default::default()
                },
                Some("ab-parent".into()),
            )
            .unwrap();
            record.headless = true;
            record.state = crate::state::State::LimitWedged;
            record.provider_limit_wedge = Some(crate::session::ProviderLimitWedge {
                provider_event: true,
                detected_at_ms: 100,
                reason: "[Usage limit reached; a short grace allowance remains.]".into(),
                reset_at_ms: None,
            });
            crate::session::write_record(&record).unwrap();

            let error = run_finish(FinishRequest {
                session: Some(record.id.clone()),
                message: Some("stopped on usage limit".into()),
                handoff: None,
                grace: None,
                force: false,
                caller: Some(crate::events::ActionActor::agent_session(&record.id)),
            })
            .expect_err("self-finish while limit-wedged must be refused");
            assert!(error.to_string().contains("usage limit"), "{error}");
            let kept = crate::session::load_record(&record.id).unwrap();
            assert!(kept.finished_at_ms.is_none());
            assert!(kept.finish_refusal.is_none());
        }
    }

    fn finish_test_permissions(home: &std::path::Path) {
        crate::test_env::seed_sweeper_parent(home);
        let permissions_dir = home.join("config/permissions");
        std::fs::create_dir_all(&permissions_dir).expect("create permissions dir");
        std::fs::write(
            permissions_dir.join("worker.yaml"),
            r#"schema: 1
delegable_to_repository: true
grants:
  - action: account.read
    scope: network
  - action: cloud.read
    scope: network
  - action: fleet.observe
    scope: network
  - action: notification.send
    scope: network
  - action: session.content.read
    scope: network
  - action: session.control
    scope: network
  - action: session.send
    scope: network
  - action: session.summary.read
    scope: network
  - action: task.read
    scope: network
  - action: workspace.read
    scope: network
"#,
        )
        .expect("write worker.yaml");
        let principals_dir = home.join("config/principals");
        std::fs::create_dir_all(&principals_dir).expect("create principals dir");
        std::fs::write(
            principals_dir.join("default.yaml"),
            "schema: 1\nkind: local_cli\npermissions: global:worker\n",
        )
        .expect("write default.yaml");
    }

    #[test]
    fn finish_cancels_targeted_wait_jobs() {
        let (mut env, _home) = crate::test_env::EnvGuard::temp_state_home();
        env.remove_var("TM_SESSION");
        env.remove_var("TM_TOKEN");

        finish_test_permissions(_home.path());

        let mut rec = record();
        rec.id = "s-fin-test".to_string();
        rec.scope = "finish-test".to_string();
        rec.state = crate::state::State::Running;
        rec.started_at_ms = session::now_ms() - 6_000;
        let paths = crate::paths::session_record_paths(&rec.scope, &rec.id).unwrap();
        rec.socket_path = paths.socket;
        rec.events_path = paths.events;
        crate::session::write_record(&rec).expect("write record");
        let listener = crate::test_env::live_socket(&rec.socket_path);

        let job_target = crate::commands::wait::WaitJob {
            id: "w-fin-target".to_string(),
            command: "sleep 100".to_string(),
            cwd: "/".to_string(),
            label: None,
            message: None,
            session: Some("s-fin-test".to_string()),
            started_at_ms: session::now_ms(),
            timeout_ms: 60_000,
            wall_timeout_ms: None,
            state: crate::commands::wait::WaitState::Running,
            pid: None,
            pid_started_ms: None,
            supervisor_pid: None,
            supervisor_started_ms: None,
            supervisor_armed_at_ms: None,
            exit_code: None,
            signal: None,
            signal_name: None,
            finished_at_ms: None,
            wake: None,
            read_bytes: None,
            wake_pending: false,
            recovery: None,
            progress_at_ms: None,
            observed_at_ms: None,
            observed_summary: None,
            remote_commands: Vec::new(),
        };
        crate::commands::wait::store_job(&job_target).expect("store target job");

        // a human-started conversation must survive the agent's turn-end finish.
        let parent = rec.parent_id.take();
        session::write_record(&rec).unwrap();
        let error = run_finish(FinishRequest {
            session: Some(rec.id.clone()),
            message: Some("turn complete".to_string()),
            handoff: None,
            grace: Some("0s".to_string()),
            force: false,
            caller: Some(crate::events::ActionActor::agent_session(&rec.id)),
        })
        .expect_err("an agent cannot finish a human-started session");
        assert!(error.to_string().contains("human-started"), "{error}");
        let retained = session::load_record(&rec.id).unwrap();
        assert!(retained.finished_at_ms.is_none());
        assert!(retained.finish_grace_ms.is_none());
        assert!(
            !rec.events_path.exists(),
            "refusal must not record a finish"
        );
        assert_eq!(
            crate::commands::wait::load_job("w-fin-target")
                .unwrap()
                .state,
            crate::commands::wait::WaitState::Running
        );
        rec.parent_id = parent;
        session::write_record(&rec).unwrap();

        let job_other = crate::commands::wait::WaitJob {
            id: "w-fin-other".to_string(),
            command: "sleep 200".to_string(),
            cwd: "/".to_string(),
            label: None,
            message: None,
            session: Some("s-other".to_string()),
            // past check-in grace, so liveness comes from the child alone.
            started_at_ms: session::now_ms() - 31_000,
            timeout_ms: 60_000,
            wall_timeout_ms: None,
            state: crate::commands::wait::WaitState::Running,
            pid: Some(std::process::id()),
            pid_started_ms: None,
            supervisor_pid: None,
            supervisor_started_ms: None,
            supervisor_armed_at_ms: None,
            exit_code: None,
            signal: None,
            signal_name: None,
            finished_at_ms: None,
            wake: None,
            read_bytes: None,
            wake_pending: false,
            recovery: None,
            progress_at_ms: None,
            observed_at_ms: None,
            observed_summary: None,
            remote_commands: Vec::new(),
        };
        crate::commands::wait::store_job(&job_other).expect("store other job");

        let handoff_path = _home.path().join("handoff.md");
        let error = run_finish(FinishRequest {
            session: Some(rec.id.clone()),
            message: None,
            handoff: Some(handoff_path.to_string_lossy().into_owned()),
            grace: None,
            force: false,
            caller: None,
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("nothing was finished"));
        assert!(
            session::load_record(&rec.id)
                .unwrap()
                .finished_at_ms
                .is_none()
        );
        assert_eq!(
            crate::commands::wait::load_job("w-fin-target")
                .unwrap()
                .state,
            crate::commands::wait::WaitState::Running
        );
        std::fs::write(&handoff_path, "landed fix; deploy owner: rsi").unwrap();
        run_finish(FinishRequest {
            session: Some("s-fin-test".to_string()),
            message: Some("done".to_string()),
            handoff: Some(handoff_path.to_string_lossy().into_owned()),
            grace: None,
            force: false,
            caller: None,
        })
        .expect("run_finish");
        std::fs::remove_file(&handoff_path).unwrap();
        let completed = session::load_record(&rec.id).unwrap();
        assert!(completed.finished_at_ms.is_some());
        // the record carries the handoff itself, readable after the file is gone
        assert_eq!(
            completed.finish_result.as_deref(),
            Some("landed fix; deploy owner: rsi")
        );
        let notice = daemon_finish_notice(&completed);
        assert!(notice.contains("done"));
        assert!(notice.contains("landed fix; deploy owner: rsi"));

        let target_job = crate::commands::wait::load_job("w-fin-target").expect("load target");
        assert_eq!(
            target_job.state,
            crate::commands::wait::WaitState::Cancelled
        );

        let other_job = crate::commands::wait::load_job("w-fin-other").expect("load other");
        assert_eq!(other_job.state, crate::commands::wait::WaitState::Running);
        crate::test_env::close_socket(&rec.socket_path);
        listener.join().unwrap();
    }

    fn test_actor(kind: crate::authorization::ActorKind, id: &str) -> crate::authorization::Actor {
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: crate::authorization::ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind,
            id: id.to_string(),
            grants: Vec::new(),
            issued_at_ms: 0,
            expires_at_ms: u64::MAX,
            machine_id: None,
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }
}
