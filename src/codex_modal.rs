//! detect codex TUI selection dialogs from the rendered screen. codex draws some prompts
//! (rate-limit "switch to <mini>?", workspace trust, `/model`, credit limits) as raw TUI dialogs
//! that never reach its event stream, and repaints the whole screen with cursor positioning, so the
//! stream-tail scan cannot see them. these dialogs default their selection to an action, so any
//! injected Enter (a send, a mail nudge) silently accepts it. detection renders a bounded ring of
//! raw PTY bytes through the vt100 path (`render.rs`) when a cheap per-chunk trigger fires, then
//! lifts the dialog with [`parse_dialog`] into the normal `awaiting_answer` machinery. the two
//! prompts that swap the capable model for a cheaper one are classified by
//! [`ParsedDialog::downgrade`] and auto-declined by the state ticker.

use crate::activity::QuestionOption;
use crate::session::PendingQuestion;

/// codex full-screen repaints are a few KB each; 256 KiB holds several complete ones.
pub const RING_CAPACITY: usize = 256 * 1024;

/// a dialog draw can straddle chunks and the footer hint arrives last.
pub const DIALOG_WATCH_CHUNKS: u8 = 4;

/// consecutive renders showing no dialog before a detected dialog counts as gone. a render captured
/// mid-repaint misses the dialog for one frame; dropping the hold on that would flicker
/// `awaiting_answer` false for a window an injected send could ride onto the downgrade default. a
/// real dismissal misses every frame.
pub const DIALOG_CLEAR_MISSES: u8 = 5;

/// matching the stable prefix survives suffix wording changes.
const FOOTER_HINT: &str = "press enter to confirm";

/// runs on the ANSI-stripped chunk on the hot path: a plain case-insensitive substring check.
pub fn chunk_may_open_dialog(stripped: &str) -> bool {
    let lower = stripped.to_ascii_lowercase();
    lower.contains(FOOTER_HINT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOption {
    pub ordinal: u64,
    pub selected: bool,
    pub option: QuestionOption,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDialog {
    pub prompt: String,
    pub options: Vec<ParsedOption>,
    /// the row that takes typed text instead of being a choice.
    pub reply: Option<u64>,
}

/// only the two known downgrade prompts are classified; every other selection dialog (a `/model`
/// picker, trust prompt, approval) is never auto-answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DowngradeDialog {
    pub prompt: String,
    pub selected_ordinal: u64,
    pub keep_ordinal: u64,
    pub keep_label: String,
    pub downgrade_label: String,
}

impl DowngradeDialog {
    /// the delta is computed from the actual caret, though codex opens these dialogs with the caret
    /// on the downgrade (option 1).
    pub fn decline_key_tokens(&self) -> Vec<String> {
        let delta = self.keep_ordinal as i64 - self.selected_ordinal as i64;
        let (key, count) = if delta >= 0 {
            ("down", delta)
        } else {
            ("up", -delta)
        };
        let mut tokens: Vec<String> =
            std::iter::repeat_n(key.to_string(), count as usize).collect();
        tokens.push("enter".to_string());
        tokens
    }
}

/// a downgrade that slipped past prevention, detected off codex's authoritative
/// `turn_context.model` event, not the footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDowngrade {
    pub from: String,
    pub to: String,
}

/// how recently a downgrade prompt must have been seen for a tier drop to count as involuntary;
/// with no recent prompt it is a deliberate `/model` switch. kept short so a stale witness cannot
/// attribute a later switch to it.
pub const DOWNGRADE_CORRELATION_MS: u64 = 120_000;

/// `Some` only for an involuntary downgrade: strictly lower tier AND a prompt within
/// [`DOWNGRADE_CORRELATION_MS`] (`0` = never seen). ranks come from `[models]` policy; with none
/// configured nothing alerts.
pub fn involuntary_downgrade(
    previous: &str,
    current: &str,
    downgrade_seen_ms: u64,
    now_ms: u64,
) -> Option<ModelDowngrade> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
    let ranks = tm_policy::load_model_settings_for(&cwd)
        .map(|settings| settings.ranks)
        .unwrap_or_default();
    involuntary_downgrade_with(previous, current, downgrade_seen_ms, now_ms, &ranks)
}

