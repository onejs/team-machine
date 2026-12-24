//! disk inventory is produced once in background; report reads never scan.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ROOTS: usize = 1024;
const MAX_TEMP_ROOTS: usize = 128;
const MAX_WORKTREE_ROOTS: usize = 64;
const MAX_DYNAMIC_DERIVED: usize = 16;
const MAX_VOLUME_ROOTS: usize = 128;

const EXPLICIT_SCAN_BUDGET: Duration = Duration::from_secs(30);
const EXPLICIT_PREP_BUDGET: Duration = Duration::from_secs(5);
/// one huge root must never starve the rest: every planned root gets a fresh entry allowance and
/// its own time bound. the wall-clock deadline bounds large roots; an entry cap would stretch a
/// generation across hours of rest periods.
const PER_LARGE_ROOT_ENTRIES: usize = usize::MAX;
const EXPLICIT_LARGE_ROOT_BUDGET: Duration = Duration::from_secs(8);
const PER_TEMP_ROOT_ENTRIES: usize = 8_000;
const EXPLICIT_TEMP_ROOT_BUDGET: Duration = Duration::from_secs(3);
const GROWTH_TOP_N: usize = 10;
/// a walk also sizes each folder this many levels beneath its root, and reports those of at least
/// the floor. the open subtotals are kept only while a folder's subtree is still being walked.
const DETAIL_DEPTH: usize = 3;
const DETAIL_FLOOR_BYTES: u64 = if cfg!(test) { 0 } else { 1 << 30 };
const MAX_DETAILS: usize = 1024;
const MAX_DETAIL_AGE_MS: u64 = 24 * 60 * 60 * 1000;
/// a loose file this large keeps its own row when its directory is split.
const LOOSE_FILE_BYTES: u64 = 1 << 30;
/// resumable traversal lets a root larger than one pass budget finish across generations. pause
/// state is per root and bounded; anything over a cap is discarded. every planned root keeps its
/// own pause state at once: a file holding fewer roots than the plan evicts each root's progress
/// before its next turn, and large roots restart from zero forever. older checkpoints do not date
/// their accumulated bytes.
const PROGRESS_VERSION: u32 = 6;
const MAX_PROGRESS_PENDING: usize = 10_000;
/// a hard-linked file's share of its allocation accumulates in 1/2^16 bytes and rounds once,
/// after the walk, so many small shares do not each lose their fraction.
const SHARE_BITS: u32 = 16;
const MAX_FRONTIER_BYTES: usize = 64 * 1024;
// parked listings can fill the frontier by themselves; stage a bounded batch anyway so a wide
// listing is not reopened once per remaining file.
const MIN_STAGED_BATCH: usize = 128;
/// staging can cross its threshold by one directory-entry name and then
/// park the listing's directory. each path uses at most six JSON bytes per
/// input byte; the kernel directory-entry storage bounds the appended name.
const MAX_DIRECTORY_NAME_BYTES: usize = std::mem::size_of::<libc::dirent>();
const MAX_STAGED_PATH_BYTES: usize = 6 * (libc::PATH_MAX as usize + MAX_DIRECTORY_NAME_BYTES) + 3;
const MAX_PARKED_PATH_BYTES: usize = 6 * libc::PATH_MAX as usize + 3;
/// replacing staged directories with parked listings adds this overhead
/// without staging another child. the frontier may already be full, so
/// siblings can accumulate it up to the existing parked-listing count cap.
const RELIST_FRONTIER_OVERHEAD_BYTES: usize = b"{\"dir\":\"\",\"mtime\":[18446744073709551615,4294967295],\"skip\":18446744073709551615,\"counted\":[18446744073709551615,18446744073709551615]},".len();
const MAX_RELIST_GROWTH_BYTES: usize = MAX_PROGRESS_PENDING * RELIST_FRONTIER_OVERHEAD_BYTES;
const MAX_ROOT_FIELDS_BYTES: usize = b"{\"started_at_ms\":18446744073709551615,\"path\":\"\",\"root_dev\":18446744073709551615,\"root_ino\":18446744073709551615,\"bytes\":18446744073709551615,\"pending\":[],\"relist\":[],\"shared\":18446744073709551615,\"updated_at_ms\":18446744073709551615},".len();
const PROGRESS_RESERVE_BYTES: usize = b"{\"version\":4294967295,\"roots\":[]}".len();
/// the staged threshold, its reserved batch and parked directory, all listing
/// conversions, and the independent root path.
const MAX_ROOT_PROGRESS_BYTES: usize = MAX_FRONTIER_BYTES
    + MIN_STAGED_BATCH * MAX_STAGED_PATH_BYTES
    + MAX_PARKED_PATH_BYTES
    + MAX_RELIST_GROWTH_BYTES
    + MAX_ROOT_FIELDS_BYTES
    + 6 * libc::PATH_MAX as usize;
// a walk sliced across passes can run for days on a large host (beast2), so only a checkpoint
// no pass has advanced for a day is abandoned: its visited bytes may describe deleted content.
const MAX_CHECKPOINT_IDLE_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_PROGRESS_ROOTS: usize = MAX_ROOTS;
const MAX_PROGRESS_BYTES: u64 =
    (MAX_PROGRESS_ROOTS * MAX_ROOT_PROGRESS_BYTES + PROGRESS_RESERVE_BYTES) as u64;

/// static large roots behind `tm machine disk report`, from engine `disk.cache_roots`
/// (HOME-relative; an absolute entry is used as-is). worktree registry roots, the trash root,
/// abandoned sidecar homes and per-process temporary children join these at refresh time. empty
/// configuration inventories no static roots.
pub(crate) fn configured_cache_relatives() -> Vec<String> {
    crate::config_engine::runtime_global_engine()
        .map(|engine| engine.disk.cache_roots.clone())
        .unwrap_or_default()
}

fn configured_inventory() -> Option<crate::config_engine::DiskInventorySettings> {
    crate::config_engine::runtime_global_engine()
        .ok()?
        .disk
        .inventory
        .clone()
}

/// absent rests two minutes so incomplete inventories cannot run continuously. a machine that
/// opts into a quiet rest uses it only while its I/O is quiet.
fn configured_refresh_rest() -> Duration {
    let fleet = crate::config_engine::runtime_global_engine()
        .ok()
        .and_then(|engine| engine.disk.refresh_rest_secs)
        .unwrap_or(120);
    let quiet = crate::windows::configured_local_policy()
        .ok()
        .and_then(|policy| policy.inventory_quiet_rest_secs);
    // linux reads io pressure. macos has none, so idle there means no heavy grant and no transfer turn.
    let idle = quiet.is_some()
        && if cfg!(target_os = "linux") {
            fs::read_to_string("/proc/pressure/io")
                .ok()
                .and_then(|psi| io_full_avg60(&psi))
                .is_some_and(|full| full < QUIET_IO_FULL_AVG60)
        } else {
            !heavy_work_held() && !transfer_active()
        };
    Duration::from_secs(inventory_rest_secs(fleet, quiet, idle))
}

/// every task stalled on I/O, as a share of the last minute; at 5% the disk is already contended.
const QUIET_IO_FULL_AVG60: f64 = 5.0;

fn inventory_rest_secs(fleet: u64, quiet: Option<u64>, idle: bool) -> u64 {
    quiet.filter(|_| idle).unwrap_or(fleet)
}

fn io_full_avg60(psi: &str) -> Option<f64> {
    psi.lines()
        .find_map(|line| line.strip_prefix("full "))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("avg60="))?
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum DiskCommand {
    #[command(
        about = "Read cached inventory and live volume capacity without scanning or refreshing"
    )]
    Report {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Request a bounded background inventory even when the cache is fresh")]
    Refresh {
        #[arg(
            long,
            help = "Wait for the background pass and report its success or failure"
        )]
        wait: bool,
    },
    #[command(about = "Measure selected roots with bounded, resumable progress")]
    Measure {
        #[arg(required = true, num_args = 1..)]
        paths: Vec<PathBuf>,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=300), help = "Time allowance per root, including worker startup and checkpoint writes")]
        seconds: u64,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..), help = "Total command budget, including child discovery; unvisited roots remain explicitly deferred")]
        total_seconds: Option<u64>,
        #[arg(long, help = "Measure each immediate child of the supplied roots")]
        children: bool,
        #[arg(
            long,
            help = "Wait for another scoped writer within the same root and total budgets"
        )]
        wait: bool,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..), help = "Pace traversal steps per second with inherited disk I/O priority and lowest CPU priority; metadata scans can slow other agents") ]
        steps_per_second: Option<u32>,
        #[arg(long, hide = true)]
        worker: bool,
    },
}

pub fn run(command: DiskCommand) -> Result<i32> {
    match command {
        DiskCommand::Measure {
            paths,
            seconds,
            total_seconds,
            children,
            wait,
            steps_per_second,
            worker,
        } => {
            if worker {
                if let Err(error) =
                    measure_scoped(&paths, seconds, children, wait, steps_per_second)
                {
                    scoped_message(ScopedMessage::Error(format!("{error:#}")))?;
                    return Ok(1);
                }
            } else {
                supervise_measurements(
                    &paths,
                    seconds,
                    children,
                    total_seconds,
                    wait,
                    steps_per_second,
                )?;
            }
        }
        DiskCommand::Refresh { wait } => {
            schedule_explicit_refresh(wait)?;
            if wait {
                println!(
                    "inventory refresh completed; read `tm machine disk report` for measured roots"
                );
            } else {
                println!(
                    "background inventory requested; read `tm machine disk report` for cache freshness"
                );
            }
        }
        DiskCommand::Report { json } => {
            let report = read()?;
            let now = crate::events::now_ms();
            if json {
                let mut value = serde_json::to_value(&report)?;
                value["freshness"] = serde_json::json!(report.freshness(now));
                println!("{}", serde_json::to_string(&value)?);
            } else {
                println!(
                    "disk cache: {} generated_at_ms={:?}",
                    report.freshness(now),
                    report.generated_at_ms
                );
                println!(
                    "volume free: {} (live)",
                    report
                        .volume_free_bytes
                        .map(crate::session_resources::format_size_bytes)
                        .unwrap_or_else(|| "unknown".into())
                );
                let size = |bytes: Option<u64>| {
                    bytes
                        .map(crate::session_resources::format_size_bytes)
                        .unwrap_or_else(|| "unknown".into())
                };
                for volume in &report.volumes {
                    println!(
                        "volume free: {} (live) {}; attributed storage {} in complete top-level directories of {} used",
                        size(volume.free_bytes),
                        volume.path.display(),
                        size(volume.accounted_bytes),
                        size(volume.used_bytes),
                    );
                }
                println!(
                    "attributed storage: {} in complete disjoint roots; volume used: {} (live); unaccounted: {}",
                    report
                        .accounted_bytes
                        .map(crate::session_resources::format_size_bytes)
                        .unwrap_or_else(|| "unknown".into()),
                    report
                        .volume_used_bytes
                        .map(crate::session_resources::format_size_bytes)
                        .unwrap_or_else(|| "unknown".into()),
                    report
                        .volume_used_bytes
                        .zip(report.accounted_bytes)
                        .map(
                            |(used, accounted)| crate::session_resources::format_size_bytes(
                                used.saturating_sub(accounted)
                            )
                        )
                        .unwrap_or_else(|| "unknown".into()),
                );
                let mut rows: Vec<_> = report.rows.iter().collect();
                rows.sort_by_key(|row| {
                    std::cmp::Reverse(row.bytes.max(row.partial_bytes).unwrap_or(0))
                });
                for row in rows {
                    println!(
                        "{} {} observed_at_ms={} {}{} owner={} owner_live={}{}{}",
                        row.bytes
                            .map(crate::session_resources::format_size_bytes)
                            .unwrap_or_else(|| "unknown".into()),
                        row.status,
                        row.observed_at_ms,
                        row.path.display(),
                        row.via
                            .as_deref()
                            .map(|via| format!(" via={}", via.display()))
                            .unwrap_or_default(),
                        row.owner.as_deref().unwrap_or("unknown"),
                        match row.owner_live {
                            Some(true) => "true",
                            Some(false) => "false",
                            None => "unknown",
                        },
                        row.partial_bytes
                            .map(|bytes| format!(
                                " scanned={} (partial, visited_at_ms={})",
                                crate::session_resources::format_size_bytes(bytes),
                                row.visited_at_ms
                            ))
                            .unwrap_or_default(),
                        row.delta_bytes
                            .filter(|delta| *delta != 0)
                            .map(|delta| {
                                let sign = if delta < 0 { "-" } else { "+" };
                                format!(
                                    " delta={sign}{}",
                                    crate::session_resources::format_size_bytes(
                                        delta.unsigned_abs()
                                    )
                                )
                            })
                            .unwrap_or_default()
                    );
                }
                print_growth(&report);
                println!(
                    "scanned bytes are partial inventory, never complete sizes; owner_live is sampled at cache generation; sizes are attributed storage (a hard-linked file's allocation splits across its links), not recoverable bytes; refresh: tm machine disk refresh"
                );
            }
        }
    }
    Ok(0)
}

