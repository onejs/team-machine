use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct RotationBoundary {
    retained_start: u64,
    current_start: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct RotationManifest {
    generation: u64,
    retained_start: u64,
    current_start: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<RotationBoundary>,
}

#[derive(Debug)]
struct TranscriptWriter {
    file: fs::File,
    path: PathBuf,
    manifest: RotationManifest,
    max_bytes: u64,
}

/// A logical PTY byte slice. Logical offsets never reset when physical files
/// rotate. `truncated` is loud evidence that the caller requested bytes older
/// than `retained_start`; callers must reset or mark the boundary rather than
/// presenting `bytes` as complete history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalRange {
    pub retained_start: u64,
    pub head: u64,
    pub start: u64,
    pub end: u64,
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

// tail and follow readers page the retained transcript in these chunks.
// bounded reads avoid rescanning a growing transcript for every output chunk.
pub(crate) const COMMAND_OUTPUT_MAX_BYTES: u64 = 64 * 1024;

// one waited-command page. the exec waiter polls these back to back, so the
// page size is its drain speed: 64kb pages move ~1mb/s over federation while
// a pty producer runs several mb/s, and the 64mb rotation window then laps
// the waiter within seconds on bulk output. megabyte pages drain an order of
// magnitude faster with the same bounded per-read memory.
pub(crate) const COMMAND_DRAIN_PAGE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct CommandOutput {
    pub machine_id: Option<String>,
    pub state: crate::state::State,
    pub live: bool,
    pub exit_code: Option<i32>,
    pub exit_reason: Option<String>,
    pub next: u64,
    pub head: u64,
    pub retained_start_offset: u64,
    pub history_truncated: bool,
    pub text: String,
    /// The same page as lossless bytes. `text` is a lossy UTF-8 lens; pages
    /// with malformed bytes must print from here instead of re-encoding the
    /// replacement characters. Defaulted so old daemons (which omit it)
    /// still deserialize; consumers fall back to `text` when it is empty.
    #[serde(default)]
    pub bytes_b64: String,
    /// The session captured its pty output verbatim (no ONLCR translation),
    /// so these bytes print as-is instead of undoing newline translation.
    /// Absent (false) on old daemons, whose captures are always cooked.
    #[serde(default)]
    pub pty_raw_output: bool,
    /// a spawn-delivery worker has yet to record the startup outcome; an
    /// exit seen now can still gain the reason and code of an undelivered
    /// prompt, so readers wait for it. old daemons omit it.
    #[serde(default)]
    pub delivery_pending: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capture_incomplete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<CommandStream>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct CommandStream {
    pub next: u64,
    pub head: u64,
    pub retained_start_offset: u64,
    pub history_truncated: bool,
    pub text: String,
    pub bytes_b64: String,
}

pub(crate) fn create_command_streams(path: &Path) -> Result<[Transcript; 2]> {
    let max_bytes = crate::config_engine::runtime_global_engine()?
        .terminal
        .pty_log_max_mb()
        .saturating_mul(1024 * 1024);
    Ok([
        Transcript::create_with_max_bytes(suffixed(path, ".stdout"), max_bytes)?,
        Transcript::create_with_max_bytes(suffixed(path, ".stderr"), max_bytes)?,
    ])
}

fn command_stream(path: &Path, since: u64) -> Result<CommandStream> {
    fs::metadata(path).with_context(|| format!("command stream missing: {}", path.display()))?;
    let layout = layout(path)?;
    let (retained_start, head) = layout.bounds();
    let range = layout.read_range(
        path,
        since,
        since
            .max(retained_start)
            .saturating_add(COMMAND_DRAIN_PAGE_BYTES),
    )?;
    Ok(CommandStream {
        next: range.end,
        head,
        retained_start_offset: retained_start,
        history_truncated: range.truncated,
        text: String::from_utf8_lossy(&range.bytes).into_owned(),
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(&range.bytes),
    })
}

#[cfg(test)]
pub(crate) fn command_output(id: &str, since: u64) -> Result<CommandOutput> {
    command_output_since(id, since, 0)
}

pub(crate) fn command_output_since(
    id: &str,
    since: u64,
    stderr_since: u64,
) -> Result<CommandOutput> {
    let record = crate::session::load_record_readonly(id)?;
    let split = record.command_streams;
    let stderr = split
        .then(|| command_stream(&suffixed(&record.pty_log_path, ".stderr"), stderr_since))
        .transpose()?;
    let output_path = if split {
        suffixed(&record.pty_log_path, ".stdout")
    } else {
        record.pty_log_path.clone()
    };
    if split {
        fs::metadata(&output_path).context("command stdout capture missing")?;
    }
    // a poll must not probe the control socket. a busy socket answers live
    // after the probe timeout, which is the same answer as the record state,
    // and the probe used to occupy a federated read slot while it waited.
    let live = !matches!(record.state, crate::state::State::Exited);
    let layout = layout(&output_path)?;
    let (retained_start, head) = layout.bounds();
    let start = since.max(retained_start);
    let range = layout.read_range(
        &output_path,
        since,
        start.saturating_add(COMMAND_DRAIN_PAGE_BYTES),
    )?;
    // keep an incomplete codepoint for the next read, including page boundaries
    // after exit. malformed bytes at the final head retain the usual text lens.
    let length = if !split && (range.end < head || record.state != crate::state::State::Exited) {
        complete_utf8_prefix(&range.bytes)
    } else {
        range.bytes.len()
    };
    Ok(CommandOutput {
        machine_id: record.machine_id,
        state: record.state,
        live,
        exit_code: record.exit_code,
        exit_reason: record.exit_reason,
        next: range.start.saturating_add(length as u64),
        head,
        retained_start_offset: retained_start,
        history_truncated: range.truncated,
        text: String::from_utf8_lossy(&range.bytes[..length]).into_owned(),
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(&range.bytes[..length]),
        pty_raw_output: split || record.pty_raw_output,
        stderr,
        delivery_pending: crate::session::spawn_delivery_pending(id)?,
        capture_incomplete: record.command_exit_observed_at_ms.is_some(),
    })
}

#[derive(Clone)]
pub struct Transcript {
    writer: Arc<Mutex<TranscriptWriter>>,
}

impl Transcript {
    pub fn create(path: PathBuf) -> Result<Self> {
        let max_bytes = crate::config_engine::runtime_global_engine()?
            .terminal
            .pty_log_max_mb()
            .saturating_mul(1024 * 1024);
        let transcript = Self::create_with_max_bytes(path.clone(), max_bytes)?;
        crate::retention::register_pty_log(&path)?;
        Ok(transcript)
    }

    pub(crate) fn create_with_max_bytes(path: PathBuf, max_bytes: u64) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let manifest = recover_manifest(&path)?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let transcript = Self {
            writer: Arc::new(Mutex::new(TranscriptWriter {
                file,
                path,
                manifest,
                max_bytes,
            })),
        };
        // An old unbounded file is capped on adoption, before its next chunk.
        transcript.rotate_if_needed();
        Ok(transcript)
    }

    /// Append one PTY chunk and return the logical head after any rotation.
    /// The wrapper terminal records this alongside the state produced from the
    /// same chunk, giving reattaching clients an exact state-to-log seam.
    pub fn write(&self, bytes: &[u8]) -> Option<u64> {
        let mut writer = self.writer.lock().expect("transcript poisoned");
        if let Err(err) = writer.file.write_all(bytes) {
            tracing::warn!("pty transcript write failed: {err}");
            return None;
        }
        if let Err(err) = rotate_writer(&mut writer) {
            tracing::warn!("pty transcript rotation failed: {err:#}");
            return None;
        }
        match writer.file.metadata() {
            Ok(metadata) => Some(writer.manifest.current_start.saturating_add(metadata.len())),
            Err(err) => {
                tracing::warn!("pty transcript metadata failed: {err}");
                None
            }
        }
    }

    fn rotate_if_needed(&self) {
        let mut writer = self.writer.lock().expect("transcript poisoned");
        if let Err(err) = rotate_writer(&mut writer) {
            tracing::warn!("pty transcript startup rotation failed: {err:#}");
        }
    }
}

fn rotate_writer(writer: &mut TranscriptWriter) -> Result<()> {
    if writer.max_bytes == 0 {
        return Ok(());
    }
    let segment_max = (writer.max_bytes / 2).max(1);
    writer.file.flush()?;
    let len = writer.file.metadata()?.len();
    if len <= segment_max {
        return Ok(());
    }

    let keep = len.min(segment_max);
    let current_start = writer.manifest.current_start.saturating_add(len);
    let retained_start = current_start.saturating_sub(keep);
    let pending = RotationBoundary {
        retained_start,
        current_start,
    };
    let odd = RotationManifest {
        generation: next_odd(writer.manifest.generation),
        retained_start: writer.manifest.retained_start,
        current_start: writer.manifest.current_start,
        pending: Some(pending),
    };
    write_manifest(&writer.path, &odd)?;

    let segment_tmp = suffixed(&writer.path, ".1.tmp");
    let current_tmp = suffixed(&writer.path, ".current.tmp");
    let segment_path = suffixed(&writer.path, ".1");
    let mut source = fs::File::open(&writer.path)?;
    source.seek(SeekFrom::Start(len - keep))?;
    let mut segment = fs::File::create(&segment_tmp)?;
    std::io::copy(&mut source.take(keep), &mut segment)?;
    segment.flush()?;
    fs::File::create(&current_tmp)?.flush()?;
    fs::rename(&segment_tmp, &segment_path)?;
    fs::rename(&current_tmp, &writer.path)?;

    writer.file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&writer.path)?;
    writer.manifest = RotationManifest {
        generation: odd.generation + 1,
        retained_start,
        current_start,
        pending: None,
    };
    write_manifest(&writer.path, &writer.manifest)?;
    tracing::info!(
        path = %writer.path.display(),
        reclaimed_bytes = len.saturating_sub(keep),
        retained_start,
        current_start,
        "rotated live PTY transcript; older history is explicitly truncated"
    );
    Ok(())
}

