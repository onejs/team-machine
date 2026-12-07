//! Recovery for task-ref `.lock` files a crashed git writer left behind.
//!
//! Git lock files carry no writer identity. A prepared transaction can close
//! its descriptor, and a writer can run under another process name, so these
//! checks cannot prove abandonment. The one proof is the clock: no process
//! survives a reboot, so a lock written before the OS booted has no holder.
//! Such a lock is renamed aside first, so a replacement lock is never
//! removed. Every other lock is preserved, except one no live writer can
//! hold: tm records each ref-locking git writer (pid, start, refs) under the
//! git dir, and holding the local-refs lock excludes every live tm writer, so
//! a lock whose recorded writers are all gone, written after one of them
//! started or more than [`STALE_AFTER`] ago, with no git process that
//! predates it left in the repository, is abandoned.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// far beyond the milliseconds git holds a ref lock; slow disks and stalled
/// volumes still finish well inside this.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(15 * 60);

/// the lock path git names in `Unable to create '<path>.lock': File exists`.
pub(crate) fn lock_path_in_error(git_dir: &Path, message: &str) -> Option<PathBuf> {
    lock_paths_in_error(git_dir, message).into_iter().next()
}

/// every task lock path git names in a multi-ref failure. a fetch that
/// updates many tracking refs can strand one lock per ref when it is killed.
pub(crate) fn lock_paths_in_error(git_dir: &Path, message: &str) -> Vec<PathBuf> {
    let under = git_dir.join("refs/team-machine");
    let mut paths = Vec::new();
    for rest in message.split("Unable to create '").skip(1) {
        let Some(text) = rest.split_once("': File exists").map(|part| part.0) else {
            continue;
        };
        let path = PathBuf::from(text);
        if path.extension().is_some_and(|ext| ext == "lock")
            && path.starts_with(&under)
            && !paths.contains(&path)
        {
            paths.push(path);
        }
    }
    paths
}

/// why a lock may not be removed.
pub(crate) fn live_holder(git_dir: &Path, lock: &Path) -> Option<String> {
    let age = match std::fs::metadata(lock).and_then(|m| m.modified()) {
        Ok(modified) => SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default(),
        // gone already: nothing to remove, and nothing holds it.
        Err(_) => return Some("lock no longer exists".into()),
    };
    if age < STALE_AFTER {
        return Some(format!(
            "lock is {}s old, under the {}s recovery bound",
            age.as_secs(),
            STALE_AFTER.as_secs()
        ));
    }
    unowned(git_dir, lock, age)
}

/// report known holders. no holder found is not proof by itself: removal
/// happens only under the local-refs lock, in [`remove_if_writer_dead`].
fn unowned(git_dir: &Path, lock: &Path, lock_age: Duration) -> Option<String> {
    unowned_by_others(git_dir, lock, lock_age)
        .or_else(|| Some("no holder found; recovered under the local-refs lock".into()))
}

/// the veto from any process that has the lock open or any older git working
/// in the repository, or `None` when neither exists.
fn unowned_by_others(git_dir: &Path, lock: &Path, lock_age: Duration) -> Option<String> {
    #[cfg(test)]
    if tests::NO_EXTERNAL_HOLDERS.get() {
        return None;
    }
    if crate::windows::quiet_active() {
        return Some("lock recovery deferred for quiet window".into());
    }
    match lsof(|cmd| cmd.arg("-t").arg("--").arg(lock)) {
        Ok(holders) if holders.trim().is_empty() => {}
        Ok(holders) => {
            return Some(format!(
                "pid {} has the lock open",
                holders.trim().replace('\n', ",")
            ));
        }
        Err(error) => return Some(error),
    }
    repo_process_older_than(git_dir, lock_age)
}

/// how long ps or lsof may run before the holders count as unknown. lsof
/// walks every process on the host and can stall behind a wedged mount or a
/// loaded runner; an unbounded wait hung the whole test binary in CI.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// run a probe under [`PROBE_DEADLINE`], killing its process group on expiry.
fn bounded_output(command: &mut Command, what: &str) -> Result<std::process::Output, String> {
    use std::process::Stdio;
    let (child, deadline) = crate::session_resources::spawn_with_kill_deadline(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        PROBE_DEADLINE,
    )
    .map_err(|error| format!("cannot run {what} to check holders: {error}"))?;
    let output = child.wait_with_output();
    if deadline.disarm() {
        return Err(format!(
            "{what} took over {}s so holders are unknown",
            PROBE_DEADLINE.as_secs()
        ));
    }
    output.map_err(|error| format!("cannot run {what} to check holders: {error}"))
}

