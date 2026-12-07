//! Unified delivery outcome for `tm send`.
//!
//! `send` is the single public delivery primitive. Every attempt resolves to a
//! [`SendDelivery`], so the CLI, REST, and WS all speak one contract
//! instead of a bare "ok"/error line. When a send is held back, the status says
//! *why* and what to do next: it never injects behind unsubmitted human input,
//! never answers a pending question by accident, and never claims success for a
//! message it merely recorded.

use serde::{Deserialize, Serialize};

use crate::session::{PendingQuestion, SessionRecord};

/// The app composer stamps its rows `local:<session>:<ts>:<seq>`; CLI sends
/// use `local:cli:` and do not have an optimistic app row.
pub(crate) fn is_app_composer_row(client_message_id: Option<&str>) -> bool {
    client_message_id.is_some_and(|id| id.starts_with("local:") && !id.starts_with("local:cli:"))
}

/// A person's choice to hold a send in the recipient's mailbox instead of
/// delivering it now. `turn_end` is due at once, so the idle nudge submits it
/// as its own prompt the moment the running turn ends. The others go in when
/// anything next wakes the session (released to the idle nudge, so it lands
/// after that turn); `deadline` also goes in by the clock if nothing wakes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "until", rename_all = "snake_case")]
pub enum SendHold {
    TurnEnd,
    NextWake,
    Deadline { at_ms: u64 },
}

impl SendHold {
    pub fn deliver_after_ms(self) -> u64 {
        match self {
            SendHold::TurnEnd => crate::events::now_ms(),
            SendHold::NextWake => crate::mailbox::NEXT_WAKE,
            SendHold::Deadline { at_ms } => at_ms,
        }
    }

    pub fn delivery(self, queued: usize) -> SendDelivery {
        SendDelivery::Throttled {
            reason: match self {
                SendHold::TurnEnd => "held until the agent's turn ends".to_string(),
                SendHold::NextWake => "held for the agent's next wake".to_string(),
                SendHold::Deadline { .. } => {
                    "held for the agent's next wake or its deadline".to_string()
                }
            },
            deliver_at_ms: match self {
                SendHold::TurnEnd | SendHold::NextWake => None,
                SendHold::Deadline { at_ms } => Some(at_ms),
            },
            window_size: queued,
        }
    }
}

impl SendDelivery {
    /// The `message.status` the Zero row for this send settles to. `sent`
    /// covers every outcome where the words are in the agent's input, `queued`
    /// every one the daemon durably holds, and anything else is `failed`: the
    /// row keeps its text so the sender can resend or discard it.
    pub fn row_status(&self) -> &'static str {
        match self {
            SendDelivery::Delivered
            | SendDelivery::Inserted { .. }
            | SendDelivery::QueuedMidTurn { .. }
            | SendDelivery::TaskNote { .. }
            | SendDelivery::AlreadyDelivered { .. } => "sent",
            SendDelivery::PendingStartup { .. }
            | SendDelivery::PendingBusy { .. }
            | SendDelivery::PendingQuestion { .. }
            | SendDelivery::PendingHumanAttached { .. }
            | SendDelivery::PendingProviderLimit { .. }
            | SendDelivery::PendingOffline { .. }
            | SendDelivery::Paused { .. }
            | SendDelivery::Throttled { .. } => "queued",
            _ => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SendDelivery {
    /// Text was injected into the target's input and submitted.
    Delivered,
    TaskNote {
        task: String,
    },
    /// The text is in the target's composer and the harness has not been seen
    /// to start a turn for it. The sender must not resend: the text is already
    /// there, so a second paste doubles it. Two producers: an idle target that
    /// did not start a turn after the Enter retry, and the rollout shim
    /// (2026-07-21) for wrappers built from 94a090bc/96d0e476, which inserted
    /// text without Enter whenever a terminal lens was attached. drop the shim
    /// producer once the live session list has no pre-11a0ee25 wrappers;
    /// tracked by t-mrul6ujx-l1g0.
    Inserted {
        reason: String,
    },
    /// Target is live but its harness has not reached an input-ready composer.
    /// The message is durable pending mail and the idle nudge submits it once
    /// startup finishes.
    // the reason states what happens to the stored message, so a startup that
    // will never finish does not inherit a promise that it will be submitted
    PendingStartup {
        reason: String,
    },
    /// Another submission was in flight on the target, so nothing was
    /// written. The message is durable pending mail and the idle nudge submits
    /// it when that turn ends. A detached wait's wake used to die here: the
    /// refusal read as final and the sleeper slept to its own deadline.
    PendingBusy {
        reason: String,
    },
    /// Sender targeted its own session. Nothing was injected.
    RejectedSelf {
        reason: String,
    },
    /// Target is asking a question / showing a selection dialog. Nothing was
    /// injected — a send could answer it by accident (codex's rate-limit
    /// dialog defaults to a model downgrade). The message is recorded as a
    /// pending delivery instead and the idle mail nudge delivers it once the
    /// question clears; to answer the question itself use `tm session answer`.
    PendingQuestion {
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        answer_hint: String,
    },
    /// The text is in a BUSY target's composer and will be consumed when its
    /// current turn ends. An agent TUI legitimately holds a pasted line while
    /// it is mid-turn, so "no native user-message yet" is the expected state
    /// there, not a parked composer. This used to be reported as a
    /// `not_submitted` transport error, and roughly two thirds of sends to a
    /// working agent hit it: the senders could not tell a delayed delivery from
    /// a failed one and resent the same report two and three times, a full turn
    /// on both sides each time.
    ///
    /// This says the write landed and names what it does not prove: the daemon
    /// saw the bytes go out under the PTY writer lock, and did not see a turn
    /// start within the confirm window because the target was already in one.
    QueuedMidTurn {
        reason: String,
    },
    /// a human has non-empty, unsubmitted terminal input in the target. nothing
    /// was injected; the message is recorded as a visible pending delivery.
    PendingHumanAttached {
        reason: String,
    },
    /// the provider refused the target's latest turn because its account is
    /// exhausted. the message is durable mail and will be submitted once a
    /// later successful model invocation clears the wedge. agent traffic only:
    /// a direct send from a person is never held this way, because it is the
    /// thing that produces that invocation.
    PendingProviderLimit {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<u64>,
    },
    /// the recipient is paused. automated mail is held in its paused
    /// directory and is delivered, or offered to the person, on resume. A
    /// person's own message is never held this way.
    Paused {
        reason: String,
    },
    /// The same sender put this exact message into this session moments ago, so
    /// nothing was injected — the words are already in its input.
    ///
    /// `client_message_id` cannot catch this. It is minted per invocation, so a
    /// command run twice carries two ids and looks like two unrelated messages
    /// to every id-keyed check. The duplicate senders actually produce is a
    /// re-run, not a retry of one request, and every delivery costs the
    /// recipient a full turn. See [`crate::recent_sends`].
    AlreadyDelivered {
        reason: String,
    },
    /// The recipient coalesces inbound agent messages, and this one joined the
    /// open window instead of waking it. It is durable mail with a delivery
    /// deadline, and the idle nudge submits the whole window as one prompt.
    ///
    /// This exists because a busy fleet costs its coordinator one model turn
    /// per inbound message, and every prompt-level instruction to stay quiet
    /// has failed: each agent judges its own message worth sending, correctly
    /// and in isolation, and the bill lands on the owner. So the limit is in
    /// the transport. The sender is told the exact landing time and how many
    /// messages it is batched with, because a sender that cannot tell a delayed
    /// delivery from a failed one resends — which is the same cost again.
    Throttled {
        reason: String,
        /// clock deadline, or none when mail waits for the next wake.
        deliver_at_ms: Option<u64>,
        /// How many messages are already queued in the same window, this one
        /// included. `1` means it opened the window.
        window_size: usize,
    },
    /// The target's owner is temporarily unreachable over the fleet (its cloud
    /// lease lapsed, or it did not acknowledge within the wait). Nothing was
    /// injected yet; the send is durably queued as a fleet command and the
    /// owner applies it on reconnect, running its own safety checks then.
    /// Distinct from [`SendDelivery::Offline`], which is a terminal refusal
    /// for a target its owner reports dead or that no owner claims.
    PendingOffline {
        reason: String,
    },
    /// Target is not live. Nothing was injected.
    Offline {
        reason: String,
    },
    /// An agent addressed a session idle past the configured cold-delivery window.
    /// Nothing was injected or stored: waking it re-reads its whole context
    /// at full price, so the sender must choose that with `--wake-cold`.
    ColdTarget {
        idle_ms: u64,
    },
    /// An agent's message that only acknowledges, confirms or reports
    /// progress. The global contract forbids that mail; each one costs the
    /// recipient a full turn.
    AckRefused,
}

/// What a send means for its sender. Every receipt line starts with its label
/// and the exit code follows from it, so one line answers "do I resend?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// The words are in the recipient's input. Nothing more to do.
    Delivered,
    /// Stored and submitted on its own when the recipient's current turn,
    /// startup, open question or a person's unsent input clears.
    Queued,
    /// Stored and delivered at a named later point: the mail throttle window,
    /// the next wake, resume, a provider limit clearing, or its machine
    /// reconnecting.
    Held,
    /// Nothing was stored. The sender has to do something else.
    NotDelivered,
}

impl SendOutcome {
    pub fn label(self) -> &'static str {
        match self {
            SendOutcome::Delivered => "delivered",
            SendOutcome::Queued => "queued",
            SendOutcome::Held => "held",
            SendOutcome::NotDelivered => "not delivered",
        }
    }

