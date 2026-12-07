//! Shared test environment isolation and serialization.
//!
//! Process environment variables (like `TM_HOME`, `HOME`, and provider keys)
//! are process-global. Cargo runs library tests in parallel by default, so any
//! test mutating the process environment must serialize against other tests
//! and must unconditionally restore the previous environment on drop (including
//! when the test panics).

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

pub fn live_socket(path: &std::path::Path) -> std::thread::JoinHandle<()> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"ok\n").unwrap();
            if line == "stop\n" {
                break;
            }
        }
    })
}

pub fn close_socket(path: &std::path::Path) {
    use std::io::{BufRead, BufReader, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    stream.write_all(b"stop\n").unwrap();
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).unwrap();
}

/// seed the delegable read bounds required by the repository's sweeper.
/// this parent is not assigned to the fixture caller; its worker role stays separate.
pub fn seed_sweeper_parent(home: &Path) {
    std::fs::create_dir_all(home.join("config/permissions")).expect("fixture permissions dir");
    std::fs::write(
        home.join("config/permissions/manager.yaml"),
        "schema: 1\ndelegable_to_repository: true\ngrants:\n\
- action: fleet.observe\n  scope: network\n\
- action: session.content.read\n  scope: network\n\
- action: session.summary.read\n  scope: network\n\
- action: task.read\n  scope: network\n\
- action: workspace.read\n  scope: network\n\
- action: cloud.read\n  scope: network\n\
- action: account.read\n  scope: network\n\
- action: session.send\n  scope: network\n\
- action: notification.send\n  scope: network\n",
    )
    .expect("fixture sweeper parent");
}

thread_local! {
    static IN_ENV_LOCK: Cell<bool> = const { Cell::new(false) };
}

/// run the current test without other tests' forks inheriting its descriptors.
/// returns true in the parent after asserting that the isolated test passed.
pub fn run_in_isolated_process() -> bool {
    const FIXTURE: &str = "TM_TEST_ISOLATED_CASE";
    let thread = std::thread::current();
    let name = thread.name().expect("named test thread");
    let child = {
        // snapshot the environment after other tests restore their temporary values.
        let _guard = EnvGuard::new();
        if std::env::var_os(FIXTURE).as_deref() == Some(OsStr::new(name)) {
            return false;
        }
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(FIXTURE, name)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("run isolated test")
    };
    let output = child.wait_with_output().expect("wait for isolated test");
    assert!(
        output.status.success(),
        "isolated test {name} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

/// keep developer hooks out of disposable git fixtures; tests may install their own later.
pub fn isolate_git_hooks(repo: &Path) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "core.hooksPath", "/dev/null"])
        .status()
        .expect("configure fixture git hooks");
    assert!(
        status.success(),
        "isolate fixture hooks in {}",
        repo.display()
    );
}

pub struct EnvGuard {
    _tempdirs: Vec<tempfile::TempDir>,
    saved: Vec<(OsString, Option<OsString>)>,
    _lock: Option<MutexGuard<'static, ()>>,
}

impl EnvGuard {
    /// Acquire the process-wide environment lock and prepare to mutate environment variables.
    /// If the current thread already holds the lock (nested guard), re-entry is permitted.
    pub fn new() -> Self {
        let lock = if IN_ENV_LOCK.get() {
            None
        } else {
            let guard = crate::machine::ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            IN_ENV_LOCK.set(true);
            Some(guard)
        };
        Self {
            _tempdirs: Vec::new(),
            saved: Vec::new(),
            _lock: lock,
        }
    }

    /// Convenience to acquire the lock and set an environment variable.
    pub fn set<K: AsRef<OsStr>, V: AsRef<OsStr>>(key: K, value: V) -> Self {
        let mut guard = Self::new();
        guard.set_var(key, value);
        guard
    }

