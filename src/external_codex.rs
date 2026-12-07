use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

use crate::{paths, scope, session, timeutil};

#[derive(Debug, Clone, Serialize)]
pub struct ExternalCodexSession {
    pub id: String,
    pub native_id: Option<String>,
    pub path: PathBuf,
    pub cwd: String,
    pub scope: String,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    pub model: Option<String>,
    pub title: Option<String>,
    #[serde(rename = "claimed_team_machine_id")]
    pub claimed_team_machine_id: Option<String>,
    pub entries: Vec<ExternalCodexEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalCodexEntry {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeCodexSessionMetadata {
    pub path: PathBuf,
    pub history_mode: Option<String>,
}

pub struct ListOptions<'a> {
    pub scope: Option<&'a str>,
    pub all_scopes: bool,
    pub project_root: Option<&'a Path>,
    pub since_ms: Option<u64>,
    pub limit: Option<usize>,
    pub deadline: Option<Instant>,
}

pub fn list(options: ListOptions<'_>) -> Result<Vec<ExternalCodexSession>> {
    let paths = session_files(options.deadline);

    let mut out = Vec::new();
    for path in paths {
        if options
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            break;
        }
        if let Some(limit) = options.limit
            && out.len() >= limit
        {
            break;
        }
        if let Some(cutoff) = options.since_ms
            && file_modified_ms(&path).is_some_and(|mtime| mtime < cutoff)
        {
            continue;
        }
        let Some(session) = read_session_file(&path, options.deadline) else {
            continue;
        };
        if let Some(cutoff) = options.since_ms
            && session.updated_at_ms < cutoff
        {
            continue;
        }
        if !matches_scope(
            &session,
            options.scope,
            options.all_scopes,
            options.project_root,
        ) {
            continue;
        }
        if session
            .claimed_team_machine_id
            .as_deref()
            .is_some_and(team_machine_record_exists)
        {
            continue;
        }
        out.push(session);
    }
    out.sort_by_key(|session| session.started_at_ms);
    Ok(out)
}

pub fn find(id: &str) -> Result<Option<ExternalCodexSession>> {
    // explicit native ids are encoded in rollout filenames. resolve that one
    // path before the general listing path: `list` parses every rollout in the
    // codex archive, which made a lookup for one large `cx-*` session consume a
    // core for minutes before producing its first byte of output.
    if let Some(native_id) = requested_native_id(id) {
        let direct = find_session_file_by_native_id(&codex_home().join("sessions"), native_id)
            .and_then(|path| read_session_file(&path, None));
        // path-hash ids are the one form that cannot be resolved by filename.
        // keep their legacy archive scan; a normal native id is authoritative,
        // so a miss is a cheap miss rather than permission to parse everything.
        if direct.is_some() || !is_path_hash_external_id(id) {
            return Ok(direct);
        }
    }
    let sessions = list(ListOptions {
        scope: None,
        all_scopes: true,
        project_root: None,
        since_ms: None,
        limit: None,
        deadline: None,
    })?;
    Ok(sessions
        .into_iter()
        .find(|session| matches_external_id(session, id)))
}

pub fn claimed_team_machine_id_for(id: &str) -> Result<Option<String>> {
    let Some(native_id) = requested_native_id(id) else {
        return Ok(None);
    };
    let Some(path) = find_session_file_by_native_id(&codex_home().join("sessions"), native_id)
    else {
        return Ok(None);
    };
    let Some(session) = read_session_file(&path, None) else {
        return Ok(None);
    };
    let Some(owner) = session.claimed_team_machine_id else {
        return Ok(None);
    };
    Ok(team_machine_record_exists(&owner).then_some(owner))
}

pub fn claimed_native_ids_by_team_machine_id(
    since_ms: Option<u64>,
    deadline: Option<Instant>,
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let paths = session_files(deadline);
    for path in paths {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        if let Some(cutoff) = since_ms
            && file_modified_ms(&path).is_some_and(|mtime| mtime < cutoff)
        {
            continue;
        }
        let (Some(owner), Some(native_id)) = (claim_owner(&path), session_native_id(&path)) else {
            continue;
        };
        if team_machine_record_exists(&owner) {
            out.entry(owner).or_insert(native_id);
        }
    }
    Ok(out)
}

