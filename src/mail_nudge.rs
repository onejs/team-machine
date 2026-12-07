//! Idle-gated delivery of durable mail to a running agent session.
//!
//! Every runner that hosts an agent harness ticks one [`MailNudge`]: the PTY
//! wrapper from its state ticker, and each embedded runner (Grok over ACP,
//! in-process fx) from its own delivery thread. A runner without it holds due
//! mail that nothing ever submits, since writers, throttle releases and
//! `tm session inbox throttle --flush` only mark rows due and leave delivery to the
//! session's next idle or errored moment.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::events::{EventLog, now_ms};
use crate::harness::Harness;
use crate::state::{self, StateMachine};
use crate::{control, mailbox, session};

/// While idle, re-check the mailbox at most this often before considering a
/// nudge — avoids a dir read every 500ms tick when an agent parks for a while.
const MAIL_NUDGE_CHECK_INTERVAL_MS: u64 = 3_000;

/// How many times one mail batch is submitted without a native acknowledgement
/// before the nudge stops retrying it. The first retry covers a paste the
/// harness really dropped; past that, re-pasting only burns the recipient's
/// turns.
const MAIL_DELIVERY_ATTEMPTS: u32 = 2;

/// Cooldown between retries of an owner reply after `MAIL_DELIVERY_ATTEMPTS`
/// unacknowledged attempts (e.g. while compacting), rather than abandoning it.
const OWNER_REPLY_RETRY_BACKOFF_MS: u64 = 30_000;

fn is_owner_reply(message: &mailbox::Message) -> bool {
    message.from == "user"
        || message
            .client_message_id
            .as_deref()
            .is_some_and(|id| id.starts_with("inbox-answer:"))
}

/// an exhausted batch whose durable marker write failed, retained for retry.
///
/// the batch is excluded from further submissions exactly like a durable
/// cutoff, but its disposition is not finalized: the ticker retries only the
/// marker write on its existing mail-check cadence until it persists, then
/// finalizes. `last_error` names the persistence failure explicitly so the
/// hold is never silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingUndeliverable {
    pub(crate) seqs: Vec<u64>,
    pub(crate) attempts: u32,
    pub(crate) reason: String,
    pub(crate) through_seq: u64,
    pub(crate) last_error: String,
}

/// attempt the durable give-up write for an exhausted batch. on success the
/// caller finalizes its cutoff; on i/o failure the exact snapshot returns
/// for retry, never dropped and never resubmitted as mail.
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

/// retry a pending marker write. on success the caller finalizes its cutoff
/// and clears the hold; on failure the hold persists with the fresh error.
/// mail is never submitted here, only the marker write retried.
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

/// merge a newly exhausted batch into an existing hold while marker writes
/// keep failing. unions seqs (matching the durable marker merge) and keeps
/// the latest attempts, reason, and error. both batches stay held, neither
/// resubmits, and one retry persists the union.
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

/// drop exhausted rows from a nudge snapshot: durably undeliverable mail at
/// or below the cutoff, plus a pending batch whose marker has not persisted
/// yet. new mail past both stays eligible through the normal rules.
pub(crate) fn retain_deliverable(
    unread: &mut Vec<mailbox::Message>,
    through_seq: u64,
    pending: Option<&PendingUndeliverable>,
) {
    unread.retain(|message| {
        message.seq > through_seq && pending.is_none_or(|held| !held.seqs.contains(&message.seq))
    });
}

/// Whether a session's parked state may take a mail nudge. Idle is the
/// ordinary case; errored is the same submission posture — the last turn died
/// and nothing is running — so due mail submits instead of waiting for an idle
/// moment that never comes (a new turn clears the state instead).
fn mail_nudge_parked(state: state::State) -> bool {
    matches!(state, state::State::Idle | state::State::Errored)
}