#[derive(Clone, Serialize, Deserialize)]
struct ScopedRow {
    #[serde(flatten)]
    row: DiskRow,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ScopedReport {
    generated_at_ms: u64,
    rows: Vec<ScopedRow>,
    refresh_pending: bool,
    resumable_paths: Vec<PathBuf>,
    measurement: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    roots: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct ScopedRequest {
    deadline_at_ms: u64,
    report: ScopedReport,
}

#[derive(Serialize, Deserialize)]
enum ScopedMessage {
    Phase(String),
    Report(ScopedReport),
    Error(String),
}

fn supervise_measurements(
    paths: &[PathBuf],
    seconds: u64,
    children: bool,
    total_seconds: Option<u64>,
    wait: bool,
    steps_per_second: Option<u32>,
) -> Result<()> {
    if paths.len() > MAX_ROOTS {
        bail!("select at most {MAX_ROOTS} scoped roots");
    }
    let mut report = ScopedReport {
        generated_at_ms: crate::events::now_ms(),
        rows: Vec::new(),
        refresh_pending: false,
        resumable_paths: Vec::new(),
        measurement: "same-filesystem allocated bytes; hard links counted once per root; APFS clones may share extents; not a reclamation estimate".into(),
        roots: Vec::new(),
    };
    if let Some(rate) = steps_per_second {
        report.measurement.push_str(&format!(
            "; traversal paced at {rate} steps/s with inherited disk I/O priority"
        ));
    }
    let mut roots = paths.to_vec();
    let deadline = total_seconds
        .map(|seconds| {
            Instant::now()
                .checked_add(Duration::from_secs(seconds))
                .context("total measurement budget exceeds supported clock range")
        })
        .transpose()?;
    if children {
        roots.clear();
        for path in paths {
            report = scoped_child(
                path,
                seconds,
                true,
                wait,
                &report,
                deadline,
                steps_per_second,
            )?;
            roots.append(&mut report.roots);
            if roots.len() > MAX_ROOTS {
                bail!("select at most {MAX_ROOTS} scoped roots");
            }
        }
    }
    roots.sort();
    roots.dedup();
    for path in roots {
        report = scoped_child(
            &path,
            seconds,
            false,
            wait,
            &report,
            deadline,
            steps_per_second,
        )?;
    }
    report.generated_at_ms = crate::events::now_ms();
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn scoped_phase(phase: &str) -> Result<()> {
    scoped_message(ScopedMessage::Phase(phase.into()))
}

fn scoped_message(message: ScopedMessage) -> Result<()> {
    println!("{}", serde_json::to_string(&message)?);
    // pipes are block buffered; the supervisor needs the last phase even while the next native call
    // is blocked.
    std::io::stdout().flush()?;
    Ok(())
}

fn scoped_child(
    path: &Path,
    seconds: u64,
    children: bool,
    wait: bool,
    previous: &ScopedReport,
    command_deadline: Option<Instant>,
    steps_per_second: Option<u32>,
) -> Result<ScopedReport> {
    let allowance = command_deadline.map_or(Duration::from_secs(seconds), |deadline| {
        Duration::from_secs(seconds).min(deadline.saturating_duration_since(Instant::now()))
    });
    if allowance.is_zero() {
        let mut report = previous.clone();
        report.rows.push(ScopedRow {
            row: blank_row(path),
            reason: Some("total command budget exhausted; deferred without traversal".into()),
        });
        report.refresh_pending = true;
        report.roots.clear();
        return Ok(report);
    }
    let seconds = allowance.as_secs() + u64::from(allowance.subsec_nanos() > 0);
    let deadline_at_ms = crate::events::now_ms().saturating_add(allowance.as_millis() as u64);
    let deadline = Instant::now() + allowance + Duration::from_millis(250);
    let mut command = if steps_per_second.is_some() {
        let mut command = Command::new("nice");
        command.args(["-n", "20"]);
        command
    } else {
        background_command()
    };
    command.arg(std::env::current_exe()?).args([
        "machine",
        "disk",
        "measure",
        "--worker",
        "--seconds",
        &seconds.to_string(),
    ]);
    if let Some(rate) = steps_per_second {
        command.arg("--steps-per-second").arg(rate.to_string());
    }
    if children {
        command.arg("--children");
    }
    if wait {
        command.arg("--wait");
    }
    let mut child = command
        .arg("--")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("scoped worker stdin")?;
    let output = child.stdout.take().context("scoped worker stdout")?;
    let request = serde_json::to_vec(&ScopedRequest {
        deadline_at_ms,
        report: previous.clone(),
    })?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if input.write_all(&request).is_err() {
            return;
        }
        drop(input);
        for line in std::io::BufReader::new(output).lines() {
            let message = line
                .map_err(anyhow::Error::from)
                .and_then(|line| serde_json::from_str::<ScopedMessage>(&line).map_err(Into::into));
            if send.send(message).is_err() {
                break;
            }
        }
    });
    let mut phase = "worker startup".to_string();
    let mut completed = None;
    let mut failure = None;
    while let Ok(message) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        match message {
            Ok(ScopedMessage::Phase(next)) => phase = next,
            Ok(ScopedMessage::Report(report)) => {
                completed = Some(report);
                break;
            }
            Ok(ScopedMessage::Error(error)) => {
                failure = Some(error);
                break;
            }
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        }
    }
    if completed.is_none() {
        // kill only the exact disposable worker we spawned; never wait on an uninterruptible
        // filesystem operation on the caller's thread.
        let _ = child.kill();
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    if let Some(report) = completed {
        return Ok(report);
    }
    let mut report = previous.clone();
    let mut row = blank_row(path);
    row.visited_at_ms = crate::events::now_ms();
    report.rows.push(ScopedRow {
        row,
        reason: Some(format!(
            "{} during {phase}; total unknown",
            failure.unwrap_or_else(|| "worker deadline or exit".into())
        )),
    });
    report.roots.clear();
    Ok(report)
}

fn measure_scoped(
    paths: &[PathBuf],
    seconds: u64,
    children: bool,
    wait: bool,
    steps_per_second: Option<u32>,
) -> Result<()> {
    let request: ScopedRequest = serde_json::from_reader(std::io::stdin().lock())?;
    let allowance = Duration::from_millis(
        request
            .deadline_at_ms
            .saturating_sub(crate::events::now_ms()),
    );
    let deadline = Instant::now() + allowance;
    let mut report = request.report;
    let path = &paths[0];
    scoped_phase("path resolution")?;
    let path = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) => {
            let mut row = blank_row(path);
            if error.kind() == std::io::ErrorKind::NotFound {
                row.status = "absent".into();
            }
            report.rows.push(ScopedRow {
                row,
                reason: Some(error.to_string()),
            });
            scoped_message(ScopedMessage::Report(report))?;
            return Ok(());
        }
    };
    if children {
        scoped_phase("child listing")?;
        let listing = top_level_roots(&path);
        report.roots = listing.roots;
        if !listing.complete {
            report.rows.push(ScopedRow {
                row: blank_row(&path),
                reason: Some(
                    "incomplete child listing; listed children measured separately".into(),
                ),
            });
        }
        scoped_message(ScopedMessage::Report(report))?;
        return Ok(());
    }
    scoped_phase("measurement lock")?;
    let state = crate::paths::state_dir()?;
    let lock = MaintenanceLock::lock(
        &state.join(MEASURE_LOCK),
        libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB },
    )?;
    let reason = if lock.is_none() {
        Some("disk measurement lock busy")
    } else {
        scoped_phase("quiet window check")?;
        crate::windows::quiet_held().then_some("quiet window active")
    };
    if let Some(reason) = reason {
        report.rows.push(ScopedRow {
            row: blank_row(&path),
            reason: Some(reason.into()),
        });
        scoped_message(ScopedMessage::Report(report))?;
        return Ok(());
    }
    scoped_phase("checkpoint read")?;
    // one checkpoint per root: a shared file made every scoped call rewrite every other root's
    // frontier (~29 MB per call on a busy host).
    let _ = fs::remove_file(state.join("disk-measure-progress.json"));
    let progress_dir = state.join("disk-measure-progress");
    let progress_path = progress_dir.join(format!(
        "{}.json",
        &crate::federation::sha256_hex(path.to_string_lossy().as_bytes())[..32]
    ));
    let resume = read_progress_at(&progress_path)
        .roots
        .into_iter()
        .chain(read_progress_at(&self::progress_path()?).roots)
        .find(|root| root.path == path);
    let pace = match steps_per_second {
        Some(rate) => Some(ScanPace::new(rate, false)),
        None => external_pace()
            .filter(|_| {
                std::env::var_os("HOME")
                    .and_then(|home| fs::metadata(home).ok())
                    .is_some_and(|home| on_other_volume(&path, home.dev()))
            })
            .map(|rate| ScanPace::new(rate, shares_heavy_volume(&path, heavy_job_dev()))),
    };
    yield_while_scanning(
        crate::windows::quiet_held,
        pace.as_ref().is_some_and(|pace| pace.shares_heavy_volume),
    );
    scoped_phase("filesystem traversal")?;
    let mut budget = ScanBudget {
        // checkpoint reads consume the worker allowance; leave time to serialize a large frontier
        // before the supervisor kills it.
        deadline: deadline - (Duration::from_secs(seconds) / 10).min(allowance),
        remaining: usize::MAX,
        pace,
    };
    let (mut row, paused, _) =
        measure_resumable(&path, &mut budget, resume.as_ref(), crate::events::now_ms());
    row.visited_at_ms = crate::events::now_ms();
    report.rows.push(ScopedRow { row, reason: None });
    report.generated_at_ms = crate::events::now_ms();
    scoped_phase("checkpoint write")?;
    match paused.filter(root_progress_fits) {
        Some(paused) => {
            report.refresh_pending = true;
            report.resumable_paths.push(path);
            let saved = DiskProgress {
                version: PROGRESS_VERSION,
                roots: vec![paused],
                generation_started_at_ms: None,
            };
            crate::paths::atomic_write_private(&progress_path, &serde_json::to_vec(&saved)?)?;
            evict_oldest_checkpoints(&progress_dir, MAX_PROGRESS_ROOTS);
        }
        None => match fs::remove_file(&progress_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove scoped checkpoint"),
        },
    }
    crate::paths::atomic_write_private(&scoped_cache_path()?, &serde_json::to_vec(&report)?)?;
    drop(lock);
    scoped_message(ScopedMessage::Report(report))?;
    Ok(())
}

fn evict_oldest_checkpoints(dir: &Path, limit: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .collect();
    if files.len() <= limit {
        return;
    }
    files.sort();
    for (_, path) in &files[..files.len() - limit] {
        let _ = fs::remove_file(path);
    }
}

fn previous_sizes(report: &DiskReport) -> HashMap<PathBuf, u64> {
    report
        .rows
        .iter()
        .filter(|row| matches!(row.status.as_str(), "complete" | "incomplete"))
        .filter_map(|row| row.bytes.map(|bytes| (row.path.clone(), bytes)))
        .collect()
}

fn fastest_growers(report: &DiskReport) -> Vec<&DiskRow> {
    let mut growers: Vec<&DiskRow> = report
        .rows
        .iter()
        .filter(|row| row.delta_bytes.is_some_and(|delta| delta > 0))
        .collect();
    growers.sort_by_key(|row| std::cmp::Reverse(row.delta_bytes.unwrap_or(0)));
    growers.truncate(GROWTH_TOP_N);
    growers
}

fn print_growth(report: &DiskReport) {
    let Some(previous) = report.previous_generated_at_ms else {
        println!("growth: no prior report to compare");
        return;
    };
    let growers = fastest_growers(report);
    if growers.is_empty() {
        println!(
            "growth: no measured growth between complete observations; previous report generated_at_ms={previous}"
        );
        return;
    }
    println!(
        "fastest-growing between complete observations; previous report generated_at_ms={previous}:"
    );
    for row in growers {
        let delta = row.delta_bytes.unwrap_or(0);
        println!(
            "+{} {} ({} -> {})",
            crate::session_resources::format_size_bytes(delta as u64),
            row.path.display(),
            row.previous_bytes
                .map(crate::session_resources::format_size_bytes)
                .unwrap_or_else(|| "unknown".into()),
            row.bytes
                .map(crate::session_resources::format_size_bytes)
                .unwrap_or_else(|| "unknown".into()),
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskRow {
    pub path: PathBuf,
    /// when `bytes` were measured. an incomplete row carrying an
    /// earlier complete size keeps that measurement's time, however often
    /// the root has been visited since.
    pub observed_at_ms: u64,
    /// when the scheduler last gave this root a turn, whether or not the
    /// scan completed. the pass visits the least recently visited roots
    /// first; zero means never visited.
    #[serde(default)]
    pub visited_at_ms: u64,
    /// attributed storage: allocated blocks, with each hard-linked file's allocation split evenly
    /// across its links. not the space removing the root would recover.
    pub bytes: Option<u64>,
    /// allocated blocks counted so far in an interrupted scan, at
    /// `visited_at_ms`. informational only: never a complete size or a
    /// cleanup premise, and concurrent writes can change counted files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_bytes: Option<u64>,
    pub status: String,
    /// the configured path when it reached `path` through a symlink.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<PathBuf>,
    /// owning session id for managed worktree roots or uniquely tokenized
    /// temporary output roots; a worktree without a current record keeps
    /// its last registry owner. absent when ownership is missing or ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// control-socket reachability sampled by the producer for this owner.
    /// a missing owner record stays unknown, including historical owners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_live: Option<bool>,
    /// size at the prior complete observation, including a size carried
    /// through an interrupted scan. unknown when either side is unmeasured:
    /// never zero, never a partial sum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_bytes: Option<u64>,
    /// current minus previous in bytes. negative when the root shrank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_bytes: Option<i64>,
    /// why an incomplete walk restarted: `root-changed` when the root's own listing changed
    /// between passes (a local restart of a churning root restarts the whole root), or
    /// `frontier-cap` when parked listings outgrew the checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruption: Option<String>,
    /// this complete walk sized every folder within reach, so one absent from `details` is small.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folders_known: bool,
}

/// large folders beneath the measured roots, sized by the same walks. never accounting, growth or
/// a cleanup premise. a complete root with `folders_known` holds no other folder within
/// `depth` levels that reached `floor_bytes`, unless `truncated`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DiskDetails {
    pub depth: usize,
    pub floor_bytes: u64,
    pub truncated: bool,
    pub rows: Vec<DiskRow>,
}

impl DiskDetails {
    /// keep earlier folders until they age out, are measured again, or their root completes a later
    /// walk without them.
    fn merge(previous: Vec<DiskRow>, walked: Vec<DiskRow>, roots: &[DiskRow], now: u64) -> Self {
        let roots: HashMap<&Path, &DiskRow> =
            roots.iter().map(|row| (row.path.as_path(), row)).collect();
        let mut folders: HashMap<PathBuf, DiskRow> = previous
            .into_iter()
            .filter(|row| now.saturating_sub(row.observed_at_ms) < MAX_DETAIL_AGE_MS)
            .filter(|row| {
                !row.path.ancestors().skip(1).any(|above| {
                    roots.get(above).is_some_and(|root| {
                        root.status == "complete"
                            && root.folders_known
                            && root.observed_at_ms > row.observed_at_ms
                    })
                })
            })
            .map(|row| (row.path.clone(), row))
            .collect();
        for row in walked {
            let older = folders
                .get(&row.path)
                .is_some_and(|kept| kept.observed_at_ms > row.observed_at_ms);
            if !older {
                folders.insert(row.path.clone(), row);
            }
        }
        let mut rows: Vec<DiskRow> = folders
            .into_values()
            .filter(|row| !roots.contains_key(row.path.as_path()))
            .collect();
        rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        let truncated = rows.len() > MAX_DETAILS;
        rows.truncate(MAX_DETAILS);
        Self {
            depth: DETAIL_DEPTH,
            floor_bytes: DETAIL_FLOOR_BYTES,
            truncated,
            rows,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DiskReport {
    pub generated_at_ms: Option<u64>,
    /// current home-volume capacity on reads; stored generations carry an older sample.
    pub volume_free_bytes: Option<u64>,
    pub rows: Vec<DiskRow>,
    #[serde(default)]
    pub details: DiskDetails,
    /// disjoint roots for accounting; detailed cache rows can overlap them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounting_roots: Vec<PathBuf>,
    /// attributed storage summed over the complete disjoint roots. hard links split their
    /// allocation, so roots sharing a file add up to it once.
    #[serde(default)]
    pub accounted_bytes: Option<u64>,
    /// rows hold attributed storage. reports without it counted the first link of each file
    /// in full and are not carried into a new generation.
    #[serde(default)]
    pub attributed_storage: bool,
    /// live used blocks on HOME's volume, not the sum of overlapping rows.
    #[serde(default)]
    pub volume_used_bytes: Option<u64>,
    /// measured work remains; aggregate and unreadable rows never spin a producer.
    #[serde(default)]
    pub refresh_pending: bool,
    /// generation the per-row deltas compare against. absent on a first
    /// report or when the previous cache was missing or corrupt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_generated_at_ms: Option<u64>,
    /// every other volume holding a planned root, capacity refreshed live on
    /// reads like `volume_free_bytes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<VolumeFree>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeFree {
    /// mount point of the volume.
    pub path: PathBuf,
    pub free_bytes: Option<u64>,
    /// live used blocks, refreshed on reads like `free_bytes`.
    #[serde(default)]
    pub used_bytes: Option<u64>,
    /// attributed storage of the volume's complete top-level directories (a managed worktree
    /// root there counts through its measured parts), from the producer's generation.
    #[serde(default)]
    pub accounted_bytes: Option<u64>,
}

fn cache_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("disk-report.json"))
}

fn scoped_cache_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("disk-measure.json"))
}

/// no metadata traversal, subprocess, or refresh on the read path.
pub fn read() -> Result<DiskReport> {
    let mut report = read_at(&cache_path()?)?;
    report.volume_free_bytes = crate::machine::current_disk_free_bytes();
    report.volume_used_bytes =
        std::env::var_os("HOME").and_then(|home| used_bytes_at(Path::new(&home)));
    for volume in &mut report.volumes {
        volume.free_bytes = crate::machine::disk_free_bytes_at(&volume.path);
        volume.used_bytes = used_bytes_at(&volume.path);
    }
    Ok(report)
}

fn used_bytes_at(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    #[allow(clippy::useless_conversion)]
    u64::from(stat.f_blocks)
        .checked_sub(u64::from(stat.f_bfree))?
        .checked_mul(u64::from(stat.f_frsize))
}

/// sizes are attributed storage, so disjoint roots add up without counting a hard link twice.
fn accounted_bytes(rows: &[DiskRow], roots: &[PathBuf]) -> Option<u64> {
    rows.iter()
        .filter(|row| roots.contains(&row.path))
        .filter_map(|row| row.bytes)
        .try_fold(0u64, |sum, bytes| sum.checked_add(bytes))
}

fn read_cached_report<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error).context("read cached disk report"),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!("cached disk report is not an owned regular file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        bail!("cached disk report exceeds read limit");
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .context("decode cached disk report")
}

