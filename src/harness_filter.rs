//! Drop TUI chrome from rendered rows so what survives is conversation.
//!
//! Each harness ships its own decorations: Claude has a welcome banner,
//! an input box bracketed by horizontal rules, a status footer, and a
//! spinner. Codex has its own prompt + footer. Plain shells have no
//! chrome. The filters are conservative — when a row looks ambiguous,
//! keep it.

use crate::harness::Harness;

pub fn filter_rows(harness: Harness, rows: &[String]) -> Vec<String> {
    let predicates: &[fn(&str) -> bool] = match harness {
        Harness::Claude => CLAUDE_CHROME,
        Harness::Codex => CODEX_CHROME,
        Harness::Pi => PI_CHROME,
        // For Shell + Other we don't strip anything — the user is looking
        // at raw output and we should not guess.
        Harness::OpenCode => OPENCODE_CHROME,
        Harness::Grok
        | Harness::Agy
        | Harness::Muse
        | Harness::Fx
        | Harness::Shell
        | Harness::Other => &[],
    };
    // Strip codex interactive-overlay blocks first, while the control-hint
    // anchor is still present (the per-row predicates would otherwise remove
    // the anchor and orphan a plain option line like `2. Keep current model`).
    let rows: Vec<String> = if matches!(harness, Harness::Codex) {
        strip_codex_overlay_block(rows.to_vec())
    } else {
        rows.to_vec()
    };
    rows.into_iter()
        .filter(|row| !predicates.iter().any(|p| p(row)))
        .collect()
}

/// Remove a codex interactive overlay (rate-limit / model-switch / confirm
/// menu) as a contiguous *block*, not just the lines an individual predicate
/// recognizes. The per-row predicates catch the control hint and the dialog's
/// fixed phrasing, but a plain option like `2. Keep current model` has no
/// description column and isn't recognizable in isolation — so it would leak
/// into the summary. Here we anchor on the control hint
/// ("Press enter to confirm or esc to go back") and walk backward over the
/// overlay's option/prompt/title lines, dropping the whole block.
fn strip_codex_overlay_block(rows: Vec<String>) -> Vec<String> {
    let mut drop = vec![false; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        if !is_codex_overlay_control_hint(row) {
            continue;
        }
        drop[i] = true;
        // Walk backward over the overlay body: numbered options, the dialog
        // prompt (a line ending in `?`), the fixed title, and blank/decoration
        // lines. Stop at the first line that doesn't look like part of the
        // overlay so we never eat preceding conversation.
        let mut j = i;
        while j > 0 {
            j -= 1;
            let t = rows[j].trim();
            let is_overlay_line = t.is_empty()
                || is_codex_overlay_option_loose(t)
                || t.ends_with('?')
                || t == "Approaching rate limits";
            if is_overlay_line {
                drop[j] = true;
                if t == "Approaching rate limits" {
                    break;
                }
            } else {
                break;
            }
        }
    }
    rows.into_iter()
        .zip(drop)
        .filter_map(|(row, d)| (!d).then_some(row))
        .collect()
}

fn is_codex_overlay_control_hint(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    (lower.starts_with("press enter ")
        || lower.starts_with("press return ")
        || lower.starts_with("press esc ")
        || lower.starts_with("press escape "))
        && (lower.contains("confirm") || lower.contains("go back") || lower.contains("cancel"))
}

/// Loose numbered-option match for block-walking: `N. <text>` or a
/// `›`-selected variant, with or without a description column.
fn is_codex_overlay_option_loose(t: &str) -> bool {
    let body = t.strip_prefix('›').map(str::trim_start).unwrap_or(t);
    let mut chars = body.chars();
    let mut saw_digit = false;
    for ch in chars.by_ref() {
        if ch.is_ascii_digit() {
            saw_digit = true;
        } else if ch == '.' && saw_digit {
            break;
        } else {
            return false;
        }
    }
    saw_digit && !chars.as_str().trim().is_empty()
}

