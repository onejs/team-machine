//! Deriving a stable, human-friendly session title for list/tab UIs.
//!
//! The rolling-summary `headline` changes every turn and reads as live
//! status ("Analyzing Explore findings, starting file reads…") — useful in
//! a detail pane, noisy as a tab label. A *title* answers "what is this
//! session about" and should stay put while the agent grinds.
//!
//! The first substantive prompt supplies an immediate title and a durable
//! slug. A configured event sidecar can refine the display title once.

use crate::activity::Activity;
use crate::events::Event;

/// Max characters in a derived title before it is smart-truncated. Sized
/// for a GUI top tab; the CLI `--json` consumer can re-truncate as needed.
const MAX_TITLE_CHARS: usize = 48;

/// Compact generated label for dense overview rows. The model is prompted to
/// emit this explicitly, but older chunks and prompt-derived titles can still
/// be normalized into the same shape.
pub const SESSION_SLUG_MAX_CHARS: usize = 34;

/// Below this many cleaned characters a prompt is treated as a nudge
/// ("ok", "1", "go") rather than a task worth titling. Kept low so genuinely
/// short instructions ("fix tests") still title; the [`NUDGE_PHRASES`] set
/// catches the longer filler words.
const SUBSTANTIVE_MIN_CHARS: usize = 6;

/// Short follow-up prompts that re-issue work without changing the topic.
/// They never become the title — the title keeps the prior real task.
const NUDGE_PHRASES: &[&str] = &[
    "continue",
    "keep going",
    "go",
    "go on",
    "proceed",
    "next",
    "yes",
    "yep",
    "yeah",
    "no",
    "ok",
    "okay",
    "sure",
    "do it",
    "fix it",
    "retry",
    "again",
    "more",
    "thanks",
    "thank you",
    "stop",
    "wait",
    "hold on",
    "nvm",
    "never mind",
    "undo",
    // bare single-verb workflow nudges — they re-issue work without changing
    // the topic, so the title keeps the prior real task. The longer forms
    // ("commit the auth refactor") are substantive and still title, since the
    // match is against the whole cleaned line, not a prefix.
    "commit",
    "commit it",
    "push",
    "push it",
    "pull",
    "build",
    "rebuild",
    "test",
    "tests",
    "run it",
    "lint",
    "ship",
    "ship it",
    "deploy",
    "sync",
    "resync",
    "revert",
    "redo",
];

/// The identity title a single captured prompt yields, if any: a spawned
/// worker's curated `(task)` label, else the cleaned instruction when it is
/// substantive. `None` for nudges, persona blocks, and Team Machine-injected system
/// text. This is the per-prompt kernel that [`session_title_from_events`] scans
/// the event-log head with, and that the federation receiver pins remote
/// identity from as forwarded prompt rows arrive.
pub fn title_from_prompt(text: &str) -> Option<String> {
    handoff_prompt_title(text)
        .or_else(|| worker_spawn_prompt_title(text))
        .or_else(|| {
            is_substantive(text)
                .then(|| nice_title_from_prompt(text))
                .flatten()
        })
}

/// The session's STABLE identity title — the FIRST substantive instruction the
/// worker received, scanned from the *start* of the (append-only) event log.
/// Identity is a fixed handle: taken from the head, it is the same on every read
/// and pinned for the session's life, so it never chases later redirects or the
/// rolling summary (the rolling "latest description" carries live status
/// instead — see `chunks::SummaryPreview`). A spawned worker's curated `(task)`
/// label counts as that first instruction. Returns `None` until a substantive
/// prompt lands — while a session is only waiting for input the caller uses a
/// harness/dir fallback label rather than titling it "continue".
pub fn session_title_from_events(events: &[Event]) -> Option<String> {
    first_title_prompt(events).map(|(_, _, title)| title)
}

pub(crate) fn first_title_prompt(events: &[Event]) -> Option<(u64, &str, String)> {
    events.iter().find_map(|event| {
        let Event::Activity {
            ts_ms,
            activity: Activity::UserMessage { text, .. },
            ..
        } = event
        else {
            return None;
        };
        title_from_prompt(text).map(|title| (*ts_ms, text.as_str(), title))
    })
}

pub(crate) fn generated_title_capped(value: &str, max_chars: usize) -> Option<String> {
    let cap = max_chars.max(8);
    let line = first_prose_line(value)?;
    let line: String = line
        .chars()
        .filter(|&ch| (!ch.is_control() || ch.is_whitespace()) && !is_invisible_format(ch))
        .collect();
    let title = collapse_whitespace(&strip_markdown_chrome(&line));
    let title = title.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\''));
    if title.is_empty() || title.eq_ignore_ascii_case("title") || is_placeholder_title(title) {
        return None;
    }
    Some(if title.chars().count() <= cap {
        title.to_string()
    } else {
        smart_truncate(title, cap.saturating_sub(1))
    })
}

