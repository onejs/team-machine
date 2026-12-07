//! Non-urgent notes to live agents when a context deploy changes a managed
//! file. Off unless policy `[context_notice]` enables it. The note rides the
//! recipient's next-wake mail: it never becomes due on the clock, so an idle
//! agent is not woken for it; the next human turn or incoming message carries
//! it (see `mailbox::claim_ride_along`).

use std::collections::{BTreeMap, HashSet};

use anyhow::Result;

use crate::mailbox;

const DEFAULT_MAX_DIFF_LINES: usize = 10;
// the line-level diff is quadratic; a larger changed region reads as a rewrite.
const MAX_DIFF_CELLS: usize = 4_000_000;
// every live agent reads the note; past this the rest only names the file.
const MAX_NOTICE_BYTES: usize = 1024;
const DEFAULT_CONTEXT_WORDS: usize = 1;

pub(crate) struct ContextChange {
    pub path: String,
    pub target_harness: String,
    /// local projections serve every conversation harness: the global
    /// contract is projected to each native path even when that harness has
    /// no configured target.
    pub broadcast: bool,
    pub kind: String,
    pub item: String,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

/// live spellings of target harness names. `gemini-global` keeps the legacy
/// spelling while its sessions run as agy and read the same home.
fn normalize_harness(harness: &str) -> &str {
    match harness {
        "gemini" => "agy",
        other => other,
    }
}

/// changes that reach one harness: its targeted changes first, then
/// projections when it runs conversations, deduplicated by content so several
/// account targets of one harness report once.
fn select_for_harness<'a>(
    changes: &[&'a ContextChange],
    harness: crate::harness::Harness,
) -> Vec<&'a ContextChange> {
    let targeted =
        |change: &ContextChange| normalize_harness(&change.target_harness) == harness.as_str();
    // targeted changes first, so the note names a configured target path
    // rather than an account projection carrying the same bytes.
    let ordered = changes
        .iter()
        .copied()
        .filter(|change| targeted(change))
        .chain(changes.iter().copied().filter(|change| {
            !targeted(change) && change.broadcast && harness.has_conversation_turns()
        }));
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for change in ordered {
        let key = (
            change.kind.as_str(),
            change.item.as_str(),
            change.before.as_ref(),
            change.after.as_ref(),
        );
        if seen.insert(key) {
            selected.push(change);
        }
    }
    selected
}

/// changed lines of `before` to `after`, or `None` when the change is too
/// large to quote. a replaced line shows only its changed words with minimal
/// context (`~ … a [-b-] {+c+} d …`); added or removed lines appear once.
pub(crate) fn changed_lines(before: &str, after: &str, max_lines: usize) -> Option<Vec<String>> {
    changed_lines_with_context(before, after, max_lines, DEFAULT_CONTEXT_WORDS)
}