    /// 0 when the system holds the message (never resend), 1 when it does not.
    pub fn exit_code(self) -> i32 {
        match self {
            SendOutcome::NotDelivered => 1,
            _ => 0,
        }
    }

    fn lead(self, session: &str) -> String {
        let to = match self {
            SendOutcome::Delivered | SendOutcome::NotDelivered => "to",
            SendOutcome::Queued | SendOutcome::Held => "for",
        };
        format!("{} {to} {session}", self.label())
    }
}

/// Exit code for a send whose request failed after it may have reached the
/// recipient's daemon (EX_TEMPFAIL). Distinct from not delivered: a resend
/// could be a second copy.
pub const SEND_UNCONFIRMED_EXIT: i32 = 75;

impl SendDelivery {
    pub fn delivered(&self) -> bool {
        matches!(self, SendDelivery::Delivered)
    }

    pub fn outcome(&self) -> SendOutcome {
        match self {
            SendDelivery::Delivered
            | SendDelivery::TaskNote { .. }
            | SendDelivery::AlreadyDelivered { .. } => SendOutcome::Delivered,
            SendDelivery::Inserted { .. }
            | SendDelivery::PendingStartup { .. }
            | SendDelivery::PendingBusy { .. }
            | SendDelivery::PendingQuestion { .. }
            | SendDelivery::QueuedMidTurn { .. }
            | SendDelivery::PendingHumanAttached { .. } => SendOutcome::Queued,
            SendDelivery::PendingProviderLimit { .. }
            | SendDelivery::Paused { .. }
            | SendDelivery::Throttled { .. }
            | SendDelivery::PendingOffline { .. } => SendOutcome::Held,
            SendDelivery::RejectedSelf { .. }
            | SendDelivery::Offline { .. }
            | SendDelivery::ColdTarget { .. }
            | SendDelivery::AckRefused => SendOutcome::NotDelivered,
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.outcome().exit_code()
    }

    pub(crate) fn print_cli_receipt(&self, session: &str, message_id: Option<&str>) {
        let line = match self {
            Self::PendingHumanAttached { reason } => self.receipt_line(session, reason),
            _ => self.human_line(session),
        };
        let line = line.replace(['\n', '\r'], " ");
        match message_id {
            Some(id) if self.outcome() != SendOutcome::NotDelivered => {
                eprintln!("{line} (message {id})")
            }
            _ => eprintln!("{line}"),
        }
    }

    /// Human-readable one-liner for the CLI / WS notices: the outcome label,
    /// the recipient, why, and what happens next.
    pub fn human_line(&self, session: &str) -> String {
        match self {
            // the terminal already shows the person their own pending input.
            SendDelivery::PendingHumanAttached { .. } => String::new(),
            _ => self.receipt_line(session, ""),
        }
    }

    fn receipt_line(&self, session: &str, human_reason: &str) -> String {
        let lead = self.outcome().lead(session);
        let target = crate::activity::shell_quote(session);
        let body = match self {
            SendDelivery::Delivered => String::new(),
            SendDelivery::TaskNote { task } => format!(": recorded as a note on task {task}"),
            SendDelivery::AlreadyDelivered { reason } => format!(
                " already: {reason}. this copy was not sent again; send only what is new"
            ),
            SendDelivery::Inserted { reason } => format!(
                ": the text is in its composer but no turn was seen to start ({reason}). do not resend; check with tm show turns {target} --last 1"
            ),
            SendDelivery::PendingStartup { reason } => format!(
                " until it is ready: {reason}. do not resend; check with tm show mail {target}"
            ),
            SendDelivery::PendingBusy { reason } => format!(
                " until its current turn ends: {reason}. stored durably; do not resend"
            ),
            SendDelivery::QueuedMidTurn { reason } => format!(
                " until its current turn ends: {reason}. the text is in its composer; do not resend"
            ),
            SendDelivery::PendingQuestion {
                question,
                options,
                answer_hint,
            } => {
                let opts = if options.is_empty() {
                    String::new()
                } else {
                    format!(" options: {}.", options.join("; "))
                };
                format!(
                    " until its open question clears (typing now could answer it by accident). question: {question}.{opts} stored durably; do not resend. to answer the question itself: {answer_hint}"
                )
            }
            SendDelivery::PendingHumanAttached { .. } => format!(
                " until the person at its terminal submits their input: {human_reason}. stored durably; do not resend"
            ),
            SendDelivery::PendingProviderLimit {
                reason,
                reset_at_ms,
            } => {
                let reset = reset_at_ms
                    .map(|at| format!(" (reset {})", crate::timeutil::format_timestamp_utc(at)))
                    .unwrap_or_default();
                format!(
                    " until its provider limit clears{reset}: {reason}. delivered after its next successful model call; do not resend"
                )
            }
            SendDelivery::Paused { reason } => format!(
                " until it resumes: {reason}. delivered, or offered to its owner, on resume; do not resend"
            ),
            SendDelivery::Throttled {
                reason,
                deliver_at_ms,
                window_size,
            } => match deliver_at_ms {
                None => format!(
                    " until its next wake: {reason}. {window_size} queued message(s) go in with its next human or service wake; do not resend"
                ),
                // a deadline already past means earlier mail in this window is
                // due but unread: the recipient is mid-turn and the idle nudge
                // submits the whole queue at its next idle, not on the clock.
                Some(at) if *at <= crate::events::now_ms() => format!(
                    " until its current turn ends: {reason}. its window closed at {} but it is mid-turn; {window_size} message(s) go in as one delivery when it is idle. do not resend",
                    crate::timeutil::format_timestamp_utc(*at)
                ),
                Some(at) => {
                    let wait =
                        crate::commands::format_age(at.saturating_sub(crate::events::now_ms()));
                    let batched = match window_size {
                        0 | 1 => "the first in its window".to_string(),
                        n => format!("with {} other message(s)", n - 1),
                    };
                    format!(
                        " by its mail throttle: {reason}. lands in about {wait} (at {}), {batched}, as one delivery. do not resend",
                        crate::timeutil::format_timestamp_utc(*at)
                    )
                }
            },
            SendDelivery::PendingOffline { reason } => format!(
                " until its machine reconnects: {reason}. stored durably; do not resend"
            ),
            SendDelivery::RejectedSelf { reason } => {
                format!(": it is your own session ({reason})")
            }
            SendDelivery::Offline { reason } => format!(
                ": it is not live ({reason}). nothing was stored; send to a live session"
            ),
            SendDelivery::ColdTarget { idle_ms } => format!(": {}", cold_target_reason(*idle_ms)),
            SendDelivery::AckRefused => ": this only acknowledges, confirms or reports progress, and we send no acks or updates. say nothing, or send a real answer to a direct question or a blocker (what is blocked, by whom, what you need)".to_string(),
        };
        crate::tm_message!("{lead}{body}.")
    }

    /// Build a [`SendDelivery::PendingQuestion`] from the actual pending
    /// question that caused the hold.
    pub fn question_hold(session: &str, pending: &PendingQuestion) -> Option<SendDelivery> {
        let (question, options) = question_parts(pending);
        if question.is_empty() {
            return None;
        }
        Some(SendDelivery::PendingQuestion {
            question,
            options,
            answer_hint: answer_hint(session),
        })
    }

    /// Build a self-send rejection. Sends are for other sessions; injecting
    /// into the caller's own prompt is almost always a coordination mistake.
    pub fn self_rejection(session: &str) -> SendDelivery {
        SendDelivery::RejectedSelf {
            reason: format!("source_session matched target {session}"),
        }
    }

    pub fn human_input_hold() -> SendDelivery {
        SendDelivery::PendingHumanAttached {
            reason: "a human has non-empty unsubmitted terminal input".to_string(),
        }
    }
}

/// Whether a send skips the mailbox throttle and requests an interrupt.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendPriority {
    #[default]
    Regular,
    Priority,
    Urgent,
}

