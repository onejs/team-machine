//! Grok Build TUI activity transport.
//!
//! Configured `tm run grok` sessions speak ACP live. Interactive wrapper
//! launches keep the TUI and have no ACP client, so this transport tails
//! Grok's on-disk `updates.jsonl` and feeds the same activity sink.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value as Json;

use super::ActivitySink;
use super::grok_native::{GrokNativeState, process_row};

use super::native_log_claim;
use super::session_log_tail::{
    LogDecoder, SessionLogStart, TailThread, harness_home, spawn_discovered_tail,
};

const CLAIM_DIRECTORY: &str = "grok-session-log-claims";

pub struct GrokSessionLogTransport(TailThread);

impl GrokSessionLogTransport {
    pub fn start(
        session_id: &str,
        cwd: &Path,
        provider_env: &std::collections::BTreeMap<String, String>,
        command: &[std::ffi::OsString],
        sink: ActivitySink,
    ) -> Result<Self> {
        let grok_home = grok_home(provider_env);
        let sessions_dir = grok_home.join("sessions");
        let existing_dirs = collect_session_dirs(&sessions_dir);
        spawn_discovered_tail(
            "grok",
            CLAIM_DIRECTORY,
            SessionLogStart {
                session_id: session_id.to_string(),
                sessions_dir,
                cwd: cwd.to_path_buf(),
                resume_native_id: grok_resume_id(command),
                existing_dirs,
            },
            GrokNativeState::new(session_id),
            select_updates_path,
            sink,
        )
        .map(Self)
    }

    pub fn shutdown(self) {
        self.0.shutdown();
    }
}

impl LogDecoder for GrokNativeState {
    fn native_session_id(&self) -> Option<&str> {
        GrokNativeState::native_session_id(self)
    }

    fn decode_line(&mut self, session_id: &str, line: &str, sink: &ActivitySink) {
        let Ok(value) = serde_json::from_str::<Json>(line.trim_end()) else {
            return;
        };
        if let Some(message) = crate::activity::grok_native::quota_refusal_message(&value)
            && let Err(error) =
                crate::session::record_quota_refusal_for_session(session_id, message, true)
        {
            crate::note!("grok quota refusal not recorded: {error:#}");
        }
        for emit in process_row(self, &value) {
            emit.send_to(sink);
        }
    }

    fn close_open_turn(&mut self, sink: &ActivitySink) {
        if let Some(emit) = GrokNativeState::close_open_turn(self) {
            emit.send_to(sink);
        }
    }
}

fn select_updates_path(
    session_id: &str,
    sessions_dir: &Path,
    cwd: &Path,
    resume_native_id: Option<&str>,
    existing_dirs: &mut HashSet<PathBuf>,
) -> Option<PathBuf> {
    if let Some(native_id) = resume_native_id {
        let path = grok_updates_path(sessions_dir, cwd, native_id);
        if path.is_file() && native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id) {
            return Some(path);
        }
        if let Some(path) = find_updates_by_native_id(sessions_dir, native_id)
            && native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id)
        {
            return Some(path);
        }
        return None;
    }

    let discovered = collect_session_dirs(sessions_dir);
    let mut newcomers: Vec<PathBuf> = discovered.difference(existing_dirs).cloned().collect();
    existing_dirs.clone_from(&discovered);
    newcomers.retain(|dir| session_dir_matches_cwd(dir, cwd));
    newcomers.sort_by_key(|dir| {
        std::fs::metadata(dir)
            .and_then(|meta| meta.created().or_else(|_| meta.modified()))
            .ok()
    });
    for dir in newcomers.into_iter().rev() {
        let path = dir.join("updates.jsonl");
        if (path.is_file() || dir.is_dir())
            && native_log_claim::claim(CLAIM_DIRECTORY, &path, session_id)
        {
            return Some(path);
        }
    }
    let _ = discovered;
    None
}

fn grok_updates_path(sessions_dir: &Path, cwd: &Path, native_id: &str) -> PathBuf {
    sessions_dir
        .join(encode_session_group(cwd))
        .join(native_id)
        .join("updates.jsonl")
}

