//! copy-on-write hydration of gitignored paths listed in `.worktreeinclude`: clones matching paths from the primary checkout with APFS `clonefile(2)` or Linux `FICLONE` on the same volume; dependency trees stay skipped across volumes. included local environment files are copied once as regular files keeping the donor mode. a failed copy returns an error so setup cannot report the tree ready. file contents are never logged.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) const LOCKFILE_NAMES: &[&str] = &[
    "bun.lock",
    "bun.lockb",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
];

#[derive(Clone, Copy, Default)]
struct HydrationCounts {
    discovered: u64,
    ignored: u64,
    entries: u64,
    file_bytes: u64,
    disk_checks: u64,
    copy_stat_ns: u64,
    disk_resolve_ns: u64,
    disk_check_ns: u64,
    file_clone_ns: u64,
    file_copy_ns: u64,
    directory_metadata_ns: u64,
    comparison_pairs: u64,
    comparison_files: u64,
    comparison_bytes: u64,
    comparison_us: u64,
}

#[derive(Clone, Copy)]
struct HydrationObservation {
    phase: &'static str,
    counts: HydrationCounts,
    reported_at: Instant,
}

// a phase that walks a large tree (hundreds of thousands of entries) would otherwise log nothing between start and end.
const HYDRATION_PROGRESS_INTERVAL: Duration = Duration::from_secs(15);
const HYDRATION_PROGRESS_CHECK_ENTRIES: u64 = 1024;

thread_local! {
    static HYDRATION_OBSERVATION: Cell<Option<HydrationObservation>> = const { Cell::new(None) };
}

fn observe_hydration(update: impl FnOnce(&mut HydrationCounts)) {
    HYDRATION_OBSERVATION.with(|slot| {
        if let Some(mut observation) = slot.get() {
            update(&mut observation.counts);
            slot.set(Some(observation));
        }
    });
}

// nanoseconds internally so short operations do not round down per entry; timers never emit records.
struct HydrationOperation {
    started: Option<Instant>,
    counter: fn(&mut HydrationCounts) -> &mut u64,
}

impl HydrationOperation {
    fn start(counter: fn(&mut HydrationCounts) -> &mut u64) -> Self {
        Self {
            started: HYDRATION_OBSERVATION.with(|slot| slot.get().map(|_| Instant::now())),
            counter,
        }
    }
}

impl Drop for HydrationOperation {
    fn drop(&mut self) {
        if let Some(started) = self.started {
            let elapsed = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            observe_hydration(|counts| {
                let counter = (self.counter)(counts);
                *counter = counter.saturating_add(elapsed);
            });
        }
    }
}

fn observe_hydration_entry(meta: &fs::Metadata) {
    observe_hydration_count(if meta.is_file() { meta.len() } else { 0 });
}

fn observe_hydration_count(file_bytes: u64) {
    HYDRATION_OBSERVATION.with(|slot| {
        let Some(mut observation) = slot.get() else {
            return;
        };
        observation.counts.entries += 1;
        observation.counts.file_bytes += file_bytes;
        if observation.counts.entries % HYDRATION_PROGRESS_CHECK_ENTRIES == 0
            && observation.reported_at.elapsed() >= HYDRATION_PROGRESS_INTERVAL
        {
            observation.reported_at = Instant::now();
            eprintln!(
                "worktree: hydration at_ms={} phase={} event=progress entries={} file_bytes={}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
                observation.phase,
                observation.counts.entries,
                observation.counts.file_bytes,
            );
        }
        slot.set(Some(observation));
    });
}

pub(crate) struct HydrationTrace<'a> {
    phase: &'static str,
    stage: &'static str,
    entry: Option<&'a str>,
    started: Instant,
    before: HydrationCounts,
    previous: Option<HydrationObservation>,
    owns_observation: bool,
}

impl HydrationTrace<'static> {
    pub(crate) fn start(phase: &'static str) -> Self {
        let previous = HYDRATION_OBSERVATION.with(|slot| {
            slot.replace(Some(HydrationObservation {
                phase,
                counts: HydrationCounts::default(),
                reported_at: Instant::now(),
            }))
        });
        let build = crate::build_info::current();
        eprintln!(
            "worktree: hydration source={} dirty={} host={:?} pid={}",
            build.git_sha,
            build.git_dirty,
            tm_machine::machine::hostname().unwrap_or_default(),
            std::process::id(),
        );
        let mut trace = Self::step("total", None).expect("hydration observation is active");
        trace.previous = previous;
        trace.owns_observation = true;
        trace
    }
}

impl<'a> HydrationTrace<'a> {
    fn step(stage: &'static str, entry: Option<&'a str>) -> Option<Self> {
        let observation = HYDRATION_OBSERVATION.with(Cell::get)?;
        let trace = Self {
            phase: observation.phase,
            stage,
            entry,
            started: Instant::now(),
            before: observation.counts,
            previous: None,
            owns_observation: false,
        };
        trace.write("start", observation.counts);
        Some(trace)
    }

    fn write(&self, event: &str, counts: HydrationCounts) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        if event == "start" {
            eprintln!(
                "worktree: hydration at_ms={timestamp} phase={} stage={} entry={:?} event=start",
                self.phase, self.stage, self.entry,
            );
            return;
        }
        eprintln!(
            "worktree: hydration at_ms={timestamp} phase={} stage={} entry={:?} event={event} elapsed_ms={} discovered={} ignored={} entries={} file_bytes={} disk_checks={} copy_stat_us={} disk_resolve_us={} disk_check_us={} file_clone_us={} file_copy_us={} directory_metadata_us={} comparison_pairs={} comparison_files={} comparison_bytes={} comparison_us={}",
            self.phase,
            self.stage,
            self.entry,
            self.started.elapsed().as_millis(),
            counts.discovered.saturating_sub(self.before.discovered),
            counts.ignored.saturating_sub(self.before.ignored),
            counts.entries.saturating_sub(self.before.entries),
            counts.file_bytes.saturating_sub(self.before.file_bytes),
            counts.disk_checks.saturating_sub(self.before.disk_checks),
            counts.copy_stat_ns.saturating_sub(self.before.copy_stat_ns) / 1_000,
            counts
                .disk_resolve_ns
                .saturating_sub(self.before.disk_resolve_ns)
                / 1_000,
            counts
                .disk_check_ns
                .saturating_sub(self.before.disk_check_ns)
                / 1_000,
            counts
                .file_clone_ns
                .saturating_sub(self.before.file_clone_ns)
                / 1_000,
            counts.file_copy_ns.saturating_sub(self.before.file_copy_ns) / 1_000,
            counts
                .directory_metadata_ns
                .saturating_sub(self.before.directory_metadata_ns)
                / 1_000,
            counts
                .comparison_pairs
                .saturating_sub(self.before.comparison_pairs),
            counts
                .comparison_files
                .saturating_sub(self.before.comparison_files),
            counts
                .comparison_bytes
                .saturating_sub(self.before.comparison_bytes),
            counts
                .comparison_us
                .saturating_sub(self.before.comparison_us),
        );
    }
}

impl Drop for HydrationTrace<'_> {
    fn drop(&mut self) {
        if let Some(observation) = HYDRATION_OBSERVATION.with(Cell::get) {
            self.write("end", observation.counts);
        }
        if self.owns_observation {
            HYDRATION_OBSERVATION.with(|slot| slot.set(self.previous));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HydrateReport {
    pub deferred: bool,
    pub cloned: Vec<String>,
    pub skipped: Vec<String>,
    /// clone errors (not volume or lockfile skips): when nothing cloned and this is non-empty, the tree is missing every hydrated path, so the caller fails fast instead of returning a broken tree with exit 0.
    pub failed: Vec<String>,
    pub warnings: Vec<String>,
    /// workspace symlinks removed from fresh node_modules (dead or donor-only targets), relative to the worktree root, for the package manager to recreate.
    pub pruned_links: Vec<String>,
    /// nested package copies removed because an ancestor node_modules provides the same package at the identical version, so imports resolve one coherent copy.
    pub pruned_duplicates: Vec<String>,
    /// donor-checkout links repointed at the same path inside the worktree so it resolves its own workspace packages without an install.
    pub repointed_links: Vec<String>,
    /// node_modules entries skipped by a lockfile mismatch that also missed the shared install cache; passed to [`populate_install_cache`] after setup succeeds so the next worktree with that lockfile hits.
    pub cache_misses: Vec<String>,
    /// large tracked files replaced by a clone of the donor's byte-identical file, and the bytes shared.
    pub shared_tracked: Vec<String>,
    pub shared_tracked_bytes: u64,
}

/// tests point the install cache at a tempdir through this; an empty value disables it.
pub const INSTALL_CACHE_ENV_OVERRIDE: &str = "TM_WORKTREE_INSTALL_CACHE_DIR";

use crate::process_env::{MISE_TRUSTED_CONFIG_PATHS_ENV, mise_trusted_config_paths};

#[derive(Debug, Clone, PartialEq, Eq)]
struct IncludePattern {
    negated: bool,
    raw: String,
    same_source: bool,
}

fn trusted_mise_configs(donor: &Path) -> Vec<PathBuf> {
    let mut command = Command::new("mise");
    command
        .args(["trust", "--show"])
        .current_dir(donor)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(output) =
        crate::session_resources::run_command_with_timeout(command, Duration::from_secs(5))
    else {
        return Vec::new();
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| line.strip_suffix(": trusted"))
        .map(|shown| match (shown.strip_prefix("~/"), &home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(shown),
        })
        .collect()
}

/// trusts the new checkout's mise config for later plain shells (`tm exec`, a terminal) when the donor's is trusted and the bytes are identical; a branch that edits it stays untrusted until reviewed. setup and session children trust their own checkout through the environment either way. returns a warning on failure.
pub fn trust_matching_mise_config(donor: &Path, target: &Path) -> Option<String> {
    let trusted = trusted_mise_configs(donor);
    for name in ["mise.toml", ".mise.toml"] {
        let (donor_file, target_file) = (donor.join(name), target.join(name));
        let (Ok(donor_bytes), Ok(target_bytes)) = (fs::read(&donor_file), fs::read(&target_file))
        else {
            continue;
        };
        if donor_bytes != target_bytes
            || !trusted
                .iter()
                .any(|path| *path == donor || *path == donor_file)
        {
            continue;
        }
        let mut command = Command::new("mise");
        command
            .arg("trust")
            .arg(&target_file)
            .current_dir(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match crate::session_resources::run_command_with_timeout(command, Duration::from_secs(10)) {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                return Some(format!(
                    "mise trust {} failed: {}",
                    target_file.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Err(error) => return Some(format!("mise trust {name}: {error:#}")),
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HydrationPhase {
    Creation,
    Roots,
    Remaining,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedTreeEstimate {
    tree_oid: String,
    block: u64,
    tracked_bytes: u64,
    has_include: bool,
}

fn tree_estimate_cache_path(repo: &Path, timeout: Duration) -> Option<PathBuf> {
    let mut command = tm_machine::git::command("git");
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--git-common-dir"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let common = crate::session_resources::run_command_with_timeout(command, timeout)
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let p = PathBuf::from(s);
            if p.is_absolute() { p } else { repo.join(p) }
        })
        .unwrap_or_else(|| repo.to_path_buf());
    let canonical = fs::canonicalize(&common).unwrap_or(common);
    let key = crate::federation::sha256_hex(canonical.as_os_str().as_bytes());
    let dir = crate::paths::state_dir().ok()?.join("worktree-size-cache");
    Some(dir.join(format!("{key}.json")))
}

fn resolve_local_tree_oid(repo: &Path, base: &str, timeout: Duration) -> Option<String> {
    let mut command = tm_machine::git::command("git");
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{tree}}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = crate::session_resources::run_command_with_timeout(command, timeout).ok()?;
    if !out.status.success() {
        return None;
    }
    let oid = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(oid)
}

fn is_blob_mode(mode: &str) -> bool {
    matches!(mode, "100644" | "100755" | "120000")
}

/// update a cached tree-size estimate via `diff-tree` + `cat-file --batch-check` on only the
/// changed blobs so worktree creation avoids reading all 70k+ blob sizes with `ls-tree -r -t -l`.
fn incremental_tree_estimate(
    repo: &Path,
    cached: &CachedTreeEstimate,
    target_tree: &str,
    block: u64,
    timeout: Duration,
) -> Option<(u64, bool)> {
    use std::io::Seek;

    let mut diff_cmd = tm_machine::git::command("git");
    diff_cmd
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(repo)
        .args([
            "diff-tree",
            "-r",
            "-t",
            "--raw",
            "--no-renames",
            "-z",
            &cached.tree_oid,
            target_tree,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let diff = crate::session_resources::run_command_with_timeout(diff_cmd, timeout).ok()?;
    if !diff.status.success() {
        return None;
    }

    struct DiffEntry<'a> {
        old_mode: &'a str,
        new_mode: &'a str,
        old_oid: &'a str,
        new_oid: &'a str,
        path: &'a [u8],
    }

    let mut tokens = diff
        .stdout
        .split(|byte| *byte == 0)
        .filter(|t| !t.is_empty());
    let mut entries = Vec::new();
    let mut needed_oids = BTreeSet::<&str>::new();
    while let Some(meta_bytes) = tokens.next() {
        let path = tokens.next()?;
        let meta = std::str::from_utf8(meta_bytes).ok()?.strip_prefix(':')?;
        let mut fields = meta.split_ascii_whitespace();
        let old_mode = fields.next()?;
        let new_mode = fields.next()?;
        let old_oid = fields.next()?;
        let new_oid = fields.next()?;
        let _status = fields.next()?;
        if is_blob_mode(old_mode) {
            needed_oids.insert(old_oid);
        }
        if is_blob_mode(new_mode) {
            needed_oids.insert(new_oid);
        }
        entries.push(DiffEntry {
            old_mode,
            new_mode,
            old_oid,
            new_oid,
            path,
        });
    }
    if needed_oids.len() > 10_000 {
        return None;
    }

    let mut sizes = HashMap::<String, u64>::with_capacity(needed_oids.len());
    if !needed_oids.is_empty() {
        let mut input = tempfile::tempfile().ok()?;
        let ordered: Vec<&str> = needed_oids.into_iter().collect();
        for oid in &ordered {
            writeln!(input, "{oid}").ok()?;
        }
        input.rewind().ok()?;
        let mut cat_cmd = tm_machine::git::command("git");
        cat_cmd
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("-C")
            .arg(repo)
            .args(["cat-file", "--batch-check=%(objectsize)"])
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let cat = crate::session_resources::run_command_with_timeout(cat_cmd, timeout).ok()?;
        if !cat.status.success() {
            return None;
        }
        let stdout = std::str::from_utf8(&cat.stdout).ok()?;
        let mut lines = stdout.lines();
        for oid in &ordered {
            let size: u64 = lines.next()?.trim().parse().ok()?;
            sizes.insert((*oid).to_string(), size);
        }
    }

    let allocated = |size: u64| size.div_ceil(block).saturating_mul(block) as i128;
    let mut bytes = cached.tracked_bytes as i128;
    let mut has_include = cached.has_include;
    for entry in entries {
        if entry.old_mode != "000000" {
            bytes -= block as i128;
            if is_blob_mode(entry.old_mode) {
                bytes -= allocated(*sizes.get(entry.old_oid)?);
            }
        }
        if entry.new_mode != "000000" {
            bytes += block as i128;
            if is_blob_mode(entry.new_mode) {
                bytes += allocated(*sizes.get(entry.new_oid)?);
            }
        }
        if entry.path == b".worktreeinclude" {
            has_include = entry.new_mode != "000000";
        }
    }
    Some((bytes.max(block as i128) as u64, has_include))
}

/// estimates peak writes before publishing: tracked blobs are already written by git; same-volume hydration shares their data blocks but allocates metadata per cloned entry. setup commands and concurrent writers stay subject to the runtime floor checks.
pub(crate) fn estimate_creation_bytes(
    repo: &Path,
    donor: &Path,
    target: &Path,
    base: &str,
    no_hydrate: bool,
) -> Result<u64> {
    let existing = target
        .ancestors()
        .find(|path| path.exists())
        .context("find worktree destination for size estimate")?;
    let block = fs::metadata(existing)?.blksize().max(1);
    let allocated = |size: u64| size.div_ceil(block).saturating_mul(block);
    let budget = crate::git_operations::git_budget();
    let cache_path = tree_estimate_cache_path(repo, budget);
    let tree_oid = resolve_local_tree_oid(repo, base, budget);
    let cached = cache_path
        .as_ref()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<CachedTreeEstimate>(&bytes).ok());

    let (mut bytes, has_include) = if let (Some(oid), Some(hit)) = (&tree_oid, &cached)
        && hit.block == block
        && hit.tree_oid == *oid
    {
        (hit.tracked_bytes, hit.has_include)
    } else if let (Some(oid), Some(hit)) = (&tree_oid, &cached)
        && hit.block == block
        && let Some((updated, inc)) = incremental_tree_estimate(repo, hit, oid, block, budget)
    {
        if let Some(path) = &cache_path {
            let _ = crate::paths::atomic_write_json_private(
                path,
                &CachedTreeEstimate {
                    tree_oid: oid.clone(),
                    block,
                    tracked_bytes: updated,
                    has_include: inc,
                },
            );
        }
        (updated, inc)
    } else {
        let tree = sized_tree_listing(repo, &["ls-tree", "-r", "-t", "-l", "-z", base], budget)
            .context("cannot estimate worktree checkout")?;
        let mut tracked_bytes = allocated(tree.len() as u64).saturating_add(block);
        let mut inc = false;
        for row in tree.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
            let tab = row
                .iter()
                .position(|byte| *byte == b'\t')
                .context("invalid git tree entry")?;
            let header = std::str::from_utf8(&row[..tab])?;
            let size = header
                .split_whitespace()
                .nth(3)
                .context("missing git tree size")?;
            tracked_bytes = tracked_bytes.saturating_add(block);
            if size != "-" {
                tracked_bytes = tracked_bytes.saturating_add(allocated(size.parse()?));
            }
            inc |= &row[tab + 1..] == b".worktreeinclude";
        }
        if let (Some(path), Some(oid)) = (
            &cache_path,
            tree_oid.or_else(|| resolve_local_tree_oid(repo, base, budget)),
        ) {
            let _ = crate::paths::atomic_write_json_private(
                path,
                &CachedTreeEstimate {
                    tree_oid: oid,
                    block,
                    tracked_bytes,
                    has_include: inc,
                },
            );
        }
        (tracked_bytes, inc)
    };
    if no_hydrate || !has_include {
        return Ok(bytes);
    }
    let include = crate::git_operations::run_git_with_timeout(
        repo,
        &["show", &format!("{base}:.worktreeinclude")],
        crate::git_operations::git_budget(),
    )?;
    if !include.status.success() {
        bail!("cannot read worktree include rules for size estimate");
    }
    let patterns = parse_include(std::str::from_utf8(&include.stdout)?);
    let mut paths = list_ignored_directories(donor, &patterns, true)?;
    paths.sort_by_key(|path| Path::new(path).components().count());
    let mut counted = Vec::<PathBuf>::new();
    for relative in paths {
        if matching_include(&relative, &patterns).is_none()
            || counted
                .iter()
                .any(|parent| Path::new(&relative).starts_with(parent))
        {
            continue;
        }
        let src = donor.join(&relative);
        let shared = same_volume(&src, target);
        if !shared && !is_local_environment_file(&relative) {
            continue;
        }
        let meta = match fs::symlink_metadata(&src) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        // creation publishes files only; directory writers check their next allocation while hydrating, so no donor subtree scan precedes launch.
        if meta.is_dir() {
            continue;
        }
        bytes = bytes.saturating_add(block);
        if !shared && meta.is_file() {
            bytes = bytes.saturating_add(allocated(meta.len()));
        }
        counted.push(PathBuf::from(relative));
    }
    Ok(bytes)
}

/// `ls-tree -l` output (NUL-terminated rows). `-l` reads every blob size, and in a blobless partial clone git lazily fetched each absent blob separately, writing one promisor pack each (9k packs slowed every ref lookup). absent blobs are fetched together first, as checkout prefetch does, and the listing never fetches.
pub(crate) fn sized_tree_listing(repo: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    let list = || -> Result<Vec<u8>> {
        let mut command = tm_machine::git::command("git");
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = crate::session_resources::run_command_with_timeout(command, timeout)?;
        if !output.status.success() {
            bail!(
                "git {args:?} failed in {}: {}",
                repo.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    };
    let listing = match list() {
        Ok(listing) => listing,
        Err(first_error) => {
            // a partial clone can hold a commit without its trees (treeless or concurrent fetch), so ls-tree under GIT_NO_LAZY_FETCH fails first: fetch the commit and its trees in one blobless pass when a promisor remote exists.
            let Some(target) = args.last().copied().filter(|arg| !arg.starts_with('-')) else {
                return Err(first_error);
            };
            let Some(remote) = crate::git_operations::select_promisor_remote(repo, true, timeout)
                .ok()
                .flatten()
            else {
                return Err(first_error);
            };
            // read the tree id from the local commit header: `rev-parse <commit>^{tree}` can fetch the tree before this fetch.
            let commit = crate::git_operations::run_git_with_timeout(
                repo,
                &["cat-file", "commit", target],
                timeout,
            )
            .ok()
            .filter(|out| out.status.success());
            let tree = commit.as_ref().and_then(|out| {
                let header = out.stdout.split(|byte| *byte == b'\n').next()?;
                std::str::from_utf8(header.strip_prefix(b"tree ")?).ok()
            });
            let tree = tree.filter(|oid| {
                matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
            let resolved = tree
                .map(str::to_owned)
                .or_else(|| {
                    crate::git_operations::run_git_with_timeout(
                        repo,
                        &["rev-parse", "--verify", "--quiet", target],
                        timeout,
                    )
                    .ok()
                    .filter(|out| out.status.success())
                    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                    .filter(|oid| !oid.is_empty())
                })
                .unwrap_or_else(|| target.to_string());
            let exact_tree = ["--refetch", resolved.as_str()];
            let wants = if tree.is_some() {
                &exact_tree[..]
            } else {
                &exact_tree[1..]
            };
            if !crate::git_operations::fetch_promisor_objects(
                repo,
                &remote,
                wants,
                Stdio::null(),
                timeout,
            )
            .is_ok_and(|out| out.status.success())
            {
                return Err(first_error);
            }
            list()?
        }
    };
    let absent = absent_blobs(&listing);
    if absent.is_empty() {
        return Ok(listing);
    }
    // a remote recording a partial-clone filter is the blob source even with its promisor flag false; prefer origin or a configured remote with a url over ad-hoc url-only promisor entries.
    let remote =
        crate::git_operations::select_promisor_remote(repo, true, timeout)?.with_context(|| {
            format!(
                "{} blobs listed by git {args:?} are absent and {} has no promisor remote",
                absent.len(),
                repo.display()
            )
        })?;
    let mut wanted = tempfile::tempfile().context("stage absent blob ids")?;
    for oid in &absent {
        writeln!(wanted, "{oid}")?;
    }
    io::Seek::rewind(&mut wanted)?;
    let fetched = crate::git_operations::fetch_promisor_objects(
        repo,
        &remote,
        &["--refetch", "--stdin"],
        wanted.into(),
        timeout,
    )?;
    if !fetched.status.success() {
        bail!(
            "fetch of {} absent blobs from {remote} failed in {}: {}",
            absent.len(),
            repo.display(),
            String::from_utf8_lossy(&fetched.stderr).trim()
        );
    }
    let listing = list()?;
    let left = absent_blobs(&listing).len();
    if left > 0 {
        bail!("{left} blobs listed by git {args:?} are still absent after fetching from {remote}");
    }
    Ok(listing)
}

fn absent_blobs(listing: &[u8]) -> BTreeSet<&str> {
    listing
        .split(|byte| *byte == 0)
        .filter_map(|row| {
            let tab = row.iter().position(|byte| *byte == b'\t')?;
            let header = std::str::from_utf8(&row[..tab]).ok()?;
            let mut fields = header.split_ascii_whitespace();
            let kind = fields.nth(1)?;
            let oid = fields.next()?;
            (kind == "blob" && fields.next() == Some("BAD")).then_some(oid)
        })
        .collect()
}

pub fn hydrate_for_creation(donor: &Path, target: &Path) -> Result<HydrateReport> {
    hydrate_selected(donor, target, HydrationPhase::Creation, true)
}

pub fn hydrate_roots(donor: &Path, target: &Path) -> Result<HydrateReport> {
    hydrate_selected(donor, target, HydrationPhase::Roots, false)
}

pub fn hydrate_remaining(donor: &Path, target: &Path) -> Result<HydrateReport> {
    hydrate_selected(donor, target, HydrationPhase::Remaining, false)
}

fn hydrate_selected(
    donor: &Path,
    target: &Path,
    phase: HydrationPhase,
    share_tracked: bool,
) -> Result<HydrateReport> {
    let _timing = HydrationTrace::start(match phase {
        HydrationPhase::Creation => "creation",
        HydrationPhase::Roots => "roots",
        HydrationPhase::Remaining => "remaining",
    });
    // staging dirs drop before this guard, so the close runs after their fds are shut.
    let _release_handles = HydrationHandleGuard { root: target };
    let mut report = HydrateReport::default();
    let sharing =
        share_tracked && same_volume(donor, target) && exclude_hydration_staging(target).is_ok();
    std::thread::scope(|scope| {
        let mut refresh = None;
        if sharing {
            let configured = crate::config_engine::worktree_setting(|cfg| cfg.share_budget_secs);
            let budget = Duration::from_secs(configured.map_or(20, |secs| u64::from(secs.get())));
            let deadline = Instant::now() + budget;
            share_tracked_files(donor, target, &mut report, deadline);
            // only tracked stat data changes. refresh it alongside ignored paths, joining before setup sees the tree.
            if !report.shared_tracked.is_empty() {
                refresh = std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                            let _ = crate::git_operations::run_git_with_timeout(
                                target,
                                &["update-index", "-q", "--refresh"],
                                remaining,
                            );
                        }
                    })
                    .ok();
            }
        }
        hydrate_included(donor, target, phase, report, sharing, refresh)
    })
}

fn hydrate_included(
    donor: &Path,
    target: &Path,
    phase: HydrationPhase,
    mut report: HydrateReport,
    staging_excluded: bool,
    refresh: Option<std::thread::ScopedJoinHandle<'_, ()>>,
) -> Result<HydrateReport> {
    let include_path = target.join(".worktreeinclude");
    let Ok(text) = fs::read_to_string(&include_path) else {
        return Ok(report);
    };
    let patterns = parse_include(&text);
    if patterns.is_empty() {
        return Ok(report);
    }
    // a branch forked before the donor marked its outputs same-source has no directive of its own; the donor's marking still guards them. only a missing donor file means no marking: an unreadable one could hold it, so it stops hydration.
    let donor_include = donor.join(".worktreeinclude");
    let donor_patterns = match fs::read_to_string(&donor_include) {
        Ok(text) => parse_include(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "read donor {} to check its same-source outputs",
                    donor_include.display()
                )
            });
        }
    };
    if !staging_excluded {
        exclude_hydration_staging(target)?;
    }
    let declared_roots = phase != HydrationPhase::Remaining;
    report.deferred = phase == HydrationPhase::Creation
        && patterns
            .iter()
            .any(|pattern| !pattern.negated && !pattern.raw.trim_end_matches('/').contains('/'));
    let disk = crate::windows::WorktreeDiskGuard::resolve(target)?;
    observe_hydration(|counts| counts.disk_checks += 1);
    disk.check()?;

    // the donor's ignore rules can include a co-tenant's uncommitted edit: only paths the new tree's own rules ignore may be copied, or it starts dirty.
    let discovered = {
        let _timing = HydrationTrace::step("discovery", None);
        let paths = list_ignored_directories(donor, &patterns, declared_roots)?;
        observe_hydration(|counts| counts.discovered += paths.len() as u64);
        paths
    };
    let mut ignored = {
        let _timing = HydrationTrace::step("target_ignore", None);
        let paths = ignored_in(target, discovered)?;
        observe_hydration(|counts| counts.ignored += paths.len() as u64);
        paths
    };
    ignored.sort_by_key(|path| path.bytes().filter(|byte| *byte == b'/').count());
    let same_volume = same_volume(donor, target);
    if !same_volume {
        report.warnings.push(format!(
            "donor {} and worktree {} are on different volumes; skipped copy-on-write hydration except included local environment files",
            donor.display(),
            target.display()
        ));
    }

    let mut selected = Vec::new();
    for relative in ignored {
        let Some(pattern) = matching_include(&relative, &patterns) else {
            continue;
        };
        if declared_roots && !declared_root_match(&relative, &pattern.raw) {
            continue;
        }
        // background setup may already have installed these: do not compare lockfiles or record cache misses for existing output.
        if fs::symlink_metadata(target.join(&relative)).is_ok() {
            report.skipped.push(relative);
            continue;
        }
        if phase == HydrationPhase::Creation
            && fs::symlink_metadata(donor.join(&relative))?.is_dir()
        {
            report.deferred = true;
            continue;
        }
        let requires_same_source = pattern.same_source
            || matching_include(&relative, &donor_patterns).is_some_and(|p| p.same_source);
        selected.push((relative, requires_same_source));
    }
    // resolve source identity before copying dependencies: an unreadable head found later wastes earlier copies.
    let same_source = if selected.iter().any(|(_, required)| *required) {
        // git diff would otherwise rehash all shared files again against the old index.
        if let Some(refresh) = refresh {
            let _ = refresh.join();
        }
        source_trees_match(donor, target)?
    } else {
        true
    };
    for (relative, requires_same_source) in selected {
        if requires_same_source && !same_source {
            report.skipped.push(relative.clone());
            report.warnings.push(format!(
                "skipped {relative}: donor and worktree sources differ"
            ));
            continue;
        }
        // each entry can write, so the floor is re-read before every one.
        observe_hydration(|counts| counts.disk_checks += 1);
        disk.check()?;
        // clonefile cannot cross volumes, so dependency trees stay unhydrated; an environment file is one regular file and a failed copy returns before setup can report ready.
        if !same_volume {
            if is_dependency_path(&relative) {
                if !try_hydrate_from_install_cache(donor, target, &relative, &mut report)? {
                    // the install that follows fills the volume-local cache so the next tree with this lockfile clones it.
                    report.cache_misses.push(relative.clone());
                    report.skipped.push(relative);
                }
                continue;
            }
            if !is_local_environment_file(&relative) {
                report.skipped.push(relative);
                continue;
            }
            let src = donor.join(&relative);
            let dst = target.join(&relative);
            // any dirent blocks the exclusive publish, including a dangling link `exists` misses.
            if fs::symlink_metadata(&dst).is_ok() {
                report.skipped.push(relative);
                continue;
            }
            let parent = dst
                .parent()
                .context("environment destination has no parent")?;
            let staging = fs::create_dir_all(parent)
                .and_then(|()| {
                    tempfile::Builder::new()
                        .prefix(".tm-hydrate-")
                        .tempdir_in(parent)
                })
                .with_context(|| {
                    format!(
                        "required local environment copy failed for {relative}: prepare {}",
                        parent.display()
                    )
                })?;
            let entry = staging.path().join("entry");
            let _entry_timing = HydrationTrace::step("entry", Some(&relative));
            let copied = {
                let _timing = HydrationTrace::step("copy", Some(&relative));
                copy_included_environment_file(&src, &entry)
            };
            if let Err(error) = copied {
                bail!("required local environment copy failed for {relative}: {error:#}");
            }
            let published = {
                let _timing = HydrationTrace::step("publication", Some(&relative));
                publish_hydration_entry(&entry, &dst)?
            };
            if published {
                report.cloned.push(relative.clone());
            } else {
                report.skipped.push(relative.clone());
            }
            continue;
        }
        if should_skip_node_modules_lockfile(&relative, donor, target)? {
            if try_hydrate_from_install_cache(donor, target, &relative, &mut report)? {
                continue;
            }
            report.skipped.push(relative.clone());
            report.cache_misses.push(relative.clone());
            report.warnings.push(format!(
                "skipped {relative}: donor and worktree lockfiles differ"
            ));
            continue;
        }
        let src = donor.join(&relative);
        let dst = target.join(&relative);
        // any dirent blocks the exclusive publish, including a dangling link `exists` misses.
        if fs::symlink_metadata(&dst).is_ok() {
            report.skipped.push(relative);
            continue;
        }
        let cloned = clone_hydration_entry(donor, target, &src, &relative, &mut report);
        match cloned {
            Ok(true) => {
                report.cloned.push(relative);
            }
            Ok(false) => report.skipped.push(relative),
            Err(error) => {
                report.skipped.push(relative.clone());
                report.failed.push(relative.clone());
                report
                    .warnings
                    .push(format!("skipped {relative}: {error:#} (no byte copy)"));
            }
        }
    }
    if !report.pruned_duplicates.is_empty() {
        report.warnings.push(format!(
            "pruned {} redundant nested package copies already resolved from an ancestor node_modules",
            report.pruned_duplicates.len()
        ));
    }
    Ok(report)
}

struct HydrationHandleGuard<'a> {
    root: &'a Path,
}

impl Drop for HydrationHandleGuard<'_> {
    fn drop(&mut self) {
        release_process_hydration_handles(self.root);
    }
}

pub(crate) fn path_is_hydration_staging(path: &Path) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .as_bytes()
            .starts_with(b".tm-hydrate-")
    })
}