    /// Set an environment variable, recording its previous value for restoration on drop.
    pub fn set_var<K: AsRef<OsStr>, V: AsRef<OsStr>>(&mut self, key: K, value: V) -> &mut Self {
        let key = key.as_ref();
        // a test that moves HOME means the owner's home, even under an agy session.
        if key == "HOME" {
            self.remove_var(crate::paths::OWNER_HOME_ENV);
        }
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_os_string(), std::env::var_os(key)));
        }
        unsafe { std::env::set_var(key, value) };
        self
    }

    /// Remove an environment variable, recording its previous value for restoration on drop.
    pub fn remove_var<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        let key = key.as_ref();
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_os_string(), std::env::var_os(key)));
        }
        unsafe { std::env::remove_var(key) };
        self
    }

    /// Point an environment variable (e.g. `TM_HOME` or `CODEX_HOME`) at a fresh temporary directory.
    /// The temporary directory is kept alive for the lifetime of this guard.
    pub fn set_temp_dir<K: AsRef<OsStr>>(&mut self, key: K) -> TempStateDir {
        let temp = tempfile::tempdir().expect("tempdir for env");
        let path = temp.path().to_path_buf();
        self.set_var(key, &path);
        self._tempdirs.push(temp);
        TempStateDir::new(path)
    }

    /// Retain a temporary directory to be cleaned up when this guard drops.
    pub fn keep_tempdir(&mut self, dir: tempfile::TempDir) {
        self._tempdirs.push(dir);
    }

    /// Convenience to set `TM_HOME` to a fresh temporary directory.
    pub fn set_temp_state_home(&mut self) -> TempStateDir {
        for key in crate::machine::tm_environment_keys() {
            self.remove_var(key);
        }
        let root = self.set_temp_dir("TM_HOME");
        std::fs::create_dir(root.join("config")).expect("fixture config directory");
        root
    }

    /// Convenience to acquire the lock and set `TM_HOME` to a fresh temporary directory.
    pub fn temp_state_home() -> (Self, TempStateDir) {
        let mut guard = Self::new();
        let path = guard.set_temp_state_home();
        (guard, path)
    }

    /// Points both `TM_HOME` and `HOME` at a fresh temporary directory.
    pub fn set_isolated_home(&mut self) -> TempStateDir {
        for key in crate::machine::tm_environment_keys() {
            self.remove_var(key);
        }
        let temp = tempfile::tempdir().expect("tempdir for isolated home");
        let path = temp.path().to_path_buf();
        // mise keeps config trust under HOME; without it a shimmed python3 or
        // node fails on the real user's config above the crate.
        if std::env::var_os("MISE_STATE_DIR").is_none()
            && let Some(home) = std::env::var_os("HOME")
        {
            self.set_var("MISE_STATE_DIR", Path::new(&home).join(".local/state/mise"));
        }
        std::fs::create_dir(path.join("config")).expect("fixture config directory");
        self.set_var("TM_HOME", &path);
        self.set_var("HOME", &path);
        self._tempdirs.push(temp);
        TempStateDir::new(path)
    }

    /// Convenience to acquire the lock and point both `TM_HOME` and `HOME` at a fresh temporary directory.
    pub fn isolated_home() -> (Self, TempStateDir) {
        let mut guard = Self::new();
        let path = guard.set_isolated_home();
        (guard, path)
    }
}

/// A temporary state directory wrapper that behaves like both a Path/PathBuf and TempDir
/// for ergonomic test assertions and path construction.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TempStateDir(PathBuf);

impl TempStateDir {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn to_path_buf(&self) -> PathBuf {
        self.0.clone()
    }
}

impl std::ops::Deref for TempStateDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempStateDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempStateDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_ref()
    }
}

impl std::borrow::Borrow<Path> for TempStateDir {
    fn borrow(&self) -> &Path {
        &self.0
    }
}

impl From<TempStateDir> for PathBuf {
    fn from(dir: TempStateDir) -> Self {
        dir.0
    }
}

impl PartialEq<Path> for TempStateDir {
    fn eq(&self, other: &Path) -> bool {
        self.0.as_path() == other
    }
}

impl PartialEq<PathBuf> for TempStateDir {
    fn eq(&self, other: &PathBuf) -> bool {
        &self.0 == other
    }
}

impl PartialEq<TempStateDir> for PathBuf {
    fn eq(&self, other: &TempStateDir) -> bool {
        self == &other.0
    }
}

impl PartialEq<&Path> for TempStateDir {
    fn eq(&self, other: &&Path) -> bool {
        self.0.as_path() == *other
    }
}

impl serde::Serialize for TempStateDir {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl std::fmt::Display for TempStateDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0.display(), f)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // Restore environment variables in reverse order of mutation.
        for (key, prior) in self.saved.drain(..).rev() {
            unsafe {
                match prior {
                    Some(value) => std::env::set_var(&key, value),
                    None => std::env::remove_var(&key),
                }
            }
        }
        // Drop temp directories after environment variables have been restored,
        // so no thread sees an environment variable pointing to a deleted directory.
        self._tempdirs.clear();
        // Release the process-wide lock if this guard was the top-level lock holder.
        if self._lock.is_some() {
            IN_ENV_LOCK.set(false);
            self._lock.take();
        }
    }
}

/// Run a closure with `TM_HOME` set to an isolated temporary directory, holding the env lock.
/// Restores the environment on return or panic.
pub fn with_temp_team_machine_home<T>(body: impl FnOnce(&Path) -> T) -> T {
    let mut env = EnvGuard::new();
    let home = env.set_temp_state_home();
    body(&home)
}
