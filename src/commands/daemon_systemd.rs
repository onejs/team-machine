//! linux half of `tm daemon`: a systemd user unit supervising `tm daemon serve`, mirroring launchd (`Restart=always` = `KeepAlive`, `RestartSec` = `ThrottleInterval`). the unit execs the installed binary `<checkout>/.deploy/tm`, never `current_exe()`.
//! `KillMode=process` is load-bearing: the default kills every process in the cgroup on stop, taking live `_session` wrappers down that must survive a daemon restart.
//! `StandardOutput=append:` needs systemd 240 (2018).
//! render, escape and parse code compiles on every platform so it is unit-tested everywhere; only `systemctl`/`loginctl` calls are Linux-only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// the basename doubles as the `systemctl --user` argument, so it carries `.service`.
pub(crate) const UNIT_NAME: &str = "team-machine-serve.service";

/// escape one `ExecStart=` argument. three layers apply and missing one corrupts a bind address or token silently: `%` starts a specifier, `$` variable expansion, and the line is whitespace-split with C-style quoting. encode every character in one pass, then quote, so [`unescape_value`] is one left-to-right scan.
pub(crate) fn escape_exec_value(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            '$' => escaped.push_str("$$"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

/// same rules as a command line except `$` is ordinary: systemd expands variables only in command lines, so doubling it would put a literal `$$` into the daemon's environment.
pub(crate) fn escape_environment_value(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

/// best effort on a hand-edited unit: an unpaired `%` or `$` is returned as written.
fn unescape_value(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '%' if chars.peek() == Some(&'%') => {
                chars.next();
                out.push('%');
            }
            '$' if chars.peek() == Some(&'$') => {
                chars.next();
                out.push('$');
            }
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                current.push(ch);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(unescape_value(&current));
                    current.clear();
                    started = false;
                }
            }
            other => {
                current.push(other);
                started = true;
            }
        }
    }
    if started {
        args.push(unescape_value(&current));
    }
    args
}

pub(crate) fn parse_exec_start(unit_text: &str) -> Option<Vec<String>> {
    let line = exec_start_line(unit_text)?;
    let value = line.trim().strip_prefix("ExecStart=")?;
    Some(split_command_line(value))
}

fn exec_start_line(unit_text: &str) -> Option<&str> {
    unit_text
        .lines()
        .find(|line| line.trim_start().starts_with("ExecStart="))
}

/// keeps every other directive byte-for-byte so a promotion does not reset the bind, port, token or environment.
pub(crate) fn replace_exec_start(unit_text: &str, argv: &[String]) -> Result<String> {
    let existing = exec_start_line(unit_text).context("daemon unit is missing its ExecStart")?;
    Ok(unit_text.replacen(existing, &render_exec_start(argv), 1))
}

fn render_exec_start(argv: &[String]) -> String {
    let rendered: Vec<String> = argv.iter().map(|arg| escape_exec_value(arg)).collect();
    format!("ExecStart={}", rendered.join(" "))
}

pub(crate) fn render_unit(
    argv: &[String],
    home: &Path,
    env: &[(String, String)],
    out_log: &Path,
    err_log: &Path,
    restart_secs: u32,
    stop_secs: u32,
) -> String {
    let mut environment = String::new();
    for (key, value) in env {
        environment.push_str(&format!(
            "Environment={}\n",
            escape_environment_value(&format!("{key}={value}"))
        ));
    }
    format!(
        "[Unit]\n\
         Description=Team Machine daemon (tm daemon serve)\n\
         After=default.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         {exec}\n\
         Restart=always\n\
         RestartSec={restart_secs}\n\
         TimeoutStopSec={stop_secs}\n\
         # only the daemon itself, never the cgroup: live `_session` wrappers\n\
         # are children that must survive a restart and reconnect.\n\
         KillMode=process\n\
         WorkingDirectory={home}\n\
         {environment}\
         StandardOutput=append:{out}\n\
         StandardError=append:{err}\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        exec = render_exec_start(argv),
        restart_secs = restart_secs,
        stop_secs = stop_secs,
        home = home.display(),
        environment = environment,
        out = out_log.display(),
        err = err_log.display(),
    )
}

pub(crate) fn parse_show_properties(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_string(), value.to_string()))
        })
        .collect()
}