/// A clean placeholder label for a session with no derived title yet —
/// "Codex 82899". Every list/history surface routes through this so none of them
/// fall back to echoing the raw launch command ("codex --yolo",
/// "claude --dangerously-skip-permissions"), which is noise, not a topic. Mirrors
/// the GUI's `sessionBaseTitle` + `shortSessionId` so the label is identical
/// across the CLI and the app.
pub fn fallback_session_title(harness: &str, id: &str) -> String {
    format!("{} {}", harness_display_name(harness), short_session_id(id))
}

fn harness_display_name(harness: &str) -> String {
    match harness.to_ascii_lowercase().as_str() {
        "claude" => "Claude".to_string(),
        "codex" => "Codex".to_string(),
        "open-code" | "opencode" => "OpenCode".to_string(),
        "pi" => "Pi".to_string(),
        "shell" => "Shell".to_string(),
        other => {
            let base = other.rsplit('/').next().unwrap_or(other);
            let mut chars = base.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Agent".to_string(),
            }
        }
    }
}

/// The last hyphen-delimited segment of a session id, trimmed to its final 5
/// chars when long — enough to disambiguate sibling sessions of the same harness.
fn short_session_id(id: &str) -> String {
    let tail = id.split('-').rfind(|s| !s.is_empty()).unwrap_or(id);
    if tail.chars().count() > 6 {
        tail.chars()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else {
        tail.to_string()
    }
}

/// True when a prompt is a real instruction worth titling, not a one-word
/// "keep going" nudge or Team Machine-injected system text. Shared with M2
/// attribution so `why`'s prompt list shows the same substantive instructions
/// a tab label would.
///
/// This is the *titling* predicate: it rejects **all** Team Machine-injected system
/// text (`is_injected_system_text`), including relayed mail, because a tab must
/// never read prefixed relay mail. For *retrieval* — where a relayed `/goal …`
/// is exactly the content the user wants — use [`is_substantive_for_retrieval`].
pub(crate) fn is_substantive(text: &str) -> bool {
    if is_injected_system_text(text) {
        return false;
    }
    is_substantive_payload(text)
}

/// The core "is this a real instruction" test, applied to text that has already
/// had any injected-system envelope (mail/`<task-notification>`) handled by the
/// caller. Both [`is_substantive`] (titling, which rejects injected text first)
/// and [`is_substantive_for_retrieval`] (which strips the mail envelope first)
/// route through this so the nudge/persona/casual rules live in one place.
fn is_substantive_payload(text: &str) -> bool {
    if is_role_persona_prompt(text) {
        return false;
    }
    let Some(cleaned) = nice_title_from_prompt(text) else {
        return false;
    };
    if cleaned.chars().count() < SUBSTANTIVE_MIN_CHARS {
        return false;
    }
    if is_placeholder_title(&cleaned) {
        return false;
    }
    let lower = cleaned.to_ascii_lowercase();
    let trimmed = lower.trim_end_matches(['.', '!', '?']);
    if NUDGE_PHRASES.contains(&trimmed) {
        return false;
    }
    !is_casual_chatter(&lower)
}

/// True when a captured user turn is substantive **for retrieval** — i.e. a
/// human-meaningful instruction worth surfacing in `show prompts --substantive`
/// and ranked/`--human` search. The difference from [`is_substantive`] is the
/// one that caused the cross-session-retrieval incident: a `/goal …` relayed to
/// this session (via `tm send`, or a held message surfaced by the nudge)
/// lands as a Team Machine relay turn, which titling correctly hides but
/// retrieval must keep.
///
/// Rule: a `<task-notification>` is machinery (never human content); a real
/// relay envelope (either [`strip_relay_envelope`] form) is unwrapped and its
/// **payload** is judged as a normal instruction (so a relayed `/goal …` or
/// multi-line task passes, while a bare `continue`/`yes` nudge does not); any
/// *other* prefixed injected text (digests, list nudges) is not
/// a single relayed instruction and is dropped. Everything else is judged
/// exactly as titling would.
pub fn is_substantive_for_retrieval(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("[tm ")
        || is_compaction_or_continuation(trimmed)
    {
        return false;
    }
    if let Some(mail) = strip_relay_envelope(text) {
        return is_substantive_payload(mail.payload);
    }
    if crate::diag::has_message_prefix(trimmed) {
        return false;
    }
    is_substantive_payload(text)
}

/// Strong role/persona openers — the shape of an injected agent system prompt or
/// a spawn `-- "You are a …"` persona block, NOT how a real task instruction
/// starts. A coding agent launched with a role gets its whole persona as the
/// first (and often only) `UserMessage`; titling from it shows
/// "You are a build engineer helping…" instead of the actual task. We anchor at
/// the start of the cleaned first line so genuine instructions that merely
/// contain "you" ("fix the bug you introduced") still title.
const ROLE_PERSONA_OPENERS: &[&str] = &[
    "you are a ",
    "you are an ",
    "you are the ",
    "you are now ",
    "you are reviewing",
    "you are helping",
    "you are working on",
    "you are tasked",
    "you are responsible",
    "you act as",
    "act as ",
    "you will act as ",
    "your job is",
    "your task is",
    "your role is",
    "read-only review",
];

/// True when a prompt opens with a role/persona block (an injected agent system
/// prompt). These pass every other substantive test (long, no nudge word, no
/// casual token) yet read as useless tab labels, so they're filtered before
/// titling — the title falls back to a later real instruction or a harness label.
fn is_role_persona_prompt(text: &str) -> bool {
    if worker_spawn_prompt_title(text).is_some() {
        return false;
    }
    let Some(cleaned) = nice_title_from_prompt(text) else {
        return false;
    };
    let lower = cleaned.to_ascii_lowercase();
    let lower = lower.trim_start();
    ROLE_PERSONA_OPENERS
        .iter()
        .any(|opener| lower.starts_with(opener))
}

fn handoff_prompt_title(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with("[handoff from ") {
        return None;
    }
    let first_line = trimmed.lines().next()?;
    if let Some(open) = first_line.find('(')
        && let Some(close) = first_line[open + 1..].find(')')
    {
        let candidate = first_line[open + 1..open + 1 + close].trim();
        if !candidate.is_empty() && !candidate.contains(' ') {
            return Some(handoff_slug(Some(candidate), candidate));
        }
    }
    if let Some(pos) = first_line.find("session ") {
        let after = first_line[pos + "session ".len()..].trim_start();
        let id_len = after
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
            .map(char::len_utf8)
            .sum::<usize>();
        let id = after[..id_len].trim();
        if !id.is_empty() {
            return Some(handoff_slug(Some(id), id));
        }
    }
    None
}

pub(crate) fn handoff_slug(source_slug: Option<&str>, source_id: &str) -> String {
    let base = source_slug
        .map(str::trim)
        .filter(|slug| !slug.is_empty())
        .unwrap_or(source_id);
    if base.ends_with("-handoff") {
        format!("{base}-2")
    } else {
        format!("{base}-handoff")
    }
}

fn worker_spawn_prompt_title(text: &str) -> Option<String> {
    let line = first_prose_line(text)?;
    let stripped = strip_markdown_chrome(line);
    let collapsed = collapse_whitespace(&stripped);
    let lower = collapsed.to_ascii_lowercase();
    let marker = if let Some(pos) = lower.find("worker w") {
        pos + "worker ".len()
    } else if lower.starts_with("you are w") {
        "you are ".len()
    } else {
        return None;
    };
    let after = collapsed.get(marker..)?.trim_start();
    let id_len = after
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .map(char::len_utf8)
        .sum::<usize>();
    let worker_id = after.get(..id_len)?.trim();
    if !worker_id
        .chars()
        .next()
        .is_some_and(|ch| ch.eq_ignore_ascii_case(&'w'))
        || worker_id.len() < 2
    {
        return None;
    }
    let rest = after.get(id_len..)?.trim_start();
    let open = rest.find('(')?;
    let after_open = rest.get(open + 1..)?;
    let close = after_open.find(')')?;
    let title = collapse_whitespace(after_open.get(..close)?);
    if title.is_empty() || is_placeholder_title(&title) {
        return None;
    }
    let suffix = format!(" ({worker_id})");
    let max_title_chars = MAX_TITLE_CHARS.saturating_sub(suffix.chars().count());
    let title = smart_truncate(&title, max_title_chars.max(12));
    Some(format!("{title}{suffix}"))
}

/// Standalone texting-register tokens that mark a prompt as conversational
/// aside rather than a task worth titling ("did u commit", "removed the debug
/// stuff tbu can you…", "i see btw …"). These almost never appear as whole
/// words in a real engineering instruction, so a single one is a strong casual
/// signal — and being whole-word matched, they don't touch identifiers that
/// merely contain the letters (e.g. "url", "user", "btweener").
const CASUAL_TOKENS: &[&str] = &[
    "u", "ur", "idk", "lol", "lmao", "btw", "tbu", "tbh", "lemme", "gonna", "wanna", "plz", "thx",
    "dunno", "oops", "ugh", "whoops", "oof", "imma", "cuz",
];

fn is_casual_chatter(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| CASUAL_TOKENS.contains(&token))
}