/// drop this process's cwd and open fds on staging under `root`; removal scans exclude this process, so this stops handles surviving into a later scanned process.
pub(crate) fn release_process_hydration_handles(root: &Path) {
    let root = canonical_root(root);
    leave_hydration_cwd(&root);
    close_hydration_fds(&root);
}

/// move off a staging directory before removal. closing fds here is unsafe: a daemon thread can still be hydrating this tree.
pub(crate) fn leave_hydration_cwd(root: &Path) {
    let root = canonical_root(root);
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
        if cwd.starts_with(&root) && path_is_hydration_staging(&cwd) {
            let _ = std::env::set_current_dir(&root);
        }
    }
}

fn canonical_root(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

fn close_hydration_fds(root: &Path) {
    let Ok(entries) = fs::read_dir("/dev/fd") else {
        return;
    };
    let fds: Vec<i32> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    // `entries` drops with the iterator, closing the /dev/fd directory fd: re-check each path so a recycled number is not closed blind.
    for fd in fds {
        let Some(path) = crate::process_env::open_fd_path(fd) else {
            continue;
        };
        if path.starts_with(root) && path_is_hydration_staging(&path) {
            unsafe { libc::close(fd) };
        }
    }
}

pub fn run_setup(target: &Path, commands: &[String]) -> Result<()> {
    let timeout = setup_timeout();
    let guard = crate::windows::WorktreeDiskGuard::resolve(target)?;
    for command in commands {
        let command = command.trim();
        if command.is_empty() {
            continue;
        }
        eprintln!(
            "worktree: setup `{command}` (stops after {}s without output or CPU use)...",
            timeout.as_secs()
        );
        observe_hydration(|counts| counts.disk_checks += 1);
        guard.check()?;
        let started = Instant::now();
        match run_shell_with_timeout(target, command, timeout, Some(&guard)) {
            Ok(output) if output.status.success() => {
                let elapsed = started.elapsed();
                eprintln!(
                    "worktree: setup `{command}` finished in {}s",
                    elapsed.as_secs()
                );
                if elapsed >= SETUP_SLOW_TAIL_AFTER {
                    for stream in [&output.stdout, &output.stderr] {
                        let text = String::from_utf8_lossy(stream);
                        let lines: Vec<&str> = text.lines().collect();
                        for line in &lines[lines.len().saturating_sub(SETUP_SLOW_TAIL_LINES)..] {
                            eprintln!("worktree: setup output: {line}");
                        }
                    }
                }
            }
            Ok(output) => bail!(
                "setup `{command}` {}\nstdout tail:\n{}\nstderr tail:\n{}",
                describe_setup_exit(output.status),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ),
            Err(error) => bail!("setup `{command}` failed: {error:#}"),
        }
    }
    Ok(())
}

/// how a setup shell ended, for launch receipts and reconcile answers: the exit code or the killing signal. name and number matter: sigkill is an external kill (oom, operator, sweep), sigsegv/sigbus a crash in the setup tool.
fn describe_setup_exit(status: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exited {code}"),
        (None, Some(sig)) => format!(
            "killed by {} ({sig})",
            crate::commands::wait::signal_name(sig)
        ),
        (None, None) => "exited".to_string(),
    }
}

const SETUP_SLOW_TAIL_AFTER: Duration = Duration::from_secs(30);
const SETUP_SLOW_TAIL_LINES: usize = 30;
const SETUP_DRAIN_GRACE: Duration = Duration::from_secs(2);
const SETUP_FLOOR_EVERY: Duration = Duration::from_millis(500);

fn setup_timeout() -> Duration {
    let configured = crate::config_engine::worktree_setting(|cfg| cfg.setup_timeout_secs);
    Duration::from_secs(configured.map_or(300, |secs| u64::from(secs.get())))
}

/// where `bun install` reads its package cache so it can `clonefile`; `None` leaves the inherited cache alone (already on the worktree's volume, or none exists there).
fn choose_bun_cache<'a>(
    tree_dev: u64,
    configured_dev: Option<u64>,
    candidates: &'a [(&'a Path, u64)],
) -> Option<&'a Path> {
    if configured_dev == Some(tree_dev) {
        return None;
    }
    candidates
        .iter()
        .find(|(_, dev)| *dev == tree_dev)
        .map(|(path, _)| *path)
}

/// a cache on another volume makes `bun install` copy every file. prefer the heavy-data cache, then one beside the worktree root, then one beside the git common dir; override a cross-volume cache when any shares the worktree's volume.
pub(crate) fn same_volume_bun_cache(target: &Path) -> Option<PathBuf> {
    let tree_dev = dev_for_path(target).ok()?;
    let configured = std::env::var_os("BUN_INSTALL_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".bun/install/cache"))
        });
    let configured_dev = configured
        .as_deref()
        .and_then(|path| dev_for_path(path).ok());
    let policy = crate::windows::local_policy().ok();
    let mut owned = Vec::new();
    if let Some(policy) = &policy {
        if let Some(heavy) = &policy.heavy_data_dir {
            owned.push(heavy.join("builders").join("bun-cache"));
        }
        if let Some(root) = &policy.worktree_root {
            owned.push(root.join(".bun-cache"));
        }
    }
    if let Ok(common) = git_common_dir(target) {
        owned.push(common.join("team-machine").join("bun-cache"));
    }
    let located: Vec<(PathBuf, u64)> = owned
        .into_iter()
        .filter_map(|path| dev_for_path(&path).ok().map(|dev| (path, dev)))
        .collect();
    let refs: Vec<(&Path, u64)> = located
        .iter()
        .map(|(path, dev)| (path.as_path(), *dev))
        .collect();
    let chosen = choose_bun_cache(tree_dev, configured_dev, &refs)?.to_path_buf();
    fs::create_dir_all(&chosen).ok()?;
    Some(chosen)
}

