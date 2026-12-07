//! Shared conversation-turn bookkeeping for the native adapters (W1a).
//!
//! Every harness groups its activity into *turns* — a user prompt, the
//! agent's tool calls and prose in response, and a close. The grouping
//! handle is a Team Machine-local `turn_id` of the form
//! `turn-<session>-<counter>`; the harness's own identifier (claude has
//! none, codex has `turnId`, opencode has a message id) rides alongside as
//! `native_turn_id`.
//!
//! The tracker is transport-agnostic: it only mints and threads ids. The
//! transport decides the [`crate::events::TurnTrigger`] /
//! [`crate::events::TurnStatus`] and emits the rows into the sink.

/// Per-session turn bookkeeping. Not thread-safe on its own — callers wrap
/// it in a mutex when a listener thread drives it (see claude's bridge).
pub struct TurnTracker {
    session_id: String,
    /// this tracker's birth, so ids stay unique when a reused session id
    /// (the coordinator, a respawned agent) starts counting from one again.
    incarnation: String,
    counter: u64,
    current: Option<String>,
    /// The most recently opened turn id, retained after the turn closes so
    /// a trailing drain (claude's `Stop`-race transcript re-read) can still
    /// attribute the last rows to the turn they belong to.
    last_turn_id: Option<String>,
}

impl TurnTracker {
    /// One session id spans every incarnation of a respawned or relaunched
    /// session, and each tracker counts from one, so `turn-coordinator-17`
    /// was minted 25 times into one events log and the turns projection
    /// merged them (t-mv3yml2q). Unit tests keep untagged ids.
    pub fn new(session_id: &str) -> Self {
        #[cfg(not(test))]
        let incarnation = radix36(crate::session::now_ms());
        #[cfg(test)]
        let incarnation = String::new();
        Self::with_incarnation(session_id, incarnation)
    }

    pub(crate) fn with_incarnation(session_id: &str, incarnation: String) -> Self {
        TurnTracker {
            session_id: session_id.to_string(),
            incarnation,
            counter: 0,
            current: None,
            last_turn_id: None,
        }
    }

    /// Open a fresh turn unconditionally, closing any previous one. Used by
    /// sources with an explicit open signal (claude `UserPromptSubmit`,
    /// opencode `chat.message`). Returns `(new_turn_id, previous_turn_id)`
    /// — the caller emits `TurnStart` for the new id and `TurnEnd` for the
    /// previous one if present.
    pub fn open(&mut self, _native: Option<&str>) -> (String, Option<String>) {
        self.counter += 1;
        let turn_id = self.turn_id(self.counter);
        let previous = self.current.replace(turn_id.clone());
        self.last_turn_id = Some(turn_id.clone());
        (turn_id, previous)
    }

    /// Close the current turn, returning its id (for a `TurnEnd`).
    pub fn close(&mut self) -> Option<String> {
        self.current.take()
    }

    /// The currently-open turn id, if any. Activity rows carry this as
    /// their `turn_id`.
    pub fn current(&self) -> Option<String> {
        self.current.clone()
    }

    /// The current turn if one is open, else the most recently closed turn.
    /// Used by trailing drains that run after a turn has been closed but
    /// still belong to it.
    pub fn current_or_last(&self) -> Option<String> {
        self.current().or_else(|| self.last_turn_id.clone())
    }

    /// The id the next [`Self::open`] will mint. Claude writes a prompt to its
    /// transcript before the `UserPromptSubmit` hook that opens its turn fires,
    /// so a prompt read while no turn is open belongs to this one.
    pub fn next_turn_id(&self) -> String {
        self.turn_id(self.counter + 1)
    }

    fn turn_id(&self, counter: u64) -> String {
        if self.incarnation.is_empty() {
            format!("turn-{}-{counter}", self.session_id)
        } else {
            format!("turn-{}-{}-{counter}", self.session_id, self.incarnation)
        }
    }
}

#[cfg(not(test))]
fn radix36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).expect("ascii digits")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incarnations_of_one_session_mint_distinct_turn_ids() {
        let mut first = TurnTracker::with_incarnation("coordinator", "a1".into());
        let mut second = TurnTracker::with_incarnation("coordinator", "b2".into());
        assert_eq!(first.next_turn_id(), "turn-coordinator-a1-1");
        assert_ne!(first.open(None).0, second.open(None).0);
    }
}
