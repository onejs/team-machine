//! derive a stable session title for list/tab UIs. the rolling-summary `headline` changes every turn and reads as live status; a title answers "what is this session about" and stays put.
//! the first substantive prompt supplies an immediate title and a durable slug; a configured event sidecar can refine the display title once.

use crate::activity::Activity;
use crate::events::Event;

const MAX_TITLE_CHARS: usize = 48;

/// compact generated label for dense overview rows; older chunks and prompt-derived titles are normalized into the same shape.
pub const SESSION_SLUG_MAX_CHARS: usize = 34;

/// below this many cleaned characters a prompt is a nudge ("ok", "go"); kept low so short instructions ("fix tests") still title, and [`NUDGE_PHRASES`] catches longer filler.
const SUBSTANTIVE_MIN_CHARS: usize = 6;

/// follow-ups that re-issue work without changing the topic never become the title.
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
    // bare single-verb workflow nudges; longer forms ("commit the auth refactor") still title since matching is against the whole cleaned line.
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

/// the per-prompt kernel of [`session_title_from_events`], also used by the federation receiver to pin remote identity: a spawned worker's curated `(task)` label, else the cleaned instruction when substantive. `None` for nudges, persona blocks and injected system text.
pub fn title_from_prompt(text: &str) -> Option<String> {
    handoff_prompt_title(text)
        .or_else(|| worker_spawn_prompt_title(text))
        .or_else(|| {
            is_substantive(text)
                .then(|| nice_title_from_prompt(text))
                .flatten()
        })
}

/// the first substantive instruction, scanned from the start of the append-only event log, so it is the same on every read and never chases later redirects (live status is `chunks::SummaryPreview`). a curated `(task)` label counts. `None` until a substantive prompt lands; callers fall back to a harness/dir label.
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

/// "Codex 82899": every list/history surface routes through this instead of echoing the raw launch command. mirrors the GUI's `sessionBaseTitle` + `shortSessionId`.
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

/// a real instruction worth titling, not a nudge or injected system text. shared with attribution so `why` lists the same instructions a tab label would.
/// this is the titling predicate: it rejects all injected system text including relayed mail; retrieval, where a relayed `/goal …` is the wanted content, uses [`is_substantive_for_retrieval`].
pub(crate) fn is_substantive(text: &str) -> bool {
    if is_injected_system_text(text) {
        return false;
    }
    is_substantive_payload(text)
}

/// the core "real instruction" test on text whose injected envelope the caller already handled, so the nudge/persona/casual rules live in one place.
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

/// substantive for retrieval (`show prompts --substantive`, `--human` search): unlike [`is_substantive`], a relayed `/goal …` (via `tm send` or the idle nudge) is kept, which titling correctly hides.
/// a `<task-notification>` is machinery; a relay envelope ([`strip_relay_envelope`]) is unwrapped and its payload judged as a normal instruction; other prefixed injected text (digests, list nudges) is dropped; everything else is judged as titling would.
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

/// role/persona openers: an injected agent system prompt or spawn persona block is the first and often only `UserMessage`, and titling from it shows "You are a build engineer…". anchored at the start of the cleaned first line so "fix the bug you introduced" still titles.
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

/// persona prompts pass every other substantive test yet make useless tab labels, so they are filtered before titling.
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

/// standalone texting-register tokens mark a conversational aside; whole-word matching keeps identifiers like "url" and "user" out.
const CASUAL_TOKENS: &[&str] = &[
    "u", "ur", "idk", "lol", "lmao", "btw", "tbu", "tbh", "lemme", "gonna", "wanna", "plz", "thx",
    "dunno", "oops", "ugh", "whoops", "oof", "imma", "cuz",
];

fn is_casual_chatter(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| CASUAL_TOKENS.contains(&token))
}

/// a synthetic harness compaction or conversation continuation message, not a human instruction.
pub fn is_compaction_or_continuation(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("This session is being continued from a previous conversation")
        || trimmed.starts_with("A new context window will start")
        || trimmed.starts_with("<context_window_reminder>")
        || trimmed.starts_with("Summary of previous turns")
        || trimmed.starts_with("This conversation has been compacted")
}

/// relay envelopes / manager notices and `<task-notification>` completions arrive as `UserPromptSubmit` text but describe the bus or harness, so they never title or stand in as a commit's "why".
pub fn is_injected_system_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    crate::diag::has_message_prefix(trimmed)
        || trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("[tm ")
        // codex injects repo instructions and an interrupt marker as user turns.
        || trimmed.starts_with("# AGENTS.md instructions")
        || trimmed.starts_with("<turn_aborted>")
        // codex injects its environment snapshot and goal continuations as user turns.
        || trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<codex_internal_context")
        || is_harness_steer(trimmed)
        || is_compaction_or_continuation(trimmed)
}