pub fn involuntary_downgrade_with(
    previous: &str,
    current: &str,
    downgrade_seen_ms: u64,
    now_ms: u64,
    ranks: &[tm_policy::ModelRank],
) -> Option<ModelDowngrade> {
    let prev_rank = model_tier_rank_with(previous, ranks)?;
    let cur_rank = model_tier_rank_with(current, ranks)?;
    if cur_rank >= prev_rank {
        return None; // an upgrade or a same-tier change
    }
    if downgrade_seen_ms == 0 || now_ms.saturating_sub(downgrade_seen_ms) > DOWNGRADE_CORRELATION_MS
    {
        return None; // no recent downgrade prompt → a deliberate /model switch
    }
    Some(ModelDowngrade {
        from: previous.to_string(),
        to: current.to_string(),
    })
}

pub fn model_tier_rank_with(model: &str, ranks: &[tm_policy::ModelRank]) -> Option<u8> {
    ranks.iter().find_map(|row| {
        regex::Regex::new(&row.model_regex)
            .ok()
            .filter(|pattern| pattern.is_match(model))
            .map(|_| row.rank)
    })
}

#[cfg(test)]
pub fn dialog_on_screen(screen: &[String]) -> Option<PendingQuestion> {
    parse_dialog(screen).map(ParsedDialog::into_pending_question)
}

/// returns `None` when no dialog is visible. shape on screen:
/// ```text
/// Approaching rate limits
/// Switch to gpt-5.4-mini for lower credit usage?
/// ›  1. Switch to gpt-5.4-mini                 Small, fast, and cost-efficient model…
/// 2. Keep current model
/// 3. Keep current model (never show again)  Hide future rate limit reminders…
/// Press enter to confirm or esc to go back
/// ```
pub fn parse_dialog(screen: &[String]) -> Option<ParsedDialog> {
    let footer = screen
        .iter()
        .rposition(|row| row.trim().to_ascii_lowercase().starts_with(FOOTER_HINT))?;

    // walk upward from the footer collecting `N. label` rows, skipping blank padding rows;
    // distance-bounded so a footer echo without a dialog never scans the whole screen.
    let mut options: Vec<ParsedOption> = Vec::new();
    let mut idx = footer;
    let mut prompt_rows: Vec<String> = Vec::new();
    while idx > 0 && footer - idx <= 16 {
        idx -= 1;
        let row = screen[idx].trim();
        if row.is_empty() {
            continue; // blank padding inside the dialog
        }
        if let Some(option) = parse_option_row(row) {
            options.insert(0, option);
            continue;
        }
        if options.is_empty() {
            return None;
        }
        prompt_rows.push(row.to_string());
        if idx > 0 {
            let above = screen[idx - 1].trim();
            if !above.is_empty() && !row.ends_with('?') {
            } else if !above.is_empty() && above.len() <= 60 && !above.ends_with('.') {
                prompt_rows.push(above.to_string());
            }
        }
        break;
    }

    if options.len() < 2 || options.first().map(|o| o.ordinal) != Some(1) {
        return None;
    }
    let ascending = options
        .windows(2)
        .all(|pair| pair[1].ordinal == pair[0].ordinal + 1);
    if !ascending {
        return None;
    }

    prompt_rows.reverse();
    let approval_header = options
        .iter()
        .any(|option| option.option.label.starts_with("Yes"))
        .then(|| {
            (footer.saturating_sub(16)..=idx)
                .rev()
                .take_while(|line| {
                    let row = screen[*line].trim();
                    parse_option_row(row).is_none()
                        && !row.to_ascii_lowercase().starts_with(FOOTER_HINT)
                })
                .find(|line| is_approval_heading(screen[*line].trim()))
        })
        .flatten();
    let prompt = if let Some(header) = approval_header {
        screen[header..=idx]
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join("\n")
    } else if prompt_rows.is_empty() {
        "codex is showing a selection dialog".to_string()
    } else {
        prompt_rows.join(" — ")
    };
    Some(ParsedDialog {
        prompt,
        options,
        reply: None,
    })
}