fn read_at(path: &Path) -> Result<DiskReport> {
    let report: DiskReport = read_cached_report(path)?.unwrap_or_default();
    if report.rows.len() > MAX_ROOTS || report.details.rows.len() > MAX_DETAILS {
        bail!("cached disk report exceeds row limit");
    }
    Ok(report)
}

impl DiskReport {
    pub fn freshness(&self, now: u64) -> &'static str {
        let Some(at) = self.generated_at_ms else {
            return "unknown";
        };
        match configured_inventory() {
            _ if at > now => "stale",
            None => "unknown",
            Some(policy) if now - at <= u64::from(policy.freshness_secs.get()) * 1000 => "fresh",
            Some(_) => "stale",
        }
    }
}

pub(crate) struct MaintenanceLock(File);

impl MaintenanceLock {
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        Self::lock(path, libc::LOCK_EX | libc::LOCK_NB)
    }

    fn lock(path: &Path, flags: i32) -> Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            bail!("maintenance lock is not an owned regular file");
        }
        let result = unsafe { libc::flock(file.as_raw_fd(), flags) };
        if result == 0 {
            return Ok(Some(Self(file)));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error).context("lock disk maintenance")
        }
    }

    pub fn inherit_into(&self, command: &mut Command) {
        let fd = self.0.as_raw_fd();
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_DUPFD, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

static YIELD_SCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn scan_expired(deadline: Instant) -> bool {
    Instant::now() >= deadline || YIELD_SCAN.load(std::sync::atomic::Ordering::Relaxed)
}

static HEAVY_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRANSFER_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn yield_while_scanning(should_yield: fn() -> bool, watch_heavy: bool) {
    let sample = move || {
        YIELD_SCAN.store(should_yield(), std::sync::atomic::Ordering::Relaxed);
        if watch_heavy {
            HEAVY_HELD.store(heavy_work_held(), std::sync::atomic::Ordering::Relaxed);
            TRANSFER_ACTIVE.store(transfer_active(), std::sync::atomic::Ordering::Relaxed);
        }
    };
    sample();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(250));
            sample();
        }
    });
}

fn heavy_work_held() -> bool {
    crate::windows::snapshot().is_ok_and(|state| {
        state
            .grants
            .iter()
            .any(|grant| grant.kind == crate::windows::WindowKind::Heavy && !grant.unavailable)
    })
}

/// a remote-shell transfer marks its whole volume turn with `worktree-delete.urgent.<pid>`
/// holding `transfer` (scripts/exec/remote-shell.ts).
fn transfer_active() -> bool {
    let Ok(entries) = crate::paths::state_dir().and_then(|state| Ok(fs::read_dir(state)?)) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        name.to_str()
            .and_then(|name| name.strip_prefix("worktree-delete.urgent."))
            .and_then(|pid| pid.parse().ok())
            .is_some_and(crate::session::pid_is_live)
            && fs::read(entry.path()).is_ok_and(|content| content == b"transfer")
    })
}

/// heavy jobs run on the machine's heavy data volume (home without one); unknown when that
/// directory cannot be read.
fn heavy_job_dev() -> Option<u64> {
    let policy = crate::windows::configured_local_policy().ok()?;
    let dir = policy
        .heavy_data_dir
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
    fs::metadata(dir).ok().map(|metadata| metadata.dev())
}

/// a walk shares the heavy jobs' disk when its root is on their volume; either device unknown
/// counts as shared.
fn shares_heavy_volume(path: &Path, heavy_dev: Option<u64>) -> bool {
    match (fs::symlink_metadata(path), heavy_dev) {
        (Ok(metadata), Some(dev)) => metadata.dev() == dev,
        _ => true,
    }
}

/// the configured pace for automatic walks of roots off the home volume.
fn external_pace() -> Option<u32> {
    crate::windows::configured_local_policy()
        .ok()?
        .inventory_external_steps_per_second
        .map(std::num::NonZeroU32::get)
}

fn on_other_volume(path: &Path, home_dev: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.dev() != home_dev)
}

/// inventory generations and scoped measurements share it, so one walk at a time loads a volume.
const MEASURE_LOCK: &str = "disk-measure.lock";

// a whole-host reservation needs the background scan to yield before it can start, and a volume
// maintenance hold (a required mount vanished) stops automatic walks until someone verifies it.
fn inventory_should_yield() -> bool {
    if crate::paths::state_dir().is_ok_and(|state| state.join("maintenance-volume.hold").exists()) {
        return true;
    }
    crate::windows::recover_quiet_pause();
    crate::windows::snapshot().is_ok_and(|state| {
        state.has_quiet()
            || state.pending.iter().chain(&state.grants).any(|entry| {
                entry.kind == crate::windows::WindowKind::Heavy
                    && entry.hold_cores
                    && !entry.unavailable
                    && entry.cores > 0
                    && u64::from(entry.cores) == tm_machine::machine::host_cores()
            })
    })
}

pub(crate) fn sampled_idle() -> Option<f64> {
    crate::machine::sampled_cpu_idle_percent()
}

pub fn schedule_explicit_refresh(wait: bool) -> Result<()> {
    schedule_refresh_inner(true, wait, false)
}