const CLAUDE_CHROME: &[fn(&str) -> bool] = &[
    is_horizontal_rule,
    is_box_corner_or_side,
    is_empty_prompt_arrow,
    is_spinner,
    is_status_footer,
    is_ctrl_c_hint,
    is_resume_hint,
    is_claude_hint_line,
    is_claude_image_placeholder,
    is_usage_limit_banner,
    is_tui_request_size_overlay,
];

const CODEX_CHROME: &[fn(&str) -> bool] = &[
    is_horizontal_rule,
    is_box_corner_or_side,
    is_empty_prompt_arrow,
    is_spinner,
    is_status_footer,
    is_codex_prompt_or_footer,
    is_codex_status_line,
    is_codex_transport_fallback,
    is_usage_limit_banner,
    is_tui_request_size_overlay,
    is_codex_overlay_dialog,
];

// pi's TUI chrome: horizontal rules between sections, the `⠋ Working...`
// spinner, and the status footer (`↑.. ↓.. (auto) ... thinking off`).
const PI_CHROME: &[fn(&str) -> bool] = &[is_horizontal_rule, is_spinner, is_status_footer];

const OPENCODE_CHROME: &[fn(&str) -> bool] = &[
    is_opencode_box_art,
    is_opencode_getting_started,
    is_opencode_footer,
    is_opencode_status_line,
];

/// A row dominated by `─` (U+2500) box-drawing dashes. Pure rules
/// (≥20 dashes, nothing else) always match. Partial rules — produced
/// when the TUI redraws an input-box border *across* a row that still
/// held text (vt100 honors the latest write per cell, so the result
/// is a mostly-dashes line with a few text fragments) — also match,
/// using a 4× dominance ratio.
///
/// Legitimate prose uses U+2014 `—` (em dash), not U+2500 `─`, so
/// false positives on real content are negligible.
pub(crate) fn is_horizontal_rule(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let dashes = t.chars().filter(|&c| c == '─').count();
    let non_dashes = t.chars().filter(|&c| c != '─').count();
    if dashes < 20 {
        return false;
    }
    // Pure rule, or dashes dominate (>=4x non-dash chars).
    non_dashes == 0 || dashes >= non_dashes.saturating_mul(4)
}

/// A row that is wrapped by box-drawing corners (╭╮╰╯) or wholly bracketed
/// by `│` on both sides — i.e. a banner-interior or banner edge row.
fn is_box_corner_or_side(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let first = t.chars().next().unwrap();
    let last = t.chars().last().unwrap();
    let corner = |c: char| matches!(c, '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘');
    // banner corners
    if corner(first) || corner(last) {
        return true;
    }
    // banner-wall row: starts and ends with vertical bar
    if first == '│' && last == '│' {
        return true;
    }
    false
}

/// A bare `❯` (waiting prompt). If the user has typed text after `❯`,
/// that's content worth keeping, so we only drop when the prompt is empty.
fn is_empty_prompt_arrow(s: &str) -> bool {
    let t = s.trim();
    t == "❯" || t == ">"
}

/// Claude's working spinner — a rotating glyph (`✻ Churned for Ns`,
/// `✶ Concocting…`, `✽ Pondering…`, or the bare glyph) at the start of the
/// line. These glyphs are exclusive to the animation; conversation uses
/// `⏺`/`⎿`.
fn is_spinner(s: &str) -> bool {
    s.trim().starts_with([
        '✻', '✺', '✶', '✵', '✴', '✷', '✸', '✹', '✽', '✳', '✢', '✦', '✧', '⠋', '⠙', '⠹', '⠸', '⠼',
        '⠴', '⠦', '⠧', '⠇', '⠏', '⠿',
    ])
}

/// Transient claude TUI affordances that aren't conversation: the bottom
/// `⏵⏵ bypass permissions …` / `? for shortcuts …` footer, the
/// `paste again to expand` hint, and `Tip:` nudges. These leak into the
/// scrollback as the input box redraws while a reply streams.
fn is_claude_hint_line(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("⏵⏵")
        || t.contains("bypass permissions on")
        || t.starts_with("? for shortcuts")
        || t.contains("shift+tab to cycle")
        || t == "paste again to expand"
        || t.starts_with("Tip: ")
}

