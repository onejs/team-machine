//! universal PTY activity parser for pi and unknown harnesses.
//! best-effort and lossy; the raw transcript remains ground truth.

use crate::terminal_engine as render;

use std::collections::{HashMap, HashSet};

use super::{Activity, ActivitySink, ToolStatus, args_preview as preview};

pub struct PiPtyParser {
    sink: ActivitySink,
    engine: Option<render::TerminalEngine>,
    /// monotonic scrollback generation; row count shrinks on eviction.
    classified_scrollback: u64,
    /// deduped rendered rows; pi uses alternate-screen so rows may skip scrollback.
    seen_rows: HashSet<String>,
    /// consecutive snapshot count per row to debounce partial typewriter redraws.
    stable_rows: HashMap<String, u8>,
    last_rows: HashSet<String>,
    /// consecutive absent feeds before a row is evicted from `seen_rows`.
    stale_rows: HashMap<String, u8>,
    open_tool: Option<(String, String)>,
    prose: Vec<String>,
}

impl PiPtyParser {
    pub fn new(sink: ActivitySink) -> Self {
        PiPtyParser {
            sink,
            engine: None,
            classified_scrollback: 0,
            seen_rows: HashSet::new(),
            stable_rows: HashMap::new(),
            last_rows: HashSet::new(),
            stale_rows: HashMap::new(),
            open_tool: None,
            prose: Vec::new(),
        }
    }

    /// classifies full screen per chunk because pi keeps most rows in alternate-screen
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(engine) = self.ensure_engine() {
            engine.feed(bytes);
        }
        let (scrollback, screen) = self.snapshot_rows_incremental();
        self.classify_scrollback_rows(&scrollback);
        self.classify_new_rows(&screen, false);
    }

    pub fn finish(&mut self) {
        let (scrollback, screen) = self.snapshot_rows_incremental();
        self.classify_scrollback_rows(&scrollback);
        self.classify_new_rows(&screen, true);
        self.flush_prose();
        self.close_open_tool();
    }

    fn ensure_engine(&mut self) -> Option<&mut render::TerminalEngine> {
        if self.engine.is_none() {
            self.engine = render::TerminalEngine::new(
                PI_ROWS,
                PI_COLS,
                render::OFFLINE_RENDER_SCROLLBACK_BYTES,
            )
            .ok();
        }
        self.engine.as_mut()
    }

    fn snapshot_rows_incremental(&mut self) -> (Vec<String>, Vec<String>) {
        let classified = self.classified_scrollback;
        let Some(engine) = self.ensure_engine() else {
            return (Vec::new(), Vec::new());
        };
        let state = engine.scrollback_state().ok();
        let current_generation = state.map(|s| s.generation).unwrap_or(classified);
        let scrollback = match state {
            Some(state) if state.generation > classified => {
                // eviction may have dropped older newly-added rows
                let added = usize::try_from(state.generation - classified).unwrap_or(usize::MAX);
                let start = state.rows.saturating_sub(added);
                render::dedupe(&engine.scrollback_text_rows_since(start).unwrap_or_default())
            }
            _ => Vec::new(),
        };
        let screen = engine
            .screen_text_rows()
            .map(|rows| render::dedupe(&rows))
            .unwrap_or_default();
        self.classified_scrollback = current_generation;
        (scrollback, screen)
    }

    fn classify_scrollback_rows(&mut self, rows: &[String]) {
        for row in rows {
            let key = row.trim().to_string();
            if key.is_empty() || is_chrome(&key) {
                continue;
            }
            if self.seen_rows.insert(key) {
                self.classify_row(row);
            }
        }
    }

    fn classify_new_rows(&mut self, rows: &[String], force: bool) {
        let mut current_rows = HashSet::new();
        for row in rows {
            let key = row.trim().to_string();
            if key.is_empty() || is_chrome(&key) {
                continue;
            }
            current_rows.insert(key.clone());
            if self.seen_rows.contains(&key) {
                continue;
            }
            let stable_count = if self.last_rows.contains(&key) {
                self.stable_rows
                    .get(&key)
                    .copied()
                    .unwrap_or(1)
                    .saturating_add(1)
            } else {
                1
            };
            self.stable_rows.insert(key.clone(), stable_count);
            if force || stable_count >= 3 {
                self.seen_rows.insert(key);
                self.classify_row(row);
            }
        }
        self.evict_stale_seen_rows(&current_rows);
        self.stable_rows
            .retain(|key, _| current_rows.contains(key) && !self.seen_rows.contains(key));
        self.last_rows = current_rows;
    }

    /// evicts rows absent for `SEEN_EVICT_AFTER` feeds so repeated commands re-emit
    fn evict_stale_seen_rows(&mut self, current_rows: &HashSet<String>) {
        let mut to_evict = Vec::new();
        for key in &self.seen_rows {
            if current_rows.contains(key) {
                self.stale_rows.remove(key);
            } else {
                let n = self.stale_rows.entry(key.clone()).or_insert(0);
                *n = n.saturating_add(1);
                if *n >= SEEN_EVICT_AFTER {
                    to_evict.push(key.clone());
                }
            }
        }
        for key in to_evict {
            self.seen_rows.remove(&key);
            self.stale_rows.remove(&key);
        }
    }

    fn classify_row(&mut self, raw_row: &str) {
        let row = raw_row.trim_end();
        let trimmed = row.trim();

        if trimmed.is_empty() || is_chrome(trimmed) {
            return;
        }

        // pi tool output is often prose-shaped, so emit immediately on strict headers
        if let Some((tool, args)) = parse_tool_header(trimmed) {
            self.flush_prose();
            self.close_open_tool();
            self.sink.emit_with(
                Activity::ToolCall {
                    call_id: None,
                    tool: tool.clone(),
                    args_preview: args.clone(),
                    status: ToolStatus::Running,
                    result: None,
                },
                PI_SOURCE,
                crate::events::Confidence::BestEffort,
                None,
            );
            self.open_tool = Some((tool, args));
            return;
        }

        // skip tool output rows until an assistant sentence closes the tool
        if self.open_tool.is_some() {
            if looks_like_assistant_sentence(trimmed) {
                self.close_open_tool();
            } else {
                return;
            }
        }

        // flush prose around questions so prompts are not buried mid-paragraph
        if is_question_line(trimmed) {
            self.flush_prose();
            self.sink.emit_with(
                Activity::AssistantMessage {
                    text: collapse_ws(trimmed),
                    model: None,
                    effort: None,
                },
                PI_SOURCE,
                crate::events::Confidence::BestEffort,
                None,
            );
            self.sink.emit_with(
                Activity::Question {
                    approval: false,
                    prompt: collapse_ws(trimmed),
                    options: None,
                },
                PI_SOURCE,
                crate::events::Confidence::BestEffort,
                None,
            );
            return;
        }

        self.prose.push(trimmed.to_string());
        if self.prose.len() >= 50 {
            self.flush_prose();
        }
    }

    fn flush_prose(&mut self) {
        if self.prose.is_empty() {
            return;
        }
        let block: Vec<String> = std::mem::take(&mut self.prose);
        let text = collapse_ws(&block.join(" "));
        if text.is_empty() {
            return;
        }
        self.sink.emit_with(
            Activity::AssistantMessage {
                text,
                model: None,
                effort: None,
            },
            PI_SOURCE,
            crate::events::Confidence::BestEffort,
            None,
        );
    }

    fn close_open_tool(&mut self) {
        if let Some((tool, args)) = self.open_tool.take() {
            self.sink.emit_with(
                Activity::ToolCall {
                    call_id: None,
                    tool,
                    args_preview: args,
                    status: ToolStatus::Done,
                    result: None,
                },
                PI_SOURCE,
                crate::events::Confidence::BestEffort,
                None,
            );
        }
    }
}