/// stdout of an lsof run; empty only for the documented no-match (exit 1,
/// nothing on either stream). a success that prints nothing, and any other
/// failure, leave the answer unknown and are errors.
fn lsof(args: impl FnOnce(&mut Command) -> &mut Command) -> Result<String, String> {
    // -w drops lsof's advisory warnings (an unstattable mount, a process
    // that vanished mid-scan): they land on stderr with the same exit 1 as
    // a clean no-match, so without it a loaded host reads them as failure.
    let mut command = Command::new("lsof");
    command.arg("-w");
    let out = bounded_output(args(&mut command), "lsof")?;
    let no_match = out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty();
    let empty_success = out.status.success() && out.stdout.is_empty();
    if !empty_success && (out.status.success() || no_match) {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "lsof failed ({}) so holders are unknown: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// a git process that began before the lock was written and works in this
/// repository could have created it; a younger one could not have.
fn repo_process_older_than(git_dir: &Path, lock_age: Duration) -> Option<String> {
    let me = std::process::id().to_string();
    #[cfg(test)]
    if let Some(table) = tests::PROCESS_TABLE.with(|table| table.borrow().clone()) {
        return scan_processes(table.as_bytes(), git_dir, lock_age, &me);
    }
    let ps = bounded_output(
        Command::new("ps").args(["-axo", "pid=,etime=,comm=,args="]),
        "ps",
    );
    let ps = match ps {
        Ok(ps) if ps.status.success() => ps,
        Ok(ps) => return Some(format!("ps failed ({}) so holders are unknown", ps.status)),
        Err(error) => return Some(error),
    };
    scan_processes(&ps.stdout, git_dir, lock_age, &me)
}

/// settle a `ps` table against the repository: the veto, or `None`.
fn scan_processes(ps: &[u8], git_dir: &Path, lock_age: Duration, me: &str) -> Option<String> {
    let repo = git_dir.parent().unwrap_or(git_dir);
    let git_dir_text = git_dir.to_string_lossy();
    let repo_text = repo.to_string_lossy();
    let candidates = match old_git_writers(ps, &git_dir_text, &repo_text, lock_age, me) {
        Ok(candidates) => candidates,
        Err(reason) => return Some(reason),
    };
    if candidates.is_empty() {
        return None;
    }
    let pids = candidates
        .iter()
        .map(|(pid, _)| pid.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let cwds = match lsof(|cmd| cmd.args(["-a", "-d", "cwd", "-Fpn", "-p", &pids])) {
        Ok(cwds) => cwds,
        Err(error) => return Some(error),
    };
    resolve_cwds(&cwds, &candidates, repo, git_dir)
}

/// where a process cwd sits relative to the repository's git dir.
#[derive(Debug, PartialEq, Eq)]
enum Checkout {
    /// a checkout sharing the git dir: the repository itself, a linked
    /// worktree or a separate-git-dir checkout.
    Shared,
    /// a different repository, confirmed from its own git dir.
    Other,
    /// the cwd cannot be mapped to a git dir (no `.git`, a renamed or
    /// unreadable link): it may still be this repository's writer.
    Unknown,
}

/// classify `cwd` against `git_dir`. a linked worktree or separate-git-dir
/// checkout lives outside `git_dir.parent()` yet writes the same refs. walks
/// up to the nearest `.git`; a file there names the checkout's git dir,
/// whose `commondir` (linked worktrees) leads to the shared one. only a
/// readable, resolvable different git dir clears as `Other`: a running
/// writer keeps working after its checkout's metadata moved or broke.
fn checkout_of(cwd: &Path, git_dir: &Path) -> Checkout {
    let Ok(shared) = git_dir.canonicalize() else {
        return Checkout::Unknown;
    };
    // git registers every linked worktree in the shared git dir, so a
    // checkout that lost its own `.git` is still known here. without this a
    // lost link nested inside an unrelated repository would resolve to that
    // outer repository and read as confirmed unrelated.
    let registered = std::fs::read_dir(shared.join("worktrees")).is_ok_and(|entries| {
        entries.into_iter().any(|entry| {
            let Ok(entry) = entry else {
                return true;
            };
            match std::fs::read_to_string(entry.path().join("gitdir")) {
                // the file names the worktree's `.git`; its parent is the
                // root. an unreadable registration may be the holder's.
                Ok(text) => Path::new(text.trim())
                    .parent()
                    .is_some_and(|root| cwd.starts_with(root)),
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            }
        })
    });
    if registered {
        return Checkout::Shared;
    }
    let Some(dot_git) = cwd
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|p| p.exists())
    else {
        return Checkout::Unknown;
    };
    let dot_git_root = dot_git.parent().unwrap_or(&dot_git).to_path_buf();
    let dir = if dot_git.is_dir() {
        dot_git
    } else {
        let Ok(text) = std::fs::read_to_string(&dot_git) else {
            return Checkout::Unknown;
        };
        let Some(target) = text.trim().strip_prefix("gitdir:").map(str::trim) else {
            return Checkout::Unknown;
        };
        dot_git.parent().unwrap_or(&dot_git).join(target)
    };
    let common = match std::fs::read_to_string(dir.join("commondir")) {
        Ok(text) => dir.join(text.trim()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => dir,
        Err(_) => return Checkout::Unknown,
    };
    match common.canonicalize() {
        Ok(common) if common == shared => Checkout::Shared,
        // a linked worktree's own git dir has no `objects` or `refs`, so a
        // missing `commondir` there is lost metadata, not a standalone
        // repository: only a dir shaped like a real repository confirms
        // another one.
        Ok(common)
            if common.join("objects").is_dir()
                && common.join("refs").is_dir()
                && cwd == dot_git_root =>
        {
            Checkout::Other
        }
        Ok(_) | Err(_) => Checkout::Unknown,
    }
}

/// settle every candidate pid against the cwd listing. a candidate
/// resolves with a cwd record, or by proving dead: the listing can omit a
/// live process entirely (exit 1, empty) while it still holds the lock, so
/// an omitted live or unverifiable pid vetoes and only proven ESRCH may
/// drop. returns the veto, or `None` when no candidate runs in the repo.
fn resolve_cwds(
    cwds: &str,
    candidates: &[(String, String)],
    repo: &Path,
    git_dir: &Path,
) -> Option<String> {
    // -Fpn output is `p<pid>` lines each followed by the file's fields and
    // an `n<cwd>` line; the cwd query emits one file per process, whose
    // descriptor field reads `fcwd`. an incomplete or odd record leaves the
    // cwds unknown.
    let unreadable = |line: &str| {
        Some(format!(
            "lsof cwd output unreadable ({line:?}) so holders are unknown"
        ))
    };
    let mut pending: std::collections::HashSet<&str> =
        candidates.iter().map(|(pid, _)| pid.as_str()).collect();
    let mut pid: Option<&str> = None;
    let mut seen_cwd = true;
    let is_pid = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    for line in cwds.lines() {
        let Some((kind, value)) = line.split_at_checked(1) else {
            return unreadable(line);
        };
        if kind == "p" && is_pid(value) {
            pid = Some(value);
            seen_cwd = false;
        } else if kind == "f" && pid.is_some() && !seen_cwd {
            // descriptor metadata between the pid and its cwd carries no
            // path; only the `n` line that follows it names one.
        } else if kind == "n" && pid.is_some() && !seen_cwd && value.starts_with('/') {
            seen_cwd = true;
            let current = pid.unwrap_or_default();
            let name = candidates
                .iter()
                .find(|(candidate, _)| candidate == current)
                .map_or("process", |(_, name)| name.as_str());
            let cwd = Path::new(value);
            // only a confirmed other repository clears the pid.
            if cwd.starts_with(repo) {
                return Some(format!("pid {current} ({name}) runs in the repository"));
            }
            match checkout_of(cwd, git_dir) {
                Checkout::Shared => {
                    return Some(format!("pid {current} ({name}) runs in the repository"));
                }
                Checkout::Unknown => {
                    return Some(format!(
                        "pid {current} ({name}) runs in {value}, which maps to no git dir so holders are unknown"
                    ));
                }
                Checkout::Other => {
                    pending.remove(current);
                }
            }
        } else {
            return unreadable(line);
        }
    }
    // every candidate must resolve: a cwd record reviewed it above, so
    // anything left pending was omitted by the listing. only proven ESRCH
    // may drop; pid reuse in the gap is a documented micro-race, far
    // narrower than vetoing on every vanished short-lived git.
    for pid in pending {
        let dead = pid
            .parse::<u32>()
            .ok()
            .is_some_and(|pid| !crate::governor::pid_alive(pid));
        if !dead {
            return Some(format!(
                "pid {pid} has no cwd record so holders are unknown"
            ));
        }
    }
    None
}

/// scan `ps -axo pid=,etime=,comm=,args=` output for git writers old
/// enough to have created the lock. only git can hold a ref lock: tm
/// never opens `.lock` files itself (every ref write spawns git, and the
/// lsof check already catches any process with the file open whatever its
/// name), so a tm process merely naming the repository — a sync worker's
/// `--git-dir` flag, a supervisor's working directory — must not veto
/// recovery. matches both `--git-dir=<git dir>` and `-C <repo root>`
/// spellings: the fail-closed direction keeps a lock on a near miss.
/// returns the old git processes scoped for the cwd check, or a veto
/// naming an old git that could own the lock.
fn old_git_writers(
    ps: &[u8],
    git_dir_text: &str,
    repo_text: &str,
    lock_age: Duration,
    me: &str,
) -> Result<Vec<(String, String)>, String> {
    // `ps` etime resolves whole seconds while lock mtimes are sub-second:
    // comparing raw ages lets a holder younger than one second read as
    // younger than its own lock. truncate the lock age down so same-second
    // ambiguity vetoes instead of clearing.
    let lock_age = Duration::from_secs(lock_age.as_secs());
    let mut candidates = Vec::new();
    for line in String::from_utf8_lossy(ps).lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(etime), Some(_comm), Some(argv0)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // name the process from its argv[0], not `comm`: macOS truncates
        // comm to 16 chars, so the Xcode shim git runs as every day reads
        // as `/Applications/Xc` and a comm match misses the real writer.
        let name = Path::new(argv0).file_name().and_then(|n| n.to_str());
        if pid == me || name != Some("git") || never_locks_refs(fields) {
            continue;
        }
        match parse_etime(etime) {
            Some(elapsed) if elapsed < lock_age => continue,
            Some(_) => {}
            None => {
                return Err(format!("pid {pid} (git) has unreadable age {etime:?}"));
            }
        }
        if line.contains(git_dir_text) || (repo_text.len() > 1 && line.contains(repo_text)) {
            return Err(format!("pid {pid} (git) names the repository"));
        }
        candidates.push((pid.to_string(), "git".to_string()));
    }
    Ok(candidates)
}

/// a git that only reads or packs objects never holds a ref lock, so a stuck
/// one (a days-old repack) must not veto recovery forever. anything else,
/// pack-refs, gc and maintenance included, still vetoes.
fn never_locks_refs<'a>(mut args: impl Iterator<Item = &'a str>) -> bool {
    let subcommand = loop {
        match args.next() {
            Some("-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace") => {
                args.next();
            }
            Some(option) if option.starts_with('-') => {}
            other => break other,
        }
    };
    matches!(
        subcommand,
        Some(
            "cat-file"
                | "repack"
                | "pack-objects"
                | "index-pack"
                | "upload-pack"
                | "rev-list"
                | "log"
                | "show"
                | "diff"
                | "status"
                | "ls-files"
                | "ls-tree"
                | "grep"
                | "blame"
                | "fsck"
                | "rev-parse"
                | "merge-base"
                | "for-each-ref"
        )
    )
}

/// `[[dd-]hh:]mm:ss` from `ps -o etime`.
fn parse_etime(text: &str) -> Option<Duration> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0u64;
    for part in clock.split(':') {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + seconds))
}

