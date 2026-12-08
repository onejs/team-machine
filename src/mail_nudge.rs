//! idle-gated delivery of durable mail to a running agent session. every runner hosting an agent harness ticks one [`MailNudge`] (the PTY wrapper from its state ticker, embedded runners from their own thread). without it, due mail is never submitted: writers, throttle releases and `tm session inbox throttle --flush` only mark rows due.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::events::{EventLog, now_ms};
use crate::harness::Harness;
use crate::state::{self, StateMachine};
use crate::{control, mailbox, session};

const MAIL_NUDGE_CHECK_INTERVAL_MS: u64 = 3_000;

/// past the first retry (which covers a really dropped paste), re-pasting only burns the recipient's turns.
const MAIL_DELIVERY_ATTEMPTS: u32 = 2;

/// retry an owner reply after the attempts are spent (e.g. while compacting) instead of abandoning it.
const OWNER_REPLY_RETRY_BACKOFF_MS: u64 = 30_000;

fn is_owner_reply(message: &mailbox::Message) -> bool {
    message.from == "user"
        || message
            .client_message_id
            .as_deref()
            .is_some_and(|id| id.starts_with("inbox-answer:"))
}

/// an exhausted batch whose durable marker write failed. it is excluded from submissions like a durable cutoff but not finalized: the ticker retries only the marker write until it persists. `last_error` keeps the hold from being silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingUndeliverable {
    pub(crate) seqs: Vec<u64>,
    pub(crate) attempts: u32,
    pub(crate) reason: String,
    pub(crate) through_seq: u64,
    pub(crate) last_error: String,
}

/// on i/o failure the exact snapshot returns for retry, never dropped and never resubmitted as mail.
pub(crate) fn finalize_undeliverable_batch(
    scope: &str,
    agent_id: &str,
    seqs: &[u64],
    attempts: u32,
    reason: &str,
) -> Result<mailbox::Undeliverable, PendingUndeliverable> {
    match mailbox::record_undeliverable(scope, agent_id, seqs, attempts, reason) {
        Ok(marker) => Ok(marker),
        Err(error) => Err(PendingUndeliverable {
            seqs: seqs.to_vec(),
            attempts,
            reason: reason.to_string(),
            through_seq: seqs.iter().copied().max().unwrap_or(0),
            last_error: format!("{error:#}"),
        }),
    }
}

/// never submits mail, only retries the marker write.
pub(crate) fn retry_pending_undeliverable(
    scope: &str,
    agent_id: &str,
    pending: &PendingUndeliverable,
) -> Result<mailbox::Undeliverable, PendingUndeliverable> {
    finalize_undeliverable_batch(
        scope,
        agent_id,
        &pending.seqs,
        pending.attempts,
        &pending.reason,
    )
}

/// unions seqs (matching the durable marker merge) and keeps the latest attempts, reason and error; neither batch resubmits.
pub(crate) fn merge_pending_undeliverable(
    existing: &mut PendingUndeliverable,
    new: PendingUndeliverable,
) {
    for seq in new.seqs {
        if !existing.seqs.contains(&seq) {
            existing.seqs.push(seq);
        }
    }
    existing.seqs.sort_unstable();
    existing.through_seq = existing.through_seq.max(new.through_seq);
    existing.attempts = new.attempts;
    existing.reason = new.reason;
    existing.last_error = new.last_error;
}

pub(crate) fn retain_deliverable(
    unread: &mut Vec<mailbox::Message>,
    through_seq: u64,
    pending: Option<&PendingUndeliverable>,
) {
    unread.retain(|message| {
        message.seq > through_seq && pending.is_none_or(|held| !held.seqs.contains(&message.seq))
    });
}

/// errored has the same submission posture as idle: nothing is running, so due mail submits instead of waiting for an idle moment that never comes.
fn mail_nudge_parked(state: state::State) -> bool {
    matches!(state, state::State::Idle | state::State::Errored)
}

/// nudge only a parked agent harness that is not awaiting an answer to its own question (a nudge would be submitted as that answer), and only for mail newer than the last nudge, so a non-polling harness gets one prompt per batch. `idle` is edge-aware: idle now, entered idle since the last tick (`StateMachine::idle_epoch`), or errored; the level alone misses every boundary narrower than the 500ms poll.
fn should_nudge_mail(
    startup_prompt_pending: bool,
    idle: bool,
    awaiting_answer: bool,
    human_input_pending: bool,
    has_due_mail: bool,
) -> bool {
    !startup_prompt_pending && idle && !awaiting_answer && !human_input_pending && has_due_mail
}

/// carries the message bodies inline (bracketed paste preserves newlines) so a non-polling harness gets the content, not a pointer. empty input degrades to a count.
pub(crate) fn mail_nudge_text(
    unread: &[mailbox::Message],
    delivered_at_ms: u64,
    source_ref: impl Fn(&str) -> String,
) -> String {
    match unread {
        [] => crate::tm_message!("you have pending message(s)."),
        [one] if one.is_human() => mail_nudge_payload(one),
        [one] => {
            let mut out = String::new();
            append_mail_nudge_entry(&mut out, one, delivered_at_ms, &source_ref);
            out
        }
        many => {
            let mut out =
                crate::tm_message!("{} pending message(s) from other agents:", many.len());
            for m in many {
                out.push_str("\n\n");
                append_mail_nudge_entry(&mut out, m, delivered_at_ms, &source_ref);
            }
            out
        }
    }
}

/// a client-identified send draws an optimistic row in the sending app; its own prompt gives that row one harness message to resolve against. only agent and service mail share a coalescing window.
fn claims_own_prompt(message: &mailbox::Message) -> bool {
    message.is_human()
        || (message.client_message_id.is_some() && message.deliver_after_ms.is_none())
}