fn next_odd(generation: u64) -> u64 {
    if generation.is_multiple_of(2) {
        generation.saturating_add(1)
    } else {
        generation
    }
}

fn recover_manifest(path: &Path) -> Result<RotationManifest> {
    let Some(mut manifest) = read_manifest(path)? else {
        cleanup_rotation_temps(path);
        return Ok(RotationManifest::default());
    };
    if manifest.generation.is_multiple_of(2) {
        cleanup_rotation_temps(path);
        return Ok(manifest);
    }
    let segment_len = fs::metadata(suffixed(path, ".1"))
        .map(|meta| meta.len())
        .unwrap_or(0);
    let current_len = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if current_len == 0 {
        if let Some(pending) = manifest.pending {
            // The current file was already replaced, so the segment is the
            // committed retained generation even if a crash interrupted the
            // final manifest rename. Trust its actual length and keep logical
            // offsets monotonic; never reinterpret it as byte zero.
            manifest.current_start = pending.current_start;
            manifest.retained_start = pending.current_start.saturating_sub(segment_len);
        }
    } else {
        let expected_old_len = manifest
            .current_start
            .saturating_sub(manifest.retained_start);
        if segment_len != expected_old_len {
            // The segment rename won but the current-file replacement did not.
            // The still-open current file remains authoritative. Discard the
            // mismatched segment and loudly advance the retained boundary to
            // the start of that file instead of serving ambiguous history.
            let segment_path = suffixed(path, ".1");
            let _ = fs::remove_file(&segment_path);
            tracing::warn!(
                path = %path.display(),
                retained_start = manifest.current_start,
                "recovered interrupted PTY rotation; older history is explicitly truncated"
            );
            manifest.retained_start = manifest.current_start;
        }
    }
    manifest.generation = manifest.generation.saturating_add(1);
    manifest.pending = None;
    write_manifest(path, &manifest)?;
    cleanup_rotation_temps(path);
    Ok(manifest)
}

