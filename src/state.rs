use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::activity::QuestionOption;
use crate::ansi;
use crate::events::{self, Event, EventLog, TurnStatus};
use crate::harness::{Harness, Markers};
use crate::session::{PendingQuestion, ProviderLimitWedge, SessionRecord};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Thinking,
    ToolCall,
    Idle,
    LimitWedged,
    /// the last native turn ended `errored` and no newer turn started; the process may still sit at its prompt, so not `exited`, but it must not read as `running`.
    Errored,
    Exited,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Thinking => "thinking",
            State::ToolCall => "tool_call",
            State::Idle => "idle",
            State::LimitWedged => "limit_wedged",
            State::Errored => "errored",
            State::Exited => "exited",
        }
    }
}

/// recent decoded text kept for marker matching and question extraction, bounded.
const RECENT_WINDOW: usize = 8 * 1024;
const IDLE_AFTER_MS: u64 = 1_500;

/// a limit-banner sighting from unstructured text must survive this long with no model work before it confirms into a wedge: a real refusal stalls the session, while an echo (test literal, file view, grep hit) is followed by model work within seconds. See [`StateMachine::consider_provider_limit_candidate`].
const PROVIDER_LIMIT_CONFIRM_AFTER_MS: u64 = 30_000;

/// how long an open native turn may go without terminal output before the quiet-time heuristic overrides it: a live agent TUI repaints its spinner several times a second, so this much silence means the harness is parked.
const NATIVE_TURN_IDLE_AFTER_MS: u64 = 60_000;

/// the same override while a native tool call runs: Antigravity's TUI paints nothing during a long command, so a minute of silence read a session mid-`find` as idle. the bound still ends a turn whose tool never reported back.
const NATIVE_TOOL_IDLE_AFTER_MS: u64 = 30 * 60_000;
/// stripped-text carry between codex chunks so a footer trigger phrase split across a chunk boundary still matches; longer than the phrase.
const TRIGGER_TAIL_BYTES: usize = 48;

/// a send injected while a previous turn was active: if the harness drops the submit Enter (a redraw), the text sits unsubmitted when the turn ends. the ticker retries Enter at a stable Idle without the user message appearing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQueuedSend {
    pub text: String,
    pub events_offset: u64,
    pub idle_epoch_at_injection: u64,
    pub client_message_id: Option<String>,
    pub injected_at_ms: u64,
}

pub struct StateMachine {
    inner: Arc<Mutex<Inner>>,
    command_only: bool,
}

#[derive(Clone, Copy)]
enum NativeTurn {
    Closed,
    Active {
        last_progress_ms: u64,
        tool_running: bool,
    },
    Quiet,
}