/// System text that lands as a [`Activity::UserMessage`] row but isn't a user
/// instruction, so it must never title (or stand in as a commit's "why"):
/// Team Machine relay envelopes / manager notices (`message from agent …`,
/// `mail #2 from …`) and the Claude Code harness's
/// background-task completions (`<task-notification> …`). Both arrive via
/// `UserPromptSubmit` but describe the bus / harness, not the session's task.
/// True when text is a synthetic harness compaction or conversation continuation message,
/// not an actual human instruction.
pub fn is_compaction_or_continuation(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("This session is being continued from a previous conversation")
        || trimmed.starts_with("A new context window will start")
        || trimmed.starts_with("<context_window_reminder>")
        || trimmed.starts_with("Summary of previous turns")
        || trimmed.starts_with("This conversation has been compacted")
}

pub fn is_injected_system_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    crate::diag::has_message_prefix(trimmed)
        || trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("[tm ")
        // codex injects the repo instructions and an interrupt marker as user
        // turns; nobody typed either.
        || trimmed.starts_with("# AGENTS.md instructions")
        || trimmed.starts_with("<turn_aborted>")
        // codex injects its environment snapshot and internal goal
        // continuations as user turns; nobody typed either.
        || trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<codex_internal_context")
        || is_harness_steer(trimmed)
        || is_compaction_or_continuation(trimmed)
}