fn cleanup_rotation_temps(path: &Path) {
    let _ = fs::remove_file(suffixed(path, ".1.tmp"));
    let _ = fs::remove_file(suffixed(path, ".current.tmp"));
}

pub fn logical_bounds(path: &Path) -> Result<(u64, u64)> {
    Ok(layout(path)?.bounds())
}

/// the first logical offset still on disk, stamped by its manifest and segment.
pub(crate) fn retained_start(path: &Path) -> Result<u64> {
    static MEMO: crate::session::StampedMemo<[Option<crate::session::FileVersion>; 2], u64> =
        crate::session::StampedMemo::new();
    let stamp = [
        crate::session::file_version(&suffixed(path, ".rotation.json"))?,
        crate::session::file_version(&suffixed(path, ".1"))?,
    ];
    MEMO.get_or_read(path, stamp, || Ok(logical_bounds(path)?.0))
}

/// move a bounded terminal replay off a partial leading record. an ESC byte
/// starts a fresh VT sequence from the parser's ground state; a newline starts
/// the next text record. if neither exists, plain text only needs its leading
/// UTF-8 continuation bytes removed.
pub(crate) fn align_terminal_replay_start(bytes: &[u8], raw_start: u64, log_start: u64) -> u64 {
    if raw_start <= log_start {
        return raw_start;
    }
    let escape = bytes.iter().position(|&byte| byte == b'\x1b');
    let next_line = bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .map(|offset| offset + 1);
    let trim = match (escape, next_line) {
        (Some(escape), Some(next_line)) => escape.min(next_line),
        (Some(escape), None) => escape,
        (None, Some(next_line)) => next_line,
        (None, None) => bytes
            .iter()
            .take_while(|&&byte| (byte & 0b1100_0000) == 0b1000_0000)
            .count(),
    };
    raw_start + trim as u64
}