/// Whether to inject a "read your mail" nudge this tick. We only nudge an
/// agent harness that is parked (idle or errored, see
/// [`mail_nudge_parked`]) and NOT awaiting an answer to its own question (a
/// nudge would otherwise be submitted as that answer), and only when mail
/// newer than the last nudge has arrived — so a non-polling harness gets
/// exactly one prompt per new-mail batch.
/// `idle` is the *edge-aware* readiness signal: either the session is idle
/// right now, or it entered idle since the last tick (see
/// `StateMachine::idle_epoch`), or it sits errored. Sampling the level alone
/// loses every boundary narrower than the 500ms poll, which on a working
/// agent is all of them.
fn should_nudge_mail(
    startup_prompt_pending: bool,
    idle: bool,
    awaiting_answer: bool,
    human_input_pending: bool,
    has_due_mail: bool,
) -> bool {
    !startup_prompt_pending && idle && !awaiting_answer && !human_input_pending && has_due_mail
}

/// The idle auto-nudge text for pending durable messages (held sends, handoff
/// records, policy notes). It carries the message itself so a non-polling
/// harness (e.g. codex) gets the content, not just a pointer. Message bodies
/// are delivered inline (bracketed paste preserves newlines). Empty input
/// degrades to a plain count, but callers only nudge when there is something
/// pending.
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

/// Whether a message must be submitted in a prompt of its own.
///
/// A client-identified send draws an optimistic row in the app that sent it,
/// and giving it its own prompt gives that row one harness message to resolve
/// against. only agent and service mail share a coalescing window.
fn claims_own_prompt(message: &mailbox::Message) -> bool {
    message.is_human()
        || (message.client_message_id.is_some() && message.deliver_after_ms.is_none())
}

/// The leading run of mail this nudge should submit as one prompt.
///
/// Only due mail is eligible, and the batch stops at the first message that is
/// not due yet. That is safe as a prefix because deadlines never decrease
/// across seq (see `mailbox::Message::deliver_after_ms`), so a throttled window
/// is contiguous and can be consumed with a single seq — and because queuing
/// any message without a deadline releases the whole pending queue first, a
/// due-now message can never be stuck behind a scheduled one.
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
    // keep the `[team-machine] mail #N from S:` relay envelope — title.rs parses it
    // to strip the marker and tag provenance when a nudge carries one message.
    // a cli@ sender is any shell with no session: unverified, and a reply has
    // nowhere to go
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
    /// Exactly the snapshot seqs the nudge submitted. The acknowledgement
    /// consumes only these, never older rows the snapshot excluded or newer
    /// rows that arrived after it.
    seqs: Vec<u64>,
    confirmation_text: String,
    client_message_id: Option<String>,
    event_offset: u64,
    idle_epoch_at_injection: u64,
    injected_at_ms: u64,
    /// the identities of the rows this attempt wrote, claimed in the event log
    /// until the acknowledgement receipts them or the attempt is given up, so a
    /// direct send of the same identity cannot write the message a second time
    /// while the harness has not yet shown the first.
    _delivery_claims: Vec<crate::events::DeliveryGuard>,
}

/// What claiming a nudge batch's client identities decided.
enum BatchIdentities {
    /// the rows still to submit, with the claims that keep other routes from
    /// writing the same identities until the attempt resolves.
    Ready(Vec<mailbox::Message>, Vec<crate::events::DeliveryGuard>),
    /// another route is writing one of these identities right now; submit
    /// nothing this pass and look again.
    InFlight,
}

/// Claim every client identity in the batch before any of it is written. A row
/// whose identity already has a receipt reached the harness through a direct
/// send, so it is consumed without a second write. A row whose identity another
/// route is writing waits for that route to finish.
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