impl SendPriority {
    pub(crate) fn bypasses_throttle(self) -> bool {
        self != Self::Regular
    }

    pub(crate) fn required_action(self) -> crate::authorization::Action {
        if self.bypasses_throttle() {
            crate::authorization::Action::SessionSendUrgent
        } else {
            crate::authorization::Action::SessionSend
        }
    }
}

/// Who a send is from, as the daemon's authorization layer verified it.
///
/// This is the throttle's escape hatch, and the reason it is an enum derived
/// from [`crate::authorization::ActorKind`] rather than a flag on the request:
/// a sender cannot choose its own value. An agent session's send is stamped
/// with its verified actor id and rejected if it claims any other source, so
/// there is no way for an agent to present itself as a human.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOrigin {
    /// A human (the app, or a terminal outside any agent session), or a
    /// machine-owned service acting on a human's behalf — a `tm wait` deadline
    /// wake, a supervisor notice. Never throttled: a person asking a direct
    /// question reaches the session now, and a wake that a deadline earned
    /// cannot be five minutes late.
    Direct,
    /// Another agent session. Subject to the recipient's throttle.
    Agent,
}

impl SendOrigin {
    pub fn from_actor_kind(kind: crate::authorization::ActorKind) -> Self {
        match kind {
            crate::authorization::ActorKind::AgentSession => Self::Agent,
            crate::authorization::ActorKind::LocalCli
            | crate::authorization::ActorKind::HumanDevice
            | crate::authorization::ActorKind::Service => Self::Direct,
        }
    }
}