pub fn write_entries(
    out: &mut impl Write,
    session: &ExternalCodexSession,
    entries: &[ExternalCodexEntry],
    empty_message: &str,
) -> std::io::Result<()> {
    writeln!(out, "# codex session summary - {}", session.id)?;
    if let Some(native_id) = &session.native_id {
        writeln!(out, "\n- native id: {native_id}")?;
    }
    writeln!(
        out,
        "- started: {}\n- updated: {}\n- cwd: {}",
        timeutil::format_timestamp_utc(session.started_at_ms),
        timeutil::format_timestamp_utc(session.updated_at_ms),
        session.cwd
    )?;
    if let Some(model) = &session.model {
        writeln!(out, "- model: {model}")?;
    }
    if let Some(title) = &session.title {
        writeln!(out, "- topic: {title}")?;
    }
    writeln!(out, "\n## native log activity")?;
    let mut wrote = false;
    for entry in entries {
        wrote = true;
        writeln!(
            out,
            "\n### #{} {} {}\n\n{}",
            entry.seq,
            timeutil::format_timestamp_utc(entry.ts_ms),
            entry.kind,
            entry.text.trim()
        )?;
    }
    if !wrote {
        writeln!(out, "\n{empty_message}")?;
    }
    Ok(())
}

pub(crate) fn read_session_file(
    path: &Path,
    deadline: Option<Instant>,
) -> Option<ExternalCodexSession> {
    let file = fs::File::open(path).ok()?;
    let fallback_ts = file_modified_ms(path).unwrap_or_else(session::now_ms);
    let mut decoded = ExternalCodexDecode::new(fallback_ts);

    for (idx, line) in BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .enumerate()
    {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return None;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        decoded.absorb(idx as u64 + 1, &value, true);
    }

    Some(decoded.finish(path))
}

/// Decode only the newest bounded part of a native Codex history for the
/// persistent search index. A single giant JSON row is skipped in bounded
/// buffers, so it cannot monopolize the daemon or allocate the row's full size.
pub(crate) fn read_session_file_tail(
    path: &Path,
    max_tail_bytes: u64,
    max_entries: usize,
    deadline: Instant,
) -> Option<ExternalCodexSession> {
    const HEAD_METADATA_BYTES: u64 = 128 * 1024;
    const MAX_JSON_ROW_BYTES: usize = 128 * 1024;

    let mut file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let file_len = metadata.len();
    let fallback_ts = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_else(session::now_ms);
    let mut decoded = ExternalCodexDecode::new(fallback_ts);
    let tail_start = file_len.saturating_sub(max_tail_bytes);

    if tail_start > 0 {
        let mut head = BufReader::new(fs::File::open(path).ok()?);
        let mut offset = 0_u64;
        while offset < HEAD_METADATA_BYTES && Instant::now() < deadline {
            let (line, consumed, complete) =
                read_bounded_json_line(&mut head, MAX_JSON_ROW_BYTES, Some(deadline))?;
            if consumed == 0 {
                break;
            }
            if complete && let Ok(value) = serde_json::from_slice::<Value>(&line) {
                decoded.absorb(offset + 1, &value, false);
            }
            offset = offset.saturating_add(consumed);
        }
    }

    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = BufReader::new(file);
    let mut offset = tail_start;
    if tail_start > 0 {
        let (_, consumed, _) = read_bounded_json_line(&mut tail, 0, Some(deadline))?;
        offset = offset.saturating_add(consumed);
    }
    while Instant::now() < deadline {
        let line_start = offset;
        let (line, consumed, complete) =
            read_bounded_json_line(&mut tail, MAX_JSON_ROW_BYTES, Some(deadline))?;
        if consumed == 0 {
            break;
        }
        offset = offset.saturating_add(consumed);
        if complete && let Ok(value) = serde_json::from_slice::<Value>(&line) {
            decoded.absorb(line_start + 1, &value, true);
        }
    }
    if Instant::now() >= deadline {
        return None;
    }
    if decoded.entries.len() > max_entries {
        let keep_from = decoded.entries.len() - max_entries;
        decoded.entries.drain(..keep_from);
    }
    Some(decoded.finish(path))
}

fn read_bounded_json_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    deadline: Option<Instant>,
) -> Option<(Vec<u8>, u64, bool)> {
    let mut line = Vec::new();
    let mut consumed = 0_u64;
    let mut complete = true;
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return None;
        }
        let buffer = reader.fill_buf().ok()?;
        if buffer.is_empty() {
            return Some((line, consumed, complete));
        }
        let take = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(buffer.len(), |index| index + 1);
        let remaining = max_bytes.saturating_sub(line.len());
        if take <= remaining {
            line.extend_from_slice(&buffer[..take]);
        } else {
            if remaining > 0 {
                line.extend_from_slice(&buffer[..remaining]);
            }
            complete = false;
        }
        let ended = buffer[take - 1] == b'\n';
        reader.consume(take);
        consumed = consumed.saturating_add(take as u64);
        if ended {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Some((line, consumed, complete));
        }
    }
}