pub fn read_retained(path: &Path) -> Result<LogicalRange> {
    let (start, head) = logical_bounds(path)?;
    read_logical_range(path, start, head)
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct TailProvenance {
    pub start: u64,
    pub end: u64,
    pub byte_limited: bool,
}

// skip only continuation bytes cut by this suffix's byte boundary.
pub(crate) fn read_suffix(path: &Path, budget: u64) -> Result<LogicalRange> {
    let layout = layout(path)?;
    let (retained, head) = layout.bounds();
    let start = retained.max(head.saturating_sub(budget));
    let mut range = layout.read_range(path, start, head)?;
    if start > retained {
        let trim = range
            .bytes
            .iter()
            .take_while(|&&byte| byte & 0xc0 == 0x80)
            .count();
        range.bytes.drain(..trim);
        range.start += trim as u64;
    }
    Ok(range)
}

// an unfinished utf-8 suffix is at most three bytes, even after malformed input.
pub(crate) fn complete_utf8_prefix(bytes: &[u8]) -> usize {
    for start in bytes.len().saturating_sub(3)..bytes.len() {
        if let Err(error) = std::str::from_utf8(&bytes[start..])
            && error.valid_up_to() == 0
            && error.error_len().is_none()
        {
            return start;
        }
    }
    bytes.len()
}

/// Total on-disk footprint of a logical PTY transcript (current segment,
/// retained segment, and generation manifest). Ended-session retention uses
/// this so rotation cannot hide half the bytes from the disk budget.
pub fn storage_size(path: &Path) -> u64 {
    storage_size_with_current(path, fs::metadata(path).map_or(0, |meta| meta.len()), None)
}

pub(crate) fn storage_size_with_current(
    path: &Path,
    current_bytes: u64,
    directory_files: Option<&HashSet<OsString>>,
) -> u64 {
    storage_paths(path)
        .iter()
        .filter(|file| file.as_path() != path)
        .filter(|file| {
            directory_files
                .is_none_or(|files| file.file_name().is_some_and(|name| files.contains(name)))
        })
        .filter_map(|path| fs::metadata(path).ok())
        .map(|meta| meta.len())
        .fold(current_bytes, u64::saturating_add)
}

/// Remove every stable physical file belonging to an ended logical PTY log.
/// Live writers never call this; ownership remains with the existing ended-log
/// reaper. Returns the reclaimed byte count.
pub fn remove_storage(path: &Path) -> Result<u64> {
    let reclaimed = storage_size(path);
    for file in storage_paths(path) {
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("remove {}", file.display())),
        }
    }
    Ok(reclaimed)
}