impl NativeTurn {
    fn is_active(self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

struct Inner {
    state: State,
    awaiting_answer: bool,
    pending_question: Option<PendingQuestion>,
    provider_limit_wedge: Option<ProviderLimitWedge>,
    /// turn id where `provider_limit_wedge` was observed, so grace-allowance activity on that turn cannot clear the wedge before a new turn.
    wedged_turn_id: Option<String>,
    pending_limit_candidate: Option<PendingLimitCandidate>,
    provider_limit_alert_emitted: bool,
    activity_question: Option<PendingQuestion>,
    answered_screen_request: Option<String>,
    /// a codex selection dialog or Claude's safeguards pause dialog detected on the rendered screen (`codex_modal.rs`): set while visible, cleared when a render no longer shows it, never by `clear_question`; an injected answer resolves it only once the repaint removes the dialog.
    screen_question: Option<PendingQuestion>,
    /// the same dialog classified as a model-downgrade prompt, which the ticker auto-declines to keep the capable model; tracked in lockstep with `screen_question`.
    screen_downgrade: Option<crate::codex_modal::DowngradeDialog>,
    /// armed only on a genuine appearance (absent to present), set by `take_downgrade_decline`, re-armed when a fresh render re-detects the dialog: the decline fires once per appearance so the ticker never injects keystrokes off a stale screen.
    downgrade_emitted: bool,
    /// stamped with `now_ms` when a codex downgrade prompt appears; the codex transport uses it to tell an involuntary model downgrade (a tier drop shortly after a prompt) from a deliberate `/model` switch. only codex sessions wire it (`set_downgrade_witness`).
    downgrade_witness: Option<Arc<AtomicU64>>,
    dialog_ring: Vec<u8>,
    /// chunks left to keep re-rendering after a dialog trigger fired with no dialog confirmed yet (draws straddle chunks).
    dialog_watch: u8,
    /// Claude's hook said it is about to ask for permission: the screen is read until the prompt shows or the tool moves on.
    permission_expected: bool,
    /// consecutive renders without a dialog while `screen_question` is held: codex repaints continuously, so a lone mid-repaint frame misses it; the hold clears only after `DIALOG_CLEAR_MISSES` misses so one frame cannot drop `awaiting_answer`.
    dialog_miss_streak: u8,
    trigger_tail: String,
    native_turn: NativeTurn,
    /// transitions into `Idle`, consumed by the mail nudge as an edge: a working agent passes through idle in windows far shorter than the 500ms poll (0ms measured, `idle` and the next `running` share a millisecond), so sampling the level strands every durable message.
    idle_epoch: u64,
    /// whether the last emitted state was `Idle`, so `idle_epoch` counts real entries.
    has_reached_prompt: bool,
    agy_trust_prompt: bool,
    agy_trust_confirmed: bool,
    chunks_received: usize,
    last_emit_was_idle: bool,
    recent_text: String,
    pending_utf8: Vec<u8>,
    stripper: ansi::Stripper,
    last_chunk_at: Instant,
    last_chunk_ms: u64,
    last_emit_ms: u64,
    markers: Markers,
    harness: Harness,
    events: EventLog,
    queued_sends: Vec<PendingQueuedSend>,
}

/// `first_seen_ms` never moves once set: a retry loop reprinting the banner must not postpone confirmation forever.
#[derive(Debug, Clone)]
struct PendingLimitCandidate {
    reason: String,
    first_seen_ms: u64,
}

impl StateMachine {
    pub(crate) fn for_command(harness: Harness, events: EventLog) -> Self {
        let mut machine = Self::new(harness, events);
        machine.command_only = true;
        machine
    }

    pub fn new(harness: Harness, events: EventLog) -> Self {
        let now = events::now_ms();
        // shells prove input readiness with a prompt or completed line (see `Harness::is_prompt_ready`), so an initializer banner must not latch readiness; unknown harnesses stay optimistic.
        let has_reached_prompt = !harness.has_conversation_turns() && harness != Harness::Shell;
        StateMachine {
            command_only: false,
            inner: Arc::new(Mutex::new(Inner {
                state: State::Running,
                has_reached_prompt,
                agy_trust_prompt: false,
                agy_trust_confirmed: false,
                chunks_received: 0,
                awaiting_answer: false,
                pending_question: None,
                provider_limit_wedge: None,
                wedged_turn_id: None,
                pending_limit_candidate: None,
                provider_limit_alert_emitted: false,
                activity_question: None,
                answered_screen_request: None,
                screen_question: None,
                screen_downgrade: None,
                downgrade_emitted: false,
                downgrade_witness: None,
                dialog_ring: Vec::new(),
                dialog_watch: 0,
                permission_expected: false,
                dialog_miss_streak: 0,
                trigger_tail: String::new(),
                native_turn: NativeTurn::Closed,
                idle_epoch: 0,
                last_emit_was_idle: false,
                recent_text: String::new(),
                pending_utf8: Vec::new(),
                stripper: ansi::Stripper::default(),
                last_chunk_at: Instant::now(),
                last_chunk_ms: now,
                last_emit_ms: now,
                markers: Markers::for_harness(harness),
                harness,
                events,
                queued_sends: Vec::new(),
            })),
        }
    }

    pub fn handle_chunk(&self, bytes: &[u8]) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        let now = events::now_ms();
        inner.last_chunk_at = Instant::now();
        inner.last_chunk_ms = now;
        inner.chunks_received = inner.chunks_received.saturating_add(1);
        if self.command_only {
            return;
        }

        // pty reads split anywhere: hold an unfinished trailing utf-8 sequence for the next read and keep the stripper state across reads.
        let stripped = if inner.pending_utf8.is_empty() {
            let end = crate::transcript::complete_utf8_prefix(bytes);
            let stripped = inner.stripper.push(&String::from_utf8_lossy(&bytes[..end]));
            inner.pending_utf8.extend_from_slice(&bytes[end..]);
            stripped
        } else {
            let mut joined = std::mem::take(&mut inner.pending_utf8);
            joined.extend_from_slice(bytes);
            let end = crate::transcript::complete_utf8_prefix(&joined);
            let stripped = inner
                .stripper
                .push(&String::from_utf8_lossy(&joined[..end]));
            joined.drain(..end);
            inner.pending_utf8 = joined;
            stripped
        };
        inner.recent_text.push_str(&stripped);
        if inner.recent_text.len() > RECENT_WINDOW {
            // trim to a char boundary; byte slicing panics on multi-byte UTF-8 (box-drawing in Claude's TUI).
            let cut = inner.recent_text.len() - RECENT_WINDOW;
            let safe = round_up_to_char_boundary(&inner.recent_text, cut);
            inner.recent_text = inner.recent_text[safe..].to_string();
        }
        if !inner.has_reached_prompt
            && (inner.harness.is_prompt_ready(&inner.recent_text) || inner.native_turn.is_active())
        {
            inner.has_reached_prompt = true;
        }
        if inner.harness == Harness::Agy
            && !inner.agy_trust_confirmed
            && inner
                .recent_text
                .contains("Do you trust the contents of this project?")
            && inner.recent_text.contains("Yes, I trust this folder")
        {
            inner.agy_trust_prompt = true;
        }
        let provider_limit = inner
            .recent_text
            .lines()
            .rev()
            .filter(|line| crate::harness_filter::is_hard_provider_limit(line))
            .max_by_key(|line| {
                let lower = line.to_ascii_lowercase();
                (lower.contains("session limit"), lower.contains("resets "))
            })
            .map(str::trim)
            .map(str::to_string);
        if let Some(reason) = provider_limit {
            consider_limit_candidate_inner(&mut inner, &reason, now);
        }

        // codex selection dialogs and Claude's "Session paused" dialog never reach the structured transport and their rows squash in the stripped stream, so they are detected on the rendered screen, gated behind a cheap trigger (re-run while visible) to keep the hot path regex-only. See `codex_modal.rs`.
        if matches!(inner.harness, Harness::Codex | Harness::Claude) {
            crate::codex_modal::append_ring(&mut inner.dialog_ring, bytes);
            // match across the previous chunk's tail so a footer straddling a chunk boundary still fires.
            let mut trigger_text = std::mem::take(&mut inner.trigger_tail);
            trigger_text.push_str(&stripped);
            let may_open = if inner.harness == Harness::Codex {
                crate::codex_modal::chunk_may_open_dialog(&trigger_text)
            } else {
                crate::codex_modal::chunk_may_open_claude_pause(&trigger_text)
            };
            if may_open {
                inner.dialog_watch = crate::codex_modal::DIALOG_WATCH_CHUNKS;
            }
            let keep = round_up_to_char_boundary(
                &trigger_text,
                trigger_text.len().saturating_sub(TRIGGER_TAIL_BYTES),
            );
            inner.trigger_tail = trigger_text[keep..].to_string();
            if inner.dialog_watch > 0
                || inner.permission_expected
                || inner.screen_question.is_some()
            {
                read_dialog(&mut inner, now);
            }

            // footer-model downgrade detection is not done from the PTY: the safety net reads codex's `turn_context.model` in `activity/codex_transport.rs` and correlates a tier drop with `downgrade_witness`.
        }

        let before = state_question_tuple(&inner);
        // a native harness's structured transport owns the run/idle edge via `mark_native_turn_started`/`mark_native_turn_ended`. its TUI keeps repainting after a turn ends and the marker classifier answers `running` for unrecognized bytes, which latched finished sessions `running` for hours; raw PTY output may only move state while a native turn is open.
        let native_transport =
            crate::activity::source_for(inner.harness) == crate::activity::ActivitySource::Native;
        inner.state = if inner.activity_question.is_some() {
            State::Idle
        } else if native_transport && !inner.native_turn.is_active() {
            inner.state
        } else {
            classify(&inner.recent_text, &inner.markers)
        };
        recompute_question(&mut inner);
        if inner.provider_limit_wedge.is_some() {
            inner.state = State::LimitWedged;
        } else if inner.awaiting_answer {
            inner.state = State::Idle;
        }
        if before != state_question_tuple(&inner) {
            emit_state(&mut inner, now);
        }
    }

    pub fn mark_activity_question(
        &self,
        prompt: &str,
        options: Option<Vec<QuestionOption>>,
        approval: bool,
    ) {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        let before = state_question_tuple(&inner);
        inner.activity_question = Some(PendingQuestion {
            prompt: prompt.to_string(),
            options,
            request_id: Some(crate::federation::random_hex(16)),
            approval,
            accepts_text: false,
        });
        inner.state = State::Idle;
        recompute_question(&mut inner);
        if before != state_question_tuple(&inner) {
            let now = events::now_ms();
            emit_state(&mut inner, now);
        }
    }

    pub(crate) fn mark_native_input_ready(&self) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        inner.has_reached_prompt = true;
        if inner.native_turn.is_active()
            || inner.provider_limit_wedge.is_some()
            || !matches!(inner.state, State::Running)
        {
            return;
        }
        inner.state = State::Idle;
        recompute_question(&mut inner);
        emit_state(&mut inner, events::now_ms());
    }