/// The decision a safe send reaches before touching the PTY. Kept pure (no
/// I/O) so the routing rules are unit-testable; the daemon's executor gathers
/// the inputs and carries out [`SendPlan::Inject`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendPlan {
    /// Safe to inject into the target's prompt.
    Inject,
    /// Held back — the final delivery status to return without injecting.
    Held(SendDelivery),
}

/// whether the target can accept a submitted send right now.
///
/// a reachable control socket proves only that the wrapper is listening. the
/// harness behind it becomes input-ready after its first idle state. the
/// durable marker keeps later running turns send-ready, while the idle state
/// itself preserves readiness for older records that predate the marker.
pub fn is_send_ready(record: &SessionRecord, live: bool) -> bool {
    live && (record.input_ready_at_ms.is_some() || record.state == crate::state::State::Idle)
}

/// decide whether a send may be injected. only two conditions are genuinely
/// unsafe: a pending question (a send could answer it) and non-empty,
/// unsubmitted human terminal input (a send would land behind a draft). a
/// not-live target is `Offline`.
///
/// a running model turn is deliberately NOT a hold. an agent TUI accepts a
/// pasted line into its composer mid-turn and submits it when the turn ends —
/// that is how every human send already works, and `--urgent` sends an ESC
/// FIRST precisely because the paste alone does not interrupt. holding agent
/// mail for the turn (5e96e59b, 2026-07-23) stranded it instead: a worker in a
/// long turn reaches no boundary, so the message waited for the life of the
/// session and was lost when it exited.
pub fn plan_send(
    record: &SessionRecord,
    live: bool,
    human_input_pending: bool,
    source_session: Option<&str>,
    origin: SendOrigin,
    window: Option<ThrottleWindow>,
    cold_idle_ms: Option<u64>,
) -> SendPlan {
    if source_session == Some(record.id.as_str()) {
        return SendPlan::Held(SendDelivery::self_rejection(&record.id));
    }
    if !live {
        // a person's stop is a decision, not an outage: say so, so no agent
        // replaces the session or restaffs its work behind them
        let reason = crate::events::read_stop_attribution(&record.events_path)
            .ok()
            .flatten()
            .filter(|stop| stop.ts_ms >= record.started_at_ms && stop.is_person_stop())
            .map_or_else(
                || "session is not live".to_string(),
                |stop| {
                    format!(
                        "a person stopped it at {}; leave it and its work stopped unless they ask",
                        crate::timeutil::format_timestamp_utc(stop.ts_ms)
                    )
                },
            );
        return SendPlan::Held(SendDelivery::Offline { reason });
    }
    if record.awaiting_answer
        && let Some(pending) = record.pending_question.as_ref()
        && let Some(delivery) = SendDelivery::question_hold(&record.id, pending)
    {
        return SendPlan::Held(delivery);
    }
    if human_input_pending {
        return SendPlan::Held(SendDelivery::human_input_hold());
    }
    // Detached workers bind the control socket before the harness composer is
    // ready. A successful PTY write in that startup window is not delivery:
    // Codex discards it. Idle is the conservative readiness signal already
    // used by spawn-owned first prompts. Legacy records that are currently
    // idle are ready even though they predate the durable marker.
    if record.headless && !is_send_ready(record, live) {
        return SendPlan::Held(SendDelivery::PendingStartup {
            reason: "the target harness is still starting; stored durably and submitted once it reaches its first prompt".to_string(),
        });
    }
    // A provider-limit wedge holds AGENT traffic only. Injecting into a
    // limit-wedged composer is safe (the harness takes the line and refuses the
    // turn), so this is a cost hold like the throttle below rather than a safety
    // one, and it sits below the safety checks that must decide first.
    //
    // It must never apply to a person. The wedge clears on the next successful
    // model invocation and nothing but a submitted prompt produces one, so
    // holding every send made the hold its own cause: the message waited for a
    // recovery the waiting prevented (p40396, 2026-09-09, cleared only by hand-
    // typing the same words into the terminal). A direct send is that probe
    // instead: it either clears the wedge or re-renders the banner, and the
    // person sees an answer rather than silence. The record still reports
    // `limit_wedged`, so nothing about surfacing the wedge changes.
    if origin == SendOrigin::Agent
        && let Some(wedge) = record.provider_limit_wedge.as_ref()
    {
        return SendPlan::Held(SendDelivery::PendingProviderLimit {
            reason: wedge.reason.clone(),
            reset_at_ms: wedge.reset_at_ms,
        });
    }
    // A cold target refuses after the safety holds, which still queue what
    // they hold, and before the throttle, which would store the message and
    // wake the session later at the same cost. The caller computes it only
    // for agent traffic without `--wake-cold`.
    if let Some(idle_ms) = cold_idle_ms
        && !window.is_some_and(|window| window.deliver_at_ms == crate::mailbox::NEXT_WAKE)
    {
        return SendPlan::Held(SendDelivery::ColdTarget { idle_ms });
    }
    // Throttle is the LAST hold, deliberately. Every check above is about
    // safety — answering a dialog by accident, landing behind a human's draft,
    // writing into a composer that cannot accept it — and those must keep
    // deciding first so a throttled message is never reported as merely
    // batched when the real reason it is waiting is one of them.
    if origin == SendOrigin::Agent
        && let Some(window) = window
    {
        return SendPlan::Held(SendDelivery::Throttled {
            reason: if window.deliver_at_ms == crate::mailbox::NEXT_WAKE {
                "its configured inbox releases agent mail on the next wake".to_string()
            } else {
                format!(
                    "it coalesces inbound agent messages to one delivery per {}",
                    crate::commands::format_age(window.interval_ms)
                )
            },
            deliver_at_ms: (window.deliver_at_ms != crate::mailbox::NEXT_WAKE)
                .then_some(window.deliver_at_ms),
            window_size: window.queued + 1,
        });
    }
    SendPlan::Inject
}