fn schedule_refresh_inner(force: bool, wait: bool, continuation: bool) -> Result<()> {
    let inventory = configured_inventory();
    if !force && (inventory.is_none() || (!continuation && inventory_should_yield())) {
        return Ok(());
    }
    if !continuation && !refresh_is_due(inventory.as_ref(), force) {
        return Ok(());
    }
    let mut command = background_command();
    command.arg(std::env::current_exe()?).arg("_disk-refresh");
    if force {
        command.arg("--force");
    } else if continuation {
        command.arg("--continuation");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if wait { Stdio::piped() } else { Stdio::null() });
    crate::process_env::isolate_descriptors(&mut command)?;
    let child = command.spawn().context("start background disk inventory")?;
    if wait {
        let output = child
            .wait_with_output()
            .context("wait for disk inventory")?;
        if !output.status.success() {
            bail!(
                "background disk inventory failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    } else {
        crate::reaper::reap_detached(child);
    }
    Ok(())
}

fn refresh_is_due(
    policy: Option<&crate::config_engine::DiskInventorySettings>,
    force: bool,
) -> bool {
    if force {
        return true;
    }
    let Some(policy) = policy else { return false };
    let now = crate::events::now_ms();
    match cache_path().and_then(|path| read_at(&path)) {
        Ok(report) => report.generated_at_ms.is_none_or(|at| {
            let interval = if report.refresh_pending {
                configured_refresh_rest()
            } else {
                Duration::from_secs(policy.freshness_secs.get().into())
            };
            at > now || Duration::from_millis(now - at) >= interval
        }),
        Err(error) => {
            tracing::warn!(%error, "invalid disk cache requires background replacement");
            true
        }
    }
}

pub(crate) fn background_command() -> Command {
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("/usr/sbin/taskpolicy");
        command.args(["-b", "/usr/bin/nice", "-n", "20"]);
        command
    }
    #[cfg(not(target_os = "macos"))]
    {
        // an absolute program keeps std on posix_spawn when callers also set PATH.
        let mut command = Command::new("/usr/bin/nice");
        command.args(["-n", "20", "ionice", "-c", "3"]);
        command
    }
}

pub fn refresh(force: bool, continuation: bool) -> Result<()> {
    let policy = configured_inventory();
    if !force && policy.is_none() {
        return Ok(());
    }
    let (scan_budget, preparation_budget, large_root_budget, temporary_root_budget, discovery) =
        policy.as_ref().map_or(
            (
                EXPLICIT_SCAN_BUDGET,
                EXPLICIT_PREP_BUDGET,
                EXPLICIT_LARGE_ROOT_BUDGET,
                EXPLICIT_TEMP_ROOT_BUDGET,
                &[][..],
            ),
            |settings| {
                (
                    Duration::from_secs(settings.scan_secs.get().into()),
                    Duration::from_secs(settings.preparation_secs.get().into()),
                    Duration::from_secs(settings.large_root_secs.get().into()),
                    Duration::from_secs(settings.temporary_root_secs.get().into()),
                    settings.discover_child_directories.as_slice(),
                )
            },
        );
    // sleep in the successor, never the producer an explicit caller waits on.
    // the rest can change between the sleep and the due check (quiet to busy), so a successor runs
    // unless another pass wrote the report while it slept, which leaves it a duplicate.
    let mut spawned_after = None;
    if continuation {
        spawned_after = Some(read_at(&cache_path()?)?.generated_at_ms);
        std::thread::sleep(configured_refresh_rest());
        if !read_at(&cache_path()?)?.refresh_pending {
            return Ok(());
        }
    }
    // a pending generation outlives a yield or a scoped measurement holding the lock: the
    // successor tries again after the rest, or nothing resumes it while heavy work keeps the
    // scheduled audit from starting a pass.
    if !force && inventory_should_yield() {
        return if continuation {
            schedule_refresh_inner(false, false, true)
        } else {
            Ok(())
        };
    }
    let state = crate::paths::state_dir()?;
    let Some(_lock) = MaintenanceLock::try_acquire(&state.join(MEASURE_LOCK))? else {
        if force {
            bail!("disk inventory or measurement already running; no new refresh was performed");
        }
        return if continuation {
            schedule_refresh_inner(false, false, true)
        } else {
            Ok(())
        };
    };
    // an explicit refresh recomputes even when the cache reads fresh; the throttled recheck only
    // dedupes background children that raced while starting.
    let due = match spawned_after {
        Some(at) => read_at(&cache_path()?)?.generated_at_ms == at,
        None => refresh_is_due(policy.as_ref(), force),
    };
    if !due {
        return Ok(());
    }
    let previous = match read() {
        Ok(report) if report.attributed_storage => report,
        Ok(_) => DiskReport::default(),
        Err(error) => {
            tracing::warn!(%error, "previous disk cache unreadable: growth unknown");
            DiskReport::default()
        }
    };
    let previous_generated_at_ms = previous.generated_at_ms;
    let prior: HashMap<PathBuf, DiskRow> = previous
        .rows
        .iter()
        .map(|row| (row.path.clone(), row.clone()))
        .collect();
    let sizes = previous_sizes(&previous);
    let prior_details = previous.details.rows;
    let previous = sizes;
    let tmp_root = crate::session_resources::tmp_scan_dir();
    let TemporaryRootInventory {
        roots: temporary_roots,
        owners: temporary_owners,
        unmeasured: temporary_unmeasured,
        status: mut temporary_status,
    } = temporary_roots_for_refresh(&tmp_root);
    let home = fs::canonicalize(PathBuf::from(
        std::env::var_os("HOME").context("HOME for disk inventory")?,
    ))
    .context("resolve HOME for disk inventory")?;
    // large roots first: they carry the reclaimable GiB and must not lose their rows to temporary
    // trivia. each gets a fresh per-root budget.
    let mut plan: Vec<(PathBuf, Option<String>, usize, Duration)> = Vec::new();
    let mut root_owners: HashMap<PathBuf, String> = HashMap::new();
    let mut owner_liveness: HashMap<String, bool> = HashMap::new();
    // a configured root reached through a symlink is measured where it really lives.
    let mut via: HashMap<PathBuf, PathBuf> = HashMap::new();
    for relative in configured_cache_relatives() {
        let root = PathBuf::from(&relative);
        let root = if root.is_absolute() {
            root
        } else {
            home.join(root)
        };
        let (root, link) = real_root(root);
        if let Some(link) = link {
            via.entry(root.clone()).or_insert(link);
        }
        plan.push((root, None, PER_LARGE_ROOT_ENTRIES, large_root_budget));
    }
    for derived in discover_child_directories(&home, discovery) {
        plan.push((derived, None, PER_LARGE_ROOT_ENTRIES, large_root_budget));
    }
    let managed_root = crate::worktree_lifecycle::managed_worktree_root()
        .ok()
        .filter(|root| crate::worktree_lifecycle::is_root_responsive(root));
    if let Some(root) = &managed_root {
        for retained in [".trash", ".archive"] {
            plan.push((
                root.join(retained),
                None,
                PER_LARGE_ROOT_ENTRIES,
                large_root_budget,
            ));
        }
    }
    // managed worktree roots come only from the git-backed registry for configured projects,
    // including inactive records: a directory merely sitting under the managed container is never
    // admitted. the owner is the session whose worktree_id exactly matches; roots without a proven
    // owner are measured with ownership unknown.
    let mut trees_truncated = false;
    // the managed root's disjoint parts; a volume holding it at its top level counts these instead.
    let mut managed_parts = Vec::new();
    if let Some(managed) = managed_root {
        let machine = crate::machine::this_machine_id();
        let projects = crate::projects::configured_projects(machine.as_deref());
        let inventory = worktree_inventory_for_refresh(&managed, &projects, preparation_budget);
        managed_parts.extend([managed.join(".trash"), managed.join(".archive")]);
        for root in inventory.roots {
            managed_parts.push(root.clone());
            plan.push((root, None, PER_LARGE_ROOT_ENTRIES, large_root_budget));
        }
        root_owners.extend(inventory.owners);
        owner_liveness.extend(inventory.owner_liveness);
        trees_truncated = inventory.truncated;
    }
    // every other volume holding a root gets its top-level directories planned and its capacity
    // reported.
    let mut volumes = foreign_volumes(&home, plan.iter().map(|(path, _, _, _)| path.as_path()));
    volumes.retain(|volume| crate::worktree_lifecycle::is_root_responsive(volume));
    let managed = crate::worktree_lifecycle::managed_worktree_root().ok();
    let mut volume_roots = Vec::new();
    for volume in &volumes {
        for root in volume_top_level_dirs(volume) {
            if managed.as_ref() == Some(&root) {
                continue;
            }
            volume_roots.push(root.clone());
            plan.push((root, None, PER_LARGE_ROOT_ENTRIES, large_root_budget));
        }
    }
    for root in temporary_roots {
        let owner = temporary_owners.get(&root).cloned();
        plan.push((root, owner, PER_TEMP_ROOT_ENTRIES, temporary_root_budget));
    }
    for (path, owner) in &root_owners {
        if let Some(slot) = plan.iter_mut().find(|(planned, _, _, _)| planned == path) {
            slot.1 = Some(owner.clone());
        }
    }
    let mut unique = HashSet::new();
    plan.retain(|(path, _, _, _)| unique.insert(path.clone()));
    let scratch_children = |plan: &[(PathBuf, Option<String>, usize, Duration)]| {
        plan.iter()
            .filter(|(path, _, _, _)| path.parent() == Some(tmp_root.as_path()))
            .count()
    };
    let planned_children = scratch_children(&plan);
    plan.truncate(MAX_ROOTS.saturating_sub(2 + temporary_unmeasured.len()));
    // children the cap dropped were never measured, so the scratch total stays unknown rather than
    // summing the survivors.
    if temporary_status.is_none() && scratch_children(&plan) < planned_children {
        temporary_status = Some("truncated");
    }
    // shallow partitions expose unregistered consumers; split containers that already have detailed
    // descendants so known children converge independently of a huge sibling.
    let home_listing = top_level_roots(&home);
    let mut accounting_roots = Vec::new();
    let mut aggregates = Vec::new();
    let mut coverage_complete = home_listing.complete;
    let mut anchors = vec![tmp_root.clone(), std::env::temp_dir()];
    anchors.retain(|anchor| fs::canonicalize(anchor).is_ok_and(|real| !real.starts_with(&home)));
    let beyond_home = volume_partitions(&volume_root(&home), &home, &anchors);
    let base_roots: Vec<_> = beyond_home.into_iter().chain(home_listing.roots).collect();
    let base_count = base_roots.len();
    for (index, root) in base_roots.into_iter().enumerate() {
        if accounting_roots.len() >= MAX_ROOTS {
            coverage_complete = false;
            break;
        }
        if plan
            .iter()
            .any(|(path, _, _, _)| path != &root && path.starts_with(&root))
        {
            let (children, loose_bytes) = split_loose_files(top_level_roots(&root));
            if children.complete
                && !children.roots.is_empty()
                && accounting_roots.len() + children.roots.len() + base_count - index - 1
                    + 2 * aggregates.len()
                    + 2
                    + 3
                    + temporary_unmeasured.len()
                    + volume_roots.len()
                    <= MAX_ROOTS
            {
                plan.retain(|(path, _, _, _)| path != &root);
                accounting_roots.extend(children.roots.iter().cloned());
                aggregates.push((root, children.roots, loose_bytes));
                continue;
            }
        }
        accounting_roots.push(root);
    }
    let mut detailed = plan
        .into_iter()
        .map(|item| (item.0.clone(), item))
        .collect::<HashMap<_, _>>();
    let mut plan = Vec::new();
    let mut planned_roots = HashSet::new();
    for root in volume_roots.iter().chain(&accounting_roots) {
        if !planned_roots.insert(root) {
            continue;
        }
        plan.push(detailed.remove(root).unwrap_or_else(|| {
            (
                root.clone(),
                None,
                PER_LARGE_ROOT_ENTRIES,
                large_root_budget,
            )
        }));
    }
    let mut detailed: Vec<_> = detailed.into_values().collect();
    detailed.sort_by(|a, b| a.0.cmp(&b.0));
    plan.extend(detailed);
    plan.truncate(MAX_ROOTS.saturating_sub(3 + 2 * aggregates.len() + temporary_unmeasured.len()));
    if accounting_roots
        .iter()
        .any(|root| !plan.iter().any(|item| &item.0 == root))
    {
        coverage_complete = false;
    }
    if temporary_status.is_none() && scratch_children(&plan) < planned_children {
        temporary_status = Some("truncated");
    }
    let home_dev = fs::metadata(&home)?.dev();
    accounting_roots.retain(|root| fs::symlink_metadata(root).is_ok_and(|m| m.dev() == home_dev));
    volumes.extend(foreign_volumes(
        &home,
        plan.iter().map(|item| item.0.as_path()),
    ));
    volumes.retain(|volume| crate::worktree_lifecycle::is_root_responsive(volume));
    drop_stalled_volume_roots(&mut plan, home_dev);
    volumes.sort();
    volumes.dedup();
    let external = external_pace()
        .filter(|_| !force)
        .map(|rate| (home_dev, rate, heavy_job_dev()));
    yield_while_scanning(
        if force {
            crate::windows::quiet_active
        } else {
            inventory_should_yield
        },
        external.is_some(),
    );
    let global_deadline = Instant::now() + scan_budget;
    let old = read_progress_at(&progress_path()?);
    let generation_start = old.generation_started_at_ms;
    let old_progress: HashMap<PathBuf, RootProgress> = old
        .roots
        .into_iter()
        .map(|root| (root.path.clone(), root))
        .collect();
    let now_ms = crate::events::now_ms();
    let (mut rows, progress, walked) = measure_plan_resumable(
        &plan,
        &prior,
        global_deadline,
        &old_progress,
        generation_start,
        now_ms,
        external,
    );
    // a generation closes once every planned root has had its turn; paused roots carry progress
    // into the next. waiting for no root to be paused never closed on a busy machine.
    let generation_floor = generation_start.unwrap_or(now_ms);
    let refresh_pending = rows.iter().any(|row| row.visited_at_ms < generation_floor);
    for (root, _, bytes) in &aggregates {
        let mut loose = blank_row(&root.join("*"));
        loose.bytes = Some(*bytes);
        loose.status = "complete".into();
        loose.visited_at_ms = now_ms;
        accounting_roots.push(loose.path.clone());
        rows.push(loose);
    }
    let accounted_bytes = accounted_bytes(&rows, &accounting_roots);
    for (root, children, loose_bytes) in aggregates {
        let mut aggregate = blank_row(&root);
        let Some(root_metadata) = root_metadata(&root, &mut aggregate) else {
            rows.push(aggregate);
            continue;
        };
        let child_rows: Vec<_> = children
            .iter()
            .filter(|path| fs::symlink_metadata(path).is_ok_and(|m| m.dev() == root_metadata.dev()))
            .filter_map(|path| rows.iter().find(|row| &row.path == path))
            .collect();
        let own_bytes = fs::symlink_metadata(&root)
            .map(|m| m.blocks().saturating_mul(512))
            .unwrap_or(0)
            .saturating_add(loose_bytes);
        let total = child_rows.iter().fold(own_bytes, |total, row| {
            total.saturating_add(if row.status == "complete" {
                row.bytes.unwrap_or(0)
            } else {
                row.partial_bytes.unwrap_or(0)
            })
        });
        if child_rows.len() == children.len()
            && child_rows.iter().all(|row| row.status == "complete")
        {
            aggregate.bytes = self::accounted_bytes(&rows, &children)
                .and_then(|bytes| bytes.checked_add(own_bytes));
            aggregate.status = if aggregate.bytes.is_some() {
                "complete"
            } else {
                "unknown"
            }
            .into();
            aggregate.observed_at_ms = child_rows
                .iter()
                .map(|row| row.observed_at_ms)
                .min()
                .unwrap_or(now_ms);
        } else {
            aggregate.status = "incomplete".into();
            aggregate.partial_bytes = Some(total);
        }
        rows.push(aggregate);
    }
    if !coverage_complete {
        let mut marker = blank_row(&home);
        marker.status = "truncated".into();
        rows.push(marker);
    }
    // pause state is an optimization: a failed write only restarts large roots next pass.
    let progress_saved = match crate::paths::atomic_write_private(
        &progress_path()?,
        &serde_json::to_vec(&DiskProgress {
            version: PROGRESS_VERSION,
            roots: prune_progress(progress),
            generation_started_at_ms: refresh_pending.then(|| generation_start.unwrap_or(now_ms)),
        })?,
    ) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "disk pause state unwritten: large roots restart next pass");
            false
        }
    };
    for (path, owner, status) in temporary_unmeasured {
        rows.push(DiskRow {
            status: status.into(),
            owner,
            ..blank_row(&path)
        });
    }
    // the scratch root aggregates its measured children without a second walk; any listing gap
    // keeps it unknown, never a partial sum.
    let measured_children: Vec<&DiskRow> = rows
        .iter()
        .filter(|row| row.path.parent() == Some(tmp_root.as_path()) && row.path != tmp_root)
        .collect();
    if !rows.iter().any(|row| row.path == tmp_root)
        && temporary_status.is_none()
        && !measured_children.is_empty()
        && measured_children.iter().all(|row| row.status == "complete")
    {
        let mut total = 0u64;
        let mut overflowed = false;
        for row in &measured_children {
            match total.checked_add(row.bytes.unwrap_or(0)) {
                Some(sum) => total = sum,
                None => {
                    overflowed = true;
                    break;
                }
            }
        }
        if !overflowed {
            rows.push(DiskRow {
                bytes: Some(total),
                status: "complete".into(),
                previous_bytes: previous.get(&tmp_root).copied(),
                delta_bytes: previous
                    .get(&tmp_root)
                    .map(|prev| total as i64 - (*prev as i64)),
                ..blank_row(&tmp_root)
            });
        }
    } else if let Some(status) = temporary_status
        && !rows.iter().any(|row| row.path == tmp_root)
    {
        rows.push(DiskRow {
            status: status.into(),
            ..blank_row(&tmp_root)
        });
    }
    if trees_truncated
        && let Ok(managed) = crate::worktree_lifecycle::managed_worktree_root()
        && !rows.iter().any(|row| row.path == managed)
    {
        rows.push(DiskRow {
            status: "truncated".into(),
            ..blank_row(&managed)
        });
    }
    for row in &mut rows {
        row.via = via.get(&row.path).cloned();
        row.owner_live = row
            .owner
            .as_ref()
            .and_then(|owner| owner_liveness.get(owner).copied());
    }
    let volumes: Vec<VolumeFree> = volumes
        .into_iter()
        .map(|path| {
            let mut roots: Vec<PathBuf> = volume_roots
                .iter()
                .filter(|root| root.parent() == Some(path.as_path()))
                .cloned()
                .collect();
            if managed
                .as_ref()
                .is_some_and(|root| root.parent() == Some(path.as_path()))
            {
                roots.extend(managed_parts.iter().cloned());
            }
            VolumeFree {
                free_bytes: crate::machine::disk_free_bytes_at(&path),
                used_bytes: used_bytes_at(&path),
                accounted_bytes: self::accounted_bytes(&rows, &roots),
                path,
            }
        })
        .collect();
    let report = DiskReport {
        generated_at_ms: Some(crate::events::now_ms()),
        volume_free_bytes: crate::machine::disk_free_bytes_at(&home),
        details: DiskDetails::merge(prior_details, walked, &rows, now_ms),
        rows,
        previous_generated_at_ms,
        accounting_roots,
        accounted_bytes,
        attributed_storage: true,
        volume_used_bytes: used_bytes_at(&home),
        refresh_pending,
        volumes,
    };
    crate::paths::atomic_write_private(&cache_path()?, &serde_json::to_vec(&report)?)?;
    // the successor waits without the lock and rechecks the latest generation under lock before
    // scanning.
    drop(_lock);
    if refresh_pending && progress_saved {
        schedule_refresh_inner(false, false, true)?;
    }
    Ok(())
}

/// never follow a child symlink: its configured target has its own row and volume.
struct RootListing {
    roots: Vec<PathBuf>,
    complete: bool,
}

fn top_level_roots(home: &Path) -> RootListing {
    let mut listing = RootListing {
        roots: Vec::new(),
        complete: true,
    };
    let Ok(entries) = fs::read_dir(home) else {
        listing.complete = false;
        return listing;
    };
    for (index, entry) in entries.take(MAX_ROOTS + 1).enumerate() {
        if index == MAX_ROOTS {
            listing.complete = false;
            break;
        }
        match entry {
            Ok(entry) => match entry.file_type() {
                Ok(kind) if !kind.is_symlink() => listing.roots.push(entry.path()),
                Ok(_) => {}
                Err(_) => listing.complete = false,
            },
            Err(_) => listing.complete = false,
        }
    }
    listing.roots.sort();
    listing
}

/// plain files directly inside a split directory share one row; a huge one keeps its own, so a
/// runaway log still shows by name.
fn split_loose_files(mut listing: RootListing) -> (RootListing, u64) {
    let (mut bytes, mut shared) = (0u64, 0u64);
    listing
        .roots
        .retain(|path| match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => true,
            Ok(metadata) => {
                let allocated = metadata.blocks().saturating_mul(512);
                if allocated >= LOOSE_FILE_BYTES {
                    return true;
                }
                if metadata.nlink() > 1 {
                    shared = shared.saturating_add((allocated << SHARE_BITS) / metadata.nlink());
                } else {
                    bytes = bytes.saturating_add(allocated);
                }
                false
            }
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        });
    (listing, with_shares(bytes, shared).unwrap_or(bytes))
}

/// where home's volume is listed from. macos firmlinks expose the data
/// volume's directories beside the sealed system volume under one device,
/// so the kernel's mount name is the only root that covers each exactly once.
#[cfg(target_os = "macos")]
fn volume_root(home: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let fallback = || mount_point(home, fs::metadata(home).map(|m| m.dev()).unwrap_or(0));
    let Ok(path) = std::ffi::CString::new(home.as_os_str().as_encoded_bytes()) else {
        return fallback();
    };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
        return fallback();
    }
    let name = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes()))
}

#[cfg(not(target_os = "macos"))]
fn volume_root(home: &Path) -> PathBuf {
    mount_point(home, fs::metadata(home).map(|m| m.dev()).unwrap_or(0))
}

/// disjoint partitions of home's volume outside home, from one shallow
/// listing per ancestor of home or an anchor. an ancestor is split into its
/// children, so an anchor or an unreadable system sibling never hides the
/// rest; home itself is skipped because its own children are partitioned.
/// a volume-root child also reachable at `/<name>` (a firmlink) reports
/// under that shorter path.
fn volume_partitions(mount: &Path, home: &Path, anchors: &[PathBuf]) -> Vec<PathBuf> {
    let identity = |path: &Path| fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()));
    let Some(home_id) = identity(home) else {
        return Vec::new();
    };
    let anchor_ids: HashSet<_> = anchors
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .filter_map(|path| identity(&path))
        .collect();
    let mut ancestors = HashSet::new();
    for path in anchors
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .chain([home.to_path_buf()])
    {
        for ancestor in path.ancestors().skip(1) {
            ancestors.extend(identity(ancestor));
        }
    }
    let mut partitions = Vec::new();
    let mut pending = vec![mount.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let listing = top_level_roots(&dir);
        if !listing.complete && listing.roots.is_empty() && dir != mount {
            partitions.push(dir);
            continue;
        }
        for child in listing.roots {
            let Some(id) = identity(&child) else { continue };
            if id.0 != home_id.0 || id == home_id {
                continue;
            }
            let child = match child.file_name() {
                Some(name) if dir == mount && identity(&Path::new("/").join(name)) == Some(id) => {
                    Path::new("/").join(name)
                }
                _ => child,
            };
            if ancestors.contains(&id) && !anchor_ids.contains(&id) {
                pending.push(child);
            } else {
                partitions.push(child);
            }
        }
    }
    partitions.sort();
    partitions
}

fn discover_child_directories(home: &Path, names: &[String]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if names.is_empty() {
        return roots;
    }
    let Ok(entries) = fs::read_dir(home) else {
        return roots;
    };
    for entry in entries.flatten().take(256) {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        for name in names {
            let candidate = entry.path().join(name);
            if fs::symlink_metadata(&candidate).is_ok_and(|metadata| metadata.is_dir())
                && !roots.contains(&candidate)
            {
                roots.push(candidate);
                if roots.len() == MAX_DYNAMIC_DERIVED {
                    return roots;
                }
            }
        }
    }
    roots
}

/// where a configured root really lives, with the configured path when a
/// symlink led there. a dangling link stays as configured and reports it.
fn real_root(root: PathBuf) -> (PathBuf, Option<PathBuf>) {
    match fs::canonicalize(&root) {
        Ok(real) if real != root => (real, Some(root)),
        _ => (root, None),
    }
}

/// mount point of the volume holding `path`: its highest ancestor on the
/// same device. `path` must already be canonical.
pub(crate) fn mount_point(path: &Path, dev: u64) -> PathBuf {
    let mut mount = path.to_path_buf();
    while let Some(parent) = mount.parent() {
        match fs::metadata(parent) {
            Ok(metadata) if metadata.dev() == dev => mount = parent.to_path_buf(),
            _ => break,
        }
    }
    mount
}