/// wider than pi's 120-col capture to avoid re-wrapping
const PI_COLS: u16 = 200;
const PI_ROWS: u16 = 50;

const SEEN_EVICT_AFTER: u8 = 5;

const PI_SOURCE: &str = "pi_pty";

fn is_chrome(line: &str) -> bool {
    if !line.is_empty() && line.chars().all(|c| matches!(c, '─' | '━' | '═' | '-')) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "pi v",
        "escape interrupt",
        "Press ctrl+o",
        "Pi can explain its own features",
        "Update Available",
        "New version ",
        "Changelog: ",
    ];
    if PREFIXES.iter().any(|p| line.starts_with(p)) {
        return true;
    }
    if line.ends_with("Working...") {
        return true;
    }
    if line.starts_with("... (") && line.contains("ctrl+o to expand") {
        return true;
    }
    if line.starts_with('↑') || line.starts_with('↓') {
        return true;
    }
    if line.contains("(deepseek)") || line.contains("thinking off") || line.contains("thinking on")
    {
        return true;
    }
    false
}

fn parse_tool_header(line: &str) -> Option<(String, String)> {
    if let Some(cmd) = line.strip_prefix("$ ") {
        let cmd = cmd.trim();
        if cmd.is_empty()
            || cmd == "..."
            || cmd.ends_with('|')
            || cmd.ends_with("&&")
            || cmd.ends_with("||")
            || cmd.ends_with('\\')
        {
            return None;
        }
        return Some(("bash".to_string(), preview(cmd)));
    }
    let (verb, rest) = line.split_once(' ')?;
    let rest = rest.trim();
    // reject partial `read ...` headers mid-redraw
    if rest.is_empty() || rest == "..." {
        return None;
    }
    match verb {
        // reject `//comment` false positives while allowing `grep /pat/ in path`
        "grep" => {
            if rest.starts_with("//") || !rest.starts_with('/') {
                return None;
            }
            Some(("grep".to_string(), preview(rest)))
        }
        // require a single whitespace-free path token so verb-led prose does not match
        "read" | "edit" | "write" | "ls" | "glob" => {
            if rest.split_whitespace().count() != 1 {
                return None;
            }
            Some((verb.to_string(), preview(rest)))
        }
        _ => None,
    }
}