    pub(crate) fn mark_native_progress(&self, tool_running: Option<bool>) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        let was_running = match inner.native_turn {
            NativeTurn::Closed => return,
            NativeTurn::Active { tool_running, .. } => tool_running,
            NativeTurn::Quiet => false,
        };
        if inner.state == State::Exited {
            return;
        }
        let now = events::now_ms();
        inner.native_turn = NativeTurn::Active {
            last_progress_ms: now,
            tool_running: tool_running.unwrap_or(was_running),
        };
        if inner.state == State::Idle
            && !inner.awaiting_answer
            && inner.provider_limit_wedge.is_none()
        {
            inner.state = State::Running;
            emit_state(&mut inner, now);
        }
    }

    pub fn mark_native_turn_started(&self) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        inner.has_reached_prompt = true;
        let before = state_question_tuple(&inner);
        let now = events::now_ms();
        inner.native_turn = NativeTurn::Active {
            last_progress_ms: now,
            tool_running: false,
        };
        inner.wedged_turn_id = None;
        if !inner.awaiting_answer && inner.provider_limit_wedge.is_none() {
            inner.state = State::Running;
        }
        if before != state_question_tuple(&inner) {
            emit_state(&mut inner, now);
        }
    }

    /// an `errored` turn leaves the session `Errored` (the process may still sit at its prompt) so the roster says the turn failed; every other outcome returns to `Idle`. a later [`StateMachine::mark_native_turn_started`] clears it.
    pub fn mark_native_turn_ended(&self, status: TurnStatus) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        inner.has_reached_prompt = true;
        let before = state_question_tuple(&inner);
        inner.native_turn = NativeTurn::Closed;
        if matches!(status, TurnStatus::Errored) {
            inner.wedged_turn_id = None;
        }
        recompute_question(&mut inner);
        inner.state = if inner.provider_limit_wedge.is_some() {
            State::LimitWedged
        } else if matches!(status, TurnStatus::Errored) {
            State::Errored
        } else {
            State::Idle
        };
        if before != state_question_tuple(&inner) {
            let now = events::now_ms();
            emit_state(&mut inner, now);
        }
    }

    /// wedges immediately because the source is the provider (a structured quota-refusal event or API error), not scrollback text. raw sightings on harnesses without structured errors go through [`StateMachine::consider_provider_limit_candidate`]; claude and codex require the structured path.
    /// sticky across bounced prompts and idle transitions: only a later non-zero model invocation proves service resumed.
    pub fn mark_provider_limit_wedged(&self, reason: &str) {
        self.mark_provider_limit_wedged_for_turn(reason, None);
    }

    pub(crate) fn mark_provider_limit_wedged_for_turn(&self, reason: &str, turn_id: Option<&str>) {
        let reason = reason.trim();
        if reason.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.harness, Harness::Claude)
            && inner.native_turn.is_active()
            && let Some(turn_id) = turn_id
        {
            inner.wedged_turn_id = Some(turn_id.to_string());
        }
        let now = events::now_ms();
        mark_provider_limit_wedged_inner(&mut inner, reason, now, true);
    }

    /// confirms into a wedge on [`StateMachine::tick`] after `PROVIDER_LIMIT_CONFIRM_AFTER_MS` with no model work. claude and codex ignore these: echoed terminal text is no evidence of their own provider refusing.
    pub fn consider_provider_limit_candidate(&self, reason: &str) {
        let reason = reason.trim();
        if reason.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("state machine poisoned");
        let now = events::now_ms();
        consider_limit_candidate_inner(&mut inner, reason, now);
    }

    /// model work (tool calls, assistant text, usage, user prompts) calls this: output after the sighting proves the provider is answering.
    pub fn clear_provider_limit_candidate(&self) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        inner.pending_limit_candidate = None;
    }

    #[cfg(test)]
    pub fn backdate_limit_candidate_for_test(&self) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        let candidate = inner
            .pending_limit_candidate
            .as_mut()
            .expect("a limit sighting must be pending");
        candidate.first_seen_ms =
            crate::events::now_ms().saturating_sub(PROVIDER_LIMIT_CONFIRM_AFTER_MS + 1);
    }

    #[cfg(test)]
    pub fn has_provider_limit_candidate_for_test(&self) -> bool {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .pending_limit_candidate
            .is_some()
    }

    pub fn mark_provider_limit_recovered(&self) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        mark_provider_limit_recovered_inner(&mut inner);
    }

    pub(crate) fn mark_provider_limit_recovered_for_turn(&self, turn_id: Option<&str>) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if inner.wedged_turn_id.is_some()
            && (turn_id.is_none() || turn_id == inner.wedged_turn_id.as_deref())
        {
            return;
        }
        mark_provider_limit_recovered_inner(&mut inner);
    }

    /// the ticker calls this only after persisting the snapshot, so the alert can name the account reset stored on the durable record.
    pub fn take_provider_limit_alert(&self) -> bool {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if inner.provider_limit_wedge.is_none() || inner.provider_limit_alert_emitted {
            return false;
        }
        inner.provider_limit_alert_emitted = true;
        true
    }

    pub fn update_provider_limit_reset(&self, reset_at_ms: u64) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if let Some(ref mut wedge) = inner.provider_limit_wedge
            && wedge.reset_at_ms.is_none()
        {
            wedge.reset_at_ms = Some(reset_at_ms);
        }
    }

    /// rendered on demand from the dialog ring: one render per delivery, nothing on the output hot path.
    pub fn claude_settings_panel_open(&self) -> bool {
        let inner = self.inner.lock().expect("state machine poisoned");
        inner.harness == Harness::Claude
            && crate::codex_modal::claude_settings_panel(
                &crate::terminal_engine::render_inferred(&inner.dialog_ring).screen,
            )
    }

    pub fn clear_question(&self) {
        self.clear_question_matching(None);
    }

    pub(crate) fn clear_question_matching(&self, request_id: Option<&str>) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if request_id.is_some()
            && request_id
                != inner
                    .pending_question
                    .as_ref()
                    .and_then(|q| q.request_id.as_deref())
        {
            return;
        }
        let before = state_question_tuple(&inner);
        if let Some(question) = &inner.pending_question
            && inner
                .screen_question
                .as_ref()
                .is_some_and(|screen| screen.request_id == question.request_id)
        {
            inner.answered_screen_request = question.request_id.clone();
        }
        inner.activity_question = None;
        inner.awaiting_answer = false;
        inner.pending_question = None;
        if before != state_question_tuple(&inner) {
            let now = events::now_ms();
            emit_state(&mut inner, now);
        }
    }

    /// Claude fires a hook as it opens a permission prompt, and the next hook means the tool moved on.
    pub(crate) fn expect_permission(&self, expected: bool) {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .permission_expected = expected;
    }

    /// true when the answer is typed into the prompt rather than picked from it.
    pub(crate) fn answer_is_typed(&self, label: &str) -> bool {
        let inner = self.inner.lock().expect("state machine poisoned");
        inner.pending_question.as_ref().is_some_and(|question| {
            question.accepts_text
                && !question
                    .options
                    .iter()
                    .flatten()
                    .any(|option| option.label == label)
        })
    }

    pub(crate) fn answer_request_keys(
        &self,
        request_id: &str,
        label: &str,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let inner = self.inner.lock().expect("state machine poisoned");
        let Some(question) = inner
            .pending_question
            .as_ref()
            .filter(|question| question.request_id.as_deref() == Some(request_id))
        else {
            anyhow::bail!("This request is no longer pending");
        };
        if inner
            .screen_question
            .as_ref()
            .and_then(|q| q.request_id.as_deref())
            != question.request_id.as_deref()
        {
            return Ok(None);
        }
        let screen = crate::terminal_engine::render_inferred(&inner.dialog_ring).screen;
        let dialog = match inner.harness {
            Harness::Codex => crate::codex_modal::parse_dialog(&screen),
            Harness::Claude => crate::codex_modal::parse_claude_dialog(&screen),
            _ => None,
        };
        let keys = dialog
            .filter(|dialog| {
                dialog.prompt == question.prompt
                    && dialog.choices().eq(question.options.iter().flatten())
            })
            .and_then(|dialog| dialog.selection_keys(label))
            .ok_or_else(|| {
                anyhow::anyhow!("The provider's choices changed before the answer could be sent")
            })?;
        Ok(Some(keys))
    }

    /// promote to Idle after quiet time, refresh awaiting_answer, and confirm a pending limit sighting that survived with no model work.
    pub fn tick(&self) {
        if self.command_only {
            return;
        }
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        let now = events::now_ms();
        if inner.provider_limit_wedge.is_none()
            && let Some(candidate) = inner.pending_limit_candidate.as_ref()
            && now.saturating_sub(candidate.first_seen_ms) >= PROVIDER_LIMIT_CONFIRM_AFTER_MS
        {
            let reason = candidate.reason.clone();
            mark_provider_limit_wedged_inner(&mut inner, &reason, now, false);
        }
        if inner
            .provider_limit_wedge
            .as_ref()
            .is_some_and(|wedge| wedge.reset_at_ms.is_none())
        {
            let reset_at = inner.provider_limit_wedge.as_ref().and_then(|wedge| {
                parse_reset_from_reason_or_recent(&wedge.reason, &inner.recent_text, now)
            });
            if let (Some(reset_at), Some(wedge)) = (reset_at, inner.provider_limit_wedge.as_mut()) {
                wedge.reset_at_ms = Some(reset_at);
            }
        }
        if inner.provider_limit_wedge.is_some() {
            return;
        }
        // the prompt may be fully drawn before its hook arrives, and nothing repaints it after.
        if inner.permission_expected {
            read_dialog(&mut inner, now);
        }
        let since_chunk = now.saturating_sub(inner.last_chunk_ms);
        // a native turn-start outranks the 1.5s quiet heuristic since a live turn pauses longer while the model thinks, but not forever: Claude Code fires Stop on finish but not on interrupt, so an interrupted session latched `running` and every durable message stranded behind the idle-only mail nudge.
        if let NativeTurn::Active {
            last_progress_ms,
            tool_running,
        } = inner.native_turn
        {
            let quiet_limit = if tool_running {
                NATIVE_TOOL_IDLE_AFTER_MS
            } else {
                NATIVE_TURN_IDLE_AFTER_MS
            };
            if now.saturating_sub(last_progress_ms.max(inner.last_chunk_ms)) >= quiet_limit {
                inner.native_turn = NativeTurn::Quiet;
            }
        }
        if inner.native_turn.is_active() {
            let before = state_question_tuple(&inner);
            recompute_question(&mut inner);
            if inner.awaiting_answer {
                inner.state = State::Idle;
            }
            if before != state_question_tuple(&inner) {
                emit_state(&mut inner, now);
            }
        } else if (since_chunk >= IDLE_AFTER_MS
            || (crate::activity::source_for(inner.harness)
                == crate::activity::ActivitySource::Native
                && inner.has_reached_prompt))
            && !matches!(inner.state, State::Idle | State::Errored)
        {
            // an inactive native harness can take input once its composer appears even while it repaints (muse resume emits cursor-only frames continuously, so waiting for silence strands its first send).
            let ready =
                inner.has_reached_prompt || inner.harness.is_prompt_ready(&inner.recent_text);
            if ready {
                inner.has_reached_prompt = true;
                inner.state = State::Idle;
                recompute_question(&mut inner);
                emit_state(&mut inner, now);
            }
        } else if matches!(inner.state, State::Idle) {
            let prev_await = inner.awaiting_answer;
            let prev_question = inner.pending_question.clone();
            recompute_question(&mut inner);
            if prev_await != inner.awaiting_answer || prev_question != inner.pending_question {
                emit_state(&mut inner, now);
            }
        }
    }

    pub fn mark_exited(&self, _code: i32) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if matches!(inner.state, State::Exited) {
            return;
        }
        inner.state = State::Exited;
        inner.awaiting_answer = false;
        inner.pending_question = None;
        inner.pending_limit_candidate = None;
        inner.activity_question = None;
        inner.screen_question = None;
        inner.screen_downgrade = None;
        inner.downgrade_emitted = false;
        inner.dialog_miss_streak = 0;
        inner.dialog_ring = Vec::new();
        let now = events::now_ms();
        emit_state(&mut inner, now);
    }

    /// lets the codex transport correlate a model tier drop with a recently seen downgrade prompt; other harnesses leave it unset.
    pub fn set_downgrade_witness(&self, witness: Arc<AtomicU64>) {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .downgrade_witness = Some(witness);
    }

    /// at most once per dialog appearance, only while a freshly detected downgrade dialog is on screen: the ticker can only inject when a live render shows the dialog, never off a stale flag.
    pub fn take_downgrade_decline(&self) -> Option<crate::codex_modal::DowngradeDialog> {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if inner.downgrade_emitted {
            return None;
        }
        let dialog = inner.screen_downgrade.clone()?;
        inner.downgrade_emitted = true;
        Some(dialog)
    }

    pub fn take_agy_trust_confirmation(&self) -> bool {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if inner.agy_trust_prompt && !inner.agy_trust_confirmed {
            inner.agy_trust_confirmed = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn claude_switch_awaits_enter(&self) -> bool {
        let inner = self.inner.lock().expect("state machine poisoned");
        crate::codex_modal::claude_switch_awaits_enter(
            &crate::terminal_engine::render_inferred(&inner.dialog_ring).screen,
        )
    }

    pub(crate) fn claude_mode(&self) -> Option<&'static str> {
        let inner = self.inner.lock().expect("state machine poisoned");
        crate::codex_modal::claude_mode_on_screen(
            &crate::terminal_engine::render_inferred(&inner.dialog_ring).screen,
        )
    }

    /// callers sending a key that is destructive against an idle composer need terminal freshness even when native activity says running.
    pub fn ms_since_last_chunk(&self) -> u64 {
        let inner = self.inner.lock().expect("state machine poisoned");
        events::now_ms().saturating_sub(inner.last_chunk_ms)
    }

    #[cfg(test)]
    pub fn set_last_chunk_ms(&self, value: u64) {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .last_chunk_ms = value;
    }

    /// callers latch the value and act when it moves, so a turn boundary narrower than their poll interval is observed exactly once.
    pub fn idle_epoch(&self) -> u64 {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .idle_epoch
    }

    pub(crate) fn with_idle<T>(&self, write: impl FnOnce() -> T) -> Option<T> {
        let inner = self.inner.lock().expect("state machine poisoned");
        if inner.state != State::Idle || inner.native_turn.is_active() || inner.awaiting_answer {
            return None;
        }
        Some(write())
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let inner = self.inner.lock().expect("state machine poisoned");
        StateSnapshot {
            state: inner.state,
            awaiting_answer: inner.awaiting_answer,
            pending_question: inner.pending_question.clone(),
            provider_limit_wedge: inner.provider_limit_wedge.clone(),
            downgrade_dialog: inner.screen_downgrade.clone(),
            last_change_ms: inner.last_emit_ms,
        }
    }

    pub fn register_queued_send(&self, send: PendingQueuedSend) {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .queued_sends
            .push(send);
    }

    pub fn queued_sends(&self) -> Vec<PendingQueuedSend> {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .queued_sends
            .clone()
    }

    pub fn has_queued_sends(&self) -> bool {
        !self
            .inner
            .lock()
            .expect("state machine poisoned")
            .queued_sends
            .is_empty()
    }

    pub fn retain_queued_sends<F>(&self, f: F)
    where
        F: FnMut(&PendingQueuedSend) -> bool,
    {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .queued_sends
            .retain(f);
    }

    /// `injected_at_ms` alone is not unique (two sends in one millisecond share it), so retire by message identity.
    pub fn remove_queued_send(&self, send: &PendingQueuedSend) {
        let mut inner = self.inner.lock().expect("state machine poisoned");
        if let Some(pos) = inner.queued_sends.iter().position(|p| p == send) {
            inner.queued_sends.remove(pos);
        }
    }

    pub fn clear_queued_sends(&self) {
        self.inner
            .lock()
            .expect("state machine poisoned")
            .queued_sends
            .clear();
    }
}