/// Claude's plan and permission prompts, which no transcript row or structured question carries:
/// ```text
/// ────────────
///  Bash command
///  Create an empty file
/// ╌╌╌╌╌╌╌╌╌╌╌╌
///  touch /tmp/a
/// ╌╌╌╌╌╌╌╌╌╌╌╌
///  Do you want to proceed?
///  ❯ 1. Yes
///    2. No
///  tab to amend · esc to cancel
/// ```
pub(crate) fn parse_claude_permission_dialog(screen: &[String]) -> Option<ParsedDialog> {
    let ask = screen.iter().rposition(|row| {
        let row = row.trim();
        row == CLAUDE_PLAN_ASK || row.starts_with("Do you want to ")
    })?;
    let mut options: Vec<ParsedOption> = Vec::new();
    let mut label_open = false;
    let mut footer = false;
    if input_box_in(&screen[ask + 1..]) {
        return None;
    }
    for row in &screen[ask + 1..] {
        let trimmed = row.trim();
        if trimmed.contains("esc to cancel") {
            footer = true;
            break;
        }
        if let Some(option) = parse_option_row(row) {
            options.push(option);
            label_open = true;
        } else if trimmed.is_empty() || trimmed.starts_with("shift+tab") {
            label_open = false;
        } else if label_open && let Some(last) = options.last_mut() {
            let rest = trimmed.trim_end_matches("(shift+tab)").trim_end();
            last.option.label = format!("{} {rest}", last.option.label);
        }
    }
    if !footer
        || options.len() < 2
        || !options.iter().any(|option| option.selected)
        || options
            .iter()
            .enumerate()
            .any(|(index, option)| option.ordinal != index as u64 + 1)
    {
        return None;
    }
    let first = screen[..ask]
        .iter()
        .rposition(|row| row.trim_start().starts_with(['─', '▔']))
        .map_or(0, |rule| rule + 1);
    let mut rows: Vec<&str> = screen[first..ask]
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty() && !row.starts_with('╌'))
        .collect();
    // the hook posts the whole plan as a message, and the screen may only hold its end.
    let plan = screen[ask].trim() == CLAUDE_PLAN_ASK;
    if plan {
        rows.clear();
    } else if rows.len() > CLAUDE_PERMISSION_ROWS {
        rows.truncate(CLAUDE_PERMISSION_ROWS);
        rows.push("…");
    }
    rows.insert(0, screen[ask].trim());
    let reply = options
        .last()
        .filter(|option| plan && option.option.label.starts_with("Tell Claude"))
        .map(|option| option.ordinal);
    Some(ParsedDialog {
        prompt: rows.join("\n"),
        options,
        reply,
    })
}

const CLAUDE_PLAN_ASK: &str = "Would you like to proceed?";

/// a live prompt of Claude's replaces its input box, so a box beneath one means the prompt is quoted text. a rule alone does not: a named chat draws its name in one under every prompt.
fn input_box_in(rows: &[String]) -> bool {
    rows.iter()
        .any(|row| row.trim_start().starts_with('❯') && parse_option_row(row).is_none())
}

/// enough to judge a command or name a file; an edit's whole diff belongs to the terminal.
const CLAUDE_PERMISSION_ROWS: usize = 14;

/// whichever of Claude's prompts is on screen.
pub(crate) fn parse_claude_dialog(screen: &[String]) -> Option<ParsedDialog> {
    parse_claude_pause_dialog(screen).or_else(|| parse_claude_permission_dialog(screen))
}

fn is_approval_heading(prompt: &str) -> bool {
    [
        "Would you like to run",
        "Would you like to make",
        "Would you like to grant",
        "Would you like to send input",
        "Do you want to approve network access",
    ]
    .iter()
    .any(|start| prompt.starts_with(start))
}

impl ParsedDialog {
    pub(crate) fn selection_keys(&self, label: &str) -> Option<Vec<u8>> {
        let selected = self.options.iter().find(|option| option.selected)?;
        let mut matching = self
            .options
            .iter()
            .filter(|option| Some(option.ordinal) != self.reply && option.option.label == label);
        let target = match matching.next() {
            Some(target) => target.ordinal,
            None => self.reply?,
        };
        if matching.next().is_some() {
            return None;
        }
        let key = if target > selected.ordinal {
            b"\x1b[B"
        } else {
            b"\x1b[A"
        };
        Some(key.repeat(target.abs_diff(selected.ordinal) as usize))
    }

    pub(crate) fn choices(&self) -> impl Iterator<Item = &QuestionOption> {
        self.options
            .iter()
            .filter(|option| Some(option.ordinal) != self.reply)
            .map(|option| &option.option)
    }

