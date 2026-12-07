//! exact setup waits and dependency writes share the producer's ownership.

use super::*;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::sync::{Arc, Mutex};

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupWaitOutcome {
    RootReady,
    Released,
    Changed,
    Failed,
    Dead,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct SetupWaitResult {
    pub outcome: SetupWaitOutcome,
    pub status: Option<WorktreeSetupStatus>,
    pub detail: Option<String>,
}

/// dropping the guard closes its descriptor; it never explicitly unlocks an
/// inherited descriptor still owned by a dependency-writing child.
pub struct DependencyWriteAdmission {
    file: File,
}

impl DependencyWriteAdmission {
    /// run freshness checks and every dependent mutation inside this command.
    /// the inherited descriptor preserves exclusivity if the wrapper dies.
    pub fn run(&self, command: &mut Command) -> Result<std::process::ExitStatus> {
        let fd = self.file.as_raw_fd();
        // safety: fcntl is async-signal-safe; this changes only the child's fd.
        unsafe {
            command.pre_exec(move || {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.status().context("run admitted dependency writer")
    }
}

impl GitOperations {
    /// acquire the existing setup mutex once, then validate the expected
    /// identity while retaining it. no snapshot grants write permission.
    pub fn admit_dependency_write(
        &self,
        tree: &Path,
        worktree_id: &str,
        generation: Option<&str>,
    ) -> Result<DependencyWriteAdmission> {
        validate_id(worktree_id, "worktree")?;
        let observed = self.worktree_setup_status(tree)?;
        if observed.worktree_id != worktree_id {
            bail!("dependency writes not admitted: worktree identity changed");
        }
        let path = self.setup_lock_path(worktree_id);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .context("open existing setup owner lock")?;
        // safety: file owns this descriptor. contention is a refusal, never a wait/retry.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("dependency writes not admitted: setup owner busy or unknown");
        }
        // the kernel lock is retained throughout this observation and all writes.
        // a new holder record prevents held-root readers mistaking this writer
        // for the previous setup producer when both live in the same process.
        let holder = LockHolder {
            pid: std::process::id(),
            operation: "dependency_write".into(),
            started_ms: now_ms(),
            generation: Some(new_id("lock")),
        };
        use std::os::unix::fs::FileExt;
        file.set_len(0)?;
        file.write_all_at(&serde_json::to_vec(&holder)?, 0)?;
        let status = self.worktree_setup_status(tree)?;
        if status.worktree_id != worktree_id || status.generation.as_deref() != generation {
            bail!("dependency writes not admitted: worktree or setup generation changed");
        }
        Ok(DependencyWriteAdmission { file })
    }

    /// subscribe before observing, bind one exact root/id/generation, and stop
    /// on terminal truth. filesystem events and kernel process exits wake this
    /// wait; there is no timer, polling, setup replay or private consumer parser.
    pub fn wait_worktree_setup(
        &self,
        tree: &Path,
        worktree_id: &str,
        generation: &str,
        wait_for_release: bool,
    ) -> Result<SetupWaitResult> {
        validate_id(worktree_id, "worktree")?;
        let mut events = SetupEvents::subscribe(&self.store, tree)?;
        let mut lock_release: Option<UnixStream> = None;
        loop {
            let status = match self.worktree_setup_status(tree) {
                Ok(status) => status,
                Err(error) if error.is::<SetupObservationRace>() => {
                    // our own setup's release or record write straddled the read.
                    // its event is already queued or in flight: wait for it, then
                    // observe again. a lost watcher is still unknown.
                    if let Some(failure) = events.failure() {
                        return Ok(SetupWaitResult {
                            outcome: SetupWaitOutcome::Unknown,
                            status: None,
                            detail: Some(format!(
                                "cannot verify exact setup identity: {error:#}; {failure}"
                            )),
                        });
                    }
                    events.wait(None)?;
                    continue;
                }
                Err(error) => {
                    return Ok(SetupWaitResult {
                        outcome: SetupWaitOutcome::Unknown,
                        status: None,
                        detail: Some(format!("cannot verify exact setup identity: {error:#}")),
                    });
                }
            };
            let outcome = if status.worktree_id != worktree_id
                || status
                    .generation
                    .as_deref()
                    .is_some_and(|current| current != generation)
            {
                Some(SetupWaitOutcome::Changed)
            } else if status.generation.is_none() {
                Some(SetupWaitOutcome::Unknown)
            } else if let Some(failure) = events.failure() {
                return Ok(SetupWaitResult {
                    outcome: SetupWaitOutcome::Unknown,
                    status: Some(status),
                    detail: Some(failure),
                });
            } else if wait_for_release && status.lock == SetupLockState::Free {
                Some(SetupWaitOutcome::Released)
            } else if !wait_for_release && status.root_commands_ready {
                Some(SetupWaitOutcome::RootReady)
            } else if !wait_for_release && status.phase == Some(SetupPhase::Failed) {
                Some(SetupWaitOutcome::Failed)
            } else {
                match status.lock {
                    SetupLockState::Free => Some(SetupWaitOutcome::Dead),
                    SetupLockState::Unknown => Some(SetupWaitOutcome::Unknown),
                    SetupLockState::Held { .. } => None,
                }
            };
            if let Some(outcome) = outcome {
                return Ok(SetupWaitResult {
                    outcome,
                    status: Some(status),
                    detail: None,
                });
            }
            if !matches!(status.lock, SetupLockState::Held { pid: None }) {
                lock_release = None;
            }
            let Some((progress, started)) =
                self.verified_setup_owner(worktree_id, generation, &status)
            else {
                // a record-less hold is release (record truncated before unlock) or
                // acquisition (lock taken before the record). unlock raises no
                // filesystem event, so the kernel release joins the same event wait;
                // a replacement, watcher loss or new record still wakes it.
                if matches!(status.lock, SetupLockState::Held { pid: None }) {
                    let signal = match lock_release.take() {
                        Some(signal) => signal,
                        None => self.setup_lock_release_signal(worktree_id)?,
                    };
                    events.wait(Some(&signal))?;
                    let mut released = [0u8; 1];
                    if (&signal)
                        .read(&mut released)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
                    {
                        lock_release = Some(signal);
                    }
                    continue;
                }
                // any other mismatch that a newer observation explains is a race.
                if self.worktree_setup_status(tree).ok().as_ref() != Some(&status) {
                    continue;
                }
                return Ok(SetupWaitResult {
                    outcome: SetupWaitOutcome::Unknown,
                    status: Some(status),
                    detail: Some("setup owner identity cannot be verified".into()),
                });
            };
            let owner = match crate::process_exit::subscribe(progress.owner_pid) {
                Ok(Some(owner)) => owner,
                Ok(None) => continue, // exited before the process subscription armed.
                Err(error) => {
                    return Ok(SetupWaitResult {
                        outcome: SetupWaitOutcome::Unknown,
                        status: Some(status),
                        detail: Some(format!("cannot subscribe to setup owner: {error:#}")),
                    });
                }
            };
            // close the owner-observe/subscribe race, including pid reuse.
            if !crate::windows::holder_alive(progress.owner_pid, started)
                || self.worktree_setup_status(tree).ok().as_ref() != Some(&status)
            {
                continue;
            }
            events.wait(Some(&owner))?;
        }
    }
}

impl GitOperations {
    /// the owner's recorded start when progress and the holder record both name
    /// this exact generation, pid and a live process; none otherwise.
    fn verified_setup_owner(
        &self,
        worktree_id: &str,
        generation: &str,
        status: &WorktreeSetupStatus,
    ) -> Option<(SetupProgress, u64)> {
        let progress: SetupProgress = read_json(&self.setup_progress_path(worktree_id)).ok()?;
        let holder: LockHolder = read_json(&self.setup_lock_path(worktree_id)).ok()?;
        let started = progress.owner_started.filter(|&started| {
            progress.generation == generation
                && holder.generation.as_deref() == Some(generation)
                && holder.pid == progress.owner_pid
                && matches!(status.lock, SetupLockState::Held { pid: Some(pid) } if pid == progress.owner_pid)
                && crate::windows::holder_alive(progress.owner_pid, started)
        })?;
        Some((progress, started))
    }

    /// a stream that becomes readable once the kernel setup lock is released.
    /// the shared hold is dropped at once and never writes the record; a holder
    /// that never releases leaves only this blocked helper behind, never the wait.
    fn setup_lock_release_signal(&self, worktree_id: &str) -> Result<UnixStream> {
        let path = self.setup_lock_path(worktree_id);
        let (receiver, mut sender) = UnixStream::pair()?;
        receiver.set_nonblocking(true)?;
        let file = match File::open(&path) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("open setup lock to await release"),
        };
        std::thread::spawn(move || {
            if let Some(file) = file {
                // safety: flock only waits on the descriptor this thread owns.
                while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) } != 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                }
            }
            let _ = sender.write(&[1]);
        });
        Ok(receiver)
    }
}