#[derive(Debug, Clone)]
pub struct StateSnapshot {
    pub state: State,
    pub awaiting_answer: bool,
    pub pending_question: Option<PendingQuestion>,
    pub provider_limit_wedge: Option<ProviderLimitWedge>,
    pub downgrade_dialog: Option<crate::codex_modal::DowngradeDialog>,
    pub last_change_ms: u64,
}

fn emit_state(inner: &mut Inner, now: u64) {
    let idle = matches!(inner.state, State::Idle);
    if idle && !inner.last_emit_was_idle {
        inner.idle_epoch = inner.idle_epoch.saturating_add(1);
    }
    inner.last_emit_was_idle = idle;
    inner.last_emit_ms = now;
    let event = Event::State {
        ts_ms: now,
        state: inner.state,
        awaiting_answer: inner.awaiting_answer,
        question: inner
            .pending_question
            .as_ref()
            .map(|question| question.prompt.clone()),
        pending_question: inner.pending_question.clone(),
    };
    let _ = inner.events.write(&event);
}

fn consider_limit_candidate_inner(inner: &mut Inner, reason: &str, now: u64) {
    if matches!(inner.harness, Harness::Codex | Harness::Claude)
        || matches!(inner.state, State::Exited)
        || inner.provider_limit_wedge.is_some()
    {
        return;
    }
    match inner.pending_limit_candidate.as_mut() {
        Some(candidate) => candidate.reason = reason.to_string(),
        None => {
            inner.pending_limit_candidate = Some(PendingLimitCandidate {
                reason: reason.to_string(),
                first_seen_ms: now,
            })
        }
    }
}

