use std::time::{Duration, Instant};

use serde_json::{Value, json};

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const RETRY_WINDOW: Duration = Duration::from_secs(60 * 60);
const START_GRACE: Duration = Duration::from_secs(5);
const ROUTING_TIMEOUT: &str = "workspace routing discovery timed out";

#[derive(Default)]
pub(super) struct WakeRecovery {
    opted_out: bool,
    attempt: Option<Attempt>,
    scheduled: Option<Scheduled>,
    internal_request_id: Option<String>,
    start_grace_until: Option<Instant>,
}

struct Attempt {
    request_id: String,
    turn_id: Option<String>,
    started: bool,
    accepted: bool,
    client_id: Option<String>,
    prompt_recorded: bool,
    retry_delay: Duration,
    retry_until: Option<Instant>,
}

struct Scheduled {
    turn_id: String,
    due: Instant,
    next_delay: Duration,
    until: Instant,
}

impl WakeRecovery {
    pub(super) fn cancel(&mut self) {
        self.attempt = None;
        self.scheduled = None;
    }

    pub(super) fn observe_client(&mut self, frame: &Value, thread_id: Option<&str>) {
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            return;
        };
        if method == "initialize" {
            self.opted_out = frame
                .pointer("/params/capabilities/optOutNotificationMethods")
                .and_then(Value::as_array)
                .is_some_and(|methods| !methods.is_empty());
        }
        if matches!(
            method,
            "account/login/start"
                | "account/logout"
                | "accountSession/switch"
                | "config/value/write"
                | "config/batchWrite"
                | "thread/start"
                | "thread/resume"
                | "thread/fork"
        ) || thread_id.is_some()
            && frame.pointer("/params/threadId").and_then(Value::as_str) == thread_id
            && (method.starts_with("turn/")
                || method.starts_with("thread/queue/")
                || matches!(
                    method,
                    "thread/settings/update"
                        | "thread/compact/start"
                        | "thread/rollback"
                        | "thread/unsubscribe"
                        | "thread/archive"
                        | "thread/delete"
                        | "review/start"
                ))
        {
            self.cancel();
        }
    }

    pub(super) fn track(&mut self, request_id: &str, client_id: &str) {
        if !self.opted_out {
            self.attempt = Some(Attempt {
                request_id: request_id.to_string(),
                turn_id: None,
                started: false,
                accepted: false,
                client_id: Some(client_id.to_string()),
                prompt_recorded: false,
                retry_delay: FIRST_RETRY_DELAY,
                retry_until: None,
            });
        }
    }

    /// Returns true for a response to an internal continuation.
    pub(super) fn observe_server(&mut self, frame: &Value, own_thread: bool) -> bool {
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            let id = frame.get("id").and_then(Value::as_str);
            let internal = id.is_some() && id == self.internal_request_id.as_deref();
            if internal {
                self.internal_request_id = None;
                if frame.get("error").is_some() {
                    self.start_grace_until = None;
                }
            }
            if self
                .attempt
                .as_ref()
                .is_some_and(|attempt| id == Some(attempt.request_id.as_str()))
                && let Some(mut attempt) = self.attempt.take()
                && let Some(turn_id) = frame.pointer("/result/turn/id").and_then(Value::as_str)
                && attempt.matches(turn_id)
            {
                attempt.accepted = true;
                attempt.turn_id.get_or_insert_with(|| turn_id.to_string());
                self.attempt = Some(attempt);
            }
            return internal;
        };

        if method == "account/updated"
            || own_thread
                && matches!(
                    method,
                    "thread/settings/updated"
                        | "thread/closed"
                        | "thread/archived"
                        | "thread/deleted"
                        | "thread/reverted"
                        | "thread/compacted"
                        | "thread/queue/changed"
                        | "model/rerouted"
                )
        {
            self.cancel();
        }
        if !own_thread {
            return false;
        }
        if method == "turn/started" {
            self.start_grace_until = None;
            self.scheduled = None;
            if let Some(attempt) = &mut self.attempt {
                match frame.pointer("/params/turn/id").and_then(Value::as_str) {
                    Some(turn_id) if attempt.matches(turn_id) && !attempt.started => {
                        attempt.started = true;
                        attempt.turn_id.get_or_insert_with(|| turn_id.to_string());
                    }
                    _ => self.cancel(),
                }
            }
        }
        let Some(attempt) = &mut self.attempt else {
            return false;
        };
        if method == "turn/completed" {
            let turn = &frame["params"]["turn"];
            let turn_id = turn.get("id").and_then(Value::as_str);
            if turn_id.is_none() || turn_id != attempt.turn_id.as_deref() {
                return false;
            }
            let attempt = self.attempt.take().expect("matching wake attempt");
            if attempt.accepted
                && attempt.started
                && attempt.prompt_recorded
                && turn["status"] == "failed"
                && turn.pointer("/error/message").and_then(Value::as_str) == Some(ROUTING_TIMEOUT)
                && turn
                    .get("items")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            {
                let now = Instant::now();
                let until = attempt.retry_until.unwrap_or(now + RETRY_WINDOW);
                let due = now + attempt.retry_delay;
                if due < until {
                    self.scheduled = Some(Scheduled {
                        turn_id: attempt.turn_id.expect("completed wake has an id"),
                        due,
                        next_delay: (attempt.retry_delay * 2).min(MAX_RETRY_DELAY),
                        until,
                    });
                }
            }
        } else if frame
            .pointer("/params/turnId")
            .and_then(Value::as_str)
            .is_none()
            && (method.starts_with("hook/")
                || method.starts_with("item/")
                || method == "mcpServer/elicitation/request")
        {
            self.cancel();
        } else if let Some(turn_id) = frame.pointer("/params/turnId").and_then(Value::as_str)
            && attempt.matches(turn_id)
        {
            match method {
                "error" => {}
                "item/started" | "item/completed"
                    if frame.pointer("/params/item/type").and_then(Value::as_str)
                        == Some("userMessage")
                        && attempt.client_id.as_deref().is_some_and(|client_id| {
                            frame
                                .pointer("/params/item/clientId")
                                .and_then(Value::as_str)
                                == Some(client_id)
                        }) =>
                {
                    if method == "item/completed" {
                        attempt.prompt_recorded = true;
                    }
                }
                // turn/completed only contains a summary. observe tool requests,
                // hooks and model output here even if the turn later fails at routing.
                _ => self.cancel(),
            }
        }
        false
    }

    pub(super) fn awaiting_start(&self, now: Instant) -> bool {
        self.start_grace_until.is_some_and(|until| now < until)
    }

    pub(super) fn continuation(
        &mut self,
        thread_id: &str,
        now: Instant,
        can_start: impl FnOnce() -> bool,
        request_id: impl FnOnce() -> String,
    ) -> Option<String> {
        if self.internal_request_id.is_some()
            || self.scheduled.as_ref().is_none_or(|retry| retry.due > now)
        {
            return None;
        }
        let mut retry = self.scheduled.take().expect("due wake continuation");
        if now >= retry.until {
            return None;
        }
        if !can_start() {
            retry.due = (now + MAX_RETRY_DELAY).min(retry.until);
            self.scheduled = Some(retry);
            return None;
        }
        let request_id = request_id();
        // codex has already recorded the input. an empty turn uses that history
        // without delivering the mailbox row or running its prompt hooks again.
        let request = json!({
            "id": request_id,
            "method": "turn/start",
            "params": { "threadId": thread_id, "input": [], "parentTurnId": retry.turn_id }
        });
        self.attempt = Some(Attempt {
            request_id: request_id.clone(),
            turn_id: None,
            started: false,
            accepted: false,
            client_id: None,
            prompt_recorded: true,
            retry_delay: retry.next_delay,
            retry_until: Some(retry.until),
        });
        self.internal_request_id = Some(request_id);
        self.start_grace_until = Some(now + START_GRACE);
        Some(request.to_string())
    }
}

impl Attempt {
    fn matches(&self, turn_id: &str) -> bool {
        self.turn_id.as_deref().is_none_or(|id| id == turn_id)
    }
}
