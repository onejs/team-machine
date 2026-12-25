//! the one line a working agent is thinking about. it is live only: a file beside the event log that the daemon forwards while the turn runs, never a log row.

use std::path::{Path, PathBuf};

const LINE_CHARS: usize = 140;

pub(crate) fn file(events_path: &Path) -> PathBuf {
    let name = events_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let session = name.strip_suffix(".events.jsonl").unwrap_or(&name);
    events_path.with_file_name(format!("{session}.thought"))
}

/// the newest finished thought in raw thinking text: codex's latest bold heading, else the latest whole sentence.
pub(crate) fn line(thinking: &str) -> Option<String> {
    let mut start = thinking.len().saturating_sub(4096);
    while !thinking.is_char_boundary(start) {
        start += 1;
    }
    let recent = &thinking[start..];
    let heading = recent.lines().rev().find_map(|line| {
        line.trim()
            .strip_prefix("**")
            .and_then(|line| line.strip_suffix("**"))
    });
    let sentence = || {
        let ends: Vec<usize> = recent
            .char_indices()
            .filter(|(index, char)| {
                *char == '\n'
                    || (matches!(char, '.' | '!' | '?')
                        && recent[index + 1..].starts_with(char::is_whitespace))
            })
            .map(|(index, _)| index + 1)
            .collect();
        let mut from = ends.len();
        while from > 0 {
            from -= 1;
            let begin = if from == 0 { 0 } else { ends[from - 1] };
            let sentence = recent[begin..ends[from]].trim();
            if sentence.chars().any(char::is_alphabetic) {
                return Some(sentence);
            }
        }
        None
    };
    let text = heading.or_else(sentence)?.trim();
    let text = crate::redaction::redact(text).replace(['`', '*'], "");
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= LINE_CHARS {
        return Some(text);
    }
    let cut: String = text.chars().take(LINE_CHARS - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn a_line_is_the_latest_finished_thought() {
        assert_eq!(line(""), None);
        assert_eq!(line("I will create a"), None);
        assert_eq!(
            line("I will read v1.2 first. Then I ed").as_deref(),
            Some("I will read v1.2 first.")
        );
        assert_eq!(line("One.\n\nTwo done.\n\n").as_deref(), Some("Two done."));
        assert_eq!(
            line("**Reading files**\n\nLooking around. Now").as_deref(),
            Some("Reading files")
        );
    }
}