/// the batch stops at the first message not due yet. safe as a prefix because deadlines never decrease across seq (`mailbox::Message::deliver_after_ms`), so a throttled window is contiguous, and queuing any message without a deadline releases the pending queue first.
fn mail_nudge_batch(unread: &[mailbox::Message], now_ms: u64) -> &[mailbox::Message] {
    let due = unread
        .iter()
        .take_while(|message| message.is_due(now_ms))
        .count();
    let unread = &unread[..due];
    let Some(first) = unread.first() else {
        return unread;
    };
    let count = if claims_own_prompt(first) {
        1
    } else {
        unread
            .iter()
            .take_while(|message| !claims_own_prompt(message))
            .count()
    };
    &unread[..count]
}

pub(crate) fn legacy_mail_nudge_payload(body: &str) -> String {
    let body = mailbox::strip_terminal_controls(body);
    let (body, truncated) = mailbox::truncate_preview(&body, mailbox::INLINE_PREVIEW_LIMIT);
    if truncated {
        format!("{body} (truncated)")
    } else {
        body.to_string()
    }
}

pub(crate) fn preserve_held_attachment_references(body: &str) -> anyhow::Result<String> {
    if !body.contains("/attachments/att-") {
        return Ok(body.to_owned());
    }
    let body = mailbox::strip_terminal_controls(body);
    let preview = legacy_mail_nudge_payload(&body);
    let attachments = crate::share::attachment_references_missing_from(&body, &preview);
    if attachments.is_empty() {
        return Ok(body.into_owned());
    }
    let queued = format!("{}\n\n{body}", attachments.join("\n"));
    if !crate::share::attachment_references_missing_from(
        &queued,
        &legacy_mail_nudge_payload(&queued),
    )
    .is_empty()
    {
        anyhow::bail!("To hold this message, split the attachments across multiple messages.");
    }
    Ok(queued)
}

fn mail_nudge_payload(message: &mailbox::Message) -> String {
    let preview = legacy_mail_nudge_payload(&message.body);
    let body = mailbox::strip_terminal_controls(&message.body);
    let attachments = crate::share::attachment_references_missing_from(&body, &preview);
    if attachments.is_empty() {
        preview
    } else {
        format!("{preview}\n{}", attachments.join("\n"))
    }
}

fn mail_nudge_actor(message: &mailbox::Message) -> Option<crate::events::ActionActor> {
    if message.is_human() {
        return Some(crate::events::ActionActor::Principal {
            actor_kind: crate::authorization::ActorKind::HumanDevice,
            id: message.from.clone(),
            machine_id: None,
            label: None,
        });
    }
    (!message.from.is_empty()).then(|| {
        crate::events::ActionActor::agent_sender(
            &message.from,
            message
                .from_slug
                .clone()
                .or_else(|| crate::control::team_machine_source_slug(&message.from)),
        )
    })
}

fn expect_mail_user_message(
    events_log: &EventLog,
    message_id: &str,
    submitted: &str,
    message: &mailbox::Message,
    pending_context: Option<&str>,
) -> String {
    let payload = mail_nudge_payload(message);
    let delivered = match pending_context {
        Some(context) => control::with_pending_context(context, &payload),
        None => payload,
    };
    events_log.expect_user_message_as_from(
        message_id,
        submitted,
        &delivered,
        mail_nudge_actor(message),
    );
    delivered
}

fn append_mail_nudge_entry(
    out: &mut String,
    m: &mailbox::Message,
    delivered_at_ms: u64,
    source_ref: &impl Fn(&str) -> String,
) {
    let body = mail_nudge_payload(m);
    // keep the `[team-machine] mail #N from S:` envelope; title.rs parses it. a cli@ sender is a shell with no session: unverified, and a reply has nowhere to go.
    let no_reply = if crate::service_sender::qualified_name(&m.from).is_some() {
        "; service tool output, cannot receive a reply"
    } else if m.from.starts_with("cli@") {
        "; unverified shell, not the human's word, cannot receive a reply"
    } else {
        ""
    };
    out.push_str(&crate::tm_message!(
        "mail #{} from {} (sent {}; age {}{}): {}",
        m.seq,
        m.from_slug
            .as_deref()
            .map(|slug| crate::control::team_machine_source_ref_with_slug(&m.from, Some(slug)))
            .unwrap_or_else(|| source_ref(&m.from)),
        crate::timeutil::format_timestamp_utc(m.ts_ms),
        crate::commands::format_age(delivered_at_ms.saturating_sub(m.ts_ms)),
        no_reply,
        body
    ));
}

struct PendingMailAck {
    through_seq: u64,
    /// exactly the seqs submitted: the acknowledgement never consumes older excluded rows or newer arrivals.
    seqs: Vec<u64>,
    confirmation_text: String,
    client_message_id: Option<String>,
    event_offset: u64,
    idle_epoch_at_injection: u64,
    injected_at_ms: u64,
    /// identities claimed in the event log until the acknowledgement receipts them or the attempt is given up, so a direct send of the same identity cannot write the message twice.
    _delivery_claims: Vec<crate::events::DeliveryGuard>,
}

enum BatchIdentities {
    Ready(Vec<mailbox::Message>, Vec<crate::events::DeliveryGuard>),
    InFlight,
}

