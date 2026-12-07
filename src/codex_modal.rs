//! Detect codex TUI selection dialogs from the rendered screen.
//!
//! Codex renders some prompts as raw TUI selection dialogs that never appear
//! on its structured event stream — the rate-limit "switch to <mini>?" nudge,
//! the workspace-trust prompt, the `/model` picker, credit-limit prompts. The
//! stream-tail question scan in `state.rs` cannot see them reliably: codex
//! repaints its whole screen with cursor positioning, so `ansi::strip`
//! squashes the dialog rows and the tail window slides past the (drawn-once)
//! dialog while the spinner keeps repainting.
//!
//! These dialogs default their selection to an action (the rate-limit one
//! defaults to "Switch to gpt-x-mini"), so any injected Enter — a tm
//! send, a mail nudge — silently accepts it. Real incident 2026-07-09: a
//! send landed while the rate-limit dialog was up and swapped a mini model
//! into large in-flight work.
//!
//! Detection therefore works on the RENDERED screen (the same `render.rs`
//! vt100 path summaries use), which is stable for as long as the dialog is
//! actually visible: `state.rs` keeps a bounded ring of raw codex PTY bytes,
//! and when a cheap per-chunk trigger fires it renders the ring and calls
//! [`parse_dialog`] to lift any selection dialog off the screen. The resulting
//! question flows into the normal `awaiting_answer` machinery, which holds
//! sends, suppresses the mail nudge, and surfaces the options to `answer`.
//!
//! The two prompts that swap the capable model for a cheaper one — the
//! rate-limit "switch to a mini model" nudge and the server-driven "additional
//! safety checks / retry with a faster model" prompt — are additionally
//! classified by [`ParsedDialog::downgrade`] and AUTO-DECLINED by the state
//! ticker (it injects the keystrokes to pick the "keep the capable model"
//! option), so a session never silently drops tiers.

use crate::activity::QuestionOption;
use crate::session::PendingQuestion;

/// Raw-byte ring capacity for the screen render. Codex full-screen repaints
/// are a few KB each; 256 KiB always contains several complete repaints, so
/// rendering the ring reconstructs the current screen faithfully.
pub const RING_CAPACITY: usize = 256 * 1024;

/// How many chunks after a trigger we keep re-rendering the screen while no
/// dialog has been confirmed yet. A dialog draw can straddle chunk
/// boundaries; the footer hint arrives last, so a small window is enough.
pub const DIALOG_WATCH_CHUNKS: u8 = 4;

/// How many CONSECUTIVE renders must show no dialog before a *detected* dialog
/// is considered gone. Codex repaints its whole screen continuously, so a
/// render captured mid-repaint (the ring ends after codex cleared the dialog
/// region but before it redrew it) misses the dialog for a single frame. If we
/// dropped the hold on that lone frame, `awaiting_answer` would flicker false
/// for ~one chunk — a window an injected send or mail nudge rides onto the
/// dialog's default (a model downgrade). A real dismissal misses every frame,
/// so consecutive misses climb to this threshold within a fraction of a second
/// once the dialog is truly gone; a transient one-frame miss never does.
/// Real incident 2026-07-09 (ab-mrekb3ze-17009): the "Additional safety
/// checks / Retry with a faster model" hold oscillated true→false→true every
/// ~15s, each ~20ms false window a chance to accept the downgrade.
pub const DIALOG_CLEAR_MISSES: u8 = 5;

/// The selection-dialog footer codex renders under every arrow-key dialog
/// ("Press enter to confirm or esc to go back"). Matching the stable prefix
/// keeps us robust to suffix wording changes.
const FOOTER_HINT: &str = "press enter to confirm";

/// Cheap per-chunk trigger: is it worth rendering the screen after this
/// chunk? Runs on the ANSI-stripped chunk text on the hot path, so it is a
/// plain case-insensitive substring check, not a render.
pub fn chunk_may_open_dialog(stripped: &str) -> bool {
    let lower = stripped.to_ascii_lowercase();
    lower.contains(FOOTER_HINT)
}

/// One parsed option row of a codex selection dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOption {
    /// 1-based ordinal codex printed (`N.`).
    pub ordinal: u64,
    /// Whether codex's `›`/`❯` selection caret was on this row (the default a
    /// bare Enter would accept).
    pub selected: bool,
    pub option: QuestionOption,
}

