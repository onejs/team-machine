//! turn bookkeeping shared by the native adapters. a Team Machine-local `turn_id` (`turn-<session>-<counter>`) groups a prompt, the response and its close; the harness's own id rides as `native_turn_id`. transport-agnostic: it only mints and threads ids.

pub struct TurnTracker {
    session_id: String,
    /// unique across incarnations: a reused session id restarts the counter at one.
    incarnation: String,
    counter: u64,
    current: Option<String>,
    /// kept after close so a trailing drain still attributes its rows to this turn.
    last_turn_id: Option<String>,
}

impl TurnTracker {
    /// one session id spans every incarnation, and each tracker counts from one, so ids collided in the events log and the turns projection merged them. unit tests keep untagged ids.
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

    pub fn open(&mut self, _native: Option<&str>) -> (String, Option<String>) {
        self.counter += 1;
        let turn_id = self.turn_id(self.counter);
        let previous = self.current.replace(turn_id.clone());
        self.last_turn_id = Some(turn_id.clone());
        (turn_id, previous)
    }

    pub fn close(&mut self) -> Option<String> {
        self.current.take()
    }

    pub fn current(&self) -> Option<String> {
        self.current.clone()
    }

    pub fn current_or_last(&self) -> Option<String> {
        self.current().or_else(|| self.last_turn_id.clone())
    }

    /// claude writes a prompt to its transcript before the hook that opens its turn fires, so a prompt read while no turn is open belongs to this id.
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