    pub fn into_pending_question(self) -> PendingQuestion {
        let approval = is_approval_heading(&self.prompt)
            || self.options.iter().any(|option| {
                option
                    .option
                    .label
                    .starts_with("Switch to Default and start coding")
            });
        PendingQuestion {
            options: Some(self.choices().cloned().collect()),
            accepts_text: self.reply.is_some(),
            prompt: self.prompt,
            approval,
            ..Default::default()
        }
    }

    /// requires BOTH a downgrade option and a keep option; a `/model` picker whose entries merely
    /// name models returns `None`.
    pub fn downgrade(&self) -> Option<DowngradeDialog> {
        // match only the two known (downgrade, keep) pairs by codex's actual wording; a loose
        // "Switch to + Keep" test would misfire on plan mode ("Switch to Default and start coding"
        // / "Continue planning").
        let (downgrade, keep) = self
            .safety_buffering_pair()
            .or_else(|| self.rate_limit_pair())?;
        let selected_ordinal = self
            .options
            .iter()
            .find(|o| o.selected)
            .map(|o| o.ordinal)
            .unwrap_or(1);
        Some(DowngradeDialog {
            prompt: self.prompt.clone(),
            selected_ordinal,
            keep_ordinal: keep.ordinal,
            keep_label: keep.option.label.clone(),
            downgrade_label: downgrade.option.label.clone(),
        })
    }

    fn safety_buffering_pair(&self) -> Option<(&ParsedOption, &ParsedOption)> {
        let downgrade = self
            .options
            .iter()
            .find(|o| o.option.label.to_ascii_lowercase().contains("faster model"))?;
        let keep = self.options.iter().find(|o| {
            o.option
                .label
                .trim()
                .to_ascii_lowercase()
                .starts_with("keep waiting")
        })?;
        Some((downgrade, keep))
    }

    /// the first "keep current model" is option 2, never the "(never show again)" row, so Team
    /// Machine never persists a codex config change.
    fn rate_limit_pair(&self) -> Option<(&ParsedOption, &ParsedOption)> {
        let downgrade = self.options.iter().find(|o| {
            o.option
                .label
                .to_ascii_lowercase()
                .starts_with("switch to ")
        })?;
        let keep = self.options.iter().find(|o| {
            o.option
                .label
                .trim()
                .to_ascii_lowercase()
                .starts_with("keep current model")
        })?;
        Some((downgrade, keep))
    }
}

/// cheap trigger for Claude's provider-safeguards pause dialog: Claude places the flag text word by
/// word with cursor-column moves, so stripped text never holds that phrase; the title is drawn as
/// one run.
pub fn chunk_may_open_claude_pause(stripped: &str) -> bool {
    stripped.contains("Session paused")
}

const CLAUDE_PAUSE_PHRASE: &str = "safeguards flagged this session";

/// Claude writes no transcript row and fires no Stop for the "Session paused" dialog, so the turn
/// stays open and a waiting parent would sleep to its deadline. rendered, it is a rule row, the
/// title, the flag text and numbered options with only status rows below; a copy quoted in a
/// session's output has the input box beneath it and never matches.
pub fn claude_dialog(screen: &[String]) -> Option<PendingQuestion> {
    let dialog = parse_claude_dialog(screen)?;
    Some(PendingQuestion {
        approval: dialog.prompt != CLAUDE_PLAN_ASK,
        ..dialog.into_pending_question()
    })
}

pub(crate) fn parse_claude_pause_dialog(screen: &[String]) -> Option<ParsedDialog> {
    let title = claude_pause_title_row(screen)?;
    if input_box_in(&screen[title + 1..]) {
        return None;
    }
    let mut flagged = None;
    let mut details = None;
    let mut options: Vec<ParsedOption> = Vec::new();
    for row in &screen[title + 1..] {
        let trimmed = row.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(option) = parse_option_row(row) {
            options.push(option);
            continue;
        }
        if !options.is_empty() {
            continue;
        }
        if flagged.is_none() && trimmed.contains(CLAUDE_PAUSE_PHRASE) {
            let end = trimmed.find(". ").map_or(trimmed.len(), |end| end + 1);
            flagged = Some(trimmed[..end].to_string());
        } else if trimmed.starts_with("Details:") {
            details = Some(trimmed.to_string());
        }
    }
    let flagged = flagged?;
    if options.len() < 2
        || options
            .iter()
            .enumerate()
            .any(|(index, option)| option.ordinal != index as u64 + 1)
    {
        return None;
    }
    let prompt = match details {
        Some(details) => format!("Session paused: {flagged} {details}"),
        None => format!("Session paused: {flagged}"),
    };
    Some(ParsedDialog {
        prompt,
        options,
        reply: None,
    })
}