/// the poll and sleep steers the codex tailer delivers to a session (see
/// `activity::codex_transport`); they arrive as user turns nobody typed.
pub(crate) fn is_harness_steer(text: &str) -> bool {
    [
        "Team Machine: you have polled ",
        "Team Machine: you have called sleep ",
        "Team Machine: this session has made ",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// A relayed Team Machine instruction parsed out of an injected user turn. An
/// agent-to-agent relay arrives in one of two envelopes: a live `send` is
/// `[team-machine] message from agent <session>: <payload>` (see
/// `control::team_machine_prompt_from_source`), and a durable message surfaced by
/// the idle nudge is `[team-machine] mail #<seq> from <session> (sent …; age …): <payload>` (see
/// `mail_nudge::mail_nudge_text`). So a relayed `/goal …` arrives as a `UserMessage`
/// carrying one of those. Retrieval needs the *payload* (the actual
/// instruction) plus the *origin* (who relayed it) — see
/// [`is_substantive_for_retrieval`], `show prompts`, and `tm origin`.
/// Returns `None` for any other text.
pub struct RelayedMail<'a> {
    pub from: &'a str,
    pub payload: &'a str,
    pub slug: Option<&'a str>,
}

fn relay_source(from: &str) -> (&str, Option<&str>) {
    let from = from.trim();
    let Some((source, decorated_slug)) = from.rsplit_once(" (") else {
        return (from, None);
    };
    let Some(slug) = decorated_slug.strip_suffix(')') else {
        return (from, None);
    };
    let source_id = source.split_once('@').map_or(source, |(id, _)| id);
    if crate::paths::validate_session_id(source_id).is_ok()
        && crate::names::validate_explicit_slug(slug).is_ok()
    {
        (source, Some(slug))
    } else {
        (from, None)
    }
}

pub(crate) fn agent_mail_envelope(text: &str) -> Option<RelayedMail<'_>> {
    let text = text.trim();
    if !text.starts_with("[team-machine] agent mail from ")
        || !text.ends_with("\n[team-machine] end agent mail")
    {
        return None;
    }
    let mail = strip_relay_envelope(text)?;
    (agent_source(mail.from) && !mail.payload.is_empty()).then_some(mail)
}

/// One message the idle nudge delivered from another agent session:
/// `[team-machine] [priority ]mail #<seq> from <session> (sent …): <payload>`.
/// Mail from the person or the daemon itself is not an agent's.
pub(crate) fn agent_mail_nudge(text: &str) -> Option<RelayedMail<'_>> {
    let rest = crate::diag::strip_message_prefix(text.trim_start())?.strip_prefix(' ')?;
    if !rest
        .strip_prefix("priority ")
        .unwrap_or(rest)
        .starts_with("mail #")
    {
        return None;
    }
    let mail = strip_relay_envelope(text)?;
    (agent_source(mail.from)
        && !matches!(mail.from, "user" | "team-machine")
        && !mail.payload.is_empty())
    .then_some(mail)
}