/// The recipient's open coalescing window, resolved by the daemon before it
/// plans a send. `None` means the send is not held: the recipient does not
/// throttle, or no agent mail reached it within the last interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleWindow {
    pub interval_ms: u64,
    /// When this window is submitted.
    pub deliver_at_ms: u64,
    /// Messages already waiting in it.
    pub queued: usize,
}

// confirmed ordinary sends and automated nudges share one durable measurement.
pub(crate) fn record_cold_wake(record: &SessionRecord, idle_ms: u64) -> anyhow::Result<()> {
    crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Wake,
        crate::events::ActionActor::system("cold_cache_metric"),
        crate::events::ActionCause::Direct { reason: None },
        Some(
            serde_json::json!({"metric": "cold_cache_wake", "idle_ms": idle_ms,
            "day_utc": chrono::Utc::now().format("%Y-%m-%d").to_string()}),
        ),
    )
}

/// Whether a send came from an agent session, for the cold-target rule. A
/// cross-machine send arrives from its relay (a paired machine or the cloud
/// writer), which the daemon verifies as a service, carrying the agent's
/// session id as `source_session`. People send with no source, or
/// `cli@<machine>` from a bare shell, so a bare session id is an agent's.
/// Delivery policy must use the original sender, not the relay identity.
pub fn is_agent_send(origin: SendOrigin, source_session: Option<&str>) -> bool {
    origin == SendOrigin::Agent || source_session.is_some_and(is_agent_mail_sender)
}

/// resolve the shared window for live sends and durable handoff/finish mail.
/// a parent's direction and the first prompt are immediate; child reports wait.
pub(crate) fn throttle_window(
    record: &SessionRecord,
    origin: SendOrigin,
    source: Option<&str>,
) -> anyhow::Result<Option<ThrottleWindow>> {
    if record.chat_controls.throttle_ms.is_some() {
        // chat overrides queue through the mailbox under the recipient lock.
        return Ok(None);
    }
    let inbox = configured_inbox(record)?;
    let next_wake = inbox
        .as_ref()
        .is_some_and(|inbox| inbox.release == crate::config_engine::InboxRelease::NextWake);
    let from_ancestor = !next_wake && source.is_some_and(|source| is_downward_mail(record, source));
    let in_reply_window = !next_wake
        && source.is_some_and(|source| is_reply_to_recent_send(record, source).unwrap_or(false));
    let Some(interval_ms) = inbox
        .as_ref()
        .map(|inbox| inbox.interval)
        .or(record.throttle_interval_ms)
        .filter(|interval| *interval > 0)
    else {
        return Ok(None);
    };
    if record.state == crate::state::State::Exited {
        return Ok(None);
    }
    if !is_agent_send(origin, source)
        || from_ancestor
        || in_reply_window
        || (!next_wake && !crate::events::any_turn_seen(&record.events_path))
    {
        return Ok(None);
    }
    let pending = crate::mailbox::read_unread(&record.scope, &record.id)?;
    if next_wake {
        return Ok(Some(ThrottleWindow {
            interval_ms,
            deliver_at_ms: crate::mailbox::NEXT_WAKE,
            queued: pending.len(),
        }));
    }
    compute_interval_window(record, interval_ms, &pending)
}

pub(crate) fn throttle_window_for_decision(
    record: &SessionRecord,
    decision: &crate::delivery_policy::MailDeliveryDecision,
) -> anyhow::Result<Option<ThrottleWindow>> {
    use crate::delivery_policy::MailDeliveryAction;
    if record.state == crate::state::State::Exited {
        return Ok(None);
    }
    match decision.action {
        MailDeliveryAction::Immediate => Ok(None),
        MailDeliveryAction::NextWake => {
            crate::mailbox::reschedule_pending(
                &record.scope,
                &record.id,
                Some(crate::mailbox::NEXT_WAKE),
            )?;
            let pending = crate::mailbox::read_unread(&record.scope, &record.id)?;
            let interval_ms = decision
                .interval_ms
                .or(record.throttle_interval_ms)
                .filter(|ms| *ms > 0)
                .unwrap_or(1);
            Ok(Some(ThrottleWindow {
                interval_ms,
                deliver_at_ms: crate::mailbox::NEXT_WAKE,
                queued: pending.len(),
            }))
        }
        MailDeliveryAction::Throttle => {
            let Some(interval_ms) = decision
                .interval_ms
                .or(record.throttle_interval_ms)
                .filter(|ms| *ms > 0)
            else {
                return Ok(None);
            };
            let pending = crate::mailbox::read_unread(&record.scope, &record.id)?;
            compute_interval_window(record, interval_ms, &pending)
        }
    }
}

fn compute_interval_window(
    record: &SessionRecord,
    interval_ms: u64,
    pending: &[crate::mailbox::Message],
) -> anyhow::Result<Option<ThrottleWindow>> {
    let now_ms = crate::events::now_ms();
    let last_delivery_ms =
        crate::mailbox::last_agent_delivery_ms(&record.scope, &record.id, now_ms, interval_ms)?;
    let deadline = crate::mailbox::window_deadline(pending, now_ms, interval_ms, last_delivery_ms);
    let Some(deliver_at_ms) = deadline else {
        // the new arrival injects live: leave next-wake rows held so they
        // ride it via the ride-along claim instead of being released to due
        // and costing a second wake. held sends release through their own path.
        return Ok(None);
    };
    // a policy edit back to interval delivery gives existing next-wake mail
    // the same deadline as new arrivals, preserving the queue's sequence order.
    if pending
        .iter()
        .any(|message| message.deliver_after_ms == Some(crate::mailbox::NEXT_WAKE))
    {
        crate::mailbox::reschedule_pending(&record.scope, &record.id, deadline)?;
    }
    let queued = pending
        .iter()
        .filter(|message| {
            message.deliver_after_ms == Some(deliver_at_ms)
                || message.deliver_after_ms == Some(crate::mailbox::NEXT_WAKE)
        })
        .count();
    Ok(Some(ThrottleWindow {
        interval_ms,
        deliver_at_ms,
        queued,
    }))
}