/// Claude asks before a `/model` or `/effort` that drops the conversation's cache, and nothing else
/// tells the session it is waiting. true only while the question is the last thing drawn and its
/// yes row is selected, so Enter confirms it; a copy quoted in output has the input box beneath it.
pub fn claude_switch_awaits_enter(screen: &[String]) -> bool {
    let Some(body) = screen
        .iter()
        .rposition(|row| row.trim().starts_with("Your next response will be slower"))
    else {
        return false;
    };
    let below = &screen[body + 1..];
    let options: Vec<_> = below
        .iter()
        .filter_map(|row| parse_option_row(row))
        .collect();
    matches!(&options[..], [yes, no]
        if yes.selected
            && yes.option.label.starts_with("Yes, switch to ")
            && no.option.label == "No, go back")
        && !input_box_in(below)
}

/// each permission mode of Claude's: our option value, its `--permission-mode`, and its mode line.
const CLAUDE_MODES: [(&str, &str, &str); 5] = [
    ("bypass", "bypassPermissions", "bypass permissions on"),
    ("auto", "auto", "auto mode on"),
    ("ask", "manual", "manual mode on"),
    ("accept-edits", "acceptEdits", "accept edits on"),
    ("plan", "plan", "plan mode on"),
];

pub(crate) fn claude_mode_flag(value: &str) -> Option<&'static str> {
    CLAUDE_MODES
        .iter()
        .find(|(option, ..)| *option == value)
        .map(|(_, flag, _)| *flag)
}

/// hooks still report manual mode by its older name.
pub(crate) fn claude_mode_from_hook(mode: &str) -> Option<&'static str> {
    CLAUDE_MODES
        .iter()
        .find(|(_, flag, _)| *flag == mode || (mode == "default" && *flag == "manual"))
        .map(|(option, ..)| *option)
}

/// the mode line sits under the input box, and a prompt replaces both.
pub(crate) fn claude_mode_on_screen(screen: &[String]) -> Option<&'static str> {
    screen
        .iter()
        .rev()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .take(6)
        .find_map(|row| {
            let row = row.trim_start_matches(['⏸', '⏵', ' ']);
            CLAUDE_MODES
                .iter()
                .find(|(.., line)| row.starts_with(line))
                .map(|(option, ..)| *option)
        })
}

/// its search box takes every keystroke as filter text, so a paste typed there is never a prompt.
pub fn claude_settings_panel(screen: &[String]) -> bool {
    screen.iter().any(|row| {
        let row = row.trim();
        row.starts_with("Search settings") || row.starts_with("No settings match \"")
    })
}

fn claude_pause_title_row(screen: &[String]) -> Option<usize> {
    let title = screen
        .iter()
        .rposition(|row| row.trim() == "Session paused")?;
    screen[..title]
        .iter()
        .rev()
        .find(|row| !row.trim().is_empty())
        .is_some_and(|row| row.trim_start().starts_with('─'))
        .then_some(title)
}

/// the dialog can span any number of chunks, so the render watch stays armed until a rule row
/// appears below the title.
pub fn claude_pause_in_progress(screen: &[String]) -> bool {
    claude_pause_title_row(screen).is_some_and(|title| {
        !screen[title + 1..]
            .iter()
            .any(|row| row.trim_start().starts_with('─'))
    })
}

fn parse_option_row(row: &str) -> Option<ParsedOption> {
    let selected = {
        let start = row.trim_start();
        start.starts_with('›') || start.starts_with('❯') || start.starts_with('>')
    };
    let row = row.trim_start_matches(['›', '❯', '>', ' ']).trim();
    let dot = row.find(". ")?;
    let ordinal: u64 = row[..dot].parse().ok()?;
    if ordinal == 0 || ordinal > 12 {
        return None;
    }
    let rest = row[dot + 2..].trim();
    if rest.is_empty() {
        return None;
    }
    let (label, description) = match rest.find("  ") {
        Some(split) => (
            rest[..split].trim().to_string(),
            Some(rest[split..].trim().to_string()).filter(|d| !d.is_empty()),
        ),
        None => (rest.to_string(), None),
    };
    Some(ParsedOption {
        ordinal,
        selected,
        option: QuestionOption { label, description },
    })
}