/// remove the lock named in a failed ref write when it is provably
/// abandoned. returns whether a lock was removed, logging what and why.
pub(crate) fn recover(git_dir: &Path, error_text: &str) -> bool {
    let Some(lock) = lock_path_in_error(git_dir, error_text) else {
        return false;
    };
    remove_if_abandoned(git_dir, &lock)
}

/// remove a lock written before the OS booted. the lock is renamed aside and
/// unlinked only when the moved file is the one inspected; a lock a live git
/// created in between is linked back in place.
pub(crate) fn remove_if_abandoned(_git_dir: &Path, lock: &Path) -> bool {
    let Some(boot_ms) = boot_time_ms() else {
        tracing::warn!("task ref lock {} kept: boot time unknown", lock.display());
        return false;
    };
    let Ok(inspected) = std::fs::metadata(lock) else {
        return false;
    };
    let written_ms = inspected
        .modified()
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|age| age.as_millis() as u64);
    if written_ms.is_none_or(|written| written >= boot_ms) {
        tracing::warn!(
            "task ref lock {} kept: written since boot, ownership is unknown",
            lock.display()
        );
        return false;
    }
    remove_aside(lock, &inspected, "written before boot")
}

/// rename the inspected lock aside and unlink it only when the moved file is
/// the one inspected; a lock a live git created in between is linked back.
fn remove_aside(lock: &Path, inspected: &std::fs::Metadata, why: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let parked = lock.with_extension(format!("lock.abandoned-{}", std::process::id()));
    if std::fs::rename(lock, &parked).is_err() {
        return false;
    }
    let same = std::fs::metadata(&parked)
        .is_ok_and(|moved| (moved.dev(), moved.ino()) == (inspected.dev(), inspected.ino()));
    if !same {
        let _ = std::fs::hard_link(&parked, lock);
        let _ = std::fs::remove_file(&parked);
        tracing::warn!(
            "task ref lock {} changed during inspection; kept",
            lock.display()
        );
        return false;
    }
    let _ = std::fs::remove_file(&parked);
    tracing::warn!("removed task ref lock {} {why}", lock.display());
    true
}