/// A codex selection dialog parsed off the rendered screen, keeping the
/// ordinals and caret that [`PendingQuestion`] discards. Both the generic
/// question hold ([`ParsedDialog::into_pending_question`]) and the
/// model-downgrade auto-decline ([`ParsedDialog::downgrade`]) are derived from
/// this single parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDialog {
    pub prompt: String,
    pub options: Vec<ParsedOption>,
}

/// A codex model-downgrade selection dialog and how to decline it while
/// keeping the capable model. Only the two known downgrade prompts are
/// classified — the rate-limit "switch to a mini model" nudge and the
/// "additional safety checks / retry with a faster model" prompt. Every other
/// selection dialog (a `/model` picker, a trust prompt, an approval) is left
/// alone so it is never auto-answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DowngradeDialog {
    pub prompt: String,
    /// 1-based ordinal codex currently highlights — the downgrade default that
    /// a stray Enter would accept.
    pub selected_ordinal: u64,
    /// 1-based ordinal of the option that keeps the capable model.
    pub keep_ordinal: u64,
    /// Label of the keep option (for logs/alerts).
    pub keep_label: String,
    /// Label of the downgrade option we are avoiding (for logs/alerts).
    pub downgrade_label: String,
}

impl DowngradeDialog {
    /// Key tokens to inject to move codex's caret from its current (downgrade)
    /// default to the keep option and confirm — e.g. `["down", "enter"]`.
    /// Deterministic: codex opens these dialogs with the caret on the downgrade
    /// (option 1) and the keep option sits below it, but the delta is computed
    /// from the actual caret so it stays correct if that ever changes.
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

/// A codex model change where the new model is a lower tier than the one the
/// turn was previously running — a downgrade that slipped past prevention
/// (auto-decline + config suppression). Detected off codex's authoritative
/// `turn_context.model` event, not the rendered footer. The transport raises a
/// loud user alert for it. `from` is the model the session was just running;
/// `to` is the lower-tier model it dropped to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDowngrade {
    pub from: String,
    pub to: String,
}

/// How recently a codex downgrade PROMPT (the safety-buffering / rate-limit
/// dialog Team Machine detects and auto-declines) must have been seen for a model
/// tier drop to count as INVOLUNTARY — the "slipped past prevention" signature.
/// A tier drop with no recent prompt is treated as a deliberate `/model` switch
/// and does not alert. The prompt-to-drop gap is a turn or two (seconds), plus
/// slack for slow safety checks; kept short so a stale witness can't attribute a
/// much-later deliberate switch to a long-resolved prompt.
pub const DOWNGRADE_CORRELATION_MS: u64 = 120_000;

/// Decide whether a codex model change warrants a loud user alert. Returns
/// `Some` only for an INVOLUNTARY downgrade: the new model is a strictly lower
/// tier than the previous one AND a downgrade prompt was seen within
/// [`DOWNGRADE_CORRELATION_MS`] (`downgrade_seen_ms` is the witness timestamp,
/// `0` = never). An upgrade, a same/higher tier, an unrankable model, or a drop
/// with no recent prompt (a deliberate `/model` switch) returns `None`.
/// Ranks come from reloadable policy (`[models]` ranks); with none
/// configured nothing is rankable and nothing alerts.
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

/// Decide with explicitly injected ranks (empty = neutral: never alerts).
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

/// Rank with explicitly injected rows (empty = neutral: always `None`).
pub fn model_tier_rank_with(model: &str, ranks: &[tm_policy::ModelRank]) -> Option<u8> {
    ranks.iter().find_map(|row| {
        regex::Regex::new(&row.model_regex)
            .ok()
            .filter(|pattern| pattern.is_match(model))
            .map(|_| row.rank)
    })
}

/// Find a codex selection dialog on the rendered screen and lift it into a
/// [`PendingQuestion`], discarding ordinals/caret. Production code parses via
/// [`parse_dialog`] (it also needs the downgrade classification); this is the
/// convenience wrapper the tests assert against.
#[cfg(test)]
pub fn dialog_on_screen(screen: &[String]) -> Option<PendingQuestion> {
    parse_dialog(screen).map(ParsedDialog::into_pending_question)
}