fn mark_provider_limit_recovered_inner(inner: &mut Inner) {
    inner.pending_limit_candidate = None;
    inner.wedged_turn_id = None;
    if inner.provider_limit_wedge.take().is_none() {
        return;
    }
    // the raw screen banner stays in the rolling marker window after a successful model invocation; discard it so the next repaint cannot recreate the wedge just proved recovered.
    inner.recent_text.clear();
    inner.provider_limit_alert_emitted = false;
    if inner.state == State::LimitWedged {
        inner.state = if inner.native_turn.is_active() && !inner.awaiting_answer {
            State::Running
        } else {
            State::Idle
        };
    }
    let now = events::now_ms();
    emit_state(inner, now);
}

fn parse_reset_from_reason_or_recent(reason: &str, recent_text: &str, now: u64) -> Option<u64> {
    crate::accounts::parse_claude_reset_line(reason, now)
        .or_else(|| crate::accounts::parse_quota_reset_at(reason, now))
        .or_else(|| {
            recent_text
                .lines()
                .rev()
                .find_map(|line| crate::accounts::parse_claude_reset_line(line, now))
        })
}

fn mark_provider_limit_wedged_inner(
    inner: &mut Inner,
    reason: &str,
    now: u64,
    provider_event: bool,
) {
    if matches!(inner.state, State::Exited) || inner.provider_limit_wedge.is_some() {
        return;
    }
    let reset_at_ms = parse_reset_from_reason_or_recent(reason, &inner.recent_text, now);
    inner.provider_limit_wedge = Some(ProviderLimitWedge {
        provider_event,
        detected_at_ms: now,
        reason: reason.to_string(),
        reset_at_ms,
    });
    emit_state(inner, now);
}