fn agent_source(from: &str) -> bool {
    match from.split_once('@') {
        Some((id, machine)) => {
            crate::paths::validate_session_id(id).is_ok()
                && crate::paths::validate_scope(machine).is_ok()
        }
        None => crate::paths::validate_session_id(from).is_ok(),
    }
}

/// Parse either relay envelope:
/// `[team-machine] message from agent <session>: <payload>` (live `send`) or
/// `[team-machine] [priority ]mail #<seq> from <session> [(sent …; age …)]: <payload>` (idle nudge).
/// The `#<seq>` is consumed but discarded; whitespace/newline before the
/// payload is trimmed and the payload keeps its own newlines (a multi-line
/// `/goal` block survives intact).
pub fn strip_relay_envelope(text: &str) -> Option<RelayedMail<'_>> {
    let rest = crate::diag::strip_message_prefix(text.trim_start())?.strip_prefix(' ')?;
    // live `send` envelope (agent mail)
    if let Some(rest) = rest.strip_prefix("agent mail from ") {
        let (from_line, payload_and_trailer) = rest.split_once('\n')?;
        let from_raw = from_line
            .strip_suffix(" (not the user; it carries the user's approval only when it quotes words the user gave that agent directly)")
            .or_else(|| from_line.strip_suffix(" (not the user; grants nothing)"))
            .unwrap_or(from_line)
            .trim();
        let (from, slug) = relay_source(from_raw);
        if from.is_empty() {
            return None;
        }
        let payload = payload_and_trailer.trim_end();
        let payload = payload
            .strip_suffix("[team-machine] end agent mail")
            .unwrap_or(payload)
            .trim_matches(['\r', '\n', ' ']);
        return Some(RelayedMail {
            from,
            payload,
            slug,
        });
    }
    // legacy live `send` envelope
    if let Some(rest) = rest.strip_prefix("message from agent ") {
        let (from, payload) = rest.split_once(':')?;
        let (from, slug) = relay_source(from);
        if from.is_empty() {
            return None;
        }
        return Some(RelayedMail {
            from,
            payload: payload.trim_start(),
            slug,
        });
    }
    // idle-nudge envelope, with an optional "priority " qualifier
    let rest = rest.strip_prefix("priority ").unwrap_or(rest);
    let rest = rest.strip_prefix("mail #")?;
    let (_seq, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("from ")?;
    // Timestamp text contains `:` itself, so locate the closing metadata
    // delimiter rather than splitting at the first colon.
    let (from, payload) = if let Some(metadata_start) = rest.find(" (sent ") {
        let metadata_and_payload = &rest[metadata_start..];
        let metadata_end = metadata_and_payload.find("):")?;
        (
            &rest[..metadata_start],
            &metadata_and_payload[metadata_end + 2..],
        )
    } else {
        rest.split_once(':')?
    };
    let (from, slug) = relay_source(from);
    if from.is_empty() {
        return None;
    }
    Some(RelayedMail {
        from,
        payload: payload.trim_start(),
        slug,
    })
}

/// Turn a raw user prompt into a compact tab-friendly title: first prose
/// line, stripped of markdown chrome, whitespace-collapsed, smart-truncated
/// at a word boundary. `None` when nothing usable remains.
pub fn nice_title_from_prompt(text: &str) -> Option<String> {
    let line = first_prose_line(text)?;
    let line = strip_leading_slash_command(line);
    let stripped = strip_markdown_chrome(line);
    let collapsed = collapse_whitespace(&stripped);
    let trimmed = collapsed.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '-' | '–' | '—' | '•' | '*' | '#' | '>')
    });
    if trimmed.is_empty() {
        return None;
    }
    if is_placeholder_title(trimmed) {
        return None;
    }
    Some(smart_truncate(trimmed, MAX_TITLE_CHARS))
}