/// Claude renders a pasted/captured image as a bare `[Image #N]` placeholder
/// row. It carries nothing a text summary can use, and the summarizer model
/// parrots the placeholders into summary bodies verbatim.
fn is_claude_image_placeholder(s: &str) -> bool {
    let t = s.trim();
    let Some(rest) = t.strip_prefix("[Image #") else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(']') else {
        return false;
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Status footer like `/Users/alex/team-machine main* Opus 4.7 (1M context) ctx:96% 5h:6%`.
fn is_status_footer(s: &str) -> bool {
    let t = s.trim();
    if !t.starts_with('/') {
        return false;
    }
    t.split_whitespace()
        .any(|field| field.strip_prefix("ctx:").is_some_and(is_percent))
        || (t.contains(" context)")
            && t.split_whitespace().last().is_some_and(|last| {
                last == "context)"
                    || last
                        .split_once(':')
                        .is_some_and(|(_, value)| is_percent(value))
            }))
}

fn is_percent(value: &str) -> bool {
    value.strip_suffix('%').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn is_codex_prompt_or_footer(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with('›') {
        return true;
    }

    t.rsplit_once(" · ").is_some_and(|(model, location)| {
        !model.trim().is_empty()
            && (location.starts_with('/') || location.starts_with("~/") || location == "~")
    })
}

fn is_codex_status_line(s: &str) -> bool {
    let t = s.trim();
    t.contains("Booting MCP server")
        || t.contains("Starting MCP server")
        || t.starts_with("Tip:")
        || t.contains("chatgpt.com/codex?app-landing-page")
        || t.contains("5h limit")
        || t == "breakdown."
        || t.contains("esc to interrupt")
        || t.contains("ctrl + t to view transcript")
        || t == "Summarize"
        || t.ends_with(" Summarize")
        || t.starts_with("Session renamed to ")
        || t.contains("To resume this session run codex resume")
        || (t.contains("then select ") && contains_parenthesized_uuid(t))
}

/// Codex's own network/transport retry notice ("Falling back from WebSockets
/// to HTTPS transport ..."). The tool's connectivity is not the session's
/// work, and a stuck transport repeats this line until it is the only thing
/// left to summarize (m14910's whole rolling summary, 2026-09-16).
fn is_codex_transport_fallback(s: &str) -> bool {
    s.trim()
        .to_ascii_lowercase()
        .contains("falling back from websockets")
}

/// Codex wraps its resume hint across rows, so the tail arrives as
/// `then select <session title> (<uuid>)` with nothing else identifying it.
/// The parenthesized session id is what makes that line chrome rather than
/// prose an agent might actually write.
fn contains_parenthesized_uuid(s: &str) -> bool {
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find(')') else { break };
        let candidate = rest[..close].trim();
        if candidate.len() == 36
            && candidate.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
        {
            return true;
        }
    }
    false
}

/// A persistent rate-limit / usage-limit banner that a harness pins to the
/// screen while the agent keeps working below it: Claude's weekly-limit banner
/// ("You've hit your weekly limit · resets Jun 22 at 5am"), codex's usage /
/// session-limit banner. Left in the transcript it dominates the rendered rows
/// and gets parroted back verbatim as the session summary (real incident:
/// every claude worker on a weekly-capped account summarized to the banner
/// instead of its actual work) — it is environment chrome, not session work.
/// Shared by the Claude + Codex chrome filters and the preview-headline picker.
pub fn is_usage_limit_banner(s: &str) -> bool {
    // Strip a leading status glyph ("■ ", "● ", "▪ ") some harnesses prepend.
    let lower = s
        .trim()
        .trim_start_matches(['■', '●', '▪', '•', '⚠'])
        .trim_start()
        .to_ascii_lowercase();
    lower.starts_with("you've hit your weekly limit")
        || lower.starts_with("you've hit your monthly spend limit")
        || lower.starts_with("you've hit your usage limit")
        || lower.starts_with("you've hit your session limit")
        // per-model caps name the model rather than "usage", e.g. "You've
        // reached your Fable 5 limit. Run /usage-credits to continue". The
        // model names change with the lineup, so match the shape.
        || (lower.starts_with("you've reached your") && lower.contains("limit"))
        || lower.contains("chatgpt.com/codex/settings/usage")
        || lower.contains("usage balance exhausted")
        || lower.contains("402 payment required")
        || lower.contains("grok build usage balance exhausted")
        || lower.contains("resource_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("quota balance exhausted")
        // opencode Go reports its cap as "Go usage limit exceeded" (p50795,
        // 2026-09-24) — none of the above arms match that wording.
        || lower.contains("usage limit exceeded")
        || lower.contains("usage limit reached · wrapping up")
        // agy on Gemini reports its cap as "Individual quota reached. Please
        // upgrade your subscription ..." (r32337, 2026-09-16) — none of the
        // above arms match that wording.
        || lower.contains("individual quota reached")
}

/// a provider refusal that means a newly-submitted turn cannot do any model
/// work. Keep this narrower than the transcript chrome filter: reminders and
/// low-capacity warnings must never wedge a live session.
pub fn is_hard_provider_limit(s: &str) -> bool {
    let lower = s
        .trim()
        .trim_start_matches(['■', '●', '▪', '•', '⎿', '⏺', '›', '▸', '⎾', '⏋', '⏌'])
        .trim_start()
        .to_ascii_lowercase();
    if lower.contains("detecting quota") || lower.contains("detecting rate limit") {
        return false;
    }
    lower.starts_with("you've hit your monthly spend limit")
        || lower.starts_with("you've hit your weekly limit")
        || lower.starts_with("you've hit your usage limit")
        || lower.starts_with("you've hit your session limit")
        || lower.starts_with("you've reached your usage limit")
        || lower.starts_with("usage limit reached")
        || lower.starts_with("rate limit exceeded")
        || lower.starts_with("you are being rate limited")
        || lower.contains("usage balance exhausted")
        || lower.contains("402 payment required")
        || lower.contains("grok build usage balance exhausted")
        || lower.contains("resource_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("usage limit exceeded")
        || lower.contains("exceeded your current quota")
        || lower.contains("exceeded your quota")
        // agy/Gemini wording for a hard cap; a turn submitted into this
        // cannot do model work, so it wedges like every other arm here.
        || lower.contains("individual quota reached")
}

fn is_tui_request_size_overlay(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    (lower.starts_with("request too large (max ")
        && lower.contains("double press esc to go back")
        && lower.contains("smaller file"))
        || (lower.starts_with("double press esc to go back") && lower.contains("smaller file"))
}

/// Per-row catcher for codex interactive-overlay chrome whose constituent
/// lines are unambiguous even out of context. The contiguous overlay is
/// removed as a block by `strip_codex_overlay_block`; this handles fragments
/// that land in a slice without the control-hint anchor (e.g. the dialog's
/// title/prompt rendered in one transcript slice and confirmed in the next).
/// Limited to fixed, low-false-positive strings so it never eats prose.
fn is_codex_overlay_dialog(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();

    // Interactive control hint at the bottom of any codex confirm/select overlay.
    if lower.starts_with("press enter ")
        || lower.starts_with("press return ")
        || lower.starts_with("press esc ")
        || lower.starts_with("press escape ")
    {
        return true;
    }

    // Fixed strings of the rate-limit / credit-usage dialog.
    t == "Approaching rate limits"
        || (lower.starts_with("switch to ") && lower.contains("for lower credit usage"))
}

fn is_opencode_box_art(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let box_chars = t
        .chars()
        .filter(|&c| matches!(c, '┃' | '╹' | '▀' | '▣' | '⬖' | '✕'))
        .count();
    let non_space = t.chars().filter(|c| !c.is_whitespace()).count();
    non_space > 0 && box_chars == non_space
}

fn is_opencode_getting_started(s: &str) -> bool {
    let t = s.trim();
    t.contains("Getting started")
        || t.contains("OpenCode includes free models")
        || t.contains("Connect from 75+ providers")
        || t.contains("Connect provider")
        || t == "so you can start immediately."
        || t == "use other models, including"
        || t == "Claude, GPT, Gemini etc"
}

fn is_opencode_footer(s: &str) -> bool {
    let t = s.trim();
    t.contains("ctrl+p commands") || t.contains("• OpenCode ")
}

fn is_opencode_status_line(s: &str) -> bool {
    let t = s.trim();
    t.contains("OpenCode Zen")
        || t.contains("Build ·")
        || t.contains("Thought:")
        || t == "(no notable activity)"
}

/// `Press Ctrl-C again to exit` style hint lines.
fn is_ctrl_c_hint(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("Press Ctrl-C") || t.starts_with("Press Ctrl-D") || t == "Press Enter to send"
}

/// Resume hints that claude prints when it exits via Ctrl-C.
fn is_resume_hint(s: &str) -> bool {
    let t = s.trim();
    t == "Resume this session with:" || t.starts_with("claude --resume ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_capture_filters_control_rows_and_reports_hard_limits() {
        {
            let banner = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h58m25s.";
            assert!(
                is_hard_provider_limit(banner),
                "agy quota must wedge the session so the parent is alerted"
            );
            assert!(
                is_usage_limit_banner(banner),
                "agy quota must strip from summaries like every other cap banner"
            );
            // the arm stays narrow: prose about quotas must never wedge a session.
            assert!(!is_hard_provider_limit(
                "we reached our quota of tests for today"
            ));
            assert!(!is_usage_limit_banner(
                "we reached our quota of tests for today"
            ));
        }

        {
            // The exact dialog that leaked verbatim into a real summary
            // (ab-mq1zf9bl-16636). The whole overlay block must be stripped,
            // including the plain `2. Keep current model` option that has no
            // description column and isn't recognizable row-by-row.
            let rows: Vec<String> = [
            "Refresh token reuse is a hard auth failure.",
            "Approaching rate limits",
            "Switch to gpt-5.4-mini for lower credit usage?",
            "› 1. Switch to gpt-5.4-mini                 Small, fast, and cost-efficient model.",
            "2. Keep current model",
            "3. Keep current model (never show again)  Hide future rate limit reminders.",
            "Press enter to confirm or esc to go back",
        ]
        .into_iter()
        .map(String::from)
        .collect();

            let out = filter_rows(Harness::Codex, &rows);

            assert_eq!(
                out,
                vec!["Refresh token reuse is a hard auth failure.".to_string()],
                "all overlay chrome should be stripped, conversation preserved"
            );
        }

        {
            // Render a synthetic claude screen and assert: chrome lines are gone,
            // conversation lines survive. Lines end with CR+LF like real terminal
            // output so each row starts at column zero.
            let bytes = concat!(
                "╭──────────────────────────────────────╮\r\n",
                "│ Welcome back, demo operator          │\r\n",
                "╰──────────────────────────────────────╯\r\n",
                "✻ Churned for 12s · ctx:96%\r\n",
                "❯\r\n",
                "────────────────────────────────────────\r\n",
                "the demo service foundation is ready\r\n",
                "WS streaming demo payload\r\n",
            );
            let r = crate::terminal_engine::render(bytes.as_bytes(), 200, 50);
            let all = r.all_rows();
            let filtered = filter_rows(Harness::Claude, &all);
            let blob = filtered.join("\n");
            // chrome should be gone
            assert!(!blob.contains("Welcome back, demo operator"));
            assert!(!blob.contains("✻ Churned for"));
            assert!(
                !filtered.iter().any(|r| r.trim() == "❯"),
                "bare prompt arrow should be dropped"
            );
            assert!(
                !filtered.iter().any(|r| {
                    let t = r.trim();
                    t.chars().all(|c| c == '─') && t.chars().count() >= 20
                }),
                "horizontal rules should be dropped"
            );
            assert!(!blob.contains("ctx:96%"), "status footer should be dropped");
            // conversation lines should survive
            assert!(blob.contains("the demo service foundation is ready"));
            assert!(blob.contains("WS streaming demo payload"));
        }
    }
}