fn boot_time_ms() -> Option<u64> {
    #[cfg(test)]
    return tests::BOOT_MS.with(|boot| *boot.borrow());
    #[cfg(not(test))]
    crate::startup_recovery::os_boot_time_ms()
}

/// remove every lock named in a multi-ref failure that is provably
/// abandoned. returns how many were removed, logging what and why.
/// a fetch that updates many tracking refs strands one lock per ref
/// when it is killed; each passes the same age plus unowned proof.
pub(crate) fn recover_all(git_dir: &Path, error_text: &str) -> usize {
    lock_paths_in_error(git_dir, error_text)
        .iter()
        .filter(|lock| remove_if_abandoned(git_dir, lock))
        .count()
}

/// text for a failed write that names the lock and who holds it.
pub(crate) fn holder_report(git_dir: &Path, error_text: &str) -> Option<String> {
    let lock = lock_path_in_error(git_dir, error_text)?;
    let state = live_holder(git_dir, &lock).unwrap_or_else(|| "no live holder found".into());
    Some(format!("ref lock {}: {state}", lock.display()))
}

/// refnames in an `update-ref --stdin` script that take a ref lock on
/// prepare. only `update`, `create` and `delete` lock a ref; `verify`
/// checks without locking and control lines name no ref.
pub(crate) fn locked_refs_in_transaction(script: &str) -> Vec<String> {
    script
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            match words.next()? {
                "update" | "create" | "delete" => words.next().map(str::to_string),
                _ => None,
            }
        })
        .collect()
}