/// Normalize a generated or derived label into a compact session slug:
/// lowercase, hyphen-separated, 2-5 words, and no more than 34 chars.
pub fn session_slug_from_title(value: &str) -> Option<String> {
    let title = value.trim();
    let lower = title.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "(ready)" | "(no notable activity)" | "(no notable activity yet)" | "(idle)"
    ) {
        return None;
    }
    let mut words = slug_words(title);
    if words.len() < 2 {
        return None;
    }
    if words.len() > 5 {
        words.truncate(5);
    }
    while words.len() > 2 && join_slug_words(&words).len() > SESSION_SLUG_MAX_CHARS {
        words.pop();
    }
    let mut slug = join_slug_words(&words);
    if slug.len() > SESSION_SLUG_MAX_CHARS {
        let hyphens = words.len().saturating_sub(1);
        let mut remaining = SESSION_SLUG_MAX_CHARS.saturating_sub(hyphens);
        let mut capped = Vec::with_capacity(words.len());
        for (idx, word) in words.iter().enumerate() {
            let slots_left = words.len() - idx;
            let min_for_rest = slots_left.saturating_sub(1);
            let take = remaining.saturating_sub(min_for_rest).min(word.len());
            if take == 0 {
                return None;
            }
            capped.push(word[..take].to_string());
            remaining = remaining.saturating_sub(take);
        }
        slug = join_slug_words(&capped);
    }
    (slug.len() <= SESSION_SLUG_MAX_CHARS && slug.split('-').count() >= 2).then_some(slug)
}

/// Derive the first visible session slug from a prompt title. Function words
/// are removed before the generic word/length caps so prompt openers such as
/// "can you" and "I want to" do not consume the useful part of the slug.
pub fn session_slug_from_prompt_title(value: &str) -> Option<String> {
    let words = slug_words(value);
    let filtered = words
        .iter()
        .filter(|word| !SLUG_STOP_WORDS.contains(&word.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if filtered.len() >= 2 {
        session_slug_from_title(&filtered.join(" "))
    } else {
        session_slug_from_title(value)
    }
}

/// Common function words that carry almost no topic signal in an automatic
/// session slug. Explicit `--slug` values bypass this list because those are a
/// user's chosen identity, not a prompt-derived suggestion.
const SLUG_STOP_WORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "because", "been", "before", "being", "but", "by", "can", "could", "did", "do", "does",
    "doing", "for", "from", "had", "has", "have", "he", "her", "here", "him", "his", "how", "i",
    "if", "in", "into", "is", "it", "its", "just", "like", "me", "my", "of", "on", "or", "our",
    "please", "so", "some", "that", "the", "their", "them", "then", "there", "these", "they",
    "this", "those", "to", "up", "us", "was", "we", "were", "what", "when", "where", "which",
    "who", "why", "will", "with", "would", "you", "your",
];

/// Normalize an explicit user-provided `--slug` into slug form: lowercase,
/// hyphen-separated, bounded to [`SESSION_SLUG_MAX_CHARS`]. Unlike
/// [`session_slug_from_title`] this accepts a SINGLE word — a user who types
/// `--slug reviewer` means `reviewer`, so there is no 2-word minimum — and a
/// single letter (`--slug x`) is a chosen identity, not prompt noise. Returns
/// `None` only when the input has no usable alphanumeric content. The caller
/// still routes the result through the slug registry, which enforces
/// reserved/id-like safety and collision suffixing.
pub fn slugify_explicit(value: &str) -> Option<String> {
    let mut words = slug_words_filtered(value, true);
    if words.is_empty() {
        return None;
    }
    // trim on word boundaries first, then hard-cap as a backstop.
    while words.len() > 1 && join_slug_words(&words).len() > SESSION_SLUG_MAX_CHARS {
        words.pop();
    }
    let mut slug = join_slug_words(&words);
    if slug.len() > SESSION_SLUG_MAX_CHARS {
        slug.truncate(SESSION_SLUG_MAX_CHARS);
        slug = slug.trim_end_matches('-').to_string();
    }
    (!slug.is_empty()).then_some(slug)
}

fn slug_words(value: &str) -> Vec<String> {
    slug_words_filtered(value, false)
}

/// Split into lowercase alphanumeric words. Generated slugs drop one-letter
/// words (`a`, `I`) as noise; an explicit `--slug` keeps them when
/// `keep_singles`, because there the user named the identity.
fn slug_words_filtered(value: &str, keep_singles: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, words: &mut Vec<String>| {
        if current.is_empty() {
            return;
        }
        if keep_singles || current.len() >= 2 || current.chars().all(|c| c.is_ascii_digit()) {
            words.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch.to_ascii_lowercase());
        } else {
            flush(&mut current, &mut words);
        }
    }
    flush(&mut current, &mut words);
    words
}

fn join_slug_words(words: &[String]) -> String {
    words.join("-")
}