/// mount points of the volumes holding `roots` other than home's, sorted.
/// one stat per root, plus an ancestor walk per newly seen device.
fn foreign_volumes<'a>(home: &Path, roots: impl Iterator<Item = &'a Path>) -> Vec<PathBuf> {
    let Ok(home_dev) = fs::metadata(home).map(|metadata| metadata.dev()) else {
        return Vec::new();
    };
    let mut seen = HashSet::from([home_dev]);
    let mut volumes = Vec::new();
    for root in roots {
        let Ok(metadata) = fs::metadata(root) else {
            continue;
        };
        if !seen.insert(metadata.dev()) {
            continue;
        }
        let Ok(real) = fs::canonicalize(root) else {
            continue;
        };
        volumes.push(mount_point(&real, metadata.dev()));
    }
    volumes.sort();
    volumes.dedup();
    volumes
}

/// removes planned roots on a non-home device whose volume fails the bounded
/// create probe. stat answers on a stalled mount, so the device is read
/// without opening anything; one probe per device decides all its roots.
fn drop_stalled_volume_roots(
    plan: &mut Vec<(PathBuf, Option<String>, usize, Duration)>,
    home_dev: u64,
) {
    let mut verdicts: HashMap<u64, bool> = HashMap::new();
    plan.retain(|(path, _, _, _)| {
        let Ok(metadata) = fs::metadata(path) else {
            return true;
        };
        let dev = metadata.dev();
        // the probe writes at the mount: a top-level directory can be read-only to its owner
        // (.DocumentRevisions-V100), which would drop a healthy volume.
        dev == home_dev
            || *verdicts.entry(dev).or_insert_with(|| {
                crate::worktree_lifecycle::is_root_responsive(&mount_point(path, dev))
            })
    });
}

/// top-level directories of a non-root volume from one shallow listing. hidden directories count
/// when this user owns them (`.scratch`, caches, worktree installs, the volume trash); the
/// system's own (Spotlight, fseventsd) belong to root. symlinks stay out.
fn volume_top_level_dirs(mount: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if mount.parent().is_none() {
        return dirs;
    }
    let Ok(entries) = fs::read_dir(mount) else {
        return dirs;
    };
    let uid = unsafe { libc::geteuid() };
    for entry in entries.take(256).flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir()
            && (metadata.uid() == uid || !entry.file_name().as_encoded_bytes().starts_with(b"."))
        {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    dirs.truncate(MAX_VOLUME_ROOTS);
    dirs
}

struct TemporaryRootInventory {
    roots: Vec<PathBuf>,
    owners: HashMap<PathBuf, String>,
    unmeasured: Vec<(PathBuf, Option<String>, &'static str)>,
    status: Option<&'static str>,
}

/// temporary output roots are immediate children of the configured scratch
/// directory. a single exact session token attributes the row; ambiguous names
/// stay ownerless. root listing and traversal remain separately bounded.
fn temporary_roots_for_refresh(root: &Path) -> TemporaryRootInventory {
    let mut inventory = TemporaryRootInventory {
        roots: Vec::new(),
        owners: HashMap::new(),
        unmeasured: Vec::new(),
        status: None,
    };
    let root_device = match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => metadata.dev(),
        Ok(metadata) if metadata.is_symlink() => {
            inventory.status = Some("symlink");
            return inventory;
        }
        Ok(_) => {
            inventory.status = Some("unknown");
            return inventory;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            inventory.status = Some("absent");
            return inventory;
        }
        Err(_) => {
            inventory.status = Some("unknown");
            return inventory;
        }
    };
    let mut entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => {
            inventory.status = Some("unknown");
            return inventory;
        }
    };
    let mut incomplete = false;
    let mut truncated = false;
    for _ in 0..MAX_TEMP_ROOTS {
        let Some(entry) = entries.next() else {
            break;
        };
        let Ok(entry) = entry else {
            incomplete = true;
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            incomplete = true;
            continue;
        };
        if file_type.is_symlink() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            inventory.unmeasured.push((
                path,
                crate::session_resources::tmp_token_owner(&name),
                "symlink",
            ));
            continue;
        }
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let owner = crate::session_resources::tmp_token_owner(&name);
        let child_metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => metadata,
            Ok(metadata) if metadata.is_symlink() => {
                inventory.unmeasured.push((path, owner, "symlink"));
                continue;
            }
            _ => {
                incomplete = true;
                continue;
            }
        };
        if child_metadata.dev() != root_device {
            inventory.unmeasured.push((path, owner, "mount"));
            continue;
        }
        if let Some(owner) = owner {
            inventory.owners.insert(path.clone(), owner);
        }
        inventory.roots.push(path);
    }
    if entries.next().is_some() {
        truncated = true;
    }
    if incomplete {
        inventory.status = Some("incomplete");
    } else if truncated {
        inventory.status = Some("truncated");
    }
    inventory
}

/// Task-worktree roots admitted for one refresh pass, with the exact session
/// owner of each root whose worktree_id matches one live record.
struct WorktreeInventory {
    roots: Vec<PathBuf>,
    owners: HashMap<PathBuf, String>,
    owner_liveness: HashMap<String, bool>,
    truncated: bool,
}

/// The production worktree assembly `refresh` runs under the maintenance
/// lock. Roots come from the git-backed registry, never from a directory
/// walk; `sessions` only annotate ownership, so a session-store failure
/// still admits every registered root with ownership unknown.
///
/// current ownership reads stored live records only. The full listing would parse
/// every archived record the machine ever wrote before the preparation
/// budget even starts, probe each live control socket, and archive whatever
/// no longer answers, holding the maintenance lock for minutes while an
/// explicit refresh waits on it. Only admitted owners get a read-only archive
/// lookup after planning; the registry roots are unaffected either way.
fn worktree_inventory_for_refresh(
    managed: &Path,
    projects: &[crate::projects::ProjectRecord],
    preparation_budget: Duration,
) -> WorktreeInventory {
    let mut inventory = WorktreeInventory {
        roots: Vec::new(),
        owners: HashMap::new(),
        owner_liveness: HashMap::new(),
        truncated: false,
    };
    // sessions only annotate ownership: an unreadable live store admits every
    // registered root with ownership unknown rather than erasing coverage.
    let sessions = crate::session::list_stored_live_records(crate::session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })
    .unwrap_or_default();
    // the deadline guards record iteration below, not project loading:
    // configured roots are finite and few, but each shells git, so a
    // cold cache would otherwise trip the bound before admitting any.
    let mut remaining_prep = preparation_budget;
    'projects: for project in projects {
        let records = crate::worktrees::list_for_project_including_inactive(project, &sessions);
        let prep_deadline = Instant::now() + remaining_prep;
        for record in records {
            if inventory.roots.len() >= MAX_WORKTREE_ROOTS || Instant::now() >= prep_deadline {
                inventory.truncated = true;
                break 'projects;
            }
            if !matches!(record.kind, crate::worktrees::WorktreeKind::Task) {
                continue;
            }
            let path = PathBuf::from(&record.path);
            if !confined_tree_path(&path, managed) {
                continue;
            }
            inventory.roots.push(path.clone());
            if let Some(owner) = owner_for_worktree_id(&record.worktree_id, &sessions) {
                inventory.owners.insert(path, owner);
            } else if !sessions
                .iter()
                .any(|session| session.worktree_id.as_deref() == Some(&record.worktree_id))
                && let Some(owner) = record.last_owner_session_id
            {
                inventory.owners.insert(path, owner);
            }
        }
        remaining_prep = prep_deadline.saturating_duration_since(Instant::now());
        if remaining_prep.is_zero() {
            inventory.truncated = true;
            break;
        }
    }
    // probe only admitted owners after planning roots: slow sockets must not consume the
    // preparation budget and erase size coverage.
    let owner_deadline = Instant::now() + preparation_budget;
    let local_machine = crate::machine::this_machine_id();
    let owners: HashSet<_> = inventory.owners.values().collect();
    for owner in owners {
        if Instant::now() >= owner_deadline {
            break;
        }
        let archived;
        let session = if let Some(session) = sessions.iter().find(|session| &session.id == owner) {
            session
        } else {
            let Ok(record) = crate::session::load_record_readonly(owner) else {
                continue;
            };
            archived = record;
            &archived
        };
        // a moved owner's socket belongs to its new machine; a local miss cannot establish death.
        let machine = crate::session_move::moved_owner(owner)
            .or_else(|| session.machine_id.clone())
            .or_else(|| crate::session::owner_machine_for_session_id(owner));
        if machine.is_some() && machine != local_machine {
            continue;
        }
        inventory
            .owner_liveness
            .insert(owner.clone(), crate::session::is_record_live(session));
    }
    inventory
}

/// Registry record paths stay inside the managed container. Lexical
/// `starts_with` alone would admit `..` escapes, so parent components are
/// rejected outright; symlink roots are refused later by `measure`.
fn confined_tree_path(path: &Path, managed: &Path) -> bool {
    path.is_absolute()
        && path.starts_with(managed)
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
}

/// Owner of one registry worktree record: the session whose worktree_id
/// exactly equals the record's. Name resemblance never certifies; zero or
/// several matches stay unknown rather than guessing.
fn owner_for_worktree_id(
    worktree_id: &str,
    sessions: &[crate::session::SessionRecord],
) -> Option<String> {
    let mut owner = None;
    for session in sessions {
        if session.worktree_id.as_deref() == Some(worktree_id) {
            if owner.is_some() {
                return None;
            }
            owner = Some(session.id.clone());
        }
    }
    owner
}

struct ScanBudget {
    deadline: Instant,
    remaining: usize,
    pace: Option<ScanPace>,
}

struct ScanPace {
    interval: Duration,
    next: Instant,
    /// an automatic walk on the heavy jobs' volume steps at a quarter of its pace while a heavy
    /// window is held, so it keeps progressing without competing at full rate.
    shares_heavy_volume: bool,
}

impl ScanPace {
    fn new(steps_per_second: u32, shares_heavy_volume: bool) -> Self {
        Self {
            interval: Duration::from_secs_f64(1.0 / f64::from(steps_per_second)),
            next: Instant::now(),
            shares_heavy_volume,
        }
    }
}

impl ScanBudget {
    fn ready(&mut self) -> bool {
        if let Some(pace) = &mut self.pace {
            // a paced walk is off the home volume: it waits out a transfer's volume turn.
            loop {
                let transfer = TRANSFER_ACTIVE.load(std::sync::atomic::Ordering::Relaxed);
                let now = Instant::now();
                if now >= pace.next && !transfer {
                    break;
                }
                if scan_expired(self.deadline) {
                    return false;
                }
                let wait = if transfer {
                    Duration::from_millis(25)
                } else {
                    pace.next.saturating_duration_since(now)
                };
                std::thread::sleep(
                    wait.min(self.deadline.saturating_duration_since(now))
                        .min(Duration::from_millis(25)),
                );
            }
            let slowed =
                pace.shares_heavy_volume && HEAVY_HELD.load(std::sync::atomic::Ordering::Relaxed);
            pace.next = Instant::now()
                + if slowed {
                    pace.interval * 4
                } else {
                    pace.interval
                };
        }
        !scan_expired(self.deadline)
    }
}

/// the live state of one bounded traversal. symlinks are never followed, directories cannot be
/// hard linked and readdir never emits dot entries, so each link is reached once. a file with
/// several links adds its allocation divided by its link count (`shared`, in 1/2^`SHARE_BITS`
/// bytes): a root holding every link counts the file once, roots holding some of its links each
/// count their share, and nothing about the file needs remembering between pauses.
struct TraversalState {
    started_at_ms: u64,
    root: PathBuf,
    /// an entry could not be listed or statted (permission, TCC consent).
    /// the walk skips it and keeps counting the readable rest, so the root
    /// ends unknown with a lower bound instead of losing every byte.
    unreadable: bool,
    pending: Vec<PathBuf>,
    relist: Vec<RelistEntry>,
    shared: u64,
    /// serialized JSON bytes `pending` and `relist` take in the progress
    /// file, kept by the push/pop methods below. staging stops at
    /// `MAX_FRONTIER_BYTES` and drains instead. the saved allocation also
    /// covers the final staged child, its parked directory, and the overhead
    /// added as remaining staged directories become parked listings.
    frontier_bytes: usize,
    bytes: u64,
    root_dev: u64,
    /// position of each parked listing in `relist`, for charging counted bytes to its ancestors.
    relist_index: HashMap<PathBuf, usize>,
    /// the root's own listing changed and restarted this pass.
    root_changed: bool,
    /// subtotals of the folders being walked.
    folders: HashMap<PathBuf, OpenFolder>,
    /// no open folder's subtotal was lost to an older or full progress file.
    folders_known: bool,
    /// the folder holding the entry being visited.
    visiting: Option<PathBuf>,
    /// folders at or above the floor that this pass finished.
    details: Vec<DiskRow>,
}

/// one folder within `DETAIL_DEPTH` of the root whose subtree is still being walked. a finished
/// folder adds its counts to the folder above it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OpenFolder {
    opened_at_ms: u64,
    bytes: u64,
    shared: u64,
    #[serde(default)]
    unreadable: bool,
    /// staged entries, parked listings and open folders directly charged to this one.
    #[serde(skip)]
    left: usize,
}

/// the deepest folder within `DETAIL_DEPTH` levels of `root` that is `dir` or holds it.
fn tracked_folder<'a>(root: &Path, dir: &'a Path) -> Option<&'a Path> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = dir.as_os_str().as_bytes();
    let start = root.as_os_str().len() - usize::from(root.as_os_str().as_bytes().ends_with(b"/"));
    if bytes.len() <= start + 1 {
        return None;
    }
    let end = bytes[start..]
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/')
        .nth(DETAIL_DEPTH)
        .map_or(bytes.len(), |(index, _)| start + index);
    Some(Path::new(std::ffi::OsStr::from_bytes(&bytes[..end])))
}

/// allocated bytes with `shared` rounded to whole bytes.
fn with_shares(bytes: u64, shared: u64) -> Option<u64> {
    let shares = (u128::from(shared) + (1 << (SHARE_BITS - 1))) >> SHARE_BITS;
    bytes.checked_add(u64::try_from(shares).ok()?)
}

