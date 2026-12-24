use std::time::{Duration, Instant};

use serde_json::{Value, json};

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const RETRY_WINDOW: Duration = Duration::from_secs(60 * 60);
// Codex owns Retry-After for the actual HTTP request. Its terminal app-server
// notification has no structured Retry-After field. A second recovery layer must
// not race those native retries or spin on an overloaded model.
const OVERLOAD_FIRST_DELAY: Duration = Duration::from_secs(6 * 60);
const OVERLOAD_MAX_DELAY: Duration = Duration::from_secs(8 * 60);
const OVERLOAD_RETRY_WINDOW: Duration = Duration::from_secs(20 * 60);
const OVERLOAD_MAX_CONTINUATIONS: u8 = 2;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum RetryReason {
    Routing,
    Overload,
}

/// The protocol exposes upstream status on these variants, but not Retry-After.
/// Deliberately exclude mid-stream disconnection: it cannot prove no model work.
fn is_overload(error: &Value) -> bool {
    let info = &error["codexErrorInfo"];
    info.as_str() == Some("serverOverloaded")
        || [
            "httpConnectionFailed",
            "responseStreamConnectionFailed",
            "responseTooManyFailedAttempts",
        ]
        .iter()
        .any(|variant| {
            info.get(*variant)
                .and_then(|v| v["httpStatusCode"].as_u64())
                == Some(503)
        })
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
    allow_routing: bool,
    retry_reason: Option<RetryReason>,
    overload_continuations: u8,
}

struct Scheduled {
    turn_id: String,
    due: Instant,
    next_delay: Duration,
    until: Instant,
    allow_routing: bool,
    reason: RetryReason,
    overload_continuations: u8,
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