fn storage_paths(path: &Path) -> Vec<PathBuf> {
    let mut files = vec![suffixed(path, ".1"), suffixed(path, ".rotation.json")];
    for suffix in [".stdout", ".stderr"] {
        let stream = suffixed(path, suffix);
        files.extend([
            suffixed(&stream, ".1"),
            suffixed(&stream, ".rotation.json"),
            stream,
        ]);
    }
    files.push(path.to_path_buf());
    files
}

/// a shell's overview summary is its latest output line, never its full log.
/// every write and every rotation moves the current file's length or mtime,
/// so an unmoved file still has the last preview. session lists enrich every
/// listed shell, most of them exited, and each preview read two manifests.
/// `settled` is a log no writer holds any more; its cached preview is
/// returned without the stat, which a census paid once per shell session.
pub(crate) fn shell_output_preview(path: &Path, settled: bool) -> Result<Option<String>> {
    type Previews = Mutex<std::collections::HashMap<PathBuf, ((u64, u128), Option<String>)>>;
    static PREVIEWS: std::sync::LazyLock<Previews> = std::sync::LazyLock::new(Default::default);
    if settled
        && let Some((_, preview)) = PREVIEWS
            .lock()
            .ok()
            .and_then(|previews| previews.get(path).cloned())
    {
        return Ok(preview);
    }
    let Some(fingerprint) = crate::session::file_fingerprint(path) else {
        return read_shell_output_preview(path);
    };
    if let Some((seen, preview)) = PREVIEWS
        .lock()
        .ok()
        .and_then(|previews| previews.get(path).cloned())
        && seen == fingerprint
    {
        return Ok(preview);
    }
    let preview = read_shell_output_preview(path)?;
    if let Ok(mut previews) = PREVIEWS.lock() {
        if previews.len() >= 4096 {
            previews.clear();
        }
        previews.insert(path.to_path_buf(), (fingerprint, preview.clone()));
    }
    Ok(preview)
}

fn read_shell_output_preview(path: &Path) -> Result<Option<String>> {
    let log = layout(path)?;
    let (_, head) = log.bounds();
    let tail = log.read_range(path, head.saturating_sub(4096), head)?;
    let stripped = crate::ansi::strip(&String::from_utf8_lossy(&tail.bytes));
    Ok(stripped
        .rsplit(['\n', '\r'])
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().filter(|c| !c.is_control()).take(200).collect()))
}

pub fn read_logical_range(
    path: &Path,
    requested_start: u64,
    requested_end: u64,
) -> Result<LogicalRange> {
    layout(path)?.read_range(path, requested_start, requested_end)
}

impl LogLayout {
    /// `(retained_start, head)` — the same pair [`logical_bounds`] returns.
    pub fn bounds(&self) -> (u64, u64) {
        (self.retained_start, self.head)
    }

    /// Read `requested_start..requested_end` against this resolution.
    ///
    /// The cursor is a logical offset. A rotation can replace both files
    /// after this layout was resolved and before they are opened; same-length
    /// replacements would otherwise be read at the old physical offsets.
    /// When the opened files are no longer this generation, the read maps the
    /// same logical cursor onto the generation now on disk.
    pub fn read_range(
        &self,
        path: &Path,
        requested_start: u64,
        requested_end: u64,
    ) -> Result<LogicalRange> {
        let mut layout = self.clone();
        for attempt in 0..READ_GENERATION_ATTEMPTS {
            if let Some(range) =
                layout.read_if_generation_holds(path, requested_start, requested_end)?
            {
                return Ok(range);
            }
            if attempt + 1 == READ_GENERATION_ATTEMPTS {
                break;
            }
            layout = stable_layout(path)?;
        }
        bail!("{PTY_ROTATION_RETRY_MESSAGE}")
    }