fn state_question_tuple(inner: &Inner) -> (State, bool, Option<PendingQuestion>) {
    (
        inner.state,
        inner.awaiting_answer,
        inner.pending_question.clone(),
    )
}

fn classify(recent: &str, markers: &Markers) -> State {
    let tail_len = recent.len().min(2048);
    let start = recent.len() - tail_len;
    let safe = round_up_to_char_boundary(recent, start);
    let tail = &recent[safe..];
    if markers
        .tool_call
        .iter()
        .any(|needle| !needle.is_empty() && tail.contains(needle))
    {
        return State::ToolCall;
    }
    if markers
        .thinking
        .iter()
        .any(|needle| !needle.is_empty() && tail.contains(needle))
    {
        return State::Thinking;
    }
    State::Running
}

/// a codex or Claude prompt read off the rendered screen into `screen_question`, or its hold released once it is gone.
fn read_dialog(inner: &mut Inner, now: u64) {
    let rendered = crate::terminal_engine::render_inferred(&inner.dialog_ring);
    let dialog = if inner.harness == Harness::Codex {
        crate::codex_modal::parse_dialog(&rendered.screen)
            .map(|dialog| (dialog.downgrade(), dialog.into_pending_question()))
    } else {
        crate::codex_modal::claude_dialog(&rendered.screen).map(|question| (None, question))
    };
    match dialog {
        Some((downgrade, mut question)) => {
            // dialog visible: (re)assert the hold. a known downgrade prompt is flagged for the ticker to auto-decline, armed only on a genuine appearance so it injects once per dialog.
            if downgrade.is_some() && inner.screen_downgrade.is_none() {
                inner.downgrade_emitted = false;
                // a downgrade prompt just appeared, so a model tier drop in the next couple of minutes is involuntary (prevention bypassed), not a `/model` switch; the codex transport reads this to decide whether to alert.
                if let Some(witness) = &inner.downgrade_witness {
                    witness.store(now, Ordering::Relaxed);
                }
            }
            inner.screen_downgrade = downgrade;
            question.request_id = inner
                .screen_question
                .as_ref()
                .filter(|previous| {
                    previous.prompt == question.prompt && previous.options == question.options
                })
                .and_then(|previous| previous.request_id.clone())
                .or_else(|| Some(crate::federation::random_hex(16)));
            inner.screen_question = Some(question);
            inner.permission_expected = false;
            inner.dialog_miss_streak = 0;
            inner.dialog_watch = 0;
        }
        None if inner.screen_question.is_some() => {
            // the hold is active but this render missed: keep it until misses persist, since dropping on a transient frame would flicker awaiting_answer false and let a send accept the dialog default. See DIALOG_CLEAR_MISSES.
            inner.dialog_miss_streak = inner.dialog_miss_streak.saturating_add(1);
            if inner.dialog_miss_streak >= crate::codex_modal::DIALOG_CLEAR_MISSES {
                inner.screen_question = None;
                inner.screen_downgrade = None;
                inner.downgrade_emitted = false;
                inner.dialog_miss_streak = 0;
            }
        }
        None if inner.harness == Harness::Claude
            && crate::codex_modal::claude_pause_in_progress(&rendered.screen) =>
        {
            // the pause title is drawn but its flag row and options are still arriving; keep watching however many chunks the draw spans.
            inner.dialog_watch = crate::codex_modal::DIALOG_WATCH_CHUNKS;
        }
        None => {
            inner.dialog_watch = inner.dialog_watch.saturating_sub(1);
        }
    }
}

fn recompute_question(inner: &mut Inner) {
    if let Some(question) = inner.activity_question.clone() {
        inner.awaiting_answer = true;
        inner.pending_question = Some(question);
        return;
    }
    // screen truth outranks the stream-tail scan and the post-answer suppression window: while the dialog is on screen, injecting anything could accept its default (the rate-limit dialog defaults to a mini model).
    if let Some(question) = inner.screen_question.clone()
        && question.request_id != inner.answered_screen_request
    {
        inner.awaiting_answer = true;
        inner.pending_question = Some(question);
        return;
    }
    inner.awaiting_answer = false;
    inner.pending_question = None;
}

/// used to clip transcript windows without panicking when a byte offset lands inside a multi-byte char.
fn round_up_to_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

pub fn persist_state_to_record(record: &SessionRecord, snapshot: &StateSnapshot) {
    // under the record's write lock for the whole load-compare-write: this constantly running writer is the likeliest to revert another mutation (a detached session silently re-linked to its old parent). keeps its own load because the ticker already owns a durable startup copy; a missing live record means finalization archived the session, so stop writing instead of recreating it.
    let _ = crate::session::with_record_lock(&record.id, || {
        persist_state_to_record_locked(record, snapshot);
    });
}

