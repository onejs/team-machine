//! unified delivery outcome for `tm send` so callers never inject behind human drafts or unanswered questions.

use serde::{Deserialize, Serialize};

use crate::session::{PendingQuestion, SessionRecord};

/// app composer stamps `local:<session>:<ts>:<seq>`; CLI sends use `local:cli:`
pub(crate) fn is_app_composer_row(client_message_id: Option<&str>) -> bool {
    client_message_id.is_some_and(|id| id.starts_with("local:") && !id.starts_with("local:cli:"))
}

/// holds a person's send in the mailbox until `turn_end`, `next_wake`, or `deadline`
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
    /// Zero `message.status` value (`sent`, `queued`, or `failed`)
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
    /// Text is parked in the target's composer without a started turn; do not resend.
    Inserted {
        reason: String,
    },
    /// Target is live but not yet input-ready; idle nudge delivers after startup finishes.
    PendingStartup {
        reason: String,
    },
    /// Another submission is in flight; queued as durable mail until the current turn ends.
    PendingBusy {
        reason: String,
    },
    /// Sender targeted its own session; nothing was injected.
    RejectedSelf {
        reason: String,
    },
    /// Target has an open question or dialog; queued until answered via `tm session answer`.
    PendingQuestion {
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        answer_hint: String,
    },
    /// Text was written to a busy target's composer under the PTY lock and will submit on turn end.
    QueuedMidTurn {
        reason: String,
    },
    /// Human has unsubmitted terminal input; message held as a visible pending delivery.
    PendingHumanAttached {
        reason: String,
    },
    /// Provider exhausted quota on the target; agent mail waits until a successful invocation clears it.
    PendingProviderLimit {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<u64>,
    },
    /// Recipient is paused; automated mail queues until resume while human sends proceed.
    Paused {
        reason: String,
    },
    /// Same sender sent identical content moments ago across separate invocations.
    AlreadyDelivered {
        reason: String,
    },
    /// Coalesced into the recipient's open throttle window until `deliver_at_ms` or next wake.
    Throttled {
        reason: String,
        deliver_at_ms: Option<u64>,
        window_size: usize,
    },
    /// Owner is temporarily unreachable over the fleet; queued as a fleet command to apply on reconnect.
    PendingOffline {
        reason: String,
    },
    /// Target is not live.
    Offline {
        reason: String,
    },
    /// Agent addressed a session idle past the cold window without `--wake-cold`.
    ColdTarget {
        idle_ms: u64,
    },
    /// Agent message contained only acknowledgement/status filler.
    AckRefused,
}

/// Top-level delivery classification used for receipts and CLI exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    Delivered,
    Queued,
    Held,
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

    /// 0 when the message is held/delivered (do not resend); 1 otherwise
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