    /// Read from files opened for this generation. `None` means a rotation
    /// moved the logical offsets between resolution and the open, so the
    /// caller re-resolves the cursor instead of returning those bytes.
    fn read_if_generation_holds(
        &self,
        path: &Path,
        requested_start: u64,
        requested_end: u64,
    ) -> Result<Option<LogicalRange>> {
        let mut segment = open_for_read(&self.segment_path)?;
        let mut current = open_for_read(path)?;
        let manifest = read_manifest(path)?.unwrap_or_default();
        if !manifest.generation.is_multiple_of(2)
            || manifest.retained_start != self.retained_start
            || manifest.current_start != self.current_start
        {
            return Ok(None);
        }
        let segment_len = file_len(segment.as_ref())?;
        let current_len = file_len(current.as_ref())?;
        let expected_segment = self.current_start.saturating_sub(self.retained_start);
        let expected_current = self.head.saturating_sub(self.current_start);
        if segment_len != expected_segment || current_len < expected_current {
            return Ok(None);
        }

        let end = requested_end.min(self.head).max(self.retained_start);
        let start = requested_start.min(end).max(self.retained_start);
        let truncated = requested_start < self.retained_start;
        let mut bytes = Vec::with_capacity(end.saturating_sub(start) as usize);
        if start < self.current_start {
            let segment_end = end.min(self.current_start);
            let Some(file) = segment.as_mut() else {
                bail!("PTY rotation manifest does not match retained segments")
            };
            read_opened_range(
                file,
                start - self.retained_start,
                segment_end - self.retained_start,
                &mut bytes,
            )?;
        }
        if end > self.current_start {
            let current_start = start.max(self.current_start);
            let Some(file) = current.as_mut() else {
                bail!("PTY rotation manifest does not match retained segments")
            };
            read_opened_range(
                file,
                current_start - self.current_start,
                end - self.current_start,
                &mut bytes,
            )?;
        }
        Ok(Some(LogicalRange {
            retained_start: self.retained_start,
            head: self.head,
            start,
            end,
            bytes,
            truncated,
        }))
    }
}

/// Resolve the log's layout once so a caller can both size and read it.
pub fn layout(path: &Path) -> Result<LogLayout> {
    stable_layout(path)
}

/// A resolved PTY log layout, reusable for both bounds and a range read.
///
/// Resolving one costs two manifest reads (each an open/read/parse of
/// `*.rotation.json`), two stats, and the rotation-generation check in
/// [`stable_layout`]. Callers that need the bounds *and* then read a range — the
/// pty tailer on every iteration that saw growth, the Codex model probe on every
/// unresolved session — used to resolve the layout twice, so one poll paid that
/// whole sequence twice for the same answer. Resolving once also drops a tear
/// that had nothing to do with intent: the bounds and the bytes now come from a
/// single generation instead of two, which is what the rotation bookkeeping here
/// assumes anyway.
#[derive(Debug, Clone)]
pub struct LogLayout {
    retained_start: u64,
    current_start: u64,
    head: u64,
    segment_path: PathBuf,
}

/// the logical read a rotation interrupted: the writer copies up to half the
/// pty cap between its manifest writes, so the same read retries once the
/// manifest settles. matched by the coordinator (`peer_data_request`) and the
/// waiter (`is_retryable_transcript_read_error`); keep the text stable.
pub(crate) const PTY_ROTATION_RETRY_MESSAGE: &str =
    "PTY rotation is in progress; retry the logical range read";