/// Consume the mail this nudge submitted, and acknowledge every held send in it.
///
/// Consuming is the exact moment a held send reached the recipient's input, and
/// it is the last moment anything knows which client rows that batch came from.
/// Native harness capture already wrote the client-identified user row. A
/// parser-only harness gets the equivalent injection row here; both paths then
/// persist the same delivery receipt.
fn consume_acknowledged_mail(
    record: &session::SessionRecord,
    events_log: &EventLog,
    harness: Harness,
    pending: &PendingMailAck,
) -> bool {
    match mailbox::consume_seqs(&record.scope, &record.id, &pending.seqs) {
        Ok(consumed) => {
            // the batch resolved: release the flush guard so a later
            // self-flush can pull these rows' successors (or these rows, if
            // they ever legitimately return to pending) instead of skipping
            // them for a nudge that already let go.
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

/// How often an embedded runner's delivery loop samples its session state,
/// the same cadence as the PTY wrapper's state ticker.
const EMBEDDED_TICK: Duration = Duration::from_millis(500);

/// The idle-gated delivery of a session's durable mail.
///
/// A durable message in the store (a held send, a throttled window, a
/// `handoff`, or a policy or service note) is never injected by its writer, so
/// a harness that does not poll its mailbox silently misses it. Every wrapper
/// that runs an agent harness owns one of these and ticks it: the PTY wrapper
/// from its state ticker, an embedded runner from [`MailNudge::spawn`]. When
/// the session is parked and not awaiting an answer to its own question, due
/// mail is submitted inline through the same submission path a live send uses,
/// then consumed once the harness acknowledges it.
pub(crate) struct MailNudge {
    record: session::SessionRecord,
    events_log: EventLog,
    state_machine: Arc<StateMachine>,
    writer: control::SharedPtyWriter,
    human_input: Arc<control::HumanInputState>,
    harness: Harness,
    codex_delivery: Option<crate::activity::CodexDeliveryControl>,
    /// whether a written submission can be lost after the write succeeds. an
    /// agent TUI can drop a paste, so an unacknowledged attempt is reopened at
    /// a later stable parked prompt. an embedded runner's prompt channel
    /// cannot drop one: the turn starts or the runner fails the session, and
    /// reopening there would submit the batch a second time behind a slow
    /// first response.
    submissions_can_drop: bool,
    /// a Claude prompt submitted while another turn is active becomes a
    /// queued command. Its native user-message acknowledgement may not
    /// surface until a later hook rereads the transcript. keep that attempt
    /// in flight so the durable row remains pending without reinjecting it.
    pending_mail_ack: Option<PendingMailAck>,
    /// (head seq, submissions of it). every submission pastes the whole body
    /// and bills a turn, so a batch whose delivery is never acknowledged is
    /// given up on after MAIL_DELIVERY_ATTEMPTS instead of being re-pasted on
    /// every idle prompt.
    delivery_attempts: (u64, u32),
    /// mail through this seq stays on disk for inspection, with its durable
    /// exhaustion marker (`mailbox::Undeliverable`) naming why it will not be
    /// retried. loaded at start so a wrapper restart does not re-paste an
    /// exhausted batch for two more turns.
    undeliverable_through_seq: u64,
    /// an exhausted batch whose marker write failed, held out of every
    /// submission until its marker persists. the cutoff above finalizes only
    /// on durable success, so a failed write never reads as done.
    pending_undeliverable: Option<PendingUndeliverable>,
    last_mail_check_ms: u64,
    last_owner_reply_attempt_ms: u64,
    /// last observed value of the state machine's idle-entry counter; a
    /// change means a turn boundary happened since the previous tick even if
    /// the session is already running again.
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

    /// Run the delivery loop on its own thread for a runner with no state
    /// ticker of its own. The runner drives its state machine from native
    /// turn events, so this only samples it.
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

    /// Look again on the next tick instead of waiting out the check interval.
    pub(crate) fn recheck_now(&mut self) {
        self.last_mail_check_ms = 0;
    }

    /// Consume a submitted batch once the harness shows it, or reopen an
    /// attempt the harness dropped.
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
            // reaching a later stable parked prompt without the queued
            // command ever appearing in native activity proves that
            // attempt was dropped. reopen the batch for a full retry.
            crate::note!(
                "[MAIL:ACK-MISSING] session={} through_seq={} reached a later idle or errored prompt; retrying",
                record.id,
                pending.through_seq
            );
        }
    }

    /// Submit due mail when the session is parked, or during an agy turn.
    ///
    /// The readiness signal is the idle *edge*, not the idle level. A working
    /// agent re-enters idle between turns for less than one 500ms tick (0ms on
    /// live sessions p4343/p4474), so polling `state == Idle` observes the
    /// boundary essentially never and the mail sits until the session exits.
    /// `idle_epoch` latches each entry so the tick after it still sees it. An
    /// edge is rare and perishable, so it also bypasses the periodic check
    /// throttle. The pending-input gate preserves a human's draft
    /// indefinitely, until the draft is sent or cleared.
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
        // a held exhaustion retries only its marker write on this same
        // cadence, never a mail submission.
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
        // an app-server session has no terminal composer to fall back to.
        // leave the mailbox and deferred context untouched until its relay is ready.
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
        if unread
            .first()
            .is_some_and(crate::inbox::answer_has_live_waiter)
        {
            return;
        }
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
        // claim the snapshot before submitting it: a self-flush racing this
        // tick consumes the same rows and prints them to the session itself,
        // so submitting the snapshot as well would deliver every body twice.
        // an empty claim means the flush won and already printed them, so
        // submit nothing. the claim names the snapshot's exact seqs: rows
        // outside it (exhausted older mail, not-due mail) are never owned by
        // this batch.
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
        // a held row whose identity a direct send already delivered is
        // consumed, not written again.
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
                // Keep owner replies queued until the asking session shows them
                // in a turn; back off past the initial burst instead of marking
                // them undeliverable.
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
                // durable, inspection-visible give-up: the rows stay pending
                // (consumption truth untouched) and `tm show mail` names them
                // undeliverable with this reason instead of silent. the cutoff
                // finalizes only after the marker persists; a failed write holds
                // the exact batch pending for a marker-only retry, never a
                // resubmission.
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
                        // a second batch exhausting while writes still fail
                        // merges into the existing hold; overwriting would drop
                        // it and resubmit its mail.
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
        // an idle start's deferred first prompt rides the first submission,
        // whichever route submits first: a held-mail nudge claims it exactly
        // like a live send, past every no-submit exit above. the claim is the
        // atomic file rename, so a racing live send and this nudge cannot both
        // prepend it.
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
        // acting on a passed edge means the state shortcut cannot witness our
        // own submission, so require the authoritative user-message instead.
        // Harnesses with native user-message capture always require the event
        // so terminal redraws/animations are not mistaken for turns.
        // an owner reply is consumed only once its own prompt shows in a turn,
        // never on a state or terminal-redraw shortcut that cannot tell it
        // from other activity.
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
        // a Codex app-server session takes a turn through its relay, the same
        // primitive a live send uses. pasting into its TUI was a second path
        // that failed alone: once the TUI's cwd was deleted, live sends kept
        // landing while every held row sat undelivered for hours (t-mv2ruju6,
        // s27723).
        if let Some(delivery) = self.codex_delivery.as_ref() {
            // the relay answers only once codex opened the turn, so its ok is
            // the delivery receipt.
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
                // a write made after a passed idle edge can be queued behind
                // the turn already running. hold that exact attempt until the
                // delayed native acknowledgement rather than injecting the
                // same rows again.
                self.pending_mail_ack = Some(pending);
                // the durable rows remain pending until the native
                // user-message arrives. every tick checks it and consumes
                // then, without writing the body a second time.
                crate::note!(
                    "[MAIL:AWAITING-ACK] session={} through_seq={} kept pending without reinjection",
                    record.id,
                    max_seq
                );
            } else {
                // a write at a stable idle prompt that produces no native
                // event was parked or dropped. keep the rows eligible for a
                // later full retry so delivery stays lossless.
                let _ = mailbox::clear_nudge_claim(&record.scope, &record.id);
                crate::note!(
                    "[MAIL:UNCONFIRMED] session={} through_seq={} kept pending for retry",
                    record.id,
                    max_seq
                );
            }
        } else {
            // the write failed before any byte reached the harness, so the
            // claimed context is restored for the retry or a later live send.
            // every inject-Ok outcome keeps the claim consumed: the bytes left
            // the wrapper, and re-prepending on a later retry could submit it
            // twice.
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
        // a scheduled command's colored output reached the session with its escape
        // sequences removed, so the text the nudge expects back must not carry
        // them either (t-mw2ginvm-1d3k0, s189842: an answer sat behind unmatched
        // mail for eleven minutes).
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
                // every client-identified send in one window, which is the real
                // shape: `tm send` always mints a client id.
                message.client_message_id = Some(format!("local:cli:{}", message.seq));
                message.deliver_after_ms = Some(deadline);
            }

            // while the window is open, nothing is eligible — so the nudge's
            // `max_unread_seq` stays 0 and `should_nudge_mail` cannot fire.
            assert!(mail_nudge_batch(&queued, deadline - 1).is_empty());
            assert!(!should_nudge_mail(false, true, false, false, false));

            // when it closes, ALL THREE go in one prompt. without the deadline
            // these same three would be capped at one per prompt to keep each
            // client row unambiguous, which is three turns.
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
            // the daemon releases the whole queue whenever it records a message
            // with no deadline, so this ordering cannot occur in practice. assert
            // the prefix rule anyway: it is what lets one acknowledgement retire
            // the batch, and a future caller that skips the release would
            // otherwise silently strand mail behind a five-minute window.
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
            // t-mv2ruju6 P2: a failed marker write must hold the exact batch out
            // of every submission with an explicit error, retry only the marker
            // write, then finalize durably. a second batch exhausting while
            // writes still fail merges into the hold instead of dropping it.
            // uses the production transition, merge, filtering, batching, and
            // marker apis throughout, never copied logic.
            let (_env, _home) = crate::test_env::EnvGuard::temp_state_home();
            let outcome = (|| -> anyhow::Result<()> {
                let scope = "testscope";
                let agent = "recipient1";
                crate::mailbox::deliver(scope, "worker1", agent, "due one", None, None)?;
                crate::mailbox::deliver(scope, "worker2", agent, "due two", None, None)?;
                // the ticker claims before it counts attempts; the give-up clears.
                let claimed = crate::mailbox::claim_nudge_batch(scope, agent, &[1, 2])?;
                assert_eq!(claimed.len(), 2);
                // deterministic write failure: a directory at the tmp path the
                // recorder writes, so no permission trick and no root exemption.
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
                // no resubmission while held: production filtering plus batching.
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert!(unread.is_empty(), "held batch submits nothing");
                let now = crate::events::now_ms();
                assert!(super::mail_nudge_batch(&unread, now).is_empty());
                assert!(!super::should_nudge_mail(false, true, false, false, false));
                // new mail past the hold stays eligible through normal rules.
                crate::mailbox::deliver(scope, "worker3", agent, "new three", None, None)?;
                let mut unread = crate::mailbox::read_unread(scope, agent)?;
                super::retain_deliverable(&mut unread, 0, Some(&held));
                assert_eq!(
                    unread.iter().map(|m| m.seq).collect::<Vec<_>>(),
                    vec![3],
                    "only new mail selects while held"
                );
                // a second batch exhausting before writes recover merges into the
                // hold; overwriting would drop [1, 2] and resubmit its mail.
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
                // restore writes, then persist the union with one marker-only retry.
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
                // restart reloads the durable cutoff and resubmits nothing old.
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
                // consumption still works through normal rules for both kinds.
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
            // Simulate two prior failed attempts (e.g. session compacted twice) and
            // confirm the owner reply is NOT marked undeliverable while still inside
            // the retry backoff.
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

            // Once the asking session's event log shows the reply in a turn,
            // observe_acknowledgement consumes it.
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
        // seq 1 arrives held, rides a turn, and leaves pending while seq 2 is delivered.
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

        // seq 2 arrives due and is nudged while seq 1 is out on its ride.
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
        // Acknowledge seq 2 so it consumes.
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

        // seq 1's ride fails to settle and returns to pending, followed by seq 3 (owner reply).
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

        // seq 1 must still submit (not deadlock behind already-consumed seq 2), then seq 3 follows.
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