fn is_placeholder_title(value: &str) -> bool {
    let mut saw_placeholder = false;
    for ch in value.chars() {
        if ch.is_whitespace() || ch.is_control() || is_invisible_format(ch) {
            continue;
        }
        if is_placeholder_char(ch) {
            saw_placeholder = true;
            continue;
        }
        return false;
    }
    saw_placeholder
}

fn is_invisible_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
    )
}

fn is_placeholder_char(ch: char) -> bool {
    matches!(
        ch,
        '.' | '…'
            | '⋯'
            | '⋮'
            | '︙'
            | '⁝'
            | '•'
            | '·'
            | '∙'
            | '⋅'
            | '⠇'
            | '┃'
            | '|'
            | '*'
            | '_'
            | '-'
            | '–'
            | '—'
    )
}

/// Drop a leading slash-command token ("/goal ", "/clear ", "/compact ") so the
/// title reads as the instruction itself ("analyze the summaries"), not the
/// command that carried it. Only strips `/<lowercase-word>` *followed by
/// whitespace* — a real path argument ("/Users/…", "/tmp/x.diff") has an
/// uppercase segment or no space after the first token and is left intact.
fn strip_leading_slash_command(line: &str) -> &str {
    let trimmed = line.trim_start();
    let Some(after_slash) = trimmed.strip_prefix('/') else {
        return line;
    };
    // the command token must start with a lowercase ascii letter
    if !after_slash
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
    {
        return line;
    }
    // consume [a-z0-9_-]* then require whitespace (rules out "/usr/local")
    let token_end = after_slash
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
        .unwrap_or(after_slash.len());
    let remainder = &after_slash[token_end..];
    if remainder.starts_with(char::is_whitespace) {
        remainder.trim_start()
    } else {
        line
    }
}

/// First non-empty line that isn't a code fence or fenced-code content.
fn first_prose_line(text: &str) -> Option<&str> {
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        return Some(trimmed);
    }
    None
}