/// the poll and sleep steers the codex tailer delivers (see `activity::codex_transport`) arrive as user turns nobody typed.
pub(crate) fn is_harness_steer(text: &str) -> bool {
    [
        "Team Machine: you have polled ",
        "Team Machine: you have called sleep ",
        "Team Machine: this session has made ",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// a relayed instruction parsed from an injected user turn: a live `send` is `[team-machine] message from agent <session>: <payload>` (see `control::team_machine_prompt_from_source`), an idle-nudge mail is `[team-machine] mail #<seq> from <session> (sent …; age …): <payload>` (see `mail_nudge::mail_nudge_text`). retrieval needs the payload and the origin (see [`is_substantive_for_retrieval`], `show prompts`, `tm origin`).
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

/// the `#<seq>` is consumed but discarded; whitespace before the payload is trimmed and the payload keeps its own newlines (a multi-line `/goal` block survives).
pub fn strip_relay_envelope(text: &str) -> Option<RelayedMail<'_>> {
    let rest = crate::diag::strip_message_prefix(text.trim_start())?.strip_prefix(' ')?;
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
    let rest = rest.strip_prefix("priority ").unwrap_or(rest);
    let rest = rest.strip_prefix("mail #")?;
    let (_seq, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("from ")?;
    // timestamp text contains `:`, so locate the closing metadata delimiter instead of splitting at the first colon.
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

/// function words are removed before the word/length caps so openers like "can you" do not consume the useful part of the slug.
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

/// explicit `--slug` values bypass this list: they are a user's chosen identity.
const SLUG_STOP_WORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "because", "been", "before", "being", "but", "by", "can", "could", "did", "do", "does",
    "doing", "for", "from", "had", "has", "have", "he", "her", "here", "him", "his", "how", "i",
    "if", "in", "into", "is", "it", "its", "just", "like", "me", "my", "of", "on", "or", "our",
    "please", "so", "some", "that", "the", "their", "them", "then", "there", "these", "they",
    "this", "those", "to", "up", "us", "was", "we", "were", "what", "when", "where", "which",
    "who", "why", "will", "with", "would", "you", "your",
];

/// unlike [`session_slug_from_title`] this accepts a single word (`--slug x` is a chosen identity, not noise); `None` only without alphanumeric content. the caller still routes the result through the slug registry for reserved/id-like safety and collision suffixing.
pub fn slugify_explicit(value: &str) -> Option<String> {
    let mut words = slug_words_filtered(value, true);
    if words.is_empty() {
        return None;
    }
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

/// generated slugs drop one-letter words as noise; explicit `--slug` keeps them (`keep_singles`).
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

/// only `/<lowercase-word>` followed by whitespace is stripped; a path argument ("/Users/…", "/tmp/x.diff") is left intact.
fn strip_leading_slash_command(line: &str) -> &str {
    let trimmed = line.trim_start();
    let Some(after_slash) = trimmed.strip_prefix('/') else {
        return line;
    };
    if !after_slash
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
    {
        return line;
    }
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

fn strip_markdown_chrome(line: &str) -> String {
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

fn smart_truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let head: String = value.chars().take(max).collect();
    let cut = match head.rfind(' ') {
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

            let priority = strip_relay_envelope(
                "[team-machine] priority mail #4 from ab-coord: ship the auth fix",
            )
            .expect("priority envelope");
            assert_eq!(priority.from, "ab-coord");
            assert_eq!(priority.payload, "ship the auth fix");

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

            let legacy_mail = strip_relay_envelope(
            "[team-machine] agent mail from ab-coord (not the user; grants nothing)\nship the auth fix\n[team-machine] end agent mail",
        )
        .expect("legacy agent mail envelope");
            assert_eq!(legacy_mail.from, "ab-coord");
            assert_eq!(legacy_mail.payload, "ship the auth fix");

            assert!(
                strip_relay_envelope("[team-machine] 2 unread message(s) from other agents:")
                    .is_none()
            );
            assert!(strip_relay_envelope("just a normal prompt").is_none());
        }

        {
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
            assert!(is_substantive_for_retrieval(
                "Refactor the summarizer scheduling loop"
            ));
            assert!(is_substantive_for_retrieval(
                "[team-machine] mail #3 from ab-coord: Port the remaining tests in tests/legacy/\nthen ping me when green"
            ));
        }
    }
}