/// EX_TEMPFAIL for a send whose request failed after possibly reaching the recipient daemon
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

    pub fn human_line(&self, session: &str) -> String {
        match self {
            // terminal already displays the user's own draft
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
                // past-deadline queues drain on the target's next idle transition via idle nudge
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

/// derived from verified `ActorKind` so callers cannot spoof `Direct` to bypass throttling
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOrigin {
    /// human or machine service acting for a human; never throttled
    Direct,
    /// agent session; subject to recipient throttle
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

/// pure pre-PTY send routing decision
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendPlan {
    Inject,
    Held(SendDelivery),
}

/// true once a live session reached first idle (or for legacy records currently idle)
pub fn is_send_ready(record: &SessionRecord, live: bool) -> bool {
    live && (record.input_ready_at_ms.is_some() || record.state == crate::state::State::Idle)
}

/// plans send injection vs hold; running turns allow mid-turn composer injection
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
        // distinguish human stop from outage so agents do not restaff stopped work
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
    // detached workers bind control sockets before the harness composer accepts input
    if record.headless && !is_send_ready(record, live) {
        return SendPlan::Held(SendDelivery::PendingStartup {
            reason: "the target harness is still starting; stored durably and submitted once it reaches its first prompt".to_string(),
        });
    }
    // hold only agent traffic on quota wedges; human prompts are what clear the wedge
    if origin == SendOrigin::Agent
        && let Some(wedge) = record.provider_limit_wedge.as_ref()
    {
        return SendPlan::Held(SendDelivery::PendingProviderLimit {
            reason: wedge.reason.clone(),
            reset_at_ms: wedge.reset_at_ms,
        });
    }
    // check cold target before throttle so cold refusals do not get deferred as batched
    if let Some(idle_ms) = cold_idle_ms
        && !window.is_some_and(|window| window.deliver_at_ms == crate::mailbox::NEXT_WAKE)
    {
        return SendPlan::Held(SendDelivery::ColdTarget { idle_ms });
    }
    // apply throttle last so safety and readiness holds always take precedence
    if (origin == SendOrigin::Agent || record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0))
        && let Some(window) = window
    {
        return SendPlan::Held(SendDelivery::Throttled {
            reason: if window.deliver_at_ms == crate::mailbox::NEXT_WAKE {
                "its configured inbox releases agent mail on the next wake".to_string()
            } else if record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0) {
                format!(
                    "it collects automated messages for {}",
                    crate::commands::format_age(window.interval_ms)
                )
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleWindow {
    pub interval_ms: u64,
    pub deliver_at_ms: u64,
    pub queued: usize,
}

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

/// uses original `source_session` when forwarded via a relay so agent vs human checks stay accurate
pub fn is_agent_send(origin: SendOrigin, source_session: Option<&str>) -> bool {
    origin == SendOrigin::Agent || source_session.is_some_and(is_agent_mail_sender)
}

/// live `[mail] throttle_interval_ms` from policy; falls back to launch stamp when unset
pub(crate) fn policy_throttle_interval_ms(record: &SessionRecord) -> anyhow::Result<Option<u64>> {
    let cwd = std::path::Path::new(record.config_context.as_deref().unwrap_or(&record.cwd));
    match crate::policy::load_mail_policy_for(cwd)?.throttle_interval_ms {
        Some(ms) => Ok((ms > 0).then_some(ms)),
        None => Ok(record.throttle_interval_ms.filter(|ms| *ms > 0)),
    }
}

/// resolves coalescing window; downward parent sends and first prompts bypass it
pub(crate) fn throttle_window(
    record: &SessionRecord,
    origin: SendOrigin,
    source: Option<&str>,
) -> anyhow::Result<Option<ThrottleWindow>> {
    if record.state == crate::state::State::Exited {
        return Ok(None);
    }
    if let Some(chat_ms) = record.chat_controls.throttle_ms {
        if chat_ms == 0 {
            return Ok(None);
        }
        let pending = crate::mailbox::read_unread(&record.scope, &record.id)?;
        return compute_interval_window(record, chat_ms, &pending, true);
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
        .or(policy_throttle_interval_ms(record)?)
        .filter(|interval| *interval > 0)
    else {
        return Ok(None);
    };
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
    compute_interval_window(record, interval_ms, &pending, false)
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
                .or(policy_throttle_interval_ms(record)?)
                .filter(|ms| *ms > 0)
                .unwrap_or(1);
            Ok(Some(ThrottleWindow {
                interval_ms,
                deliver_at_ms: crate::mailbox::NEXT_WAKE,
                queued: pending.len(),
            }))
        }
        MailDeliveryAction::Throttle => {
            let include_all_automated = record.chat_controls.throttle_ms.is_some_and(|ms| ms > 0);
            let Some(interval_ms) = decision
                .interval_ms
                .or(record.chat_controls.throttle_ms)
                .or(policy_throttle_interval_ms(record)?)
                .filter(|ms| *ms > 0)
            else {
                return Ok(None);
            };
            let pending = crate::mailbox::read_unread(&record.scope, &record.id)?;
            compute_interval_window(record, interval_ms, &pending, include_all_automated)
        }
    }
}

fn compute_interval_window(
    record: &SessionRecord,
    interval_ms: u64,
    pending: &[crate::mailbox::Message],
    include_all_automated: bool,
) -> anyhow::Result<Option<ThrottleWindow>> {
    let now_ms = crate::events::now_ms();
    let last_delivery_ms = if include_all_automated {
        crate::mailbox::last_automated_delivery_ms(&record.scope, &record.id, now_ms, interval_ms)?
    } else {
        crate::mailbox::last_agent_delivery_ms(&record.scope, &record.id, now_ms, interval_ms)?
    };
    let deadline = crate::mailbox::window_deadline(pending, now_ms, interval_ms, last_delivery_ms);
    let Some(deliver_at_ms) = deadline else {
        // leave next-wake rows held so they ride this live injection instead of waking twice
        return Ok(None);
    };
    // align existing next-wake rows with interval policy to keep queue order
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

/// true when `record` mailed `source` within `[mail] reply_window_ms` so replies skip throttling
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

/// true when `source` is an ancestor or configured downward profile; skips throttling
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

pub(crate) fn is_agent_mail_sender(from: &str) -> bool {
    !matches!(from, "" | "team-machine" | "user" | "cli")
        && !from.contains('@')
        && !is_messenger_source(from)
}

/// automated mail senders (agents, unverified shell `cli@`, `team-machine`, service wakes)
pub(crate) fn is_automated_mail_sender(from: &str) -> bool {
    !matches!(from, "" | "user") && !is_messenger_source(from)
}

/// verified messenger ingress id (human external chat, never agent traffic)
pub fn is_messenger_source(source: &str) -> bool {
    source.starts_with("messenger:")
}

/// true for agent messages containing only ack/status filler and no actionable words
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
    // require a core ack token so standalone answers ("yes", "no", "sure") pass through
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
    // match multi-word phrases only as whole phrases since "do"/"on"/"good" are filler
    let joined = format!(" {} ", words.join(" "));
    let phrase = CORE_PHRASES
        .iter()
        .any(|phrase| joined.contains(&format!(" {phrase} ")));
    !words.is_empty()
        && (phrase || words.iter().any(|word| CORE.contains(word)))
        && words.iter().all(|word| ACK.contains(word))
}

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

/// idle duration at `at_ms` past the cold-delivery window (None for exited sessions)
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

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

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

    #[test]
    fn explicit_chat_throttle_is_leading_edge_and_policy_reads_live() {
        let _home = crate::machine::TempStateHome::new();
        let mut r = record("ab-leading");
        r.chat_controls.throttle_ms = Some(60_000);
        r.throttle_interval_ms = Some(60_000);

        // No prior automated delivery -> first automated send goes through immediately.
        assert_eq!(
            throttle_window(&r, SendOrigin::Direct, Some("cli@builder")).unwrap(),
            None
        );

        // Once a non-agent automated send lands in consumed/, the next automated
        // send within the interval opens a leading-edge window.
        crate::mailbox::deliver_consumed_with_sender_slug(
            &r.scope,
            "cli@builder",
            &r.id,
            "first automated wake",
            None,
            None,
        )
        .unwrap();
        let window = throttle_window(&r, SendOrigin::Agent, Some("ab-worker"))
            .unwrap()
            .expect("second automated send must open a leading-edge window");
        assert_eq!(window.interval_ms, 60_000);
        assert_eq!(window.queued, 0);

        // Live policy edit overrides a stale launch-stamped throttle_interval_ms.
        let mut stamped = record("ab-policy-live");
        stamped.cwd = _home.path().to_string_lossy().into_owned();
        stamped.throttle_interval_ms = Some(120_000);
        let rules_dir = _home.path().join("config/rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        std::fs::write(
            rules_dir.join("messages.ts"),
            "import { defineRule } from 'team-machine'\nexport default defineRule({ mail: { throttle_interval_ms: 60000 } })\n",
        )
        .unwrap();
        assert_eq!(policy_throttle_interval_ms(&stamped).unwrap(), Some(60_000));
    }

    fn window(queued: usize) -> ThrottleWindow {
        ThrottleWindow {
            interval_ms: 5 * 60_000,
            deliver_at_ms: 1_800_000,
            queued,
        }
    }
}