// resolve and apply policy in the session's captured configuration scope.
// observing next-wake policy must hold previously scheduled rows as well as
// new mail; already released rows remain due for their human or service wake.
pub(crate) fn configured_inbox(
    record: &SessionRecord,
) -> anyhow::Result<Option<crate::config_engine::AgentInbox>> {
    if record.chat_controls.throttle_ms.is_some() {
        return Ok(None);
    }
    let inbox = agent_inbox(record)?.filter(|inbox| inbox.interval > 0);
    if inbox
        .as_ref()
        .is_some_and(|inbox| inbox.release == crate::config_engine::InboxRelease::NextWake)
    {
        crate::mailbox::reschedule_pending(
            &record.scope,
            &record.id,
            Some(crate::mailbox::NEXT_WAKE),
        )?;
    }
    Ok(inbox)
}

pub(crate) fn agent_inbox(
    record: &SessionRecord,
) -> anyhow::Result<Option<crate::config_engine::AgentInbox>> {
    let Some(agent_id) = record.agent.as_deref() else {
        return Ok(None);
    };
    let cwd = std::path::Path::new(record.config_context.as_deref().unwrap_or(&record.cwd));
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    Ok(snapshot
        .resolve_agent(agent_id)
        .and_then(|agent| agent.value.definition.inbox.clone()))
}

pub(crate) fn holds_routine_notices(record: &SessionRecord) -> anyhow::Result<bool> {
    Ok(crate::tasks::board::inbox_task(record)?.is_some()
        || (record.chat_controls.throttle_ms.is_none()
            && agent_inbox(record)?.is_some_and(|inbox| {
                inbox.interval > 0 && inbox.release == crate::config_engine::InboxRelease::NextWake
            })))
}

/// Whether `record` itself sent mail to `source` within the configured reply
/// window, so `source`'s answer lands at once. The window is the policy
/// `[mail] reply_window_ms`; unset, no sender earns an exception. The proof is
/// the row `record`'s own send left in `source`'s mailbox.
pub(crate) fn is_reply_to_recent_send(
    record: &SessionRecord,
    source: &str,
) -> anyhow::Result<bool> {
    let cwd = std::path::Path::new(record.config_context.as_deref().unwrap_or(&record.cwd));
    let Some(window_ms) = crate::policy::load_mail_policy_for(cwd)?
        .reply_window_ms
        .filter(|window| *window > 0)
    else {
        return Ok(false);
    };
    crate::mailbox::sent_within(
        &record.scope,
        source,
        &record.id,
        crate::events::now_ms(),
        window_ms,
    )
}

/// Whether `source` sits above `record` on the session tree: its parent or
/// spawner, any ancestor past that, or the configured inbox profile. Mail down the
/// tree is the owner's direction and skips the coalescing window; reports up
/// and chatter across queue.
///
/// The ancestor walk follows the live `parent_id` chain, the way the move
/// cycle check does, and ends at a root, a cycle, or an ancestor this machine
/// does not hold. Anything unverified queues, and `--priority` remains the
/// explicit escape for it.
pub(crate) fn is_downward_mail(record: &SessionRecord, source: &str) -> bool {
    let source = source.split('@').next().unwrap_or(source);
    if source.is_empty() {
        return false;
    }
    if record.parent_id.as_deref() == Some(source) || record.spawner_id.as_deref() == Some(source) {
        return true;
    }
    let mut seen = std::collections::HashSet::new();
    let mut ancestor = record.parent_id.clone();
    while let Some(id) = ancestor {
        if id == source {
            return true;
        }
        if !seen.insert(id.clone()) {
            break;
        }
        ancestor = crate::session::load_record(&id)
            .ok()
            .and_then(|record| record.parent_id);
    }
    let agent = crate::session::load_record(source)
        .ok()
        .and_then(|row| row.agent);
    agent.is_some() && crate::agents::inbox_profile().is_ok_and(|id| id == agent)
}

/// Whether a sender identifies an agent session.
pub(crate) fn is_agent_mail_sender(from: &str) -> bool {
    !matches!(from, "" | "team-machine" | "user" | "cli")
        && !from.contains('@')
        && !is_messenger_source(from)
}

/// A route id stamped by verified messenger ingress (`messenger:<platform>:...`).
/// Only ingress may claim one (generic senders are refused), and it carries a
/// person's message from an external chat, so it is never agent traffic.
pub fn is_messenger_source(source: &str) -> bool {
    source.starts_with("messenger:")
}

/// True for an agent message made only of acknowledgement and status words
/// ("done", "got it, thanks", "no ready work in lane, idle"). One word outside
/// that vocabulary ("OK, use the existing cache") means the message carries an
/// answer, and a question or a blocker/failure word always does.
pub fn is_ack_only(text: &str) -> bool {
    const ACK: &[&str] = &[
        "ack",
        "acknowledged",
        "ok",
        "okay",
        "thanks",
        "thank",
        "noted",
        "confirmed",
        "received",
        "roger",
        "understood",
        "lgtm",
        "done",
        "completed",
        "finished",
        "working",
        "progress",
        "ready",
        "idle",
        "nothing",
        "report",
        "got",
        "it",
        "will",
        "do",
        "on",
        "sounds",
        "good",
        "all",
        "set",
        "so",
        "far",
        "still",
        "no",
        "work",
        "to",
        "you",
        "you're",
        "welcome",
        "ok.",
        "in",
        "lane",
        "now",
        "here",
        "me",
        "this",
        "that",
        "is",
        "with",
        "the",
        "for",
        "task",
        "my",
        "and",
        "i",
        "have",
        "i'm",
        "i've",
        "just",
        "next",
        "step",
        "waiting",
        "complete",
        "finishing",
        "up",
        "again",
        "great",
        "perfect",
        "cool",
        "sure",
        "yep",
    ];
    const CONTENT: &[&str] = &[
        "?", "block", "fail", "error", "cannot", "can't", "need", "wrong", "broken", "stuck",
    ];
    // a message needs one of these to be an ack; "no", "sure" and "yes" alone
    // are direct answers, so they only count as filler beside one of them.
    const CORE: &[&str] = &[
        "ack",
        "acknowledged",
        "ok",
        "okay",
        "thanks",
        "thank",
        "noted",
        "confirmed",
        "received",
        "roger",
        "understood",
        "lgtm",
        "done",
        "completed",
        "finished",
        "working",
        "progress",
        "ready",
        "idle",
        "nothing",
        "got",
        "complete",
        "finishing",
        "waiting",
    ];
    const CORE_PHRASES: &[&str] = &["will do", "on it", "sounds good"];
    let lower = text.trim().to_lowercase();
    if lower.is_empty() || CONTENT.iter().any(|word| lower.contains(word)) {
        return false;
    }
    let words: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || ",.;:!".contains(c))
        .filter(|word| !word.is_empty())
        .collect();
    // "do", "on" and "good" are filler, so these only count as whole phrases.
    let joined = format!(" {} ", words.join(" "));
    let phrase = CORE_PHRASES
        .iter()
        .any(|phrase| joined.contains(&format!(" {phrase} ")));
    !words.is_empty()
        && (phrase || words.iter().any(|word| CORE.contains(word)))
        && words.iter().all(|word| ACK.contains(word))
}