fn persist_state_to_record_locked(record: &SessionRecord, snapshot: &StateSnapshot) {
    if matches!(snapshot.state, State::Exited) {
        return;
    }
    let Ok(live_path) = crate::paths::record_path(&record.id) else {
        return;
    };
    if !live_path.exists() {
        return;
    }
    let Ok(mut updated) = crate::session::load_live_record(&record.id) else {
        return;
    };
    let previous = (
        updated.state,
        updated.input_ready_at_ms,
        updated.awaiting_answer,
        updated.pending_question.clone(),
        updated.provider_limit_wedge.clone(),
        updated.last_state_change_ms,
        updated.exited_at_ms,
        updated.exit_code,
        updated.exit_reason.clone(),
    );
    if updated.input_ready_at_ms.is_none() && snapshot.state == State::Idle {
        updated.input_ready_at_ms = Some(snapshot.last_change_ms);
        crate::commands::wait::release_held_wakes(&updated.id);
    }
    // a control send samples state before the turn starts and writes after the turn published a newer one; embedded grok has no pty ticker to correct it, so the older write left live turns `idle`.
    let stale = snapshot.last_change_ms < updated.last_state_change_ms;
    if !stale {
        updated.awaiting_answer = snapshot.awaiting_answer;
        updated.pending_question = snapshot.pending_question.clone();
        let model = crate::launch_plan::model_from_command(&updated.command);
        updated.provider_limit_wedge = snapshot.provider_limit_wedge.clone().map(|mut wedge| {
            if wedge.reset_at_ms.is_none() {
                wedge.reset_at_ms = updated.launch_account.as_ref().and_then(|launch| {
                    crate::accounts::launch_account_reset_at_ms(launch, model.as_deref())
                });
            }
            wedge
        });
        updated.state = if updated.provider_limit_wedge.is_some() {
            State::LimitWedged
        } else {
            snapshot.state
        };
        updated.last_state_change_ms = snapshot.last_change_ms;
    }
    // a completed failure can be marked while the wrapper is alive: the last state tick must not erase it, nor a reaped child's published code once the wrapper is finalizing. a startup abort carries no exit timestamp yet, so only a stale completed exit is cleared and a fresh abort survives to archival.
    if updated.finished_at_ms.is_none()
        && updated.command_exit_observed_at_ms.is_none()
        && updated.exited_at_ms.is_some()
        && crate::session::pid_is_live(updated.pid)
    {
        updated.exited_at_ms = None;
        updated.exit_code = None;
        updated.exit_reason = None;
        updated.startup_failed = false;
    }
    let changed = previous
        != (
            updated.state,
            updated.input_ready_at_ms,
            updated.awaiting_answer,
            updated.pending_question.clone(),
            updated.provider_limit_wedge.clone(),
            updated.last_state_change_ms,
            updated.exited_at_ms,
            updated.exit_code,
            updated.exit_reason.clone(),
        );
    if !changed {
        return;
    }
    let _ = crate::session::write_record(&updated);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_cannot_apply_to_a_replacement_request_with_the_same_choices() {
        let home = tempfile::tempdir().expect("home");
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("TM_HOME", home.path());
        let log = EventLog::create(home.path().join("requests.events.jsonl")).expect("log");
        let state = StateMachine::new(Harness::Agy, log);
        let options = vec![
            QuestionOption::new("Allow once", None),
            QuestionOption::new("Reject", None),
        ];
        state.mark_activity_question("Run command", Some(options.clone()), true);
        let first = state
            .snapshot()
            .pending_question
            .unwrap()
            .request_id
            .unwrap();
        state.clear_question_matching(Some(&first));
        state.mark_activity_question("Run command", Some(options), true);
        let second = state
            .snapshot()
            .pending_question
            .unwrap()
            .request_id
            .unwrap();
        assert_ne!(first, second);
        assert!(state.answer_request_keys(&first, "Allow once").is_err());
        state.clear_question_matching(Some(&first));
        assert!(state.answer_request_keys(&second, "Reject").is_ok());
    }

    #[test]
    fn claude_screen_parser_distinguishes_questions_and_limits() {
        // the pause dialog arrives over any number of chunks (title, flag row word by word, options); detection must not depend on how many.
        {
            let home = tempfile::tempdir().expect("home");
            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", home.path());
            let log = EventLog::create(home.path().join("fragmented.events.jsonl")).expect("log");
            let state_machine = StateMachine::new(crate::harness::Harness::Claude, log);
            state_machine.handle_chunk(
                "\u{2500}\u{2500}\u{2500}\u{2500}\r\n Session paused\r\n\r\n".as_bytes(),
            );
            for chunk in [
                "  Opus",
                "\x1b[8G5.5's",
                "\x1b[14Gsafeguards",
                "\x1b[25Gflagged",
                "\x1b[33Gthis",
                "\x1b[38Gsession.",
                "\x1b[47GYou",
                "\x1b[51Gmay",
                "\x1b[55Gbe",
                "\x1b[58Gseeing",
                "\x1b[65Gthis.",
                "\r\n",
                "\r\n",
                "\x1b[3GDetails:",
                "\x1b[12G`[cyber]`",
                "\r\n",
                "\r\n",
                "  ",
                "\u{276f} ",
                "1. Switch",
                " to Opus 4.8",
                "\r\n",
            ] {
                state_machine.handle_chunk(chunk.as_bytes());
            }
            assert!(
                !state_machine.snapshot().awaiting_answer,
                "options not drawn yet"
            );
            state_machine.handle_chunk("    2. Edit prompt and retry with Opus 5.5\r\n".as_bytes());
            let snapshot = state_machine.snapshot();
            assert!(
                snapshot.awaiting_answer,
                "fragmented pause dialog is a question"
            );
            assert_eq!(
                snapshot.pending_question.as_ref().expect("question").prompt,
                "Session paused: Opus 5.5's safeguards flagged this session. Details: `[cyber]`"
            );
            let labels: Vec<_> = snapshot
                .pending_question
                .unwrap()
                .options
                .unwrap()
                .into_iter()
                .map(|option| option.label)
                .collect();
            assert_eq!(
                labels,
                ["Switch to Opus 4.8", "Edit prompt and retry with Opus 5.5"]
            );

            let composer = "\u{2500}\u{2500}\u{2500}\u{2500}\r\n\u{276f} \r\n\u{2500}\u{2500}\u{2500}\u{2500}\r\n";
            for _ in 0..(crate::codex_modal::DIALOG_CLEAR_MISSES as usize + 2) {
                state_machine.handle_chunk(composer.as_bytes());
            }
            assert!(
                !state_machine.snapshot().awaiting_answer,
                "dismissed dialog clears"
            );
        }

        {
            let _home = crate::machine::TempStateHome::new();
            let dir = tempfile::tempdir().expect("event dir");
            let events = EventLog::create(dir.path().join("events.jsonl")).expect("event log");
            let state_machine = StateMachine::new(Harness::Claude, events);

            let fixture =
                include_str!("../tests/fixtures/account-usage/claude-session-limit-terminal.txt");
            let zone = iana_time_zone::get_timezone().expect("local IANA timezone");
            let localized = fixture.replace("Pacific/Honolulu", &zone);

            state_machine.handle_chunk(localized.as_bytes());

            assert!(
                state_machine.snapshot().provider_limit_wedge.is_none(),
                "raw text must not wedge on sight"
            );
            assert!(!state_machine.has_provider_limit_candidate_for_test());
            state_machine.tick();
            assert!(state_machine.snapshot().provider_limit_wedge.is_none());
            let reason = localized
                .lines()
                .find(|line| crate::harness_filter::is_hard_provider_limit(line))
                .expect("real session-limit banner");
            state_machine.mark_provider_limit_wedged(reason);
            let wedge = state_machine
                .snapshot()
                .provider_limit_wedge
                .expect("a provider session limit must wedge the session");
            assert!(wedge.provider_event);
            assert!(wedge.reason.contains("session limit"));
            assert!(
                wedge.reset_at_ms.is_some(),
                "must parse reset timestamp from screen"
            );

            state_machine.mark_provider_limit_recovered();
            assert!(state_machine.snapshot().provider_limit_wedge.is_none());
        }
    }

    #[test]
    fn persisted_state_keeps_individual_pending_send_receipts() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let mut record = SessionRecord {
                execution_target: None,
                successor_id: None,
                successor_request_id: None,
                successor_committed_at_ms: None,
                provider_threads: Default::default(),
                tier_authority: None,
                compact_at_override: None,
                compact_at: None,
                finish_notice_muted: false,
                id: "ab-pending-question".into(),
                machine_id: None,
                project_id: None,
                worktree_id: None,
                wrapper_pid: None,
                pid: std::process::id(),
                command: vec!["fake".into()],
                cwd: ".".into(),
                scope: "test".into(),
                harness: crate::harness::Harness::Shell,
                kind: crate::session::SessionKind::Worker,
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
                started_at_ms: crate::events::now_ms(),
                last_state_change_ms: 1,
                socket_path: home.path().join("ab-pending-question.sock"),
                pty_log_path: home.path().join("ab-pending-question.pty.log"),
                pty_attempt_start_offset: 0,
                pty_retained_start_offset: 0,
                pty_history_truncated: false,
                pty_history_reaped: None,
                pause: None,
                pty_raw_output: false,
                command_streams: false,
                command_exit_observed_at_ms: None,
                events_path: home.path().join("ab-pending-question.events.jsonl"),
                summary_path: home.path().join("ab-pending-question.md"),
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
            };
            record.exited_at_ms = Some(12);
            record.exit_code = Some(1);
            record.exit_reason = Some("stale archive state".to_string());
            crate::session::write_record(&record).expect("write record");

            persist_state_to_record(
                &record,
                &StateSnapshot {
                    state: State::Idle,
                    awaiting_answer: true,
                    pending_question: Some(PendingQuestion {
                        prompt: "Choose a branch".into(),
                        options: Some(vec![
                            QuestionOption::new("main", None),
                            QuestionOption::new("feature", None),
                        ]),
                        ..Default::default()
                    }),
                    provider_limit_wedge: Some(ProviderLimitWedge {
                        provider_event: false,
                        detected_at_ms: 40,
                        reason: "codex account `work` is rate limited".into(),
                        reset_at_ms: Some(100),
                    }),
                    downgrade_dialog: None,
                    last_change_ms: 42,
                },
            );

            let loaded = crate::session::load_record("ab-pending-question").expect("load record");
            assert_eq!(
                loaded.state.as_str(),
                "limit_wedged",
                "a provider refusal must never persist as ordinary idle"
            );
            persist_state_to_record(
                &record,
                &StateSnapshot {
                    state: State::Running,
                    awaiting_answer: false,
                    pending_question: None,
                    provider_limit_wedge: None,
                    downgrade_dialog: None,
                    last_change_ms: 10,
                },
            );
            let kept_turn =
                crate::session::load_record("ab-pending-question").expect("load record");
            assert_eq!(
                kept_turn.state.as_str(),
                "limit_wedged",
                "an older snapshot must not rewind a newer state emit"
            );
            assert_eq!(kept_turn.last_state_change_ms, 42);
            assert!(loaded.awaiting_answer);
            let pending = loaded.pending_question.expect("pending question");
            assert_eq!(pending.prompt, "Choose a branch");
            assert_eq!(
                pending.options,
                Some(vec![
                    QuestionOption::new("main", None),
                    QuestionOption::new("feature", None),
                ])
            );
            assert_eq!(loaded.exited_at_ms, None);
            assert_eq!(loaded.exit_code, None);
            assert_eq!(loaded.exit_reason, None);

            let mut finished = crate::session::load_record(&record.id).expect("load live record");
            finished.finished_at_ms = Some(43);
            finished.exit_code = Some(1);
            finished.exit_reason = Some("startup aborted: first prompt was rejected".to_string());
            crate::session::write_record(&finished).expect("mark failed startup");
            persist_state_to_record(
                &record,
                &StateSnapshot {
                    state: State::Running,
                    awaiting_answer: false,
                    pending_question: None,
                    provider_limit_wedge: None,
                    downgrade_dialog: None,
                    last_change_ms: 43,
                },
            );
            let kept = crate::session::load_record(&record.id).expect("load failed startup");
            assert_eq!(kept.exit_code, Some(1));
            assert_eq!(
                kept.exit_reason.as_deref(),
                Some("startup aborted: first prompt was rejected")
            );

            let live_path = crate::paths::record_path(&record.id).expect("live record path");
            std::fs::remove_file(&live_path).expect("remove finalized live record");
            persist_state_to_record(
                &record,
                &StateSnapshot {
                    state: State::Running,
                    awaiting_answer: false,
                    pending_question: None,
                    provider_limit_wedge: None,
                    downgrade_dialog: None,
                    last_change_ms: 99,
                },
            );
            assert!(
                !live_path.exists(),
                "a late state tick must not recreate a finalized live record"
            );
        }

        {
            let temp = tempfile::tempdir().expect("tempdir");
            let events_path = temp.path().join("events.jsonl");
            let events = EventLog::create(events_path).expect("create events");
            let sm = StateMachine::new(Harness::Claude, events);

            let shared_ms = 1_700_000_000_000;
            let first = PendingQueuedSend {
                text: "first queued send".to_string(),
                events_offset: 10,
                idle_epoch_at_injection: 3,
                client_message_id: Some("client-msg-a".to_string()),
                injected_at_ms: shared_ms,
            };
            let second = PendingQueuedSend {
                text: "second queued send".to_string(),
                events_offset: 12,
                idle_epoch_at_injection: 3,
                client_message_id: Some("client-msg-b".to_string()),
                injected_at_ms: shared_ms,
            };
            sm.register_queued_send(first.clone());
            sm.register_queued_send(second.clone());
            assert_eq!(sm.queued_sends().len(), 2);

            sm.remove_queued_send(&first);

            assert_eq!(sm.queued_sends(), vec![second]);
        }
    }
}