/// trimming on every append would memmove the whole ring per PTY chunk on the hot path under the
/// state mutex; hysteresis amortizes copying to ~2×.
const RING_SLACK: usize = 128 * 1024;

/// a plain `Vec` keeps the bytes contiguous for the renderer.
pub fn append_ring(ring: &mut Vec<u8>, bytes: &[u8]) {
    ring.extend_from_slice(bytes);
    if ring.len() > RING_CAPACITY + RING_SLACK {
        let cut = ring.len() - RING_CAPACITY;
        ring.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_cached_model_switch_is_confirmed_only_while_its_yes_row_is_selected() {
        // recorded from Claude Code 2.1.357
        let drawn = "\x1b[2J\x1b[H❯ /model fable\r\x1b[2B▔▔▔▔▔▔▔▔\r\x1b[2C\x1b[1B\x1b[1mSwitch model?\x1b[22m\x1b[39m\x1b[K\r\x1b[2C\x1b[1B\x1b[38;5;248mYour next response will be slower and use more tokens\r\x1b[5C\x1b[1B\x1b[39m\x1b[K\r\x1b[2C\x1b[1BThis conversation is cached for the\x1b[39Gcurrent\x1b[47Gmodel.\x1b[54GSwitching\x1b[64Gto\x1b[67G\x1b[1mFable 5.2\x1b[77G\x1b[22mmeans\x1b[83Gthe\x1b[87Gfull\x1b[92Ghistory\x1b[100Ggets\x1b[105Gre-read.\r\x1b[5C\x1b[1B\x1b[K\r\x1b[2C\x1b[1B\x1b[38;5;153m❯\x1b[5G\x1b[38;5;248m1. \x1b[38;5;153mYes, switch to Fable 5.2\r\x1b[1B\x1b[39m \x1b[3G  \x1b[38;5;248m2. \x1b[39mNo, go back\x1b[K\r\x1b[1B\x1b[K\r\x1b[1B  \x1b[38;5;248menter to confirm · esc to cancel\x1b[39m\x1b[K";
        let screen = crate::terminal_engine::render_inferred(drawn.as_bytes()).screen;
        assert!(claude_switch_awaits_enter(&screen), "{screen:#?}");

        let mut declining = screen.clone();
        for row in &mut declining {
            *row = row.replace("❯ 1.", "  1.").replace("  2.", "❯ 2.");
        }
        assert!(!claude_switch_awaits_enter(&declining));

        let mut quoted = screen;
        quoted.extend(rows(&["────────────", "❯ ", "────────────"]));
        assert!(!claude_switch_awaits_enter(&quoted));
    }

    #[test]
    fn command_approval_keeps_the_operation_and_respects_the_visible_choice() {
        let screen = rows(&[
            "Would you like to run the following command?",
            "",
            "$ git status --short",
            "",
            "› 1. Yes, proceed",
            "  2. No, cancel",
            "Press enter to confirm or esc to cancel",
        ]);
        let dialog = parse_dialog(&screen).expect("approval dialog");
        assert_eq!(
            dialog.selection_keys("No, cancel").as_deref(),
            Some(&b"\x1b[B"[..])
        );
        assert_eq!(
            dialog.selection_keys("Yes, proceed").as_deref(),
            Some(&b""[..])
        );
        let question = dialog.into_pending_question();
        assert!(question.approval);
        assert!(question.prompt.contains("git status --short"));
    }

    #[test]
    fn codex_quota_overlay_alerts_only_on_a_correlated_downgrade() {
        {
            let screen = rows(&[
                "   Approaching rate limits",
                "   Switch to gpt-5.4-mini for lower credit usage?",
                "›  1. Switch to gpt-5.4-mini                 Small, fast, and cost-efficient model for simpler coding tasks.",
                "   2. Keep current model",
                "   3. Keep current model (never show again)  Hide future rate limit reminders about switching models.",
                "   Press enter to confirm or esc to go back",
            ]);
            let question = dialog_on_screen(&screen).expect("dialog detected");
            assert!(
                question
                    .prompt
                    .contains("Switch to gpt-5.4-mini for lower credit usage?")
            );
            assert!(question.prompt.contains("Approaching rate limits"));
            let options = question.options.expect("options");
            assert_eq!(options.len(), 3);
            assert_eq!(options[0].label, "Switch to gpt-5.4-mini");
            assert_eq!(options[1].label, "Keep current model");
            assert_eq!(options[2].label, "Keep current model (never show again)");
            assert!(
                options[0]
                    .description
                    .as_deref()
                    .is_some_and(|d| d.starts_with("Small, fast")),
            );
        }

        {
            let ranks = fleet_ranks();
            let now = 1_000_000;
            let recent = now - 5_000; // a downgrade prompt seen 5s ago
            let stale = now - (DOWNGRADE_CORRELATION_MS + 1);

            let dg = involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", recent, now, &ranks)
                .expect("a correlated tier drop must alert");
            assert_eq!(dg.from, "gpt-5.6-sol");
            assert_eq!(dg.to, "gpt-5.6-luna");
            assert!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.4-mini", recent, now, &ranks)
                    .is_some()
            );

            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", 0, now, &ranks),
                None,
                "a drop with no downgrade prompt is a deliberate switch, not an alert"
            );
            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", stale, now, &ranks),
                None
            );
            assert_eq!(
                involuntary_downgrade_with("gpt-5.4-mini", "gpt-5.6-sol", recent, now, &ranks),
                None
            );
            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-sol", recent, now, &ranks),
                None
            );
            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "some-unknown", recent, now, &ranks),
                None
            );
        }
    }

    #[test]
    fn claude_plan_and_permission_prompts_become_answerable_questions() {
        // both recorded from Claude Code 2.1.358
        let plan = rows(&[
            "▔▔▔▔▔▔▔▔",
            " Ready to code?",
            " Here is Claude's plan:",
            "╌╌╌╌╌╌╌╌",
            " 1. Create /tmp/hello-plan.txt",
            "╌╌╌╌╌╌╌╌",
            " Would you like to proceed?",
            "",
            " ❯ 1. Yes, and switch to BYPASS PERMISSIONS (no further",
            "      prompts) for this session",
            "   2. Yes, manually approve edits",
            "   3. Tell Claude what to change",
            "      shift+tab to approve with this feedback",
            "",
            " ctrl+g to edit in VS Code · plan.md · esc to cancel",
        ]);
        let dialog = parse_claude_permission_dialog(&plan).expect("plan prompt");
        assert_eq!(
            dialog
                .selection_keys("Yes, manually approve edits")
                .as_deref(),
            Some(&b"\x1b[B"[..])
        );
        assert_eq!(
            dialog.selection_keys("use a .md file instead").as_deref(),
            Some(&b"\x1b[B\x1b[B"[..])
        );
        let question = claude_dialog(&plan).expect("plan question");
        assert!(question.accepts_text && !question.approval);
        assert_eq!(
            question.options.as_deref().map(|options| options
                .iter()
                .map(|option| option.label.as_str())
                .collect::<Vec<_>>()),
            Some(vec![
                "Yes, and switch to BYPASS PERMISSIONS (no further prompts) for this session",
                "Yes, manually approve edits",
            ])
        );

        let command = rows(&[
            "────────────",
            " Bash command",
            " Create empty file /tmp/a",
            "╌╌╌╌╌╌╌╌╌╌╌╌",
            " touch /tmp/a",
            "╌╌╌╌╌╌╌╌╌╌╌╌",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. Yes, and always allow access to /tmp from this project",
            "   3. No",
            " tab to amend · esc to cancel",
        ]);
        let question = claude_dialog(&command).expect("permission question");
        assert!(question.approval && !question.accepts_text);
        assert_eq!(
            question.prompt,
            "Do you want to proceed?\nBash command\nCreate empty file /tmp/a\ntouch /tmp/a"
        );
        let dialog = parse_claude_permission_dialog(&command).expect("permission prompt");
        assert_eq!(dialog.selection_keys("Never"), None);

        // a named chat draws its name in a rule beneath the prompt.
        let mut named = command;
        named.push("──────── add-a-file ─".to_string());
        assert!(claude_dialog(&named).is_some());

        let mut quoted = named;
        quoted.extend(rows(&["❯ ", "────────────"]));
        assert_eq!(claude_dialog(&quoted), None);
    }

    fn fleet_ranks() -> Vec<tm_policy::ModelRank> {
        ["(?i)sol", "(?i)luna", "(?i)mini", "(?i)nano"]
            .into_iter()
            .enumerate()
            .map(|(index, model_regex)| tm_policy::ModelRank {
                model_regex: model_regex.to_string(),
                rank: (3 - index) as u8,
            })
            .collect()
    }
}