/// serialized length of a JSON string holding `text`, quotes included.
fn json_string_len(text: &str) -> usize {
    2 + text
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            c if c < ' ' => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

/// serialized cost of one saved path (relative to the root) plus its comma.
fn path_weight(root: &Path, path: &Path) -> usize {
    let relative = path.strip_prefix(root).unwrap_or(path);
    json_string_len(&relative.to_string_lossy()) + 1
}

/// serialized cost of one parked listing: the path plus the fixed keys and
/// the widest possible mtime and skip numbers.
fn relist_weight(root: &Path, dir: &Path) -> usize {
    path_weight(root, dir) + RELIST_FRONTIER_OVERHEAD_BYTES
}

impl TraversalState {
    fn folder(&mut self, dir: Option<&Path>) -> Option<&mut OpenFolder> {
        let dir = tracked_folder(&self.root, dir?)?;
        self.folders.get_mut(dir)
    }

    fn hold(&mut self, dir: Option<&Path>) {
        if let Some(folder) = self.folder(dir) {
            folder.left += 1;
        }
    }

    fn unreadable_in(&mut self, dir: Option<&Path>) {
        self.unreadable = true;
        if let Some(folder) = self.folder(dir) {
            folder.unreadable = true;
        }
    }

    /// charge a visited entry to its folder; a directory near the root opens a folder of its own.
    fn charge_folder(&mut self, path: &Path, is_dir: bool, bytes: u64, shared: u64) {
        if is_dir && tracked_folder(&self.root, path) == Some(path) {
            let folder = OpenFolder {
                opened_at_ms: crate::events::now_ms(),
                bytes,
                left: 1,
                ..OpenFolder::default()
            };
            self.folders.insert(path.to_path_buf(), folder);
            self.visiting = Some(path.to_path_buf());
        } else if let Some(folder) = self.folder(path.parent()) {
            folder.bytes = folder.bytes.saturating_add(bytes);
            folder.shared = folder.shared.saturating_add(shared);
        }
    }

    /// the visited entry is done; close every folder it was the last of.
    fn finish_visit(&mut self) {
        let mut done = self.visiting.take();
        while let Some(dir) = done {
            let Some(dir) = tracked_folder(&self.root, &dir).map(Path::to_path_buf) else {
                return;
            };
            let Some(folder) = self.folders.get_mut(&dir) else {
                return;
            };
            folder.left -= 1;
            if folder.left > 0 {
                return;
            }
            let closed = self.folders.remove(&dir).expect("folder just read");
            if let Some(above) = self.folder(dir.parent()) {
                above.bytes = above.bytes.saturating_add(closed.bytes);
                above.shared = above.shared.saturating_add(closed.shared);
                above.unreadable |= closed.unreadable;
            }
            done = dir.parent().map(Path::to_path_buf);
            if let Some(bytes) = with_shares(closed.bytes, closed.shared)
                && bytes >= DETAIL_FLOOR_BYTES
                && !closed.unreadable
            {
                self.details.push(DiskRow {
                    observed_at_ms: closed.opened_at_ms,
                    visited_at_ms: closed.opened_at_ms,
                    bytes: Some(bytes),
                    status: "complete".into(),
                    ..blank_row(&dir)
                });
            }
        }
    }

    /// recount what each open folder still waits for after the frontier was replaced.
    fn recount_folders(&mut self) {
        let mut folders = std::mem::take(&mut self.folders);
        for folder in folders.values_mut() {
            folder.left = 0;
        }
        let holders: Vec<PathBuf> = (self.pending.iter().filter_map(|path| path.parent()))
            .chain(self.relist.iter().map(|entry| entry.dir.as_path()))
            .chain(folders.keys().filter_map(|path| path.parent()))
            .chain(self.visiting.as_deref())
            .filter_map(|dir| tracked_folder(&self.root, dir))
            .map(Path::to_path_buf)
            .collect();
        for holder in holders {
            if let Some(folder) = folders.get_mut(&holder) {
                folder.left += 1;
            }
        }
        self.folders = folders;
    }

    fn push_pending(&mut self, path: PathBuf) {
        self.hold(path.parent());
        self.frontier_bytes += path_weight(&self.root, &path);
        self.pending.push(path);
    }

    fn pop_pending(&mut self) -> Option<PathBuf> {
        let path = self.pending.pop()?;
        self.visiting = path.parent().map(Path::to_path_buf);
        self.frontier_bytes -= path_weight(&self.root, &path);
        Some(path)
    }

    fn push_relist(&mut self, entry: RelistEntry) {
        self.hold(Some(&entry.dir));
        self.frontier_bytes += relist_weight(&self.root, &entry.dir);
        self.relist_index
            .insert(entry.dir.clone(), self.relist.len());
        self.relist.push(entry);
    }

    fn pop_relist(&mut self) -> Option<RelistEntry> {
        let entry = self.relist.pop()?;
        self.visiting = Some(entry.dir.clone());
        self.frontier_bytes -= relist_weight(&self.root, &entry.dir);
        self.relist_index.remove(&entry.dir);
        Some(entry)
    }

    /// add a counted path's bytes and shares to every parked listing above it.
    fn charge(&mut self, path: &Path, bytes: u64, shared: u64) {
        if self.relist.is_empty() || path == self.root {
            return;
        }
        for ancestor in path.ancestors().skip(1) {
            if let Some(&index) = self.relist_index.get(ancestor) {
                let counted = &mut self.relist[index].counted;
                counted[0] = counted[0].saturating_add(bytes);
                counted[1] = counted[1].saturating_add(shared);
            }
            if ancestor == self.root {
                break;
            }
        }
    }

    /// a parked listing changed: drop everything walked or staged beneath `dir` and list it again
    /// from the start. its own allocation and every sibling's count stay.
    fn forget_listing(&mut self, dir: &Path, counted: [u64; 2]) {
        self.bytes = self.bytes.saturating_sub(counted[0]);
        self.shared = self.shared.saturating_sub(counted[1]);
        for ancestor in dir.ancestors().skip(1) {
            if let Some(&index) = self.relist_index.get(ancestor) {
                let total = &mut self.relist[index].counted;
                total[0] = total[0].saturating_sub(counted[0]);
                total[1] = total[1].saturating_sub(counted[1]);
            }
            if ancestor == self.root {
                break;
            }
        }
        let below = |path: &Path| path != dir && path.starts_with(dir);
        self.pending.retain(|path| !below(path));
        self.relist.retain(|entry| !below(&entry.dir));
        self.relist_index = (self.relist.iter().enumerate())
            .map(|(index, entry)| (entry.dir.clone(), index))
            .collect();
        self.frontier_bytes = (self.pending.iter())
            .map(|path| path_weight(&self.root, path))
            .chain(
                self.relist
                    .iter()
                    .map(|entry| relist_weight(&self.root, &entry.dir)),
            )
            .sum();
        if dir == self.root {
            self.root_changed = true;
        }
        // open folders beneath `dir` hold part of `counted`; the folder holding `dir` has the rest.
        let mut rest = counted;
        self.folders.retain(|path, folder| {
            let dropped = below(path);
            if dropped {
                rest[0] = rest[0].saturating_sub(folder.bytes);
                rest[1] = rest[1].saturating_sub(folder.shared);
            }
            !dropped
        });
        if let Some(folder) = self.folder(Some(dir)) {
            folder.bytes = folder.bytes.saturating_sub(rest[0]);
            folder.shared = folder.shared.saturating_sub(rest[1]);
        }
        self.push_relist(RelistEntry {
            dir: dir.to_path_buf(),
            mtime: None,
            skip: 0,
            counted: [0, 0],
        });
        self.recount_folders();
    }

    /// allocated bytes so far, shares rounded to whole bytes.
    fn counted(&self) -> Option<u64> {
        with_shares(self.bytes, self.shared)
    }

    /// keep a bounded batch available even when parked listings fill the
    /// frontier. the progress byte cap reserves this batch above the threshold.
    fn frontier_full(&self) -> bool {
        self.frontier_bytes >= MAX_FRONTIER_BYTES && self.pending.len() >= MIN_STAGED_BATCH
    }

    fn fresh(path: &Path, root_dev: u64, started_at_ms: u64) -> Self {
        let mut state = Self {
            started_at_ms,
            root: path.to_path_buf(),
            unreadable: false,
            pending: Vec::new(),
            relist: Vec::new(),
            shared: 0,
            frontier_bytes: 0,
            bytes: 0,
            root_dev,
            relist_index: HashMap::new(),
            root_changed: false,
            folders: HashMap::new(),
            folders_known: true,
            visiting: None,
            details: Vec::new(),
        };
        state.push_pending(path.to_path_buf());
        state
    }
}

/// a directory whose listing split across passes. the next pass re-lists it
/// and skips exactly `skip` leading entries, which only works when the
/// membership did not change. `counted` holds the bytes and shares walked beneath it since its
/// listing began, so a changed listing restarts only its own subtree.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RelistEntry {
    dir: PathBuf,
    #[serde(default)]
    mtime: Option<(u64, u32)>,
    skip: usize,
    counted: [u64; 2],
}

fn mtime_of(metadata: &fs::Metadata) -> Option<(u64, u32)> {
    metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|age| (age.as_secs(), age.subsec_nanos()))
}

enum TraversalEnd {
    Complete { bytes: u64 },
    PausedSave { status: &'static str },
    PausedNoSave,
    Failed(&'static str),
}

enum StageOutcome {
    Listed,
    Pause,
    VisitPending,
    NoSave,
    Failed(&'static str),
}

/// stage the children of one directory listing, skipping the `skip` entries
/// a previous round already staged. readdir order is stable while the
/// membership is unchanged, so the skip count partitions the listing exactly
/// without remembering visited names. any membership change since the
/// listing started restarts the root rather than misaligning the skip.
/// staged work stays inside the persisted frontier cap so a pause always
/// fits the progress file; when the cap is already full the pass drains
/// staged children before staging more. skipping is bounded by the
/// deadline but not paced, so a huge offset cannot overrun the pass unnoticed
/// or starve staging of its pace.
fn stage_children(
    state: &mut TraversalState,
    budget: &mut ScanBudget,
    dir: &Path,
    mtime_start: Option<(u64, u32)>,
    skip: usize,
    counted: [u64; 2],
) -> StageOutcome {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return StageOutcome::Listed,
        Err(_) => {
            state.unreadable_in(Some(dir));
            return StageOutcome::Listed;
        }
    };
    let mut skipped = 0;
    let mut staged = 0;
    for entry in entries {
        // replaying the saved prefix owes the deadline only: charged to the pace, a prefix as long
        // as one pass never reaches new entries.
        if skipped < skip {
            if scan_expired(budget.deadline) {
                return split_listing(state, dir, mtime_start, skip, counted, true);
            }
            match entry {
                Ok(_) => skipped += 1,
                Err(_) => return StageOutcome::Failed("unknown"),
            }
            continue;
        }
        if !budget.ready() {
            return split_listing(state, dir, mtime_start, skip + staged, counted, true);
        }
        if state.pending.len() >= budget.remaining || state.pending.len() >= MAX_PROGRESS_PENDING {
            return split_listing(state, dir, mtime_start, skip + staged, counted, false);
        }
        // a byte-full frontier drains rather than pauses: pausing would cost a pass per
        // frontier-full of names.
        if state.frontier_full() {
            return split_listing(state, dir, mtime_start, skip + staged, counted, false);
        }
        let Ok(entry) = entry else {
            return StageOutcome::Failed("unknown");
        };
        state.push_pending(entry.path());
        staged += 1;
    }
    StageOutcome::Listed
}

/// park a split listing for the next pass. the parked directory is verified
/// against the mtime from when its listing started; a directory that changed
/// mid-listing cannot resume by offset, so only its subtree lists again. a full
/// parked-listing frontier restarts the root rather than saving state the
/// progress file would discard.
fn split_listing(
    state: &mut TraversalState,
    dir: &Path,
    mtime_start: Option<(u64, u32)>,
    skip: usize,
    counted: [u64; 2],
    pause: bool,
) -> StageOutcome {
    if state.relist.len() >= MAX_PROGRESS_PENDING {
        return StageOutcome::NoSave;
    }
    let changed = match fs::symlink_metadata(dir) {
        Ok(metadata) => mtime_of(&metadata) != mtime_start,
        Err(_) => true,
    };
    if changed || mtime_start.is_none() {
        state.forget_listing(dir, counted);
    } else {
        state.push_relist(RelistEntry {
            dir: dir.to_path_buf(),
            mtime: mtime_start,
            skip,
            counted,
        });
    }
    if pause {
        StageOutcome::Pause
    } else {
        StageOutcome::VisitPending
    }
}

/// revisit a directory parked by an earlier split: re-list it past the
/// already staged prefix. an unstarted listing can use its current membership:
/// no child contribution or offset exists to invalidate. only a changed
/// partially staged listing must restart the root.
fn revisit_dir(
    state: &mut TraversalState,
    budget: &mut ScanBudget,
    entry: RelistEntry,
) -> StageOutcome {
    let metadata = match fs::symlink_metadata(&entry.dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return StageOutcome::Listed,
        Err(_) => {
            state.unreadable_in(Some(&entry.dir));
            return StageOutcome::Listed;
        }
    };
    if metadata.is_symlink() || metadata.dev() != state.root_dev {
        return StageOutcome::Listed;
    }
    let mtime = mtime_of(&metadata);
    if entry.skip != 0 && (mtime != entry.mtime || entry.mtime.is_none()) {
        state.forget_listing(&entry.dir, entry.counted);
        return StageOutcome::Listed;
    }
    if !metadata.is_dir() {
        state.push_pending(entry.dir);
        return StageOutcome::Listed;
    }
    stage_children(state, budget, &entry.dir, mtime, entry.skip, entry.counted)
}

/// one bounded walk over `state`, mutating it in place so a pause keeps the
/// exact frontier for the next pass. entry and wall-clock bounds match the
/// single-pass scanner; a pause returns the state instead of discarding it.
/// drain staged children before reopening parked listings. this keeps the
/// frontier depth first instead of expanding thousands of sibling listings
/// and spending subsequent passes rereading their already staged prefixes.
fn traverse(state: &mut TraversalState, budget: &mut ScanBudget) -> TraversalEnd {
    loop {
        state.finish_visit();
        if state.relist.is_empty() && state.pending.is_empty() {
            return match state.counted() {
                Some(bytes) => TraversalEnd::Complete { bytes },
                None => TraversalEnd::Failed("unknown"),
            };
        }
        if budget.remaining == 0 || !budget.ready() {
            return TraversalEnd::PausedSave {
                status: "incomplete",
            };
        }
        let from_relist = !state.relist.is_empty() && state.pending.is_empty();
        if from_relist {
            let entry = state.pop_relist().expect("relist guarded non-empty");
            budget.remaining -= 1;
            match revisit_dir(state, budget, entry) {
                StageOutcome::Listed => {}
                StageOutcome::Pause => {
                    return TraversalEnd::PausedSave {
                        status: "incomplete",
                    };
                }
                StageOutcome::VisitPending => {}
                StageOutcome::NoSave => return TraversalEnd::PausedNoSave,
                StageOutcome::Failed(status) => return TraversalEnd::Failed(status),
            }
            continue;
        }
        let Some(path) = state.pop_pending() else {
            continue;
        };
        budget.remaining -= 1;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                state.unreadable_in(path.parent());
                continue;
            }
        };
        if metadata.is_symlink() {
            continue;
        }
        if metadata.dev() != state.root_dev {
            if path == state.root {
                return TraversalEnd::Failed("mount");
            }
            continue;
        }
        let allocated = metadata.blocks().saturating_mul(512);
        let (bytes, shared) = if !metadata.is_dir() && metadata.nlink() > 1 {
            let share =
                u64::try_from((u128::from(allocated) << SHARE_BITS) / u128::from(metadata.nlink()));
            let Ok(share) = share else {
                return TraversalEnd::Failed("unknown");
            };
            (0, share)
        } else {
            (allocated, 0)
        };
        let (Some(total), Some(total_shared)) = (
            state.bytes.checked_add(bytes),
            state.shared.checked_add(shared),
        ) else {
            return TraversalEnd::Failed("unknown");
        };
        (state.bytes, state.shared) = (total, total_shared);
        state.charge(&path, bytes, shared);
        state.charge_folder(&path, metadata.is_dir(), bytes, shared);
        if metadata.is_dir() {
            let mtime_start = mtime_of(&metadata);
            match stage_children(state, budget, &path, mtime_start, 0, [0, 0]) {
                StageOutcome::Listed => {}
                StageOutcome::Pause => {
                    return TraversalEnd::PausedSave {
                        status: "incomplete",
                    };
                }
                StageOutcome::VisitPending => {}
                StageOutcome::NoSave => return TraversalEnd::PausedNoSave,
                StageOutcome::Failed(status) => return TraversalEnd::Failed(status),
            }
        }
    }
}

fn blank_row(path: &Path) -> DiskRow {
    DiskRow {
        path: path.to_path_buf(),
        observed_at_ms: crate::events::now_ms(),
        visited_at_ms: 0,
        partial_bytes: None,
        bytes: None,
        status: "unknown".into(),
        via: None,
        owner: None,
        owner_live: None,
        previous_bytes: None,
        delta_bytes: None,
        interruption: None,
        folders_known: false,
    }
}

/// the root must be a statable non-symlink before any traversal starts.
fn root_metadata(path: &Path, row: &mut DiskRow) -> Option<fs::Metadata> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_symlink() => Some(metadata),
        Ok(_) => {
            row.status = "symlink".into();
            None
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            row.status = "absent".into();
            None
        }
        Err(_) => None,
    }
}

