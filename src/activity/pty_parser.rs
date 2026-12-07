//! The universal PTY activity parser — used for pi and any unknown
//! harness (`plans/r3-api-spike.md`: pi → PTY parser).
//!
//! ## approach
//!
//! pi's TUI redraws aggressively: a single conversation line reappears
//! dozens of times in the raw byte stream as the spinner ticks and the
//! frame repaints. Parsing the raw bytes directly is hopeless. Instead the
//! parser drives the bytes through a persistent terminal emulator (via
//! [`crate::terminal_engine`]) to recover the grid the user actually saw, then
//! [`crate::terminal_engine::dedupe`]s the redrawn rows. What is left is a clean,
//! linear transcript: prompt, assistant prose, tool headers, tool output.
//! each chunk is fed into the live engine; replaying the whole stream on
//! every spinner frame is quadratic and pegs a core on a long rich TUI.
//!
//! ## pi's render grammar (observed across the §9 fixture corpus)
//!
//! - **tool headers** are single lines: `read PATH`, `edit PATH`,
//!   `write PATH`, `ls PATH`, `grep /PATTERN/ in PATH`, `glob ...`, and
//!   `$ <command>` for bash. tool *output* follows on subsequent rows
//!   (file contents, grep hits, `+`/`-` diff rows, `Command exited with
//!   code N`, `Took 0.0s`).
//! - **assistant prose** is any other content row.
//! - **questions**: pi has no structured question UI in this corpus — the
//!   agent prints prose ending in `?`. that row is surfaced as a
//!   `question` with `options: None` (matches the spike: pi's question
//!   structure is not recoverable, only the prompt text).
//! - **chrome** to drop: the four-line startup banner, the
//!   `Update Available` box, horizontal rules, the spinner (`⠇
//!   Working...`), the `cwd` + `↑.. ↓..` status footer, and the
//!   `... (N earlier lines, ctrl+o to expand)` collapse marker.
//!
//! best-effort and lossy by design (§5). the raw transcript is always
//! ground truth.

use crate::terminal_engine as render;

use std::collections::{HashMap, HashSet};

use super::{Activity, ActivitySink, ToolStatus, args_preview as preview};

/// Streaming pi PTY parser. Feeds each chunk into a persistent terminal
/// engine, then classifies only the rows it has not seen before.
pub struct PiPtyParser {
    sink: ActivitySink,
    engine: Option<render::TerminalEngine>,
    /// monotonic scrollback generation already classified; the retained row
    /// count shrinks under eviction, so it cannot identify new rows.
    classified_scrollback: u64,
    /// Deduped rendered rows already classified. pi often uses an
    /// alternate-screen UI, so live tool rows may never enter scrollback;
    /// suppress by content while parsing the rendered screen on every feed.
    seen_rows: HashSet<String>,
    /// Consecutive rendered snapshots containing a row that has not yet
    /// been classified. This debounces pi's typewriter-style partial rows.
    stable_rows: HashMap<String, u8>,
    last_rows: HashSet<String>,
    /// Consecutive feeds a `seen_rows` member has been *absent* from the
    /// rendered grid. After [`SEEN_EVICT_AFTER`] absences it is evicted so
    /// an identical row reappearing later (e.g. the same `$ ls` run twice)
    /// is re-classified instead of silently collapsed (concern A).
    stale_rows: HashMap<String, u8>,
    /// Open tool call awaiting a `done`. `Some((tool, args_preview))`
    /// while a tool's output is still streaming.
    open_tool: Option<(String, String)>,
    /// Coalescing buffer for consecutive assistant-prose rows — emitted as
    /// one `assistant_message` when a non-prose row (tool header, etc.)
    /// breaks the run.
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

    /// Feed a chunk of decoded PTY bytes.
    ///
    /// The full rendered grid is classified on each feed, not just
    /// scrollback. pi keeps most useful rows inside an alternate-screen
    /// surface; if the wrapper is later timeout-terminated, waiting for
    /// [`finish`] would lose the final tool rows.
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

