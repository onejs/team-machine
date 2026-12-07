//! held mail riding a typed prompt as hook context, shared by the claude and muse bridges.
//!
//! The claim is the one `serve.rs` takes for every other submitted prompt
//! ([`mailbox::claim_ride_along`]): only an entirely held queue rides, and the
//! rows stay claimed until the harness's own log shows them recorded, then go
//! back to the queue if it never does.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::mailbox;

/// Longest context a hook passes through whole; an oversized queue stays held
/// for the next `tm send` or idle nudge instead of riding half-read.
const RIDE_CONTEXT_MAX_CHARS: usize = 9_000;

/// How long claimed mail waits for the harness to record it before it goes back
/// to the queue.
pub(super) const RIDE_CONFIRM_WINDOW: Duration = Duration::from_secs(45);

pub(super) struct ClaimedMail {
    pub rows: Vec<mailbox::Message>,
    pub context: String,
}

/// Claim the session's held mail for a submitted prompt, or `None` when
/// nothing rides or the context is too large to carry.
pub(super) fn claim_held_mail(scope: &str, session_id: &str, harness: &str) -> Option<ClaimedMail> {
    let now = crate::events::now_ms();
    // a failed claim must not hold up the person's turn.
    let rows = mailbox::claim_ride_along(scope, session_id, now, mailbox::RIDE_ALONG_MARGIN_MS)
        .unwrap_or_default();
    if rows.is_empty() {
        return None;
    }
    let context =
        crate::mail_nudge::mail_nudge_text(&rows, now, crate::control::team_machine_source_ref);
    if context.chars().count() > RIDE_CONTEXT_MAX_CHARS {
        restore_claimed_mail(scope, session_id, &rows, harness);
        return None;
    }
    Some(ClaimedMail { rows, context })
}

pub(super) fn restore_claimed_mail(
    scope: &str,
    session_id: &str,
    rows: &[mailbox::Message],
    harness: &str,
) {
    if let Err(error) = mailbox::restore_claimed(scope, session_id, rows) {
        crate::note!(
            "mail riding a {harness} prompt could not be restored: {error:#}; it is in consumed/"
        );
    }
}

pub(super) trait PendingRide {
    /// Whether the harness has recorded this ride in its log.
    fn recorded(&mut self) -> bool;
    fn restore(&self);
    fn deadline(&self) -> Instant;
}

/// The rides awaiting the harness log, settled by the bridge's worker.
pub(super) struct Rides<R> {
    pending: Mutex<Vec<R>>,
    /// one settler at a time, so a closing settle never finds the queue
    /// emptied by the worker's settle in progress. `add` takes only `pending`
    /// and never waits behind log reads.
    settling: Mutex<()>,
}

impl<R> Default for Rides<R> {
    fn default() -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            settling: Mutex::new(()),
        }
    }
}

impl<R: PendingRide> Rides<R> {
    pub(super) fn add(&self, ride: R) {
        self.pending.lock().expect("mail rides poisoned").push(ride);
    }

    /// Drop the rides the harness has recorded and restore those whose window has
    /// passed, or all unrecorded ones when `closing`: the bridge ends with
    /// nobody left to confirm them.
    pub(super) fn settle(&self, closing: bool) {
        let _settling = self.settling.lock().expect("mail rides poisoned");
        let mut rides = std::mem::take(&mut *self.pending.lock().expect("mail rides poisoned"));
        if rides.is_empty() {
            return;
        }
        rides.retain_mut(|ride| {
            if ride.recorded() {
                return false;
            }
            if !closing && Instant::now() < ride.deadline() {
                return true;
            }
            ride.restore();
            false
        });
        self.pending
            .lock()
            .expect("mail rides poisoned")
            .extend(rides);
    }
}