    pub(super) fn track(&mut self, request_id: &str, client_id: &str, allow_routing: bool) {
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
                allow_routing,
                retry_reason: None,
                overload_continuations: 0,
            });
        }
    }

    /// Returns true for a response to an internal continuation.
    pub(super) fn observe_server(&mut self, frame: &Value, own_thread: bool) -> bool {
        self.observe_server_at(frame, own_thread, Instant::now())
    }

    fn observe_server_at(&mut self, frame: &Value, own_thread: bool, now: Instant) -> bool {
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
                && turn
                    .get("items")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            {
                let reason = if is_overload(&turn["error"]) {
                    Some(RetryReason::Overload)
                } else if attempt.allow_routing
                    && turn.pointer("/error/message").and_then(Value::as_str)
                        == Some(ROUTING_TIMEOUT)
                {
                    Some(RetryReason::Routing)
                } else {
                    None
                };
                if let Some(reason) = reason {
                    // A continuation is only for a matching terminal, zero-work turn.
                    // Do not change recovery families or restart the budget mid-chain.
                    if attempt
                        .retry_reason
                        .is_some_and(|previous| previous != reason)
                    {
                        return false;
                    }
                    let (delay, max_delay, window, count) = match reason {
                        RetryReason::Routing => {
                            (attempt.retry_delay, MAX_RETRY_DELAY, RETRY_WINDOW, 0)
                        }
                        RetryReason::Overload => {
                            if attempt.overload_continuations >= OVERLOAD_MAX_CONTINUATIONS {
                                return false;
                            }
                            (
                                attempt.retry_delay.max(OVERLOAD_FIRST_DELAY),
                                OVERLOAD_MAX_DELAY,
                                OVERLOAD_RETRY_WINDOW,
                                attempt.overload_continuations + 1,
                            )
                        }
                    };
                    let until = attempt.retry_until.unwrap_or(now + window);
                    let due = now + delay;
                    if due < until {
                        self.scheduled = Some(Scheduled {
                            turn_id: attempt.turn_id.expect("completed wake has an id"),
                            due,
                            next_delay: (delay * 2).min(max_delay),
                            until,
                            allow_routing: attempt.allow_routing,
                            reason,
                            overload_continuations: count,
                        });
                    }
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
            allow_routing: retry.allow_routing,
            retry_reason: Some(retry.reason),
            overload_continuations: retry.overload_continuations,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(recovery: &mut WakeRecovery, now: Instant, routing: bool) {
        recovery.track("req", "client", routing);
        start(recovery, now, "req", "first");
        recovery.observe_server_at(&json!({"method":"item/completed","params":{"threadId":"t","turnId":"first","item":{"type":"userMessage","clientId":"client"}}}), true, now);
    }

    fn start(recovery: &mut WakeRecovery, now: Instant, req: &str, turn: &str) {
        recovery.observe_server_at(&json!({"id":req,"result":{"turn":{"id":turn}}}), false, now);
        recovery.observe_server_at(
            &json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":turn}}}),
            true,
            now,
        );
    }

    fn fail(recovery: &mut WakeRecovery, now: Instant, turn: &str, info: Value) {
        recovery.observe_server_at(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":turn,"status":"failed","error":{"codexErrorInfo":info},"items":[]}}}), true, now);
    }

    fn continuation(recovery: &mut WakeRecovery, now: Instant, req: &str) -> Option<Value> {
        recovery
            .continuation("t", now, || true, || req.to_string())
            .map(|r| serde_json::from_str(&r).unwrap())
    }

    #[test]
    fn terminal_overload_is_bounded_and_never_resends_the_prompt() {
        let now = Instant::now();
        let mut recovery = WakeRecovery::default();
        begin(&mut recovery, now, false);
        recovery.observe_server_at(&json!({"method":"error","params":{"turnId":"first","willRetry":true,"error":{"codexErrorInfo":"serverOverloaded"}}}), true, now);
        assert!(continuation(&mut recovery, now + Duration::from_secs(30), "retry1").is_none());
        fail(&mut recovery, now, "first", json!("serverOverloaded"));
        assert!(
            continuation(
                &mut recovery,
                now + OVERLOAD_FIRST_DELAY - Duration::from_secs(1),
                "retry1"
            )
            .is_none()
        );
        let next = now + OVERLOAD_FIRST_DELAY;
        let request = continuation(&mut recovery, next, "retry1").unwrap();
        assert_eq!(
            request["params"],
            json!({"threadId":"t","input":[],"parentTurnId":"first"})
        );
        start(&mut recovery, next, "retry1", "second");
        fail(
            &mut recovery,
            next,
            "second",
            json!({"responseTooManyFailedAttempts":{"httpStatusCode":503}}),
        );
        let next = next + OVERLOAD_MAX_DELAY;
        let request = continuation(&mut recovery, next, "retry2").unwrap();
        assert_eq!(
            request["params"],
            json!({"threadId":"t","input":[],"parentTurnId":"second"})
        );
        start(&mut recovery, next, "retry2", "third");
        fail(&mut recovery, next, "third", json!("serverOverloaded"));
        assert!(continuation(&mut recovery, next + OVERLOAD_MAX_DELAY, "retry3").is_none());
    }

    #[test]
    fn quota_and_ambiguous_failures_never_continue() {
        let now = Instant::now();
        for info in [
            json!("usageLimitExceeded"),
            json!("rateLimitExceeded"),
            json!({"responseStreamDisconnected":{"httpStatusCode":503}}),
            json!({"responseTooManyFailedAttempts":{"httpStatusCode":429}}),
            json!("other"),
        ] {
            let mut recovery = WakeRecovery::default();
            begin(&mut recovery, now, true);
            fail(&mut recovery, now, "first", info);
            assert!(continuation(&mut recovery, now + OVERLOAD_FIRST_DELAY, "retry").is_none());
        }
    }

    #[test]
    fn work_or_user_intervention_cancels_recovery() {
        let now = Instant::now();
        for method in ["item/started", "thread/tokenUsage/updated", "hook/started"] {
            let mut recovery = WakeRecovery::default();
            begin(&mut recovery, now, false);
            recovery.observe_server_at(&json!({"method":method,"params":{"turnId":"first","item":{"type":"commandExecution"}}}), true, now);
            fail(&mut recovery, now, "first", json!("serverOverloaded"));
            assert!(continuation(&mut recovery, now + OVERLOAD_FIRST_DELAY, "retry").is_none());
        }
        let mut recovery = WakeRecovery::default();
        begin(&mut recovery, now, false);
        fail(&mut recovery, now, "first", json!("serverOverloaded"));
        recovery.observe_client(
            &json!({"method":"turn/start","params":{"threadId":"t"}}),
            Some("t"),
        );
        assert!(continuation(&mut recovery, now + OVERLOAD_FIRST_DELAY, "retry").is_none());
    }

    #[test]
    fn existing_routing_recovery_only_applies_to_opted_in_wakes() {
        let now = Instant::now();
        for enabled in [true, false] {
            let mut recovery = WakeRecovery::default();
            begin(&mut recovery, now, enabled);
            recovery.observe_server_at(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"first","status":"failed","error":{"message":ROUTING_TIMEOUT},"items":[]}}}), true, now);
            assert_eq!(
                continuation(&mut recovery, now + FIRST_RETRY_DELAY, "retry").is_some(),
                enabled
            );
        }
    }

    #[test]
    fn no_recovery_without_recorded_input_or_empty_summary() {
        let now = Instant::now();
        let mut recovery = WakeRecovery::default();
        recovery.track("req", "client", false);
        start(&mut recovery, now, "req", "first");
        fail(&mut recovery, now, "first", json!("serverOverloaded"));
        assert!(continuation(&mut recovery, now + OVERLOAD_FIRST_DELAY, "retry").is_none());
        begin(&mut recovery, now, false);
        recovery.observe_server_at(&json!({"method":"turn/completed","params":{"turn":{"id":"first","status":"failed","error":{"codexErrorInfo":"serverOverloaded"},"items":[{"type":"commandExecution"}]}}}), true, now);
        assert!(continuation(&mut recovery, now + OVERLOAD_FIRST_DELAY, "retry").is_none());
    }
}
