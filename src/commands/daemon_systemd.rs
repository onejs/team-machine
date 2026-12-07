//! The Linux half of `tm daemon`: a systemd **user** unit that supervises
//! `tm daemon serve`, mirroring what the launchd agent does on macOS.
//!
//! The two supervisors line up deliberately: `Restart=always` is launchd's
//! `KeepAlive`, `RestartSec` is `ThrottleInterval` (the crash-loop brake), and
//! the unit execs the *installed* binary (`<checkout>/.deploy/tm`), never
//! `current_exe()`. `tm daemon restart` stays a same-uid SIGTERM on both
//! platforms, so an agent session can restart the daemon here exactly as it
//! can on macOS.
//!
//! `KillMode=process` is load-bearing. systemd's default kills every process
//! in the unit's cgroup on stop, and live `_session` wrappers are children of
//! the daemon that are supposed to survive a restart and reconnect. The
//! default would take every running agent session down with the daemon, which
//! launchd does not do.
//!
//! `StandardOutput=append:` needs systemd 240 (2018); every distribution that
//! can host a modern GitHub Actions runner is far past it.
//!
//! Everything that renders, escapes, or parses is compiled on every platform
//! so it is unit-tested wherever the suite runs; only the parts that shell out
//! to `systemctl`/`loginctl` are Linux-only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// systemd user unit name. The basename doubles as the `systemctl --user`
/// argument, so it carries its own `.service` suffix.
pub(crate) const UNIT_NAME: &str = "team-machine-serve.service";

/// Escape one argument of a systemd command line (`ExecStart=`).
///
/// Three escaping layers apply here, and missing any one of them corrupts a
/// bind address or a bearer token rather than failing loudly: `%` starts a
/// specifier, `$` starts variable expansion, and the command line is
/// whitespace-split with C-style quoting. Encode every character in one pass,
/// then quote, so the transform is total and its inverse ([`unescape_value`])
/// is a single left-to-right scan.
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

/// Escape one `KEY=value` assignment for `Environment=`.
///
/// Same quoting and specifier rules as a command line, with one difference
/// that matters: systemd performs variable expansion only in command lines,
/// so `$` is an ordinary character here. Doubling it the way `ExecStart=`
/// requires puts a literal `$$` into the daemon's environment, which is how a
/// `TM_*_CMD` override or a PATH entry containing `$` gets silently corrupted.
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

/// Inverse of [`escape_exec_value`] for one already-unquoted token. Best
/// effort on a hand-edited unit: an unpaired `%` or `$` is returned as
/// written.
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

/// Split a systemd command line into arguments, honouring the double quotes
/// [`escape_exec_value`] writes, then unescape each one.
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

/// The `ExecStart=` argv of a rendered unit, unescaped. `None` when the unit
/// has no `ExecStart=`.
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

/// Replace the unit's `ExecStart=` with a fresh argv, leaving every other
/// directive byte-for-byte. This is what keeps a promotion from resetting the
/// bind, port, token, or environment a running daemon was installed with.
pub(crate) fn replace_exec_start(unit_text: &str, argv: &[String]) -> Result<String> {
    let existing = exec_start_line(unit_text).context("daemon unit is missing its ExecStart")?;
    Ok(unit_text.replacen(existing, &render_exec_start(argv), 1))
}

fn render_exec_start(argv: &[String]) -> String {
    let rendered: Vec<String> = argv.iter().map(|arg| escape_exec_value(arg)).collect();
    format!("ExecStart={}", rendered.join(" "))
}

/// Render the whole unit. `env` is already sorted by the caller so the file is
/// deterministic across reinstalls.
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

/// Parsed `systemctl --user show` output. Values can contain `=`, so only the
/// first one separates.
pub(crate) fn parse_show_properties(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// The `state:` line `tm daemon status` prints, from `systemctl --user show`
/// properties. Kept parallel with the launchd branch: a live pid, otherwise
/// the loaded state and the last exit code, otherwise not loaded.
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
    // `Result` is how systemd says why the last run ended, including the one
    // case a bare exit code cannot express: `start-limit-hit`, meaning the
    // restart brake tripped and nothing will retry until the unit is reset.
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

/// What `install` requires of the machine before it changes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Eligibility {
    /// `XDG_RUNTIME_DIR` is set and present, so a user bus exists.
    pub(crate) runtime_dir: bool,
    /// `systemctl --user` answered, so there is a user manager to install into.
    pub(crate) user_manager: bool,
    /// `loginctl` reports lingering, so the daemon survives logout.
    pub(crate) linger: bool,
}

/// Why an install must refuse, as the help text to print. `None` means the
/// machine can supervise a daemon.
///
/// Linger is a refusal rather than a warning on purpose. Without it the user
/// manager exits at logout and takes the daemon with it, and a participant
/// with no daemon silently stops draining queued alerts to the coordinator:
/// the alert is written to disk and nothing ever sends it. A daemon that
/// disappears when you close the SSH session is worse than one that was never
/// installed, because the failure is invisible.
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

/// Whether the manager is running exactly what the unit file on disk says.
/// systemd raises `NeedDaemonReload` as soon as the file changes underneath a
/// loaded unit, so this answers "is the loaded registration current?" without
/// re-parsing systemd's own `ExecStart=` dump, whose `argv[]=` rendering loses
/// arguments containing spaces.
pub(crate) fn registration_matches_unit_file(properties: &BTreeMap<String, String>) -> bool {
    properties.get("LoadState").map(String::as_str) == Some("loaded")
        && properties.get("NeedDaemonReload").map(String::as_str) != Some("yes")
}

pub(crate) fn configured_unit_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// `~/.config/systemd/user/team-machine-serve.service`, honouring
/// `XDG_CONFIG_HOME`.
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

    /// The account to ask `loginctl` about, and to name in a refusal. Falls
    /// back to the bare uid, which `loginctl show-user` accepts just as well as
    /// a name, so a shell with no `USER` still gets a usable answer and a
    /// runnable `enable-linger` line.
    pub(crate) fn current_user() -> String {
        std::env::var("USER")
            .ok()
            .filter(|user| !user.trim().is_empty())
            .unwrap_or_else(|| crate::commands::daemon::uid().to_string())
    }

    /// Read the three install preconditions. Never mutates anything.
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

    /// Reload the manager, replace any running instance, then enable + start.
    /// Mirrors the launchd bootout/bootstrap pair so a re-install always ends
    /// on the unit that was just written.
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
            // every one of these breaks a differently-shaped hole: `%` is a
            // specifier, `$` is variable expansion, a space splits the argv, and a
            // quote or backslash corrupts the rest of the line. A token is exactly
            // the kind of value that contains them.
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
