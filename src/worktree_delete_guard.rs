use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const URGENT_WAIT: Duration = Duration::from_secs(300);
const DELETE_TIMEOUT: Duration = Duration::from_secs(3600);

struct Marker(PathBuf);
impl Drop for Marker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn acquire(path: &Path, root: &Path, slots: usize, timeout: Duration) -> Result<File> {
    let device = fs::symlink_metadata(path)?.dev();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::getuid() }
        || metadata.mode() & 0o077 != 0
    {
        bail!("prune lock directory must be private and owned");
    }
    let mut files = Vec::new();
    for slot in 0..slots {
        let name = if slot == 0 {
            format!("volume-{device}.lock")
        } else {
            format!("volume-{device}.slot-{slot}.lock")
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join(name))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::getuid() } {
            bail!("prune lock must be an owned regular file");
        }
        files.push(file);
    }
    let marker = root.join(format!("volume-{device}.urgent.{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&marker)?;
    let _marker = Marker(marker);
    let started = Instant::now();
    loop {
        for (slot, file) in files.iter_mut().enumerate() {
            if crate::launch_attempt::flock(file, libc::LOCK_EX | libc::LOCK_NB)? {
                file.set_len(0)?;
                let suffix = if slot == 0 {
                    String::new()
                } else {
                    format!(" slot={slot}")
                };
                writeln!(
                    file,
                    "pid={} deleting={}{}",
                    std::process::id(),
                    path.display(),
                    suffix
                )?;
                return Ok(files.swap_remove(slot));
            }
        }
        if started.elapsed() >= timeout {
            let mut note = String::new();
            let _ = (&files[0]).take(512).read_to_string(&mut note);
            bail!(
                "volume admission busy ({})",
                if note.trim().is_empty() {
                    "holder not recorded"
                } else {
                    note.trim()
                }
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn command_output(mut command: Command) -> Result<std::process::Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::session_resources::run_command_with_timeout(command, Duration::from_secs(5))
}

fn canonicalize_missing(path: &Path) -> Result<PathBuf> {
    let mut current = path;
    let mut suffix = Vec::new();
    loop {
        match fs::canonicalize(current) {
            Ok(mut resolved) => {
                for component in suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(
                    current
                        .file_name()
                        .context("path has no existing ancestor")?
                        .to_owned(),
                );
                current = current.parent().context("path has no existing ancestor")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn git_active(path: &Path) -> Result<bool> {
    let mut ps = Command::new("ps");
    ps.args(["-axo", "pid=,comm="]);
    let result = command_output(ps)?;
    if !result.status.success() {
        bail!("git process census failed");
    }
    let text = String::from_utf8_lossy(&result.stdout);
    let pids: Vec<&str> = text
        .lines()
        .filter_map(|line| {
            let (pid, name) = line.trim().split_once(char::is_whitespace)?;
            let base = Path::new(name.trim()).file_name()?.to_str()?;
            (base == "git" || base.starts_with("git-")).then_some(pid)
        })
        .collect();
    if pids.is_empty() {
        return Ok(false);
    }
    let mut lsof = Command::new("lsof");
    let env_path = std::env::var_os("PATH").unwrap_or_default();
    let search =
        std::env::join_paths(std::env::split_paths(&env_path).chain([PathBuf::from("/usr/sbin")]))?;
    lsof.env("PATH", search)
        .args(["-n", "-P", "-l", "-a", "-p", &pids.join(","), "-Fn"]);
    let result = command_output(lsof)?;
    if !matches!(result.status.code(), Some(0 | 1)) {
        bail!("git open-file census failed");
    }
    let target = fs::canonicalize(path)?;
    let scope = target
        .ancestors()
        .find(|parent| parent.join(".git").exists())
        .unwrap_or(&target);
    for name in result
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"n/"))
    {
        let mut raw = Vec::with_capacity(name.len() + 1);
        raw.push(b'/');
        raw.extend_from_slice(name);
        let path = Path::new(OsStr::from_bytes(&raw));
        if canonicalize_missing(path)?.starts_with(scope) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn child(path: &Path, args: &[OsString]) -> Result<()> {
    let root = crate::paths::state_dir()?.join("prune-locks");
    let slots = std::env::var("TM_PRUNE_DELETE_SLOTS")
        .ok()
        .and_then(|value| {
            let value = value.trim();
            let digits = value
                .strip_prefix('+')
                .or_else(|| value.strip_prefix('-'))
                .unwrap_or(value)
                .as_bytes();
            let valid = !digits.is_empty()
                && digits.iter().enumerate().all(|(i, byte)| {
                    byte.is_ascii_digit()
                        || (*byte == b'_'
                            && i > 0
                            && i + 1 < digits.len()
                            && digits[i - 1].is_ascii_digit()
                            && digits[i + 1].is_ascii_digit())
                });
            if !valid {
                return None;
            }
            let parsed = value.replace('_', "").parse::<i128>();
            Some(parsed.unwrap_or(if value.starts_with('-') { 1 } else { 16 }))
        })
        .unwrap_or(1)
        .clamp(1, 16) as usize;
    let file = acquire(path, &root, slots, URGENT_WAIT)?;
    if git_active(path)? {
        bail!("git active; preserve output for the next pass");
    }
    let priority = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    if priority < 19 && unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) } != 0 {
        return Err(std::io::Error::last_os_error()).context("set cleanup priority");
    }
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
    if flags < 0
        || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0
    {
        return Err(std::io::Error::last_os_error()).context("inherit cleanup lock");
    }
    Err(Command::new(&args[0]).args(&args[1..]).exec().into())
}

pub(crate) fn run(args: Vec<OsString>) -> i32 {
    if args.len() < 2 {
        eprintln!("cleanup deferred: missing path or command");
        return 75;
    }
    if unsafe { libc::getpgrp() } != unsafe { libc::getpid() } {
        eprintln!("cleanup deferred: supervisor must lead its process group");
        return 75;
    }
    // safety: this entrypoint runs before the process starts any threads.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        eprintln!("cleanup deferred: {}", std::io::Error::last_os_error());
        return 75;
    }
    if pid == 0 {
        if let Err(error) = child(Path::new(&args[0]), &args[1..]) {
            eprintln!("cleanup deferred: {error:#}");
        }
        unsafe { libc::_exit(75) }
    }
    let started = Instant::now();
    loop {
        let mut status = 0;
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("cleanup deferred: {error}");
            return 75;
        }
        if result == pid {
            return if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else if libc::WIFSIGNALED(status) {
                256 - libc::WTERMSIG(status)
            } else {
                75
            };
        }
        if started.elapsed() >= DELETE_TIMEOUT {
            eprintln!(
                "trash delete killed after {}s; entry resumes next sweep: {:?}",
                DELETE_TIMEOUT.as_secs(),
                &args[1..]
            );
            unsafe {
                libc::killpg(libc::getpgrp(), libc::SIGKILL);
            }
            return 75;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn is_invocation(arg: Option<&OsStr>) -> bool {
    arg == Some(OsStr::new("_guarded-delete"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn volume_slots_defer_until_a_slot_is_released() {
        let root = tempfile::tempdir().unwrap();
        let entry = root.path().join("entry");
        fs::create_dir(&entry).unwrap();
        let locks = root.path().join("locks");
        fs::create_dir(&locks).unwrap();
        fs::set_permissions(&locks, fs::Permissions::from_mode(0o700)).unwrap();
        let device = fs::symlink_metadata(&entry).unwrap().dev();
        let open = |name: String| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(locks.join(name))
                .unwrap()
        };
        let first = open(format!("volume-{device}.lock"));
        let second = open(format!("volume-{device}.slot-1.lock"));
        assert!(crate::launch_attempt::flock(&first, libc::LOCK_EX | libc::LOCK_NB).unwrap());
        assert!(crate::launch_attempt::flock(&second, libc::LOCK_EX | libc::LOCK_NB).unwrap());
        assert!(acquire(&entry, &locks, 2, Duration::ZERO).is_err());

        drop(second);
        let acquired = acquire(&entry, &locks, 2, Duration::ZERO).unwrap();
        let contender = open(format!("volume-{device}.slot-1.lock"));
        assert!(!crate::launch_attempt::flock(&contender, libc::LOCK_EX | libc::LOCK_NB).unwrap());
        drop(acquired);
        assert!(crate::launch_attempt::flock(&contender, libc::LOCK_EX | libc::LOCK_NB).unwrap());
    }
}