fn run_shell_with_timeout(
    dir: &Path,
    command: &str,
    timeout: Duration,
    disk: Option<&crate::windows::WorktreeDiskGuard>,
) -> Result<std::process::Output> {
    use std::os::unix::process::CommandExt;
    let mut shell = Command::new("sh");
    // each setup owns its group so a timeout also closes piped descendants holding the drains.
    shell.process_group(0);
    shell
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .stdin(Stdio::null())
        // setup output never inherits the cli stdout: it lands inside `--json` results, and a tool marking its stdout nonblocking mutates the shared file description, so a later large json write fails with eagain. diagnostics forward to stderr.
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let base_path = crate::headless_cli::path_with_login_tools()
        .map(|path| path.to_os_string())
        .or_else(|| std::env::var_os("PATH"));
    if let Some(path) = crate::process_env::prepend_mise_shims(base_path) {
        shell.env("PATH", path);
    }
    // a worktree outside mise's trusted config paths makes every shim fail with an untrusted-config error: trust the setup target for the setup child only, keeping any ambient trust list.
    shell.env(
        MISE_TRUSTED_CONFIG_PATHS_ENV,
        mise_trusted_config_paths(dir),
    );
    // bun copies every cached file across volumes: point the install at a cache on this worktree's volume so files are cloned.
    if let Some(cache) = same_volume_bun_cache(dir) {
        eprintln!(
            "worktree: bun package cache {} (same volume as the worktree)",
            cache.display()
        );
        shell.env("BUN_INSTALL_CACHE_DIR", &cache);
    }
    let mut child = shell
        .spawn()
        .with_context(|| format!("run worktree setup `{command}`"))?;
    // drain while the child runs (as `session_resources::run_command_with_timeout`) so output past the pipe buffer cannot deadlock; forward to stderr for live diagnostics without touching stdout.
    let forwarded = Arc::new(AtomicU64::new(0));
    let stdout_tail = Arc::new(Mutex::new(Vec::new()));
    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    let stdout_handle = std::thread::spawn({
        let stdout = child.stdout.take();
        let forwarded = Arc::clone(&forwarded);
        let tail = Arc::clone(&stdout_tail);
        move || forward_to_stderr(stdout, &forwarded, &tail)
    });
    let stderr_handle = std::thread::spawn({
        let stderr = child.stderr.take();
        let forwarded = Arc::clone(&forwarded);
        let tail = Arc::clone(&stderr_tail);
        move || forward_to_stderr(stderr, &forwarded, &tail)
    });
    // the timeout bounds a setup that stopped making progress, never its total run: a postinstall compiling natively for minutes must not hit a wall-clock limit.
    let mut progress = SetupProgress::new(child.id(), timeout);
    let mut exited_at = None;
    let mut floor_checked = Instant::now();
    // the wait completes once the shell has exited and both drains are done. a same-group process the setup left behind can hold the pipes after the shell exits: the shell's status is the result, so after a short drain grace the leftover group is stopped instead of waiting out the setup deadline.
    let status = loop {
        match child
            .try_wait()
            .with_context(|| format!("wait worktree setup `{command}`"))?
        {
            Some(status) if stdout_handle.is_finished() && stderr_handle.is_finished() => {
                break Ok(status);
            }
            Some(status)
                if exited_at.get_or_insert_with(Instant::now).elapsed() >= SETUP_DRAIN_GRACE =>
            {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                eprintln!(
                    "worktree: setup `{command}` exited; stopped the background process it left holding its output"
                );
                break Ok(status);
            }
            // the census can block past the shell's exit: only a child still running after that observation can have an idle timeout.
            _ if progress.stalled(&forwarded)
                && child
                    .try_wait()
                    .with_context(|| format!("wait worktree setup `{command}`"))?
                    .is_none() =>
            {
                crate::session_resources::end_owned_group(&mut child);
                break Err(anyhow::anyhow!(
                    "timed out: no output and no CPU use for {}s (raise worktree.setup_timeout_secs to wait longer)",
                    timeout.as_secs()
                ));
            }
            _ => {
                // an install writes far more than the one check measured: re-read the floor while the setup runs and stop the group before it fills the volume.
                if let Some(disk) = disk
                    && exited_at.is_none()
                    && floor_checked.elapsed() >= SETUP_FLOOR_EVERY
                {
                    floor_checked = Instant::now();
                    observe_hydration(|counts| counts.disk_checks += 1);
                    if let Err(error) = disk.check() {
                        crate::session_resources::end_owned_group(&mut child);
                        break Err(error.context(format!(
                            "setup `{command}` stopped mid-run to keep the volume above its floor"
                        )));
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    // a holder that left the group (setsid) survives the kill and keeps its pipe open: its drain is detached rather than joined without bound.
    let drained = Instant::now();
    while !(stdout_handle.is_finished() && stderr_handle.is_finished())
        && drained.elapsed() < SETUP_DRAIN_GRACE
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    for handle in [stdout_handle, stderr_handle] {
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
    Ok(std::process::Output {
        status: status?,
        stdout: stdout_tail.lock().unwrap().clone(),
        stderr: stderr_tail.lock().unwrap().clone(),
    })
}

/// whether a running setup progresses: it printed, or a process in its group appeared or used CPU since the last sample. none of these for the whole timeout is stuck.
struct SetupProgress {
    pgid: u32,
    timeout: Duration,
    every: Duration,
    sampled_at: Instant,
    progressed_at: Instant,
    forwarded: u64,
    members: HashMap<u32, u64>,
}

impl SetupProgress {
    fn new(pgid: u32, timeout: Duration) -> Self {
        let now = Instant::now();
        let mut progress = Self {
            pgid,
            timeout,
            every: (timeout / 4).clamp(Duration::from_millis(50), Duration::from_secs(2)),
            sampled_at: now,
            progressed_at: now,
            forwarded: 0,
            members: HashMap::new(),
        };
        progress.members = progress.group_cpu();
        progress
    }

    fn group_cpu(&self) -> HashMap<u32, u64> {
        crate::process_hygiene::scan_ps()
            .unwrap_or_default()
            .into_iter()
            .filter(|row| row.pgid == self.pgid && !row.zombie)
            .map(|row| (row.pid, row.cpu_cs))
            .collect()
    }

    fn stalled(&mut self, forwarded: &AtomicU64) -> bool {
        if self.sampled_at.elapsed() >= self.every {
            let members = self.group_cpu();
            if members
                .iter()
                .any(|(pid, cpu)| self.members.get(pid).is_none_or(|before| cpu > before))
            {
                self.progressed_at = Instant::now();
            }
            self.members = members;
            self.sampled_at = Instant::now();
        }
        // the census can block while the drains receive more output: sample bytes after it so the timeout never uses a stale observation.
        let forwarded = forwarded.load(Ordering::Relaxed);
        if forwarded != self.forwarded {
            self.forwarded = forwarded;
            self.progressed_at = Instant::now();
        }
        self.progressed_at.elapsed() >= self.timeout
    }
}

/// copy a piped setup stream to stderr until eof; the join after the wait keeps the exit status ordered behind the last forwarded byte.
fn forward_to_stderr(
    stream: Option<impl Read + Send + 'static>,
    forwarded: &AtomicU64,
    tail: &Mutex<Vec<u8>>,
) {
    let Some(mut stream) = stream else {
        return;
    };
    // lock stderr per write, never across reads: the two drains run on separate threads and a lock held while blocked in read would wedge a child filling both pipes.
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                forwarded.fetch_add(n as u64, Ordering::Relaxed);
                {
                    let mut tail = tail.lock().unwrap();
                    tail.extend_from_slice(&buf[..n]);
                    let discarded = tail.len().saturating_sub(8192);
                    tail.drain(..discarded);
                }
                if io::stderr().write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn parse_include(text: &str) -> Vec<IncludePattern> {
    let mut same_source = false;
    let mut patterns = Vec::new();
    for line in text.lines().map(str::trim) {
        match line {
            "# tm: same-source" => {
                same_source = true;
                continue;
            }
            "# tm: any-source" => {
                same_source = false;
                continue;
            }
            _ if line.is_empty() || line.starts_with('#') => continue,
            _ => {}
        }
        let (negated, raw) = match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, line),
        };
        patterns.push(IncludePattern {
            negated,
            raw: raw.to_string(),
            same_source,
        });
    }
    patterns
}

fn matching_include<'a>(path: &str, patterns: &'a [IncludePattern]) -> Option<&'a IncludePattern> {
    patterns
        .iter()
        .rev()
        .find(|pattern| gitignore_match(path, &pattern.raw))
        .filter(|pattern| !pattern.negated)
}

// compare working bytes, not just heads (a donor can carry uncommitted sources), once per hydration.
fn source_trees_match(donor: &Path, target: &Path) -> Result<bool> {
    let timeout = crate::git_operations::git_budget();
    let run = |root: &Path, args: &[&str]| {
        crate::git_operations::run_git_with_timeout(root, args, timeout)
    };
    let head = run(target, &["rev-parse", "--verify", "HEAD"])?;
    if !head.status.success() {
        bail!(
            "cannot resolve worktree source for hydration in {}: {}",
            target.display(),
            String::from_utf8_lossy(&head.stderr).trim()
        );
    }
    let head = String::from_utf8(head.stdout)?;
    for (root, base) in [(donor, head.trim()), (target, "HEAD")] {
        let diff = run(
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--quiet",
                base,
                "--",
            ],
        )?;
        match diff.status.code() {
            Some(0) => {}
            Some(1) => return Ok(false),
            _ => bail!(
                "cannot compare worktree source: {}",
                String::from_utf8_lossy(&diff.stderr)
            ),
        }
        let untracked = run(
            root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
            ],
        )?;
        if !untracked.status.success() {
            bail!("cannot inspect additional worktree source");
        }
        if !untracked.stdout.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn gitignore_match(path: &str, pattern: &str) -> bool {
    let path = path.trim_matches('/');
    if pattern.starts_with('/') {
        return declared_root_match(path, pattern);
    }
    let pattern = pattern.trim_matches('/');
    if pattern.is_empty() {
        return false;
    }
    if pattern.contains('/') {
        glob_match(path, pattern)
            || path.starts_with(&format!("{pattern}/"))
            || glob_match_prefix(path, pattern)
    } else {
        path == pattern
            || path.ends_with(&format!("/{pattern}"))
            || glob_match(path.rsplit('/').next().unwrap_or(path), pattern)
            || glob_match(path, pattern)
    }
}

fn declared_root_match(path: &str, pattern: &str) -> bool {
    let pattern = pattern.trim_matches('/');
    if pattern.contains('/') {
        glob_match(path, pattern) || path.starts_with(&format!("{pattern}/"))
    } else {
        !path.contains('/') && glob_match(path, pattern)
    }
}

fn glob_match_prefix(path: &str, pattern: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|first| glob_match(first, pattern))
        || glob_match(path, pattern)
}

/// `*` and `?` match any bytes, `/` included; `**/` also matches no directory, so `**/*.webp` matches a root `proof.webp`.
pub(crate) fn glob_match(text: &str, pattern: &str) -> bool {
    glob_match_any_depth(text.as_bytes(), pattern.as_bytes())
}

fn glob_match_any_depth(text: &[u8], pattern: &[u8]) -> bool {
    if let Some(at) = pattern.windows(3).position(|window| window == b"**/") {
        let without = [&pattern[..at], &pattern[at + 3..]].concat();
        if glob_match_any_depth(text, &without) {
            return true;
        }
    }
    glob_match_inner(text, pattern)
}

fn glob_match_inner(text: &[u8], pattern: &[u8]) -> bool {
    let mut ti = 0;
    let mut pi = 0;
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            ti += 1;
            pi += 1;
            continue;
        }
        if pi < pattern.len() && pattern[pi] == b'*' {
            pi += 1;
            star_p = Some(pi);
            star_t = ti;
            continue;
        }
        if let Some(reset) = star_p {
            star_t += 1;
            ti = star_t;
            pi = reset;
            continue;
        }
        return false;
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

fn list_ignored_directories(
    donor: &Path,
    patterns: &[IncludePattern],
    foreground: bool,
) -> Result<Vec<String>> {
    // an explicit -C read must not inherit the invoker's repo routing: a stale GIT_DIR/GIT_WORK_TREE fails on a healthy donor.
    let mut command = tm_machine::git::command("git");
    command
        .arg("-C")
        .arg(donor)
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ])
        .arg("--");
    let mut positive = false;
    for pattern in patterns.iter().filter(|pattern| !pattern.negated) {
        let raw = pattern.raw.trim_matches('/');
        if raw.is_empty() {
            continue;
        }
        positive = true;
        command.arg(format!(":(top,glob){raw}"));
        if !foreground && !pattern.raw.starts_with('/') && !raw.contains('/') {
            command.arg(format!(":(top,glob)**/{raw}"));
        }
    }
    if !positive {
        return Ok(Vec::new());
    }
    let output = command
        .output()
        .context("list ignored paths for hydration")?;
    if !output.status.success() {
        bail!(
            "git ls-files ignored failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
        .filter_map(|row| String::from_utf8(row.to_vec()).ok())
        .map(|path| path.trim_end_matches('/').to_string())
        .filter(|path| !path.is_empty())
        .collect())
}

/// the trailing slash classifies each path as a directory, so directory-only patterns match before it exists.
fn ignored_in(tree: &Path, paths: Vec<String>) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(paths);
    }
    let mut child = tm_machine::git::command("git")
        .arg("-C")
        .arg(tree)
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("check hydration paths against the worktree's ignore rules")?;
    let mut input = Vec::new();
    for path in &paths {
        input.extend_from_slice(path.as_bytes());
        input.extend_from_slice(b"/\0");
    }
    let mut stdin = child.stdin.take().context("check-ignore stdin")?;
    let writer = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &input));
    let output = child.wait_with_output().context("git check-ignore")?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("check-ignore writer panicked"))?
        .context("write check-ignore paths")?;
    if !output.status.success() && output.status.code() != Some(1) {
        bail!(
            "git check-ignore failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let kept: std::collections::HashSet<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|row| std::str::from_utf8(row).ok())
        .map(|path| path.trim_end_matches('/').to_string())
        .collect();
    Ok(paths
        .into_iter()
        .filter(|path| kept.contains(path))
        .collect())
}

fn is_node_modules_dir(relative: &str) -> bool {
    Path::new(relative)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("node_modules")
}

/// paths read during private preparation use the clone for this entry and the published worktree for everything else: relative links and package lookup need their eventual location.
struct HydrationTree<'a> {
    worktree: &'a Path,
    entry: &'a Path,
    relative: &'a str,
}

impl HydrationTree<'_> {
    fn published_path(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.entry) {
            Ok(within) => self.worktree.join(self.relative).join(within),
            Err(_) => path.to_path_buf(),
        }
    }

    fn read_path(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.worktree.join(self.relative)) {
            Ok(within) => self.entry.join(within),
            Err(_) => path.to_path_buf(),
        }
    }

    fn resolve_link(&self, link: &Path) -> io::Result<PathBuf> {
        let published = self.published_path(link);
        let mut pending: std::collections::VecDeque<_> = published
            .components()
            .map(|component| component.as_os_str().to_os_string())
            .collect();
        let mut resolved = PathBuf::new();
        let mut followed = 0;
        // resolve components in order: collapsing `..` before following a symlink changes its meaning.
        while let Some(component) = pending.pop_front() {
            if component == "/" {
                resolved = PathBuf::from("/");
            } else if component == ".." {
                resolved.pop();
            } else if component != "." {
                resolved.push(component);
                let path = self.read_path(&resolved);
                let meta = fs::symlink_metadata(&path)?;
                if meta.file_type().is_symlink() {
                    if followed == 40 {
                        return Err(io::Error::from_raw_os_error(libc::ELOOP));
                    }
                    followed += 1;
                    let raw = fs::read_link(path)?;
                    resolved.pop();
                    for component in raw.components().rev() {
                        pending.push_front(component.as_os_str().to_os_string());
                    }
                } else if !pending.is_empty() && !meta.is_dir() {
                    return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
                }
            }
        }
        Ok(self.read_path(&resolved))
    }
}

/// prunes workspace links whose target does not resolve (the installer recreates them) and repoints links into the donor checkout (absolute links the clone copies verbatim) at the same path in the worktree when it exists there; donor-only targets are pruned. links to other projects can be intentional, so only the top level and one `@scope` level are scanned.
fn prune_stale_workspace_links(donor: &Path, tree: &HydrationTree<'_>, report: &mut HydrateReport) {
    let donor_root = fs::canonicalize(donor).ok();
    let relative = tree.relative;
    let dir = tree.entry;
    // a cloned node_modules that is itself a link into the donor is the donor's own install: repointing through it would rewrite the primary checkout's links at this worktree.
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir()) {
        return;
    }
    for path in workspace_link_candidates(dir) {
        let display = path
            .strip_prefix(dir)
            .map(|rest| format!("{relative}/{}", rest.display()))
            .unwrap_or_else(|_| relative.to_string());
        prune_stale_link(donor_root.as_deref(), tree, &path, &display, report);
    }
}

/// the stale-link prune and cache relativize passes scan exactly this set, never descending into package directories.
fn workspace_link_candidates(dir: &Path) -> Vec<PathBuf> {
    let Ok(top) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = top.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
            out.push(path);
        } else if entry.file_name().as_bytes().starts_with(b"@")
            && fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
        {
            let Ok(scoped) = fs::read_dir(&path) else {
                continue;
            };
            let mut children: Vec<_> = scoped
                .flatten()
                .filter(|child| child.file_type().is_ok_and(|kind| kind.is_symlink()))
                .collect();
            children.sort_by_key(|child| child.file_name());
            out.extend(children.into_iter().map(|child| child.path()));
        }
    }
    out
}

fn prune_stale_link(
    donor_root: Option<&Path>,
    tree: &HydrationTree<'_>,
    link: &Path,
    display: &str,
    report: &mut HydrateReport,
) {
    let Ok(raw) = fs::read_link(link) else {
        return;
    };
    let resolved = tree.resolve_link(link);
    let raw = raw.display().to_string();
    enum Stale {
        Dead(String),
        Donor(String, std::path::PathBuf),
    }
    let stale = match resolved {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(Stale::Dead(format!(
            "dead link (target {raw} does not resolve)"
        ))),
        Ok(resolved)
            if donor_root.is_some_and(|donor| {
                resolved.starts_with(donor)
                    && !(tree.worktree.starts_with(donor) && resolved.starts_with(tree.worktree))
            }) =>
        {
            Some(Stale::Donor(
                format!("points into the donor checkout ({raw})"),
                resolved,
            ))
        }
        Ok(_) => None,
        Err(_) => None,
    };
    let Some(stale) = stale else {
        return;
    };
    if let Stale::Donor(_, resolved) = &stale {
        let donor = donor_root.expect("donor match implies a donor root");
        if let Ok(within) = resolved.strip_prefix(donor) {
            let candidate = tree.worktree.join(within);
            if fs::symlink_metadata(tree.read_path(&candidate)).is_ok() {
                let published = tree.published_path(link);
                let parent = published.parent().unwrap_or(tree.worktree);
                let target =
                    relative_link_target(parent, &candidate).unwrap_or_else(|| candidate.clone());
                if fs::remove_file(link).is_ok() {
                    if std::os::unix::fs::symlink(&target, link).is_ok() {
                        report.repointed_links.push(display.to_string());
                        report.warnings.push(format!(
                            "repointed workspace link {display} at the worktree copy ({})",
                            target.display()
                        ));
                        return;
                    }
                    report.warnings.push(format!(
                        "could not repoint workspace link {display}: recreating the link failed"
                    ));
                    return;
                }
                report.warnings.push(format!(
                    "could not repoint workspace link {display}: removing the donor link failed"
                ));
                return;
            }
        }
    }
    let reason = match &stale {
        Stale::Dead(reason) | Stale::Donor(reason, _) => reason.clone(),
    };
    if fs::remove_file(link).is_ok() {
        report.pruned_links.push(display.to_string());
        report
            .warnings
            .push(format!("pruned stale workspace link {display}: {reason}"));
    } else {
        report.warnings.push(format!(
            "could not prune stale workspace link {display}: {reason}"
        ));
    }
}

/// relative so repointed links move with the worktree; None when the two share no common prefix.
fn relative_link_target(parent: &Path, target: &Path) -> Option<std::path::PathBuf> {
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut parent_parts: Vec<_> = parent.components().collect();
    let mut target_parts: Vec<_> = target.components().collect();
    let mut common = 0;
    while common < parent_parts.len()
        && common < target_parts.len()
        && parent_parts[common] == target_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    parent_parts.drain(..common);
    target_parts.drain(..common);
    let mut out = std::path::PathBuf::new();
    for _ in parent_parts {
        out.push("..");
    }
    for part in target_parts {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    Some(out)
}

/// removes nested package copies provably shadow-redundant. a donor accumulates install history: a leftover nested copy the lockfile no longer declares survives the verbatim clone, so imports resolve the stale nested instance (missing transitive children, duplicated singletons). same version alone never proves redundancy (divergent peers, patched bytes): a copy is dropped only when [`nested_copy_is_redundant`] proves resolution cannot change. divergent versions, symlinks, dot entries and unreadable manifests are kept, and the scan recurses into kept packages. scans one node_modules directory's children.
fn scan_node_modules_level(tree: &HydrationTree<'_>, level: &Path, report: &mut HydrateReport) {
    let Ok(entries) = fs::read_dir(level) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // links and files keep their layout and the scan never follows one: through a self-referential `node_modules/node_modules` link every root package read as its own redundant copy.
        if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_dir()) {
            continue;
        }
        if name == "node_modules" {
            scan_node_modules_level(tree, &path, report);
            continue;
        }
        if name.starts_with('@') {
            scan_scoped_level(tree, &path, name, report);
            continue;
        }
        prune_shadowed_package(tree, level, &path, Path::new(name), report);
    }
}

fn scan_scoped_level(
    tree: &HydrationTree<'_>,
    scope: &Path,
    scope_name: &str,
    report: &mut HydrateReport,
) {
    let Ok(entries) = fs::read_dir(scope) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let Some(child) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if child.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_dir()) {
            continue;
        }
        let name = PathBuf::from(scope_name).join(&child);
        prune_shadowed_package(tree, scope, &path, &name, report);
    }
}

/// drops `path` when an ancestor node_modules above `level` provides the same package at the identical version and the copy is provably redundant; otherwise keeps it and recurses into its nested node_modules.
fn prune_shadowed_package(
    tree: &HydrationTree<'_>,
    level: &Path,
    path: &Path,
    name: &Path,
    report: &mut HydrateReport,
) {
    if let Some((ancestor, version)) = ancestor_package_version(tree, level, name)
        && let Some(manifest) = package_manifest(path)
        && manifest.get("version").and_then(|v| v.as_str()) == Some(version.as_str())
        && nested_copy_is_redundant(tree, path, &ancestor, &manifest)
    {
        let published = tree.published_path(path);
        let display = published
            .strip_prefix(tree.worktree)
            .map(|rest| rest.display().to_string())
            .unwrap_or_else(|_| path.display().to_string());
        if fs::remove_dir_all(path).is_ok() {
            report.pruned_duplicates.push(display);
            return;
        }
        report.warnings.push(format!(
            "could not prune redundant {display}: removing the nested copy failed"
        ));
    }
    let nested = path.join("node_modules");
    if fs::symlink_metadata(&nested).is_ok_and(|meta| meta.file_type().is_dir()) {
        scan_node_modules_level(tree, &nested, report);
    }
}