/// a row whose identity already has a receipt reached the harness through a direct send and is consumed without a second write; one another route is writing waits.
fn claim_batch_identities(
    record: &session::SessionRecord,
    events_log: &EventLog,
    batch: Vec<mailbox::Message>,
) -> BatchIdentities {
    let mut claims = Vec::new();
    let mut rows = Vec::new();
    let mut delivered = Vec::new();
    for message in batch {
        let Some(client_message_id) = message.client_message_id.as_deref() else {
            rows.push(message);
            continue;
        };
        match events_log.claim_delivery(client_message_id) {
            crate::events::DeliveryClaim::Claimed(guard) => {
                claims.push(guard);
                rows.push(message);
            }
            crate::events::DeliveryClaim::Delivered => delivered.push(message.seq),
            crate::events::DeliveryClaim::InFlight => return BatchIdentities::InFlight,
        }
    }
    if !delivered.is_empty() {
        match mailbox::consume_seqs(&record.scope, &record.id, &delivered) {
            Ok(_) => crate::note!(
                "[MAIL:ALREADY-DELIVERED] session={} seqs={delivered:?} consumed without a second write",
                record.id
            ),
            Err(error) => crate::note!(
                "[MAIL:CONSUME-ERROR] session={} seqs={delivered:?} error={error:#}",
                record.id
            ),
        }
    }
    BatchIdentities::Ready(rows, claims)
}

/// consuming is the last moment anything knows which client rows the batch came from. native harness capture already wrote the user row; a parser-only harness gets the equivalent injection row here; both persist the same delivery receipt.
fn consume_acknowledged_mail(
    record: &session::SessionRecord,
    events_log: &EventLog,
    harness: Harness,
    pending: &PendingMailAck,
) -> bool {
    match mailbox::consume_seqs(&record.scope, &record.id, &pending.seqs) {
        Ok(consumed) => {
            // release the flush guard so a later self-flush can pull these rows' successors.
            let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
            for message in &consumed {
                let Some(client_message_id) = message.client_message_id.as_deref() else {
                    continue;
                };
                if let Err(error) = events_log.record_delivery(client_message_id) {
                    crate::note!("failed to persist held-send delivery receipt: {error:#}");
                }
                let body = if events_log.has_native_user_message_capture()
                    && pending.client_message_id.as_deref() == Some(client_message_id)
                {
                    pending.confirmation_text.clone()
                } else {
                    mail_nudge_payload(message)
                };
                let attachments = crate::share::has_staged_attachment_reference(&body);
                if events_log.has_native_user_message_capture() || attachments {
                    let nudge_actor = mail_nudge_actor(message);
                    let native_at = attachments
                        .then(|| {
                            crate::events::user_message_timestamp_after_offset(
                                &record.events_path,
                                harness,
                                &pending.confirmation_text,
                                pending.event_offset,
                            )
                        })
                        .flatten();
                    crate::control::record_injection_at(
                        events_log,
                        "send",
                        &body,
                        true,
                        Some(client_message_id),
                        nudge_actor,
                        native_at.unwrap_or_else(now_ms),
                    );
                }
            }
            true
        }
        Err(error) => {
            crate::note!(
                "[MAIL:CONSUME-ERROR] session={} through_seq={} error={error:#}",
                record.id,
                pending.through_seq
            );
            false
        }
    }
}

const EMBEDDED_TICK: Duration = Duration::from_millis(500);

/// a durable message (held send, throttled window, handoff, policy or service note) is never injected by its writer, so a harness that does not poll its mailbox misses it. when the session is parked and not awaiting an answer to its own question, due mail is submitted inline through the live-send path, then consumed once the harness acknowledges it.
pub(crate) struct MailNudge {
    record: session::SessionRecord,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
    writer: control::SharedPtyWriter,
    human_input: Arc<control::HumanInputState>,
    harness: Harness,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
    /// an agent TUI can drop a paste, so an unacknowledged attempt reopens at a later stable parked prompt. an embedded runner's prompt channel cannot drop one, and reopening would submit the batch twice behind a slow first response.
    submissions_can_drop: bool,
    /// a Claude prompt submitted during an active turn becomes a queued command whose native acknowledgement may surface only after a later hook rereads the transcript; keep the attempt in flight so the row stays pending without reinjecting.
    pending_mail_ack: Option<PendingMailAck>,
    /// (head seq, submissions of it). every submission pastes the whole body and bills a turn, so an unacknowledged batch is given up after MAIL_DELIVERY_ATTEMPTS.
    delivery_attempts: (u64, u32),
    /// mail through this seq stays on disk with its durable exhaustion marker (`mailbox::Undeliverable`); loaded at start so a wrapper restart does not re-paste it.
    undeliverable_through_seq: u64,
    /// held out of every submission until its marker persists; the cutoff finalizes only on durable success.
    pending_undeliverable: Option<PendingUndeliverable>,
    last_mail_check_ms: u64,
    last_owner_reply_attempt_ms: u64,
    /// a change means a turn boundary happened since the previous tick even if the session is already running again.
    last_idle_epoch: u64,
}