    /// Flush at session exit — classify the now-frozen final screen too,
    /// then close any open tool / prose run.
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
                // only the newest `added` rows are unclassified; eviction may
                // have dropped some of them already.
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

    /// Classify rendered rows that have not already been observed.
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
        // eviction-TTL: a classified row that has been gone from the grid
        // for several feeds is forgotten, so an identical row reappearing
        // later (the same tool run twice) is classified again rather than
        // silently dropped by the content dedup (concern A). A row still on
        // screen never re-emits — eviction only fires after sustained
        // absence.
        self.evict_stale_seen_rows(&current_rows);
        self.stable_rows
            .retain(|key, _| current_rows.contains(key) && !self.seen_rows.contains(key));
        self.last_rows = current_rows;
    }

    /// Forget `seen_rows` entries that have been absent from the grid for
    /// [`SEEN_EVICT_AFTER`] consecutive feeds (concern A).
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

        // A tool header opens a new tool call, ending the current prose run
        // and closing the previous tool. pi's tool *output* is frequently
        // prose-shaped (file content, grep hits, `ls` filenames), so the
        // header itself is the reliable signal — `parse_tool_header` is
        // strict (path-like arguments) so prose never false-matches, and
        // the call is emitted directly rather than waiting on an
        // output-shaped follow-up row.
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

        // While a tool call is open, any row that is not a fresh assistant
        // sentence is its output — skip it. A clear assistant sentence
        // means the agent has moved on to narrate, so it closes the tool
        // and falls through to prose handling.
        if self.open_tool.is_some() {
            if looks_like_assistant_sentence(trimmed) {
                self.close_open_tool();
            } else {
                return;
            }
        }

        // A question line is a hard boundary: pi prints the question,
        // then the user's typed answer, then a fresh assistant turn —
        // all as consecutive prose rows with no tool header between. If
        // the question were merely coalesced into the surrounding block
        // it would be buried mid-text. So flush the prose run, emit the
        // question row on its own (as both a message and a `question`),
        // and start a new run for whatever follows.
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
                    // pi has no structured options in this corpus — the
                    // spike's documented limitation (questions are
                    // extension-UI dialogs, not persisted structurally).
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

    /// Emit the buffered prose run as one coalesced `assistant_message`.
    /// pi wraps a single assistant turn across several grid rows; joining
    /// the run recovers the paragraph.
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

    /// Close the open tool call, emitting its `done` event.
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

/// vt100 geometry for rendering pi's stream. Wide enough not to wrap a
/// real pi TUI (it captures at 120 cols); tall scrollback keeps the whole
/// session.
const PI_COLS: u16 = 200;
const PI_ROWS: u16 = 50;

/// Feeds a classified row may be absent from the grid before it is evicted
/// from `seen_rows` and becomes eligible for re-classification (concern A).
const SEEN_EVICT_AFTER: u8 = 5;

/// W1a row-level `source` for every PTY-parsed pi activity. Confidence
/// is `BestEffort` because we infer boundaries from the rendered grid
/// rather than reading a structured native event.
const PI_SOURCE: &str = "pi_pty";

/// True if a deduped row is pi TUI chrome and carries no activity.
fn is_chrome(line: &str) -> bool {
    // horizontal rules
    if !line.is_empty() && line.chars().all(|c| matches!(c, '─' | '━' | '═' | '-')) {
        return true;
    }
    // the startup banner + update box + spinner + footer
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
    // spinner: a braille glyph then "Working..."
    if line.ends_with("Working...") {
        return true;
    }
    // collapse marker for elided tool output
    if line.starts_with("... (") && line.contains("ctrl+o to expand") {
        return true;
    }
    // the status footer: "↑.. ↓.. ..." token-count line, and the bare
    // cwd line that precedes it (an absolute path on its own).
    if line.starts_with('↑') || line.starts_with('↓') {
        return true;
    }
    if line.contains("(deepseek)") || line.contains("thinking off") || line.contains("thinking on")
    {
        return true;
    }
    false
}