struct ExternalCodexDecode {
    fallback_ts: u64,
    native_id: Option<String>,
    cwd: Option<String>,
    started_at_ms: Option<u64>,
    updated_at_ms: u64,
    model: Option<String>,
    entries: Vec<ExternalCodexEntry>,
}

impl ExternalCodexDecode {
    fn new(fallback_ts: u64) -> Self {
        Self {
            fallback_ts,
            native_id: None,
            cwd: None,
            started_at_ms: None,
            updated_at_ms: fallback_ts,
            model: None,
            entries: Vec::new(),
        }
    }

    fn absorb(&mut self, seq: u64, value: &Value, include_entries: bool) {
        let ts_ms = row_ts_ms(value).unwrap_or(self.fallback_ts);
        self.started_at_ms = Some(
            self.started_at_ms
                .map_or(ts_ms, |current| current.min(ts_ms)),
        );
        self.updated_at_ms = self.updated_at_ms.max(ts_ms);
        match value.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                let payload = value.get("payload").unwrap_or(value);
                if let Some(native_id) = payload.get("id").and_then(Value::as_str) {
                    self.native_id = Some(native_id.to_string());
                }
                if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                    self.cwd = Some(cwd.to_string());
                }
                if let Some(ts) = payload
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(timeutil::parse_rfc3339_ms)
                {
                    self.started_at_ms =
                        Some(self.started_at_ms.map_or(ts, |current| current.min(ts)));
                }
            }
            Some("turn_context") => {
                let payload = value.get("payload").unwrap_or(value);
                if let Some(model) = payload.get("model").and_then(Value::as_str) {
                    self.model = Some(model.to_string());
                }
                if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                    self.cwd = Some(cwd.to_string());
                }
            }
            Some("event_msg") | Some("response_item") if include_entries => {
                if let Some(entry) = entry_from_row(seq, ts_ms, value) {
                    self.entries.push(entry);
                }
            }
            _ => {}
        }
    }

    fn finish(mut self, path: &Path) -> ExternalCodexSession {
        dedupe_entries(&mut self.entries);
        let cwd = self.cwd.unwrap_or_else(|| ".".to_string());
        let scope = scope::resolve(Path::new(&cwd));
        let native_id = self.native_id.or_else(|| native_id_from_filename(path));
        let id = native_id
            .as_deref()
            .map(external_id_for_native)
            .unwrap_or_else(|| {
                format!(
                    "cx-{:016x}",
                    crate::terminal_engine::fnv1a(path.to_string_lossy().as_bytes())
                )
            });
        let title = title_from_entries(&self.entries);
        ExternalCodexSession {
            id,
            native_id,
            path: path.to_path_buf(),
            cwd,
            scope,
            started_at_ms: self.started_at_ms.unwrap_or(self.fallback_ts),
            updated_at_ms: self.updated_at_ms,
            model: self.model,
            title,
            claimed_team_machine_id: claim_owner(path),
            entries: self.entries,
        }
    }
}

fn entry_from_row(seq: u64, ts_ms: u64, value: &Value) -> Option<ExternalCodexEntry> {
    let row_type = value.get("type").and_then(Value::as_str)?;
    let payload = value.get("payload").unwrap_or(value);
    match row_type {
        "event_msg" => match payload.get("type").and_then(Value::as_str)? {
            "user_message" => entry(seq, ts_ms, "user_message", text_from_user_payload(payload)),
            "agent_message" => entry(
                seq,
                ts_ms,
                "assistant_message",
                payload
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            ),
            "task_complete" => entry(seq, ts_ms, "turn_end", Some("task complete".to_string())),
            _ => None,
        },
        "response_item" => match payload.get("type").and_then(Value::as_str)? {
            "message" => {
                if payload.get("role").and_then(Value::as_str) != Some("assistant") {
                    return None;
                }
                entry(seq, ts_ms, "assistant_message", text_from_content(payload))
            }
            "function_call" | "custom_tool_call" => {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let args = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                entry(
                    seq,
                    ts_ms,
                    "tool_call",
                    Some(format!("{name}: {}", one_line(args, 220))),
                )
            }
            _ => None,
        },
        _ => None,
    }
}