pub(crate) fn state_line(properties: &BTreeMap<String, String>) -> String {
    let load_state = properties
        .get("LoadState")
        .map(String::as_str)
        .unwrap_or("not-found");
    if load_state != "loaded" {
        return "not loaded".to_string();
    }
    let main_pid = properties
        .get("MainPID")
        .and_then(|pid| pid.parse::<u32>().ok())
        .unwrap_or(0);
    let active = properties
        .get("ActiveState")
        .map(String::as_str)
        .unwrap_or("unknown");
    if main_pid > 0 && active == "active" {
        return format!("running (pid {main_pid})");
    }
    let sub = properties
        .get("SubState")
        .map(String::as_str)
        .unwrap_or("unknown");
    let exit = properties
        .get("ExecMainStatus")
        .map(String::as_str)
        .unwrap_or("?");
    // `Result` carries `start-limit-hit`, which a bare exit code cannot: the restart brake tripped and nothing retries until the unit is reset.
    let result = properties
        .get("Result")
        .map(String::as_str)
        .filter(|result| !result.is_empty() && *result != "success")
        .unwrap_or("");
    if result.is_empty() {
        format!("loaded, {active}/{sub} (last exit {exit})")
    } else {
        format!("loaded, {active}/{sub} ({result}, last exit {exit})")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Eligibility {
    pub(crate) runtime_dir: bool,
    pub(crate) user_manager: bool,
    pub(crate) linger: bool,
}

/// refusing without linger is deliberate: the user manager exits at logout and takes the daemon with it, and a participant with no daemon silently stops sending queued alerts. that invisible failure is worse than no install.
pub(crate) fn eligibility_refusal(eligibility: &Eligibility, user: &str) -> Option<String> {
    if !eligibility.runtime_dir {
        return Some(format!(
            "daemon install refused before changing anything: XDG_RUNTIME_DIR is unset or missing, \
             so this shell has no systemd user manager to install into.\n\
             → log in as {user} (`ssh` with a real login session, or `machinectl shell {user}@`) and re-run `tm daemon install`."
        ));
    }
    if !eligibility.user_manager {
        return Some(
            "daemon install refused before changing anything: `systemctl --user` did not answer, \
             so there is no systemd user manager to supervise the daemon.\n\
             → check `systemctl --user status` in a login session, then re-run `tm daemon install`."
                .to_string(),
        );
    }
    if !eligibility.linger {
        return Some(format!(
            "daemon install refused before changing anything: lingering is off for {user}, so the \
             user manager and the daemon would exit at logout and queued alerts would stop being \
             delivered.\n\
             → run this once, then re-run `tm daemon install`:\n      sudo loginctl enable-linger {user}"
        ));
    }
    None
}

/// systemd raises `NeedDaemonReload` when the file changes under a loaded unit; this avoids re-parsing the `ExecStart=` dump, whose `argv[]=` rendering loses arguments with spaces.
pub(crate) fn registration_matches_unit_file(properties: &BTreeMap<String, String>) -> bool {
    properties.get("LoadState").map(String::as_str) == Some("loaded")
        && properties.get("NeedDaemonReload").map(String::as_str) != Some("yes")
}

pub(crate) fn configured_unit_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub(crate) fn unit_path(home: &Path) -> PathBuf {
    let config = configured_unit_home().unwrap_or_else(|| home.join(".config"));
    config.join("systemd").join("user").join(UNIT_NAME)
}

#[cfg(target_os = "linux")]
mod effects {
    use super::*;
    use anyhow::bail;
    use std::process::{Command, Output};

    pub(crate) fn systemctl(args: &[&str]) -> Result<Output> {
        Command::new("systemctl")
            .args(["--user"])
            .args(args)
            .output()
            .with_context(|| format!("run systemctl --user {}", args.join(" ")))
    }

    /// falls back to the bare uid, which `loginctl show-user` accepts, so a shell with no `USER` still gets a runnable `enable-linger` line.
    pub(crate) fn current_user() -> String {
        std::env::var("USER")
            .ok()
            .filter(|user| !user.trim().is_empty())
            .unwrap_or_else(|| crate::commands::daemon::uid().to_string())
    }

    pub(crate) fn eligibility() -> Eligibility {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .is_some_and(|dir| dir.is_dir());
        let user_manager = runtime_dir
            && systemctl(&["show", "--property=Version"])
                .map(|output| output.status.success())
                .unwrap_or(false);
        let linger = Command::new("loginctl")
            .args(["show-user", &current_user(), "--property=Linger"])
            .output()
            .map(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).trim() == "Linger=yes"
            })
            .unwrap_or(false);
        Eligibility {
            runtime_dir,
            user_manager,
            linger,
        }
    }

    pub(crate) fn show() -> Result<BTreeMap<String, String>> {
        let output = systemctl(&[
            "show",
            UNIT_NAME,
            "--property=LoadState",
            "--property=ActiveState",
            "--property=SubState",
            "--property=MainPID",
            "--property=ExecMainStatus",
            "--property=Result",
            "--property=NeedDaemonReload",
        ])?;
        // an unknown unit still exits 0 with LoadState=not-found; a nonzero exit is a user-bus failure
        if !output.status.success() {
            bail!(
                "systemctl --user show {UNIT_NAME} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(parse_show_properties(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }

    pub(crate) fn is_loaded() -> bool {
        show()
            .map(|properties| properties.get("LoadState").map(String::as_str) == Some("loaded"))
            .unwrap_or(false)
    }

    pub(crate) fn is_active() -> bool {
        show()
            .map(|properties| properties.get("ActiveState").map(String::as_str) == Some("active"))
            .unwrap_or(false)
    }

    pub(crate) fn load(stop_secs: u32) -> Result<()> {
        let reload = systemctl(&["daemon-reload"])?;
        if !reload.status.success() {
            bail!(
                "systemctl --user daemon-reload failed: {}",
                String::from_utf8_lossy(&reload.stderr).trim()
            );
        }
        if is_active() {
            let stop = systemctl(&["stop", UNIT_NAME])?;
            if !stop.status.success() {
                bail!(
                    "systemctl --user stop {UNIT_NAME} failed: {}",
                    String::from_utf8_lossy(&stop.stderr).trim()
                );
            }
            if !crate::commands::daemon::wait_until(
                || !is_active(),
                std::time::Duration::from_secs(stop_secs as u64),
            ) {
                bail!("{UNIT_NAME} was still active {stop_secs}s after stop");
            }
        }
        let enable = systemctl(&["enable", "--now", UNIT_NAME])?;
        if !enable.status.success() {
            bail!(
                "systemctl --user enable --now {UNIT_NAME} failed: {}",
                String::from_utf8_lossy(&enable.stderr).trim()
            );
        }
        Ok(())
    }

    pub(crate) fn unload(stop_secs: u32) -> Result<()> {
        if !is_loaded() {
            return Ok(());
        }
        let disable = systemctl(&["disable", "--now", UNIT_NAME])?;
        if !disable.status.success() {
            let stderr = String::from_utf8_lossy(&disable.stderr);
            if !stderr.contains("not loaded") {
                bail!(
                    "systemctl --user disable --now {UNIT_NAME} failed: {}",
                    stderr.trim()
                );
            }
        }
        crate::commands::daemon::wait_until(
            || !is_active(),
            std::time::Duration::from_secs(stop_secs as u64),
        );
        Ok(())
    }

    pub(crate) fn reload_after_removal() {
        let _ = systemctl(&["daemon-reload"]);
    }
}

#[cfg(target_os = "linux")]
pub(crate) use effects::{current_user, eligibility, load, reload_after_removal, show, unload};

#[cfg(test)]
mod tests {
    use super::*;

    fn serve_argv() -> Vec<String> {
        [
            "/home/u/team-machine/.deploy/tm",
            "daemon",
            "serve",
            "--port",
            "7777",
            "--bind",
            "0.0.0.0",
            "--token",
            "deadbeef",
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect()
    }

    #[test]
    fn systemd_exec_start_parser_preserves_arguments_and_rejects_missing_directives() {
        {
            // each of these breaks differently: `%` specifier, `$` expansion, space splits argv, quote or backslash corrupts the line. a token can contain all of them.
            let nasty = [
                "plain",
                "with space",
                "100%",
                "%i",
                "$HOME",
                "${PATH}",
                "quote\"inside",
                "back\\slash",
                "all %$ \"\\ mixed",
            ];
            for raw in nasty {
                let argv = vec!["/bin/tm".to_string(), raw.to_string()];
                let unit = render_unit(
                    &argv,
                    Path::new("/home/u"),
                    &[],
                    Path::new("/s/out.log"),
                    Path::new("/s/err.log"),
                    10,
                    60,
                );
                let parsed = parse_exec_start(&unit).expect("ExecStart");
                assert_eq!(parsed, argv, "round trip failed for {raw:?}");
            }
        }

        {
            assert!(replace_exec_start("[Service]\nType=simple\n", &serve_argv()).is_err());
            assert!(parse_exec_start("[Service]\nType=simple\n").is_none());
        }
    }
}