fn changed_lines_with_context(
    before: &str,
    after: &str,
    max_lines: usize,
    context_words: usize,
) -> Option<Vec<String>> {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[prefix..old.len() - suffix];
    let new = &new[prefix..new.len() - suffix];
    if old.len() + new.len() > max_lines.saturating_mul(2) || old.len() * new.len() > MAX_DIFF_CELLS
    {
        return None;
    }
    // longest common subsequence of the differing middle.
    let mut lcs = vec![vec![0u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut rows = Vec::new();
    let (mut removed, mut added): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    loop {
        let same = i < old.len() && j < new.len() && old[i] == new[j];
        if same || (i == old.len() && j == new.len()) {
            let pairs = removed.len().min(added.len());
            for (old, new) in removed.iter().zip(&added) {
                rows.extend(word_change(old, new, context_words));
            }
            rows.extend(removed[pairs..].iter().map(|line| format!("-{line}")));
            rows.extend(added[pairs..].iter().map(|line| format!("+{line}")));
            removed.clear();
            added.clear();
            if !same {
                break;
            }
            i += 1;
            j += 1;
        } else if j == new.len() || (i < old.len() && lcs[i + 1][j] >= lcs[i][j + 1]) {
            removed.push(old[i]);
            i += 1;
        } else {
            added.push(new[j]);
            j += 1;
        }
    }
    (rows.len() <= max_lines).then_some(rows)
}

/// the changed words of one replaced line, or `None` when only spacing moved.
fn word_change(old: &str, new: &str, context_words: usize) -> Option<String> {
    let a: Vec<&str> = old.split_whitespace().collect();
    let b: Vec<&str> = new.split_whitespace().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (cut, put) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    if cut.is_empty() && put.is_empty() {
        return None;
    }
    let lead = prefix.saturating_sub(context_words);
    let tail = (a.len() - suffix + context_words).min(a.len());
    let mut parts = vec!["~"];
    if lead > 0 {
        parts.push("…");
    }
    parts.extend(&a[lead..prefix]);
    let cut = (!cut.is_empty()).then(|| format!("[-{}-]", cut.join(" ")));
    let put = (!put.is_empty()).then(|| format!("{{+{}+}}", put.join(" ")));
    parts.extend(cut.as_deref());
    parts.extend(put.as_deref());
    parts.extend(&a[a.len() - suffix..tail]);
    if tail < a.len() {
        parts.push("…");
    }
    Some(parts.join(" "))
}

fn describe(
    change: &ContextChange,
    remaining: &mut usize,
    max_lines: usize,
    context_words: usize,
) -> String {
    let label = change.path.as_str();
    match (&change.before, &change.after) {
        (_, None) => format!("{label} was removed."),
        (None, Some(_)) => format!("{label} was added. Check it if relevant."),
        (Some(before), Some(after)) => {
            let rows = changed_lines_with_context(
                &String::from_utf8_lossy(before),
                &String::from_utf8_lossy(after),
                max_lines.min(*remaining),
                context_words,
            );
            match rows {
                Some(rows) if rows.is_empty() => format!("{label} changed (whitespace only)."),
                Some(rows) => {
                    *remaining -= rows.len();
                    format!("{label} changed:\n{}", rows.join("\n"))
                }
                None => format!("{label} changed (>{max_lines} lines). Check it if relevant."),
            }
        }
    }
}

/// queue one note per live local session whose harness the change targets.
/// returns how many sessions were queued.
pub(crate) fn notify(
    commit: &str,
    summary: Option<&str>,
    changes: &[ContextChange],
) -> Result<usize> {
    if crate::global_context::is_paused() {
        return Ok(0);
    }
    let policy = crate::policy::load_context_notice_policy()?;
    if !policy.enabled || policy.paused {
        return Ok(0);
    }
    let max_lines = policy.max_diff_lines.unwrap_or(DEFAULT_MAX_DIFF_LINES);
    let context_words = policy.context_words.unwrap_or(DEFAULT_CONTEXT_WORDS);
    let summary = summary.map(str::trim).filter(|text| !text.is_empty());
    let changes: Vec<&ContextChange> = changes
        .iter()
        .filter(|change| policy.kinds.is_empty() || policy.kinds.contains(&change.kind))
        .collect();
    if changes.is_empty() {
        return Ok(0);
    }
    let records = crate::session::list_records_where(
        crate::session::ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: false,
        },
        |record| {
            record.state != crate::state::State::Exited
                && !crate::agent_holder::is_helper(&record.id)
        },
    )?;
    let mut bodies = BTreeMap::<&'static str, String>::new();
    let mut queued = 0;
    for record in records {
        if !crate::session::is_record_live(&record) {
            continue;
        }
        let harness = record.harness.as_str();
        if !bodies.contains_key(harness) {
            let mut remaining = max_lines;
            let mut used = 0;
            let blocks: Vec<String> = select_for_harness(&changes, record.harness)
                .into_iter()
                .map(|change| {
                    let block = describe(change, &mut remaining, max_lines, context_words);
                    let block = if used + block.len() > MAX_NOTICE_BYTES {
                        format!("{} changed. Check it if relevant.", change.path)
                    } else {
                        block
                    };
                    used += block.len();
                    block
                })
                .collect();
            let short = &commit[..commit.len().min(12)];
            let header = match summary {
                Some(summary) => format!("Context updated ({short}): {summary}"),
                None => format!("Context updated ({short}):"),
            };
            bodies.insert(
                harness,
                if blocks.is_empty() {
                    String::new()
                } else {
                    format!("{header}\n\n{}", blocks.join("\n\n"))
                },
            );
        }
        let body = &bodies[harness];
        if body.is_empty() {
            continue;
        }
        mailbox::deliver_with_sender_slug(
            &record.scope,
            "team-machine",
            &record.id,
            body,
            Some(&format!("context-notice:{commit}")),
            Some(mailbox::NEXT_WAKE),
            None,
        )?;
        queued += 1;
    }
    Ok(queued)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_diffs_fall_back_to_pointer_and_word_diffs_trim_context() {
        let rows = changed_lines(
            "alpha beta gamma delta epsilon zeta",
            "alpha beta gamma CHANGED epsilon zeta",
            DEFAULT_MAX_DIFF_LINES,
        )
        .expect("small edit fits");
        assert_eq!(rows, vec!["~ … gamma [-delta-] {+CHANGED+} epsilon …"]);

        let before = (0..12)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let after = (0..12)
            .map(|i| format!("updated {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let change = ContextChange {
            path: "/home/.codex/AGENTS.md".into(),
            target_harness: "codex".into(),
            broadcast: true,
            kind: "prompts".into(),
            item: "global".into(),
            before: Some(before.into_bytes()),
            after: Some(after.into_bytes()),
        };
        let mut remaining = DEFAULT_MAX_DIFF_LINES;
        let desc = describe(
            &change,
            &mut remaining,
            DEFAULT_MAX_DIFF_LINES,
            DEFAULT_CONTEXT_WORDS,
        );
        assert_eq!(
            desc,
            "/home/.codex/AGENTS.md changed (>10 lines). Check it if relevant."
        );
    }
}