fn looks_like_assistant_sentence(line: &str) -> bool {
    let words = line.split_whitespace().count();
    if words < 4 {
        return false;
    }
    let first = line.chars().next().unwrap_or(' ');
    let starts_ok = first.is_ascii_uppercase() || first == 'I';
    let ends_ok =
        line.ends_with('.') || line.ends_with('?') || line.ends_with('!') || line.ends_with(':');
    starts_ok && ends_ok
}

fn is_question_line(line: &str) -> bool {
    let t = line.trim_end_matches([' ', ':']);
    if t.ends_with('?') {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    const STARTERS: &[&str] = &[
        "do you ",
        "would you ",
        "should i ",
        "should we ",
        "shall i ",
        "shall we ",
        "which ",
        "please choose",
        "please confirm",
        "can i ",
        "can you ",
    ];
    if lower.starts_with("please choose") {
        return t.contains('?') || lower.contains(" or ");
    }
    STARTERS.iter().any(|s| lower.starts_with(s))
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_tool_headers_parse_even_when_read_output_contains_prose() {
        {
            assert_eq!(
                parse_tool_header("read /tmp/app.js"),
                Some(("read".to_string(), "/tmp/app.js".to_string()))
            );
            assert_eq!(
                parse_tool_header("edit /tmp/app.js"),
                Some(("edit".to_string(), "/tmp/app.js".to_string()))
            );
            assert_eq!(
                parse_tool_header("grep /alpha/ in /tmp/repo"),
                Some(("grep".to_string(), "/alpha/ in /tmp/repo".to_string()))
            );
            assert_eq!(
                parse_tool_header("$ cd /tmp && node test.js"),
                Some(("bash".to_string(), "cd /tmp && node test.js".to_string()))
            );
            assert_eq!(parse_tool_header("$ find . -type f |"), None);
            assert_eq!(parse_tool_header("$ ..."), None);
            assert_eq!(
                parse_tool_header("read README.md"),
                Some(("read".to_string(), "README.md".to_string()))
            );
            assert_eq!(parse_tool_header("read the file now."), None);
            assert_eq!(parse_tool_header("edit the function to add a check"), None);
            assert_eq!(parse_tool_header("grep through the code"), None);
            assert_eq!(
                parse_tool_header("The user wants me to read the file."),
                None
            );
            assert_eq!(parse_tool_header("read"), None);
        }

        {
            let activities = collect_parser_events(|parser| {
                feed_stable(parser, &["read /tmp/repo/README.md"]);
                feed_stable(parser, &["# fixture scratch"]);
                feed_stable(parser, &["This repo is used for fixture capture."]);
                feed_stable(parser, &["The README describes a fixture repo. DONE."]);
                parser.finish();
            });

            let tool_calls: Vec<_> = activities
                .iter()
                .filter_map(|a| match a {
                    Activity::ToolCall {
                        tool,
                        args_preview,
                        status,
                        ..
                    } => Some((tool.as_str(), args_preview.as_str(), *status)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                tool_calls,
                vec![
                    ("read", "/tmp/repo/README.md", ToolStatus::Running),
                    ("read", "/tmp/repo/README.md", ToolStatus::Done),
                ],
                "a read with markdown/prose output must still emit running+done"
            );
        }

        {
            let activities = collect_parser_events(|parser| {
                let warm: String = (0..40_000)
                    .map(|i| format!("warm line {i} {}\r\n", "x".repeat(i % 37)))
                    .collect();
                parser.feed(warm.as_bytes());
                let mut chunk = String::from("read /proof/evicted-cursor.rs\r\n");
                for i in 0..3_000 {
                    chunk.push_str(&format!("burst row {i} {}\r\n", "y".repeat(i % 41)));
                }
                parser.feed(chunk.as_bytes());
                parser.finish();
            });
            let running = activities
                .iter()
                .filter(|a| {
                    matches!(a, Activity::ToolCall { tool, args_preview, status, .. }
                    if tool == "read"
                        && args_preview == "/proof/evicted-cursor.rs"
                        && *status == ToolStatus::Running)
                })
                .count();
            assert_eq!(running, 1, "buried read must emit exactly once");
        }
    }

    fn collect_parser_events(body: impl FnOnce(&mut PiPtyParser)) -> Vec<Activity> {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("events.jsonl");
        let log = crate::events::EventLog::create(path.clone()).expect("event log");
        let mut parser = PiPtyParser::new(ActivitySink::new(log));
        body(&mut parser);
        crate::events::read_all(&path)
            .expect("events")
            .into_iter()
            .filter_map(|event| match event {
                crate::events::Event::Activity { activity, .. } => Some(activity),
                _ => None,
            })
            .collect()
    }

    /// feed a row across three stable snapshots to cross the debounce threshold
    fn feed_stable(parser: &mut PiPtyParser, rows: &[&str]) {
        let owned: Vec<String> = rows.iter().map(|s| s.to_string()).collect();
        for _ in 0..3 {
            parser.classify_new_rows(&owned, false);
        }
    }
}