/// the ref a single non-stdin `update-ref` locks, for the argv shapes this
/// codebase uses: `update-ref <ref> ...` and `update-ref -d <ref> ...`.
/// anything else (stdin scripts, verify-only, unknown flags) locks nothing
/// nameable here, so unknown shapes clean nothing.
pub(crate) fn locked_ref_in_argv(args: &[&str]) -> Option<String> {
    let rest = args
        .split_first()
        .filter(|(head, _)| **head == "update-ref")?
        .1;
    let (first, rest) = rest.split_first()?;
    let target = if *first == "-d" {
        rest.first().copied()?
    } else {
        *first
    };
    (!target.starts_with('-') && !target.is_empty()).then(|| target.to_string())
}

/// clear locks after our writer exits once they pass the same abandonment
/// proof and age bound as any other lock: reaping it does not prove it
/// created a particular lock. returns how many locks were removed.
pub(crate) fn release_own_locks(git_dir: &Path, refnames: &[String]) -> usize {
    refnames
        .iter()
        .filter(|refname| safe_ref(refname))
        .filter(|refname| remove_if_abandoned(git_dir, &git_dir.join(format!("{refname}.lock"))))
        .count()
}

fn safe_ref(refname: &str) -> bool {
    !(refname.is_empty()
        || refname.starts_with('-')
        || refname.starts_with('/')
        || refname.contains(".."))
}

fn writers_dir(git_dir: &Path) -> PathBuf {
    git_dir.join("team-machine/ref-writers")
}

fn epoch_ms(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// a recorded ref-locking git writer: `<start ms> [pid identity]` then one refname per line.
struct Writer {
    pid: u32,
    started_ms: u64,
    pid_identity: Option<u64>,
    refs: Vec<String>,
}

fn writer_alive(writer: &Writer) -> bool {
    match writer.pid_identity {
        Some(0) => false,
        Some(identity) => crate::windows::holder_alive(writer.pid, identity),
        None => {
            if !crate::governor::pid_alive(writer.pid) {
                return false;
            }
            #[cfg(target_os = "macos")]
            if let Some(proc_ms) = crate::windows::process_started_ms(writer.pid) {
                return proc_ms <= writer.started_ms.saturating_add(60_000);
            }
            true
        }
    }
}

fn read_writers(git_dir: &Path) -> Vec<(PathBuf, Writer)> {
    let Ok(entries) = std::fs::read_dir(writers_dir(git_dir)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let pid = path.file_name()?.to_str()?.parse().ok()?;
            let text = std::fs::read_to_string(&path).ok()?;
            let mut lines = text.lines();
            let mut header = lines.next()?.split_whitespace();
            let started_ms = header.next()?.parse().ok()?;
            let pid_identity = header.next().and_then(|s| s.parse().ok());
            let refs = lines.map(str::to_string).collect();
            Some((
                path,
                Writer {
                    pid,
                    started_ms,
                    pid_identity,
                    refs,
                },
            ))
        })
        .collect()
}

/// the record of a live git writer; [`WriterRecord::finished`] drops it after
/// a clean exit. any other end leaves it as the proof of who held the locks.
pub(crate) struct WriterRecord(PathBuf);

impl WriterRecord {
    pub(crate) fn finished(self) {
        let _ = std::fs::remove_file(self.0);
    }
}