/// nearest ancestor copy of `name` visible from `level` with its version, for each directory above `level` up to the worktree root (itself when a node_modules tree, else its node_modules child). the level itself never counts; unreadable manifests do not count.
fn ancestor_package_version(
    tree: &HydrationTree<'_>,
    level: &Path,
    name: &Path,
) -> Option<(PathBuf, String)> {
    let published = tree.published_path(level);
    let mut dir = published.parent();
    while let Some(current) = dir {
        let candidate = if current
            .file_name()
            .is_some_and(|base| base == "node_modules")
        {
            current.join(name)
        } else {
            current.join("node_modules").join(name)
        };
        if candidate.parent().is_some_and(|parent| parent != published)
            && let Some(version) = package_version(&tree.read_path(&candidate))
        {
            return Some((tree.read_path(&candidate), version));
        }
        // a lockfile marks its own install root, which tools copy out whole: packages above it never stand in for the ones it installed.
        if current == tree.worktree
            || INSTALL_LOCKFILES
                .iter()
                .any(|lock| tree.read_path(&current.join(lock)).exists())
        {
            break;
        }
        dir = current.parent();
    }
    None
}

const INSTALL_LOCKFILES: &[&str] = &[
    "bun.lock",
    "bun.lockb",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
];

fn package_version(dir: &Path) -> Option<String> {
    package_manifest(dir).and_then(|json| json.get("version")?.as_str().map(str::to_string))
}

/// an unreadable manifest never proves redundancy, so the copy stays.
fn package_manifest(dir: &Path) -> Option<serde_json::Value> {
    let text = fs::read_to_string(dir.join("package.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// a nested same-version copy is redundant only when removing it cannot change resolution: no nested install children, no declared dependency resolving to a distinct local context its own manifest accepts, and files byte-identical to the ancestor's. cheap checks first, early exit on the first difference.
fn nested_copy_is_redundant(
    tree: &HydrationTree<'_>,
    path: &Path,
    ancestor: &Path,
    manifest: &serde_json::Value,
) -> bool {
    if has_nested_children(path) {
        return false;
    }
    if has_distinct_accepted_context(tree, path, ancestor, manifest) {
        return false;
    }
    let started = Instant::now();
    let identical = package_trees_identical(path, ancestor);
    observe_hydration(|counts| {
        counts.comparison_pairs += 1;
        counts.comparison_us += started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    });
    identical
}

/// nested node_modules children are install context (locked transitive pins) the ancestor cannot replace.
fn has_nested_children(path: &Path) -> bool {
    fs::read_dir(path.join("node_modules")).is_ok_and(|mut entries| entries.any(|_| true))
}

/// whether a declared dependency resolves from the nested copy to a distinct local instance the nested manifest accepts (a legitimate holder-local peer context): the copy stays. a divergence the nested manifest rejects while the ancestor accepts is the stale-shadow shape and does not protect it. anything unknowable (prerelease, unparsable range) keeps the copy.
fn has_distinct_accepted_context(
    tree: &HydrationTree<'_>,
    path: &Path,
    ancestor: &Path,
    manifest: &serde_json::Value,
) -> bool {
    for (dep, range) in dependency_ranges(manifest) {
        let nested = resolve_dependency_version(tree, path, &dep);
        let above = resolve_dependency_version(tree, ancestor, &dep);
        if nested == above {
            continue;
        }
        let nested_version = nested.as_ref().map(|(_, version)| version.as_str());
        let above_version = above.as_ref().map(|(_, version)| version.as_str());
        if nested_version.is_some_and(is_prerelease_version)
            || above_version.is_some_and(is_prerelease_version)
        {
            return true;
        }
        let nested_ok =
            nested_version.is_some_and(|version| range_satisfied(version, &range).unwrap_or(true));
        let above_ok =
            above_version.is_some_and(|version| range_satisfied(version, &range).unwrap_or(false));
        if nested_ok || !above_ok {
            return true;
        }
    }
    false
}

fn is_prerelease_version(version: &str) -> bool {
    version
        .split('+')
        .next()
        .is_some_and(|core| core.contains('-'))
}

/// dependencies, peerDependencies and optionalDependencies; dev dependencies are never installed into the tree.
fn dependency_ranges(manifest: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for field in ["dependencies", "peerDependencies", "optionalDependencies"] {
        if let Some(deps) = manifest.get(field).and_then(|deps| deps.as_object()) {
            for (name, range) in deps {
                if let Some(range) = range.as_str() {
                    out.push((name.clone(), range.to_string()));
                }
            }
        }
    }
    out
}

/// nearest copy of `name` visible from `start` with its version (empty when unknown): `start/node_modules/name`, then each directory above up to the worktree root. unknown metadata never skips the nearest copy.
fn resolve_dependency_version(
    tree: &HydrationTree<'_>,
    start: &Path,
    name: &str,
) -> Option<(PathBuf, String)> {
    let published = tree.published_path(start);
    let mut current = Some(published.as_path());
    while let Some(dir) = current {
        let candidate = if dir.file_name().is_some_and(|base| base == "node_modules") {
            dir.join(name)
        } else {
            dir.join("node_modules").join(name)
        };
        let candidate = tree.read_path(&candidate);
        if candidate.exists() {
            let version = package_version(&candidate).unwrap_or_default();
            return Some((candidate, version));
        }
        if dir == tree.worktree {
            break;
        }
        current = dir.parent();
    }
    None
}

/// byte identity of two package directories excluding nested node_modules (installer-owned context judged by the rules above: comparing them would keep every stale copy). symlinks compare by target; any unreadable entry keeps the copy.
fn package_trees_identical(first: &Path, second: &Path) -> bool {
    let mut first_entries = Vec::new();
    let mut second_entries = Vec::new();
    for (dir, out) in [(first, &mut first_entries), (second, &mut second_entries)] {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.filter_map(|entry| entry.ok()) {
            let name = entry.file_name();
            if name == "node_modules" {
                continue;
            }
            out.push((name, entry.path()));
        }
        out.sort_by(|left, right| left.0.cmp(&right.0));
    }
    if first_entries.len() != second_entries.len() {
        return false;
    }
    for ((name, first_path), (second_name, second_path)) in
        first_entries.into_iter().zip(second_entries)
    {
        if name != second_name {
            return false;
        }
        let (Ok(first_meta), Ok(second_meta)) = (
            fs::symlink_metadata(&first_path),
            fs::symlink_metadata(&second_path),
        ) else {
            return false;
        };
        let first_kind = first_meta.file_type();
        let second_kind = second_meta.file_type();
        if first_kind.is_dir() && second_kind.is_dir() {
            if !package_trees_identical(&first_path, &second_path) {
                return false;
            }
        } else if first_kind.is_file() && second_kind.is_file() {
            let (Ok(first_bytes), Ok(second_bytes)) =
                (fs::read(&first_path), fs::read(&second_path))
            else {
                return false;
            };
            observe_hydration(|counts| {
                counts.comparison_files += 1;
                counts.comparison_bytes += (first_bytes.len() + second_bytes.len()) as u64;
            });
            if first_bytes != second_bytes {
                return false;
            }
        } else if first_kind.is_symlink() && second_kind.is_symlink() {
            if fs::read_link(&first_path).ok() != fs::read_link(&second_path).ok() {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

/// None when either side is outside the supported subset (prereleases, tags, aliases, urls); the caller keeps the copy. supported: `*`, exact/partial versions, `^`, `~`, comparison operators, space-separated AND, hyphen ranges, `||`.
fn range_satisfied(version: &str, range: &str) -> Option<bool> {
    let version = parse_version(version)?;
    let range = range.trim();
    if range.is_empty() || range == "*" {
        return Some(true);
    }
    for branch in range.split("||") {
        if branch_satisfied(&version, branch)? {
            return Some(true);
        }
    }
    Some(false)
}

fn branch_satisfied(version: &[u64; 3], branch: &str) -> Option<bool> {
    let branch = branch.trim();
    if branch.is_empty() || branch == "*" {
        return Some(true);
    }
    if let Some(dash) = branch.find(" - ") {
        let low = branch[..dash].trim();
        let high = branch[dash + 3..].trim();
        if !comparator_satisfied(version, ">=", low)? {
            return Some(false);
        }
        let high_nums = parse_partial(high)?;
        if high_nums.len() < 3 {
            let bumped = bump_partial(&high_nums)?;
            return comparator_satisfied(version, "<", &format_version(&bumped));
        }
        return comparator_satisfied(version, "<=", high);
    }
    for token in branch.split_whitespace() {
        let (op, value) = split_comparator(token);
        if !comparator_satisfied(version, op, value)? {
            return Some(false);
        }
    }
    Some(true)
}

fn split_comparator(token: &str) -> (&str, &str) {
    for op in ["===", "==", ">=", "<="] {
        if let Some(value) = token.strip_prefix(op) {
            return if op == "===" {
                ("=", value)
            } else {
                (op, value)
            };
        }
    }
    for op in [">", "<", "=", "^", "~"] {
        if let Some(value) = token.strip_prefix(op) {
            return (op, value);
        }
    }
    ("=", token)
}

/// numeric prefix with wildcards and missing parts partial: "1" -> [1], "1.2.x" -> [1, 2]. prerelease bounds are unknown; build metadata does not affect precedence.
fn parse_partial(value: &str) -> Option<Vec<u64>> {
    let value = value.trim().strip_prefix('v').unwrap_or(value.trim());
    let value = value.trim();
    if value.is_empty() || value == "*" {
        return Some(Vec::new());
    }
    let core = value.split('+').next()?;
    if core.contains('-') {
        return None;
    }
    let mut nums = Vec::new();
    for part in core.split('.') {
        if part == "x" || part == "X" || part == "*" {
            break;
        }
        if part.is_empty() || nums.len() >= 3 {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    if nums.is_empty() {
        return None;
    }
    Some(nums)
}

fn parse_version(version: &str) -> Option<[u64; 3]> {
    // prerelease installs are kept by the caller before the matcher runs, so one here is outside the subset.
    if is_prerelease_version(version) {
        return None;
    }
    let nums = parse_partial(version)?;
    if nums.len() != 3 {
        return None;
    }
    Some([nums[0], nums[1], nums[2]])
}

fn format_version(version: &[u64; 3]) -> String {
    format!("{}.{}.{}", version[0], version[1], version[2])
}

fn bump_partial(nums: &[u64]) -> Option<[u64; 3]> {
    match nums {
        [major] => Some([major.saturating_add(1), 0, 0]),
        [major, minor] => Some([*major, minor.saturating_add(1), 0]),
        _ => None,
    }
}

fn comparator_satisfied(version: &[u64; 3], op: &str, value: &str) -> Option<bool> {
    let nums = parse_partial(value)?;
    if nums.is_empty() {
        return Some(true);
    }
    match (op, nums.len()) {
        ("=", 3) => Some(compare_versions(version, &[nums[0], nums[1], nums[2]]) == 0),
        ("=", _) => {
            let low = fill_partial(&nums)?;
            let high = bump_partial(&nums)?;
            Some(compare_versions(version, &low) >= 0 && compare_versions(version, &high) < 0)
        }
        ("^", _) => {
            let low = fill_partial(&nums)?;
            let high = caret_upper(&nums)?;
            Some(compare_versions(version, &low) >= 0 && compare_versions(version, &high) < 0)
        }
        ("~", _) => {
            let low = fill_partial(&nums)?;
            let high = tilde_upper(&nums)?;
            Some(compare_versions(version, &low) >= 0 && compare_versions(version, &high) < 0)
        }
        (">=", _) => {
            let low = fill_partial(&nums)?;
            Some(compare_versions(version, &low) >= 0)
        }
        ("<=", 3) => Some(compare_versions(version, &[nums[0], nums[1], nums[2]]) <= 0),
        ("<=", _) => {
            let high = bump_partial(&nums)?;
            Some(compare_versions(version, &high) < 0)
        }
        (">", 3) => Some(compare_versions(version, &[nums[0], nums[1], nums[2]]) > 0),
        (">", _) => {
            let low = bump_partial(&nums)?;
            Some(compare_versions(version, &low) >= 0)
        }
        ("<", _) => {
            let high = fill_partial(&nums)?;
            Some(compare_versions(version, &high) < 0)
        }
        _ => None,
    }
}

fn fill_partial(nums: &[u64]) -> Option<[u64; 3]> {
    match nums {
        [major] => Some([*major, 0, 0]),
        [major, minor] => Some([*major, *minor, 0]),
        [major, minor, patch] => Some([*major, *minor, *patch]),
        _ => None,
    }
}

/// the left-most non-zero component advances: ^1.2.3 < 2.0.0, ^0.2.3 < 0.3.0, ^0.0.3 < 0.0.4.
fn caret_upper(nums: &[u64]) -> Option<[u64; 3]> {
    match nums {
        [major] => Some([major.saturating_add(1), 0, 0]),
        [0, 0] => Some([0, 1, 0]),
        [0, minor] => Some([0, minor.saturating_add(1), 0]),
        [major, _] => Some([major.saturating_add(1), 0, 0]),
        [0, 0, patch] => Some([0, 0, patch.saturating_add(1)]),
        [major, _, _] if *major > 0 => Some([major.saturating_add(1), 0, 0]),
        [0, minor, _] => Some([0, minor.saturating_add(1), 0]),
        _ => None,
    }
}

fn tilde_upper(nums: &[u64]) -> Option<[u64; 3]> {
    match nums {
        [major] => Some([major.saturating_add(1), 0, 0]),
        [major, minor] => Some([*major, minor.saturating_add(1), 0]),
        [major, minor, _] => Some([*major, minor.saturating_add(1), 0]),
        _ => None,
    }
}

fn compare_versions(left: &[u64; 3], right: &[u64; 3]) -> i32 {
    for (left, right) in left.iter().zip(right.iter()) {
        if left != right {
            return if left < right { -1 } else { 1 };
        }
    }
    0
}

fn should_skip_node_modules_lockfile(relative: &str, donor: &Path, target: &Path) -> Result<bool> {
    if !is_node_modules_dir(relative) {
        return Ok(false);
    }
    let parent = Path::new(relative).parent().unwrap_or(Path::new(""));
    Ok(lockfile_digest(donor, parent)? != lockfile_digest(target, parent)?)
}

fn lockfile_digest(root: &Path, parent: &Path) -> Result<String> {
    let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    // workspace installs inherit the nearest lockfile; an independent install with its own lockfile keeps that scope.
    for directory in parent.ancestors() {
        let mut found = false;
        for name in LOCKFILE_NAMES {
            let path = root.join(directory).join(name);
            let mut file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("open lockfile {}", path.display()));
                }
            };
            found = true;
            hasher.update(name.as_bytes());
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)
                .with_context(|| format!("read lockfile {}", path.display()))?;
            hasher.update(&buf);
        }
        if found {
            break;
        }
    }
    Ok(crate::crypto::hex(hasher.finish().as_ref()))
}

/// clones node_modules from the shared install cache when the lockfile matches a previous install. false on any miss (no entry, unreadable entry, cross-volume cache) so the caller skips to a from-scratch setup; a half-written entry is impossible because population renames into place.
fn try_hydrate_from_install_cache(
    donor: &Path,
    target: &Path,
    relative: &str,
    report: &mut HydrateReport,
) -> Result<bool> {
    let dst = target.join(relative);
    // any dirent blocks the exclusive publish, including a dangling link `exists` misses.
    if fs::symlink_metadata(&dst).is_ok() {
        return Ok(false);
    }
    let Some(cached) = find_cached_install(target, relative)? else {
        return Ok(false);
    };
    match clone_hydration_entry(donor, target, &cached, relative, report) {
        Ok(true) => {
            report.cloned.push(relative.to_string());
            report
                .warnings
                .push(format!("hydrated {relative} from the shared install cache"));
            Ok(true)
        }
        Ok(false) => Ok(false),
        Err(error) => {
            report.warnings.push(format!(
                "shared install cache entry for {relative} unreadable ({error:#}); installing from scratch"
            ));
            Ok(false)
        }
    }
}

fn find_cached_install(target: &Path, relative: &str) -> Result<Option<PathBuf>> {
    if !is_node_modules_dir(relative) {
        return Ok(None);
    }
    let Ok(Some((root, repo_key))) = install_cache_scope(target) else {
        return Ok(None);
    };
    let parent = Path::new(relative).parent().unwrap_or(Path::new(""));
    let digest = lockfile_digest(target, parent)?;
    let entry = root
        .join(&repo_key)
        .join(parent_cache_key(parent))
        .join(&digest);
    let cached = entry.join("node_modules");
    if !cached.is_dir() {
        return Ok(None);
    }
    let _ = File::options()
        .write(true)
        .open(entry.join(INSTALL_CACHE_MARKER))
        .and_then(|marker| marker.set_modified(SystemTime::now()));
    Ok(Some(cached))
}

const INSTALL_CACHE_MARKER: &str = "tm-install-cache.json";
/// entries kept per repository and parent: a lockfile moves several times a day, so an older digest only serves a branch cut from an older main.
const INSTALL_CACHE_KEEP: usize = 4;
const INSTALL_CACHE_EVICT_IDLE: Duration = Duration::from_secs(3600);
const INSTALL_CACHE_TEMP_EXPIRY: Duration = Duration::from_secs(24 * 3600);

/// evicts all but the [`INSTALL_CACHE_KEEP`] most recently used entries: each is renamed out of the lookup path at once and one detached low-priority deletion removes them, so a store never waits on removing whole node_modules trees.
fn evict_install_cache_entries(dir: &Path) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let idle_for = |time: SystemTime| now.duration_since(time).unwrap_or_default();
    let mut entries = Vec::new();
    let mut doomed = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        let name = item.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".evict-") {
            doomed.push(path);
        } else if name.starts_with(".tmp-") {
            if item
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|time| idle_for(time) > INSTALL_CACHE_TEMP_EXPIRY)
            {
                doomed.push(path);
            }
        } else if let Ok(used) = fs::metadata(path.join(INSTALL_CACHE_MARKER))
            .or_else(|_| item.metadata())
            .and_then(|meta| meta.modified())
        {
            entries.push((used, path));
        }
    }
    entries.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
    for (used, path) in entries.into_iter().skip(INSTALL_CACHE_KEEP) {
        if idle_for(used) < INSTALL_CACHE_EVICT_IDLE {
            continue;
        }
        if let Some(evicted) = move_to_temporary_path(&path, dir, ".evict-") {
            doomed.push(evicted);
        }
    }
    if doomed.is_empty() {
        return;
    }
    let mut command = Command::new("nice");
    command.args(["-n", "19"]);
    match crate::worktree_lifecycle::configured_worktree_delete() {
        Ok(Some(hook)) => {
            command.arg(hook).arg("--entries");
        }
        Ok(None) => {
            command.args(["rm", "-rf", "--"]);
        }
        Err(error) => {
            tracing::warn!(%error, "install cache eviction preserved");
            return;
        }
    }
    command.args(&doomed);
    spawn_detached_background(command);
}

/// stores installed node_modules in the shared content-addressed cache. best effort: failures warn and never affect setup success. concurrent writers build in unique temp dirs and rename into place; the loser discards its temp dir.
pub fn populate_install_cache(
    worktree: &Path,
    relatives: &[String],
    validate_input: impl Fn() -> Result<()>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if relatives.is_empty() {
        return warnings;
    }
    let (root, repo_key) = match install_cache_scope(worktree) {
        Ok(Some(scope)) => scope,
        Ok(None) => return warnings,
        Err(error) => {
            warnings.push(format!("could not key the shared install cache: {error:#}"));
            return warnings;
        }
    };
    for relative in relatives {
        if !is_node_modules_dir(relative) {
            continue;
        }
        let src = worktree.join(relative);
        if !src.is_dir() {
            continue;
        }
        if let Err(error) = validate_input() {
            warnings.push(format!("could not cache install: {error:#}"));
            break;
        }
        let parent = Path::new(relative).parent().unwrap_or(Path::new(""));
        let digest = match lockfile_digest(worktree, parent) {
            Ok(digest) => digest,
            Err(error) => {
                warnings.push(format!("could not hash lockfile for {relative}: {error:#}"));
                continue;
            }
        };
        let entry = root
            .join(&repo_key)
            .join(parent_cache_key(parent))
            .join(&digest);
        if entry.join("node_modules").is_dir() {
            continue;
        }
        match store_install_cache_entry(
            &src,
            worktree,
            &entry,
            relative,
            &repo_key,
            &digest,
            &validate_input,
        ) {
            Ok(true) => {
                eprintln!("worktree: cached install for {relative}");
                if let Some(dir) = entry.parent() {
                    evict_install_cache_entries(dir);
                }
            }
            Ok(false) => {}
            Err(error) => {
                warnings.push(format!("could not cache install for {relative}: {error:#}"))
            }
        }
    }
    warnings
}

fn temporary_path(parent: &Path, prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    parent.join(format!("{prefix}{}-{now_ms}.{counter}", std::process::id()))
}

fn move_to_temporary_path(source: &Path, parent: &Path, prefix: &str) -> Option<PathBuf> {
    for _ in 0..5 {
        let destination = temporary_path(parent, prefix);
        match exclusive_rename(source, &destination) {
            Ok(true) => return Some(destination),
            Ok(false) => continue,
            Err(_) => return None,
        }
    }
    None
}

/// clones `src` into `entry` via a temp sibling renamed into place so readers never see a partial entry; false when another writer published first.
fn store_install_cache_entry(
    src: &Path,
    worktree: &Path,
    entry: &Path,
    relative: &str,
    repo_key: &str,
    digest: &str,
    validate_input: &impl Fn() -> Result<()>,
) -> Result<bool> {
    let parent_dir = entry.parent().context("cache entry has no parent")?;
    fs::create_dir_all(parent_dir).with_context(|| format!("create {}", parent_dir.display()))?;
    if entry.join("node_modules").is_dir() {
        return Ok(false);
    }
    // pid plus counter plus timestamp, retried on collision: writers must never share a temp name. only a directory this call created is ours: after five collisions the last colliding name belongs to another writer.
    let mut temp: Option<PathBuf> = None;
    for _ in 0..5 {
        let candidate = temporary_path(parent_dir, ".tmp-");
        match fs::create_dir(&candidate) {
            Ok(()) => {
                temp = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("create {}", candidate.display()));
            }
        }
    }
    let Some(temp) = temp else {
        bail!(
            "could not name a free cache temp in {}",
            parent_dir.display()
        );
    };
    let build = (|| -> Result<()> {
        let mut discard = HydrateReport::default();
        clone_node_modules_without_caches(src, &temp.join("node_modules"), relative, &mut discard)?;
        relativize_cached_install_links(&temp.join("node_modules"), worktree);
        let created_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let marker = serde_json::json!({
            "version": 1,
            "repo_key": repo_key,
            "parent": relative,
            "lock_digest": digest,
            "created_at_ms": created_at_ms,
        });
        fs::write(
            temp.join(INSTALL_CACHE_MARKER),
            serde_json::to_vec_pretty(&marker)?,
        )
        .with_context(|| format!("write {}", temp.join(INSTALL_CACHE_MARKER).display()))?;
        validate_input()?;
        Ok(())
    })();
    if let Err(error) = build {
        discard_cache_temp(temp);
        return Err(error);
    }
    // exclusive: a plain rename would replace an empty target instead of reporting the collision, deleting a directory another writer owns.
    match exclusive_rename(&temp, entry).with_context(|| format!("publish {}", entry.display()))? {
        true => Ok(true),
        false => {
            discard_cache_temp(temp);
            Ok(false)
        }
    }
}

