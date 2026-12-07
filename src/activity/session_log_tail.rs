//! shared tail machinery for harness transports that follow an on-disk session log.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::ActivitySink;
use super::native_log_claim;

const EMPTY_DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const TAIL_INTERVAL: Duration = Duration::from_millis(150);

/// A stoppable background thread; `shutdown` joins it after the loop sees the flag.
pub(super) struct TailThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TailThread {
    pub(super) fn spawn(
        name: &str,
        run: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || run(thread_stop))
            .with_context(|| format!("failed to spawn {name} tailer"))?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    pub(super) fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Per-harness decoding of complete log lines into activity events.
pub(super) trait LogDecoder: Send + 'static {
    fn native_session_id(&self) -> Option<&str>;
    fn decode_line(&mut self, session_id: &str, line: &str, sink: &ActivitySink);
    fn close_open_turn(&mut self, sink: &ActivitySink);
}

pub(super) struct SessionLogStart {
    pub session_id: String,
    pub sessions_dir: PathBuf,
    pub cwd: PathBuf,
    pub resume_native_id: Option<String>,
    pub existing_dirs: HashSet<PathBuf>,
}

pub(super) type SelectLog =
    fn(&str, &Path, &Path, Option<&str>, &mut HashSet<PathBuf>) -> Option<PathBuf>;

/// Discover this session's log under `sessions_dir`, then tail it until stopped.
pub(super) fn spawn_discovered_tail<D: LogDecoder>(
    harness: &'static str,
    claim_directory: &'static str,
    start: SessionLogStart,
    mut decoder: D,
    select: SelectLog,
    sink: ActivitySink,
) -> Result<TailThread> {
    TailThread::spawn(&format!("{harness}-session-log"), move |stop| {
        let SessionLogStart {
            session_id,
            sessions_dir,
            cwd,
            resume_native_id,
            mut existing_dirs,
        } = start;
        let mut selected_path: Option<PathBuf> = None;
        let mut offset = 0_u64;
        let mut next_scan = Instant::now();
        let mut bound_native_id = false;

        while !stop.load(Ordering::SeqCst) {
            if selected_path.is_none() && Instant::now() >= next_scan {
                selected_path = select(
                    &session_id,
                    &sessions_dir,
                    &cwd,
                    resume_native_id.as_deref(),
                    &mut existing_dirs,
                );
                if let Some(path) = &selected_path {
                    if resume_native_id.is_some() {
                        offset = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
                    }
                    let _ =
                        crate::artifacts::register_provider_raw_file(&session_id, harness, path);
                }
                next_scan = Instant::now()
                    + if selected_path.is_some() {
                        TAIL_INTERVAL
                    } else if existing_dirs.is_empty() {
                        EMPTY_DISCOVERY_INTERVAL
                    } else {
                        DISCOVERY_INTERVAL
                    };
            }
            if let Some(path) = &selected_path {
                read_new_lines(&session_id, path, &mut offset, &mut decoder, &sink);
                if !bound_native_id && let Some(native_id) = decoder.native_session_id() {
                    bind_native_session(&session_id, native_id);
                    bound_native_id = true;
                }
            }
            thread::sleep(if selected_path.is_some() {
                TAIL_INTERVAL
            } else {
                DISCOVERY_INTERVAL
            });
        }

        if let Some(path) = &selected_path {
            read_new_lines(&session_id, path, &mut offset, &mut decoder, &sink);
            native_log_claim::release(claim_directory, path, &session_id);
        }
        decoder.close_open_turn(&sink);
    })
}

pub(super) fn read_new_lines(
    session_id: &str,
    path: &Path,
    offset: &mut u64,
    decoder: &mut impl LogDecoder,
    sink: &ActivitySink,
) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    if metadata.len() < *offset {
        *offset = 0;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(read) = reader.read_line(&mut line) else {
            return;
        };
        if read == 0 || !line.ends_with('\n') {
            return;
        }
        *offset += read as u64;
        decoder.decode_line(session_id, &line, sink);
    }
}

pub(super) fn bind_native_session(session_id: &str, native_id: &str) {
    let _ = crate::session::mutate_record(session_id, |record| {
        record.harness_session_id = Some(native_id.to_string());
    });
}

/// The harness home from provider env, then process env, then `~/<default_relative>`.
pub(super) fn harness_home(
    provider_env: &std::collections::BTreeMap<String, String>,
    env_names: [&str; 2],
    default_relative: &str,
) -> PathBuf {
    provider_env
        .get(env_names[0])
        .or_else(|| provider_env.get(env_names[1]))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(env_names[0]).map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(default_relative)))
        .unwrap_or_else(|| PathBuf::from(default_relative))
}