/// record a git writer about to hold ref locks on `refs`, pruning records of
/// dead writers that can own no current lock. `started` is taken before the
/// spawn. an unrecorded writer leaves no proof, so its lock is kept.
pub(crate) fn record_writer(
    git_dir: &Path,
    pid: u32,
    started: SystemTime,
    refs: &[String],
) -> Option<WriterRecord> {
    let refs: Vec<&str> = refs
        .iter()
        .map(String::as_str)
        .filter(|name| safe_ref(name))
        .collect();
    if refs.is_empty() {
        return None;
    }
    for (path, writer) in read_writers(git_dir) {
        if !writer_alive(&writer)
            && !writer.refs.iter().any(|name| {
                std::fs::metadata(git_dir.join(format!("{name}.lock")))
                    .and_then(|m| m.modified())
                    .is_ok_and(|modified| writer.started_ms <= epoch_ms(modified))
            })
        {
            let _ = std::fs::remove_file(path);
        }
    }
    let dir = writers_dir(git_dir);
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(pid.to_string());
    let header = match crate::windows::process_started_ms(pid) {
        Some(identity) => format!("{}\t{identity}", epoch_ms(started)),
        None if !crate::governor::pid_alive(pid) => format!("{}\t0", epoch_ms(started)),
        None => epoch_ms(started).to_string(),
    };
    std::fs::write(&path, format!("{header}\n{}\n", refs.join("\n"))).ok()?;
    Some(WriterRecord(path))
}

/// remove a lock no live writer can hold. the caller holds the local-refs
/// lock, so no live tm writer exists beyond the recorded ones; every recorded
/// writer of the ref must be dead, the lock must postdate a dead writer's
/// start or be older than [`STALE_AFTER`], and no git that predates it may
/// work in the repository.
pub(crate) fn remove_if_writer_dead(
    git_dir: &Path,
    lock: &Path,
    _refs_lock: &crate::tasks::TaskFileLock,
) -> bool {
    let Some(refname) = lock
        .strip_prefix(git_dir)
        .ok()
        .and_then(|rel| rel.to_str())
        .and_then(|rel| rel.strip_suffix(".lock"))
    else {
        return false;
    };
    let Ok(inspected) = std::fs::metadata(lock) else {
        return false;
    };
    let Ok(modified) = inspected.modified() else {
        return false;
    };
    let written_ms = epoch_ms(modified);
    let covering: Vec<_> = read_writers(git_dir)
        .into_iter()
        .filter(|(_, writer)| writer.refs.iter().any(|name| name == refname))
        .collect();
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default();
    // a lock past the recovery bound needs no record: the caller's local-refs
    // lock excludes every live tm writer, and the checks below veto any git
    // old enough to have created it. a writer that left no record (killed
    // before it wrote one, or a git tm does not record) stranded these locks
    // for good, so the record only proves a younger lock.
    let recorded_dead = covering.iter().any(|(_, w)| w.started_ms <= written_ms);
    if covering.iter().any(|(_, w)| writer_alive(w)) || !(recorded_dead || age >= STALE_AFTER) {
        return false;
    }
    if let Some(reason) = unowned_by_others(git_dir, lock, age) {
        tracing::warn!(
            "task ref lock {} kept despite a dead tm writer: {reason}",
            lock.display()
        );
        return false;
    }
    if !remove_aside(lock, &inspected, "left by a dead tm writer") {
        return false;
    }
    for (path, _) in covering {
        let _ = std::fs::remove_file(path);
    }
    true
}

/// release this writer's own lock when [`remove_if_writer_dead`] proves it.
pub(crate) fn recover_dead_writer(
    git_dir: &Path,
    error_text: &str,
    refs_lock: &crate::tasks::TaskFileLock,
) -> bool {
    let mut any = false;
    for lock in lock_paths_in_error(git_dir, error_text) {
        any |= remove_if_writer_dead(git_dir, &lock, refs_lock);
    }
    any
}