/// The refusal every cold-target check prints, so `send`, `wake`, `answer`
/// and `command` name the same flag.
pub fn cold_target_refusal(session: &str, idle_ms: u64) -> String {
    format!(
        "{}: {}.",
        SendOutcome::NotDelivered.lead(session),
        cold_target_reason(idle_ms)
    )
}

fn cold_target_reason(idle_ms: u64) -> String {
    format!(
        "it has been idle {}, so its prompt cache is cold and this message would re-read its whole context at full cost. pass --wake-cold to send it anyway",
        crate::commands::format_age(idle_ms)
    )
}

/// How long `record` will have been idle at `at_ms` past the configured
/// cold-delivery window. A working session counts as active at `now_ms`,
/// so only a delayed delivery (`at_ms` later than now) can find it cold. An
/// exited session is `None`: the delivery itself reports it offline.
pub fn cold_idle_ms(record: &SessionRecord, now_ms: u64, at_ms: u64) -> Option<u64> {
    use crate::state::State;

    let snapshot = crate::config_engine::runtime_global_snapshot().ok()?;
    let idle_window_ms = snapshot
        .engine
        .as_ref()?
        .value
        .session
        .cold_delivery_idle_ms?;
    let last_active_ms = match record.state {
        State::Exited => return None,
        State::Running | State::Thinking | State::ToolCall => now_ms,
        State::Idle | State::LimitWedged | State::Errored => [
            record.started_at_ms,
            record.last_state_change_ms,
            record.last_action_ts_ms.unwrap_or(0),
            record.last_agent_message_ts_ms.unwrap_or(0),
        ]
        .into_iter()
        .max()
        .unwrap_or(0),
    };
    let idle_ms = at_ms.saturating_sub(last_active_ms);
    (idle_ms > idle_window_ms).then_some(idle_ms)
}

/// Collapse whitespace runs in `text` to single spaces.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The pending question prompt + labeled options for a session awaiting an
/// answer. Shared by [`SendDelivery::question_hold`] and the control
/// listener's backstop rejection so both render the question identically.
pub fn question_parts(pending: &PendingQuestion) -> (String, Vec<String>) {
    let question = one_line(&pending.prompt);
    let options = pending
        .options
        .as_ref()
        .map(|opts| {
            opts.iter()
                .enumerate()
                .map(|(idx, opt)| match opt.description.as_deref() {
                    Some(d) if !d.trim().is_empty() => {
                        format!("[{}] {} ({})", idx + 1, one_line(&opt.label), one_line(d))
                    }
                    _ => format!("[{}] {}", idx + 1, one_line(&opt.label)),
                })
                .collect()
        })
        .unwrap_or_default();
    (question, options)
}

