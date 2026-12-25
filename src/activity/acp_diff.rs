use serde_json::Value;

use super::{Activity, FileChangeKind};

const CONTEXT_LINES: usize = 3;

/// an acp `diff` content block carries the text before and after the edit, never a patch.
pub(crate) fn acp_file_change(
    block: &Value,
    tool_call_id: Option<String>,
    session_id: Option<String>,
) -> Option<Activity> {
    if block["type"] != "diff" {
        return None;
    }
    let path = block["path"].as_str()?.to_string();
    let before = block["oldText"].as_str();
    let after = block["newText"].as_str().unwrap_or_default();
    let (diff, additions, deletions) = one_hunk(before.unwrap_or_default(), after);
    Some(Activity::FileChange {
        path,
        change: if before.is_some() {
            FileChangeKind::Modified
        } else {
            FileChangeKind::Added
        },
        diff: Some(diff),
        additions: Some(additions as u64),
        deletions: Some(deletions as u64),
        tool_call_id,
        session_id,
    })
}

/// everything between the first and last changed line, as a single unified hunk.
fn one_hunk(before: &str, after: &str) -> (String, usize, usize) {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[same..]
        .iter()
        .rev()
        .zip(new[same..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = same.saturating_sub(CONTEXT_LINES);
    let removed = &old[same..old.len() - tail];
    let added = &new[same..new.len() - tail];
    let after_change = &old[old.len() - tail..][..tail.min(CONTEXT_LINES)];
    let context = same - start + after_change.len();
    let first_line = |count: usize| if count == 0 { 0 } else { start + 1 };
    let (old_count, new_count) = (context + removed.len(), context + added.len());
    let mut diff = format!(
        "@@ -{},{old_count} +{},{new_count} @@",
        first_line(old_count),
        first_line(new_count)
    );
    for (mark, lines) in [
        (' ', &old[start..same]),
        ('-', removed),
        ('+', added),
        (' ', after_change),
    ] {
        for line in lines {
            diff.push('\n');
            diff.push(mark);
            diff.push_str(line);
        }
    }
    (diff, added.len(), removed.len())
}