/// cache root and repository key. the root is the test override when set (empty disables), else `team-machine/worktree-installs` in the git common directory. a worktree's node_modules can only be cloned from and stored into a cache on its own volume: when the default root is on another volume than `repo` (an external managed root) the cache moves to `.tm-worktree-installs` one level above the managed root; a cross-volume test override disables it. HOME or `XDG_CACHE_HOME` roots depend on the hydrating process's environment, which once put a cache on the internal volume so every install crossed volumes by copy.
fn install_cache_scope(repo: &Path) -> Result<Option<(PathBuf, String)>> {
    let override_dir = std::env::var_os(INSTALL_CACHE_ENV_OVERRIDE);
    if override_dir.as_ref().is_some_and(|dir| dir.is_empty()) {
        return Ok(None);
    }
    let common = git_common_dir(repo)?;
    let repo_key = sha256_hex(common.as_os_str().as_bytes());
    let explicit = override_dir.is_some();
    let root = match override_dir {
        Some(dir) => PathBuf::from(dir),
        None => common.join("team-machine").join("worktree-installs"),
    };
    if same_volume(&root, repo) {
        return Ok(Some((root, repo_key)));
    }
    // a common dir on another volume than the worktree would make every store and reuse a full copy (from-scratch installs took tens of minutes): keep a cache beside the managed root on the worktree's volume so entries clone copy-on-write. the sweep lists the managed root itself, so the cache sits one level above it.
    if explicit {
        return Ok(None);
    }
    let local = repo
        .parent()
        .and_then(Path::parent)
        .map(|above| above.join(".tm-worktree-installs"));
    match local {
        Some(local) if above_is_writable_volume_root(&local, repo) => Ok(Some((local, repo_key))),
        _ => Ok(None),
    }
}

fn above_is_writable_volume_root(local: &Path, repo: &Path) -> bool {
    local
        .parent()
        .is_some_and(|above| same_volume(above, repo) && fs::create_dir_all(local).is_ok())
}

/// staging trees live beside their destination (inside the worktree) so publication is one rename; keep them out of untracked listings so a source snapshot during hydration never reads vanishing files.
fn exclude_hydration_staging(worktree: &Path) -> Result<()> {
    const PATTERN: &str = ".tm-hydrate-*/";
    let info = git_common_dir(worktree)?.join("info");
    let exclude = info.join("exclude");
    let current = fs::read_to_string(&exclude).unwrap_or_default();
    if current.lines().any(|line| line.trim() == PATTERN) {
        return Ok(());
    }
    fs::create_dir_all(&info)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
        .with_context(|| format!("open {}", exclude.display()))?;
    let separator = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    writeln!(file, "{separator}{PATTERN}")?;
    Ok(())
}

fn git_common_dir(repo: &Path) -> Result<PathBuf> {
    let output = tm_machine::git::command("git")
        .args(["-C"])
        .arg(repo)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .context("resolve git common dir for install cache key")?;
    if !output.status.success() {
        bail!(
            "git rev-parse --git-common-dir failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let dir = String::from_utf8(output.stdout).context("parse git common dir")?;
    let dir = dir.trim();
    if dir.is_empty() {
        bail!("empty git common dir");
    }
    Ok(fs::canonicalize(dir).unwrap_or_else(|_| PathBuf::from(dir)))
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::crypto::sha256_hex(bytes)
}

/// cache path segment for the directory holding a node_modules tree ("root" for top-level); escapes `%` then `/` so distinct parents never collide.
fn parent_cache_key(parent: &Path) -> String {
    if parent.as_os_str().is_empty() {
        return "root".into();
    }
    parent
        .to_string_lossy()
        .replace('%', "%25")
        .replace('/', "%2F")
}

/// rewrites absolute workspace links resolving inside the source worktree as relative, so a cache entry resolves inside whatever worktree it clones into. unrewritable links are pruned for the installer; external links are kept.
fn relativize_cached_install_links(cached: &Path, source: &Path) {
    let Ok(source_root) = fs::canonicalize(source) else {
        return;
    };
    let Some(entry_root) = cached.parent() else {
        return;
    };
    // same rule as the stale-link pass: never rewrite through a link that leaves the cache entry.
    let inside = fs::canonicalize(entry_root)
        .is_ok_and(|root| fs::canonicalize(cached).is_ok_and(|real| real.starts_with(root)));
    if !inside {
        return;
    }
    for link in workspace_link_candidates(cached) {
        relativize_cached_link(&link, &source_root, entry_root);
    }
}

fn relativize_cached_link(link: &Path, source_root: &Path, entry_root: &Path) {
    let Ok(raw) = fs::read_link(link) else {
        return;
    };
    if raw.is_relative() {
        return;
    }
    let Ok(resolved) = fs::canonicalize(link) else {
        return;
    };
    let Ok(within) = resolved.strip_prefix(source_root) else {
        return;
    };
    let parent = link.parent().unwrap_or(entry_root);
    let Ok(rest) = parent.strip_prefix(entry_root) else {
        let _ = fs::remove_file(link);
        return;
    };
    let mut target = PathBuf::new();
    for _ in 0..rest.components().count() {
        target.push("..");
    }
    target.push(within);
    if target.as_os_str().is_empty() {
        let _ = fs::remove_file(link);
        return;
    }
    if fs::remove_file(link).is_err() {
        return;
    }
    if std::os::unix::fs::symlink(&target, link).is_err() {
        let _ = fs::remove_file(link);
    }
}

#[cfg(test)]
thread_local! {
    static FORCE_CROSS_VOLUME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PRE_PUBLISH_RACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn is_local_environment_file(relative: &str) -> bool {
    let Some(name) = Path::new(relative)
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    name == ".env" || name.starts_with(".env.")
}

fn is_dependency_path(relative: &str) -> bool {
    Path::new(relative)
        .components()
        .any(|component| component.as_os_str() == "node_modules")
}

/// created with the donor mode and renamed into place, so a partial file is never the target. symlinks are recreated as links without reading the target. nothing from the file is logged.
fn copy_included_environment_file(src: &Path, dst: &Path) -> Result<()> {
    let meta = hydration_source_metadata(src)?;
    observe_hydration_entry(&meta);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create hydrate parent {}", parent.display()))?;
    }
    if meta.file_type().is_symlink() {
        let link = fs::read_link(src).with_context(|| format!("read link {}", src.display()))?;
        std::os::unix::fs::symlink(&link, dst)
            .with_context(|| format!("link {} -> {}", dst.display(), link.display()))?;
        return Ok(());
    }
    if !meta.file_type().is_file() {
        bail!("{} is not a regular file", src.display());
    }
    let reader = File::open(src).with_context(|| format!("open {}", src.display()))?;
    let opened = reader.metadata()?;
    if !opened.is_file() || opened.len() != meta.len() {
        bail!("hydration source changed before copy: {}", src.display());
    }
    let (disk, block) = hydration_disk_guard(dst)?;
    check_hydration_allocation(
        &disk,
        block.saturating_add(meta.len().div_ceil(block).saturating_mul(block)),
    )?;
    let temp = environment_copy_temp(dst);
    let _ = fs::remove_file(&temp);
    let copy_result = (|| -> Result<()> {
        let _timing = HydrationOperation::start(|c| &mut c.file_copy_ns);
        let mut options = fs::OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .mode(meta.mode() & 0o777);
        let mut writer = options
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        let copied = io::copy(&mut (&reader).take(meta.len()), &mut writer)
            .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
        if copied != meta.len() || reader.metadata()?.len() != meta.len() {
            bail!("hydration source changed during copy: {}", src.display());
        }
        writer
            .set_permissions(meta.permissions())
            .with_context(|| format!("chmod {}", temp.display()))?;
        writer
            .sync_all()
            .with_context(|| format!("sync {}", temp.display()))?;
        fs::rename(&temp, dst)
            .with_context(|| format!("rename {} -> {}", temp.display(), dst.display()))?;
        Ok(())
    })();
    if copy_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    copy_result
}

fn environment_copy_temp(dst: &Path) -> PathBuf {
    let name = dst
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("env");
    dst.with_file_name(format!(".{name}.hydrate-tmp"))
}

/// tracked files below this stay as git wrote them: clone, compare and rename cost more than the blocks they share. in a large checkout, files at or above it are 431 of 33k tracked files and 558 of 832 MiB.
const SHARED_TRACKED_MIN_BYTES: u64 = 256 * 1024;

/// replaces each large tracked file with a clone of the donor's file when byte-identical to what git wrote, so same-volume trees share blocks. the clone is compared after it is taken, so a racing donor edit leaves git's file in place. mode and mtime stay git's; any failure keeps git's file and never fails hydration. sharing is an optimization the launch waits on, so it stops at a time budget (each replace took over a second on a loaded external drive). files not reached keep git's copy.
fn share_tracked_files(donor: &Path, target: &Path, report: &mut HydrateReport, deadline: Instant) {
    let _timing = HydrationTrace::step("share_tracked", None);
    let Ok(stage) = tempfile::Builder::new()
        .prefix(".tm-hydrate-share-")
        .tempdir_in(target)
    else {
        return;
    };
    let Ok((disk, block)) = hydration_disk_guard(stage.path()) else {
        return;
    };
    let output = match crate::git_operations::run_git_with_timeout(
        target,
        &["ls-files", "-s", "-z"],
        deadline.saturating_duration_since(Instant::now()),
    ) {
        Ok(output) if output.status.success() => output,
        _ => return,
    };
    let mut buffers = [vec![0_u8; 1 << 18], vec![0_u8; 1 << 18]];
    for (index, entry) in output.stdout.split(|byte| *byte == 0).enumerate() {
        if std::time::Instant::now() >= deadline {
            report
                .warnings
                .push("stopped sharing tracked files at the time budget".into());
            break;
        }
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((meta, relative)) = entry.split_once('\t') else {
            continue;
        };
        if !meta.starts_with("100") {
            continue;
        }
        let dst = target.join(relative);
        let Ok(dst_meta) = fs::symlink_metadata(&dst) else {
            continue;
        };
        if !dst_meta.is_file() || dst_meta.len() < SHARED_TRACKED_MIN_BYTES {
            continue;
        }
        let src = donor.join(relative);
        if !fs::symlink_metadata(&src)
            .is_ok_and(|meta| meta.is_file() && meta.len() == dst_meta.len())
        {
            continue;
        }
        let temp = stage.path().join(index.to_string());
        let shared = (|| -> Result<bool> {
            cow_clone_guarded(&src, &temp, &disk, block, false)?;
            if !files_identical(&temp, &dst, &mut buffers)? {
                return Ok(false);
            }
            fs::set_permissions(&temp, dst_meta.permissions())?;
            File::options()
                .write(true)
                .open(&temp)?
                .set_times(fs::FileTimes::new().set_modified(dst_meta.modified()?))?;
            fs::rename(&temp, &dst)?;
            Ok(true)
        })();
        match shared {
            Ok(true) => {
                report.shared_tracked_bytes += dst_meta.len();
                report.shared_tracked.push(relative.to_string());
            }
            Ok(false) => {}
            Err(error) => report
                .warnings
                .push(format!("kept git's copy of {relative}: {error:#}")),
        }
    }
}

fn files_identical(left: &Path, right: &Path, [a, b]: &mut [Vec<u8>; 2]) -> Result<bool> {
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    loop {
        let read = left.read(a)?;
        if read == 0 {
            return Ok(right.read(&mut b[..1])? == 0);
        }
        right.read_exact(&mut b[..read])?;
        if a[..read] != b[..read] {
            return Ok(false);
        }
    }
}

fn dev_for_path(path: &Path) -> io::Result<u64> {
    let mut current = path;
    loop {
        let inspect = if current.as_os_str().is_empty() {
            Path::new(".")
        } else {
            current
        };
        match fs::metadata(inspect) {
            Ok(meta) => return Ok(meta.dev()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => match current.parent() {
                Some(parent) if parent != current => current = parent,
                _ => return Err(err),
            },
            Err(err) => return Err(err),
        }
    }
}

fn same_volume(a: &Path, b: &Path) -> bool {
    #[cfg(test)]
    if FORCE_CROSS_VOLUME.with(|forced| forced.get()) {
        return false;
    }
    match (dev_for_path(a), dev_for_path(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn is_cross_device_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<io::Error>()
            && io_err.raw_os_error() == Some(libc::EXDEV)
        {
            return true;
        }
    }
    false
}

// a directory is never cloned as one unbounded allocation: hydration and cache population share these per-entry checks, including the byte-copy path across volumes.
fn hydration_disk_guard(dst: &Path) -> Result<(crate::windows::WorktreeDiskGuard, u64)> {
    let _timing = HydrationOperation::start(|c| &mut c.disk_resolve_ns);
    let existing = dst
        .ancestors()
        .find(|path| path.exists())
        .context("find hydration destination volume")?;
    Ok((
        crate::windows::WorktreeDiskGuard::resolve(dst)?,
        fs::metadata(existing)?.blksize().max(1),
    ))
}

fn hydration_source_metadata(src: &Path) -> Result<fs::Metadata> {
    let _timing = HydrationOperation::start(|c| &mut c.copy_stat_ns);
    fs::symlink_metadata(src).with_context(|| format!("stat {}", src.display()))
}

fn check_hydration_allocation(disk: &crate::windows::WorktreeDiskGuard, bytes: u64) -> Result<()> {
    observe_hydration(|counts| counts.disk_checks += 1);
    let _timing = HydrationOperation::start(|c| &mut c.disk_check_ns);
    disk.check_estimated(bytes)
}

fn recursive_copy(src: &Path, dst: &Path) -> Result<()> {
    let (disk, block) = hydration_disk_guard(dst)?;
    recursive_copy_guarded(src, dst, &disk, block)
}

fn recursive_copy_guarded(
    src: &Path,
    dst: &Path,
    disk: &crate::windows::WorktreeDiskGuard,
    block: u64,
) -> Result<()> {
    let meta = hydration_source_metadata(src)?;
    observe_hydration_entry(&meta);
    let bytes = if meta.is_file() {
        meta.len().div_ceil(block).saturating_mul(block)
    } else {
        0
    };
    check_hydration_allocation(disk, block.saturating_add(bytes))?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src).with_context(|| format!("read link {}", src.display()))?;
        std::os::unix::fs::symlink(&target, dst)
            .with_context(|| format!("link {} -> {}", dst.display(), target.display()))?;
    } else if meta.is_dir() {
        fs::create_dir(dst).with_context(|| format!("mkdir {}", dst.display()))?;
        for entry in fs::read_dir(src).with_context(|| format!("read dir {}", src.display()))? {
            let entry = entry?;
            recursive_copy_guarded(&entry.path(), &dst.join(entry.file_name()), disk, block)?;
        }
        let _timing = HydrationOperation::start(|c| &mut c.directory_metadata_ns);
        fs::set_permissions(dst, meta.permissions())?;
        File::open(dst)?.set_times(donor_times(&meta)?)?;
    } else if meta.is_file() {
        let _timing = HydrationOperation::start(|c| &mut c.file_copy_ns);
        let source = File::open(src)?;
        let source_meta = source.metadata()?;
        // opening a different or growing donor must not outrun the allocation just admitted: never copy beyond that bound.
        if !source_meta.is_file() || source_meta.len() != meta.len() {
            bail!("hydration source changed before copy: {}", src.display());
        }
        let mut output = File::options().write(true).create_new(true).open(dst)?;
        let copied = io::copy(&mut (&source).take(meta.len()), &mut output)?;
        if copied != meta.len() || source.metadata()?.len() != meta.len() {
            bail!("hydration source changed during copy: {}", src.display());
        }
        output.set_permissions(meta.permissions())?;
        output.set_times(donor_times(&meta)?)?;
    } else {
        bail!("unsupported hydration source: {}", src.display());
    }
    Ok(())
}

fn clone_entry(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create hydrate parent {}", parent.display()))?;
    }
    if same_volume(src, dst) {
        match cow_clone(src, dst, true) {
            Ok(()) => return Ok(()),
            Err(err) if is_cross_device_error(&err) => {}
            Err(err) => return Err(err),
        }
    }
    recursive_copy(src, dst)
}

/// tests simulate a concurrent installer: with the race hook armed, the destination appears after our checks, during the copy.
#[cfg(test)]
fn run_pre_publish_race_hook(dst: &Path) {
    if PRE_PUBLISH_RACE.with(|armed| armed.get()) {
        let _ = fs::create_dir_all(dst);
        let _ = fs::write(dst.join(".caller-install-marker"), "caller");
    }
}

/// runs `command` detached in its own process group at background priority, so a session teardown signalling our group cannot stop it halfway and strand a half-deleted tree. a reaper thread collects it while we live. false when the spawn failed, so the caller works synchronously and nothing leaks.
fn spawn_detached_background(mut command: Command) -> bool {
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

/// only our own staging prefixes are ever deleted (hydration staging, cache temps, evictions, disposals moved out of the worktree); anything else is caller data.
fn owned_unpublished_staging(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !name.starts_with(".tm-hydrate-")
        && !name.starts_with(".tmp-")
        && !name.starts_with(".evict-")
        && !name.starts_with(".tm-discard-")
    {
        return false;
    }
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

/// deletes an unpublished private staging tree without blocking setup: a lost publication race left a 400k-entry clone whose TempDir drop held the setup lock for tens of minutes. the detached deleter owns the uniquely named path; plain `rm` as before. if the spawn fails the deletion runs synchronously. the caller must pass an isolated path (staging moved out of the worktree first) so a retirement rename or path reuse cannot redirect the delayed deleter.
fn discard_unpublished_staging(staging: PathBuf) {
    if !owned_unpublished_staging(&staging) {
        return;
    }
    let mut command = Command::new("nice");
    command.args(["-n", "19", "rm", "-rf", "--"]).arg(&staging);
    if !spawn_detached_background(command) {
        let _ = fs::remove_dir_all(&staging);
    }
}

/// moves hydration staging out of the worktree to a unique disposal sibling on the same volume, so the detached deleter never targets a path inside an active worktree. synchronous while the setup lock blocks retirement. returns the disposal path, or None when nothing to delete or the move failed and the caller must fall back synchronously under the lock.
fn move_hydration_staging_to_disposal(staging: &Path, worktree: &Path) -> Option<PathBuf> {
    if !owned_unpublished_staging(staging) {
        return None;
    }
    let parent = worktree.parent()?;
    if !fs::symlink_metadata(parent)
        .map(|meta| meta.file_type().is_dir())
        .unwrap_or(false)
    {
        return None;
    }
    if !same_volume(staging, parent) {
        return None;
    }
    move_to_temporary_path(staging, parent, ".tm-discard-")
}

/// moves staging out of the worktree, then deletes in the background. when the move fails the staging is still inside the worktree under the setup lock, so synchronous removal is safe; when already gone (retired with the tree) the trash drain owns it. only the disposal path this call moved is deleted: the parent is caller-controlled, so no sweep over `.tm-discard-*` can prove ownership, and a crash between move and deleter leaves its directory rather than risking caller data.
fn discard_hydration_staging(staging: PathBuf, worktree: &Path) {
    if !owned_unpublished_staging(&staging) {
        return;
    }
    if let Some(disposal) = move_hydration_staging_to_disposal(&staging, worktree) {
        discard_unpublished_staging(disposal);
    } else if fs::symlink_metadata(&staging).is_ok() {
        let _ = fs::remove_dir_all(&staging);
    }
}

/// cache temps are outside every worktree: `.evict-*` makes them eligible for immediate cleanup if this process dies before deletion.
fn discard_cache_temp(temp: PathBuf) {
    if !owned_unpublished_staging(&temp) {
        return;
    }
    if let Some(evicted) = temp
        .parent()
        .and_then(|parent| move_to_temporary_path(&temp, parent, ".evict-"))
    {
        discard_unpublished_staging(evicted);
    } else if fs::symlink_metadata(&temp).is_ok() {
        discard_unpublished_staging(temp);
    }
}

/// what blocks publication, for the lost-race trace line: kinds only, never names beyond the entry's own relative path, never contents.
fn describe_publish_blocker(dst: &Path) -> String {
    match fs::symlink_metadata(dst) {
        Ok(meta) if meta.file_type().is_symlink() => "symlink".into(),
        Ok(meta) if meta.is_dir() => "directory".into(),
        Ok(meta) if meta.is_file() => format!("file ({} bytes)", meta.len()),
        Ok(_) => "special file".into(),
        Err(error) => format!("unreadable ({error})"),
    }
}

fn log_lost_publish_race(relative: &str, dst: &Path) {
    eprintln!(
        "worktree: hydration publish skipped for {relative}: destination exists ({}); staged copy deletes in the background",
        describe_publish_blocker(dst)
    );
}

/// a caller can install while deferred hydration runs: publish a complete entry without replacing its output and clean up only our private staging. an unpublished tree deletes in the background (a lost race's full clone held setup for tens of minutes).
fn clone_hydration_entry(
    donor: &Path,
    worktree: &Path,
    src: &Path,
    relative: &str,
    report: &mut HydrateReport,
) -> Result<bool> {
    let _entry_timing = HydrationTrace::step("entry", Some(relative));
    let worktree = fs::canonicalize(worktree)?;
    let dst = worktree.join(relative);
    let parent = dst
        .parent()
        .context("hydration destination has no parent")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".tm-hydrate-")
        .tempdir_in(parent)?;
    let entry = staging.path().join("entry");
    let build = (|| -> Result<Option<HydrateReport>> {
        let mut prepared = HydrateReport::default();
        if is_node_modules_dir(relative) {
            {
                let _timing = HydrationTrace::step("copy", Some(relative));
                clone_node_modules_without_caches(src, &entry, relative, &mut prepared)?;
            }
            #[cfg(test)]
            run_pre_publish_race_hook(&dst);
            // the copy took minutes and a concurrent install may have published since our checks: repair walks the whole staged tree again, so skip it and the publish when the destination is present.
            if fs::symlink_metadata(&dst).is_ok() {
                return Ok(None);
            }
            // all destructive preparation ends before the entry becomes caller-owned; never follow a root link into an existing install.
            if fs::symlink_metadata(&entry).is_ok_and(|meta| meta.file_type().is_dir()) {
                let tree = HydrationTree {
                    worktree: &worktree,
                    entry: &entry,
                    relative,
                };
                {
                    let _timing = HydrationTrace::step("link_repair", Some(relative));
                    prune_stale_workspace_links(donor, &tree, &mut prepared);
                }
                {
                    let _timing = HydrationTrace::step("duplicate_pruning", Some(relative));
                    scan_node_modules_level(&tree, &entry, &mut prepared);
                }
            }
        } else {
            let _timing = HydrationTrace::step("copy", Some(relative));
            clone_entry(src, &entry)?;
            #[cfg(test)]
            run_pre_publish_race_hook(&dst);
        }
        Ok(Some(prepared))
    })();
    let prepared = match build {
        Ok(Some(prepared)) => prepared,
        Ok(None) => {
            log_lost_publish_race(relative, &dst);
            discard_hydration_staging(staging.keep(), &worktree);
            return Ok(false);
        }
        Err(error) => {
            discard_hydration_staging(staging.keep(), &worktree);
            return Err(error);
        }
    };
    let published = {
        let _timing = HydrationTrace::step("publication", Some(relative));
        match publish_hydration_entry(&entry, &dst) {
            Ok(published) => published,
            Err(error) => {
                discard_hydration_staging(staging.keep(), &worktree);
                return Err(error);
            }
        }
    };
    if published {
        report.warnings.extend(prepared.warnings);
        report.pruned_links.extend(prepared.pruned_links);
        report.pruned_duplicates.extend(prepared.pruned_duplicates);
        report.repointed_links.extend(prepared.repointed_links);
    } else {
        log_lost_publish_race(relative, &dst);
        discard_hydration_staging(staging.keep(), &worktree);
    }
    Ok(published)
}

fn publish_hydration_entry(entry: &Path, dst: &Path) -> Result<bool> {
    exclusive_rename(entry, dst).context("publish hydrated entry without replacing caller output")
}

/// refuses when anything already owns `dst`: plain `rename(2)` replaces an empty target directory, so collision retries on its error alone can delete another owner's tree. false when the target exists, so the caller retries under a fresh name or treats the race as lost.
pub(crate) fn exclusive_rename(src: &Path, dst: &Path) -> Result<bool> {
    let source = std::ffi::CString::new(src.as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(dst.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        ) as i32
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let result = -1;
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::AlreadyExists {
        return Ok(false);
    }
    Err(error.into())
}

/// immediate node_modules children that are pure build caches: in one donor `.cache` is 2.3G (bundler, worklets, typecheck) and `.vite*` is recreated on demand, while other dot entries (.bin, .mf, .vxrn, .on-zero, .rnx-baseline) are kilobytes. a fresh install and build recreates the skipped entries; package dist output stays cloned.
fn is_skipped_cache_entry(name: &str) -> bool {
    name == ".cache" || name.starts_with(".vite")
}

/// clones child by child, leaving build caches behind: a single directory clone would carry gigabytes of cache that diverges on first write.
fn clone_node_modules_without_caches(
    src: &Path,
    dst: &Path,
    relative: &str,
    report: &mut HydrateReport,
) -> Result<()> {
    let meta = hydration_source_metadata(src)?;
    if !meta.file_type().is_dir() {
        return clone_entry(src, dst);
    }
    observe_hydration_entry(&meta);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create hydrate parent {}", parent.display()))?;
    }
    let (disk, block) = hydration_disk_guard(dst)?;
    check_hydration_allocation(&disk, block)?;
    fs::create_dir(dst).with_context(|| format!("mkdir {}", dst.display()))?;
    let mut entries: Vec<_> = fs::read_dir(src)
        .with_context(|| format!("read {}", src.display()))?
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    let mut is_same_volume = same_volume(src, dst);

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tm-retired-") {
            continue;
        }
        if is_skipped_cache_entry(&name_str) {
            report.warnings.push(format!(
                "skipped {relative}/{name_str}: build cache, rebuilt on demand"
            ));
            continue;
        }
        let child_src = entry.path();
        let child_dst = dst.join(&name);
        let res = if is_same_volume {
            match cow_clone_guarded(&child_src, &child_dst, &disk, block, true) {
                Ok(()) => Ok(()),
                Err(err) if is_cross_device_error(&err) => {
                    is_same_volume = false;
                    recursive_copy_guarded(&child_src, &child_dst, &disk, block)
                }
                Err(err) => Err(err),
            }
        } else {
            recursive_copy_guarded(&child_src, &child_dst, &disk, block)
        };
        if let Err(error) = res {
            // the partial tree stays for the caller, which discards its staging in the background; removing it here would block setup.
            return Err(error).with_context(|| {
                format!("clone {} -> {}", child_src.display(), child_dst.display())
            });
        }
    }
    // after the children, so a read-only source directory is writable while we fill it.
    let _timing = HydrationOperation::start(|c| &mut c.directory_metadata_ns);
    fs::set_permissions(dst, meta.permissions())
        .with_context(|| format!("chmod {}", dst.display()))?;
    Ok(())
}