/// how long a logical read waits out a rotation in progress: the copy between
/// the writer's manifest writes takes tens of milliseconds under load, far
/// past the old ~10ms window, so large-output reads failed mid-rotation.
const STABLE_LAYOUT_ATTEMPTS: u32 = 100;
const STABLE_LAYOUT_RETRY_WAIT: Duration = Duration::from_millis(5);
/// how many times a read re-resolves its logical cursor when a rotation
/// lands between the layout and the open. each pass waits out an in-progress
/// rotation through [`stable_layout`].
const READ_GENERATION_ATTEMPTS: u32 = 3;

fn stable_layout(path: &Path) -> Result<LogLayout> {
    stable_layout_waiting(path, || std::thread::sleep(STABLE_LAYOUT_RETRY_WAIT))
}

/// `wait` runs between attempts; tests settle the manifest from it so the
/// rotation ends exactly when the reader has seen it, not on a timer a loaded
/// runner can starve.
fn stable_layout_waiting(path: &Path, mut wait: impl FnMut()) -> Result<LogLayout> {
    for _ in 0..STABLE_LAYOUT_ATTEMPTS {
        let before = read_manifest(path)?.unwrap_or_default();
        if !before.generation.is_multiple_of(2) {
            wait();
            continue;
        }
        let segment_path = suffixed(path, ".1");
        let segment_len = fs::metadata(&segment_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let current_len = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let after = read_manifest(path)?.unwrap_or_default();
        if before != after || !after.generation.is_multiple_of(2) {
            wait();
            continue;
        }
        if after.current_start < after.retained_start
            || segment_len != after.current_start - after.retained_start
        {
            bail!("PTY rotation manifest does not match retained segments")
        }
        return Ok(LogLayout {
            retained_start: after.retained_start,
            current_start: after.current_start,
            head: after.current_start.saturating_add(current_len),
            segment_path,
        });
    }
    bail!("{PTY_ROTATION_RETRY_MESSAGE}")
}

fn open_for_read(path: &Path) -> Result<Option<fs::File>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("open {}", path.display())),
    }
}

fn file_len(file: Option<&fs::File>) -> Result<u64> {
    Ok(match file {
        Some(file) => file.metadata()?.len(),
        None => 0,
    })
}

