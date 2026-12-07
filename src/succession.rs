//! committed agent succession: one durable link from a retired run to the run
//! that replaced it.
//!
//! A respawn keeps the agent's slug and hands its children, tasks, worktrees,
//! waits and mail to a successor with a new canonical id. The predecessor's
//! record keeps that link, so the original id remains the durable identity of
//! the one agent while the newest incarnation is what every operational
//! command reaches. Exact access is deliberately separate: logs, transcripts,
//! attribution, exit cleanup and source custody keep reading the physical run.

use anyhow::{Result, bail};

use crate::session::{self, SessionRecord};

/// A chain longer than this is corrupt; ordinary agents succeed two or three
/// times over a long life.
const MAX_HOPS: usize = 64;

fn committed_link(record: &SessionRecord) -> Option<&str> {
    record
        .successor_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// The current incarnation an operational reference names.
///
/// Follows committed successor links from `id` to the newest run. A link is
/// committed only after custody settled, so its presence is proof of the
/// transition; a link whose target has ended stays the current run and never
/// falls back to an earlier one. A cycle or an overlong chain refuses control
/// instead of guessing.
pub fn current(id: &str) -> Result<String> {
    let mut current = id.to_string();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..MAX_HOPS {
        if !seen.insert(current.clone()) {
            bail!(
                "succession links for `{id}` form a cycle at `{current}`; refusing to resolve a current run"
            );
        }
        // A missing record is not a link: the id may belong to another machine
        // or to an archive this host cannot read, and the caller's own lookup
        // reports that.
        let Ok(record) = session::load_record(&current) else {
            return Ok(current);
        };
        match committed_link(&record) {
            Some(next) => current = next.to_string(),
            None => return Ok(current),
        }
    }
    bail!(
        "succession chain from `{id}` is longer than {MAX_HOPS} runs; refusing to resolve a current run"
    )
}

/// [`current`] for callers whose failure mode is reporting, not refusing.
pub fn current_or_self(id: &str) -> String {
    current(id).unwrap_or_else(|_| id.to_string())
}

/// Whether `predecessor`'s committed transition names `successor`, so a caller
/// that still holds the launch result can skip repeating custody and
/// retirement the daemon executor already finished.
pub fn is_committed(predecessor: &str, successor: &str) -> bool {
    crate::session::load_record(predecessor)
        .ok()
        .and_then(|record| record.successor_id)
        .is_some_and(|committed| committed == successor)
}

/// Refuse an explicit resume that would revive a superseded run beside the one
/// that replaced it. The current run is named so the caller resumes that.
///
/// A committed link is the transition even after its successor exits, and a
/// custody-confirmed respawn receipt is the same transition before the link
/// exists, so the walk follows both through exited direct successors to the
/// current run. A live unended replacement refuses the same way; an unreadable
/// receipt refuses too, since it may hide one. This is the old-id resume
/// regression (`t-mvt7jvko-mvd0`): resuming the superseded run created a
/// second live copy of the same agent.
pub fn refuse_resume_of_superseded(record: &SessionRecord) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    seen.insert(record.id.clone());
    let mut current = record.clone();
    let mut hops: Vec<String> = Vec::new();
    for _ in 0..=MAX_HOPS {
        if let Some(successor) = committed_link(&current) {
            let successor = successor.to_string();
            if !seen.insert(successor.clone()) {
                bail!(
                    "succession links for `{}` form a cycle at `{successor}`; refusing to resume it beside a possible second copy",
                    record.id
                );
            }
            hops.push(successor.clone());
            match session::load_record(&successor) {
                Ok(next) => {
                    current = next;
                    continue;
                }
                // A remote or cross-host successor has no local record on this
                // machine; stop the walk here so the refusal still names it.
                Err(error) if error.is::<session::SessionNotFound>() => break,
                Err(error) => bail!(
                    "session `{}` handed off to successor `{successor}`, which is unreadable ({error:#}); refusing to resume it beside a possible second copy",
                    record.id
                ),
            }
        }
        match crate::commands::respawn::confirmed_successor_of(&current) {
            Ok(Some(successor)) => {
                if !seen.insert(successor.clone()) {
                    bail!(
                        "succession receipts for `{}` form a cycle at `{successor}`; refusing to resume it beside a possible second copy",
                        record.id
                    );
                }
                hops.push(successor.clone());
                match session::load_record(&successor) {
                    Ok(next) => {
                        current = next;
                        continue;
                    }
                    Err(error) if error.is::<session::SessionNotFound>() => break,
                    Err(error) => bail!(
                        "session `{}` was replaced by `{successor}`, which is unreadable ({error:#}); refusing to resume it beside a possible second copy",
                        record.id
                    ),
                }
            }
            Ok(None) => {}
            Err(error) => bail!(
                "could not rule out a successor of session `{}` ({error:#}); refusing to resume it beside a possible second copy",
                record.id
            ),
        }
        match crate::commands::respawn::unended_replacement_of(&current) {
            Ok(Some(successor)) => {
                hops.push(successor.clone());
                break;
            }
            Ok(None) => break,
            Err(error) => bail!(
                "could not rule out a live successor of session `{}` ({error:#}); refusing to resume it beside a possible second copy",
                record.id
            ),
        }
    }
    if hops.len() > MAX_HOPS {
        bail!(
            "succession chain from `{}` is longer than {MAX_HOPS} runs; refusing to resume it beside a possible second copy",
            record.id
        );
    }
    let Some(current_run) = hops.last() else {
        return Ok(());
    };
    if hops.len() == 1 {
        let successor = current_run;
        if committed_link(record).is_some() {
            bail!(
                "session `{}` handed off to successor `{successor}`; resume the current run with `tm session resume {successor}` (its history is the same agent's, and its exact predecessor record stays readable)",
                record.id
            );
        }
        bail!(
            "session `{}` was replaced by `{successor}`, which is still current; resume that run with `tm session resume {successor}` instead of reviving the old one beside it",
            record.id
        );
    }
    bail!(
        "session `{}` handed off through {} successions to current run `{current_run}`; resume that run with `tm session resume {current_run}` instead of reviving the old one beside it",
        record.id,
        hops.len()
    );
}