fn cow_clone(src: &Path, dst: &Path, copy_if_unsupported: bool) -> Result<()> {
    let (disk, block) = hydration_disk_guard(dst)?;
    cow_clone_guarded(src, dst, &disk, block, copy_if_unsupported)
}

fn cow_clone_guarded(
    src: &Path,
    dst: &Path,
    disk: &crate::windows::WorktreeDiskGuard,
    block: u64,
    copy_if_unsupported: bool,
) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = copy_if_unsupported;
    let meta = hydration_source_metadata(src)?;
    observe_hydration_entry(&meta);
    // the macOS subtree estimate includes the directory itself.
    #[cfg(target_os = "macos")]
    if meta.is_dir() {
        return clone_directory_tree(src, dst, disk, block);
    }
    check_hydration_allocation(disk, block)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src).with_context(|| format!("read link {}", src.display()))?;
        std::os::unix::fs::symlink(&target, dst)?;
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    if meta.is_dir() {
        fs::create_dir(dst).with_context(|| format!("mkdir {}", dst.display()))?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            cow_clone_guarded(
                &entry.path(),
                &dst.join(entry.file_name()),
                disk,
                block,
                copy_if_unsupported,
            )?;
        }
        finish_directory_clone(src, dst, &meta)?;
        return Ok(());
    }
    if !meta.is_file() {
        bail!("unsupported hydration source: {}", src.display());
    }
    #[cfg(target_os = "macos")]
    {
        macos_clonefile(src, dst)
    }
    #[cfg(target_os = "linux")]
    {
        match linux_clone(src, dst) {
            Err(error)
                if copy_if_unsupported
                    && error.downcast_ref::<io::Error>().is_some_and(|error| {
                        matches!(
                            error.raw_os_error(),
                            Some(libc::EOPNOTSUPP) | Some(libc::ENOTTY)
                        )
                    }) =>
            {
                // unsupported reflinks still need complete bytes: the copy path admits their full allocation and refuses changed donors.
                recursive_copy_guarded(src, dst, disk, block)
            }
            result => result,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        bail!("copy-on-write clone is not supported on this platform");
    }
}

// linux has no directory reflink, so the traversal restores permissions and times a recursive clone would carry.
#[cfg(not(target_os = "macos"))]
fn finish_directory_clone(_src: &Path, dst: &Path, meta: &fs::Metadata) -> Result<()> {
    let _timing = HydrationOperation::start(|c| &mut c.directory_metadata_ns);
    fs::set_permissions(dst, meta.permissions())?;
    File::open(dst)?.set_times(donor_times(meta)?)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_clonefile(src: &Path, dst: &Path) -> Result<()> {
    let _timing = HydrationOperation::start(|c| &mut c.file_clone_ns);
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    use std::os::fd::AsRawFd;
    let source = File::open(src)?;
    if !source.metadata()?.is_file() {
        bail!("hydration source is no longer a file: {}", src.display());
    }
    let dst_c = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("clone dest path contains NUL"))?;
    let rc = unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, dst_c.as_ptr(), 0) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    Err(anyhow::Error::new(err).context(format!(
        "clonefile {} -> {}",
        src.display(),
        dst.display()
    )))
}

// clonefile(2) clones a whole directory in one call; a per-file traversal measured 6-10x slower on a 50k-entry node_modules slice. the subtree is still admitted before it is written: one block per entry, counted by a walk reading only directory entry types (stat per entry made it 4-8x slower on 500k entries), so file_bytes leaves these subtrees out. a second sample after the clone catches a competing writer, and every caller discards the private destination on error.
#[cfg(target_os = "macos")]
fn clone_directory_tree(
    src: &Path,
    dst: &Path,
    disk: &crate::windows::WorktreeDiskGuard,
    block: u64,
) -> Result<()> {
    let mut entries = 1u64;
    let mut pending = vec![src.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("read dir {}", dir.display()))? {
            let entry = entry?;
            let kind = {
                let _timing = HydrationOperation::start(|c| &mut c.copy_stat_ns);
                entry
                    .file_type()
                    .with_context(|| format!("stat {}", entry.path().display()))?
            };
            observe_hydration_count(0);
            if kind.is_dir() {
                pending.push(entry.path());
            } else if !kind.is_file() && !kind.is_symlink() {
                bail!("unsupported hydration source: {}", entry.path().display());
            }
            entries += 1;
        }
    }
    check_hydration_allocation(disk, block.saturating_mul(entries))?;
    macos_clonefile_tree(src, dst)?;
    observe_hydration(|counts| counts.disk_checks += 1);
    let _timing = HydrationOperation::start(|c| &mut c.disk_check_ns);
    disk.check()
}

#[cfg(target_os = "macos")]
fn macos_clonefile_tree(src: &Path, dst: &Path) -> Result<()> {
    let _timing = HydrationOperation::start(|c| &mut c.file_clone_ns);
    let src_c = std::ffi::CString::new(src.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("clone source path contains NUL"))?;
    let dst_c = std::ffi::CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("clone dest path contains NUL"))?;
    // CLONE_NOFOLLOW from <sys/clonefile.h>, which libc does not export: a source swapped for a link between walk and clone is refused.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let rc = unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        return Ok(());
    }
    Err(
        anyhow::Error::new(io::Error::last_os_error()).context(format!(
            "clonefile {} -> {}",
            src.display(),
            dst.display()
        )),
    )
}

#[cfg(target_os = "linux")]
fn linux_clone(src: &Path, dst: &Path) -> Result<()> {
    let _timing = HydrationOperation::start(|c| &mut c.file_clone_ns);
    let meta = fs::symlink_metadata(src).with_context(|| format!("stat {}", src.display()))?;
    File::options()
        .write(true)
        .create_new(true)
        .open(dst)
        .with_context(|| format!("create {}", dst.display()))?;
    let src_file = File::open(src)?;
    let dst_file = File::options().write(true).open(dst)?;
    use std::os::fd::AsRawFd;
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), libc::FICLONE, src_file.as_raw_fd()) };
    if rc == 0 {
        // FICLONE copies data, not metadata, and `File::create` made this 0666 masked by the umask: without this every `node_modules/.bin/*` is non-executable. macOS `clonefile` carries the mode itself.
        fs::set_permissions(dst, meta.permissions())
            .with_context(|| format!("chmod {}", dst.display()))?;
        // nor times: a fresh mtime makes a stale donor build look newer than its sources to every freshness guard.
        dst_file.set_times(donor_times(&meta)?)?;
        return Ok(());
    }
    let err = io::Error::last_os_error();
    fs::remove_file(dst).context("remove failed hydration clone before copying")?;
    Err(anyhow::Error::new(err).context(format!("FICLONE {} -> {}", src.display(), dst.display())))
}