/// Parse a pi tool-header row → `(tool_name, args_preview)`.
///
/// pi's headers, observed in the corpus:
/// - `read PATH`        → `("read", PATH)`
/// - `edit PATH`        → `("edit", PATH)`
/// - `write PATH`       → `("write", PATH)`
/// - `ls PATH`          → `("ls", PATH)`
/// - `glob ...`         → `("glob", ...)`
/// - `grep /PAT/ in PATH` → `("grep", "/PAT/ in PATH")`
/// - `$ <command>`      → `("bash", <command>)`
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
    // pi renders a partial header as `read ...` mid-redraw — the bare
    // ellipsis is never a real argument; reject it so a half-painted
    // header is not classified with garbage args.
    if rest.is_empty() || rest == "..." {
        return None;
    }
    match verb {
        // `grep /PAT/ in PATH` — require the slash-delimited pattern form
        // (and reject the `//comment`-shaped false positive). The " in "
        // separator carries the path, so the whitespace check below does
        // not apply.
        "grep" => {
            if rest.starts_with("//") || !rest.starts_with('/') {
                return None;
            }
            Some(("grep".to_string(), preview(rest)))
        }
        // file / listing tools take a single path-like argument. Real pi
        // headers render the path as one whitespace-free token; narration
        // that happens to start with the verb ("read the file now.") has
        // spaces and is rejected. This is what lets the header alone be
        // trusted as a tool-call signal even when the output is
        // prose-shaped.
        "read" | "edit" | "write" | "ls" | "glob" => {
            if rest.split_whitespace().count() != 1 {
                return None;
            }
            Some((verb.to_string(), preview(rest)))
        }
        _ => None,
    }
}

/// Heuristic: does this row read like a sentence the assistant wrote?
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

/// True if a line reads as the harness asking the user something.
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

/// Collapse internal whitespace runs to single spaces and trim.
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
            // a relative single-token path is a real header.
            assert_eq!(
                parse_tool_header("read README.md"),
                Some(("read".to_string(), "README.md".to_string()))
            );
            // prose that happens to start with a tool verb is NOT a header —
            // its argument has internal whitespace. This is the guard that
            // lets a bare header be trusted directly.
            assert_eq!(parse_tool_header("read the file now."), None);
            assert_eq!(parse_tool_header("edit the function to add a check"), None);
            assert_eq!(parse_tool_header("grep through the code"), None);
            // not a tool header
            assert_eq!(
                parse_tool_header("The user wants me to read the file."),
                None
            );
            assert_eq!(parse_tool_header("read"), None);
        }

        // Regression: pi tool output is frequently prose-shaped (file content,
        // grep hits, `ls` filenames). The header alone must produce the tool
        // call — a `read` whose first output line starts with `#` was dropped
        // before the strict-header rewrite.
        {
            let activities = collect_parser_events(|parser| {
                feed_stable(parser, &["read /tmp/repo/README.md"]);
                feed_stable(parser, &["# fixture scratch"]);
                feed_stable(parser, &["This repo is used for fixture capture."]);
                // a clear assistant sentence closes the tool.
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

        // Regression: after scrollback eviction the retained row count grows
        // slower than the rows committed, so a tool row buried in one chunk was
        // skipped. New rows are identified by the monotonic generation.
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

    /// Feed a row to the parser the way `feed` does — three stable
    /// snapshots before it crosses the debounce threshold.
    fn feed_stable(parser: &mut PiPtyParser, rows: &[&str]) {
        let owned: Vec<String> = rows.iter().map(|s| s.to_string()).collect();
        for _ in 0..3 {
            parser.classify_new_rows(&owned, false);
        }
    }
}