/// test-only single-pass seam: production measures through `measure_resumable`.
#[cfg(test)]
fn measure(path: &Path, budget: &mut ScanBudget) -> DiskRow {
    let mut row = blank_row(path);
    let Some(root) = root_metadata(path, &mut row) else {
        return row;
    };
    let mut state = TraversalState::fresh(path, root.dev(), crate::events::now_ms());
    match traverse(&mut state, budget) {
        TraversalEnd::Complete { bytes } if state.unreadable => {
            row.partial_bytes = Some(bytes);
        }
        TraversalEnd::Complete { bytes } => {
            row.bytes = Some(bytes);
            row.status = "complete".into();
        }
        TraversalEnd::PausedSave { status } | TraversalEnd::Failed(status) => {
            row.status = status.into();
        }
        TraversalEnd::PausedNoSave => {
            row.status = "incomplete".into();
            row.interruption = Some("frontier-cap".into());
        }
    }
    row
}

/// pause state of one root that outgrew a single pass. `pending` and the
/// parked-listing directories are relative to `path` so a deep frontier
/// stays small. partial bytes
/// are never report rows: they wait here until a pass completes the walk.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RootProgress {
    started_at_ms: u64,
    path: PathBuf,
    root_dev: u64,
    root_ino: u64,
    bytes: u64,
    #[serde(default)]
    unreadable: bool,
    pending: Vec<PathBuf>,
    #[serde(default)]
    relist: Vec<RelistEntry>,
    /// hard-link shares counted so far, in 1/2^`SHARE_BITS` bytes.
    #[serde(default)]
    shared: u64,
    updated_at_ms: u64,
    /// open folder subtotals, relative to `path`; dropped when they would not fit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    folders: Vec<(PathBuf, OpenFolder)>,
    #[serde(default)]
    folders_known: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiskProgress {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    roots: Vec<RootProgress>,
    /// when the unfinished generation began; absent once a generation closes.
    #[serde(default)]
    generation_started_at_ms: Option<u64>,
}

fn progress_path() -> Result<PathBuf> {
    crate::home_layout::DISK_PROGRESS.path()
}

fn relative_inside(entry: &Path) -> bool {
    entry.is_relative()
        && !entry
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
}

fn root_progress_fits(progress: &RootProgress) -> bool {
    progress.pending.len() <= MAX_PROGRESS_PENDING
        && progress.relist.len() <= MAX_PROGRESS_PENDING
        && progress.pending.iter().all(|entry| relative_inside(entry))
        && progress
            .relist
            .iter()
            .all(|entry| relative_inside(&entry.dir))
        && (progress.folders.iter()).all(|(dir, _)| relative_inside(dir))
}

/// unreadable, corrupt, versioned-away or oversize pause state restarts the
/// affected roots from scratch; it never fails the refresh or leaks into rows.
fn read_progress_at(path: &Path) -> DiskProgress {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return DiskProgress::default(),
    };
    let Ok(metadata) = file.metadata() else {
        return DiskProgress::default();
    };
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return DiskProgress::default();
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_PROGRESS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return DiskProgress::default();
    }
    if bytes.len() as u64 > MAX_PROGRESS_BYTES {
        return DiskProgress::default();
    }
    let mut progress: DiskProgress = match serde_json::from_slice(&bytes) {
        Ok(progress) => progress,
        Err(_) => return DiskProgress::default(),
    };
    if progress.version != PROGRESS_VERSION {
        return DiskProgress::default();
    }
    progress.roots.retain(root_progress_fits);
    progress.roots.sort_by(|left, right| {
        right
            .updated_at_ms
            .cmp(&left.updated_at_ms)
            .then_with(|| left.path.cmp(&right.path))
    });
    progress.roots.truncate(MAX_PROGRESS_ROOTS);
    progress
}

/// newest first wins the bounded file: the oldest pause states are evicted
/// until the root count and the serialized bytes both fit. deterministic in
/// update time, then path.
fn prune_progress(progress: HashMap<PathBuf, RootProgress>) -> Vec<RootProgress> {
    let mut roots: Vec<RootProgress> = progress.into_values().filter(root_progress_fits).collect();
    roots.sort_by(|left, right| {
        right
            .updated_at_ms
            .cmp(&left.updated_at_ms)
            .then_with(|| left.path.cmp(&right.path))
    });
    roots.truncate(MAX_PROGRESS_ROOTS);
    let mut total = PROGRESS_RESERVE_BYTES;
    let mut kept = 0;
    for root in &roots {
        let Ok(bytes) = serde_json::to_vec(root) else {
            break;
        };
        if (total + bytes.len() + 1) as u64 > MAX_PROGRESS_BYTES {
            break;
        }
        total += bytes.len() + 1;
        kept += 1;
    }
    roots.truncate(kept);
    roots
}

/// resume a root from its pause state when the root is still the same
/// directory; a replaced or emptied root, a checkpoint too old to trust, a
/// corrupt frontier or an oversize state restarts cleanly instead of
/// misattributing bytes.
fn resume_state(
    path: &Path,
    root: &fs::Metadata,
    resume: Option<&RootProgress>,
    now_ms: u64,
) -> TraversalState {
    let Some(resume) = resume else {
        return TraversalState::fresh(path, root.dev(), now_ms);
    };
    let changed_since = root
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|time| time.as_millis() as u64 > resume.started_at_ms);
    if resume.root_dev != root.dev()
        || resume.root_ino != root.ino()
        || now_ms.saturating_sub(resume.updated_at_ms) > MAX_CHECKPOINT_IDLE_MS
        || (changed_since && fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none()))
    {
        return TraversalState::fresh(path, root.dev(), now_ms);
    }
    if !root_progress_fits(resume) {
        return TraversalState::fresh(path, root.dev(), now_ms);
    }
    let mut state = TraversalState {
        started_at_ms: resume.started_at_ms,
        root: path.to_path_buf(),
        unreadable: resume.unreadable,
        pending: Vec::new(),
        relist: Vec::new(),
        shared: resume.shared,
        frontier_bytes: 0,
        bytes: resume.bytes,
        root_dev: root.dev(),
        relist_index: HashMap::new(),
        root_changed: false,
        folders: (resume.folders.iter())
            .map(|(dir, folder)| (path.join(dir), folder.clone()))
            .collect(),
        folders_known: resume.folders_known,
        visiting: None,
        details: Vec::new(),
    };
    for entry in &resume.pending {
        state.push_pending(path.join(entry));
    }
    for entry in &resume.relist {
        state.push_relist(RelistEntry {
            dir: path.join(&entry.dir),
            ..entry.clone()
        });
    }
    state.recount_folders();
    state
}

fn pause_progress(
    path: &Path,
    root: &fs::Metadata,
    state: &TraversalState,
    now_ms: u64,
) -> Option<RootProgress> {
    let mut pending = Vec::with_capacity(state.pending.len());
    for entry in &state.pending {
        let Ok(relative) = entry.strip_prefix(path) else {
            return None;
        };
        pending.push(relative.to_path_buf());
    }
    let mut relist = Vec::with_capacity(state.relist.len());
    for entry in &state.relist {
        let Ok(relative) = entry.dir.strip_prefix(path) else {
            return None;
        };
        relist.push(RelistEntry {
            dir: relative.to_path_buf(),
            ..entry.clone()
        });
    }
    let folders = (state.folders.iter())
        .filter_map(|(dir, folder)| {
            Some((dir.strip_prefix(path).ok()?.to_path_buf(), folder.clone()))
        })
        .collect();
    let mut progress = RootProgress {
        started_at_ms: state.started_at_ms,
        path: path.to_path_buf(),
        root_dev: root.dev(),
        root_ino: root.ino(),
        bytes: state.bytes,
        unreadable: state.unreadable,
        pending,
        relist,
        shared: state.shared,
        updated_at_ms: now_ms,
        folders,
        folders_known: state.folders_known,
    };
    if serde_json::to_vec(&progress).map_or(true, |bytes| bytes.len() > MAX_ROOT_PROGRESS_BYTES) {
        progress.folders.clear();
        progress.folders_known = false;
    }
    if root_progress_fits(&progress) {
        Some(progress)
    } else {
        None
    }
}

/// measure one root, continuing its earlier pause state when one fits. the
/// row carries bytes only on completion; a pause returns the updated state
/// for the progress file and leaves the row honestly unknown.
fn measure_resumable(
    path: &Path,
    budget: &mut ScanBudget,
    resume: Option<&RootProgress>,
    now_ms: u64,
) -> (DiskRow, Option<RootProgress>, Vec<DiskRow>) {
    let mut row = blank_row(path);
    let Some(root) = root_metadata(path, &mut row) else {
        return (row, None, Vec::new());
    };
    let mut state = resume_state(path, &root, resume, now_ms);
    row.observed_at_ms = state.started_at_ms;
    let end = traverse(&mut state, budget);
    // a saved pause parked its listing first, so this closes no folder still waiting for it.
    if matches!(end, TraversalEnd::PausedSave { .. }) {
        state.finish_visit();
    }
    let details = std::mem::take(&mut state.details);
    let (row, progress) = match end {
        TraversalEnd::Complete { bytes } if state.unreadable => {
            row.partial_bytes = Some(bytes);
            (row, None)
        }
        TraversalEnd::Complete { bytes } => {
            row.bytes = Some(bytes);
            row.status = "complete".into();
            row.folders_known = state.folders_known;
            (row, None)
        }
        TraversalEnd::PausedSave { status } => {
            row.status = status.into();
            row.partial_bytes = state.counted();
            let progress = pause_progress(path, &root, &state, now_ms);
            row.interruption = if progress.is_none() {
                Some("frontier-cap".into())
            } else {
                state.root_changed.then(|| "root-changed".into())
            };
            (row, progress)
        }
        TraversalEnd::PausedNoSave => {
            row.status = "incomplete".into();
            row.partial_bytes = state.counted();
            row.interruption = Some("frontier-cap".into());
            (row, None)
        }
        TraversalEnd::Failed(status) => {
            row.status = status.into();
            (row, None)
        }
    };
    (row, progress, details)
}

/// the resumable twin of `measure_plan`: same per-root budgets, same owner
/// and growth annotation, same one-row-per-root guarantee, plus pause-state
/// carry. roots past the global deadline keep their earlier observation and
/// pause state; measured roots replace progress only with a fresh pause.
fn measure_plan_resumable(
    plan: &[(PathBuf, Option<String>, usize, Duration)],
    prior: &HashMap<PathBuf, DiskRow>,
    global_deadline: Instant,
    old_progress: &HashMap<PathBuf, RootProgress>,
    generation_start: Option<u64>,
    now_ms: u64,
    external: Option<(u64, u32, Option<u64>)>,
) -> (Vec<DiskRow>, HashMap<PathBuf, RootProgress>, Vec<DiskRow>) {
    // the pass deadline reaches only some roots, so the least recently visited go first and every
    // root gets a turn across generations. rows still come out in plan order.
    let mut order: Vec<usize> = (0..plan.len()).collect();
    order.sort_by_key(|index| {
        prior
            .get(&plan[*index].0)
            .map_or(0, |row| row.visited_at_ms)
    });
    let mut rows: Vec<Option<DiskRow>> = vec![None; plan.len()];
    let mut progress = HashMap::new();
    let mut details = Vec::new();
    for index in order {
        let (path, owner, entries, per_root_time) = &plan[index];
        let earlier = prior.get(path);
        // a generation spans many passes, far longer than the freshness window: a root finished
        // since it began keeps its result, or the generation could never end.
        let fresh_complete = generation_start.is_some_and(|start| {
            !old_progress.contains_key(path)
                && earlier
                    .is_some_and(|row| row.status != "incomplete" && row.visited_at_ms >= start)
        });
        if fresh_complete && !scan_expired(global_deadline) {
            let mut row = blank_row(path);
            if root_metadata(path, &mut row).is_none() {
                row.owner = owner.clone();
                row.visited_at_ms = now_ms;
                rows[index] = Some(row);
                continue;
            }
        }
        if scan_expired(global_deadline) || fresh_complete {
            let mut row = blank_row(path);
            row.status = "incomplete".into();
            row.owner = owner.clone();
            if let Some(earlier) = earlier {
                row.status = earlier.status.clone();
                row.bytes = earlier.bytes;
                row.observed_at_ms = earlier.observed_at_ms;
                row.visited_at_ms = earlier.visited_at_ms;
                row.partial_bytes = earlier.partial_bytes;
                row.previous_bytes = earlier.previous_bytes;
                row.delta_bytes = earlier.delta_bytes;
                row.folders_known = earlier.folders_known;
            }
            if let Some(saved) = old_progress.get(path) {
                row.partial_bytes = Some(saved.bytes);
                row.visited_at_ms = saved.updated_at_ms;
            }
            rows[index] = Some(carry_last_complete(row, earlier));
            if let Some(carried) = old_progress.get(path) {
                progress.insert(path.clone(), carried.clone());
            }
            continue;
        }
        let mut budget = ScanBudget {
            deadline: (Instant::now() + *per_root_time).min(global_deadline),
            remaining: *entries,
            pace: external
                .filter(|(home_dev, _, _)| on_other_volume(path, *home_dev))
                .map(|(_, rate, heavy_dev)| {
                    ScanPace::new(rate, shares_heavy_volume(path, heavy_dev))
                }),
        };
        let (mut row, paused, folders) =
            measure_resumable(path, &mut budget, old_progress.get(path), now_ms);
        details.extend(folders);
        row.owner = owner.clone();
        row.visited_at_ms = now_ms;
        let prev = earlier
            .filter(|row| matches!(row.status.as_str(), "complete" | "incomplete"))
            .and_then(|row| row.bytes);
        if let (Some(bytes), Some(prev)) = (row.bytes, prev) {
            row.previous_bytes = Some(prev);
            row.delta_bytes = Some(bytes as i64 - (prev as i64));
        }
        if let Some(paused) = paused {
            progress.insert(path.clone(), paused);
        }
        rows[index] = Some(carry_last_complete(row, earlier));
    }
    (rows.into_iter().flatten().collect(), progress, details)
}