/// canned `ps` table for timeout-cleanup tests outside this module: the
/// real table lists every git on the host, so a tempdir outcome would depend
/// on whatever else the runner is doing. thread-local to the caller.
#[cfg(test)]
pub(crate) fn set_test_process_table(table: Option<String>) {
    tests::PROCESS_TABLE.with(|slot| *slot.borrow_mut() = table);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::process::Stdio;

    thread_local! {
        /// a canned `ps` table: the real one lists every git on the host, and
        /// any with an unmappable cwd vetoes, so the outcome of a tempdir
        /// repo would depend on whatever else the runner is doing.
        pub(super) static PROCESS_TABLE: RefCell<Option<String>> = const { RefCell::new(None) };
        pub(super) static NO_EXTERNAL_HOLDERS: Cell<bool> = const { Cell::new(false) };
        /// the OS boot instant lock recovery compares against; unknown by
        /// default, which keeps every lock.
        pub(super) static BOOT_MS: RefCell<Option<u64>> = const { RefCell::new(None) };
    }

    #[test]
    fn task_ref_lock_recovery_requires_exact_identity_and_parses_git_writes() {
        {
            PROCESS_TABLE.with(|table| *table.borrow_mut() = Some(String::new()));
            let dir = tempfile::tempdir().unwrap();
            let git_dir = dir.path().join("git");
            std::fs::create_dir(&git_dir).unwrap();
            let own = |name: &str| {
                let lock = git_dir.join(format!("{name}.lock"));
                std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
                std::fs::write(&lock, "").unwrap();
                lock
            };
            // a reaped writer does not prove it created this lock.
            let fresh = own("refs/team-machine/tasks/t-fresh-1aa00");
            assert_eq!(
                release_own_locks(&git_dir, &["refs/team-machine/tasks/t-fresh-1aa00".into()]),
                0
            );
            assert!(fresh.exists());
            // a live opener keeps the lock even for our own writer.
            let held = own("refs/team-machine/tasks/t-held-1bb00");
            let mut holder = std::process::Command::new("tail")
                .args(["-f"])
                .arg(&held)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(
                release_own_locks(&git_dir, &["refs/team-machine/tasks/t-held-1bb00".into()]),
                0
            );
            assert!(held.exists());
            holder.kill().unwrap();
            holder.wait().unwrap();
            // an absent open descriptor still cannot prove abandonment.
            assert_eq!(
                release_own_locks(&git_dir, &["refs/team-machine/tasks/t-held-1bb00".into()]),
                0
            );
            assert!(held.exists());
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let git_dir = dir.path().join("repo/.git");
            let lock = git_dir.join("refs/team-machine/tasks/t-boot-1aa00.lock");
            std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
            let error = format!("fatal: Unable to create '{}': File exists.", lock.display());
            let age_lock = |secs: u64| {
                std::fs::write(&lock, "").unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&lock)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(secs))
                    .unwrap();
            };
            let hour_ago = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                - 3_600_000;
            BOOT_MS.with(|boot| *boot.borrow_mut() = Some(hour_ago));
            age_lock(30 * 60);
            assert!(!recover(&git_dir, &error));
            assert!(lock.exists());
            age_lock(3 * 3600);
            assert!(recover(&git_dir, &error));
            assert!(!lock.exists());
            assert_eq!(
                std::fs::read_dir(lock.parent().unwrap()).unwrap().count(),
                0
            );
        }

        {
            let script = "start\noption no-deref\nupdate refs/team-machine/tasks/a 1111 0000\nverify refs/team-machine/tasks/b 2222\ncreate refs/team-machine/tasks/c 3333\ndelete refs/team-machine/tasks/d 4444\nprepare\ncommit\n";
            assert_eq!(
                locked_refs_in_transaction(script),
                [
                    "refs/team-machine/tasks/a",
                    "refs/team-machine/tasks/c",
                    "refs/team-machine/tasks/d"
                ]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>(),
            );
            assert!(locked_refs_in_transaction("start\nprepare\ncommit\n").is_empty());
        }

        {
            assert_eq!(
                locked_ref_in_argv(&["update-ref", "refs/team-machine/tasks/a", "1111"]),
                Some("refs/team-machine/tasks/a".to_string()),
            );
            assert_eq!(
                locked_ref_in_argv(&["update-ref", "-d", "refs/team-machine/tasks/b"]),
                Some("refs/team-machine/tasks/b".to_string()),
            );
            assert_eq!(locked_ref_in_argv(&["update-ref", "--stdin"]), None);
            assert_eq!(locked_ref_in_argv(&["rev-parse", "--verify", "x"]), None);
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            let elsewhere = dir.path().join("elsewhere");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::create_dir_all(elsewhere.join(".git/objects")).unwrap();
            std::fs::create_dir_all(elsewhere.join(".git/refs")).unwrap();
            let live = std::process::id().to_string();
            // a pid that cannot exist is proven dead without touching processes.
            let dead = "999999999".to_string();
            let candidate = |pid: &str| vec![(pid.to_string(), "git".to_string())];
            // the partner discovery: the listing omits a live pid entirely
            // (exit 1, empty) while it still holds the lock. omitted and live
            // vetoes.
            let veto = resolve_cwds("", &candidate(&live), &repo, &repo.join(".git")).unwrap();
            assert!(veto.contains("has no cwd record"), "unexpected: {veto}");
            // only proven ESRCH may drop.
            assert!(resolve_cwds("", &candidate(&dead), &repo, &repo.join(".git")).is_none());
            // a valid unrelated cwd still resolves clean.
            let unrelated = format!("p{live}\nfcwd\nn{}\n", elsewhere.display());
            assert!(
                resolve_cwds(&unrelated, &candidate(&live), &repo, &repo.join(".git")).is_none()
            );
            // a cwd that maps to no git dir is unknown and vetoes.
            let nowhere =
                format!("p{live}\nfcwd\n n{}\n", dir.path().display()).replace("\n n", "\nn");
            let veto =
                resolve_cwds(&nowhere, &candidate(&live), &repo, &repo.join(".git")).unwrap();
            assert!(veto.contains("maps to no git dir"), "unexpected: {veto}");
            // a cwd inside the repo still vetoes.
            let inside = format!("p{live}\nfcwd\nn{}\n", repo.display());
            let veto = resolve_cwds(&inside, &candidate(&live), &repo, &repo.join(".git")).unwrap();
            assert!(
                veto.contains("runs in the repository"),
                "unexpected: {veto}"
            );
            // an explicit p section without cwd keeps a live pid...
            let bare_live = format!("p{live}\n");
            assert!(
                resolve_cwds(&bare_live, &candidate(&live), &repo, &repo.join(".git")).is_some()
            );
            // ...but drops a proven-dead one.
            let bare_dead = format!("p{dead}\n");
            assert!(
                resolve_cwds(&bare_dead, &candidate(&dead), &repo, &repo.join(".git")).is_none()
            );
            // an unparsable pid never resolves to dead: it vetoes.
            assert!(resolve_cwds("", &candidate("abc"), &repo, &repo.join(".git")).is_some());
        }

        {
            let git_dir = Path::new("/repo/.git");
            let text = git_dir.to_string_lossy().to_string();
            let root = git_dir.parent().unwrap().to_string_lossy().to_string();
            let age = Duration::from_secs(60);
            // a long-lived sync worker naming the repo never holds a ref lock.
            let tm = format!("61410 01:15:00 tm tm _task-sync --git-dir {text} t-aaa\n");
            assert!(
                old_git_writers(tm.as_bytes(), &text, &root, age, "1")
                    .unwrap()
                    .is_empty()
            );
            // a young git writer cannot own a minute-old lock either.
            let young = format!("2295 00:00:05 git git --git-dir={text} update-ref --stdin\n");
            assert!(
                old_git_writers(young.as_bytes(), &text, &root, age, "1")
                    .unwrap()
                    .is_empty()
            );
            // an old git scoped to the repo vetoes, in both spellings: the
            // reviewer probe holds its prepared transaction via `-C`, which
            // names only the repo root and never the git dir.
            let old = format!("2295 00:02:00 git git --git-dir={text} update-ref --stdin\n");
            let veto = old_git_writers(old.as_bytes(), &text, &root, age, "1").unwrap_err();
            assert!(veto.contains("names the repository"), "unexpected: {veto}");
            let dash_c = format!("2295 00:02:00 git git -C {root} update-ref --stdin\n");
            let veto = old_git_writers(dash_c.as_bytes(), &text, &root, age, "1").unwrap_err();
            assert!(veto.contains("names the repository"), "unexpected: {veto}");
            // a days-old repack only packs objects; it never holds a ref lock.
            let repack = format!("2295 3-00:00:00 git git -C {root} repack -d -q\n");
            assert!(
                old_git_writers(repack.as_bytes(), &text, &root, age, "1")
                    .is_ok_and(|c| c.is_empty())
            );
            // macOS truncates comm to 16 chars, so the everyday Xcode shim git
            // reads as `/Applications/Xc`: the name must come from argv[0].
            let shim = format!(
                "2295 00:02:00 /Applications/Xc /Applications/Xcode.app/Contents/Developer/usr/bin/git -C {root} update-ref --stdin\n"
            );
            let veto = old_git_writers(shim.as_bytes(), &text, &root, age, "1").unwrap_err();
            assert!(veto.contains("names the repository"), "unexpected: {veto}");
            // sub-second ambiguity fails closed: a holder reading as 0s old
            // against a half-second lock still vetoes instead of clearing.
            let subsecond = format!("2295 00:00:00 git git -C {root} update-ref --stdin\n");
            let veto = old_git_writers(
                subsecond.as_bytes(),
                &text,
                &root,
                Duration::from_millis(500),
                "1",
            )
            .unwrap_err();
            assert!(veto.contains("names the repository"), "unexpected: {veto}");
            // an old git whose age cannot be read still vetoes.
            let unreadable = "2295 -- git git update-ref\n";
            assert!(old_git_writers(unreadable.as_bytes(), &text, &root, age, "1").is_err());
        }
    }
}