/// The "how to answer" hint pointing at `tm session answer`.
pub fn answer_hint(id: &str) -> String {
    format!(
        "inspect: tm show record {id}. answer: tm session answer {id} \"...\" or tm session answer {id} --option-index N"
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use crate::harness::Harness;
    use crate::session::{PendingQuestion, SessionKind};
    use crate::state::State;
    use std::path::PathBuf;

    pub(crate) fn sample_record_for_policy(dir: &std::path::Path) -> SessionRecord {
        let mut r = record("lead-1");
        r.cwd = dir.to_string_lossy().into_owned();
        r.events_path = dir.join("events.jsonl");
        r
    }

    fn record(id: &str) -> SessionRecord {
        SessionRecord {
            execution_target: None,
            successor_id: None,
            successor_request_id: None,
            successor_committed_at_ms: None,
            provider_threads: Default::default(),
            tier_authority: None,
            compact_at_override: None,
            compact_at: None,
            finish_notice_muted: false,
            id: id.to_string(),
            machine_id: None,
            project_id: None,
            worktree_id: None,
            wrapper_pid: None,
            pid: 0,
            command: vec!["worker".into()],
            cwd: ".".into(),
            scope: "test".into(),
            harness: Harness::Shell,
            kind: SessionKind::Worker,
            headless: false,
            wrapper_protocol_version: Some(crate::session::WRAPPER_PROTOCOL_CURRENT),
            build_sha_short: Some("test-build".to_string()),
            build_dirty: false,
            agent: None,
            permissions: Some("global:test".to_string()),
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
            parent_id: None,
            spawner_id: None,
            has_launched_worker: false,
            workflow: None,
            sidecars_off: false,
            throttle_interval_ms: None,
            chat_controls: Default::default(),
            state: State::Running,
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
            slug: None,
            slug_pinned: false,
            harness_session_id: None,
            claude_session_uuids: Vec::new(),
            model: None,
            effort: None,
            privilege_origin: None,
            launch_actor_kind: None,
            started_at_ms: 1,
            last_state_change_ms: 1,
            socket_path: PathBuf::from("control.sock"),
            pty_log_path: PathBuf::from("control.pty.log"),
            pty_attempt_start_offset: 0,
            pty_retained_start_offset: 0,
            pty_history_truncated: false,
            pty_history_reaped: None,
            pause: None,
            pty_raw_output: false,
            command_streams: false,
            command_exit_observed_at_ms: None,
            events_path: PathBuf::from("control.events.jsonl"),
            summary_path: PathBuf::from("control.md"),
            exited_at_ms: None,
            terminal_detached_at_ms: None,
            exit_code: None,
            exit_reason: None,
            startup_failed: false,
            claude_config_dir: None,
            provider_env: Default::default(),
            launch_account: None,
            finished_at_ms: None,
            finish_grace_ms: None,
            finish_backstop: false,
            finish_notified_at_ms: None,
            finish_result: None,
            finish_refusal: None,
            launch_token: None,
        }
    }

    #[test]
    fn delivery_obeys_human_input_and_safety_holds() {
        {
            for ack in [
                "Done.",
                "ok, got it",
                "No ready work in lane; idle.",
                "Still working on it",
                "Will do.",
                "On it.",
                "Sounds good.",
            ] {
                assert!(is_ack_only(ack), "{ack}");
            }
            for real in [
                "Do it.",
                "On.",
                "Good.",
                "Yes.",
                "No.",
                "Sure, yep.",
                "OK, use the existing cache.",
                "OK, set --port 8443 and use https://127.0.0.1:8443.",
                "done, but blocked on CI owner for runner x",
                "ready to merge now?",
                "[team-machine] s1 finished",
                "the fix is in abc123; deploy it with scripts/deploy-daemon.sh and check status after",
            ] {
                assert!(!is_ack_only(real), "{real}");
            }
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let r = record("pz-1");
            let queued = |n: usize| {
                for i in 0..n {
                    crate::mailbox::deliver(&r.scope, "s-a", &r.id, &format!("m{i}"), None, None)
                        .expect("queue mail");
                }
            };
            let held = |n: usize| {
                for i in 0..n {
                    crate::mailbox::hold_paused(
                        &r.scope,
                        "s-a",
                        &r.id,
                        &format!("h{i}"),
                        None,
                        None,
                    )
                    .expect("hold mail");
                }
            };
            queued(2);
            crate::mailbox::deliver(&r.scope, "user", &r.id, "from a person", None, None)
                .expect("queue human mail");
            let paused = crate::pause::pause(&r).expect("pause");
            assert!(crate::pause::is_paused(&r).expect("read pause"));
            assert_eq!(paused.backlog, 2);
            let unread = crate::mailbox::read_unread(&r.scope, &r.id).expect("read unread");
            assert_eq!(unread.len(), 1, "a person's queued mail stays deliverable");
            held(5);
            let resumed = crate::pause::resume(&r).expect("resume many");
            assert_eq!((resumed.delivered, resumed.backlog), (0, 7));
            let taken = crate::pause::apply_take(&r).expect("take backlog");
            assert_eq!(taken.held.len(), 7);
            assert!(
                crate::mailbox::read_paused(&r.scope, &r.id)
                    .expect("read held")
                    .is_empty()
            );

            crate::pause::pause(&r).expect("pause again");
            held(3);
            let resumed = crate::pause::resume(&r).expect("resume few");
            assert_eq!((resumed.delivered, resumed.backlog), (3, 0));
            let unread = crate::mailbox::read_unread(&r.scope, &r.id).expect("read unread");
            assert_eq!(unread.len(), 4);
            assert!(
                unread
                    .iter()
                    .all(|message| message.is_due(crate::events::now_ms()))
            );
        }

        {
            let mut r = record("ab-startup-holds");
            r.headless = true;
            r.awaiting_answer = true;
            r.pending_question = Some(PendingQuestion {
                prompt: "pick one".into(),
                options: None,
                ..Default::default()
            });
            assert!(matches!(
                plan_send(&r, true, true, None, SendOrigin::Agent, None, None),
                SendPlan::Held(SendDelivery::PendingQuestion { .. })
            ));

            r.awaiting_answer = false;
            r.pending_question = None;
            assert!(matches!(
                plan_send(&r, true, true, None, SendOrigin::Agent, None, None),
                SendPlan::Held(SendDelivery::PendingHumanAttached { .. })
            ));
        }

        {
            let r = record("ab-coordinator");

            // an agent joins the window and is told exactly when it lands and what
            // it is batched with. anything vaguer and the sender resends, which is
            // the turn this was set to save.
            match plan_send(
                &r,
                true,
                false,
                Some("ab-worker"),
                SendOrigin::Agent,
                Some(window(3)),
                None,
            ) {
                SendPlan::Held(SendDelivery::Throttled {
                    deliver_at_ms,
                    window_size,
                    reason,
                }) => {
                    assert_eq!(deliver_at_ms, Some(1_800_000));
                    assert_eq!(window_size, 4, "the sender's own message counts");
                    assert!(
                        reason.contains("5m"),
                        "reason must name the window: {reason}"
                    );
                }
                other => panic!("expected Throttled, got {other:?}"),
            }

            // the escape hatch. same recipient, same open window, same instant: a
            // person's question is injected. this is the whole reason origin is
            // read from the verified actor and not from a flag on the request.
            assert_eq!(
                plan_send(
                    &r,
                    true,
                    false,
                    None,
                    SendOrigin::Direct,
                    Some(window(3)),
                    None
                ),
                SendPlan::Inject
            );
        }

        {
            // a throttled recipient that is also mid-question must report the
            // question. reporting "batched, lands in 5m" would be a lie about why
            // the message is waiting, and would send the sender away for five
            // minutes when the real fix is `tm session answer`.
            let mut r = record("ab-both");
            r.awaiting_answer = true;
            r.pending_question = Some(PendingQuestion {
                prompt: "Deploy?".into(),
                options: None,
                ..Default::default()
            });
            assert!(matches!(
                plan_send(
                    &r,
                    true,
                    false,
                    Some("ab-worker"),
                    SendOrigin::Agent,
                    Some(window(0)),
                    None,
                ),
                SendPlan::Held(SendDelivery::PendingQuestion { .. })
            ));

            // and an offline recipient is still offline, not "queued".
            assert!(matches!(
                plan_send(
                    &r,
                    false,
                    false,
                    Some("ab-worker"),
                    SendOrigin::Agent,
                    Some(window(0)),
                    None,
                ),
                SendPlan::Held(SendDelivery::Offline { .. })
            ));
        }
    }

    fn window(queued: usize) -> ThrottleWindow {
        ThrottleWindow {
            interval_ms: 5 * 60_000,
            deliver_at_ms: 1_800_000,
            queued,
        }
    }
}