fn read_opened_range(file: &mut fs::File, start: u64, end: u64, out: &mut Vec<u8>) -> Result<()> {
    if end <= start {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let offset = out.len();
    out.resize(offset + (end - start) as usize, 0);
    file.read_exact(&mut out[offset..])?;
    Ok(())
}

fn read_manifest(path: &Path) -> Result<Option<RotationManifest>> {
    let manifest_path = suffixed(path, ".rotation.json");
    match fs::read(&manifest_path) {
        Ok(bytes) => {
            Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                format!("parse {}", manifest_path.display())
            })?))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn write_manifest(path: &Path, manifest: &RotationManifest) -> Result<()> {
    let manifest_path = suffixed(path, ".rotation.json");
    let tmp = suffixed(path, &format!(".rotation.{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(manifest)?)?;
    fs::rename(&tmp, &manifest_path)?;
    Ok(())
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replace_file(path: &Path, bytes: &[u8]) {
        let tmp = suffixed(path, ".replace");
        fs::write(&tmp, bytes).unwrap();
        fs::rename(&tmp, path).unwrap();
    }

    #[test]
    fn logical_transcript_reads_preserve_offsets_and_utf8_through_rotation() {
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("session.pty.log");
            let transcript = Transcript::create_with_max_bytes(path.clone(), 16).expect("create");
            transcript.write(b"abcdefghij");
            transcript.write(b"klmnopqrst");

            let (retained, head) = logical_bounds(&path).expect("bounds");
            assert_eq!(head, 20, "logical head must not reset after rotation");
            assert_eq!(retained, 12);
            let full = read_logical_range(&path, retained, head).expect("retained range");
            assert_eq!(full.bytes, b"mnopqrst");
            assert!(!full.truncated);

            let stale = read_logical_range(&path, 0, head).expect("stale range");
            assert!(stale.truncated, "pre-retention read must be explicit");
            assert_eq!(stale.start, retained);
            assert_eq!(stale.bytes, b"mnopqrst");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.log");
            let transcript = Transcript::create_with_max_bytes(path.clone(), 16).unwrap();
            transcript.write(b"abcdefghijkl");
            transcript.write(b"mnop");
            let range = read_suffix(&path, 10).unwrap();
            assert_eq!((range.retained_start, range.start, range.end), (4, 6, 16));
            assert_eq!(range.bytes, b"ghijklmnop");
            assert!(!range.truncated);
            let range = read_suffix(&path, 100).unwrap();
            assert_eq!((range.start, range.end), (4, 16));
            assert_eq!(range.bytes, b"efghijklmnop");
            let plain = dir.path().join("plain.log");
            std::fs::write(&plain, "x🙂y").unwrap();
            let range = read_suffix(&plain, 3).unwrap();
            assert_eq!((range.start, range.end), (5, 6));
            assert_eq!(range.bytes, b"y");
            assert_eq!(complete_utf8_prefix(b"\xffa\xf0\x9f"), 2);
            assert_eq!(complete_utf8_prefix("🙂".as_bytes()), 4);
            assert_eq!(complete_utf8_prefix(b"\xffa"), 2);
        }

        // a rotation that lands between layout resolution and the physical open
        // used to assign the replacement files' bytes to the old offsets: four
        // bytes dropped, four repeated, and the next cursor read repeated them
        // again. the cursor is a logical offset, so the read maps it onto the
        // generation now on disk.
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("session.pty.log");
            fs::write(&path, b"efgh").unwrap();
            fs::write(suffixed(&path, ".1"), b"abcd").unwrap();
            write_manifest(
                &path,
                &RotationManifest {
                    generation: 2,
                    retained_start: 0,
                    current_start: 4,
                    pending: None,
                },
            )
            .unwrap();
            let layout = stable_layout(&path).expect("resolved generation");

            replace_file(&suffixed(&path, ".1"), b"efgh");
            replace_file(&path, b"ijkl");
            write_manifest(
                &path,
                &RotationManifest {
                    generation: 4,
                    retained_start: 4,
                    current_start: 8,
                    pending: None,
                },
            )
            .unwrap();

            let torn = layout
                .read_range(&path, 0, 8)
                .expect("logical cursor re-resolves");
            assert_ne!(
                torn.bytes, b"efghijkl",
                "replacement bytes must not take the old offsets"
            );
            assert!(
                torn.truncated,
                "bytes before the new retained start are gone"
            );
            assert_eq!(torn.bytes, b"efgh");
            assert_eq!(
                (torn.start, torn.end, torn.retained_start, torn.head),
                (4, 8, 4, 12)
            );

            let next = stable_layout(&path)
                .unwrap()
                .read_range(&path, torn.end, 12)
                .unwrap();
            assert_eq!(next.bytes, b"ijkl");
            assert!(!next.truncated);
            assert_eq!((next.start, next.end), (8, 12));
        }

        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("session.pty.log");
            std::fs::write(&path, b"abcdefgh").unwrap();
            // rotation in progress: an odd generation.
            write_manifest(
                &path,
                &RotationManifest {
                    generation: 1,
                    retained_start: 0,
                    current_start: 0,
                    pending: Some(RotationBoundary {
                        retained_start: 0,
                        current_start: 0,
                    }),
                },
            )
            .unwrap();
            // the writer settles the manifest on the reader's first wait, so the
            // read must have seen the rotation in progress and waited it out.
            let mut waits = 0;
            let layout = stable_layout_waiting(&path, || {
                waits += 1;
                write_manifest(
                    &path,
                    &RotationManifest {
                        generation: 2,
                        retained_start: 0,
                        current_start: 0,
                        pending: None,
                    },
                )
                .unwrap();
            })
            .expect("read waits out rotation");
            assert_eq!(waits, 1);
            let (retained, head) = (layout.retained_start, layout.head);
            assert_eq!((retained, head), (0, 8));
        }
    }
}