/// a root that was only interrupted keeps its last complete size and that
/// measurement's time; a root that vanished or failed stays unknown.
fn carry_last_complete(mut row: DiskRow, earlier: Option<&DiskRow>) -> DiskRow {
    if row.bytes.is_none()
        && row.status == "incomplete"
        && let Some(earlier) = earlier
        && let Some(bytes) = earlier.bytes
    {
        row.bytes = Some(bytes);
        row.observed_at_ms = earlier.observed_at_ms;
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_with_worktree(id: &str, worktree_id: Option<&str>) -> crate::session::SessionRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "pid": 1,
            "command": ["tm"],
            "cwd": "/tmp",
            "scope": "test",
            "harness": "shell",
            "started_at_ms": 1,
            "socket_path": "/tmp/test.sock",
            "pty_log_path": "/tmp/test.pty",
            "events_path": "/tmp/test.events",
            "summary_path": "/tmp/test.md",
            "worktree_id": worktree_id,
        }))
        .expect("test record")
    }

    #[test]
    fn accounting_keeps_a_root_rescanning_from_its_last_complete_size() {
        let row = |path: &str, status: &str, bytes: u64| DiskRow {
            status: status.into(),
            bytes: Some(bytes),
            ..blank_row(Path::new(path))
        };
        let rows = [
            row("/a", "complete", 100),
            carry_last_complete(
                DiskRow {
                    status: "incomplete".into(),
                    ..blank_row(Path::new("/b"))
                },
                Some(&row("/b", "complete", 60)),
            ),
            DiskRow {
                status: "incomplete".into(),
                partial_bytes: Some(500),
                ..blank_row(Path::new("/c"))
            },
            row("/elsewhere", "complete", 7),
        ];
        let roots = [
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        assert_eq!(
            accounted_bytes(&rows, &roots),
            Some(160),
            "partial bytes and rows outside the roots never count"
        );
    }

    #[test]
    fn external_walks_slow_on_the_heavy_volume_and_resume_from_their_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("builders");
        // settle one allocation before comparing walks; ext4 can allocate after write returns.
        let seed = root.join("0/0");
        fs::create_dir_all(seed.parent().unwrap()).unwrap();
        let mut file = File::create(&seed).unwrap();
        file.write_all(b"x").unwrap();
        file.sync_data().unwrap();
        for index in 1..20 {
            let parent = root.join((index % 4).to_string());
            fs::create_dir_all(&parent).unwrap();
            fs::hard_link(&seed, parent.join(index.to_string())).unwrap();
        }
        let dev = fs::metadata(dir.path()).unwrap().dev();
        let now = crate::events::now_ms();
        let walk = |external, budget, progress: &HashMap<PathBuf, RootProgress>| {
            let plan = vec![(root.clone(), None, usize::MAX, budget)];
            let deadline = Instant::now() + Duration::from_secs(5);
            measure_plan_resumable(
                &plan,
                &HashMap::new(),
                deadline,
                progress,
                None,
                now,
                external,
            )
        };
        let none = HashMap::new();
        let long = Duration::from_secs(5);
        HEAVY_HELD.store(true, std::sync::atomic::Ordering::Relaxed);

        // a root on home's volume is never paced
        let (rows, _, _) = walk(Some((dev, 1, Some(dev))), long, &none);
        assert_eq!(rows[0].status, "complete");
        let whole = rows[0].bytes;

        // off the heavy volume the paced walk takes `full`; on it a quarter pace needs about four
        // times that, so twice `full` leaves it unfinished with a checkpoint
        let other = dev ^ 1;
        let started = Instant::now();
        let (rows, _, _) = walk(Some((other, 400, Some(other))), long, &none);
        let full = started.elapsed();
        assert_eq!(rows[0].status, "complete");
        let (rows, progress, _) = walk(Some((other, 400, Some(dev))), full * 2, &none);
        assert_eq!(rows[0].status, "incomplete");
        assert!(
            progress.contains_key(&root),
            "the slowed walk keeps its checkpoint"
        );

        // a transfer's volume turn holds the paced walk where it is
        TRANSFER_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let (rows, held, _) = walk(Some((other, 1_000_000, Some(other))), long / 25, &progress);
        TRANSFER_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(rows[0].status, "incomplete");
        assert_eq!(held[&root].bytes, progress[&root].bytes);

        // the checkpoint resumes while heavy work is still held
        let (rows, rest, _) = walk(Some((other, 1_000_000, Some(dev))), long, &progress);
        HEAVY_HELD.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(rows[0].status, "complete");
        assert_eq!(rows[0].bytes, whole);
        assert!(rest.is_empty());
    }

    #[test]
    fn hard_link_shares_survive_pauses_and_sum_to_one_allocation_across_roots() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        // checkpoints keep no per-file state, so any number of linked files survives a pause
        const FILES: u64 = 300;
        for index in 0..FILES {
            let file = a.join(index.to_string());
            fs::write(&file, b"x").unwrap();
            fs::hard_link(&file, a.join(format!("{index}.link"))).unwrap();
        }
        fs::write(a.join("split"), vec![1u8; 64 * 1024]).unwrap();
        fs::hard_link(a.join("split"), b.join("split")).unwrap();
        let allocated = |path: &Path| fs::symlink_metadata(path).unwrap().blocks() * 512;
        let (block, split) = (allocated(&a.join("0")), allocated(&a.join("split")));
        let budget = |entries| ScanBudget {
            deadline: Instant::now() + Duration::from_secs(10),
            remaining: entries,
            pace: None,
        };
        let now = crate::events::now_ms();
        let (mut resume, mut pauses) = (None, 0);
        let whole = loop {
            let (row, paused, _) = measure_resumable(&a, &mut budget(60), resume.as_ref(), now);
            match paused {
                Some(progress) => {
                    pauses += 1;
                    resume = Some(progress);
                }
                None => break row,
            }
        };
        assert!(pauses >= 5, "the walk paused {pauses} times");
        assert_eq!(whole.status, "complete");
        assert_eq!(
            whole.bytes,
            Some(allocated(&a) + FILES * block + split / 2),
            "a root holding every link of a file counts it once"
        );
        let (part, _, _) = measure_resumable(&b, &mut budget(100), None, now);
        assert_eq!(
            part.bytes,
            Some(allocated(&b) + split / 2),
            "a root holding some links of a file counts only their share"
        );
        assert_eq!(
            whole.bytes.unwrap() - allocated(&a) + part.bytes.unwrap() - allocated(&b),
            FILES * block + split,
            "shares across roots total one allocation per file"
        );
    }

    #[test]
    fn the_quiet_inventory_rest_needs_an_opted_in_host_with_quiet_io() {
        let psi = |full: &str| {
            format!(
                "some avg10=1.00 avg60=2.00 avg300=1.00 total=1\nfull avg10=0.50 avg60={full} avg300=0.20 total=1\n"
            )
        };
        assert_eq!(io_full_avg60(&psi("2.95")), Some(2.95));
        assert_eq!(io_full_avg60("garbage"), None);
        assert_eq!(inventory_rest_secs(120, Some(30), true), 30);
        assert_eq!(inventory_rest_secs(120, Some(30), false), 120);
        assert_eq!(
            inventory_rest_secs(120, None, true),
            120,
            "only an opted-in host shortens"
        );
    }

    #[test]
    fn a_changed_listing_rewalks_only_its_subtree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (sib, churn) = (root.join("sib"), root.join("churn"));
        let nested = churn.join("nested");
        fs::create_dir_all(&sib).unwrap();
        fs::create_dir_all(&nested).unwrap();
        for index in 0..40 {
            fs::write(churn.join(format!("c{index}")), vec![1u8; 5000]).unwrap();
        }
        for index in 0..30 {
            fs::write(sib.join(format!("s{index}")), vec![2u8; 9000]).unwrap();
            fs::hard_link(
                sib.join(format!("s{index}")),
                nested.join(format!("l{index}")),
            )
            .unwrap();
        }
        for index in 0..10 {
            fs::write(nested.join(format!("n{index}")), vec![3u8; 3000]).unwrap();
        }
        // levels four and five count toward the folder three levels down
        let deep = sib.join("b/c/d/e");
        fs::create_dir_all(&deep).unwrap();
        for index in 0..20 {
            fs::write(deep.join(format!("d{index}")), vec![6u8; 6000]).unwrap();
        }
        let mut folders: HashMap<PathBuf, u64> = HashMap::new();
        let mut walk = |root: &Path, mut change: Box<dyn FnMut(&RootProgress) -> bool>| {
            let (mut resume, mut changes, mut marks) = (None::<RootProgress>, 0, Vec::new());
            loop {
                let mut budget = ScanBudget {
                    deadline: Instant::now() + Duration::from_secs(10),
                    remaining: 8,
                    pace: None,
                };
                let (row, paused, details) =
                    measure_resumable(root, &mut budget, resume.as_ref(), crate::events::now_ms());
                folders.extend(
                    details
                        .into_iter()
                        .map(|row| (row.path, row.bytes.unwrap())),
                );
                marks.extend(row.interruption.clone());
                let Some(paused) = paused else {
                    return (row.bytes.expect("the walk completes"), changes, marks);
                };
                if let Some(earlier) = &resume {
                    assert_eq!(
                        paused.started_at_ms, earlier.started_at_ms,
                        "the root never restarts"
                    );
                }
                changes += usize::from(change(&paused));
                resume = Some(paused);
            }
        };
        let fresh = |root: &Path| {
            measure(
                root,
                &mut ScanBudget {
                    deadline: Instant::now() + Duration::from_secs(10),
                    remaining: 10_000,
                    pace: None,
                },
            )
            .bytes
            .unwrap()
        };
        let mut pending = vec![
            (nested.clone(), PathBuf::from("churn/nested"), 1),
            (churn.clone(), PathBuf::from("churn"), 0),
        ];
        let (resumed, changes, marks) = walk(
            root,
            Box::new(move |paused| {
                let Some(&(ref path, ref relative, field)) = pending.last() else {
                    return false;
                };
                let split = paused.relist.iter().find(|entry| &entry.dir == relative);
                if !split.is_some_and(|entry| entry.skip > 0 && entry.counted[field] > 0) {
                    return false;
                }
                fs::write(path.join("added"), vec![4u8; 7000]).unwrap();
                pending.pop();
                true
            }),
        );
        assert_eq!(
            changes, 2,
            "both nested splits changed after counting bytes and shares"
        );
        assert!(marks.is_empty(), "{marks:?}");
        assert_eq!(resumed, fresh(root));

        let flat = tempfile::tempdir().unwrap();
        for index in 0..40 {
            fs::write(flat.path().join(format!("f{index}")), vec![5u8; 5000]).unwrap();
        }
        let mut once = Some(flat.path().join("added"));
        let (resumed, changes, marks) = walk(
            flat.path(),
            Box::new(move |paused| {
                let split = paused
                    .relist
                    .iter()
                    .any(|entry| entry.dir.as_os_str().is_empty() && entry.skip > 0);
                match once.take_if(|_| split) {
                    Some(added) => {
                        fs::write(added, b"x").unwrap();
                        true
                    }
                    None => false,
                }
            }),
        );
        assert_eq!((changes, marks), (1, vec!["root-changed".to_string()]));
        assert_eq!(resumed, fresh(flat.path()));
        let mut sized: Vec<_> = folders.into_iter().collect();
        sized.sort();
        let tracked = [&churn, &nested, &sib, &sib.join("b"), &sib.join("b/c")];
        let measured: Vec<_> = (tracked.iter())
            .map(|path| (path.to_path_buf(), fresh(path)))
            .collect();
        assert_eq!(sized, measured, "each folder matches a walk of its own");

        // a checkpoint without subtotals still sizes the folders opened after it
        let (mut resume, mut late, mut lost) = (None::<RootProgress>, Vec::new(), false);
        let row = loop {
            let mut budget = ScanBudget {
                deadline: Instant::now() + Duration::from_secs(10),
                remaining: 8,
                pace: None,
            };
            let (row, paused, details) =
                measure_resumable(root, &mut budget, resume.as_ref(), crate::events::now_ms());
            if lost {
                late.extend(details);
            }
            let Some(mut paused) = paused else { break row };
            if !lost && !paused.folders.is_empty() {
                paused.folders.clear();
                paused.folders_known = false;
                lost = true;
            }
            resume = Some(paused);
        };
        assert!(lost && !late.is_empty() && !row.folders_known);
        assert_eq!(row.bytes, Some(fresh(root)));
        for folder in late {
            assert_eq!(folder.bytes, Some(fresh(&folder.path)));
        }
    }

    #[test]
    fn a_checkpoint_never_resumes_into_an_emptied_or_stale_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::metadata(dir.path()).unwrap();
        let now = crate::events::now_ms();
        let checkpoint = |started_at_ms: u64, updated_at_ms: u64| RootProgress {
            started_at_ms,
            path: dir.path().to_path_buf(),
            root_dev: root.dev(),
            root_ino: root.ino(),
            bytes: 103 << 30,
            unreadable: false,
            pending: vec![PathBuf::from("gone")],
            relist: Vec::new(),
            shared: 0,
            updated_at_ms,
            folders: Vec::new(),
            folders_known: false,
        };
        // emptied after the checkpoint began
        let emptied = resume_state(
            dir.path(),
            &root,
            Some(&checkpoint(now - 60_000, now - 60_000)),
            now,
        );
        assert_eq!(emptied.bytes, 0);
        fs::write(dir.path().join("kept"), b"x").unwrap();
        let root = fs::metadata(dir.path()).unwrap();
        let fresh = resume_state(dir.path(), &root, Some(&checkpoint(now, now)), now + 1);
        assert_eq!(
            fresh.bytes,
            103 << 30,
            "a recent checkpoint of a live root resumes"
        );
        let days_long = checkpoint(now - 3 * MAX_CHECKPOINT_IDLE_MS, now - 60_000);
        assert_eq!(
            resume_state(dir.path(), &root, Some(&days_long), now).bytes,
            103 << 30,
            "a walk still advancing keeps its progress however long it runs"
        );
        let abandoned = checkpoint(
            now - 3 * MAX_CHECKPOINT_IDLE_MS,
            now - MAX_CHECKPOINT_IDLE_MS - 1,
        );
        assert_eq!(
            resume_state(dir.path(), &root, Some(&abandoned), now).bytes,
            0
        );
    }

    #[test]
    fn disk_cache_outputs_require_canonical_owned_paths() {
        {
            let root = tempfile::tempdir().unwrap();
            let owned = root.path().join("scratch-m20320-cache");
            let other_owned = root.path().join("workspace-r59163-output");
            let ambiguous = root.path().join("scratch-m20320-r59163");
            fs::create_dir(&owned).unwrap();
            fs::create_dir(&other_owned).unwrap();
            fs::create_dir(&ambiguous).unwrap();
            fs::write(owned.join("data"), [1; 8192]).unwrap();
            fs::write(other_owned.join("data"), [2; 8192]).unwrap();
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("evidence"), b"keep").unwrap();
            std::os::unix::fs::symlink(outside.path(), root.path().join("scratch-p47861-link"))
                .unwrap();

            let inventory = temporary_roots_for_refresh(root.path());
            assert_eq!(inventory.status, None);
            assert_eq!(inventory.roots.len(), 3);
            assert_eq!(inventory.owners.get(&owned), Some(&"m20320".to_string()));
            assert_eq!(
                inventory.owners.get(&other_owned),
                Some(&"r59163".to_string())
            );
            assert!(!inventory.owners.contains_key(&ambiguous));
            assert!(inventory.unmeasured.iter().any(|(path, _, status)| {
                path.ends_with("scratch-p47861-link") && status == &"symlink"
            }));
            for (path, owner) in [(&owned, "m20320"), (&other_owned, "r59163")] {
                let row = measure(
                    path,
                    &mut ScanBudget {
                        deadline: Instant::now() + Duration::from_secs(10),
                        remaining: 32,
                        pace: None,
                    },
                );
                assert_eq!(row.status, "complete");
                assert!(row.bytes.unwrap() >= 8192);
                assert_eq!(inventory.owners.get(path).map(String::as_str), Some(owner));
            }

            let linked_root = root.path().join("foreign-root");
            std::os::unix::fs::symlink(outside.path(), &linked_root).unwrap();
            let rejected = temporary_roots_for_refresh(&linked_root);
            assert!(rejected.roots.is_empty());
            assert_eq!(rejected.status, Some("symlink"));
            assert!(outside.path().join("evidence").is_file());
        }

        {
            let sessions = vec![
                session_with_worktree("s7", Some("task:proj-1")),
                session_with_worktree("s1", Some("task:proj-2")),
                session_with_worktree("s9", None),
            ];
            assert_eq!(
                super::owner_for_worktree_id("task:proj-1", &sessions),
                Some("s7".to_string())
            );
            assert_eq!(super::owner_for_worktree_id("task:proj-9", &sessions), None);
            assert_eq!(super::owner_for_worktree_id("proj-1", &sessions), None);
            assert_eq!(
                super::owner_for_worktree_id("task:proj-1-extra", &sessions),
                None
            );
            let dupes = vec![
                session_with_worktree("s1", Some("task:dup")),
                session_with_worktree("s2", Some("task:dup")),
            ];
            assert_eq!(super::owner_for_worktree_id("task:dup", &dupes), None);
        }
    }
}
