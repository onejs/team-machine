use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

const CAPTURE_BYTES: u64 = 1024 * 1024;

pub(super) struct Output {
    pub status: ExitStatus,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

pub(super) fn run(
    argv: &[String],
    cwd: &Path,
    event: &super::events::HookEnvelope,
    timeout: Duration,
    background: bool,
    window: Option<crate::windows::BackgroundWindow>,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<Output> {
    let home = crate::paths::login_home_dir()?;
    let argv: Vec<_> = argv.iter().map(|arg| expand_home(&home, arg)).collect();
    let mut paths: Vec<PathBuf> = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
    {
        paths.insert(0, dir.to_path_buf());
    }
    let path = crate::process_env::prepend_mise_shims(std::env::join_paths(paths).ok());
    let program = resolve_program(&argv[0], path.as_deref(), cwd);
    let mut command = if background {
        let mut command = crate::disk_cache::background_command();
        command.arg(&program);
        command
    } else {
        Command::new(&program)
    };
    command.args(&argv[1..]).current_dir(cwd);
    if event.event == tm_policy::hooks::HookEvent::Schedule {
        command.env_clear().env("HOME", &home);
        // keep direct-git helper/template paths paired with PATH's direct-git entry.
        for name in [
            "USER",
            "LOGNAME",
            "SHELL",
            "TMPDIR",
            "GIT_EXEC_PATH",
            "GIT_TEMPLATE_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    command.envs(env);
    command
        .env("TM_HOOK_ID", &event.hook)
        .env("TM_EVENT", event.event.as_str());
    if let Some(session) = &event.session {
        if std::env::var("TM_SESSION").as_deref() != Ok(session.id.as_str()) {
            command.env_remove("TM_TOKEN");
        }
        command.env("TM_SESSION", &session.id);
    } else {
        command.env_remove("TM_SESSION").env_remove("TM_TOKEN");
    }
    if event.event == tm_policy::hooks::HookEvent::Schedule {
        command.env(crate::scheduled_commands::COMMAND_ID_ENV, &event.hook);
    }
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.env(
        crate::process_env::MISE_TRUSTED_CONFIG_PATHS_ENV,
        crate::process_env::mise_trusted_config_paths(cwd),
    );

    let mut stdin = tempfile::tempfile().context("create hook input")?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    stdin.write_all(&line)?;
    stdin.rewind()?;
    let mut stdout = tempfile::tempfile().context("capture hook stdout")?;
    let mut stderr = tempfile::tempfile().context("capture hook stderr")?;
    // safety: setsid is async-signal-safe and isolates the process tree before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .stdin(stdin)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()
        .with_context(|| format!("start hook command {}", program.display()))?;
    // admission only covers launch. a running schedule may need its own window.
    let scheduled = window.is_some();
    drop(window);
    let start = Instant::now();
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().context("wait for hook")? {
            break (status, false);
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            if scheduled {
                crate::pty::end_wait_process_group(child.id());
            } else {
                // the unreaped child pins the group until wait below.
                unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
            }
            break (child.wait().context("reap timed-out hook")?, true);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    Ok(Output {
        status,
        timed_out,
        stdout: capture(&mut stdout, false)?,
        stderr: capture(&mut stderr, true)?,
    })
}

fn capture(file: &mut std::fs::File, tail: bool) -> Result<String> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(if tail {
        len.saturating_sub(CAPTURE_BYTES)
    } else {
        0
    }))?;
    let mut bytes = Vec::new();
    file.take(CAPTURE_BYTES).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl Output {
    pub(super) fn failure(&self, timeout: Duration) -> Option<String> {
        if self.timed_out {
            Some(format!("timed out after {} ms", timeout.as_millis()))
        } else if let Some(signal) = self.status.signal() {
            Some(format!("killed by signal {signal}"))
        } else {
            self.status
                .code()
                .filter(|code| *code != 0)
                .map(|code| format!("exited with status {code}"))
        }
    }
}

pub(super) fn expand_home(home: &Path, path: &str) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

fn resolve_program(program: &Path, path: Option<&std::ffi::OsStr>, cwd: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    if program.components().count() > 1 || program.as_os_str().as_encoded_bytes().contains(&b'/') {
        return cwd.join(program);
    }
    path.into_iter()
        .flat_map(std::env::split_paths)
        .map(|dir| cwd.join(dir).join(program))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .unwrap_or_else(|| program.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_hook_uses_only_declared_environment() {
        let mut guard = crate::test_env::EnvGuard::new();
        guard.set_var("TM_TEST_STALE_SCHEDULE_ENV", "stale");
        guard.set_var("GIT_EXEC_PATH", "/tmp/tm-git-core");
        let event = super::super::events::HookEnvelope::new(
            tm_policy::hooks::HookEvent::Schedule,
            0,
            None,
            serde_json::json!({}),
        )
        .unwrap();
        let hook = serde_json::from_value(serde_json::json!({
            "id": "environment",
            "on": "schedule",
            "run": ["/bin/sh", "-c", "printf '%s:%s:%s:%s' \"${TM_TEST_STALE_SCHEDULE_ENV-unset}\" \"$TM_TEST_DECLARED\" \"$HOME\" \"$GIT_EXEC_PATH\""],
            "env": {"TM_TEST_DECLARED": "set"}
        })).unwrap();
        let output = super::super::runner::execute(&hook, event, Path::new("/"), None, true);
        assert_eq!(output.receipt.exit, Some(0));
        assert_eq!(
            output.stdout,
            format!(
                "unset:set:{}:/tmp/tm-git-core",
                crate::paths::login_home_dir().unwrap().display()
            )
        );
    }
}