fn find_updates_by_native_id(sessions_dir: &Path, native_id: &str) -> Option<PathBuf> {
    let Ok(groups) = std::fs::read_dir(sessions_dir) else {
        return None;
    };
    for group in groups.flatten() {
        let path = group.path().join(native_id).join("updates.jsonl");
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn session_dir_matches_cwd(dir: &Path, cwd: &Path) -> bool {
    let summary = dir.join("summary.json");
    if let Ok(bytes) = std::fs::read(&summary)
        && let Ok(value) = serde_json::from_slice::<Json>(&bytes)
        && let Some(recorded) = value.pointer("/info/cwd").and_then(Json::as_str)
    {
        return Path::new(recorded) == cwd;
    }
    dir.parent()
        .and_then(|group| group.file_name())
        .is_some_and(|name| name == encode_session_group(cwd).as_str())
        || dir.join(".cwd").is_file()
            && std::fs::read_to_string(dir.join(".cwd"))
                .ok()
                .is_some_and(|recorded| Path::new(recorded.trim()) == cwd)
}

fn collect_session_dirs(sessions_dir: &Path) -> HashSet<PathBuf> {
    let mut out = HashSet::new();
    let Ok(groups) = std::fs::read_dir(sessions_dir) else {
        return out;
    };
    for group in groups.flatten() {
        let group_path = group.path();
        if !group_path.is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(&group_path) else {
            continue;
        };
        for session in sessions.flatten() {
            let path = session.path();
            if path.is_dir() {
                out.insert(path);
            }
        }
    }
    out
}

fn grok_home(provider_env: &std::collections::BTreeMap<String, String>) -> PathBuf {
    harness_home(provider_env, ["GROK_HOME", "TM_GROK_HOME"], ".grok")
}

pub(crate) fn grok_resume_id(command: &[std::ffi::OsString]) -> Option<String> {
    let mut args = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .skip_while(|arg| {
            Path::new(arg).file_name().and_then(|name| name.to_str()) == Some("grok")
                || arg.ends_with("/grok")
        });
    while let Some(arg) = args.next() {
        if arg == "--resume" || arg == "-r" {
            return args
                .next()
                .filter(|id| !id.is_empty() && !id.starts_with('-'));
        }
        if let Some(id) = arg.strip_prefix("--resume=") {
            return (!id.is_empty()).then(|| id.to_string());
        }
    }
    None
}

pub(crate) fn command_supports_grok_session_log(command: &[std::ffi::OsString]) -> bool {
    let args: Vec<String> = command
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.iter().any(|arg| arg == "stdio") && args.iter().any(|arg| arg == "agent") {
        return false;
    }
    args.iter()
        .find(|arg| {
            !arg.starts_with('-')
                && Path::new(arg).file_name().and_then(|name| name.to_str()) != Some("grok")
        })
        .is_none_or(|arg| {
            !matches!(
                arg.as_str(),
                "agent"
                    | "completions"
                    | "doctor"
                    | "du"
                    | "export"
                    | "help"
                    | "inspect"
                    | "leader"
                    | "login"
                    | "logout"
                    | "mcp"
                    | "memory"
                    | "models"
                    | "plugin"
                    | "sessions"
                    | "setup"
                    | "trace"
                    | "update"
                    | "version"
                    | "worktree"
                    | "wrap"
            )
        })
}

pub(crate) fn encode_session_group(cwd: &Path) -> String {
    let raw = cwd.to_string_lossy();
    let mut out = String::new();
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    if out.len() <= 255 {
        return out;
    }
    let hash = crate::terminal_engine::fnv1a(raw.as_bytes());
    format!("cwd-{:016x}", hash)
}

#[cfg(test)]
mod tests {
    use super::super::session_log_tail::read_new_lines;
    use super::*;

    #[test]
    fn grok_native_tailer_reads_only_complete_rows_for_the_grouped_checkout() {
        {
            assert_eq!(
                encode_session_group(Path::new("/Users/alex/soot")),
                "%2FUsers%2Falex%2Fsoot"
            );
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let session = dir.path().join("sess");
            std::fs::create_dir_all(&session).unwrap();
            std::fs::write(
                session.join("summary.json"),
                r#"{"info":{"cwd":"/Users/alex/soot"}}"#,
            )
            .unwrap();
            assert!(session_dir_matches_cwd(
                &session,
                Path::new("/Users/alex/soot")
            ));
            assert!(!session_dir_matches_cwd(
                &session,
                Path::new("/Users/alex/other")
            ));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let log_path = dir.path().join("updates.jsonl");
            let events_path = dir.path().join("events.jsonl");
            let sink =
                ActivitySink::new(crate::events::EventLog::create(events_path.clone()).unwrap());
            let mut state = GrokNativeState::new("r-test");
            let mut offset = 0;
            let row = serde_json::json!({
                "method": "session/update",
                "params": {
                    "sessionId": "native-1",
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": { "text": "hello grok" }
                    }
                }
            })
            .to_string();

            std::fs::write(&log_path, &row[..row.len() / 2]).unwrap();
            read_new_lines("r-test", &log_path, &mut offset, &mut state, &sink);
            assert_eq!(offset, 0);
            assert!(crate::events::read_all(&events_path).unwrap().is_empty());

            std::fs::write(&log_path, format!("{row}\n")).unwrap();
            read_new_lines("r-test", &log_path, &mut offset, &mut state, &sink);
            std::fs::write(
                &log_path,
                format!(
                    "{row}\n{}\n",
                    serde_json::json!({
                        "method": "session/update",
                        "params": {
                            "sessionId": "native-1",
                            "update": { "sessionUpdate": "tool_call", "title": "read_file" }
                        }
                    })
                ),
            )
            .unwrap();
            read_new_lines("r-test", &log_path, &mut offset, &mut state, &sink);
            let events = crate::events::read_all(&events_path).unwrap();
            assert!(events.iter().any(|event| matches!(
            event,
            crate::events::Event::Activity {
                source,
                activity: crate::activity::Activity::UserMessage { text, session_id: Some(id), .. },
                ..
            } if source == "grok_session_log" && text == "hello grok" && id == "native-1"
        )));
        }
    }
}