fn entry(seq: u64, ts_ms: u64, kind: &str, text: Option<String>) -> Option<ExternalCodexEntry> {
    let text = text?.trim().to_string();
    if text.is_empty() || is_team_machine_sidecar_prompt(&text) {
        return None;
    }
    Some(ExternalCodexEntry {
        seq,
        ts_ms,
        kind: kind.to_string(),
        text,
    })
}

fn text_from_user_payload(payload: &Value) -> Option<String> {
    payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            let parts = payload.get("text_elements")?.as_array()?;
            let text = parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            (!text.trim().is_empty()).then_some(text)
        })
}

fn text_from_content(payload: &Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let parts = content.as_array()?;
    let text = parts
        .iter()
        .filter_map(|part| {
            part.get("text")
                .or_else(|| part.get("content"))
                .and_then(Value::as_str)
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

fn title_from_entries(entries: &[ExternalCodexEntry]) -> Option<String> {
    entries
        .iter()
        .rev()
        .filter(|entry| entry.kind == "user_message")
        .find(|entry| crate::title::is_substantive(&entry.text))
        .and_then(|entry| crate::title::nice_title_from_prompt(&entry.text))
        .or_else(|| {
            entries
                .iter()
                .find(|entry| entry.kind == "user_message")
                .and_then(|entry| crate::title::nice_title_from_prompt(&entry.text))
        })
}

fn dedupe_entries(entries: &mut Vec<ExternalCodexEntry>) {
    let mut seen_assistant = HashSet::new();
    entries.retain(|entry| {
        if entry.kind != "assistant_message" {
            return true;
        }
        seen_assistant.insert(entry.text.clone())
    });
}

fn matches_external_id(session: &ExternalCodexSession, id: &str) -> bool {
    session.id == id
        || session.native_id.as_deref() == Some(id)
        || session.claimed_team_machine_id.as_deref() == Some(id)
}

fn matches_scope(
    session: &ExternalCodexSession,
    scope_filter: Option<&str>,
    all_scopes: bool,
    project_root: Option<&Path>,
) -> bool {
    if all_scopes {
        return true;
    }
    let cwd = Path::new(&session.cwd);
    if let Some(root) = project_root
        && cwd.exists()
    {
        return scope::project_root(cwd) == root;
    }
    scope_filter.is_none_or(|scope| session.scope == scope)
}

fn team_machine_record_exists(id: &str) -> bool {
    session::load_record_readonly(id).is_ok()
}

pub(crate) fn codex_home_for_provider_env(provider_env: &BTreeMap<String, String>) -> PathBuf {
    provider_env
        .get("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(codex_home)
}

pub(crate) fn codex_home() -> PathBuf {
    if let Some(home) = std::env::var_os("CODEX_HOME") {
        return PathBuf::from(home);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".codex")
}

pub(crate) fn native_session_metadata(
    provider_env: &BTreeMap<String, String>,
    native_id: &str,
) -> Option<NativeCodexSessionMetadata> {
    let sessions_dir = codex_home_for_provider_env(provider_env).join("sessions");
    let path = find_session_file_by_native_id(&sessions_dir, native_id)?;
    let file = fs::File::open(&path).ok()?;
    let history_mode = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .find(|value| value.get("type").and_then(Value::as_str) == Some("session_meta"))
        .and_then(|value| {
            value
                .pointer("/payload/history_mode")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    Some(NativeCodexSessionMetadata { path, history_mode })
}

pub(crate) fn migrate_paginated_history_to_legacy(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("failed to inspect Codex history {}", path.display()))?;
    let file = fs::File::open(path)
        .with_context(|| format!("failed to open Codex history {}", path.display()))?;
    let parent = path
        .parent()
        .with_context(|| format!("Codex history has no parent: {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("Codex history has no filename: {}", path.display()))?;
    let temporary = parent.join(format!(
        ".{file_name}.resume-migration-{}-{}",
        std::process::id(),
        session::now_ms()
    ));

    let result = (|| -> Result<()> {
        let mut reader = BufReader::new(file);
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| {
                format!(
                    "failed to create Codex history migration {}",
                    temporary.display()
                )
            })?;
        fs::set_permissions(&temporary, metadata.permissions())?;

        let mut migrated = false;
        loop {
            let mut line = Vec::new();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let json = line.strip_suffix(b"\n").unwrap_or(&line);
            let json = json.strip_suffix(b"\r").unwrap_or(json);
            let Ok(mut value) = serde_json::from_slice::<Value>(json) else {
                writer.write_all(&line)?;
                continue;
            };
            if value.get("type").and_then(Value::as_str) != Some("session_meta") {
                writer.write_all(&line)?;
                continue;
            }
            if value
                .pointer("/payload/history_mode")
                .and_then(Value::as_str)
                != Some("paginated")
            {
                bail!("Codex history {} is not paginated", path.display());
            }
            value["payload"]["history_mode"] = Value::String("legacy".to_string());
            serde_json::to_writer(&mut writer, &value)?;
            writer.write_all(b"\n")?;
            std::io::copy(&mut reader, &mut writer)?;
            migrated = true;
            break;
        }
        if !migrated {
            bail!("Codex history {} has no session metadata", path.display());
        }
        writer.flush()?;
        writer.sync_all()?;
        drop(writer);
        fs::rename(&temporary, path).with_context(|| {
            format!(
                "failed to replace Codex history {} after migration",
                path.display()
            )
        })?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// walks `root` for rollout files. returns false when the deadline stopped the
/// walk before every directory was read, so `out` is only a prefix.
fn collect_jsonl_files(root: &Path, out: &mut Vec<PathBuf>, deadline: Option<Instant>) -> bool {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return false;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return true;
    };
    for entry in entries.flatten() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if !collect_jsonl_files(&path, out, deadline) {
                return false;
            }
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        {
            out.push(path);
        }
    }
    true
}

pub(crate) fn session_files(deadline: Option<Instant>) -> Vec<PathBuf> {
    session_files_checked(deadline).0
}

/// the rollout files plus whether the inventory is complete; a deadline that
/// stops the walk yields a partial list that must not be read as the full set.
pub(crate) fn session_files_checked(deadline: Option<Instant>) -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let complete = collect_jsonl_files(&codex_home().join("sessions"), &mut paths, deadline);
    paths.sort();
    paths.reverse();
    (paths, complete)
}

fn requested_native_id(id: &str) -> Option<&str> {
    let native_id = id.strip_prefix("cx-").unwrap_or(id);
    (!native_id.is_empty()
        && native_id.len() <= 160
        && native_id != "latest"
        && !native_id.starts_with("ab-")
        && native_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')))
    .then_some(native_id)
}

fn is_path_hash_external_id(id: &str) -> bool {
    id.strip_prefix("cx-")
        .is_some_and(|value| value.len() == 16 && value.chars().all(|ch| ch.is_ascii_hexdigit()))
}

fn find_session_file_by_native_id(root: &Path, native_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{native_id}.jsonl");
    find_session_file_with_suffix(root, &suffix)
}

fn find_session_file_with_suffix(root: &Path, suffix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if let Some(found) = find_session_file_with_suffix(&path, suffix) {
                return Some(found);
            }
        } else if file_type.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(suffix))
        {
            return Some(path);
        }
    }
    None
}

fn row_ts_ms(value: &Value) -> Option<u64> {
    value
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(timeutil::parse_rfc3339_ms)
        .or_else(|| {
            value
                .pointer("/payload/started_at")
                .and_then(Value::as_str)
                .and_then(timeutil::parse_rfc3339_ms)
        })
}

fn file_modified_ms(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

fn external_id_for_native(native_id: &str) -> String {
    let mut out = String::from("cx-");
    for ch in native_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out == "cx-" || out.len() > 160 {
        format!(
            "cx-{:016x}",
            crate::terminal_engine::fnv1a(native_id.as_bytes())
        )
    } else {
        out
    }
}

fn native_id_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    stem.rsplit_once('-')
        .map(|(_, tail)| tail)
        .filter(|tail| !tail.is_empty())
        .map(str::to_string)
}

pub(crate) fn session_native_id(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    for line in BufReader::new(file)
        .lines()
        .map_while(std::result::Result::ok)
    {
        let value = serde_json::from_str::<Value>(&line).ok()?;
        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        return value
            .pointer("/payload/id")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    None
}

pub(crate) fn claim_owner(path: &Path) -> Option<String> {
    fs::read_to_string(session_log_claim_path(path).ok()?)
        .ok()
        .map(|owner| owner.trim().to_string())
        .filter(|owner| !owner.is_empty())
}

pub(crate) fn session_log_claim_path(path: &Path) -> Result<PathBuf> {
    Ok(paths::transport_dir()?
        .join("codex-session-log-claims")
        .join(format!(
            "{:016x}.claim",
            crate::terminal_engine::fnv1a(path.to_string_lossy().as_bytes())
        )))
}

fn is_team_machine_sidecar_prompt(text: &str) -> bool {
    text.contains("team-machine sidecar") && text.contains("summarizer contract")
}

fn one_line(text: &str, max_chars: usize) -> String {
    let mut out = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_history_parser_preserves_session_rows_across_paging_and_tail_bounds() {
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rollout-2026-06-12T18-05-00-019abc.jsonl");
            fs::write(
            &path,
            concat!(
                r#"{"timestamp":"2026-06-12T18:05:00Z","type":"session_meta","payload":{"id":"019abc","cwd":"/tmp/project"}}"#,
                "\n",
                r#"{"timestamp":"2026-06-12T18:06:00Z","type":"turn_context","payload":{"model":"gpt-test","turn_id":"t1"}}"#,
                "\n",
                r#"{"timestamp":"2026-06-12T18:07:00Z","type":"event_msg","payload":{"type":"user_message","message":"make the smoke more subtle"}}"#,
                "\n",
                r#"{"timestamp":"2026-06-12T18:08:00Z","type":"event_msg","payload":{"type":"agent_message","message":"Adjusted the shader."}}"#,
                "\n",
                r#"{"timestamp":"2026-06-12T18:09:00Z","type":"response_item","payload":{"type":"function_call","name":"apply_patch","arguments":"{\"path\":\"src/app.ts\"}"}}"#,
                "\n",
            ),
        )
        .unwrap();

            let session = read_session_file(&path, None).unwrap();
            assert_eq!(session.id, "cx-019abc");
            assert_eq!(session.native_id.as_deref(), Some("019abc"));
            assert_eq!(session.model.as_deref(), Some("gpt-test"));
            assert_eq!(session.entries.len(), 3);
            assert_eq!(session.entries[0].kind, "user_message");
            assert_eq!(session.title.as_deref(), Some("make the smoke more subtle"));
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rollout-tail-test.jsonl");
            let mut file = fs::File::create(&path).unwrap();
            writeln!(
            file,
            r#"{{"timestamp":"2026-06-12T18:05:00Z","type":"session_meta","payload":{{"id":"tail-test","cwd":"/tmp/tail-project"}}}}"#
        )
        .unwrap();
            let giant = "x".repeat(256 * 1024);
            serde_json::to_writer(
                &mut file,
                &serde_json::json!({
                    "type": "event_msg",
                    "payload": {"type": "agent_message", "message": giant}
                }),
            )
            .unwrap();
            writeln!(file).unwrap();
            for index in 0..20 {
                serde_json::to_writer(
                    &mut file,
                    &serde_json::json!({
                        "type": "event_msg",
                        "payload": {
                            "type": "user_message",
                            "message": format!("recent message {index}")
                        }
                    }),
                )
                .unwrap();
                writeln!(file).unwrap();
            }
            file.flush().unwrap();

            let session = read_session_file_tail(
                &path,
                64 * 1024,
                10,
                Instant::now() + std::time::Duration::from_secs(1),
            )
            .unwrap();

            assert_eq!(session.native_id.as_deref(), Some("tail-test"));
            assert_eq!(session.cwd, "/tmp/tail-project");
            assert_eq!(session.entries.len(), 10);
            assert_eq!(session.entries[0].text, "recent message 10");
            assert_eq!(session.entries[9].text, "recent message 19");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rollout-thread-work.jsonl");
            let before = concat!(
                r#"{"timestamp":"2026-08-08T09:26:17Z","type":"event_msg","payload":{"type":"notice"}}"#,
                "\n",
                r#"{"timestamp":"2026-08-08T09:26:18Z","type":"session_meta","payload":{"id":"thread-work","history_mode":"paginated","cwd":"/tmp/work"}}"#,
                "\n",
                r#"{"timestamp":"2026-08-08T09:26:19Z","type":"event_msg","payload":{"type":"user_message","message":"keep me exact"}}"#,
                "\n"
            );
            fs::write(&path, before).unwrap();

            migrate_paginated_history_to_legacy(&path).unwrap();

            let rows = fs::read_to_string(&path).unwrap();
            let mut lines = rows.lines();
            assert_eq!(lines.next().unwrap(), before.lines().next().unwrap());
            let metadata: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
            assert_eq!(
                metadata
                    .pointer("/payload/history_mode")
                    .and_then(Value::as_str),
                Some("legacy")
            );
            assert_eq!(lines.next().unwrap(), before.lines().nth(2).unwrap());
            assert_eq!(lines.next(), None);
        }
    }
}