/// Parse a codex selection dialog off the rendered screen, keeping ordinals and
/// the caret. Returns `None` when no dialog is visible.
///
/// Shape on screen (as codex draws it):
///
/// ```text
///    Approaching rate limits
///    Switch to gpt-5.4-mini for lower credit usage?
/// ›  1. Switch to gpt-5.4-mini                 Small, fast, and cost-efficient model…
///    2. Keep current model
///    3. Keep current model (never show again)  Hide future rate limit reminders…
///    Press enter to confirm or esc to go back
/// ```
pub fn parse_dialog(screen: &[String]) -> Option<ParsedDialog> {
    let footer = screen
        .iter()
        .rposition(|row| row.trim().to_ascii_lowercase().starts_with(FOOTER_HINT))?;

    // walk upward from the footer collecting `N. label` option rows. codex
    // pads the dialog with blank rows (question / options / footer are each
    // separated by one), so blanks are skipped; the walk is distance-bounded
    // so a footer echo without a dialog never scans the whole screen.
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
            // text between the options and the footer we don't recognize —
            // not a selection dialog (e.g. conversation echo of the hint).
            return None;
        }
        // first non-option row above the options: the dialog title/question.
        prompt_rows.push(row.to_string());
        // the row above may be the dialog header (e.g. "Approaching rate
        // limits" above the question line); include it when it is short and
        // title-like.
        if idx > 0 {
            let above = screen[idx - 1].trim();
            if !above.is_empty() && !row.ends_with('?') {
                // row was already the title; stop.
            } else if !above.is_empty() && above.len() <= 60 && !above.ends_with('.') {
                prompt_rows.push(above.to_string());
            }
        }
        break;
    }

    // a real dialog numbers its options from 1 and has at least two.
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
    Some(ParsedDialog { prompt, options })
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
            .filter(|option| option.option.label == label);
        let target = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let key = if target.ordinal > selected.ordinal {
            b"\x1b[B"
        } else {
            b"\x1b[A"
        };
        Some(key.repeat(target.ordinal.abs_diff(selected.ordinal) as usize))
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
            prompt: self.prompt,
            options: Some(self.options.into_iter().map(|o| o.option).collect()),
            approval,
            ..Default::default()
        }
    }

    /// Classify this dialog as a known model-downgrade prompt, returning how to
    /// decline it. Requires BOTH a downgrade option (offers a cheaper/faster
    /// model) AND a keep option (keeps the capable model); any other dialog —
    /// including a `/model` picker whose entries merely name models — returns
    /// `None` and is never auto-answered.
    pub fn downgrade(&self) -> Option<DowngradeDialog> {
        // Match ONLY the two known codex model-downgrade prompts by their
        // specific (downgrade, keep) option pair. A loose "any Switch-to + any
        // Keep option" test would misfire on unrelated dialogs — e.g. plan mode
        // ("Switch to Default and start coding" / "Continue planning") — so each
        // pair is pinned to the wording codex actually renders.
        let (downgrade, keep) = self
            .safety_buffering_pair()
            .or_else(|| self.rate_limit_pair())?;
        // caret / default codex would accept. These dialogs default to the
        // downgrade (option 1); reading the actual caret keeps the decline
        // delta correct if that ever changes.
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

    /// The "additional safety checks" prompt: "Retry with a faster model" +
    /// "Keep waiting". Returns the (downgrade, keep) option pair.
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

    /// The rate-limit nudge: "Switch to <model>" + "Keep current model". Returns
    /// the (downgrade, keep) option pair. The first "keep current model" is
    /// option 2 — never the "(never show again)" row, so Team Machine never
    /// silently persists a codex config change.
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

/// Parse one dialog option row: an optional `›` selection caret, `N.`, a
/// label, and an optional description separated by a run of 2+ spaces
/// (codex column-aligns descriptions).
/// cheap trigger for Claude's provider-safeguards pause dialog. Claude places
/// the flag text word by word with cursor-column moves, so stripped text never
/// holds that phrase; the title is drawn as one run.
pub fn chunk_may_open_claude_pause(stripped: &str) -> bool {
    stripped.contains("Session paused")
}

const CLAUDE_PAUSE_PHRASE: &str = "safeguards flagged this session";

/// Claude's "Session paused" dialog: the provider's safeguards stopped the
/// session and it waits for a person to switch models or edit the prompt.
/// Claude writes no transcript row and fires no Stop for it, so the turn stays
/// open and a parent waiting on a reply slept to its deadline (t-mv1dd4n2).
/// Rendered, it is a rule row, the `Session paused` title, the flag text and
/// numbered options, with nothing but status rows below. A copy quoted in a
/// session's own output always has Claude's input box (rule rows) beneath it,
/// so it never matches.
pub fn claude_pause_dialog(screen: &[String]) -> Option<PendingQuestion> {
    let dialog = parse_claude_pause_dialog(screen)?;
    Some(PendingQuestion {
        approval: true,
        ..dialog.into_pending_question()
    })
}

pub(crate) fn parse_claude_pause_dialog(screen: &[String]) -> Option<ParsedDialog> {
    let title = claude_pause_title_row(screen)?;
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
            // the input box came back: the dialog is gone, this is history.
            if trimmed.starts_with('─') {
                return None;
            }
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
    Some(ParsedDialog { prompt, options })
}

/// Claude's `/config` settings panel is on screen. Its search box takes every
/// keystroke as filter text, so a paste typed there is never a prompt: the
/// panel shows the `Search settings…` placeholder, or `No settings match "…"`
/// once the filter matches nothing.
pub fn claude_settings_panel(screen: &[String]) -> bool {
    screen.iter().any(|row| {
        let row = row.trim();
        row.starts_with("Search settings") || row.starts_with("No settings match \"")
    })
}

/// Row of a `Session paused` title that opens a dialog: a rule row sits above
/// it.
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

/// A Claude pause dialog whose title is drawn but whose flag row and options
/// are still arriving: no rule row below the title yet. The dialog can span
/// any number of chunks, so the render watch stays armed while this holds. A
/// quoted copy in history has the input box's rule row beneath it and ends
/// the watch.
pub fn claude_pause_in_progress(screen: &[String]) -> bool {
    claude_pause_title_row(screen).is_some_and(|title| {
        !screen[title + 1..]
            .iter()
            .any(|row| row.trim_start().starts_with('─'))
    })
}

fn parse_option_row(row: &str) -> Option<ParsedOption> {
    // the caret marks the default before we strip it; detect it first.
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

/// Slack over [`RING_CAPACITY`] before the ring is trimmed. Trimming on
/// every append would memmove ~the whole ring per PTY chunk once full
/// (256× copy amplification with codex's small repaint chunks — this runs
/// on the hot path under the state mutex). With hysteresis the drain runs
/// once per `RING_SLACK` bytes of traffic, so amortized copying stays ~2×.
const RING_SLACK: usize = 128 * 1024;

/// Append `bytes` to `ring`, keeping at least the last [`RING_CAPACITY`]
/// bytes. Plain `Vec` keeps the bytes contiguous for the renderer; the
/// occasional over-capacity tail (up to `RING_SLACK`) only adds context.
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

            // the real burn: sol→luna with a recent prompt → involuntary, alert.
            let dg = involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", recent, now, &ranks)
                .expect("a correlated tier drop must alert");
            assert_eq!(dg.from, "gpt-5.6-sol");
            assert_eq!(dg.to, "gpt-5.6-luna");
            // sol→mini too.
            assert!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.4-mini", recent, now, &ranks)
                    .is_some()
            );

            // a deliberate /model switch: same tier drop but NO recent prompt.
            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", 0, now, &ranks),
                None,
                "a drop with no downgrade prompt is a deliberate switch, not an alert"
            );
            // a prompt too long ago is not correlated either.
            assert_eq!(
                involuntary_downgrade_with("gpt-5.6-sol", "gpt-5.6-luna", stale, now, &ranks),
                None
            );
            // an upgrade never alerts, even with a recent prompt.
            assert_eq!(
                involuntary_downgrade_with("gpt-5.4-mini", "gpt-5.6-sol", recent, now, &ranks),
                None
            );
            // a same-tier or unrankable change never alerts.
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

    // synthetic repaint of the rate-limit switch dialog in the shape codex
    // draws it (see `parse_dialog`): a clear-screen, then cursor-addressed
    // dialog rows with spinner traffic around them — the screen-render path
    // must lift the dialog off the rendered screen.
}