fn donor_times(meta: &fs::Metadata) -> Result<fs::FileTimes> {
    Ok(fs::FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn hydration_reads_globs_and_dependency_ranges_without_changing_existing_files() {
        {
            assert!(glob_match("proof.webp", "**/*.webp"));
            assert!(glob_match("a/b/proof.webp", "**/*.webp"));
            assert!(glob_match("x/y", "x/**/y"));
            assert!(glob_match("x/a/b/y", "x/**/y"));
            assert!(glob_match("scripts/tmp/", "scripts/tmp/*"));
            assert!(!glob_match("proof.png", "**/*.webp"));
            assert!(!glob_match("xy", "x/**/y"));
        }

        {
            let patterns = parse_include(".env\n.env.*\ngui/node_modules\n!skip-me\n");
            assert!(matching_include(".env", &patterns).is_some());
            assert!(matching_include(".env.local", &patterns).is_some());
            assert!(matching_include("gui/node_modules", &patterns).is_some());
            assert!(!matching_include("target", &patterns).is_some());
            assert!(!matching_include("skip-me", &patterns).is_some());
        }

        {
            let cases: &[(&str, &str, Option<bool>)] = &[
                ("1.0.0", "^1 || ^2", Some(true)),
                ("2.0.0", "^1 || ^2", Some(true)),
                ("3.0.0", "^1 || ^2", Some(false)),
                ("1.0.0", "^1||^2", Some(true)),
                ("5.0.0", "^5.0.0", Some(true)),
                ("8.0.0", "^5.0.0", Some(false)),
                ("5.1.0", "^5.0.0", Some(true)),
                ("6.0.0", "^5.0.0", Some(false)),
                ("0.2.3", "^0.2.3", Some(true)),
                ("0.3.0", "^0.2.3", Some(false)),
                ("0.0.3", "^0.0.3", Some(true)),
                ("0.0.4", "^0.0.3", Some(false)),
                ("1.2.3", "~1.2.3", Some(true)),
                ("1.3.0", "~1.2.3", Some(false)),
                ("1.2.9", "~1.2", Some(true)),
                ("1.3.0", "~1.2", Some(false)),
                ("2.0.0", "~1", Some(false)),
                ("1.9.9", "~1", Some(true)),
                ("1.2.3", "1.2.3", Some(true)),
                ("1.2.4", "1.2.3", Some(false)),
                ("1.2.3", "=1.2.3", Some(true)),
                ("1.5.0", "1", Some(true)),
                ("2.0.0", "1", Some(false)),
                ("1.2.9", "1.2", Some(true)),
                ("1.3.0", "1.2", Some(false)),
                ("1.2.3", "1.x", Some(true)),
                ("1.9.0", "1.x", Some(true)),
                ("2.0.0", "1.x", Some(false)),
                ("1.2.3", ">=1.0.0 <2.0.0", Some(true)),
                ("2.0.0", ">=1.0.0 <2.0.0", Some(false)),
                ("0.9.0", ">=1.0.0 <2.0.0", Some(false)),
                ("1.2.3", "*", Some(true)),
                ("1.2.3", "", Some(true)),
                ("1.2.3", "1.2.3 - 2.3.4", Some(true)),
                ("2.3.4", "1.2.3 - 2.3.4", Some(true)),
                ("2.3.5", "1.2.3 - 2.3.4", Some(false)),
                ("2.3.9", "1.2 - 2.3", Some(true)),
                ("2.4.0", "1.2 - 2.3", Some(false)),
                ("1.2.3", ">1.2.0", Some(true)),
                ("1.2.0", ">1.2", Some(false)),
                ("1.3.0", ">1.2", Some(true)),
                ("1.2.9", "<=1.2", Some(true)),
                ("1.3.0", "<=1.2", Some(false)),
                ("2.0.0", ">1", Some(true)),
                ("1.9.9", ">1", Some(false)),
                ("1.0.0", "v1.0.0", Some(true)),
                ("1.0.0", "latest", None),
                ("1.0.0", "npm:other@1.0.0", None),
                ("1.0.0", "https://example.com/t.tgz", None),
                ("1.0.0-beta", "^1.0.0", None),
                ("notaversion", "^1.0.0", None),
                ("1.0.0", "bogus range !!", None),
            ];
            for (version, range, expected) in cases {
                assert_eq!(
                    range_satisfied(version, range),
                    *expected,
                    "version {version} against range {range}"
                );
            }
        }

        {
            assert_eq!(parent_cache_key(Path::new("")), "root");
            assert_eq!(parent_cache_key(Path::new("gui")), "gui");
            assert_eq!(parent_cache_key(Path::new("a/b")), "a%2Fb");
            assert_ne!(
                parent_cache_key(Path::new("a/b")),
                parent_cache_key(Path::new("a%2Fb"))
            );
        }
    }

    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::io::IntoRawFd;

    fn hydrate(donor: &Path, target: &Path) -> Result<HydrateReport> {
        hydrate_selected(donor, target, HydrationPhase::Remaining, true)
    }

    #[test]
    fn hydration_publishes_only_absent_paths_and_cleans_its_staging() {
        {
            let root = tempfile::tempdir().unwrap();
            let staging = root.path().join(".tm-hydrate-test");
            let outside = root.path().join("keep");
            fs::create_dir(&staging).unwrap();
            fs::create_dir(&outside).unwrap();
            let staging_fd = File::open(&staging).unwrap().into_raw_fd();
            let outside_fd = File::open(&outside).unwrap().into_raw_fd();
            release_process_hydration_handles(root.path());
            assert_eq!(
                unsafe { libc::fcntl(staging_fd, libc::F_GETFD) },
                -1,
                "staging directory fd must be closed"
            );
            assert_ne!(
                unsafe { libc::fcntl(outside_fd, libc::F_GETFD) },
                -1,
                "a directory outside staging stays open"
            );
            unsafe { libc::close(outside_fd) };
        }

        {
            let _policy = neutral_policy();
            use std::os::fd::AsRawFd;
            let stdout_fd = std::io::stdout().as_raw_fd();
            let before = unsafe { libc::fcntl(stdout_fd, libc::F_GETFL) };
            assert!(before >= 0, "read cli stdout flags");
            let root = tempfile::tempdir().unwrap();
            // some runners already give cargo nonblocking stdout: set the child flag opposite to the parent's so inheritance would change it either way.
            let child_nonblocking = (before ^ libc::O_NONBLOCK) & libc::O_NONBLOCK;
            run_setup(root.path(), &[format!(
            "python3 -c 'import fcntl, os; flags = fcntl.fcntl(1, fcntl.F_GETFL); fcntl.fcntl(1, fcntl.F_SETFL, (flags & ~os.O_NONBLOCK) | {child_nonblocking})'"
        )])
        .unwrap();
            let after = unsafe { libc::fcntl(stdout_fd, libc::F_GETFL) };
            // restore before asserting so a failure cannot poison sibling tests sharing this stdout.
            if before != after {
                unsafe { libc::fcntl(stdout_fd, libc::F_SETFL, before) };
            }
            assert_eq!(before, after, "setup child mutated cli stdout flags");
        }

        {
            let _policy = neutral_policy();
            let root = tempfile::tempdir().unwrap();
            let donor = root.path().join("donor");
            fs::create_dir_all(donor.join("node_modules/staged-pkg")).unwrap();
            fs::write(donor.join("node_modules/staged-pkg/index.js"), "staged\n").unwrap();
            fs::create_dir_all(donor.join("dist")).unwrap();
            fs::write(donor.join("dist/bundle.js"), "staged\n").unwrap();
            let worktree = root.path().join("worktree");
            fs::create_dir(&worktree).unwrap();

            let _race = PrePublishRaceGuard::enter();
            for relative in ["node_modules", "dist"] {
                let mut report = HydrateReport::default();
                let published = clone_hydration_entry(
                    &donor,
                    &worktree,
                    &donor.join(relative),
                    relative,
                    &mut report,
                )
                .unwrap();
                assert!(!published, "{relative} must lose the race");
                assert_eq!(
                    fs::read(worktree.join(relative).join(".caller-install-marker")).unwrap(),
                    b"caller",
                    "{relative}: the caller's output must stay in place"
                );
                assert!(
                    fs::symlink_metadata(worktree.join(relative).join("staged-pkg")).is_err()
                        && fs::symlink_metadata(worktree.join(relative).join("bundle.js")).is_err(),
                    "{relative}: staged content must not leak into the caller's tree"
                );
            }
            drop(_race);
            assert_eq!(
                staging_leftovers(&worktree),
                0,
                "lost-race staging must leave the worktree"
            );
        }

        {
            let root = tempfile::tempdir().unwrap();
            let entry = root.path().join("entry");
            fs::create_dir(&entry).unwrap();
            fs::write(entry.join("staged.txt"), "staged\n").unwrap();

            let fresh = root.path().join("fresh");
            assert!(publish_hydration_entry(&entry, &fresh).unwrap());
            assert_eq!(fs::read(fresh.join("staged.txt")).unwrap(), b"staged\n");
            assert!(fs::symlink_metadata(&entry).is_err());

            let dir = root.path().join("dir");
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("caller.txt"), "caller\n").unwrap();
            let file = root.path().join("file");
            fs::write(&file, "caller\n").unwrap();
            let link = root.path().join("link");
            std::os::unix::fs::symlink("nowhere", &link).unwrap();
            for dst in [&dir, &file, &link] {
                let staged = root.path().join("staged");
                let _ = fs::remove_dir_all(&staged);
                fs::create_dir(&staged).unwrap();
                assert!(!publish_hydration_entry(&staged, dst).unwrap());
                assert!(
                    fs::symlink_metadata(&staged).is_ok(),
                    "the loser keeps its staged tree"
                );
            }
            assert_eq!(fs::read(dir.join("caller.txt")).unwrap(), b"caller\n");
            assert_eq!(fs::read(&file).unwrap(), b"caller\n");
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("nowhere"));
        }

        {
            let _policy = neutral_policy();
            let root = tempfile::tempdir().unwrap();
            let worktree = root.path().join("worktree");
            fs::create_dir(&worktree).unwrap();
            let staging = worktree.join(".tm-hydrate-test-fence");
            fs::create_dir_all(staging.join("pkg")).unwrap();
            fs::write(staging.join("pkg/file.js"), "staged\n").unwrap();
            let caller = worktree.join("caller.txt");
            fs::write(&caller, "caller\n").unwrap();

            let disposal = move_hydration_staging_to_disposal(&staging, &worktree)
                .expect("staging must move to a disposal sibling");
            assert!(
                fs::symlink_metadata(&staging).is_err(),
                "original staging path must be gone synchronously"
            );
            assert_eq!(
                disposal.parent().unwrap(),
                root.path(),
                "disposal must sit beside the worktree, outside retirement"
            );
            assert!(
                disposal
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".tm-discard-"),
                "disposal must carry the owned prefix"
            );
            assert_eq!(
                fs::read(disposal.join("pkg/file.js")).unwrap(),
                b"staged\n",
                "staged content moves with the disposal"
            );
            assert_eq!(
                fs::read(&caller).unwrap(),
                b"caller\n",
                "caller output stays in place"
            );

            discard_hydration_staging(caller.clone(), &worktree);
            assert_eq!(
                fs::read(&caller).unwrap(),
                b"caller\n",
                "owned check must refuse caller data"
            );
            let _ = fs::remove_dir_all(&disposal);
        }

        {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("src");
            fs::create_dir(&src).unwrap();
            fs::write(src.join("staged.txt"), "staged\n").unwrap();
            let occupied = root.path().join("occupied");
            fs::create_dir(&occupied).unwrap();
            assert!(
                !exclusive_rename(&src, &occupied).unwrap(),
                "an existing empty target must read as a collision, not a replace"
            );
            assert!(occupied.is_dir());
            assert_eq!(fs::read_dir(&occupied).unwrap().count(), 0);
            assert_eq!(fs::read(src.join("staged.txt")).unwrap(), b"staged\n");
            let fresh = root.path().join("fresh");
            assert!(exclusive_rename(&src, &fresh).unwrap());
            assert_eq!(fs::read(fresh.join("staged.txt")).unwrap(), b"staged\n");
        }
    }

    const ENV_MARKER: &[u8] = b"synthetic-env-marker\n";
    const ENV_LOCAL_DONOR: &[u8] = b"synthetic-env-local-donor\n";
    const ENV_LOCAL_TARGET: &[u8] = b"synthetic-env-local-target\n";
    const DEP_MARKER: &[u8] = b"synthetic-dependency-marker\n";
    const PAYLOAD_MARKER: &[u8] = b"synthetic-payload-marker\n";
    const EXCLUDED_MARKER: &[u8] = b"synthetic-excluded-marker\n";

    struct CrossVolumeGuard;

    impl CrossVolumeGuard {
        fn enter() -> Self {
            FORCE_CROSS_VOLUME.with(|forced| forced.set(true));
            Self
        }
    }

    impl Drop for CrossVolumeGuard {
        fn drop(&mut self) {
            FORCE_CROSS_VOLUME.with(|forced| forced.set(false));
        }
    }

    /// worktree writes hold their volume to the machine policy's disk floor, read from the state home: these checks run under a state home with no policy so a fixture does not inherit the host's floor. the floor itself is exercised in git_operations against an injected volume sample.
    fn neutral_policy() -> crate::test_env::EnvGuard {
        crate::test_env::EnvGuard::temp_state_home().0
    }

    fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn init_repo(repo: &Path) {
        fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
    }

    fn init_committed_repo(repo: &Path, gitignore: &str, include: &str) {
        init_repo(repo);
        fs::write(repo.join(".gitignore"), gitignore).unwrap();
        fs::write(repo.join(".worktreeinclude"), include).unwrap();
        fs::write(repo.join("tracked.txt"), "ok\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "init"]);
    }

    #[test]
    fn hydrate_supplies_declared_env_across_volumes_without_dependency_trees() {
        let _policy = neutral_policy();
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        init_committed_repo(
            &repo,
            ".env\n.env.*\ngui/node_modules/\npayload.bin\n",
            ".env\n.env.*\n!.env.skip\ngui/node_modules\npayload.bin\n",
        );
        write_mode(&repo.join(".env"), ENV_MARKER, 0o600);
        write_mode(&repo.join(".env.local"), ENV_LOCAL_DONOR, 0o600);
        write_mode(&repo.join(".env.skip"), EXCLUDED_MARKER, 0o600);
        write_mode(&repo.join("payload.bin"), PAYLOAD_MARKER, 0o644);
        write_mode(
            &repo.join("gui/node_modules/pkg/index.js"),
            DEP_MARKER,
            0o644,
        );

        let same = root.path().join("same");
        add_worktree(&repo, &same, "branch-same");
        assert!(
            same_volume(&repo, &same),
            "the fixture must share a volume so the cross-volume branch is forced"
        );
        let same_report = hydrate(&repo, &same).expect("same-volume hydrate");
        assert!(
            same_report
                .cloned
                .iter()
                .any(|path| path == "gui/node_modules"),
            "same-volume copy-on-write still hydrates dependency trees: {same_report:?}"
        );
        assert_eq!(fs::read(same.join(".env")).unwrap(), ENV_MARKER);
        assert_eq!(
            fs::read(same.join("gui/node_modules/pkg/index.js")).unwrap(),
            DEP_MARKER
        );

        let cross = root.path().join("cross");
        add_worktree(&repo, &cross, "branch-cross");
        write_mode(&cross.join(".env.local"), ENV_LOCAL_TARGET, 0o600);
        let _guard = CrossVolumeGuard::enter();
        let cross_report = hydrate(&repo, &cross).expect("cross-volume hydrate");
        assert!(
            cross_report.failed.is_empty(),
            "a present environment file should hydrate: {cross_report:?}"
        );
        assert!(
            cross_report.cloned.iter().any(|path| path == ".env"),
            "declared .env must be supplied across volumes: {cross_report:?}"
        );
        assert_eq!(fs::read(cross.join(".env")).unwrap(), ENV_MARKER);
        let donor_env = fs::symlink_metadata(repo.join(".env")).unwrap();
        let copied_env = fs::symlink_metadata(cross.join(".env")).unwrap();
        assert_eq!(donor_env.mode() & 0o777, 0o600);
        assert_eq!(copied_env.mode() & 0o777, donor_env.mode() & 0o777);
        assert_eq!(copied_env.uid(), donor_env.uid());
        assert_eq!(fs::read(repo.join(".env")).unwrap(), ENV_MARKER);
        assert_eq!(
            fs::read(cross.join(".env.local")).unwrap(),
            ENV_LOCAL_TARGET
        );
        assert_eq!(fs::read(repo.join(".env.local")).unwrap(), ENV_LOCAL_DONOR);
        assert!(!cross.join(".env.skip").exists());
        assert!(!cross.join("payload.bin").exists());
        assert!(!cross.join("gui/node_modules").exists());
        assert_eq!(
            fs::read(repo.join("gui/node_modules/pkg/index.js")).unwrap(),
            DEP_MARKER
        );
        assert!(
            cross_report
                .skipped
                .iter()
                .any(|path| path == "gui/node_modules"),
            "dependency trees stay unhydrated across volumes: {cross_report:?}"
        );
        assert!(
            cross_report
                .skipped
                .iter()
                .any(|path| path == "payload.bin"),
            "non-environment files stay unhydrated across volumes: {cross_report:?}"
        );
    }

    #[test]
    fn hydration_validates_inputs_and_discovers_the_literal_checkout() {
        {
            let _policy = neutral_policy();
            let root = tempfile::tempdir().expect("root");
            let repo = root.path().join("repo");
            init_committed_repo(
                &repo,
                ".env\ngui/node_modules/\n",
                ".env\ngui/node_modules\n",
            );
            write_mode(&repo.join("nested/.env"), ENV_MARKER, 0o600);
            write_mode(
                &repo.join("gui/node_modules/pkg/index.js"),
                DEP_MARKER,
                0o644,
            );
            let target = root.path().join("target");
            add_worktree(&repo, &target, "branch-target");
            fs::write(target.join("nested"), b"keep-target\n").unwrap();
            let _guard = CrossVolumeGuard::enter();
            let error = hydrate(&repo, &target)
                .expect_err("a failed environment copy must not report ready");
            let message = format!("{error:#}");
            assert!(
                message.contains("nested/.env"),
                "the failure must name the path: {message}"
            );
            assert!(
                !message.contains("synthetic-env-marker"),
                "the failure must not include file contents: {message}"
            );
            assert_eq!(fs::read(target.join("nested")).unwrap(), b"keep-target\n");
            assert!(!target.join("nested/.env").exists());
            assert!(!target.join("gui/node_modules").exists());
            assert_eq!(fs::read(repo.join("nested/.env")).unwrap(), ENV_MARKER);
            assert_eq!(
                fs::read(repo.join("gui/node_modules/pkg/index.js")).unwrap(),
                DEP_MARKER
            );
        }

        {
            // a worktree outside mise's trusted config paths made every shim fail with an untrusted-config error.
            let mut env = crate::test_env::EnvGuard::new();
            env.set_temp_state_home();
            env.remove_var(MISE_TRUSTED_CONFIG_PATHS_ENV);
            let root = tempfile::tempdir().unwrap();
            run_setup(
                root.path(),
                &["echo ${MISE_TRUSTED_CONFIG_PATHS:-} > trusted-paths".to_string()],
            )
            .unwrap();
            let trusted = fs::read_to_string(root.path().join("trusted-paths")).unwrap();
            let covered: Vec<_> = std::env::split_paths(trusted.trim()).collect();
            assert_eq!(covered, vec![root.path().to_path_buf()], "{trusted:?}");

            env.set_var(MISE_TRUSTED_CONFIG_PATHS_ENV, "/already-trusted");
            run_setup(
                root.path(),
                &["echo ${MISE_TRUSTED_CONFIG_PATHS:-} > trusted-paths".to_string()],
            )
            .unwrap();
            let trusted = fs::read_to_string(root.path().join("trusted-paths")).unwrap();
            let covered: Vec<_> = std::env::split_paths(trusted.trim()).collect();
            assert_eq!(
                covered,
                vec![PathBuf::from("/already-trusted"), root.path().to_path_buf()],
                "{trusted:?}"
            );
        }
    }

    #[test]
    fn hydrate_source_matched_outputs_keep_warm_bytes_and_skip_another_base() {
        let _policy = neutral_policy();
        let root = tempfile::tempdir().unwrap();
        let donor = root.path().join("donor");
        init_cache_repo(&donor);
        fs::write(donor.join(".gitignore"), "node_modules/\ndist/\n.env\n").unwrap();
        fs::write(
            donor.join(".worktreeinclude"),
            "# tm: same-source\ndist\n# tm: any-source\n.env\n",
        )
        .unwrap();
        git(&donor, &["add", "."]);
        git(&donor, &["commit", "-qm", "initial source"]);
        fs::create_dir(donor.join("dist")).unwrap();
        fs::write(donor.join("dist/build.txt"), "built from original source\n").unwrap();
        fs::write(donor.join(".env"), "FIXTURE_MODE=local\n").unwrap();
        let target = root.path().join("target");
        add_worktree(&donor, &target, "source-target");
        let warm = hydrate(&donor, &target).unwrap();
        assert!(warm.cloned.contains(&"dist".to_string()), "{warm:?}");
        assert_eq!(
            fs::read(target.join("dist/build.txt")).unwrap(),
            b"built from original source\n"
        );
        fs::remove_dir_all(target.join("dist")).unwrap();
        fs::remove_file(target.join(".env")).unwrap();
        fs::write(donor.join("extra-source.ts"), "new source\n").unwrap();
        let extra = hydrate(&donor, &target).unwrap();
        assert!(
            !target.join("dist").exists(),
            "untracked source must invalidate copied builds: {extra:?}"
        );
        fs::remove_file(donor.join("extra-source.ts")).unwrap();
        fs::write(donor.join("tracked.txt"), "dirty donor source\n").unwrap();
        let dirty = hydrate(&donor, &target).unwrap();
        assert!(
            !target.join("dist").exists(),
            "dirty donor source must invalidate copied builds: {dirty:?}"
        );
        fs::write(donor.join("tracked.txt"), "ok\n").unwrap();
        fs::write(target.join("tracked.txt"), "different source\n").unwrap();
        git(&target, &["add", "tracked.txt"]);
        git(&target, &["commit", "-qm", "target changes source"]);
        assert_ne!(
            fs::read(donor.join("tracked.txt")).unwrap(),
            fs::read(target.join("tracked.txt")).unwrap()
        );
        fs::write(donor.join(".worktreeinclude"), "dist\n.env\n").unwrap();
        let changed = hydrate(&donor, &target).unwrap();
        assert!(
            !target.join("dist").exists(),
            "stale donor output was hydrated: {changed:?}"
        );
        assert!(changed.skipped.contains(&"dist".to_string()));
        assert_eq!(
            fs::read(target.join(".env")).unwrap(),
            b"FIXTURE_MODE=local\n"
        );
    }

    #[test]
    fn hydrate_guards_outputs_the_donor_marks_same_source_when_the_branch_predates_the_marking() {
        let _policy = neutral_policy();
        let root = tempfile::tempdir().unwrap();
        let donor = root.path().join("donor");
        init_cache_repo(&donor);
        fs::write(donor.join(".gitignore"), "dist/\n").unwrap();
        fs::write(donor.join(".worktreeinclude"), "dist\n").unwrap();
        git(&donor, &["add", "."]);
        git(
            &donor,
            &["commit", "-qm", "old branch without the directive"],
        );
        let target = root.path().join("target");
        add_worktree(&donor, &target, "old-target");
        fs::write(donor.join(".worktreeinclude"), "# tm: same-source\ndist\n").unwrap();
        fs::write(donor.join("tracked.txt"), "newer donor source\n").unwrap();
        fs::create_dir(donor.join("dist")).unwrap();
        fs::write(donor.join("dist/build.txt"), "built from newer source\n").unwrap();
        let report = hydrate(&donor, &target).unwrap();
        assert!(
            !target.join("dist").exists(),
            "output built from other source was hydrated: {report:?}"
        );
        assert!(report.skipped.contains(&"dist".to_string()));
    }

    #[test]
    fn hydrate_skips_a_path_only_the_donors_uncommitted_ignore_covers() {
        let _policy = neutral_policy();
        // a co-tenant's uncommitted .gitignore line on the donor made its untracked output look ignored and the new tree started dirty.
        let root = tempfile::tempdir().expect("root");
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join(".gitignore"), "dist-cache/\n").unwrap();
        fs::write(repo.join(".worktreeinclude"), "dist-*\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "init"]);
        let target = root.path().join("target");
        add_worktree(&repo, &target, "branch-target");
        fs::write(repo.join(".gitignore"), "dist-cache/\ndist-stray/\n").unwrap();
        for dir in ["dist-cache", "dist-stray"] {
            fs::create_dir(repo.join(dir)).unwrap();
            fs::write(repo.join(dir).join("out.mjs"), "x\n").unwrap();
        }

        let report = hydrate(&repo, &target).expect("hydrate");
        assert_eq!(report.cloned, vec!["dist-cache".to_string()]);
        assert!(!target.join("dist-stray").exists());
    }

    #[test]
    fn hydrate_repoints_donor_absolute_workspace_links() {
        let _policy = neutral_policy();
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("root");
        let donor = root.path().join("donor");
        init_repo(&donor);
        fs::create_dir_all(donor.join("packages/foo")).unwrap();
        fs::write(donor.join("packages/foo/index.js"), "ok\n").unwrap();
        fs::create_dir_all(donor.join("packages/donor-only")).unwrap();
        fs::write(donor.join("packages/donor-only/index.js"), "donor\n").unwrap();
        fs::write(donor.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(donor.join(".worktreeinclude"), "node_modules\n").unwrap();
        git(&donor, &["add", "."]);
        git(&donor, &["commit", "-qm", "init"]);

        let nm = donor.join("node_modules");
        fs::create_dir_all(nm.join("@scope")).unwrap();
        symlink("../packages/foo", nm.join("live-top")).unwrap();
        symlink("../../packages/foo", nm.join("@scope/live")).unwrap();
        symlink("../packages/gone", nm.join("dead-top")).unwrap();
        symlink("../../packages/gone", nm.join("@scope/dead")).unwrap();
        symlink(donor.join("packages/foo"), nm.join("@scope/abs")).unwrap();
        symlink(donor.join("packages/donor-only"), nm.join("donor-only")).unwrap();
        // an intentional link to a separate checkout must survive hydration.
        let unrelated = root.path().join("unrelated/package");
        fs::create_dir_all(&unrelated).unwrap();
        fs::write(unrelated.join("index.js"), "external\n").unwrap();
        symlink(&unrelated, nm.join("@scope/external")).unwrap();
        // scanning past a scope's direct children would remove this link.
        fs::create_dir(nm.join("@scope/real-package")).unwrap();
        symlink("missing", nm.join("@scope/real-package/nested-dead")).unwrap();

        let target = donor.join("target");
        add_worktree(&donor, &target, "branch-target");
        fs::remove_dir_all(target.join("packages/donor-only")).unwrap();

        let report = hydrate(&donor, &target).expect("hydrate");
        assert!(
            report.cloned.iter().any(|path| path == "node_modules"),
            "cloned={:?} skipped={:?} warnings={:?}",
            report.cloned,
            report.skipped,
            report.warnings
        );

        let target_nm = target.join("node_modules");
        for kept in ["live-top", "@scope/live"] {
            let link = target_nm.join(kept).join("index.js");
            assert_eq!(
                fs::read(&link).unwrap(),
                b"ok\n",
                "{kept} should still resolve to the worktree package"
            );
        }
        assert_eq!(
            fs::read(target_nm.join("@scope/external/index.js")).unwrap(),
            b"external\n",
            "an unrelated external package link must be kept"
        );
        assert!(
            fs::symlink_metadata(target_nm.join("@scope/external"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(target_nm.join("@scope/real-package/nested-dead")).is_ok(),
            "the scan must not descend into package directories"
        );
        for gone in ["dead-top", "@scope/dead", "donor-only"] {
            let link = target_nm.join(gone);
            assert!(
                fs::symlink_metadata(&link).is_err(),
                "{gone} should have been pruned from the hydrated tree"
            );
        }
        let repointed = target_nm.join("@scope/abs");
        assert_eq!(
            fs::read(repointed.join("index.js")).unwrap(),
            b"ok\n",
            "repointed link should resolve to the worktree package"
        );
        let raw = fs::read_link(&repointed).unwrap();
        assert!(
            raw.is_relative(),
            "repointed link should stay relative, got {}",
            raw.display()
        );
        assert_eq!(
            fs::canonicalize(&repointed).unwrap(),
            fs::canonicalize(target.join("packages/foo")).unwrap()
        );
        assert_eq!(
            report.repointed_links,
            ["node_modules/@scope/abs"],
            "warnings={:?}",
            report.warnings
        );
        assert_eq!(
            report.pruned_links,
            [
                "node_modules/@scope/dead",
                "node_modules/dead-top",
                "node_modules/donor-only",
            ],
            "warnings={:?}",
            report.warnings
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("node_modules/@scope/abs")
                    && warning.contains("repointed")),
            "donor-absolute repoint should be reported: {:?}",
            report.warnings
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("node_modules/dead-top")
                    && warning.contains("dead link")),
            "dead drop should be reported: {:?}",
            report.warnings
        );
    }

    fn write_pkg(dir: &Path, name: &str, version: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("package.json"),
            format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}\n"),
        )
        .unwrap();
        fs::write(dir.join("index.js"), "ok\n").unwrap();
    }

    fn write_manifest(dir: &Path, package_json: &str, index_js: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("package.json"), package_json).unwrap();
        fs::write(dir.join("index.js"), index_js).unwrap();
    }

    /// loads a hydrated package through real node resolution, proving which physical peer instance the copy resolves rather than asserting layout.
    fn node_require(pkg: &Path) -> String {
        // node is usually a mise shim reading HOME: hold the environment lock so a concurrent test's temporary HOME cannot send it to install node.
        let _env = crate::test_env::EnvGuard::new();
        let output = std::process::Command::new("node")
            .args(["-e", "console.log(require(process.env.PKG_PATH))"])
            .env("PKG_PATH", pkg)
            .output()
            .expect("node must be available to prove resolution");
        assert!(
            output.status.success(),
            "node require({}) failed: {}",
            pkg.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        String::from_utf8(output.stdout)
            .expect("node output")
            .trim()
            .to_string()
    }

    #[test]
    fn hydrate_preserves_nested_copy_with_distinct_peer_context() {
        let _policy = neutral_policy();
        // byte-identical nested and root copies of context-plugin@1.0.0, but the holder-local copy resolves its peer range (^1 || ^2) to another instance than the root's root-peer-1: equal peer versions still carry distinct instance context.
        for (root_version, peer_version, peer_range) in [
            ("1.0.0", Some("1.0.0"), "^1 || ^2"),
            ("1.0.0", Some("2.0.0"), "^1 || ^2"),
            ("2.0.0", Some("1.0.0"), ">1.0.0-beta"),
            ("1.0.0", None, "*"),
        ] {
            let root = tempfile::tempdir().expect("root");
            let donor = root.path().join("donor");
            init_repo(&donor);
            fs::write(donor.join(".gitignore"), "node_modules/\n").unwrap();
            fs::write(donor.join(".worktreeinclude"), "node_modules\n").unwrap();
            git(&donor, &["add", "."]);
            git(&donor, &["commit", "-qm", "init"]);

            let plugin_json = serde_json::json!({
                "name": "context-plugin", "version": "1.0.0",
                "peerDependencies": {"context-peer": peer_range}
            })
            .to_string();
            let plugin_js = "module.exports = require('context-peer');\n";
            write_manifest(
                &donor.join("node_modules/context-plugin"),
                &plugin_json,
                plugin_js,
            );
            write_manifest(
                &donor.join("node_modules/context-peer"),
                &serde_json::json!({"name":"context-peer", "version":root_version}).to_string(),
                "module.exports = 'root-peer-1';\n",
            );
            write_pkg(&donor.join("node_modules/holder"), "holder", "1.0.0");
            write_manifest(
                &donor.join("node_modules/holder/node_modules/context-plugin"),
                &plugin_json,
                plugin_js,
            );
            let mut peer_manifest = serde_json::json!({"name":"context-peer"});
            if let Some(version) = peer_version {
                peer_manifest["version"] = version.into();
            }
            write_manifest(
                &donor.join("node_modules/holder/node_modules/context-peer"),
                &peer_manifest.to_string(),
                "module.exports = 'holder-peer-local';\n",
            );

            assert_eq!(
                node_require(&donor.join("node_modules/context-plugin")),
                "root-peer-1"
            );
            assert_eq!(
                node_require(&donor.join("node_modules/holder/node_modules/context-plugin")),
                "holder-peer-local"
            );

            let target = root.path().join("target");
            add_worktree(&donor, &target, "branch-target");
            let report = hydrate(&donor, &target).expect("hydrate");

            let nested = "node_modules/holder/node_modules/context-plugin";
            assert!(
                target.join(nested).join("package.json").exists(),
                "the nested copy carrying the holder peer context must survive hydration"
            );
            assert!(
                !report.pruned_duplicates.iter().any(|path| path == nested),
                "pruned_duplicates={:?}",
                report.pruned_duplicates
            );
            assert_eq!(
                node_require(&target.join("node_modules/context-plugin")),
                "root-peer-1"
            );
            assert_eq!(node_require(&target.join(nested)), "holder-peer-local");
        }
    }

    #[test]
    fn hydrate_preserves_patched_nested_copy() {
        let _policy = neutral_policy();
        // same name and version but different bytes (a local patch): pruning it would unpatch the holder.
        let root = tempfile::tempdir().expect("root");
        let donor = root.path().join("donor");
        init_repo(&donor);
        fs::write(donor.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(donor.join(".worktreeinclude"), "node_modules\n").unwrap();
        git(&donor, &["add", "."]);
        git(&donor, &["commit", "-qm", "init"]);

        let package_json = "{\"name\":\"dup\",\"version\":\"1.0.0\"}\n";
        write_manifest(&donor.join("node_modules/dup"), package_json, "root\n");
        write_pkg(&donor.join("node_modules/holder"), "holder", "1.0.0");
        write_manifest(
            &donor.join("node_modules/holder/node_modules/dup"),
            package_json,
            "patched\n",
        );

        let target = root.path().join("target");
        add_worktree(&donor, &target, "branch-target");
        let report = hydrate(&donor, &target).expect("hydrate");

        let nested = "node_modules/holder/node_modules/dup";
        assert_eq!(
            fs::read(target.join(nested).join("index.js")).unwrap(),
            b"patched\n",
            "the patched nested copy must survive hydration"
        );
        assert!(
            !report.pruned_duplicates.iter().any(|path| path == nested),
            "pruned_duplicates={:?}",
            report.pruned_duplicates
        );
    }

    #[test]
    fn hydration_never_edits_donor_or_unowned_dependency_trees() {
        {
            let _policy = neutral_policy();
            // a directory with its own lockfile installs alone and is copied out whole, so the root's same-version copy cannot stand in.
            let root = tempfile::tempdir().expect("root");
            let donor = root.path().join("donor");
            init_repo(&donor);
            fs::write(donor.join(".gitignore"), "node_modules/\n").unwrap();
            fs::write(donor.join(".worktreeinclude"), "node_modules\n").unwrap();
            fs::create_dir(donor.join("host")).unwrap();
            fs::write(donor.join("host/package-lock.json"), "{}\n").unwrap();
            git(&donor, &["add", "."]);
            git(&donor, &["commit", "-qm", "init"]);

            write_pkg(&donor.join("node_modules/dup"), "dup", "1.0.0");
            write_pkg(&donor.join("host/node_modules/dup"), "dup", "1.0.0");

            let target = root.path().join("target");
            add_worktree(&donor, &target, "branch-target");
            let report = hydrate(&donor, &target).expect("hydrate");

            assert!(
                target.join("host/node_modules/dup/package.json").is_file(),
                "pruned_duplicates={:?}",
                report.pruned_duplicates
            );
        }

        {
            use std::os::unix::fs::symlink;

            let root = tempfile::tempdir().unwrap();
            let donor = root.path().join("donor");
            let worktree = root.path().join("worktree");
            fs::create_dir_all(donor.join("packages/pkga")).unwrap();
            fs::create_dir_all(donor.join("node_modules")).unwrap();
            symlink("../packages/pkga", donor.join("node_modules/pkga")).unwrap();
            fs::create_dir_all(worktree.join("packages/pkga")).unwrap();
            fs::create_dir_all(worktree.join("tools")).unwrap();
            symlink(
                donor.join("node_modules"),
                worktree.join("tools/node_modules"),
            )
            .unwrap();

            let mut report = HydrateReport::default();
            prune_stale_workspace_links(
                &donor,
                &HydrationTree {
                    worktree: &worktree,
                    entry: &worktree.join("tools/node_modules"),
                    relative: "tools/node_modules",
                },
                &mut report,
            );
            assert_eq!(
                fs::read_link(donor.join("node_modules/pkga")).unwrap(),
                Path::new("../packages/pkga"),
                "the donor's workspace link must stay the donor's"
            );
            assert!(report.repointed_links.is_empty() && report.pruned_links.is_empty());
        }
    }

    #[test]
    fn hydrate_never_prunes_a_root_package_through_a_node_modules_link() {
        let _policy = neutral_policy();
        let root = tempfile::tempdir().expect("root");
        let donor = root.path().join("donor");
        init_repo(&donor);
        fs::write(donor.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(donor.join(".worktreeinclude"), "node_modules\n").unwrap();
        git(&donor, &["add", "."]);
        git(&donor, &["commit", "-qm", "init"]);
        write_pkg(&donor.join("node_modules/pngjs"), "pngjs", "7.0.0");
        std::os::unix::fs::symlink(".", donor.join("node_modules/node_modules")).unwrap();

        let target = root.path().join("target");
        add_worktree(&donor, &target, "branch-target");
        let report = hydrate(&donor, &target).expect("hydrate");

        assert!(
            target.join("node_modules/pngjs/package.json").is_file(),
            "the root package must survive: {report:?}"
        );
        assert!(report.pruned_duplicates.is_empty(), "{report:?}");
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-C"])
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[cfg(target_os = "macos")]
    fn first_extent(path: &Path) -> i64 {
        use std::os::fd::AsRawFd;
        let file = File::open(path).unwrap();
        let mut extent = libc::log2phys {
            l2p_flags: 0,
            l2p_contigbytes: 1 << 20,
            l2p_devoffset: 0,
        };
        let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &mut extent) };
        assert_eq!(rc, 0, "F_LOG2PHYS_EXT {}", path.display());
        extent.l2p_devoffset
    }

    /// a large tracked file identical in the donor shares its blocks; one the donor edited uncommitted keeps git's bytes; small files are left alone; the tree stays clean.
    #[cfg(target_os = "macos")]
    #[test]
    fn large_tracked_files_share_the_donors_blocks_only_when_identical() {
        let _policy = neutral_policy();
        let root = tempfile::tempdir().unwrap();
        let donor = root.path().join("donor");
        let target = root.path().join("target");
        init_repo(&donor);
        let large: Vec<u8> = (0..SHARED_TRACKED_MIN_BYTES as usize * 2)
            .map(|index| (index * 31 % 251) as u8)
            .collect();
        fs::write(donor.join("same.bin"), &large).unwrap();
        fs::write(donor.join("edited.bin"), &large).unwrap();
        fs::write(donor.join("small.txt"), "small\n").unwrap();
        git(&donor, &["add", "."]);
        git(&donor, &["commit", "-qm", "seed"]);
        git(
            &donor,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &target.to_string_lossy(),
            ],
        );
        let mut edited = large.clone();
        edited[100] ^= 1;
        fs::write(donor.join("edited.bin"), &edited).unwrap();
        let mode = fs::metadata(target.join("same.bin")).unwrap().permissions();
        let mtime = fs::metadata(target.join("same.bin"))
            .unwrap()
            .modified()
            .unwrap();

        let report = hydrate(&donor, &target).unwrap();
        assert_eq!(report.shared_tracked, vec!["same.bin".to_string()]);
        assert_eq!(report.shared_tracked_bytes, large.len() as u64);
        assert_eq!(
            first_extent(&target.join("same.bin")),
            first_extent(&donor.join("same.bin"))
        );
        assert_ne!(
            first_extent(&target.join("edited.bin")),
            first_extent(&donor.join("edited.bin"))
        );
        assert_eq!(fs::read(target.join("edited.bin")).unwrap(), large);
        assert_eq!(fs::read(target.join("same.bin")).unwrap(), large);
        let meta = fs::metadata(target.join("same.bin")).unwrap();
        assert_eq!(meta.permissions(), mode);
        assert_eq!(meta.modified().unwrap(), mtime);
        let status = Command::new("git")
            .arg("-C")
            .arg(&target)
            .args(["status", "--porcelain", "--ignored"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
    }

    fn init_cache_repo(donor: &Path) {
        init_repo(donor);
        fs::write(donor.join("bun.lock"), "lock-v1\n").unwrap();
        fs::write(donor.join("tracked.txt"), "ok\n").unwrap();
    }

    fn add_worktree(donor: &Path, path: &Path, branch: &str) {
        git(
            donor,
            &["worktree", "add", path.to_str().unwrap(), "-b", branch],
        );
    }

    struct PrePublishRaceGuard;

    impl PrePublishRaceGuard {
        fn enter() -> Self {
            PRE_PUBLISH_RACE.with(|armed| armed.set(true));
            Self
        }
    }

    impl Drop for PrePublishRaceGuard {
        fn drop(&mut self) {
            PRE_PUBLISH_RACE.with(|armed| armed.set(false));
        }
    }

    fn staging_leftovers(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|item| {
                item.file_name()
                    .to_string_lossy()
                    .starts_with(".tm-hydrate-")
            })
            .count()
    }

    #[test]
    fn ignored_discovery_ignores_ambient_git_routing() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let repo = tempfile::tempdir().unwrap();
        init_committed_repo(repo.path(), "node_modules/\n", "node_modules/\n");
        fs::create_dir_all(repo.path().join("node_modules")).unwrap();
        fs::write(repo.path().join("node_modules").join("x.js"), "x\n").unwrap();
        let bare = tempfile::tempdir().unwrap();
        git(bare.path(), &["init", "-q", "--bare"]);
        let missing = repo.path().join("no-such-worktree");
        // poison after the fixtures exist: a stale GIT_DIR/GIT_WORK_TREE must not move an explicit -C read onto a bare repo.
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("GIT_DIR", bare.path())
            .set_var("GIT_WORK_TREE", &missing);
        let patterns = parse_include("node_modules/\n");
        let found = list_ignored_directories(repo.path(), &patterns, true).unwrap();
        assert_eq!(found, vec!["node_modules".to_string()]);
        let kept = ignored_in(repo.path(), vec!["node_modules".to_string()]).unwrap();
        assert_eq!(kept, vec!["node_modules".to_string()]);
    }

    #[test]
    fn sized_tree_listing_fetches_missing_tree_in_treeless_clone() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote");
        let clone = dir.path().join("clone");
        fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "-b", "main"]);
        git(&remote, &["config", "user.name", "Test"]);
        git(&remote, &["config", "user.email", "test@example.com"]);
        git(&remote, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &remote,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        fs::write(remote.join("a.txt"), "hello\n").unwrap();
        git(&remote, &["add", "a.txt"]);
        git(&remote, &["commit", "-q", "-m", "init"]);

        let remote_url = format!("file://{}", remote.display());
        let status = std::process::Command::new("git")
            .args(["clone", "-q", "--filter=tree:0", &remote_url])
            .arg(&clone)
            .status()
            .unwrap();
        assert!(status.success());

        fs::create_dir_all(remote.join("sub")).unwrap();
        fs::write(remote.join("sub/b.txt"), "world!\n").unwrap();
        git(&remote, &["add", "sub/b.txt"]);
        git(&remote, &["commit", "-q", "-m", "second"]);
        let sha = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&remote)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        // fetch only the commit (tree:0 clone config) into a temp ref and drop it, as fetch_branch_base_or_reason: the commit is local, its tree absent.
        git(
            &clone,
            &[
                "fetch",
                "-q",
                "--no-write-fetch-head",
                "--refmap=",
                "origin",
                "refs/heads/main:refs/tmp/base",
            ],
        );
        git(&clone, &["update-ref", "-d", "refs/tmp/base"]);

        let listing = sized_tree_listing(
            &clone,
            &["ls-tree", "-r", "-t", "-l", "-z", &sha],
            Duration::from_secs(10),
        )
        .expect("sized_tree_listing should fetch the missing tree");
        let text = String::from_utf8_lossy(&listing);
        assert!(
            text.contains("sub/b.txt"),
            "listing missing sub/b.txt: {text}"
        );
    }

    #[test]
    fn estimate_creation_bytes_caches_and_tracks_incremental_tree_deltas() {
        crate::test_env::with_temp_team_machine_home(|home| {
            let repo = home.join("repo");
            let target = home.join("wt-target");
            fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let status = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?} failed");
            };
            git(&["init", "-q", "-b", "main"]);
            git(&["config", "user.email", "test@example.com"]);
            git(&["config", "user.name", "Test"]);
            fs::write(repo.join("keep.txt"), vec![b'a'; 100]).unwrap();
            fs::write(repo.join("drop.txt"), vec![b'b'; 9000]).unwrap();
            fs::write(repo.join("grow.txt"), vec![b'c'; 100]).unwrap();
            git(&["add", "."]);
            git(&["commit", "-q", "-m", "v1"]);

            let block = fs::metadata(home).unwrap().blksize().max(1);
            let v1_cold = estimate_creation_bytes(&repo, &repo, &target, "HEAD", true).unwrap();
            let cache_path = tree_estimate_cache_path(&repo, Duration::from_secs(10)).unwrap();
            assert!(cache_path.is_file(), "cold call should populate tree cache");

            // exact tree hit returns the cached value identically.
            let v1_hit = estimate_creation_bytes(&repo, &repo, &target, "HEAD", true).unwrap();
            assert_eq!(v1_hit, v1_cold);

            // v2 adds a directory + file + .worktreeinclude, modifies grow.txt, deletes drop.txt.
            fs::create_dir_all(repo.join("nested")).unwrap();
            fs::write(repo.join("nested/new.txt"), vec![b'd'; 5000]).unwrap();
            fs::write(repo.join("grow.txt"), vec![b'c'; 12000]).unwrap();
            fs::write(repo.join(".worktreeinclude"), "local.env\n").unwrap();
            fs::remove_file(repo.join("drop.txt")).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", "v2"]);

            let v2_delta = estimate_creation_bytes(&repo, &repo, &target, "HEAD", true).unwrap();
            let cached_after: CachedTreeEstimate =
                serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
            assert!(
                cached_after.has_include,
                "delta path must detect newly added .worktreeinclude"
            );

            // compare against a fresh cold scan after clearing the cache.
            fs::remove_file(&cache_path).unwrap();
            let v2_cold = estimate_creation_bytes(&repo, &repo, &target, "HEAD", true).unwrap();
            assert!(
                v2_delta.abs_diff(v2_cold) <= block,
                "incremental delta {v2_delta} differed from cold {v2_cold} by more than 1 block ({block})"
            );
        });
    }
}