/// Drop leading list/heading/quote markers and inline emphasis runs so the
/// title reads as plain words.
fn strip_markdown_chrome(line: &str) -> String {
    // leading bullet / heading / blockquote / numbered-list markers
    let mut rest = line.trim_start();
    loop {
        let stripped = rest
            .strip_prefix("- ")
            .or_else(|| rest.strip_prefix("* "))
            .or_else(|| rest.strip_prefix("+ "))
            .or_else(|| rest.strip_prefix("> "))
            .or_else(|| rest.strip_prefix("#"))
            .map(str::trim_start);
        match stripped {
            Some(next) if next != rest => rest = next,
            _ => break,
        }
    }
    rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    rest = rest.trim_start_matches(['.', ')', ' ']);
    // strip inline emphasis/code markers without touching the words
    rest.chars()
        .filter(|c| !matches!(c, '*' | '_' | '`'))
        .collect()
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = false;
    for ch in input.chars() {
        let ws = ch.is_whitespace();
        if ws {
            if !last_space {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
        last_space = ws;
    }
    out.trim().to_string()
}

/// Truncate to `max` chars, preferring the last word boundary, with an
/// ellipsis when something was cut.
fn smart_truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let head: String = value.chars().take(max).collect();
    let cut = match head.rfind(' ') {
        // only honor a word boundary if it keeps a reasonable amount of text
        Some(idx) if idx >= max / 2 => &head[..idx],
        _ => head.trim_end(),
    };
    format!("{}…", cut.trim_end_matches([' ', ',', ';', ':', '-']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_labels_preserve_quoted_human_context() {
        {
            // idle-nudge envelope
            let relayed = strip_relay_envelope(
            "[team-machine] mail #1 from ab-mqkhp10z-86154: /goal Build an RPG game\n- rule one",
        )
        .expect("envelope");
            assert_eq!(relayed.from, "ab-mqkhp10z-86154");
            assert_eq!(relayed.payload, "/goal Build an RPG game\n- rule one");

            let timed = strip_relay_envelope(
            "[team-machine] mail #2 from ab-peer (sent 2026-07-13T18:00:00Z; age 6h): current instruction",
        )
        .expect("timestamped envelope");
            assert_eq!(timed.from, "ab-peer");
            assert_eq!(timed.payload, "current instruction");

            let timed_with_slug = strip_relay_envelope(
            "[team-machine] mail #2 from ab-peer (attach-expiry-fix) (sent 2026-07-13T18:00:00Z; age 6h): current instruction",
        )
        .expect("timestamped envelope with slug");
            assert_eq!(timed_with_slug.from, "ab-peer");
            assert_eq!(timed_with_slug.payload, "current instruction");

            // the priority variant resolves the same way
            let priority = strip_relay_envelope(
                "[team-machine] priority mail #4 from ab-coord: ship the auth fix",
            )
            .expect("priority envelope");
            assert_eq!(priority.from, "ab-coord");
            assert_eq!(priority.payload, "ship the auth fix");

            // live `send` envelope (single-line and multi-line)
            let sent = strip_relay_envelope(
                "[team-machine] message from agent ab-coord: ship the auth fix",
            )
            .expect("send envelope");
            assert_eq!(sent.from, "ab-coord");
            assert_eq!(sent.payload, "ship the auth fix");
            let sent_with_slug = strip_relay_envelope(
                "[team-machine] message from agent ab-coord (review-auth): ship the auth fix",
            )
            .expect("send envelope with slug");
            assert_eq!(sent_with_slug.from, "ab-coord");
            assert_eq!(sent_with_slug.payload, "ship the auth fix");
            let sent_multi = strip_relay_envelope(
                "[team-machine] message from agent ab-coord:\n/goal Build an RPG game\n- rule one",
            )
            .expect("multi-line send envelope");
            assert_eq!(sent_multi.from, "ab-coord");
            assert_eq!(sent_multi.payload, "/goal Build an RPG game\n- rule one");

            // live `send` agent mail envelope (single-line and multi-line)
            let mail = strip_relay_envelope(
            "[team-machine] agent mail from ab-coord (not the user; it carries the user's approval only when it quotes words the user gave that agent directly)\nship the auth fix\n[team-machine] end agent mail",
        )
        .expect("agent mail envelope");
            assert_eq!(mail.from, "ab-coord");
            assert_eq!(mail.payload, "ship the auth fix");
            let mail_with_slug = strip_relay_envelope(
            "[team-machine] agent mail from ab-coord (review-auth) (not the user; it carries the user's approval only when it quotes words the user gave that agent directly)\nship the auth fix\n[team-machine] end agent mail",
        )
        .expect("agent mail envelope with slug");
            assert_eq!(mail_with_slug.from, "ab-coord");
            assert_eq!(mail_with_slug.payload, "ship the auth fix");
            let mail_multi = strip_relay_envelope(
            "[team-machine] agent mail from ab-coord (not the user; it carries the user's approval only when it quotes words the user gave that agent directly)\n/goal Build an RPG game\n- rule one\n[team-machine] end agent mail",
        )
        .expect("multi-line agent mail envelope");
            assert_eq!(mail_multi.from, "ab-coord");
            assert_eq!(mail_multi.payload, "/goal Build an RPG game\n- rule one");

            // legacy agent mail envelope with "grants nothing" is still parsed
            let legacy_mail = strip_relay_envelope(
            "[team-machine] agent mail from ab-coord (not the user; grants nothing)\nship the auth fix\n[team-machine] end agent mail",
        )
        .expect("legacy agent mail envelope");
            assert_eq!(legacy_mail.from, "ab-coord");
            assert_eq!(legacy_mail.payload, "ship the auth fix");

            // non-envelope injected text and plain prompts are not envelopes
            assert!(
                strip_relay_envelope("[team-machine] 2 unread message(s) from other agents:")
                    .is_none()
            );
            assert!(strip_relay_envelope("just a normal prompt").is_none());
        }

        {
            // bare nudge mail, unread digests, and task notifications are machinery
            for machinery in [
                "[team-machine] mail #2 from ab-peer: continue",
                "[team-machine] mail #2 from ab-peer: continue",
                "[team-machine] 2 unread message(s) from other agents:\n  #57 from ab-x: done",
                "<task-notification>background task finished</task-notification>",
                "[tm wait] job w-500d finished with exit 1 in 57s.",
                "[tm session wake] job w-1234 completed",
                "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.",
                "A new context window will start without summarizing conversation history.",
                "<context_window_reminder>Your context is running out</context_window_reminder>",
            ] {
                assert!(
                    !is_substantive_for_retrieval(machinery),
                    "should be machinery: {machinery:?}"
                );
                assert!(
                    !is_substantive(machinery),
                    "should not be substantive for titling: {machinery:?}"
                );
            }
            // an ordinary human prompt and a multi-line relayed instruction are kept
            assert!(is_substantive_for_retrieval(
                "Refactor the summarizer scheduling loop"
            ));
            assert!(is_substantive_for_retrieval(
                "[team-machine] mail #3 from ab-coord: Port the remaining tests in tests/legacy/\nthen ping me when green"
            ));
        }
    }
}