impl MailNudge {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        record: session::SessionRecord,
        events_log: EventLog,
        state_machine: Arc<StateMachine>,
        writer: control::SharedPtyWriter,
        human_input: Arc<control::HumanInputState>,
        harness: Harness,
        codex_delivery: Option<crate::activity::CodexDeliveryControl>,
        submissions_can_drop: bool,
    ) -> Self {
        let undeliverable_through_seq = mailbox::read_undeliverable(&record.scope, &record.id)
            .unwrap_or(None)
            .map(|marker| marker.through_seq)
            .unwrap_or(0);
        Self {
            record,
            events_log,
            state_machine,
            writer,
            human_input,
            harness,
            codex_delivery,
            submissions_can_drop,
            pending_mail_ack: None,
            delivery_attempts: (0, 0),
            undeliverable_through_seq,
            pending_undeliverable: None,
            last_mail_check_ms: 0,
            last_owner_reply_attempt_ms: 0,
            last_idle_epoch: 0,
        }
    }

    /// for a runner with no state ticker; it only samples the state machine the runner drives from native turn events.
    pub(crate) fn spawn(mut self) {
        thread::spawn(move || {
            loop {
                thread::sleep(EMBEDDED_TICK);
                let snapshot = self.state_machine.snapshot();
                self.observe_acknowledgement(&snapshot);
                if matches!(snapshot.state, state::State::Exited) {
                    break;
                }
                self.deliver_due(&snapshot);
            }
        });
    }

    pub(crate) fn recheck_now(&mut self) {
        self.last_mail_check_ms = 0;
    }

    pub(crate) fn observe_acknowledgement(&mut self, snapshot: &state::StateSnapshot) {
        let record = &self.record;
        if let Some(pending) = self.pending_mail_ack.as_ref()
            && crate::events::user_message_seen_after_offset(
                &record.events_path,
                self.harness,
                &pending.confirmation_text,
                pending.event_offset,
            )
            && consume_acknowledged_mail(record, &self.events_log, self.harness, pending)
        {
            self.pending_mail_ack = None;
        }

        let retry_unacknowledged = self.submissions_can_drop
            && self.pending_mail_ack.as_ref().is_some_and(|pending| {
                mail_nudge_parked(snapshot.state)
                    && (self.state_machine.idle_epoch() > pending.idle_epoch_at_injection
                        || now_ms().saturating_sub(pending.injected_at_ms) >= 10_000)
                    && now_ms().saturating_sub(snapshot.last_change_ms)
                        >= MAIL_NUDGE_CHECK_INTERVAL_MS
            });
        if retry_unacknowledged {
            let pending = self
                .pending_mail_ack
                .take()
                .expect("pending mail acknowledgement");
            let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
            if let Some(message_id) = pending.client_message_id.as_deref() {
                self.events_log.cancel_expected_user_message(message_id);
            }
            // reaching a later stable parked prompt without the queued command appearing in native activity proves the attempt was dropped.
            crate::note!(
                "[MAIL:ACK-MISSING] session={} through_seq={} reached a later idle or errored prompt; retrying",
                record.id,
                pending.through_seq
            );
        }
    }

    /// the readiness signal is the idle edge, not the level: a working agent re-enters idle between turns for less than one 500ms tick, so polling `state == Idle` essentially never observes it. `idle_epoch` latches each entry, and an edge bypasses the periodic check throttle. the pending-input gate preserves a human's draft until it is sent or cleared.
    pub(crate) fn deliver_due(&mut self, snapshot: &state::StateSnapshot) {
        let idle_epoch = self.state_machine.idle_epoch();
        let idle_edge = idle_epoch != self.last_idle_epoch;
        let nudge_ready = idle_edge
            || mail_nudge_parked(snapshot.state)
            || (self.harness == Harness::Agy
                && matches!(
                    snapshot.state,
                    state::State::Running | state::State::Thinking | state::State::ToolCall
                ));
        if !nudge_ready || snapshot.awaiting_answer || snapshot.provider_limit_wedge.is_some() {
            return;
        }
        let now = now_ms();
        if !idle_edge && now.saturating_sub(self.last_mail_check_ms) < MAIL_NUDGE_CHECK_INTERVAL_MS
        {
            return;
        }
        self.last_mail_check_ms = now;
        self.last_idle_epoch = idle_epoch;
        let record = &self.record;
        let events_log = &self.events_log;
        let harness = self.harness;
        if let Some(held) = self.pending_undeliverable.take() {
            match retry_pending_undeliverable(&record.scope, &record.id, &held) {
                Ok(marker) => {
                    self.undeliverable_through_seq = marker.through_seq;
                    crate::note!(
                        "[MAIL:UNDELIVERABLE] session={} through_seq={} {}",
                        record.id,
                        marker.through_seq,
                        held.reason
                    );
                }
                Err(next) => {
                    crate::note!(
                        "[MAIL:UNDELIVERABLE-PENDING] session={} seqs={:?} attempts={} error={} will retry marker write",
                        record.id,
                        next.seqs,
                        next.attempts,
                        next.last_error
                    );
                    self.pending_undeliverable = Some(next);
                }
            }
        }
        if self
            .codex_delivery
            .as_ref()
            .is_some_and(|delivery| !delivery.is_ready())
        {
            return;
        }
        let Ok(mut unread) = mailbox::read_unread(&record.scope, &record.id) else {
            return;
        };
        retain_deliverable(
            &mut unread,
            self.undeliverable_through_seq,
            self.pending_undeliverable.as_ref(),
        );
        let unread = mail_nudge_batch(&unread, now);
        let max_seq = unread.iter().map(|m| m.seq).max().unwrap_or(0);
        if !should_nudge_mail(
            session::startup_prompt_pending(&record.id).unwrap_or(true),
            nudge_ready,
            snapshot.awaiting_answer,
            self.human_input.pending(),
            !unread.is_empty(),
        ) || self.pending_mail_ack.is_some()
        {
            return;
        }
        // claim the snapshot before submitting: a racing self-flush consumes the same rows and prints them itself, so submitting too would deliver every body twice. an empty claim means the flush won. the claim names the exact seqs; other rows are never owned by this batch.
        let snapshot_seqs: Vec<u64> = unread.iter().map(|m| m.seq).collect();
        let unread = match mailbox::claim_nudge_batch(&record.scope, &record.id, &snapshot_seqs) {
            Ok(claimed) => claimed,
            Err(error) => {
                crate::note!(
                    "[MAIL:CLAIM-ERROR] session={} through_seq={} error={error:#}",
                    record.id,
                    max_seq
                );
                return;
            }
        };
        if unread.is_empty() {
            return;
        }
        let (unread, delivery_claims) = match claim_batch_identities(record, events_log, unread) {
            BatchIdentities::Ready(rows, claims) => (rows, claims),
            BatchIdentities::InFlight => {
                let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
                return;
            }
        };
        if unread.is_empty() {
            let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
            return;
        }
        let head_seq = unread[0].seq;
        if self.delivery_attempts.0 != head_seq {
            self.delivery_attempts = (head_seq, 0);
        }
        let owner_reply = unread.iter().any(is_owner_reply);
        if self.delivery_attempts.1 >= MAIL_DELIVERY_ATTEMPTS {
            let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
            if owner_reply {
                // keep owner replies queued until the asking session shows them in a turn; back off past the initial burst instead of marking them undeliverable.
                if !idle_edge
                    && now.saturating_sub(self.last_owner_reply_attempt_ms)
                        < OWNER_REPLY_RETRY_BACKOFF_MS
                {
                    return;
                }
            } else {
                let reason = format!(
                    "submitted {} times without an acknowledgement; left in the mailbox and not retried",
                    self.delivery_attempts.1
                );
                // a durable give-up: rows stay pending and `tm show mail` names them undeliverable. the cutoff finalizes only after the marker persists; a failed write holds the exact batch for a marker-only retry, never a resubmission.
                let exhausted_seqs: Vec<u64> = unread.iter().map(|m| m.seq).collect();
                match finalize_undeliverable_batch(
                    &record.scope,
                    &record.id,
                    &exhausted_seqs,
                    self.delivery_attempts.1,
                    &reason,
                ) {
                    Ok(marker) => {
                        self.undeliverable_through_seq = marker.through_seq;
                        crate::note!(
                            "[MAIL:UNDELIVERABLE] session={} through_seq={} {reason}",
                            record.id,
                            marker.through_seq,
                        );
                    }
                    Err(held) => {
                        // overwriting the hold would drop the first batch and resubmit its mail.
                        let merged = match self.pending_undeliverable.take() {
                            Some(mut existing) => {
                                merge_pending_undeliverable(&mut existing, held);
                                existing
                            }
                            None => held,
                        };
                        crate::note!(
                            "[MAIL:UNDELIVERABLE-PENDING] session={} seqs={:?} attempts={} error={} will retry marker write",
                            record.id,
                            merged.seqs,
                            merged.attempts,
                            merged.last_error
                        );
                        self.pending_undeliverable = Some(merged);
                    }
                }
                return;
            }
        }
        self.delivery_attempts.1 += 1;
        if owner_reply {
            self.last_owner_reply_attempt_ms = now;
        }
        let nudge = mail_nudge_text(&unread, now, crate::control::team_machine_source_ref);
        // an idle start's deferred first prompt rides the first submission from either route; the claim is an atomic file rename, so a live send and this nudge cannot both prepend it.
        let pending_context = crate::control::take_pending_context(&record.id);
        let nudge = match &pending_context {
            Some(context) => crate::control::with_pending_context(context, &nudge),
            None => nudge,
        };
        let client_message_id = unread
            .first()
            .and_then(|message| message.client_message_id.clone());
        let confirmation_text = if let Some(message_id) = client_message_id
            .as_deref()
            .filter(|_| events_log.has_native_user_message_capture())
        {
            expect_mail_user_message(
                events_log,
                message_id,
                &nudge,
                &unread[0],
                pending_context.as_deref(),
            )
        } else {
            nudge.clone()
        };
        let since = now_ms();
        let submitted_at = crate::control::SubmittedAt::now(record);
        // acting on a passed edge means the state shortcut cannot witness our submission, so require the authoritative user-message. harnesses with native capture always require it so redraws are not mistaken for turns. an owner reply is consumed only once its own prompt shows in a turn.
        let require_event = events_log.has_native_user_message_capture()
            || !matches!(snapshot.state, state::State::Idle)
            || unread.iter().any(|m| {
                m.client_message_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("inbox-answer:"))
            });
        let pending = PendingMailAck {
            through_seq: unread.iter().map(|m| m.seq).max().unwrap_or(max_seq),
            seqs: unread.iter().map(|m| m.seq).collect(),
            confirmation_text: confirmation_text.clone(),
            client_message_id: client_message_id.clone(),
            event_offset: submitted_at.events,
            idle_epoch_at_injection: idle_epoch,
            injected_at_ms: since,
            _delivery_claims: delivery_claims,
        };
        // a Codex app-server session takes a turn through its relay, the same primitive a live send uses; a second TUI paste path failed alone once the TUI's cwd was deleted.
        if let Some(delivery) = self.codex_delivery.as_ref() {
            // the relay answers only once codex opened the turn, so ok is the delivery receipt.
            match delivery.deliver(&nudge, client_message_id.as_deref(), false, true) {
                Ok(()) => {
                    if !consume_acknowledged_mail(record, events_log, harness, &pending) {
                        self.pending_mail_ack = Some(pending);
                    }
                }
                Err(error) => {
                    crate::control::restore_pending_context(&record.id, &pending_context);
                    let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
                    if let Some(message_id) = client_message_id.as_deref() {
                        events_log.cancel_expected_user_message(message_id);
                    }
                    crate::note!(
                        "[MAIL:RELAY-REFUSED] session={} through_seq={} error={error}",
                        record.id,
                        max_seq
                    );
                }
            }
        } else if crate::control::write_mail_nudge(
            &self.writer,
            &self.human_input,
            record,
            &self.state_machine,
            &nudge,
        )
        .is_ok()
        {
            let confirmed = crate::control::confirm_submitted_turn(
                record,
                &self.writer,
                &self.human_input,
                &self.state_machine,
                harness,
                &confirmation_text,
                submitted_at,
                require_event,
            );
            if confirmed {
                if !consume_acknowledged_mail(record, events_log, harness, &pending) {
                    self.pending_mail_ack = Some(pending);
                }
            } else if require_event {
                // a write after a passed idle edge can queue behind the running turn: hold that exact attempt until the delayed native acknowledgement.
                self.pending_mail_ack = Some(pending);
                crate::note!(
                    "[MAIL:AWAITING-ACK] session={} through_seq={} kept pending without reinjection",
                    record.id,
                    max_seq
                );
            } else {
                // a stable-idle write with no native event was parked or dropped: keep the rows eligible for a full retry.
                let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
                crate::note!(
                    "[MAIL:UNCONFIRMED] session={} through_seq={} kept pending for retry",
                    record.id,
                    max_seq
                );
            }
        } else {
            // the write failed before any byte reached the harness, so restore the claimed context. every inject-Ok outcome keeps it consumed: re-prepending could submit it twice.
            crate::control::restore_pending_context(&record.id, &pending_context);
            let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
            if let Some(message_id) = client_message_id.as_deref() {
                events_log.cancel_expected_user_message(message_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail_msg(seq: u64, from: &str, body: &str) -> mailbox::Message {
        mailbox::Message {
            seq,
            from: from.to_string(),
            from_slug: None,
            to: "ab-self".to_string(),
            ts_ms: 1_000,
            body: body.to_string(),
            client_message_id: None,
            deliver_after_ms: None,
        }
    }

    #[test]
    fn mail_delivery_preserves_body_and_order_across_hold_and_retry() {
        // a scheduled command's output reached the session with escape sequences removed, so the expected text must not carry them either.
        {
            let message = mail_msg(
                1,
                "scheduled-command",
                "\x1b[38;5;246mdim\x1b[0m \x1b[33mwarn\x1b[0m \x1b]0;title\x07done",
            );
            assert_eq!(mail_nudge_payload(&message), "dim warn done");
        }

        {
            let deadline = 60_000;
            let mut queued: Vec<_> = (1..=3)
                .map(|seq| mail_msg(seq, "ab-worker", "report"))
                .collect();
            for message in &mut queued {
                message.client_message_id = Some(format!("local:cli:{}", message.seq));
                message.deliver_after_ms = Some(deadline);
            }

            assert!(mail_nudge_batch(&queued, deadline - 1).is_empty());
            assert!(!should_nudge_mail(false, true, false, false, false));

            // without the deadline these three would be capped at one per prompt.
            let batch = mail_nudge_batch(&queued, deadline);
            assert_eq!(batch.len(), 3, "a closed window is submitted as one batch");
            let text = mail_nudge_text(batch, deadline, str::to_string);
            assert!(text.contains("3 pending message(s)"));
            for seq in 1..=3 {
                assert!(
                    text.contains(&format!("mail #{seq} from ab-worker")),
                    "every message in the window must be labelled with its sender: {text}"
                );
            }
        }

        {
            // the daemon releases the whole queue when it records a message with no deadline, so this cannot occur; the prefix rule is what lets one acknowledgement retire the batch.
            let mut scheduled = mail_msg(1, "ab-worker", "queued report");
            scheduled.deliver_after_ms = Some(60_000);
            let immediate = mail_msg(2, "ab-human", "urgent question");

            let queue = [scheduled, immediate];
            let batch = mail_nudge_batch(&queue, 0);
            assert!(
                batch.is_empty(),
                "the batch must stop at the first message that is not due"
            );
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("successor.events.jsonl");
            let log = EventLog::create(path.clone()).unwrap();
            let notice =
                "[team-machine] you are the successor of s1. 1 open task(s) are now yours.";
            let message = mail_msg(1, "team-machine", notice);
            let context = "Original assignment\n\nHandoff from s1";
            let submitted = control::with_pending_context(
                context,
                &mail_nudge_text(std::slice::from_ref(&message), 0, str::to_owned),
            );
            let id = "successor:s1:s2";
            expect_mail_user_message(&log, id, &submitted, &message, Some(context));
            log.write(&crate::events::Event::Activity {
                ts_ms: now_ms(),
                turn_id: Some("first-turn".into()),
                source: "codex_session_log".into(),
                confidence: crate::events::Confidence::Exact,
                activity: crate::activity::Activity::UserMessage {
                    text: submitted,
                    message_id: None,
                    session_id: None,
                },
            })
            .unwrap();

            let events = crate::events::read_all(&path).unwrap();
            let expected = format!("{context}\n\n{notice}");
            assert!(events.iter().any(|event| matches!(event,
                crate::events::Event::Activity {
                    activity: crate::activity::Activity::UserMessage { text, message_id, .. }, ..
                } if text == &expected && message_id.as_deref() == Some(id)
            )));
        }

        {
            // a failed marker write must hold the exact batch out of every submission, retry only the marker write, then finalize; a second batch exhausting meanwhile merges into the hold. uses the production transition, merge, filtering, batching and marker apis.
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let outcome = (|| -> anyhow::Result<()> {
                let scope = "testscope";
                let agent = "recipient1";
                crate::mailbox::deliver(scope, "worker1", agent, "due one", None, None)?;
                crate::mailbox::deliver(scope, "worker2", agent, "due two", None, None)?;
                let claimed = crate::mailbox::claim_nudge_batch(scope, agent, &[1, 2])?;
                assert_eq!(claimed.len(), 2);
                // deterministic write failure: a directory at the tmp path the recorder writes.
                let dir = crate::paths::scope_dir(scope)?.join("mailbox").join(agent);
                let tmp = dir.join(format!(".undeliverable.tmp-{}", std::process::id()));
                std::fs::create_dir_all(&tmp)?;
                let reason = format!(
                    "submitted {} times without an acknowledgement; left in the mailbox and not retried",
                    2
                );
                let mut held =
                    match super::finalize_undeliverable_batch(scope, agent, &[1, 2], 2, &reason) {
                        Ok(_) => anyhow::bail!("write into a directory must fail"),
                        Err(held) => held,
                    };
                crate::mailbox::clear_nudge_claim(scope, agent)?;
                assert_eq!(held.seqs, vec![1, 2], "exact snapshot retained");
                assert_eq!(held.attempts, 2, "exact count retained");
                assert_eq!(held.through_seq, 2);
                assert!(!held.last_error.is_empty(), "persistence failure surfaced");
                assert!(
                    held.last_error.contains("write") || held.last_error.contains("directory"),
                    "explicit write error, got: {}",
                    held.last_error
                );
                assert!(
                    crate::mailbox::read_undeliverable(scope, agent)?.is_none(),
                    "no durable marker until the write succeeds"
                );
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert!(unread.is_empty(), "held batch submits nothing");
                let now = crate::events::now_ms();
                assert!(super::mail_nudge_batch(&unread, now).is_empty());
                assert!(!super::should_nudge_mail(false, true, false, false, false));
                crate::mailbox::deliver(scope, "worker3", agent, "new three", None, None)?;
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![3],
                    "only new mail selects while held"
                );
                let claimed = crate::mailbox::claim_nudge_batch(scope, agent, &[3])?;
                assert_eq!(claimed.len(), 1);
                let second =
                    match super::finalize_undeliverable_batch(scope, agent, &[3], 2, &reason) {
                        Ok(_) => anyhow::bail!("second write must fail while blocked"),
                        Err(held) => held,
                    };
                crate::mailbox::clear_nudge_claim(scope, agent)?;
                super::merge_pending_undeliverable(&mut held, second);
                assert_eq!(held.seqs, vec![1, 2, 3], "union retained");
                assert_eq!(held.through_seq, 3);
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert!(unread.is_empty(), "merged hold submits nothing");
                crate::mailbox::deliver(scope, "worker4", agent, "new four", None, None)?;
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![4],
                    "only mail past the merged hold selects"
                );
                std::fs::remove_dir(&tmp)?;
                let marker =
                    super::retry_pending_undeliverable(scope, agent, &held).map_err(|held| {
                        anyhow::anyhow!("retry must persist, got: {}", held.last_error)
                    })?;
                assert_eq!(marker.through_seq, 3);
                let read = crate::mailbox::read_undeliverable(scope, agent)?.expect("marker");
                assert_eq!(read.exhausted_seqs(), vec![1, 2, 3]);
                let unread = crate::mailbox::read_unread(scope, agent)?;
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![1, 2, 3, 4],
                    "exhausted rows stay pending (consumed=false)"
                );
                let reloaded = crate::mailbox::read_undeliverable(scope, agent)?
                    .map(|m| m.through_seq)
                    .unwrap_or(0);
                assert_eq!(reloaded, 3);
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, reloaded, None);
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![4],
                    "restart selects only new mail"
                );
                crate::mailbox::consume_seqs(scope, agent, &[4])?;
                let unread = crate::mailbox::read_unread(scope, agent)?;
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
                crate::mailbox::consume_seqs(scope, agent, &[1])?;
                let unread = crate::mailbox::read_unread(scope, agent)?;
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![2, 3],
                    "exhausted mail stays consumable through another channel"
                );
                Ok(())
            })();
            outcome.expect("pending finalize flow");
        }

        {
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let scope = "owner-reply-scope";
            let id = "owner-reply-sess";
            let mut record: session::SessionRecord = serde_json::from_value(serde_json::json!({
                "id": id,
                "pid": 1,
                "command": ["claude"],
                "cwd": "/tmp",
                "scope": scope,
                "harness": "claude",
                "state": "idle",
                "awaiting_answer": false,
                "started_at_ms": 1,
                "socket_path": format!("/tmp/{id}.sock"),
                "pty_log_path": format!("/tmp/{id}.pty.log"),
                "events_path": crate::paths::events_path(scope, id).unwrap().to_string_lossy(),
                "summary_path": format!("/tmp/{id}.md"),
            }))
            .unwrap();
            record.state = state::State::Idle;
            crate::session::write_record(&record).unwrap();
            let events_log = EventLog::create(record.events_path.clone()).unwrap();
            events_log.set_native_user_message_capture(true);
            let machine = Arc::new(StateMachine::new(Harness::Claude, events_log.clone()));
            let writer: control::SharedPtyWriter =
                Arc::new(std::sync::Mutex::new(Box::new(std::io::sink())));
            let human = Arc::new(control::HumanInputState::default());

            let answer_body = "inbox answer i-123 (Which account?): Use mine";
            crate::mailbox::deliver(
                scope,
                "user",
                id,
                answer_body,
                Some("inbox-answer:i-123"),
                None,
            )
            .unwrap();

            let mut nudge = MailNudge::new(
                record.clone(),
                events_log.clone(),
                machine,
                writer,
                human,
                Harness::Claude,
                None,
                true,
            );
            nudge.delivery_attempts = (1, super::MAIL_DELIVERY_ATTEMPTS);
            nudge.last_owner_reply_attempt_ms = now_ms();
            let mut snapshot = nudge.state_machine.snapshot();
            snapshot.state = state::State::Idle;
            nudge.deliver_due(&snapshot);
            assert!(
                crate::mailbox::read_undeliverable(scope, id)
                    .unwrap()
                    .is_none(),
                "owner reply must never be abandoned as undeliverable"
            );
            assert_eq!(
                crate::mailbox::read_unread(scope, id).unwrap().len(),
                1,
                "owner reply stays pending until shown in a turn"
            );

            let pending_ack = super::PendingMailAck {
                through_seq: 1,
                seqs: vec![1],
                confirmation_text: answer_body.to_string(),
                client_message_id: Some("inbox-answer:i-123".to_string()),
                event_offset: 0,
                idle_epoch_at_injection: 0,
                injected_at_ms: now_ms(),
                _delivery_claims: Vec::new(),
            };
            nudge.pending_mail_ack = Some(pending_ack);
            nudge.observe_acknowledgement(&snapshot);
            assert_eq!(
                crate::mailbox::read_unread(scope, id).unwrap().len(),
                1,
                "still queued before any turn shows it"
            );
            events_log
                .write(&crate::events::Event::Activity {
                    ts_ms: now_ms(),
                    turn_id: Some("turn-1".into()),
                    source: "claude_hook".into(),
                    confidence: crate::events::Confidence::Exact,
                    activity: crate::activity::Activity::UserMessage {
                        text: format!(
                            "[team-machine] mail #1 from user (sent now; age 0s): {answer_body}"
                        ),
                        message_id: None,
                        session_id: None,
                    },
                })
                .unwrap();
            nudge.observe_acknowledgement(&snapshot);
            assert!(nudge.pending_mail_ack.is_none());
            assert!(
                crate::mailbox::read_unread(scope, id).unwrap().is_empty(),
                "consumed once the asking session shows it in a turn"
            );
        }
    }

    #[test]
    fn restored_earlier_mail_never_deadlocks_nudge_delivery() {
        let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
        let scope = "restore-order-scope";
        let id = "restore-order-sess";
        let mut record: session::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": id,
            "pid": 1,
            "command": ["agy"],
            "cwd": "/tmp",
            "scope": scope,
            "harness": "agy",
            "state": "idle",
            "awaiting_answer": false,
            "started_at_ms": 1,
            "socket_path": format!("/tmp/{id}.sock"),
            "pty_log_path": format!("/tmp/{id}.pty.log"),
            "events_path": crate::paths::events_path(scope, id).unwrap().to_string_lossy(),
            "summary_path": format!("/tmp/{id}.md"),
        }))
        .unwrap();
        record.state = state::State::Idle;
        crate::session::write_record(&record).unwrap();
        let events_log = EventLog::create(record.events_path.clone()).unwrap();
        events_log.set_native_user_message_capture(true);
        let machine = Arc::new(StateMachine::new(Harness::Agy, events_log.clone()));
        let writer: control::SharedPtyWriter =
            Arc::new(std::sync::Mutex::new(Box::new(std::io::sink())));
        let human = Arc::new(control::HumanInputState::default());

        let now = now_ms();
        crate::mailbox::deliver(
            scope,
            "cli@pro-64",
            id,
            "build 1526 installed",
            Some("local:cli:1"),
            Some(now + 600_000),
        )
        .unwrap();
        let riders =
            crate::mailbox::claim_ride_along(scope, id, now, crate::mailbox::RIDE_ALONG_MARGIN_MS)
                .unwrap();
        assert_eq!(riders.len(), 1);
        assert_eq!(riders[0].seq, 1);

        crate::mailbox::deliver(
            scope,
            "r391346",
            id,
            "priority blocker",
            Some("local:cli:2"),
            None,
        )
        .unwrap();
        let mut nudge = MailNudge::new(
            record.clone(),
            events_log.clone(),
            machine,
            writer,
            human,
            Harness::Agy,
            None,
            true,
        );
        let mut snapshot = nudge.state_machine.snapshot();
        snapshot.state = state::State::Idle;
        nudge.deliver_due(&snapshot);
        assert_eq!(
            nudge.pending_mail_ack.as_ref().map(|p| p.through_seq),
            Some(2),
            "seq 2 submits while seq 1 is claimed"
        );
        let ack_text = nudge
            .pending_mail_ack
            .as_ref()
            .unwrap()
            .confirmation_text
            .clone();
        events_log
            .write(&crate::events::Event::Activity {
                ts_ms: now_ms(),
                turn_id: Some("turn-2".into()),
                source: "agy_session_log".into(),
                confidence: crate::events::Confidence::Exact,
                activity: crate::activity::Activity::UserMessage {
                    text: ack_text,
                    message_id: None,
                    session_id: None,
                },
            })
            .unwrap();
        nudge.observe_acknowledgement(&snapshot);
        assert!(nudge.pending_mail_ack.is_none());

        crate::mailbox::restore_claimed(scope, id, &riders).unwrap();
        crate::mailbox::deliver(
            scope,
            "user",
            id,
            "inbox answer i-v2 (How is v2?): Looks good",
            Some("inbox-answer:i-v2"),
            None,
        )
        .unwrap();
        crate::mailbox::release_pending(scope, id).unwrap();

        nudge.recheck_now();
        nudge.deliver_due(&snapshot);
        assert_eq!(
            nudge.pending_mail_ack.as_ref().map(|p| p.through_seq),
            Some(1),
            "restored earlier seq 1 must submit instead of deadlocking"
        );
        let ack1 = nudge
            .pending_mail_ack
            .as_ref()
            .unwrap()
            .confirmation_text
            .clone();
        events_log
            .write(&crate::events::Event::Activity {
                ts_ms: now_ms(),
                turn_id: Some("turn-1".into()),
                source: "agy_session_log".into(),
                confidence: crate::events::Confidence::Exact,
                activity: crate::activity::Activity::UserMessage {
                    text: ack1,
                    message_id: None,
                    session_id: None,
                },
            })
            .unwrap();
        nudge.observe_acknowledgement(&snapshot);
        assert!(nudge.pending_mail_ack.is_none());

        nudge.recheck_now();
        nudge.deliver_due(&snapshot);
        assert_eq!(
            nudge.pending_mail_ack.as_ref().map(|p| p.through_seq),
            Some(3),
            "owner reply seq 3 submits right after restored seq 1"
        );
    }
}