struct SetupEvents {
    _watcher: notify::RecommendedWatcher,
    receiver: UnixStream,
    failed: Arc<Mutex<Option<String>>>,
}

impl SetupEvents {
    fn subscribe(store: &Path, tree: &Path) -> Result<Self> {
        use notify::{RecursiveMode, Watcher};
        let (receiver, mut sender) = UnixStream::pair()?;
        receiver.set_nonblocking(true)?;
        sender.set_nonblocking(true)?;
        let failed = Arc::new(Mutex::new(None));
        let failure = Arc::clone(&failed);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event
                    .as_ref()
                    .is_ok_and(|event| matches!(event.kind, notify::EventKind::Access(_)))
                {
                    return;
                }
                // a rescan request means events were dropped; every wake re-reads the
                // exact state, so it is only a wake. a watcher error loses the stream.
                if let Err(error) = &event {
                    failure
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .get_or_insert_with(|| format!("setup event watcher failed: {error}"));
                }
                // a full socket already contains an invalidation. never block the watcher.
                let _ = sender.write(&[1]);
            })?;
        watcher.watch(store, RecursiveMode::Recursive)?;
        watcher.watch(tree, RecursiveMode::NonRecursive)?;
        if let Some(parent) = tree.parent() {
            watcher.watch(parent, RecursiveMode::NonRecursive)?;
        }
        Ok(Self {
            _watcher: watcher,
            receiver,
            failed,
        })
    }

    fn failure(&self) -> Option<String> {
        self.failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn wait(&mut self, owner: Option<&dyn AsRawFd>) -> Result<()> {
        let mut fds = [
            libc::pollfd {
                fd: self.receiver.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            },
        ];
        let owner_fd = owner.map(|owner| libc::pollfd {
            fd: owner.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let count = 1 + usize::from(owner_fd.is_some());
        if let Some(owner_fd) = owner_fd {
            fds[1] = owner_fd;
        }
        loop {
            // safety: both descriptors remain owned for this blocking event wait.
            if unsafe { libc::poll(fds.as_mut_ptr(), count as _, -1) } >= 0 {
                break;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error.into());
            }
        }
        let mut bytes = [0; 4096];
        loop {
            match self.receiver.read(&mut bytes) {
                Ok(0) => bail!("setup event subscription closed"),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}
