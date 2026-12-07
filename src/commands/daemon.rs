//! `tm daemon` manages the user-level supervisor that runs `tm daemon serve`:
//! a launchd agent on macOS, a systemd user unit on Linux
//! (`super::daemon_systemd`).
//!
//! The supervisor is the recovery layer: launchd's `KeepAlive` and systemd's
//! `Restart=always` relaunch the daemon whenever it exits, and
//! `ThrottleInterval` / `RestartSec` put a floor under the relaunch rate so a
//! crashing build can't tight-loop (neither supervisor has exponential
//! backoff — the throttle is its native crash-loop brake).
//!
//! The plist execs the *installed* binary (`<checkout>/.deploy/tm`, see
//! `paths::installed_binary`) — never `current_exe()`, which would re-point
//! the live daemon at whatever build happened to run `install`, including
//! cargo's `target/release/tm` that the next release build overwrites.
//! `install` bootstraps that path by promoting the running eligible binary into
//! it; `scripts/deploy-daemon.sh` is the checked update path that builds an
//! eligible candidate, promotes it, restarts this job, and runs the canary.

// the launchd half of this module is macOS-only and the systemd half is
// Linux-only, so each platform compiles the other's helpers unreachable. They
// stay compiled on both so a change to the shared serve-config, promotion, and
// status code cannot break one supervisor without the compiler saying so.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
use super::daemon_systemd;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("`tm daemon` supervises with launchd (macOS) or systemd --user (Linux) only");

/// launchd job label + plist basename.
const LABEL: &str = "com.team-machine.serve";
/// Installed label from before the Team Machine rename. The protected deploy
/// migrates this registration before restarting the promoted binary, then
/// removes it. It is never used for a new installation.
const LEGACY_LABEL: &str = "com.agentbus.serve";
/// Minimum seconds between launchd relaunches — the crash-loop brake.
const THROTTLE_SECS: u32 = 10;
/// how long a busy daemon gets to drain its owned sidecars and exit after
/// SIGTERM. launchd's relaunch throttle starts after this phase, not when the
/// signal is sent.
const RESTART_SHUTDOWN_SECS: u32 = crate::daemon_restart::SHUTDOWN_GRACE_SECS;
const RESTART_LEASE_GRACE: Duration = Duration::from_secs(10);
/// How long a readiness wait tolerates seeing NO progress from a booting
/// daemon. This is deliberately not a budget for the whole boot: the durable
/// rehydration scales with how much history a machine holds (a machine with a large history needed
/// ~75s for thousands of sessions and timelines while a small machine finished in a
/// fraction of that), so any fixed whole-boot budget is a guess that gets a
/// healthy heavy machine rolled back. A boot that keeps publishing progress
/// keeps its patience; one that publishes nothing for this long is wedged.
/// A restart cannot beat `THROTTLE_SECS`, so a relaunch gets that floor on top.
const RESTART_READY_SECS: u32 = 45;
/// Absolute backstop on any readiness wait. Progress alone cannot justify
/// waiting forever — a deployment holding its lock indefinitely is its own
/// failure — but this is a runaway brake, never the readiness decision.
const READY_CEILING_SECS: u64 = 900;
/// Boots that died before serving before we call it a crash loop and stop
/// waiting. One death is an ordinary restart transition; two in a row is a
/// binary that cannot come up, and no amount of further patience helps.
const CRASH_LOOP_DEATHS: u32 = 2;
pub(crate) const PEER_UPGRADE_STATE_SCHEMA: u32 = 1;
pub(crate) const PEER_UPDATE_PROTOCOL_CURRENT: u32 = 8;
pub(crate) const PEER_UPDATE_PROTOCOL_MIN_SUPPORTED: u32 = 8;
pub(crate) const PEER_UPDATE_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const PEER_UPGRADE_STATE_FILE: &str = "peer-upgrade.json";
const REPORT_LISTENER_HANDOFF: &str = "TM_INTERNAL_REPORT_LISTENER_HANDOFF";
const LISTENER_HANDOFF_SUPPORTED: &str = "listener-handoff=1";
const ACCEPTED_HANDOFF_SUPPORTED: &str = "accepted-handoff=1";
const PEER_UPDATE_TRANSFER_STATE_FILE: &str = "peer-update-transfer.json";
const PEER_UPDATE_TRANSFER_BINARY_FILE: &str = "peer-update-transfer.bin";
const PEER_UPDATE_TRANSFER_RUNTIME_FILE: &str = "peer-update-transfer-runtime.bin";
const PEER_UPDATE_SPACE_RESERVE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum DaemonRequest {
    Check {
        expected_sha: Option<String>,
    },
    Install {
        /// `None` = keep the existing plist's value (else default 7777).
        port: Option<u16>,
        /// Bind address/interface. Loopback (127.0.0.1) = local only;
        /// non-loopback (0.0.0.0/tailnet) reaches other machines + phones and
        /// requires a token. There is no coordinator "mode": every daemon is
        /// always coordinator-capable, so `bind` is the only reach knob.
        /// `None` = keep the existing plist's value (else default 127.0.0.1).
        bind: Option<String>,
        /// Bearer token. `None` = keep the existing plist's token;
        /// auto-generated for a non-loopback bind if still absent.
        token: Option<String>,
    },
    Restart {
        promote: Vec<(PathBuf, PathBuf)>,
    },
    PromotionPreflight {
        json: bool,
    },
    Wait {
        /// Seconds of no published boot progress before the daemon is called
        /// wedged. Never a budget for the whole boot.
        idle_timeout: u64,
    },
    RestartAfterDelay {
        millis: u64,
    },
    FinishPeerUpdate {
        expected_sha256: String,
        previous_sha256: String,
        expected_git_sha: Option<String>,
        millis: u64,
    },
    Status,
    Logs {
        follow: bool,
        lines: u64,
    },
    Uninstall,
    Tunnel(super::daemon_tunnel::TunnelRequest),
}

pub fn run(request: DaemonRequest) -> Result<i32> {
    match request {
        DaemonRequest::Check { expected_sha } => check(expected_sha.as_deref()),
        DaemonRequest::Install { port, bind, token } => install(port, bind, token),
        DaemonRequest::Restart { promote } => restart(
            true,
            promote.last().map(|(_, installed)| installed.as_path()),
            &|| promote_staged(&promote),
        ),
        DaemonRequest::PromotionPreflight { json } => promotion_preflight_command(json),
        DaemonRequest::Wait { idle_timeout } => wait(idle_timeout),
        DaemonRequest::RestartAfterDelay { millis } => {
            std::thread::sleep(Duration::from_millis(millis));
            restart(true, None, &|| Ok(()))
        }
        DaemonRequest::FinishPeerUpdate {
            expected_sha256,
            previous_sha256,
            expected_git_sha,
            millis,
        } => finish_peer_update(
            &expected_sha256,
            &previous_sha256,
            expected_git_sha.as_deref(),
            millis,
        ),
        DaemonRequest::Status => status(),
        DaemonRequest::Logs { follow, lines } => logs(follow, lines),
        DaemonRequest::Uninstall => uninstall(),
        DaemonRequest::Tunnel(req) => super::daemon_tunnel::run(req),
    }
}

fn check(expected_sha: Option<&str>) -> Result<i32> {
    if std::env::var_os(REPORT_LISTENER_HANDOFF).as_deref()
        == Some(std::ffi::OsStr::new(ACCEPTED_HANDOFF_SUPPORTED))
    {
        println!("{ACCEPTED_HANDOFF_SUPPORTED}");
        return Ok(0);
    }
    if let Some(expected_sha) = expected_sha {
        crate::build_info::require_daemon_build_sha(expected_sha)?;
    } else {
        crate::build_info::require_daemon_build()?;
    }
    super::cloud_writer::require_runtime_if_configured()?;
    let fleet = crate::session::require_compatible_wrapper_protocols()?;
    println!(
        "daemon candidate is eligible: {}",
        crate::build_info::summary(&crate::build_info::current())
    );
    print_wrapper_protocols(fleet);
    if std::env::var_os(REPORT_LISTENER_HANDOFF).is_some() {
        println!("{LISTENER_HANDOFF_SUPPORTED}");
    }
    Ok(0)
}

// --- install / uninstall / restart -----------------------------------------

/// The `tm daemon serve` invocation a launchd plist encodes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ServeConfig {
    port: u16,
    bind: String,
    token: Option<String>,
}

/// Parse the serve invocation out of the currently-installed supervisor
/// definition, if any. Lets a re-install/restart PRESERVE the running
/// bind/port/token instead of resetting to defaults — the bug that silently
/// downgraded a daemon reachable on the tailnet (`--bind 0.0.0.0`) back to
/// loopback-only, breaking the phone.
/// The loopback port this machine's daemon serves on: the running daemon's,
/// else the installed service's, else the default.
pub(crate) fn configured_port() -> u16 {
    crate::serve::ServeInfo::load()
        .ok()
        .and_then(|info| info.addr.parse::<std::net::SocketAddr>().ok())
        .map(|addr| addr.port())
        .or_else(|| existing_serve_config().map(|config| config.port))
        .unwrap_or(7777)
}

fn existing_serve_config() -> Option<ServeConfig> {
    let text = std::fs::read_to_string(existing_definition_path()?).ok()?;
    installed_serve_config(&text)
}

/// Pure core of [`existing_serve_config`] for a launchd plist: pull the serve
/// invocation out of its flat `<string>` ProgramArguments list. `None` when it
/// isn't a serve argv.
fn parse_serve_config(plist_text: &str) -> Option<ServeConfig> {
    let vals: Vec<String> = plist_text
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            t.strip_prefix("<string>")
                .and_then(|s| s.strip_suffix("</string>"))
                .map(|s| s.to_string())
        })
        .collect();
    serve_config_from_args(&vals)
}

/// The serve flags carried by an argv, whichever supervisor spelled it. One
/// implementation so a plist and a systemd unit can never disagree about what
/// `--bind` means.
fn serve_config_from_args(args: &[String]) -> Option<ServeConfig> {
    if !args.iter().any(|arg| arg == "serve") {
        return None;
    }
    let after = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|index| args.get(index + 1))
            .cloned()
    };
    Some(ServeConfig {
        port: after("--port").and_then(|p| p.parse().ok()).unwrap_or(7777),
        bind: after("--bind").unwrap_or_else(|| "127.0.0.1".to_string()),
        token: after("--token"),
    })
}

/// The serve argv the supervisor definition encodes. The token never rides on
/// it: `tm daemon serve` reads it from the user-only token file.
fn serve_argv(bin: &Path, cfg: &ServeConfig) -> Vec<String> {
    vec![
        bin.to_string_lossy().to_string(),
        "daemon".to_string(),
        "serve".to_string(),
        "--port".to_string(),
        cfg.port.to_string(),
        "--bind".to_string(),
        cfg.bind.clone(),
    ]
}

// --- supervisor seam --------------------------------------------------------
//
// Everything below dispatches to launchd on macOS and to the systemd user
// manager on Linux. The two supervisors differ in exactly three ways that
// matter to callers, and each is handled where it arises rather than by
// branching at every call site:
//
//   * where the definition lives (a plist under LaunchAgents, a unit under
//     ~/.config/systemd/user) and how a serve argv is spelled in it,
//   * whether this shell may install at all (launchd needs the user's own GUI
//     login domain; systemd needs a user manager and lingering),
//   * whether a promoted binary needs the registration refreshed (a managed
//     launch constraint is a macOS concept; systemd re-reads the unit).
//
// Restart is deliberately NOT one of them: both supervisors relaunch after a
// same-uid SIGTERM, which is what lets an agent session restart the daemon.

/// What the definition file is called, for the lines a human reads.
#[cfg(target_os = "macos")]
const DEFINITION_KIND: &str = "plist";
#[cfg(target_os = "linux")]
const DEFINITION_KIND: &str = "unit";

/// One line describing what the supervisor currently holds: running with a pid,
/// loaded but stopped with the reason it stopped, or not loaded at all.
fn supervisor_state_line() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let target = external_launchd()?.map_or_else(service_target, |config| config.target);
        let job = launchctl(&["print", &target])?;
        if !job.status.success() {
            return Ok("not loaded".to_string());
        }
        let text = String::from_utf8_lossy(&job.stdout);
        Ok(match grep_launchctl_value(&text, "pid") {
            Some(pid) => format!("running (pid {pid})"),
            None => format!(
                "loaded, {} (last exit {})",
                grep_launchctl_value(&text, "state").unwrap_or_else(|| "not running".into()),
                grep_launchctl_value(&text, "last exit code").unwrap_or_else(|| "?".into())
            ),
        })
    }
    #[cfg(target_os = "linux")]
    {
        Ok(daemon_systemd::state_line(&daemon_systemd::show()?))
    }
}

pub(super) fn service_diagnostic() -> Result<String> {
    let path = existing_definition_path().context("no daemon service installed")?;
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let program = installed_program_path(&text).context("the service has no daemon command")?;
    anyhow::ensure!(
        Path::new(&program).is_file(),
        "service binary is missing at {program}"
    );
    let state = supervisor_state_line()?;
    anyhow::ensure!(state.starts_with("running (pid "), "{state}");
    Ok(state)
}

pub(super) fn configured_address() -> Result<std::net::SocketAddr> {
    let config = resolve_serve_config(None, None, None);
    crate::serve::parse_bind(&config.bind, config.port)
}

pub(super) fn serving_build(addr: std::net::SocketAddr) -> Result<crate::build_info::BuildInfo> {
    let addr = crate::serve::loopback_reachable_addr(addr);
    http_version(&addr.to_string())
        .map(|version| version.build)
        .context("could not read the daemon version")
}

/// How this daemon is supervised, for the lines a human reads.
fn supervised_by() -> String {
    #[cfg(target_os = "macos")]
    {
        format!("label {LABEL}")
    }
    #[cfg(target_os = "linux")]
    {
        format!("unit {}", daemon_systemd::UNIT_NAME)
    }
}

/// The file that defines the supervised daemon.
fn definition_path() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Some(config) = external_launchd()? {
            return Ok(config.definition);
        }
        plist_path()
    }
    #[cfg(target_os = "linux")]
    {
        Ok(daemon_systemd::unit_path(&home_dir()?))
    }
}

/// The definition currently on disk, including a pre-rename one on macOS.
fn existing_definition_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Some(config) = external_launchd().ok()? {
            return config.definition.exists().then_some(config.definition);
        }
        existing_plist_path()
    }
    #[cfg(target_os = "linux")]
    {
        definition_path().ok().filter(|path| path.exists())
    }
}

/// Read the serve config out of a definition file's text.
fn installed_serve_config(definition_text: &str) -> Option<ServeConfig> {
    #[cfg(target_os = "macos")]
    {
        parse_serve_config(definition_text)
    }
    #[cfg(target_os = "linux")]
    {
        serve_config_from_args(&daemon_systemd::parse_exec_start(definition_text)?)
    }
}

/// argv[0] of the installed definition's serve invocation — the binary the
/// supervisor actually execs. Read back from the file rather than recomputed,
/// so `daemon status` reports ground truth.
fn installed_program_path(definition_text: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(config) = external_launchd().ok()? {
            let arguments = plist_program_arguments(definition_text)?;
            let prefix: Vec<&str> = config.program_prefix.iter().map(String::as_str).collect();
            return arguments
                .strip_prefix(prefix.as_slice())?
                .first()
                .map(|value| value.to_string());
        }
        parse_program_path(definition_text)
    }
    #[cfg(target_os = "linux")]
    {
        daemon_systemd::parse_exec_start(definition_text)?
            .first()
            .cloned()
    }
}

/// The environment the supervised daemon runs with. Shared by both
/// supervisors so a fix to one can never leave the other resolving a different
/// set of harness binaries.
fn daemon_environment(home: &Path, path: &str) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".to_string(), path.to_string()),
        ("HOME".to_string(), home.to_string_lossy().to_string()),
        // bun 1.4.2's shared runtime transpiler cache spins forever at ~100%
        // cpu importing scripts on some fleet machines (t-mv8x77lm-4fl0).
        // every session and sidecar inherits the daemon's env, so disable it
        // for the whole tree here. remove once the fleet is past the broken bun.
        (
            "BUN_RUNTIME_TRANSPILER_CACHE_PATH".to_string(),
            "0".to_string(),
        ),
    ];
    // Propagate a custom state dir so an install under TM_HOME doesn't
    // silently serve a different state than the shell that ran it.
    if let Some(custom) = std::env::var_os("TM_HOME") {
        env.push(("TM_HOME".to_string(), custom.to_string_lossy().to_string()));
    }
    env
}

/// Render and atomically write the definition this platform's supervisor reads.
fn write_definition(
    definition: &Path,
    bin: &Path,
    cfg: &ServeConfig,
    state: &Path,
    home: &Path,
    path: &str,
) -> Result<()> {
    crate::home_layout::prepare_daemon_logs(state)?;
    if let Some(token) = &cfg.token {
        crate::serve::write_serve_token(token)?;
    }
    #[cfg(target_os = "macos")]
    {
        write_atomic(definition, &render_plist(bin, cfg, state, home, path))
    }
    #[cfg(target_os = "linux")]
    {
        write_atomic(
            definition,
            &daemon_systemd::render_unit(
                &serve_argv(bin, cfg),
                home,
                &daemon_environment(home, path),
                &state.join("logs").join(crate::paths::DAEMON_OUT_LOG_FILE),
                &state.join("logs").join(crate::paths::DAEMON_ERR_LOG_FILE),
                THROTTLE_SECS,
                RESTART_SHUTDOWN_SECS,
            ),
        )
    }
}

/// Replace whatever the supervisor is running with the definition on disk.
fn load_definition(definition: &Path, state: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        load_into_launchd(definition, state)
    }
    #[cfg(target_os = "linux")]
    {
        // systemd addresses the unit by name, not by path; the file at
        // `definition` is what the `daemon-reload` inside `load` picks up.
        let _ = definition;
        stop_manual_serve(state)?;
        daemon_systemd::load(RESTART_SHUTDOWN_SECS)
    }
}

/// Point the installed definition at the installed binary without touching any
/// other setting it carries.
fn refresh_installed_definition_program_arguments(installed_binary: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        refresh_installed_plist_program_arguments(installed_binary)
    }
    #[cfg(target_os = "linux")]
    {
        let unit = definition_path()?;
        let text = std::fs::read_to_string(&unit)
            .with_context(|| format!("read daemon unit {}", unit.display()))?;
        let config = installed_serve_config(&text).context("parse daemon serve config")?;
        if let Some(token) = &config.token {
            crate::serve::write_serve_token(token)?;
        }
        let refreshed =
            daemon_systemd::replace_exec_start(&text, &serve_argv(installed_binary, &config))?;
        write_atomic(&unit, &refreshed)?;
        Ok(unit)
    }
}

fn plist_program_arguments_bounds(plist_text: &str) -> Option<(usize, usize)> {
    let key = plist_text.find("<key>ProgramArguments</key>")?;
    let after_key = &plist_text[key..];
    let array = key + after_key.find("<array>")?;
    let start = array + "<array>".len();
    let end = start + plist_text[start..].find("</array>")?;
    Some((start, end))
}

fn plist_program_arguments(plist_text: &str) -> Option<Vec<&str>> {
    let (start, end) = plist_program_arguments_bounds(plist_text)?;
    Some(
        plist_text[start..end]
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("<string>")?
                    .strip_suffix("</string>")
            })
            .collect(),
    )
}

fn launchd_program_arguments(launchctl_text: &str) -> Option<Vec<&str>> {
    let mut lines = launchctl_text.lines();
    while let Some(line) = lines.next() {
        if line.trim() != "arguments = {" {
            continue;
        }
        let mut arguments = Vec::new();
        for argument in lines.by_ref() {
            let argument = argument.trim();
            if argument == "}" {
                return Some(arguments);
            }
            if !argument.is_empty() {
                arguments.push(argument);
            }
        }
    }
    None
}

fn runs_current_serve(arguments: &[&str], installed_binary: &Path) -> bool {
    arguments
        .first()
        .is_some_and(|argument| Path::new(argument) == installed_binary)
        && arguments.get(1).copied() == Some("daemon")
        && arguments.get(2).copied() == Some("serve")
}

fn refresh_plist_program_arguments(
    plist_text: &str,
    installed_binary: &Path,
    config: &ServeConfig,
) -> Result<String> {
    let (start, end) = plist_program_arguments_bounds(plist_text)
        .context("daemon plist is missing its ProgramArguments array")?;
    let mut refreshed = plist_text.to_string();
    refreshed.replace_range(
        start..end,
        &format!("\n{}  ", serve_args_xml(installed_binary, config)),
    );
    Ok(refreshed)
}

fn refresh_installed_plist_program_arguments(installed_binary: &Path) -> Result<PathBuf> {
    let plist = plist_path()?;
    let text = std::fs::read_to_string(&plist)
        .with_context(|| format!("read daemon plist {}", plist.display()))?;
    let config = parse_serve_config(&text).context("parse daemon serve config")?;
    if let Some(token) = &config.token {
        crate::serve::write_serve_token(token)?;
    }
    let refreshed = refresh_plist_program_arguments(&text, installed_binary, &config)?;
    write_atomic(&plist, &refreshed)?;
    Ok(plist)
}

/// argv[0] of the installed plist's serve invocation — the binary launchd
/// actually execs. Read out of the plist rather than recomputed, so `daemon
/// status` reports ground truth: moving off the old shared cargo output path is
/// precisely a change to this string, and a status that recomputed the expected
/// path would report the migration done before launchd agreed.
fn parse_program_path(plist_text: &str) -> Option<String> {
    let vals: Vec<&str> = plist_text
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            t.strip_prefix("<string>")?.strip_suffix("</string>")
        })
        .collect();
    // argv is [binary, "daemon", "serve", …] or the older [binary, "serve", …].
    // the only earlier <string> is the Label.
    let serve = vals.iter().position(|v| *v == "serve")?;
    let bin_idx = if serve >= 1 && vals.get(serve - 1).copied() == Some("daemon") {
        serve.checked_sub(2)?
    } else {
        serve.checked_sub(1)?
    };
    vals.get(bin_idx).map(|s| s.to_string())
}

/// Resolve the serve config to install: each explicit arg wins, else the
/// existing plist's value is preserved, else a default. A non-loopback bind
/// requires a token (auto-minted if still absent).
fn resolve_serve_config(
    port: Option<u16>,
    bind: Option<String>,
    token: Option<String>,
) -> ServeConfig {
    let existing = existing_serve_config();
    let port = port
        .or_else(|| existing.as_ref().map(|e| e.port))
        .unwrap_or(7777);
    let bind = bind
        .or_else(|| existing.as_ref().map(|e| e.bind.clone()))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    // token: explicit > an older definition's argv > the token file; then
    // auto-mint for a network bind.
    let mut token = token
        .or_else(|| existing.and_then(|e| e.token))
        .or_else(|| crate::serve::read_serve_token().ok().flatten());
    if token.is_none() && !is_loopback_bind(&bind) {
        let t = crate::federation::random_hex(32);
        token = Some(t);
    }
    ServeConfig { port, bind, token }
}

/// Copy the running binary into the installed path the plist names. `install`
/// is the bootstrap for that path — `scripts/deploy-daemon.sh` takes over every
/// update after it, but that script can only promote once something is already
/// there to roll back to. The caller has already required a build-eligible
/// binary, so only a clean origin/main build is ever promoted.
///
/// Renaming over the installed path is safe while a daemon executes it: macOS
/// keeps the running image alive on its old inode until the process exits,
/// which is exactly how `deploy-daemon.sh` has always promoted. Re-running
/// `install` from the installed binary is a same-file no-op.
fn promote_installed_binary(running: &Path, installed: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if running == installed {
        return Ok(());
    }
    let dir = installed
        .parent()
        .context("installed binary has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let staged = dir.join(format!(".team-machine-install-{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::fs::copy(running, &staged)
        .with_context(|| format!("copy {} -> {}", running.display(), staged.display()))?;
    let promoted = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", staged.display()))
        // a copy invalidates the ad-hoc signature the same way an scp between
        // machines does, and AMFI kills an invalidly-signed binary at launch.
        // re-sign before anything can exec it.
        .and_then(|()| codesign_stable(&staged))
        .and_then(|()| {
            std::fs::rename(&staged, installed)
                .with_context(|| format!("promote {}", installed.display()))
        });
    if promoted.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    promoted?;
    println!("installed daemon binary at {}", installed.display());
    Ok(())
}

/// Constant code signing identifier. macOS records an unbundled binary's path
/// and code requirement for privacy grants. Keep the installed path fixed and
/// the requirement stable. Keep in step with `sign_identifier` in
/// scripts/deploy/codesign-stable.ts.
const SIGN_IDENTIFIER: &str = "dev.team-machine.cli";
const AGENT_SIGN_IDENTIFIER: &str = "dev.team-machine.agent";

/// Sign so that macOS sees the same program across rebuilds. A plain
/// `codesign --sign -` embeds no requirement, so the system synthesizes one
/// from the cdhash at read time, and the cdhash changes on every build — every
/// deploy looked like a brand new program and re-prompted for every permission.
/// A constant identifier is NOT enough on its own: what decides cdhash
/// substitution is whether a requirement is EMBEDDED, so it has to be declared
/// explicitly with -r. It is then byte-identical across rebuilds and previously
/// granted permissions match. See scripts/deploy/codesign-stable.ts, which does the
/// same thing for the deploy path and carries the full rationale including the
/// security trade this ad-hoc route accepts. Duplicated rather than shelled out
/// to because the installed binary cannot assume the repo is present.
fn codesign_stable(path: &Path) -> Result<()> {
    if cfg!(not(target_os = "macos")) {
        return Ok(());
    }
    let out = Command::new("codesign")
        .args(["--force", "--sign", "-", "--identifier", SIGN_IDENTIFIER])
        .arg(format!("-r=designated => identifier \"{SIGN_IDENTIFIER}\""))
        .arg(path)
        .output()
        .context("run codesign")?;
    if !out.status.success() {
        bail!(
            "codesign failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    verify_stable_requirement(path)
}

/// Assert on the DESIGNATED REQUIREMENT ITSELF, not on whether the binary
/// satisfies it. `codesign --verify -R='identifier "..."'` is the wrong check:
/// a binary signed with the identifier but no embedded requirement has
/// DR=cdhash — the exact bug — and still satisfies the identifier, so that form
/// passes silently. A leading '#' on the printed requirement means nothing is
/// embedded and macOS will synthesize from the cdhash.
fn verify_stable_requirement(path: &Path) -> Result<()> {
    verify_designated_requirement(path, SIGN_IDENTIFIER)
}

pub(crate) fn verify_designated_requirement(path: &Path, identifier: &str) -> Result<()> {
    let expected = format!("designated => identifier \"{identifier}\"");
    let out = Command::new("codesign")
        .args(["-d", "-r-"])
        .arg(path)
        .output()
        .context("read designated requirement")?;
    // codesign writes the requirement to stderr on some releases and stdout on
    // others, so scan both rather than betting on one.
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let actual = text
        .lines()
        .map(str::trim)
        .rfind(|line| line.contains("designated =>"))
        .unwrap_or("<none>")
        .to_string();
    if actual != expected {
        bail!(
            "{} has the wrong designated requirement:\n  expected: {expected}\n  actual:   {actual}\n  \
             (a leading '#' means no requirement is embedded, so macOS will \
             synthesize one from the cdhash and re-prompt on every rebuild)",
            path.display()
        );
    }
    Ok(())
}

fn codesign_peer_agent(path: &Path) -> Result<()> {
    if cfg!(not(target_os = "macos")) {
        return Ok(());
    }
    let out = Command::new("codesign")
        .args([
            "--force",
            "--sign",
            "-",
            "--pagesize",
            "16384",
            "--identifier",
            AGENT_SIGN_IDENTIFIER,
        ])
        .arg(format!(
            "-r=designated => identifier \"{AGENT_SIGN_IDENTIFIER}\""
        ))
        .arg(path)
        .output()
        .context("sign peer agent binary")?;
    if !out.status.success() {
        bail!(
            "codesign failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let verify = Command::new("codesign")
        .arg("--verify")
        .arg(path)
        .output()
        .context("verify peer agent signature")?;
    if !verify.status.success() {
        bail!(
            "codesign verification failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&verify.stderr).trim()
        );
    }
    verify_designated_requirement(path, AGENT_SIGN_IDENTIFIER)
}

#[cfg(target_os = "macos")]
pub(crate) fn prepare_release_agent(executable: &Path) -> Result<()> {
    let Some(tag) = option_env!("TM_RELEASE_TAG") else {
        return Ok(());
    };
    if executable.file_name() == Some(std::ffi::OsStr::new("tm-agent")) {
        return Ok(());
    }

    let agent = executable.with_file_name("tm-agent");
    let receipt = executable.with_file_name("tm-agent.release");
    if agent.is_file() && std::fs::read_to_string(&receipt).ok().as_deref() == Some(tag) {
        return Ok(());
    }

    let parent = executable
        .parent()
        .context("find installed Team Machine directory")?;
    let staged = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::copy(executable, staged.path()).context("stage daemon data executable")?;
    codesign_peer_agent(staged.path())?;
    staged
        .persist(&agent)
        .context("install daemon data executable")?;
    crate::paths::atomic_write_private(&receipt, tag.as_bytes())?;
    Ok(())
}

fn unsigned_peer_agent_sha256(path: &Path) -> Result<String> {
    let directory = tempfile::tempdir().context("create temporary peer agent hash copy")?;
    let normalized = directory.path().join("tm-agent");
    std::fs::copy(path, &normalized).with_context(|| format!("copy {}", path.display()))?;
    let output = Command::new("codesign")
        .arg("--remove-signature")
        .arg(&normalized)
        .output()
        .context("remove peer agent signature from hash copy")?;
    if !output.status.success() {
        bail!(
            "could not normalize peer agent {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut bytes = std::fs::read(&normalized)
        .with_context(|| format!("read normalized {}", normalized.display()))?;
    zero_linkedit_vmsize(&mut bytes).with_context(|| format!("normalize {}", path.display()))?;
    Ok(crate::federation::sha256_hex(&bytes))
}

/// `codesign --remove-signature` leaves a host-dependent `__LINKEDIT`
/// vmsize (macOS 26 keeps the signed page rounding, macOS 27 shrinks it) and
/// nothing else differs, so the agent identity digest ignores that one field.
/// Every other byte, including all code and data, still counts.
fn zero_linkedit_vmsize(bytes: &mut [u8]) -> Result<()> {
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_SEGMENT_64: u32 = 0x19;
    const HEADER_LEN: usize = 32;
    let word = |bytes: &[u8], at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    if word(bytes, 0) != Some(MH_MAGIC_64) {
        bail!("peer agent is not a thin 64-bit little-endian Mach-O");
    }
    let ncmds = word(bytes, 16).context("truncated Mach-O header")?;
    let mut at = HEADER_LEN;
    for _ in 0..ncmds {
        let cmd = word(bytes, at).context("truncated Mach-O load command")?;
        let size = word(bytes, at + 4).context("truncated Mach-O load command")? as usize;
        if size < 8 {
            bail!("malformed Mach-O load command size {size}");
        }
        if cmd == LC_SEGMENT_64 {
            let name = bytes
                .get(at + 8..at + 24)
                .context("truncated Mach-O segment command")?;
            if name.starts_with(b"__LINKEDIT\0") {
                bytes
                    .get_mut(at + 32..at + 40)
                    .context("truncated Mach-O segment command")?
                    .fill(0);
                return Ok(());
            }
        }
        at += size;
    }
    bail!("peer agent has no __LINKEDIT segment")
}

fn verified_peer_agent_sha256(path: &Path) -> Result<String> {
    let verify = Command::new("codesign")
        .arg("--verify")
        .arg(path)
        .output()
        .context("verify installed peer agent signature")?;
    if !verify.status.success() {
        bail!(
            "peer agent signature verification failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&verify.stderr).trim()
        );
    }
    verify_designated_requirement(path, AGENT_SIGN_IDENTIFIER)?;
    unsigned_peer_agent_sha256(path)
}

pub(crate) fn peer_agent_sha256(bytes: &[u8]) -> Result<Option<String>> {
    if cfg!(not(target_os = "macos")) {
        return Ok(None);
    }
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().context("create temporary peer agent candidate")?;
    let candidate = directory.path().join("tm-agent");
    std::fs::write(&candidate, bytes).with_context(|| format!("write {}", candidate.display()))?;
    std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", candidate.display()))?;
    codesign_peer_agent(&candidate)?;
    Ok(Some(verified_peer_agent_sha256(&candidate)?))
}

pub(crate) fn installed_peer_agent_sha256() -> Result<Option<String>> {
    if cfg!(not(target_os = "macos")) {
        return Ok(None);
    }
    let daemon = std::env::current_exe()
        .context("resolve installed daemon executable")?
        .canonicalize()
        .context("canonicalize installed daemon executable")?;
    let agent = daemon.with_file_name("tm-agent");
    match regular_peer_binary_metadata(&agent)? {
        Some(_) => Ok(Some(verified_peer_agent_sha256(&agent)?)),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PeerUpgradeState {
    pub schema_version: u32,
    pub transition_id: String,
    pub phase: String,
    pub expected_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_agent_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_git_sha: Option<String>,
    #[serde(default)]
    candidate_can_inherit: bool,
    pub previous_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_agent_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_agent_original_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_agent_existed: Option<bool>,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) struct StagedPeerUpdate {
    pub path: PathBuf,
    pub helper_pid: u32,
    pub sha256: String,
    pub previous_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PeerUpdateTransferState {
    transfer_id: String,
    sha256: String,
    bytes: u64,
    git_sha: String,
    runtime_sha256: String,
    runtime_bytes: u64,
    binary_received: u64,
    runtime_received: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerUpdateTransferProgress {
    pub binary_received: u64,
    pub runtime_received: u64,
}

fn peer_update_transfer_paths() -> Result<(PathBuf, PathBuf, PathBuf)> {
    let state_dir = crate::paths::state_dir()?;
    Ok((
        state_dir.join(PEER_UPDATE_TRANSFER_STATE_FILE),
        state_dir.join(PEER_UPDATE_TRANSFER_BINARY_FILE),
        state_dir.join(PEER_UPDATE_TRANSFER_RUNTIME_FILE),
    ))
}

fn validate_peer_update_transfer_id(transfer_id: &str) -> Result<()> {
    if transfer_id.len() != 32
        || !transfer_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        bail!("peer update transfer id must be 32 lowercase hexadecimal characters");
    }
    Ok(())
}

fn load_peer_update_transfer(path: &Path) -> Result<PeerUpdateTransferState> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

pub(crate) fn start_peer_update_transfer(
    transfer_id: &str,
    sha256: &str,
    bytes: u64,
    git_sha: &str,
    runtime_sha256: &str,
    runtime_bytes: u64,
) -> Result<PeerUpdateTransferProgress> {
    validate_peer_update_transfer_id(transfer_id)?;
    if bytes == 0 || runtime_bytes == 0 {
        bail!("peer update artifacts must not be empty");
    }
    let max_bytes = 128 * 1024 * 1024;
    if bytes > max_bytes || runtime_bytes > max_bytes {
        bail!("peer update artifact exceeds the 128 MiB transfer limit");
    }
    for (label, sha) in [("binary", sha256), ("runtime", runtime_sha256)] {
        if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("peer update {label} sha256 must be 64 hexadecimal characters");
        }
    }
    if git_sha.trim().is_empty() {
        bail!("peer update git sha must not be empty");
    }

    let (state_path, binary_path, runtime_path) = peer_update_transfer_paths()?;
    match std::fs::symlink_metadata(&state_path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            if let Ok(state) = load_peer_update_transfer(&state_path)
                && state.transfer_id == transfer_id
                && state.sha256.eq_ignore_ascii_case(sha256)
                && state.bytes == bytes
                && state.git_sha == git_sha
                && state.runtime_sha256.eq_ignore_ascii_case(runtime_sha256)
                && state.runtime_bytes == runtime_bytes
            {
                for (path, received, expected) in [
                    (&binary_path, state.binary_received, state.bytes),
                    (&runtime_path, state.runtime_received, state.runtime_bytes),
                ] {
                    let metadata = std::fs::symlink_metadata(path)
                        .with_context(|| format!("inspect {}", path.display()))?;
                    if !metadata.file_type().is_file() {
                        bail!(
                            "peer update transfer path is not a regular file: {}",
                            path.display()
                        );
                    }
                    if received > expected || metadata.len() < received {
                        bail!(
                            "peer update transfer file length {} is behind journal offset {received}",
                            metadata.len()
                        );
                    }
                    if metadata.len() > expected {
                        bail!(
                            "peer update transfer file length {} exceeds declared length {expected}",
                            metadata.len()
                        );
                    }
                    if metadata.len() > received {
                        let file = std::fs::OpenOptions::new()
                            .write(true)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(path)
                            .with_context(|| format!("open {}", path.display()))?;
                        file.set_len(received)
                            .with_context(|| format!("truncate {}", path.display()))?;
                        file.sync_data()
                            .with_context(|| format!("sync {}", path.display()))?;
                    }
                }
                return Ok(PeerUpdateTransferProgress {
                    binary_received: state.binary_received,
                    runtime_received: state.runtime_received,
                });
            }
        }
        Ok(_) => bail!(
            "peer update transfer path is not a regular file: {}",
            state_path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {}", state_path.display()));
        }
    }
    for path in [&state_path, &binary_path, &runtime_path] {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() => {
                std::fs::remove_file(path)
                    .with_context(|| format!("remove prior {}", path.display()))?;
            }
            Ok(_) => bail!(
                "peer update transfer path is not a regular file: {}",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", path.display()));
            }
        }
    }
    for path in [&binary_path, &runtime_path] {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .with_context(|| format!("create {}", path.display()))?;
    }
    write_atomic(
        &state_path,
        &serde_json::to_string_pretty(&PeerUpdateTransferState {
            transfer_id: transfer_id.to_string(),
            sha256: sha256.to_string(),
            bytes,
            git_sha: git_sha.to_string(),
            runtime_sha256: runtime_sha256.to_string(),
            runtime_bytes,
            binary_received: 0,
            runtime_received: 0,
        })
        .context("encode peer update transfer")?,
    )?;
    Ok(PeerUpdateTransferProgress {
        binary_received: 0,
        runtime_received: 0,
    })
}

pub(crate) fn append_peer_update_transfer(
    transfer_id: &str,
    artifact: crate::federation::PeerUpdateArtifact,
    offset: u64,
    chunk: &[u8],
) -> Result<u64> {
    validate_peer_update_transfer_id(transfer_id)?;
    let (state_path, binary_path, runtime_path) = peer_update_transfer_paths()?;
    let mut state = load_peer_update_transfer(&state_path)?;
    if state.transfer_id != transfer_id {
        bail!("peer update chunk does not belong to the active transfer");
    }
    let (path, expected_bytes, received) = match artifact {
        crate::federation::PeerUpdateArtifact::Binary => {
            (&binary_path, state.bytes, &mut state.binary_received)
        }
        crate::federation::PeerUpdateArtifact::Runtime => (
            &runtime_path,
            state.runtime_bytes,
            &mut state.runtime_received,
        ),
    };
    if chunk.is_empty() || chunk.len() > PEER_UPDATE_CHUNK_BYTES {
        bail!("peer update chunk must contain 1..={PEER_UPDATE_CHUNK_BYTES} bytes");
    }
    let chunk_bytes = u64::try_from(chunk.len()).context("peer update chunk length overflow")?;
    let next_offset = offset
        .checked_add(chunk_bytes)
        .context("peer update chunk offset overflow")?;
    if next_offset > expected_bytes {
        bail!("peer update chunk exceeds the declared artifact length");
    }
    let actual_bytes = std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .len();
    if actual_bytes != *received {
        bail!(
            "peer update transfer file length {actual_bytes} does not match journal offset {received}"
        );
    }
    if offset < *received {
        if next_offset > *received {
            bail!(
                "peer update chunk overlaps received offset {} without being fully committed",
                *received
            );
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        file.seek(SeekFrom::Start(offset))
            .with_context(|| format!("seek {}", path.display()))?;
        let mut existing = vec![0; chunk.len()];
        file.read_exact(&mut existing)
            .with_context(|| format!("read {}", path.display()))?;
        if existing != chunk {
            bail!("peer update retried chunk does not match committed bytes");
        }
        return Ok(next_offset);
    }
    if offset > *received {
        bail!("peer update chunk offset {offset} does not match received offset {received}");
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    file.write_all(chunk)
        .with_context(|| format!("append {}", path.display()))?;
    file.sync_data()
        .with_context(|| format!("sync {}", path.display()))?;
    *received = next_offset;
    write_atomic(
        &state_path,
        &serde_json::to_string_pretty(&state).context("encode peer update transfer")?,
    )?;
    Ok(next_offset)
}

pub(crate) fn install_peer_update_from_coordinator(
    transfer_id: &str,
    sha256: &str,
    bytes: u64,
    git_sha: &str,
    runtime_sha256: &str,
    runtime_bytes: u64,
) -> Result<StagedPeerUpdate> {
    let progress = start_peer_update_transfer(
        transfer_id,
        sha256,
        bytes,
        git_sha,
        runtime_sha256,
        runtime_bytes,
    )?;
    let machine_id =
        crate::machine::this_machine_id().context("machine identity is unavailable")?;
    let network =
        crate::federation::Network::load()?.context("peer update requires a paired coordinator")?;
    let client = crate::commands::federated::DaemonClient::from_network(&network)?;
    let deadline = Instant::now() + Duration::from_secs(300);
    for (artifact, artifact_name, total, mut offset) in [
        (
            crate::federation::PeerUpdateArtifact::Binary,
            "binary",
            bytes,
            progress.binary_received,
        ),
        (
            crate::federation::PeerUpdateArtifact::Runtime,
            "runtime",
            runtime_bytes,
            progress.runtime_received,
        ),
    ] {
        while offset < total {
            let end = offset
                .saturating_add(PEER_UPDATE_CHUNK_BYTES as u64)
                .min(total)
                - 1;
            let path =
                format!("/api/machines/{machine_id}/update-artifact/{transfer_id}/{artifact_name}");
            let chunk = loop {
                match client.get_bytes_range(&path, offset, end, total) {
                    Ok(chunk) => break chunk,
                    Err(error)
                        if error.downcast_ref::<reqwest::Error>().is_some()
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("download peer update {artifact_name} range {offset}-{end}")
                        });
                    }
                }
            };
            offset = append_peer_update_transfer(transfer_id, artifact, offset, &chunk)?;
        }
    }
    finish_peer_update_transfer(transfer_id)
}

pub(crate) fn finish_peer_update_transfer(transfer_id: &str) -> Result<StagedPeerUpdate> {
    validate_peer_update_transfer_id(transfer_id)?;
    let (state_path, binary_path, runtime_path) = peer_update_transfer_paths()?;
    let state = load_peer_update_transfer(&state_path)?;
    if state.transfer_id != transfer_id {
        bail!("peer update finish does not belong to the active transfer");
    }
    if state.binary_received != state.bytes || state.runtime_received != state.runtime_bytes {
        bail!(
            "peer update transfer is incomplete: binary {}/{}, runtime {}/{}",
            state.binary_received,
            state.bytes,
            state.runtime_received,
            state.runtime_bytes
        );
    }
    let bytes =
        std::fs::read(&binary_path).with_context(|| format!("read {}", binary_path.display()))?;
    let runtime_bytes =
        std::fs::read(&runtime_path).with_context(|| format!("read {}", runtime_path.display()))?;
    let binary_sha256 = crate::federation::sha256_hex(&bytes);
    if !binary_sha256.eq_ignore_ascii_case(&state.sha256) {
        bail!(
            "peer update binary sha256 mismatch: expected {}, got {binary_sha256}",
            state.sha256
        );
    }
    let actual_runtime_sha256 = crate::federation::sha256_hex(&runtime_bytes);
    if !actual_runtime_sha256.eq_ignore_ascii_case(&state.runtime_sha256) {
        bail!(
            "peer update runtime sha256 mismatch: expected {}, got {actual_runtime_sha256}",
            state.runtime_sha256
        );
    }
    for path in [&state_path, &binary_path, &runtime_path] {
        std::fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    }
    stage_peer_update(
        &bytes,
        &state.sha256,
        &state.git_sha,
        &runtime_bytes,
        &state.runtime_sha256,
    )
}

fn peer_upgrade_state_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join(PEER_UPGRADE_STATE_FILE))
}

fn load_peer_upgrade_state_at(path: &Path) -> Result<Option<PeerUpgradeState>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    let schema = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .context("peer upgrade state is missing schema_version")?;
    if schema != u64::from(PEER_UPGRADE_STATE_SCHEMA) {
        bail!(
            "peer upgrade state schema {schema} is unsupported; this binary supports schema {PEER_UPGRADE_STATE_SCHEMA}"
        );
    }
    serde_json::from_value(value)
        .with_context(|| format!("decode {}", path.display()))
        .map(Some)
}

pub(crate) fn peer_upgrade_state() -> Result<Option<PeerUpgradeState>> {
    load_peer_upgrade_state_at(&peer_upgrade_state_path()?)
}

fn write_peer_upgrade_state(state: &PeerUpgradeState) -> Result<()> {
    let path = peer_upgrade_state_path()?;
    let text = serde_json::to_string_pretty(state).context("encode peer upgrade state")?;
    write_atomic(&path, &text)
}

fn update_peer_upgrade_state(
    state: &mut PeerUpgradeState,
    phase: &str,
    error: Option<String>,
) -> Result<()> {
    state.phase = phase.to_string();
    state.error = error;
    state.updated_at_ms = crate::session::now_ms();
    write_peer_upgrade_state(state)
}

pub(crate) fn layout_rollback_armed() -> Result<bool> {
    let installed = crate::paths::installed_binary()?;
    let (_, peer_rollback) = peer_update_paths(&installed)?;
    for path in [installed.with_extension("rollback"), peer_rollback] {
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
        }
    }
    Ok(false)
}

fn peer_update_paths(current: &Path) -> Result<(PathBuf, PathBuf)> {
    let parent = current
        .parent()
        .context("installed daemon binary has no parent directory")?;
    let name = current
        .file_name()
        .and_then(|name| name.to_str())
        .context("installed daemon binary name is not valid UTF-8")?;
    Ok((
        parent.join(format!(".{name}.peer-next")),
        parent.join(format!(".{name}.peer-rollback")),
    ))
}

#[derive(Debug)]
struct PeerAgentUpdatePaths {
    current: PathBuf,
    candidate: PathBuf,
    rollback: PathBuf,
    restore: PathBuf,
}

fn peer_agent_update_paths(current: &Path) -> Result<PeerAgentUpdatePaths> {
    let agent = current.with_file_name("tm-agent");
    let (candidate, rollback) = peer_update_paths(&agent)?;
    let restore = agent
        .parent()
        .context("installed agent binary has no parent directory")?
        .join(".tm-agent.peer-restore");
    Ok(PeerAgentUpdatePaths {
        current: agent,
        candidate,
        rollback,
        restore,
    })
}

fn regular_peer_binary_metadata(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(Some(metadata)),
        Ok(_) => bail!("peer binary path is not a regular file: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn peer_update_entry_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn write_peer_candidate(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("write {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("sync {}", path.display()))?;
    Ok(())
}

fn peer_binary_sha256(path: &Path) -> Result<String> {
    regular_peer_binary_metadata(path)?
        .with_context(|| format!("peer binary is missing: {}", path.display()))?;
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(crate::federation::sha256_hex(&bytes))
}

fn restore_peer_agent(paths: &PeerAgentUpdatePaths, state: &PeerUpgradeState) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if state.previous_agent_existed == Some(true) {
        state
            .previous_agent_original_sha256
            .as_deref()
            .context("peer update journal is missing the original agent hash")?;
        let expected = state
            .previous_agent_sha256
            .as_deref()
            .context("peer update journal is missing the previous agent hash")?;
        let restored = peer_binary_sha256(&paths.rollback)?;
        if !restored.eq_ignore_ascii_case(expected) {
            bail!("rollback agent sha256 mismatch: expected {expected}, got {restored}");
        }
        if !peer_update_entry_exists(&paths.restore)? {
            std::fs::copy(&paths.rollback, &paths.restore).with_context(|| {
                format!(
                    "copy {} -> {}",
                    paths.rollback.display(),
                    paths.restore.display()
                )
            })?;
            std::fs::set_permissions(&paths.restore, std::fs::Permissions::from_mode(0o755))
                .with_context(|| format!("chmod {}", paths.restore.display()))?;
        }
        let restored_copy = peer_binary_sha256(&paths.restore)?;
        if !restored_copy.eq_ignore_ascii_case(expected) {
            bail!(
                "staged rollback agent sha256 mismatch: expected {expected}, got {restored_copy}"
            );
        }
        regular_peer_binary_metadata(&paths.current)?;
        std::fs::rename(&paths.restore, &paths.current)
            .with_context(|| format!("restore {}", paths.current.display()))?;
    } else if state.previous_agent_existed == Some(false) {
        if state.previous_agent_sha256.is_some() || state.previous_agent_original_sha256.is_some() {
            bail!("peer update journal has an agent hash without a prior agent");
        }
        if regular_peer_binary_metadata(&paths.rollback)?.is_some() {
            bail!("unexpected agent rollback exists for a previously absent agent");
        }
        if regular_peer_binary_metadata(&paths.current)?.is_some() {
            std::fs::remove_file(&paths.current)
                .with_context(|| format!("remove {}", paths.current.display()))?;
        }
    } else if state.previous_agent_sha256.is_some()
        || state.previous_agent_original_sha256.is_some()
    {
        bail!("peer update journal has an agent hash without its prior-existence marker");
    }
    Ok(())
}

fn promote_peer_update_pair(
    current: &Path,
    candidate: &Path,
    agent: Option<&PeerAgentUpdatePaths>,
    state: &PeerUpgradeState,
) -> Result<()> {
    if let Some(agent) = agent {
        std::fs::rename(&agent.candidate, &agent.current)
            .with_context(|| format!("replace {}", agent.current.display()))?;
    }
    if let Err(error) = std::fs::rename(candidate, current) {
        if let Some(agent) = agent
            && let Err(rollback_error) = restore_peer_agent(agent, state)
        {
            return Err(error).with_context(|| {
                format!("restore promoted agent after daemon promotion failed: {rollback_error:#}")
            });
        }
        return Err(error).with_context(|| format!("replace {}", current.display()));
    }
    Ok(())
}

fn available_space_bytes(path: &Path) -> Result<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("filesystem path contains a NUL byte: {}", path.display()))?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let result = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("read available filesystem space");
    }
    let stats = unsafe { stats.assume_init() };
    // f_bavail is u32 on macos and u64 on linux.
    #[allow(clippy::useless_conversion)]
    let available_blocks = u64::from(stats.f_bavail);
    Ok(available_blocks.saturating_mul(stats.f_frsize))
}

fn required_peer_update_space(
    candidate_bytes: u64,
    current_bytes: u64,
    agent_candidate_bytes: u64,
    current_agent_bytes: u64,
    runtime_bytes: u64,
) -> u64 {
    // candidate and rollback both exist before promotion. The runtime has a
    // staged and final copy during its atomic install. Leave room for
    // codesign's rewrite of each binary plus the journal and filesystem churn.
    candidate_bytes
        .saturating_mul(2)
        .saturating_add(current_bytes.saturating_mul(2))
        .saturating_add(agent_candidate_bytes.saturating_mul(2))
        .saturating_add(current_agent_bytes.saturating_mul(2))
        .saturating_add(runtime_bytes.saturating_mul(2))
        .saturating_add(PEER_UPDATE_SPACE_RESERVE_BYTES)
}

fn native_macho_arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "aarch64" => Some("arm64"),
        "x86_64" => Some("x86_64"),
        _ => None,
    }
}

fn verify_candidate_native_target(bytes: &[u8]) -> Result<()> {
    if let Some(refusal) = crate::federation::peer_target_refusal(
        Some(crate::federation::native_target_os()),
        Some(crate::federation::native_target_arch()),
        crate::federation::executable_target_os(bytes),
        crate::federation::executable_target_arch(bytes),
    ) {
        bail!("peer update refused before staging: {refusal}");
    }
    Ok(())
}

fn verify_candidate_architecture(candidate: &Path) -> Result<()> {
    if cfg!(not(target_os = "macos")) {
        return Ok(());
    }
    let expected = native_macho_arch().context("unsupported native macOS architecture")?;
    let output = Command::new("lipo")
        .args(["-archs"])
        .arg(candidate)
        .output()
        .context("inspect candidate architecture")?;
    if !output.status.success() {
        bail!(
            "could not inspect candidate architecture for {}: {}",
            candidate.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let architectures = String::from_utf8_lossy(&output.stdout);
    if !architectures
        .split_whitespace()
        .any(|arch| arch == expected)
    {
        bail!(
            "candidate {} does not contain the native {expected} architecture: {}",
            candidate.display(),
            architectures.trim()
        );
    }
    Ok(())
}

fn run_daemon_check(candidate: &Path, expected_git_sha: Option<&str>) -> Result<bool> {
    let mut command = Command::new(candidate);
    command.arg("daemon").arg("check");
    command.env(REPORT_LISTENER_HANDOFF, "1");
    if let Some(expected) = expected_git_sha {
        command.arg("--expected-sha").arg(expected);
    }
    for key in ["TM_SESSION", "TM_TOKEN", "TM_ROLE", "TM_ROLE_TOKEN"] {
        command.env_remove(key);
    }
    let output = command
        .output()
        .with_context(|| format!("execute candidate {}", candidate.display()))?;
    if !output.status.success() {
        bail!(
            "candidate check failed for {}: {}{}",
            candidate.display(),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == LISTENER_HANDOFF_SUPPORTED))
}

pub(crate) fn stage_peer_update(
    bytes: &[u8],
    expected_sha256: &str,
    expected_git_sha: &str,
    runtime_bytes: &[u8],
    runtime_sha256: &str,
) -> Result<StagedPeerUpdate> {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};

    verify_candidate_native_target(bytes)?;
    validate_restartable()?;
    let preflight = promotion_preflight()?;
    if preflight.mode == PromotionMode::LocalInstallRequired {
        bail!(
            "peer update refused before staging: this launchd job has a managed LWCR, and the update helper cannot refresh its GUI-domain registration. Run `tm daemon install` from a fresh local Terminal session"
        );
    }
    let actual = crate::federation::sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected_sha256.trim()) {
        bail!(
            "update binary sha256 mismatch: expected {}, got {actual}",
            expected_sha256.trim()
        );
    }

    let current = crate::tcc::cli_executable()
        .context("resolve current Team Machine binary")?
        .canonicalize()
        .context("canonicalize current Team Machine binary")?;
    let installed = crate::paths::installed_binary()?
        .canonicalize()
        .context("canonicalize installed Team Machine binary")?;
    if current != installed {
        bail!(
            "peer update must run from the installed daemon binary {}; current process is {}",
            installed.display(),
            current.display()
        );
    }
    let (candidate, rollback) = peer_update_paths(&current)?;
    let agent_paths = cfg!(target_os = "macos")
        .then(|| peer_agent_update_paths(&current))
        .transpose()?;
    let current_agent = agent_paths
        .as_ref()
        .map(|paths| regular_peer_binary_metadata(&paths.current))
        .transpose()?
        .flatten();
    let previous_agent_original_sha256 = agent_paths
        .as_ref()
        .filter(|_| current_agent.is_some())
        .map(|paths| peer_binary_sha256(&paths.current))
        .transpose()?;
    let mut recovery_paths = vec![candidate.as_path(), rollback.as_path()];
    if let Some(paths) = &agent_paths {
        recovery_paths.extend([
            paths.candidate.as_path(),
            paths.rollback.as_path(),
            paths.restore.as_path(),
        ]);
    }
    for path in recovery_paths {
        if peer_update_entry_exists(path)? {
            bail!(
                "peer update recovery files already exist; inspect {} before retrying",
                peer_upgrade_state_path()?.display()
            );
        }
    }

    let metadata =
        std::fs::metadata(&current).with_context(|| format!("stat {}", current.display()))?;
    let permissions = metadata.permissions();
    let required_space = required_peer_update_space(
        bytes.len() as u64,
        metadata.len(),
        if agent_paths.is_some() {
            bytes.len() as u64
        } else {
            0
        },
        current_agent.as_ref().map_or(0, std::fs::Metadata::len),
        runtime_bytes.len() as u64,
    );
    let available_space = available_space_bytes(
        current
            .parent()
            .context("installed daemon binary has no parent directory")?,
    )?;
    if available_space < required_space {
        bail!(
            "peer update needs {} bytes free beside the installed binary but only {} are available; current daemon was not changed",
            required_space,
            available_space
        );
    }
    if let Err(error) = write_peer_candidate(&candidate, bytes, permissions.mode()) {
        let _ = std::fs::remove_file(&candidate);
        return Err(error);
    }
    // The candidate check executes the candidate's own `daemon check`, which
    // requires the supplied writer runtime beside the candidate. Install it
    // before the check so a cold peer without this build's runtime can still
    // verify the candidate.
    if let Err(error) = crate::commands::cloud_writer::install_transferred_runtime(
        &candidate,
        expected_git_sha,
        runtime_bytes,
        runtime_sha256,
    ) {
        let _ = std::fs::remove_file(&candidate);
        return Err(error).context("install transferred cloud writer runtime");
    }
    let prepared = std::fs::set_permissions(
        &candidate,
        std::fs::Permissions::from_mode(permissions.mode()),
    )
    .with_context(|| format!("chmod {}", candidate.display()))
    .and_then(|()| verify_candidate_architecture(&candidate))
    .and_then(|()| codesign_stable(&candidate))
    .and_then(|()| run_daemon_check(&candidate, Some(expected_git_sha)));
    let candidate_can_inherit = match prepared {
        Ok(supported) => supported,
        Err(error) => {
            let _ = std::fs::remove_file(&candidate);
            return Err(error);
        }
    };
    if let Some(paths) = &agent_paths {
        let prepared_agent = write_peer_candidate(&paths.candidate, bytes, 0o755)
            .and_then(|()| {
                std::fs::set_permissions(&paths.candidate, std::fs::Permissions::from_mode(0o755))
                    .with_context(|| format!("chmod {}", paths.candidate.display()))
            })
            .and_then(|()| codesign_peer_agent(&paths.candidate));
        if let Err(error) = prepared_agent {
            let _ = std::fs::remove_file(&candidate);
            let _ = std::fs::remove_file(&paths.candidate);
            let _ = std::fs::remove_file(&paths.restore);
            return Err(error).context("prepare signed peer agent");
        }
    }
    let expected_agent_sha256 = agent_paths
        .as_ref()
        .map(|paths| verified_peer_agent_sha256(&paths.candidate))
        .transpose();
    let expected_agent_sha256 = match expected_agent_sha256 {
        Ok(hash) => hash,
        Err(error) => {
            let _ = std::fs::remove_file(&candidate);
            if let Some(paths) = &agent_paths {
                let _ = std::fs::remove_file(&paths.candidate);
                let _ = std::fs::remove_file(&paths.restore);
            }
            return Err(error);
        }
    };
    let candidate_sha256 =
        match std::fs::read(&candidate).with_context(|| format!("read {}", candidate.display())) {
            Ok(bytes) => crate::federation::sha256_hex(&bytes),
            Err(error) => {
                let _ = std::fs::remove_file(&candidate);
                if let Some(paths) = &agent_paths {
                    let _ = std::fs::remove_file(&paths.candidate);
                }
                return Err(error);
            }
        };

    if let Err(error) = std::fs::copy(&current, &rollback) {
        let _ = std::fs::remove_file(&candidate);
        let _ = std::fs::remove_file(&rollback);
        if let Some(paths) = &agent_paths {
            let _ = std::fs::remove_file(&paths.candidate);
            let _ = std::fs::remove_file(&paths.restore);
        }
        return Err(error)
            .with_context(|| format!("copy {} -> {}", current.display(), rollback.display()));
    }
    let rollback_ready = std::fs::set_permissions(
        &rollback,
        std::fs::Permissions::from_mode(permissions.mode()),
    )
    .with_context(|| format!("chmod {}", rollback.display()))
    .and_then(|()| codesign_stable(&rollback));
    if let Err(error) = rollback_ready {
        let _ = std::fs::remove_file(&candidate);
        let _ = std::fs::remove_file(&rollback);
        if let Some(paths) = &agent_paths {
            let _ = std::fs::remove_file(&paths.candidate);
            let _ = std::fs::remove_file(&paths.restore);
        }
        return Err(error);
    }
    let previous_sha256 = crate::federation::sha256_hex(
        &std::fs::read(&rollback).with_context(|| format!("read {}", rollback.display()))?,
    );
    let previous_agent_sha256 = if let Some(paths) = &agent_paths {
        if current_agent.is_some() {
            let backup = std::fs::copy(&paths.current, &paths.rollback).with_context(|| {
                format!(
                    "copy {} -> {}",
                    paths.current.display(),
                    paths.rollback.display()
                )
            });
            if let Err(error) = backup {
                let _ = std::fs::remove_file(&candidate);
                let _ = std::fs::remove_file(&rollback);
                let _ = std::fs::remove_file(&paths.candidate);
                let _ = std::fs::remove_file(&paths.rollback);
                let _ = std::fs::remove_file(&paths.restore);
                return Err(error);
            }
            let rollback_agent_ready =
                std::fs::set_permissions(&paths.rollback, std::fs::Permissions::from_mode(0o755))
                    .with_context(|| format!("chmod {}", paths.rollback.display()))
                    .and_then(|()| codesign_peer_agent(&paths.rollback));
            if let Err(error) = rollback_agent_ready {
                let _ = std::fs::remove_file(&candidate);
                let _ = std::fs::remove_file(&rollback);
                let _ = std::fs::remove_file(&paths.candidate);
                let _ = std::fs::remove_file(&paths.rollback);
                let _ = std::fs::remove_file(&paths.restore);
                return Err(error).context("prepare signed peer agent rollback");
            }
            match peer_binary_sha256(&paths.rollback) {
                Ok(sha256) => Some(sha256),
                Err(error) => {
                    let _ = std::fs::remove_file(&candidate);
                    let _ = std::fs::remove_file(&rollback);
                    let _ = std::fs::remove_file(&paths.candidate);
                    let _ = std::fs::remove_file(&paths.rollback);
                    return Err(error);
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    // Re-verify the runtime installed before the candidate check above; this
    // is a no-op when it is still in place with the expected hash.
    if let Err(error) = crate::commands::cloud_writer::install_transferred_runtime(
        &candidate,
        expected_git_sha,
        runtime_bytes,
        runtime_sha256,
    ) {
        let _ = std::fs::remove_file(&candidate);
        let _ = std::fs::remove_file(&rollback);
        if let Some(paths) = &agent_paths {
            let _ = std::fs::remove_file(&paths.candidate);
            let _ = std::fs::remove_file(&paths.rollback);
            let _ = std::fs::remove_file(&paths.restore);
        }
        return Err(error).context("install transferred cloud writer runtime");
    }
    let mut state = PeerUpgradeState {
        schema_version: PEER_UPGRADE_STATE_SCHEMA,
        transition_id: candidate_sha256.clone(),
        phase: "staged".to_string(),
        expected_sha256: candidate_sha256.clone(),
        expected_agent_sha256,
        expected_git_sha: Some(expected_git_sha.to_string()),
        candidate_can_inherit,
        previous_sha256: previous_sha256.clone(),
        previous_agent_sha256,
        previous_agent_original_sha256,
        previous_agent_existed: agent_paths.as_ref().map(|_| current_agent.is_some()),
        updated_at_ms: crate::session::now_ms(),
        error: None,
    };
    if let Err(error) = write_peer_upgrade_state(&state) {
        let _ = std::fs::remove_file(&candidate);
        let _ = std::fs::remove_file(&rollback);
        if let Some(paths) = &agent_paths {
            let _ = std::fs::remove_file(&paths.candidate);
            let _ = std::fs::remove_file(&paths.rollback);
            let _ = std::fs::remove_file(&paths.restore);
        }
        return Err(error);
    }

    let mut command = Command::new(&current);
    command
        .args([
            "daemon",
            "finish-peer-update",
            "--expected-sha256",
            &candidate_sha256,
            "--previous-sha256",
            &previous_sha256,
            "--millis",
            "750",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    command.arg("--expected-git-sha").arg(expected_git_sha);
    // launchd terminates descendants in its process group when the daemon
    // exits. the rollback guard has to outlive that exit to verify the new
    // daemon or restore the previous binary.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let helper = match command.spawn() {
        Ok(helper) => helper,
        Err(error) => {
            let _ = std::fs::remove_file(&candidate);
            let _ = std::fs::remove_file(&rollback);
            if let Some(paths) = &agent_paths {
                let _ = std::fs::remove_file(&paths.candidate);
                let _ = std::fs::remove_file(&paths.rollback);
                let _ = std::fs::remove_file(&paths.restore);
            }
            update_peer_upgrade_state(
                &mut state,
                "failed",
                Some(format!("spawn rollback guard: {error}")),
            )?;
            return Err(error).context("spawn peer update rollback guard");
        }
    };

    let helper_pid = helper.id();
    crate::reaper::reap_detached(helper);
    Ok(StagedPeerUpdate {
        path: current,
        helper_pid,
        sha256: candidate_sha256,
        previous_sha256,
    })
}

fn running_build_matches(expected_git_sha: Option<&str>) -> bool {
    let Ok(info) = crate::serve::ServeInfo::load() else {
        return false;
    };
    if !pid_is_live(info.pid as i32) {
        return false;
    }
    if http_status(&info.addr, "/health") != Some(200) {
        return false;
    }
    expected_git_sha.is_none_or(|expected| {
        http_version(&info.addr).is_some_and(|version| version.build.git_sha == expected)
    })
}

fn run_canary(binary: &Path) -> Result<()> {
    let mut command = Command::new(binary);
    command.args([
        "--_debug=canary",
        "--permissions",
        "global:worker",
        "--timeout",
        "90",
    ]);
    for key in ["TM_SESSION", "TM_TOKEN", "TM_ROLE", "TM_ROLE_TOKEN"] {
        command.env_remove(key);
    }
    let output = command
        .output()
        .with_context(|| format!("run live canary with {}", binary.display()))?;
    if !output.status.success() {
        bail!(
            "live canary failed: {}{}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn restore_peer_binary(current: &Path, rollback: &Path, expected_sha256: &str) -> Result<()> {
    let restored = peer_binary_sha256(rollback)?;
    if !restored.eq_ignore_ascii_case(expected_sha256) {
        bail!("rollback binary sha256 mismatch: expected {expected_sha256}, got {restored}");
    }
    std::fs::rename(rollback, current).with_context(|| format!("restore {}", current.display()))?;
    Ok(())
}

fn verify_peer_agent_rollback(
    paths: &PeerAgentUpdatePaths,
    state: &PeerUpgradeState,
) -> Result<()> {
    regular_peer_binary_metadata(&paths.current)?;
    if state.previous_agent_existed == Some(true) {
        state
            .previous_agent_original_sha256
            .as_deref()
            .context("peer update journal is missing the original agent hash")?;
        let expected = state
            .previous_agent_sha256
            .as_deref()
            .context("peer update journal is missing the previous agent hash")?;
        let actual = peer_binary_sha256(&paths.rollback)?;
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("rollback agent sha256 mismatch: expected {expected}, got {actual}");
        }
        if peer_update_entry_exists(&paths.restore)?
            && !peer_binary_sha256(&paths.restore)?.eq_ignore_ascii_case(expected)
        {
            bail!("staged rollback agent has the wrong sha256");
        }
    } else if state.previous_agent_existed == Some(false) {
        if state.previous_agent_sha256.is_some() || state.previous_agent_original_sha256.is_some() {
            bail!("peer update journal has an agent hash without a prior agent");
        }
        if regular_peer_binary_metadata(&paths.rollback)?.is_some() {
            bail!("unexpected agent rollback exists for a previously absent agent");
        }
        if peer_update_entry_exists(&paths.restore)? {
            bail!("unexpected agent restore file exists for a previously absent agent");
        }
    } else if state.previous_agent_sha256.is_some()
        || state.previous_agent_original_sha256.is_some()
    {
        bail!("peer update journal has an agent hash without its prior-existence marker");
    }
    Ok(())
}

fn restore_peer_update_pair(
    current: &Path,
    rollback: &Path,
    agent: Option<&PeerAgentUpdatePaths>,
    state: &PeerUpgradeState,
) -> Result<()> {
    let restored = peer_binary_sha256(rollback)?;
    if !restored.eq_ignore_ascii_case(&state.previous_sha256) {
        bail!(
            "rollback binary sha256 mismatch: expected {}, got {restored}",
            state.previous_sha256
        );
    }
    if let Some(agent) = agent {
        verify_peer_agent_rollback(agent, state)?;
        restore_peer_agent(agent, state)?;
    }
    restore_peer_binary(current, rollback, &state.previous_sha256)?;
    if let Some(agent) = agent {
        let _ = std::fs::remove_file(&agent.rollback);
    }
    Ok(())
}

fn recover_peer_update(
    current: &Path,
    rollback: &Path,
    agent: Option<&PeerAgentUpdatePaths>,
    state: &mut PeerUpgradeState,
    failure: anyhow::Error,
) -> Result<i32> {
    let failure = format!("{failure:#}");
    update_peer_upgrade_state(state, "rolling_back", Some(failure.clone()))?;
    if let Err(error) = restore_peer_update_pair(current, rollback, agent, state) {
        let error = format!("{error:#}");
        update_peer_upgrade_state(state, "rollback_failed", Some(error.clone()))?;
        bail!("{error}");
    }

    let stopped_pid = crate::serve::ServeInfo::load()
        .ok()
        .filter(|info| pid_is_live(info.pid as i32))
        .map(|info| {
            unsafe { libc::kill(info.pid as i32, libc::SIGTERM) };
            info.pid
        });
    let recovered = wait_for_ready(
        "peer rollback",
        || {
            let Ok(info) = crate::serve::ServeInfo::load() else {
                return false;
            };
            pid_is_live(info.pid as i32)
                && http_status(&info.addr, "/health") == Some(200)
                && stopped_pid != Some(info.pid)
        },
        relaunch_idle_budget(),
    );
    // the restored binary may predate the candidate canary's cli contract.
    // its exact bytes, restarted pid, and healthy endpoint are the compatible
    // recovery proof; this same binary passed its canary before promotion.
    let recovery = recovered
        .then_some(())
        .ok_or_else(|| anyhow::anyhow!("restored daemon did not return healthy"));
    match recovery {
        Ok(()) => {
            update_peer_upgrade_state(state, "rolled_back", Some(failure))?;
            Ok(1)
        }
        Err(error) => {
            update_peer_upgrade_state(
                state,
                "rollback_failed",
                Some(format!("{failure}; rollback recovery failed: {error:#}")),
            )?;
            Err(error)
        }
    }
}

fn finish_peer_update(
    expected_sha256: &str,
    previous_sha256: &str,
    expected_git_sha: Option<&str>,
    millis: u64,
) -> Result<i32> {
    std::thread::sleep(Duration::from_millis(millis));
    let current = std::env::current_exe()
        .context("resolve peer update guard binary")?
        .canonicalize()
        .context("canonicalize peer update guard binary")?;
    let installed = crate::paths::installed_binary()?
        .canonicalize()
        .context("canonicalize installed daemon binary")?;
    if current != installed {
        bail!("peer update guard is not running from the installed daemon path");
    }
    let (candidate, rollback) = peer_update_paths(&current)?;
    let agent_paths = cfg!(target_os = "macos")
        .then(|| peer_agent_update_paths(&current))
        .transpose()?;
    let mut state = peer_upgrade_state()?.context("peer update journal is missing")?;
    if state.expected_sha256 != expected_sha256
        || state.previous_sha256 != previous_sha256
        || state.expected_git_sha.as_deref() != expected_git_sha
    {
        bail!("peer update guard arguments do not match the durable journal");
    }

    update_peer_upgrade_state(&mut state, "restarting", None)?;
    let attempt = (|| -> Result<()> {
        let code = restart(state.candidate_can_inherit, None, &|| {
            promote_peer_update_pair(&current, &candidate, agent_paths.as_ref(), &state)
        })?;
        if code != 0 {
            bail!("candidate daemon restart failed");
        }
        update_peer_upgrade_state(&mut state, "verifying", None)?;
        if !running_build_matches(expected_git_sha) {
            bail!("candidate daemon did not report the expected running build");
        }
        match (agent_paths.as_ref(), state.expected_agent_sha256.as_deref()) {
            (Some(paths), Some(expected)) => {
                let actual = verified_peer_agent_sha256(&paths.current)?;
                if !actual.eq_ignore_ascii_case(expected) {
                    bail!("installed agent sha256 mismatch: expected {expected}, got {actual}");
                }
            }
            (None, None) => {}
            _ => bail!("peer update journal does not describe the platform's agent binary"),
        }
        run_canary(&current)
    })();
    match attempt {
        Ok(()) => {
            update_peer_upgrade_state(&mut state, "succeeded", None)?;
            std::fs::remove_file(&rollback)
                .with_context(|| format!("remove {}", rollback.display()))?;
            if let Some(agent) = &agent_paths {
                if peer_update_entry_exists(&agent.rollback)? {
                    std::fs::remove_file(&agent.rollback)
                        .with_context(|| format!("remove {}", agent.rollback.display()))?;
                }
                if peer_update_entry_exists(&agent.restore)? {
                    std::fs::remove_file(&agent.restore)
                        .with_context(|| format!("remove {}", agent.restore.display()))?;
                }
            }
            Ok(0)
        }
        Err(error) => {
            // a candidate the restart never promoted must not outlive the rollback
            let _ = std::fs::remove_file(&candidate);
            if let Some(paths) = &agent_paths {
                let _ = std::fs::remove_file(&paths.candidate);
            }
            recover_peer_update(&current, &rollback, agent_paths.as_ref(), &mut state, error)
        }
    }
}

fn validate_persistent_service_env(
    home: &Path,
    login_home: &Path,
    definition: &Path,
    state: &Path,
    op: &str,
) -> Result<()> {
    if crate::serve::temporary_state_root(state).is_some() {
        bail!(
            "refusing `tm daemon {op}` with temporary TM_HOME ({}). Use `tm daemon serve --isolated` for temporary state.",
            state.display()
        );
    }
    // launchd and systemd user domains belong to the uid, regardless of HOME.
    let home = crate::paths::canonical_or_ancestor(home);
    let login_home = crate::paths::canonical_or_ancestor(login_home);
    if home != login_home {
        bail!(
            "refusing `tm daemon {op}`: HOME is {} but this account's supervisor domain belongs to {}. Use `tm daemon serve --isolated` with a sandboxed home.",
            home.display(),
            login_home.display()
        );
    }
    let root = home;
    #[cfg(target_os = "linux")]
    let root = daemon_systemd::configured_unit_home()
        .map(|config| crate::paths::canonical_or_ancestor(&config))
        .unwrap_or(root);
    if let Some(parent) = definition.parent()
        && !crate::paths::canonical_or_ancestor(parent).starts_with(&root)
    {
        bail!(
            "refusing `tm daemon {op}` because {} resolves outside the service directory root ({}).",
            parent.display(),
            root.display()
        );
    }
    Ok(())
}

/// Write and load the service definition, preserving omitted settings on re-install.
pub fn install(port: Option<u16>, bind: Option<String>, token: Option<String>) -> Result<i32> {
    let home = home_dir()?;
    let definition = definition_path()?;
    let state = crate::paths::state_dir()?;
    validate_persistent_service_env(
        &home,
        &crate::paths::login_home_dir()?,
        &definition,
        &state,
        "install",
    )?;
    #[cfg(target_os = "macos")]
    if let Some(config) = external_launchd()? {
        bail!(
            "{} is managed externally; update its definition through its operator",
            config.target
        );
    }
    crate::build_info::require_daemon_build()?;
    crate::session::require_compatible_wrapper_protocols()?;
    // Linux checks that this machine can supervise a daemon BEFORE anything is
    // promoted, linked, or written, so a refusal leaves the binary, the CLI
    // links, and the unit exactly as they were. macOS keeps its own preflight
    // further down on purpose: a written plist still auto-loads at the next
    // login, so writing it first is the recovery there rather than a mutation
    // to regret. systemd has no such consolation — an unloadable unit is just
    // a file — so the check belongs before the first write.
    #[cfg(target_os = "linux")]
    if let Some(refusal) = daemon_systemd::eligibility_refusal(
        &daemon_systemd::eligibility(),
        &daemon_systemd::current_user(),
    ) {
        eprintln!("{refusal}");
        return Ok(1);
    }
    let running = std::env::current_exe()
        .context("resolve current Team Machine binary")?
        .canonicalize()
        .context("canonicalize Team Machine binary path")?;
    let bin = crate::paths::installed_binary()?;
    if super::cloud_writer::RELEASE_RUNTIME.is_some()
        || crate::cloud_outbox::CloudWriterConfig::load_installed()?.is_some()
        || crate::cloud_outbox::is_disabled()?
        || super::messenger::config_path()?.is_file()
    {
        super::cloud_writer::prepare_installed_runtime(&running, &bin)?;
    }
    promote_installed_binary(&running, &bin)?;
    super::setup_shell::install_cli_links(&home, &bin)?;
    std::fs::create_dir_all(&state).ok();

    let cfg = resolve_serve_config(port, bind, token);

    // Always (re)write the definition — it's harmless, makes re-install
    // idempotent, and on macOS means launchd auto-loads it at the next login
    // even if we can't load it right now.
    if let Some(parent) = definition.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let path = daemon_path(&home);
    write_definition(&definition, &bin, &cfg, &state, &home, &path)?;
    let reach = if is_loopback_bind(&cfg.bind) {
        "local only"
    } else {
        "reachable on the network/tailnet"
    };
    println!(
        "wrote {} (daemon serve --port {} --bind {} — {reach}{})",
        definition.display(),
        cfg.port,
        cfg.bind,
        if cfg.token.is_some() {
            ", token set"
        } else {
            ""
        },
    );

    // Preflight: launchd only lets a process bootstrap into its OWN login
    // session's domain. Some detached automation domains report Aqua but
    // reject every bootstrap with EIO. Probe that BEFORE tearing down a
    // running serve we couldn't replace. Linux ran its equivalent check at the
    // top of this function, before the first mutation.
    #[cfg(target_os = "macos")]
    if !can_bootstrap_domain()? {
        print_session_domain_help(&definition);
        return Ok(1);
    }

    load_definition(&definition, &state)?;

    // Same boot budget as a restart. A fresh bootstrap skips launchd's throttle
    // floor, but the daemon still needs the full RESTART_READY_SECS to bind and
    // serve /health, and 10s was short enough to report a false failure.
    let probe_host = health_host(&cfg.bind);
    if wait_for_health(
        &probe_host,
        cfg.port,
        Duration::from_secs(RESTART_READY_SECS as u64),
    ) {
        println!(
            "daemon running on {}:{} ({reach}, {}, binary {})",
            cfg.bind,
            cfg.port,
            supervised_by(),
            bin.display()
        );
        print_dev_loop_hint();
        Ok(0)
    } else {
        eprintln!(
            "daemon installed but did not become healthy within {RESTART_READY_SECS}s; check `tm daemon logs`"
        );
        Ok(1)
    }
}

/// Bootstrap the plist into the user's launchd domain: bootout any prior load,
/// stop a manual serve, then bootstrap + enable + kickstart. Shared by
/// `install` and `restart`'s recovery so there is one load path, not two.
fn load_into_launchd(plist: &Path, state: &Path) -> Result<()> {
    // Clean slate so a re-load picks up a fresh plist and never double-binds.
    if is_loaded() {
        let _ = launchctl(&["bootout", &service_target()]);
        wait_until(|| !is_loaded(), Duration::from_secs(5));
    }
    stop_manual_serve(state)?;

    bootstrap_launchd_label(plist, LABEL)
}

fn bootstrap_launchd_label(plist: &Path, label: &str) -> Result<()> {
    let target = service_target_for(label);
    let out = launchctl(&["bootstrap", &domain_target(), &plist.to_string_lossy()])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        // A racing bootout can leave the service briefly loaded; kickstart
        // recovers that. Any other failure is real.
        if !stderr.contains("service already loaded") {
            bail!("launchctl bootstrap failed: {}", stderr.trim());
        }
    }
    let _ = launchctl(&["enable", &target]);
    let _ = launchctl(&["kickstart", &target]);
    Ok(())
}

/// Probe whether this shell's launchd session can bootstrap agents at all, by
/// loading + unloading a throwaway `/usr/bin/true` job. Returns false on the
/// EIO you get from an isolated (non-login) domain.
fn can_bootstrap_domain() -> Result<bool> {
    let probe = format!("com.team-machine.preflight.{}", std::process::id());
    let plist = std::env::temp_dir().join(format!("{probe}.plist"));
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\
         <key>Label</key><string>{probe}</string>\
         <key>ProgramArguments</key><array><string>/usr/bin/true</string></array>\
         </dict></plist>\n"
    );
    std::fs::write(&plist, body)
        .with_context(|| format!("write launchd domain probe {}", plist.display()))?;
    let target = format!("gui/{}/{probe}", uid());
    let _ = launchctl(&["bootout", &target]); // clear any stale probe
    let result = launchctl(&["bootstrap", &domain_target(), &plist.to_string_lossy()]);
    let ok = result.as_ref().is_ok_and(|output| output.status.success());
    let _ = launchctl(&["bootout", &target]);
    let _ = std::fs::remove_file(&plist);
    result?;
    Ok(ok)
}

fn print_session_domain_help(plist: &Path) {
    println!();
    println!("plist written, but launchd would not load it from this shell.");
    println!("launchd only bootstraps a daemon from inside your own login session;");
    println!("this shell cannot access that domain, so the load fails with EIO.");
    println!("Nothing was stopped or changed otherwise.");
    println!();
    println!("→ run this once from a normal Terminal/iTerm window to start it now:");
    println!("      tm daemon install");
    println!();
    println!(
        "otherwise it loads automatically at your next login (plist at {}).",
        plist.display()
    );
}

fn uninstall() -> Result<i32> {
    let home = home_dir()?;
    let plist = definition_path()?;
    let state = crate::paths::state_dir()?;
    validate_persistent_service_env(
        &home,
        &crate::paths::login_home_dir()?,
        &plist,
        &state,
        "uninstall",
    )?;
    #[cfg(target_os = "macos")]
    if let Some(config) = external_launchd()? {
        bail!(
            "{} is managed externally; remove it through its operator",
            config.target
        );
    }
    unload_definition()?;
    if plist.exists() {
        std::fs::remove_file(&plist).with_context(|| format!("remove {}", plist.display()))?;
        println!("removed {}", plist.display());
    }
    #[cfg(target_os = "linux")]
    daemon_systemd::reload_after_removal();
    println!("daemon uninstalled");
    Ok(0)
}

/// Stop and deregister the supervised daemon, leaving the definition file for
/// the caller to remove.
fn unload_definition() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if is_loaded() {
            let out = launchctl(&["bootout", &service_target()])?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if !stderr.contains("No such process") {
                    bail!("launchctl bootout failed: {}", stderr.trim());
                }
            }
            wait_until(|| !is_loaded(), Duration::from_secs(5));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        daemon_systemd::unload(RESTART_SHUTDOWN_SECS)
    }
}

pub(crate) fn validate_restartable() -> Result<()> {
    crate::build_info::require_daemon_build()?;
    crate::session::require_compatible_wrapper_protocols()?;
    validate_supervised_restart(&crate::serve::ServeInfo::load()?)
}

fn validate_supervised_restart(info: &crate::serve::ServeInfo) -> Result<()> {
    let plist = definition_path()?;
    if !plist.exists() {
        bail!(
            "daemon is not installed (no {}). Run `tm daemon install` first.",
            plist.display()
        );
    }
    let old_pid = info.pid as i32;
    if !pid_is_live(old_pid) {
        bail!(
            "daemon is installed but not running (stale pid {old_pid}); launchd should relaunch it shortly, or re-run `tm daemon install`"
        );
    }
    Ok(())
}

fn relabel_legacy_plist(plist: &str) -> Result<String> {
    let legacy = format!("<string>{LEGACY_LABEL}</string>");
    let current = format!("<string>{LABEL}</string>");
    if plist.matches(&legacy).count() != 1 {
        bail!("legacy daemon plist does not contain exactly one {LEGACY_LABEL} label");
    }
    Ok(plist.replacen(&legacy, &current, 1))
}

fn bootout_label(label: &str) -> Result<()> {
    if !is_label_loaded(label) {
        return Ok(());
    }
    let target = service_target_for(label);
    let output = launchctl(&["bootout", &target])?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("No such process") {
            bail!("launchctl bootout {label} failed: {}", stderr.trim());
        }
    }
    // bootout waits for the daemon's graceful shutdown before the job
    // disappears from launchd. A busy daemon can spend substantially longer
    // than five seconds draining its owned sessions, which made label
    // migration fail only on the busiest machine even though shutdown was
    // progressing normally. use the same shutdown budget as an ordinary
    // protected restart.
    if !wait_until(
        || !is_label_loaded(label),
        Duration::from_secs(RESTART_SHUTDOWN_SECS as u64),
    ) {
        bail!("launchd job {label} remained loaded {RESTART_SHUTDOWN_SECS}s after bootout");
    }
    Ok(())
}

/// Move the pre-rename launchd registration onto Team Machine's label before
/// the normal protected restart. The plist is copied byte-for-byte except for
/// its label, so bind, token, environment, paths, and launch constraints stay
/// intact. The old registration remains recoverable until the new job is
/// healthy; after success there is one plist and one loaded job.
fn migrate_legacy_launchd_label(promote: &dyn Fn() -> Result<()>) -> Result<bool> {
    if external_launchd()?.is_some() {
        return Ok(false);
    }
    if is_loaded() || !is_label_loaded(LEGACY_LABEL) {
        return Ok(false);
    }
    let legacy_plist = plist_path_for(LEGACY_LABEL)?;
    if !legacy_plist.exists() {
        bail!(
            "legacy launchd job {LEGACY_LABEL} is loaded but {} is missing",
            legacy_plist.display()
        );
    }
    if !can_bootstrap_domain()? {
        bail!(
            "cannot migrate launchd job {LEGACY_LABEL} from this shell because it cannot bootstrap the gui/{} domain",
            uid()
        );
    }

    let installed_binary = crate::paths::installed_binary()?;
    promote()?;
    let legacy_text = std::fs::read_to_string(&legacy_plist)
        .with_context(|| format!("read legacy daemon plist {}", legacy_plist.display()))?;
    let cfg = parse_serve_config(&legacy_text).context("parse legacy daemon serve config")?;
    let current_plist = plist_path()?;
    let relabeled = relabel_legacy_plist(&legacy_text)?;
    let refreshed = refresh_plist_program_arguments(&relabeled, &installed_binary, &cfg)?;
    write_atomic(&current_plist, &refreshed)?;
    let old_pid = crate::serve::ServeInfo::load().ok().map(|info| info.pid);
    let host = health_host(&cfg.bind);

    let migrate = (|| -> Result<()> {
        bootout_label(LEGACY_LABEL)?;
        bootstrap_launchd_label(&current_plist, LABEL)?;
        let ready = wait_for_ready(
            "daemon launchd label migration",
            || {
                crate::serve::ServeInfo::load().ok().is_some_and(|info| {
                    old_pid != Some(info.pid)
                        && pid_is_live(info.pid as i32)
                        && http_status(&format!("{host}:{}", cfg.port), "/health") == Some(200)
                })
            },
            relaunch_idle_budget(),
        );
        if !ready {
            bail!("daemon did not become healthy under launchd label {LABEL}");
        }
        Ok(())
    })();

    if let Err(error) = migrate {
        let _ = bootout_label(LABEL);
        let _ = std::fs::remove_file(&current_plist);
        let restored = bootstrap_launchd_label(&legacy_plist, LEGACY_LABEL).and_then(|()| {
            let ready = wait_for_ready(
                "legacy daemon launchd label rollback",
                || {
                    crate::serve::ServeInfo::load().ok().is_some_and(|info| {
                        pid_is_live(info.pid as i32)
                            && http_status(&format!("{host}:{}", cfg.port), "/health") == Some(200)
                    })
                },
                relaunch_idle_budget(),
            );
            if ready {
                Ok(())
            } else {
                bail!("legacy daemon did not recover under launchd label {LEGACY_LABEL}")
            }
        });
        if let Err(restore_error) = restored {
            bail!(
                "launchd label migration failed: {error:#}; restoring {LEGACY_LABEL} also failed: {restore_error:#}"
            );
        }
        return Err(error.context(format!(
            "launchd label migration failed; restored {LEGACY_LABEL}"
        )));
    }

    std::fs::remove_file(&legacy_plist)
        .with_context(|| format!("remove migrated daemon plist {}", legacy_plist.display()))?;
    println!(
        "migrated daemon launchd label {LEGACY_LABEL} -> {LABEL}; preserved {}",
        current_plist.display()
    );
    Ok(true)
}

/// An older install carried the bearer token on the supervisor's command line,
/// and a plain restart never rewrites the definition, so the token stayed in
/// the file and in every relaunch's argv. Move it to the token file and drop
/// the flag; the relaunched daemon reads the file.
fn move_installed_token_to_file(installed_binary: &Path) -> Result<()> {
    let path = definition_path()?;
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    if installed_serve_config(&text).is_some_and(|config| config.token.is_some()) {
        #[cfg(target_os = "macos")]
        if let Some(config) = external_launchd()? {
            bail!(
                "move the token out of externally managed {} before restarting",
                config.definition.display()
            );
        }
        refresh_installed_definition_program_arguments(installed_binary)?;
        println!("moved the daemon token out of {}", path.display());
    }
    Ok(())
}

/// the staged CLI replaces the installed one only when the daemon is about to
/// stop, after its turn and drain. until then the old daemon and the old CLI
/// both stay current, so a new route is never called while the daemon that must
/// serve it is still waiting for its turn.
fn promote_staged(promote: &[(PathBuf, PathBuf)]) -> Result<()> {
    for (staged, installed) in promote {
        std::fs::rename(staged, installed).with_context(|| {
            format!("promote {} over {}", staged.display(), installed.display())
        })?;
    }
    Ok(())
}

fn restart(
    candidate_can_inherit: bool,
    destination: Option<&Path>,
    promote: &dyn Fn() -> Result<()>,
) -> Result<i32> {
    let info = crate::serve::ServeInfo::load()?;
    let isolated = info.isolated;
    let isolated_addr = if isolated {
        let addr: std::net::SocketAddr = info
            .addr
            .parse()
            .context("invalid isolated daemon address")?;
        crate::serve::require_serve_build(&crate::cli::ServeRequest {
            bind: addr.ip().to_string(),
            port: addr.port(),
            token: None,
            isolated: true,
        })?;
        anyhow::ensure!(
            info.verified_pid().is_some(),
            "isolated daemon is not serving"
        );
        Some(addr)
    } else {
        crate::build_info::require_daemon_build()?;
        crate::session::require_compatible_wrapper_protocols()?;
        None
    };
    // The pre-rename registration only ever existed under launchd.
    #[cfg(target_os = "macos")]
    if !isolated && migrate_legacy_launchd_label(promote)? {
        return Ok(0);
    }
    let old_pid = info.pid as i32;
    let (addr, preflight, installed_binary) = if let Some(addr) = isolated_addr {
        (
            addr.to_string(),
            None,
            match destination {
                Some(path) => std::path::absolute(path)?,
                None => std::env::current_exe()?,
            },
        )
    } else {
        validate_supervised_restart(&info)?;
        (
            crate::serve::loopback_reachable_addr(info.addr.parse()?).to_string(),
            Some(promotion_preflight()?),
            crate::paths::installed_binary()?,
        )
    };
    if let Some(preflight) = preflight.filter(|p| p.mode == PromotionMode::LocalInstallRequired) {
        print_registration_refresh_help(preflight)?;
        return Ok(1);
    }
    let restart_guard = crate::daemon_restart::RestartGuard::acquire()?;
    if crate::serve::ServeInfo::load().is_ok_and(|info| info.pid as i32 != old_pid) {
        return Ok(0);
    }
    if matches!(
        restart_guard.drain()?,
        crate::daemon_restart::DrainOutcome::AdmissionBusy
    ) {
        eprintln!(
            "daemon restart deferred: could not close admission while a quiet window or the admission lock is held"
        );
        return Ok(crate::daemon_restart::ADMISSION_DEFERRED_EXIT);
    }
    if !isolated {
        super::cloud_writer::ensure_running()?;
    }
    if !isolated
        && super::cloud_writer::command_transport_available()
        && !wait_until(|| restart_guard.advertised(), RESTART_LEASE_GRACE)
    {
        eprintln!(
            "daemon restart: cloud writer did not advertise the restart within {}s; continuing",
            RESTART_LEASE_GRACE.as_secs(),
        );
    }
    promote()?;
    if !isolated {
        let state = crate::paths::state_dir()?;
        crate::home_layout::prepare_daemon_logs(&state)?;
        refresh_supervisor_log_paths(&state)?;
    }
    if let Some(preflight) = preflight.filter(|p| p.mode == PromotionMode::Reregister) {
        if preflight.managed_lwcr {
            println!("re-registering managed launchd job for the promoted daemon (pid {old_pid})…");
        } else {
            println!(
                "repairing stale supervisor registration before restarting the promoted daemon (pid {old_pid})…"
            );
        }
        let plist = refresh_installed_definition_program_arguments(&installed_binary)?;
        drain_and_stop(old_pid, &restart_guard)?;
        load_definition(&plist, &crate::paths::state_dir()?)?;
        let relaunched = wait_for_ready(
            "daemon re-register",
            || {
                crate::serve::ServeInfo::load()
                    .ok()
                    .is_some_and(|info| info.pid as i32 != old_pid && pid_is_live(info.pid as i32))
                    && http_status(&addr, "/health") == Some(200)
            },
            relaunch_idle_budget(),
        );
        if relaunched {
            let new_pid = crate::serve::ServeInfo::load().map(|i| i.pid).unwrap_or(0);
            println!("daemon re-registered on {addr} (pid {new_pid})");
            return Ok(0);
        }
        eprintln!("re-registered daemon did not become healthy; check `tm daemon logs`");
        return Ok(1);
    }

    if !isolated {
        move_installed_token_to_file(&installed_binary)?;
    }
    println!("restarting daemon (pid {old_pid})…");
    let can_exec = candidate_can_inherit
        && crate::startup_progress::load().is_some_and(|boot| {
            boot.pid as i32 == old_pid
                && boot.exec_restart
                && boot.phase == crate::startup_progress::Phase::Serving
        });
    if can_exec {
        let executable = if cfg!(target_os = "macos") && !isolated {
            installed_binary.with_file_name("tm-agent")
        } else {
            installed_binary
        };
        let carry_accepted = Command::new(&executable)
            .args(["daemon", "check"])
            .env(REPORT_LISTENER_HANDOFF, ACCEPTED_HANDOFF_SUPPORTED)
            .output()
            .is_ok_and(|output| {
                output
                    .stdout
                    .starts_with(ACCEPTED_HANDOFF_SUPPORTED.as_bytes())
            });
        restart_guard.request_exec(&executable, carry_accepted)?;
        if unsafe { libc::kill(old_pid, libc::SIGUSR2) } != 0 {
            return Err(std::io::Error::last_os_error()).context("request daemon exec");
        }
    } else if isolated {
        bail!("isolated daemon does not support listener handoff");
    } else {
        drain_and_stop(old_pid, &restart_guard)?;
    }

    let mut exec_error = None;
    let idle_budget = relaunch_idle_budget()
        + if can_exec {
            Duration::from_secs(RESTART_SHUTDOWN_SECS.into())
        } else {
            Duration::ZERO
        };
    let relaunched = wait_for_ready(
        "daemon restart",
        || {
            let Some(info) = crate::serve::ServeInfo::load()
                .ok()
                .filter(|info| pid_is_live(info.pid as i32))
            else {
                return false;
            };
            if info.pid as i32 == old_pid {
                let Some(outcome) = restart_guard.exec_outcome() else {
                    return false;
                };
                exec_error = outcome.error;
            }
            http_status(&addr, "/health") == Some(200)
        },
        idle_budget,
    );
    if relaunched && let Some(error) = exec_error {
        bail!("daemon restart failed, previous image still serving: {error}");
    }
    if relaunched {
        let new_pid = crate::serve::ServeInfo::load().map(|i| i.pid).unwrap_or(0);
        println!("daemon restarted on {addr} (pid {new_pid})");
        Ok(0)
    } else {
        eprintln!("daemon did not come back healthy; check `tm daemon logs`");
        Ok(1)
    }
}

fn drain_and_stop(old_pid: i32, restart_guard: &crate::daemon_restart::RestartGuard) -> Result<()> {
    let timeout = Duration::from_secs(RESTART_SHUTDOWN_SECS as u64);
    let deadline = Instant::now() + timeout;
    unsafe { libc::kill(old_pid, libc::SIGTERM) };
    restart_guard.wait_for_drain(old_pid, timeout);
    if !wait_until(
        || !pid_is_live(old_pid),
        deadline.saturating_duration_since(Instant::now()),
    ) {
        eprintln!("daemon pid {old_pid} did not exit after draining; escalating to SIGKILL");
        unsafe { libc::kill(old_pid, libc::SIGKILL) };
        if !wait_until(|| !pid_is_live(old_pid), Duration::from_secs(5)) {
            bail!("daemon pid {old_pid} did not exit after SIGKILL; check daemon logs");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PromotionMode {
    Restart,
    Reregister,
    LocalInstallRequired,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct PromotionPreflight {
    pub(crate) managed_lwcr: bool,
    pub(crate) registration_current: bool,
    pub(crate) can_refresh_gui_registration: bool,
    pub(crate) mode: PromotionMode,
}

fn launchd_properties_have_managed_lwcr(text: &str) -> bool {
    text.lines().any(|line| {
        let Some(properties) = line.trim().strip_prefix("properties =") else {
            return false;
        };
        let mut managed = false;
        let mut present = false;
        for property in properties.split('|').map(str::trim) {
            managed |= property == "managed LWCR";
            present |= property == "has LWCR";
        }
        managed && present
    })
}

/// Whether the loaded job carries a managed launchd configuration, and whether
/// the registration the supervisor holds is the one the installed definition
/// describes. Only the first can be true on macOS; systemd has no equivalent.
#[cfg(target_os = "macos")]
fn loaded_job_promotion_state() -> Result<(bool, bool)> {
    if let Some(config) = external_launchd()? {
        let output = launchctl(&["print", &config.target])?;
        if !output.status.success() {
            bail!(
                "external supervisor {} is unavailable: {}",
                config.target,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&output.stdout);
        // a declared wrapper stays unchanged when the installed daemon moves;
        // only a direct launch needs its code requirement refreshed.
        if config.program_prefix.is_empty() && launchd_properties_have_managed_lwcr(&text) {
            bail!(
                "external supervisor {} has a managed launch constraint; its operator must refresh registration before promotion",
                config.target
            );
        }
        let definition = std::fs::read_to_string(&config.definition)
            .with_context(|| format!("read external supervisor {}", config.definition.display()))?;
        let arguments = launchd_program_arguments(&text)
            .context("external supervisor has no ProgramArguments")?;
        let prefix: Vec<&str> = config.program_prefix.iter().map(String::as_str).collect();
        let installed_binary = crate::paths::installed_binary()?;
        if !arguments.starts_with(&prefix)
            || !runs_current_serve(&arguments[prefix.len()..], &installed_binary)
            || plist_program_arguments(&definition).as_ref() != Some(&arguments)
        {
            bail!(
                "external supervisor {} registration differs from its configured installed serve command; its operator must repair it before promotion",
                config.target
            );
        }
        return Ok((false, true));
    }
    let current_target = service_target();
    let mut output = launchctl(&["print", &current_target])?;
    let current_label_loaded = output.status.success();
    if !output.status.success() {
        let legacy_target = service_target_for(LEGACY_LABEL);
        let legacy = launchctl(&["print", &legacy_target])?;
        if legacy.status.success() {
            output = legacy;
        }
    }
    if !output.status.success() {
        let live = crate::serve::ServeInfo::load()
            .ok()
            .is_some_and(|info| pid_is_live(info.pid as i32));
        if live {
            bail!(
                "launchctl could not inspect the live daemon job: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        return Ok((false, false));
    }
    let launchctl_text = String::from_utf8_lossy(&output.stdout);
    let installed_binary = crate::paths::installed_binary()?;
    let loaded_arguments_current = current_label_loaded
        && launchd_program_arguments(&launchctl_text)
            .is_some_and(|arguments| runs_current_serve(&arguments, &installed_binary));
    let expected_label = format!("<string>{LABEL}</string>");
    let installed_plist_current = std::fs::read_to_string(plist_path()?)
        .ok()
        .is_some_and(|text| {
            text.contains(&expected_label)
                && plist_program_arguments(&text)
                    .is_some_and(|arguments| runs_current_serve(&arguments, &installed_binary))
        });
    Ok((
        launchd_properties_have_managed_lwcr(&launchctl_text),
        loaded_arguments_current && installed_plist_current,
    ))
}

#[cfg(target_os = "linux")]
fn loaded_job_promotion_state() -> Result<(bool, bool)> {
    let properties = daemon_systemd::show()?;
    if properties.get("LoadState").map(String::as_str) != Some("loaded") {
        let live = crate::serve::ServeInfo::load()
            .ok()
            .is_some_and(|info| pid_is_live(info.pid as i32));
        if live {
            bail!(
                "a daemon is running but systemd does not have {} loaded, so a restart would not replace it",
                daemon_systemd::UNIT_NAME
            );
        }
        return Ok((false, false));
    }
    let installed_binary = crate::paths::installed_binary()?;
    let unit_runs_current_serve = std::fs::read_to_string(definition_path()?)
        .ok()
        .and_then(|text| daemon_systemd::parse_exec_start(&text))
        .is_some_and(|arguments| {
            runs_current_serve(
                &arguments.iter().map(String::as_str).collect::<Vec<_>>(),
                &installed_binary,
            )
        });
    Ok((
        false,
        daemon_systemd::registration_matches_unit_file(&properties) && unit_runs_current_serve,
    ))
}

fn supervisor_log_paths(
    state: &Path,
) -> impl Iterator<Item = (&'static str, &'static str, PathBuf, PathBuf)> + '_ {
    [
        (
            "StandardOutPath",
            "StandardOutput",
            crate::paths::DAEMON_OUT_LOG_FILE,
        ),
        (
            "StandardErrorPath",
            "StandardError",
            crate::paths::DAEMON_ERR_LOG_FILE,
        ),
    ]
    .into_iter()
    .map(|(plist, unit, name)| (plist, unit, state.join(name), state.join("logs").join(name)))
}

fn refresh_supervisor_log_paths(state: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    if external_launchd()?.is_some() {
        return Ok(());
    }
    let definition = definition_path()?;
    let original = std::fs::read_to_string(&definition)
        .with_context(|| format!("read daemon supervisor definition {}", definition.display()))?;
    let mut updated = original.clone();
    for (_plist, _unit, old, new) in supervisor_log_paths(state) {
        #[cfg(target_os = "macos")]
        if let Some((start, end)) = plist_log_path_bounds(&updated, _plist)
            && updated[start..end] == xml_escape(&old.to_string_lossy())
        {
            updated.replace_range(start..end, &xml_escape(&new.to_string_lossy()));
        }
        #[cfg(target_os = "linux")]
        {
            updated = updated.replace(
                &format!("\n{_unit}=append:{}\n", old.display()),
                &format!("\n{_unit}=append:{}\n", new.display()),
            );
        }
    }
    if updated != original {
        write_atomic(&definition, &updated)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn plist_log_path_bounds(text: &str, key: &str) -> Option<(usize, usize)> {
    let tag = format!("<key>{key}</key>");
    let after_key = text.find(&tag)? + tag.len();
    let start_tag = after_key + text[after_key..].find("<string>")?;
    if !text[after_key..start_tag].trim().is_empty() {
        return None;
    }
    let start = start_tag + "<string>".len();
    Some((start, start + text[start..].find("</string>")?))
}

#[cfg(target_os = "macos")]
fn registered_with_legacy_logs(state: &Path, target: &str) -> Result<Option<bool>> {
    let output = launchctl(&["print", target])?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let values = [
        grep_launchctl_value(&text, "stdout path"),
        grep_launchctl_value(&text, "stderr path"),
    ];
    if values.iter().any(Option::is_none) {
        return Ok(None);
    }
    let state = crate::paths::canonical_or_ancestor(state);
    Ok(Some(supervisor_log_paths(&state).zip(values).any(
        |((_, _, old, _), actual)| {
            actual.is_some_and(|value| {
                let path = Path::new(value.trim_matches('"'));
                path.file_name() == old.file_name()
                    && path
                        .parent()
                        .is_some_and(|parent| crate::paths::canonical_or_ancestor(parent) == state)
            })
        },
    )))
}

#[cfg(target_os = "macos")]
pub(crate) fn layout_log_registration_pending(state: &Path) -> Result<bool> {
    Ok(!layout_rollback_armed()?
        && external_launchd()?.is_none()
        && registered_with_legacy_logs(state, &service_target())? == Some(true)
        && can_bootstrap_domain()?)
}

pub(crate) fn supervisor_uses_layout_logs(state: &Path) -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        let target = match external_launchd()? {
            Some(config) => config.target,
            None => service_target(),
        };
        Ok(registered_with_legacy_logs(state, &target)? == Some(false))
    }
    #[cfg(target_os = "linux")]
    {
        let properties = daemon_systemd::show()?;
        if properties.get("LoadState").map(String::as_str) != Some("loaded")
            || !daemon_systemd::registration_matches_unit_file(&properties)
        {
            return Ok(false);
        }
        let text = std::fs::read_to_string(definition_path()?)?;
        Ok(!supervisor_log_paths(state).any(|(_, unit, old, _)| {
            let legacy = format!("{unit}=append:{}", old.display());
            text.lines().any(|line| line == legacy)
        }))
    }
}

fn promotion_mode(
    registration_refresh_required: bool,
    can_refresh_gui_registration: bool,
) -> PromotionMode {
    match (registration_refresh_required, can_refresh_gui_registration) {
        (false, _) => PromotionMode::Restart,
        (true, true) => PromotionMode::Reregister,
        (true, false) => PromotionMode::LocalInstallRequired,
    }
}

pub(crate) fn promotion_preflight() -> Result<PromotionPreflight> {
    let (managed_lwcr, registration_current) = loaded_job_promotion_state()?;
    let registration_refresh_required = managed_lwcr || !registration_current;
    let state = crate::paths::state_dir()?;
    #[cfg(target_os = "macos")]
    let log_paths_need_refresh = external_launchd()?.is_none()
        && registered_with_legacy_logs(&state, &service_target())? == Some(true);
    #[cfg(target_os = "linux")]
    let log_paths_need_refresh = registration_current && !supervisor_uses_layout_logs(&state)?;
    // A refresh under launchd needs a session that can bootstrap the GUI
    // domain, which an SSH shell cannot. systemd --user has no such split: any
    // shell that reaches the user manager can reload and restart the unit, and
    // `install` already refused if it could not.
    #[cfg(target_os = "macos")]
    let can_refresh_gui_registration =
        !(registration_refresh_required || log_paths_need_refresh) || can_bootstrap_domain()?;
    #[cfg(target_os = "linux")]
    let can_refresh_gui_registration = true;
    let registration_refresh_required =
        registration_refresh_required || (log_paths_need_refresh && can_refresh_gui_registration);
    Ok(PromotionPreflight {
        managed_lwcr,
        registration_current,
        can_refresh_gui_registration,
        mode: promotion_mode(registration_refresh_required, can_refresh_gui_registration),
    })
}

fn print_registration_refresh_help(preflight: PromotionPreflight) -> Result<()> {
    let current = std::env::current_exe().context("resolve checked daemon candidate")?;
    if preflight.managed_lwcr {
        eprintln!(
            "daemon promotion refused before replacement: the loaded launchd job has a managed LWCR, and this shell cannot refresh its GUI-domain registration"
        );
    } else {
        eprintln!(
            "daemon promotion refused before replacement: launchd is not registered for the installed `tm daemon serve` command, and this shell cannot repair its GUI-domain registration"
        );
    }
    eprintln!("run this exact checked candidate from a fresh local Terminal session:");
    eprintln!("  {} daemon install", current.display());
    Ok(())
}

fn promotion_preflight_command(json: bool) -> Result<i32> {
    let preflight = promotion_preflight()?;
    if json {
        println!("{}", serde_json::to_string(&preflight)?);
    } else {
        println!(
            "managed_lwcr={} registration_current={} can_refresh_gui_registration={} mode={:?}",
            preflight.managed_lwcr,
            preflight.registration_current,
            preflight.can_refresh_gui_registration,
            preflight.mode
        );
    }
    if preflight.mode == PromotionMode::LocalInstallRequired {
        print_registration_refresh_help(preflight)?;
        Ok(1)
    } else {
        Ok(0)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BuildWaitAction {
    Ready,
    StopMismatched,
    Pending,
    RespawnedMismatched,
}

fn build_wait_action(
    expected_sha: &str,
    observed_sha: Option<&str>,
    signaled_pid: Option<i32>,
    observed_pid: i32,
) -> BuildWaitAction {
    match observed_sha {
        Some(observed_sha) if observed_sha == expected_sha => BuildWaitAction::Ready,
        Some(_) => match signaled_pid {
            None => BuildWaitAction::StopMismatched,
            Some(prev_pid) if prev_pid == observed_pid => BuildWaitAction::Pending,
            Some(_) => BuildWaitAction::RespawnedMismatched,
        },
        None => BuildWaitAction::Pending,
    }
}

/// Wait for launchd to run the exact build represented by this binary. This
/// works while `serve.info` is absent during a relaunch and stops a live
/// mismatched build so launchd can pick up the restored binary.
///
/// `idle_secs` bounds how long the promoted build may publish nothing, not how
/// long its boot may take. The distinction is the whole point: a machine
/// rehydrating thousands of sessions is healthy and slow, and failing it into a
/// rollback loses a good deploy.
fn wait(idle_secs: u64) -> Result<i32> {
    crate::build_info::require_daemon_build()?;
    let plist = definition_path()?;
    if !plist.exists() {
        bail!(
            "daemon is not installed (no {}). Run `tm daemon install` first.",
            plist.display()
        );
    }
    let expected = crate::build_info::current();
    println!(
        "waiting for daemon build {} (fails after {idle_secs}s with no boot progress)",
        expected.git_sha_short
    );
    let mut signaled_pid = None;
    let mut respawned_mismatch: Option<(i32, String)> = None;
    let ready = wait_for_ready(
        "daemon wait",
        || {
            let Ok(info) = crate::serve::ServeInfo::load() else {
                return false;
            };
            let pid = info.pid as i32;
            if !pid_is_live(pid) || http_status(&info.addr, "/health") != Some(200) {
                return false;
            }
            let version = http_version(&info.addr);
            match build_wait_action(
                &expected.git_sha,
                version
                    .as_ref()
                    .map(|version| version.build.git_sha.as_str()),
                signaled_pid,
                pid,
            ) {
                BuildWaitAction::Ready => true,
                BuildWaitAction::Pending => false,
                BuildWaitAction::StopMismatched => {
                    println!(
                        "stopping daemon build {} on pid {pid} so launchd can run {}",
                        version
                            .as_ref()
                            .map(|version| version.build.git_sha_short.as_str())
                            .unwrap_or("unknown"),
                        expected.git_sha_short
                    );
                    // SAFETY: signalling a live, same-uid serve pid read from
                    // the daemon's own state file and verified over /health.
                    let result = unsafe { libc::kill(pid, libc::SIGTERM) };
                    if result != 0 {
                        eprintln!(
                            "could not stop mismatched daemon pid {pid}: {}",
                            std::io::Error::last_os_error()
                        );
                    }
                    signaled_pid = Some(pid);
                    false
                }
                BuildWaitAction::RespawnedMismatched => {
                    let observed = version
                        .as_ref()
                        .map(|version| version.build.git_sha_short.clone())
                        .unwrap_or_else(|| "unknown".to_string());
                    respawned_mismatch = Some((pid, observed));
                    true
                }
            }
        },
        Duration::from_secs(idle_secs),
    );
    if let Some((pid, observed)) = respawned_mismatch {
        eprintln!(
            "daemon respawned pid {pid} on mismatched build {observed} instead of {}; leaving it running",
            expected.git_sha_short
        );
        return Ok(1);
    }
    if ready {
        let info = crate::serve::ServeInfo::load().ok();
        let pid = info.as_ref().map(|info| info.pid).unwrap_or(0);
        let addr = info
            .as_ref()
            .map(|info| info.addr.as_str())
            .unwrap_or("unknown");
        println!(
            "daemon build {} is healthy on {addr} (pid {pid})",
            expected.git_sha_short
        );
        Ok(0)
    } else {
        eprintln!("daemon did not run build {}", expected.git_sha_short);
        Ok(1)
    }
}

// --- status / logs ----------------------------------------------------------

fn status() -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let _ = crate::config::Config::load_for_cwd(&cwd)?;
    let _ = tm_policy::load_model_settings_for(&cwd)?;
    crate::global_context::check_config_files()?;
    for warning in tm_machine::config_file::warnings() {
        println!(
            "config: {}{}: {}",
            warning.path.display(),
            warning.pointer,
            warning.message
        );
    }
    let definition = definition_path()?;
    println!("job:    {}", supervised_by());
    println!(
        "{:<8}{} ({})",
        format!("{DEFINITION_KIND}:"),
        definition.display(),
        if definition.exists() {
            "present"
        } else {
            "absent"
        }
    );
    // the most common wrong assumption about this daemon is that
    // `cargo build --release` updates it. show what the supervisor actually
    // execs, and the one command that replaces it, right where someone checks
    // daemon state.
    let program = std::fs::read_to_string(&definition)
        .ok()
        .and_then(|text| installed_program_path(&text));
    match &program {
        Some(program) => println!(
            "binary: {program} ({})",
            if Path::new(&program).exists() {
                "present"
            } else {
                "MISSING"
            }
        ),
        None => println!("binary: (the {DEFINITION_KIND} names no serve argv)"),
    }
    println!(
        "update: scripts/deploy-daemon.sh — a cargo release build writes cargo's \
         output path, which nothing execs, and never changes the binary above"
    );

    println!("state:  {}", supervisor_state_line()?);

    let serve_info = crate::serve::ServeInfo::load().ok();
    let endpoint_healthy = serve_info
        .as_ref()
        .is_some_and(|info| http_status(&info.addr, "/health") == Some(200));
    let version = serve_info
        .as_ref()
        .filter(|_| endpoint_healthy)
        .and_then(|info| http_version(&info.addr));
    let runtime_check = if crate::cloud_outbox::is_configured() {
        (|| -> Result<()> {
            let program = program.as_deref().context(
                "cannot verify cloud writer runtime because the daemon definition names no serve binary",
            )?;
            let git_sha = match version.as_ref() {
                Some(version) => version.build.git_sha.clone(),
                None => {
                    let current = std::env::current_exe()
                        .context("resolve current Team Machine executable")?
                        .canonicalize()
                        .context("canonicalize current Team Machine executable")?;
                    let installed = Path::new(program).canonicalize().with_context(|| {
                        format!("canonicalize installed Team Machine executable {program}")
                    })?;
                    if current != installed {
                        bail!(
                            "cannot verify cloud writer runtime without /api/version because status is running from {} instead of {program}",
                            current.display()
                        );
                    }
                    crate::build_info::current().git_sha
                }
            };
            super::cloud_writer::check_runtime_for_build(Path::new(program), &git_sha)
        })()
    } else {
        Ok(())
    };
    let status_code = if runtime_check.is_err() { 1 } else { 0 };
    match serve_info {
        Some(info) => {
            let healthy = endpoint_healthy && runtime_check.is_ok();
            println!(
                "serve:  {} ({})",
                info.addr,
                if healthy {
                    "healthy"
                } else if endpoint_healthy {
                    "DEGRADED"
                } else {
                    "unreachable"
                }
            );
            if endpoint_healthy {
                if let Some(version) = &version {
                    println!("build:  {}", crate::build_info::summary(&version.build));
                    if let Some(warning) = &version.repo_status.warning {
                        println!("warn:   {warning}");
                    }
                } else {
                    println!("build:  unavailable (/api/version unreachable)");
                }
            }
        }
        None => println!("serve:  (no serve.info — daemon has not bound yet)"),
    }
    if let Err(error) = runtime_check {
        println!("cloud:  INCOMPLETE ({error:#})");
    }
    match crate::session::wrapper_protocol_fleet() {
        Ok(fleet) => print_wrapper_protocols(fleet),
        Err(error) => println!("wrappers: unavailable ({error:#})"),
    }
    Ok(status_code)
}

fn print_wrapper_protocols(fleet: crate::session::WrapperProtocolFleet) {
    println!(
        "wrappers: current={} legacy-compatible={} unversioned={} incompatible={} (daemon supports v{}..=v{})",
        fleet.current,
        fleet.legacy_compatible,
        fleet.unversioned,
        fleet.incompatible,
        crate::session::WRAPPER_PROTOCOL_MIN_SUPPORTED,
        crate::session::WRAPPER_PROTOCOL_CURRENT,
    );
    if fleet.legacy_compatible > 0 {
        println!(
            "warn:   {} live wrapper(s) still use the removable v1 rollout contract",
            fleet.legacy_compatible
        );
    }
    if fleet.unversioned > 0 {
        println!(
            "warn:   {} live wrapper(s) predate protocol stamping; compatibility is verified by canary until they relaunch",
            fleet.unversioned
        );
    }
    if fleet.incompatible > 0 {
        println!(
            "warn:   {} live wrapper(s) cannot safely communicate with this daemon build",
            fleet.incompatible
        );
    }
}

#[derive(Deserialize)]
struct VersionProbe {
    build: crate::build_info::BuildInfo,
    repo_status: crate::build_info::RuntimeRepoStatus,
}

fn logs(follow: bool, lines: u64) -> Result<i32> {
    let state = crate::paths::state_dir()?.join("logs");
    let mut streams: Vec<Vec<PathBuf>> = Vec::new();
    for name in [
        crate::paths::DAEMON_OUT_LOG_FILE,
        crate::paths::DAEMON_ERR_LOG_FILE,
    ] {
        // oldest first: the rotated predecessor fills in whatever the
        // current file no longer holds after a rotation.
        let mut files: Vec<PathBuf> = (1..=9)
            .rev()
            .map(|generation| state.join(format!("{name}.{generation}")))
            .filter(|path| path.is_file())
            .collect();
        files.push(state.join(name));
        files.retain(|path| path.exists());
        if !files.is_empty() {
            streams.push(files);
        }
    }
    if streams.is_empty() {
        println!(
            "no daemon logs yet under {} — install + start the daemon first",
            state.display()
        );
        return Ok(0);
    }
    if follow {
        // -F retries across rotation: a plain -f would keep following the
        // rotated-away descriptor and show nothing new.
        let current: Vec<PathBuf> = streams
            .iter()
            .filter_map(|files| files.last().cloned())
            .collect();
        let mut cmd = Command::new("tail");
        cmd.arg("-n").arg(lines.to_string()).arg("-F");
        cmd.args(&current);
        let status = cmd.status().context("run tail on daemon logs")?;
        return Ok(status.code().unwrap_or(0));
    }
    let want = lines.min(100_000) as usize;
    for (index, files) in streams.iter().enumerate() {
        let chunks: Vec<String> = files
            .iter()
            .filter_map(|path| read_tail_bytes(path, TAIL_READ_BYTES))
            .collect();
        let borrowed: Vec<&str> = chunks.iter().map(String::as_str).collect();
        if streams.len() > 1 {
            if index > 0 {
                println!();
            }
            let current = files.last().expect("stream has a file");
            println!("==> {} <==", current.display());
        }
        for line in last_n_lines(&borrowed, want) {
            println!("{line}");
        }
    }
    Ok(0)
}

/// Bytes read from the end of each log generation: enough for any sane
/// `--lines`, bounded so a 100MB log does not get slurped whole.
const TAIL_READ_BYTES: u64 = 4 * 1024 * 1024;

/// The last `max_bytes` of `path`, lossy-decoded from a byte boundary.
/// Returns None when the file cannot be read at all.
fn read_tail_bytes(path: &Path, max_bytes: u64) -> Option<String> {
    use std::fs::File;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max_bytes {
        file.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The last `n` lines across `chunks` (oldest first), spanning generation
/// boundaries: when the current log holds fewer than `n` lines, the
/// remainder comes from its rotated predecessors.
fn last_n_lines<'a>(chunks: &[&'a str], n: usize) -> Vec<&'a str> {
    if n == 0 {
        return Vec::new();
    }
    let mut taken: Vec<&'a str> = Vec::new();
    for chunk in chunks.iter().rev() {
        if taken.len() >= n {
            break;
        }
        let lines: Vec<&'a str> = chunk.lines().collect();
        let start = lines.len().saturating_sub(n - taken.len());
        let mut head = lines[start..].to_vec();
        head.append(&mut taken);
        taken = head;
    }
    taken
}

// --- plist ------------------------------------------------------------------

/// True when a bind string is a loopback address (no token required, and not
/// reachable from a phone).
fn is_loopback_bind(bind: &str) -> bool {
    matches!(bind, "localhost")
        || bind
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Host to probe for `/health` given a bind. `0.0.0.0`/`::`/loopback are
/// reachable on 127.0.0.1; a specific IP is probed directly; an interface name
/// is resolved, falling back to loopback.
fn health_host(bind: &str) -> String {
    if bind == "0.0.0.0" || bind == "::" || bind.is_empty() || is_loopback_bind(bind) {
        return "127.0.0.1".to_string();
    }
    if bind.parse::<std::net::IpAddr>().is_ok() {
        return bind.to_string();
    }
    match crate::netif::interface_addr(bind) {
        Ok(Some(ip)) => ip.to_string(),
        _ => "127.0.0.1".to_string(),
    }
}

/// Build the `<string>…</string>` ProgramArguments lines for `tm daemon serve`.
/// The plist rendering of [`serve_argv`]. Both supervisors build the argv the
/// same way, so a flag can never appear in one definition and not the other.
fn serve_args_xml(bin: &Path, cfg: &ServeConfig) -> String {
    serve_argv(bin, cfg)
        .iter()
        .map(|argument| format!("    <string>{}</string>\n", xml_escape(argument)))
        .collect()
}

/// PATH baked into the daemon plist. launchd starts agents with a bare PATH and
/// does NOT source the login-shell rc, so without this the daemon resolves a
/// different set of harness binaries than the user's login shell:
/// version-manager installs (mise/asdf/volta) vanish entirely (`pi` → "not
/// found", spawn fails) and a tool can silently fall back to a stale system copy
/// (an old `/opt/homebrew/bin/codex` that rejects the user's `~/.codex` config,
/// so the worker dies on launch and every send 400s). Resolve the user's login
/// PATH directly. A deploy often arrives through non-login SSH, whose minimal
/// PATH must not become the permanent launchd environment. The Team Machine
/// wrapper dirs that ride along are harmless because every harness spawn
/// re-derives a wrapper-free PATH (`path_without_wrappers`) before exec.
fn daemon_path(home: &Path) -> String {
    let login_path = crate::headless_cli::login_shell_path(home);
    daemon_path_from(
        login_path.as_deref().and_then(|path| path.to_str()),
        std::env::var("PATH").ok().as_deref(),
        home,
    )
}

/// Pure core of [`daemon_path`]: prefer the login-shell PATH, retain the
/// caller's PATH only when the login shell cannot provide one, then use a sane
/// arm64 default. Split out so it is testable without changing process state.
fn daemon_path_from(login: Option<&str>, current: Option<&str>, home: &Path) -> String {
    let local_bin = format!("{}/.local/bin", home.display());
    let base = match login
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .or_else(|| current.map(str::trim).filter(|path| !path.is_empty()))
    {
        Some(path) => path.to_string(),
        None => {
            format!("{local_bin}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        }
    };
    if base.split(':').any(|entry| entry == local_bin) {
        base
    } else {
        format!("{local_bin}:{base}")
    }
}

fn render_plist(bin: &Path, cfg: &ServeConfig, state: &Path, home: &Path, path: &str) -> String {
    let out_log = state.join("logs").join(crate::paths::DAEMON_OUT_LOG_FILE);
    let err_log = state.join("logs").join(crate::paths::DAEMON_ERR_LOG_FILE);
    let mut env = String::new();
    for (key, value) in daemon_environment(home, path) {
        env.push_str(&format!(
            "    <key>{}</key>\n    <string>{}</string>\n",
            xml_escape(&key),
            xml_escape(&value)
        ));
    }

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>{throttle}</integer>
  <!-- Interactive, NOT Background: Background makes launchd throttle CPU + I/O,
       which drags out cold start (reading the session store, spawning sidecars)
       and the hot PTY processing loop. This daemon serves an interactive UI. -->
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>WorkingDirectory</key>
  <string>{home}</string>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
  <key>StandardOutPath</key>
  <string>{out}</string>
  <key>StandardErrorPath</key>
  <string>{err}</string>
</dict>
</plist>
"#,
        label = LABEL,
        args = serve_args_xml(bin, cfg),
        throttle = THROTTLE_SECS,
        home = xml_escape(&home.to_string_lossy()),
        env = env,
        out = xml_escape(&out_log.to_string_lossy()),
        err = xml_escape(&err_log.to_string_lossy()),
    )
}

// --- launchd + process helpers ----------------------------------------------

fn external_launchd() -> Result<Option<crate::config::ExternalLaunchdConfig>> {
    Ok(crate::config::Config::load()?.daemon.external_launchd)
}

fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    Command::new("launchctl")
        .args(args)
        .output()
        .with_context(|| format!("run launchctl {}", args.join(" ")))
}

fn is_loaded() -> bool {
    is_label_loaded(LABEL)
}

fn is_label_loaded(label: &str) -> bool {
    launchctl(&["print", &service_target_for(label)])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub(crate) fn uid() -> u32 {
    // SAFETY: getuid is always safe — it reads the calling process's real uid.
    unsafe { libc::getuid() }
}

fn domain_target() -> String {
    format!("gui/{}", uid())
}

fn service_target() -> String {
    service_target_for(LABEL)
}

fn service_target_for(label: &str) -> String {
    format!("gui/{}/{label}", uid())
}

fn plist_path() -> Result<PathBuf> {
    plist_path_for(LABEL)
}

fn plist_path_for(label: &str) -> Result<PathBuf> {
    Ok(home_dir()?
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist")))
}

fn existing_plist_path() -> Option<PathBuf> {
    let current = plist_path().ok()?;
    if current.exists() {
        return Some(current);
    }
    let legacy = plist_path_for(LEGACY_LABEL).ok()?;
    legacy.exists().then_some(legacy)
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

/// SIGTERM (then SIGKILL) a manually-launched `tm daemon serve` so the daemon
/// can take over the pidfile + port. No-op if none is running.
fn stop_manual_serve(state: &Path) -> Result<()> {
    let pidfile = crate::paths::daemon_runtime_path_at(state, "serve.pid")?;
    let Ok(text) = std::fs::read_to_string(&pidfile) else {
        return Ok(());
    };
    let Ok(pid) = text.trim().parse::<i32>() else {
        return Ok(());
    };
    if pid <= 0 || pid == std::process::id() as i32 || !pid_is_live(pid) {
        return Ok(());
    }
    println!("stopping running `tm daemon serve` (pid {pid}) so the daemon can take over…");
    // SAFETY: kill with a valid pid + signal; we only signal a live serve pid.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    if wait_until(|| !pid_is_live(pid), Duration::from_secs(5)) {
        return Ok(());
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
    wait_until(|| !pid_is_live(pid), Duration::from_secs(2));
    Ok(())
}

fn pid_is_live(pid: i32) -> bool {
    // SAFETY: signal 0 only probes existence/permission, never delivers.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

// --- health probe -----------------------------------------------------------

fn wait_for_health(host: &str, port: u16, timeout: Duration) -> bool {
    let addr = format!("{host}:{port}");
    wait_until(|| http_status(&addr, "/health") == Some(200), timeout)
}

/// Minimal blocking HTTP/1.0 GET — returns the status code. Raw TCP keeps the
/// daemon manager dependency-free (mirrors how `pty.rs` talks to the daemon).
fn http_status(addr: &str, path: &str) -> Option<u16> {
    let (status, _) = http_get(addr, path, None)?;
    Some(status)
}

fn http_version(addr: &str) -> Option<VersionProbe> {
    let token = crate::serve::read_serve_token().ok()?;
    let (status, body) = http_get(addr, "/api/version", token.as_deref())?;
    if status != 200 {
        return None;
    }
    serde_json::from_str(&body).ok()
}

fn http_get(addr: &str, path: &str, token: Option<&str>) -> Option<(u16, String)> {
    let socket = addr.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&socket, Duration::from_millis(500)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(800)))
        .ok();
    stream
        .set_write_timeout(Some(Duration::from_millis(800)))
        .ok();
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n"
    )
    .ok()?;
    if let Some(token) = token {
        write!(stream, "Authorization: Bearer {token}\r\n").ok()?;
    }
    write!(stream, "\r\n").ok()?;
    let mut buf = Vec::with_capacity(256);
    let _ = stream.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let status = text
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    Some((status, body))
}

// --- readiness ---------------------------------------------------------------

/// One poll's view of the local boot, with process liveness already resolved so
/// [`StartupWatch::observe`] stays a pure decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StartupSighting {
    pid: u32,
    step: u64,
    /// The boot has not reached [`Phase::Serving`] yet.
    booting: bool,
    pid_live: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum StartupSignal {
    /// A boot in flight moved: it advanced its counter, appeared, or reached
    /// the serving phase. Whatever we were waiting on is still working.
    Advanced,
    /// A boot in flight disappeared without ever serving.
    Died,
    /// Nothing observable changed.
    Quiet,
}

/// Tracks the one boot currently in flight, so a wait can tell work from a
/// wedge. Only a boot we watched counts: the daemon already serving when the
/// wait starts is about to be replaced on purpose, and its exit is not a crash.
#[derive(Default)]
struct StartupWatch {
    /// pid and last step of the boot in flight, once one is visible.
    tracked: Option<(u32, u64)>,
    /// how many tracked boots died before they served.
    deaths: u32,
}

impl StartupWatch {
    fn observe(&mut self, sighting: Option<StartupSighting>) -> StartupSignal {
        if let Some(sighting) = sighting
            && sighting.booting
            && sighting.pid_live
        {
            return match self.tracked {
                Some((pid, step)) if pid == sighting.pid => {
                    if sighting.step > step {
                        self.tracked = Some((pid, sighting.step));
                        StartupSignal::Advanced
                    } else {
                        StartupSignal::Quiet
                    }
                }
                // a different pid is booting, so the one we were watching is
                // gone without ever having served.
                Some(_) => {
                    self.tracked = Some((sighting.pid, sighting.step));
                    self.deaths += 1;
                    StartupSignal::Died
                }
                None => {
                    self.tracked = Some((sighting.pid, sighting.step));
                    StartupSignal::Advanced
                }
            };
        }

        let Some((pid, _)) = self.tracked else {
            return StartupSignal::Quiet;
        };
        self.tracked = None;
        match sighting {
            // our boot finished its durable work and published its listener.
            // whether it actually answers is `/health`'s call, not ours.
            Some(sighting) if sighting.pid == pid && sighting.pid_live => StartupSignal::Advanced,
            _ => {
                self.deaths += 1;
                StartupSignal::Died
            }
        }
    }
}

/// Wait for `ready`, staying patient exactly as long as a booting daemon keeps
/// publishing progress (`src/startup_progress.rs`).
///
/// `idle_budget` bounds silence, not the boot. A daemon rehydrating a large
/// durable store takes as long as that machine's history takes, and every fixed
/// whole-boot deadline we have used was eventually too small for the biggest
/// machine in the fleet — which is how a healthy Alder-24 deploy got rolled back.
/// A dead, wedged, or crash-looping daemon publishes nothing new, so it still
/// fails at `idle_budget` rather than at the backstop.
pub(crate) fn wait_for_ready(
    label: &str,
    mut ready: impl FnMut() -> bool,
    idle_budget: Duration,
) -> bool {
    let started = Instant::now();
    let mut watch = StartupWatch::default();
    let mut last_progress = Instant::now();
    let mut last_report: Option<Instant> = None;
    loop {
        if ready() {
            return true;
        }
        let progress = crate::startup_progress::load();
        let sighting = progress.as_ref().map(|progress| StartupSighting {
            pid: progress.pid,
            step: progress.step,
            booting: progress.phase != crate::startup_progress::Phase::Serving,
            pid_live: pid_is_live(progress.pid as i32),
        });
        match watch.observe(sighting) {
            StartupSignal::Advanced => {
                last_progress = Instant::now();
                if last_report.is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
                    && let Some(progress) = progress
                {
                    eprintln!(
                        "{label}: daemon boot is working ({:?}{}), {}s elapsed",
                        progress.phase,
                        progress
                            .detail
                            .map(|detail| format!(", {detail}"))
                            .unwrap_or_default(),
                        started.elapsed().as_secs()
                    );
                    last_report = Some(Instant::now());
                }
            }
            StartupSignal::Died => {
                // launchd waits `THROTTLE_SECS` before relaunching, so give the
                // replacement its own silence budget rather than counting the
                // throttle against it.
                last_progress = Instant::now();
                if watch.deaths >= CRASH_LOOP_DEATHS {
                    eprintln!(
                        "{label}: daemon boot died {} times without serving; not waiting further",
                        watch.deaths
                    );
                    return false;
                }
                eprintln!("{label}: daemon boot exited before serving; waiting for the relaunch");
            }
            StartupSignal::Quiet => {}
        }
        if last_progress.elapsed() >= idle_budget {
            eprintln!(
                "{label}: no daemon boot progress for {}s",
                idle_budget.as_secs()
            );
            return false;
        }
        if started.elapsed() >= Duration::from_secs(READY_CEILING_SECS) {
            eprintln!("{label}: daemon still not ready after {READY_CEILING_SECS}s; giving up");
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Silence budget for a wait that must also absorb launchd's relaunch throttle
/// before the replacement can publish anything at all.
fn relaunch_idle_budget() -> Duration {
    Duration::from_secs((THROTTLE_SECS + RESTART_READY_SECS) as u64)
}

/// True when the supervisor holds the daemon job and is still bringing the
/// daemon back: the drain after SIGTERM (serve.info is already gone but the
/// old process lives), the exit-to-relaunch gap (launchd's `THROTTLE_SECS`
/// wait, or systemd's auto-restart delay) and the replacement's start before
/// it publishes any boot progress. A job that is not loaded, or that systemd
/// gave up on, is a stopped daemon and reports false. The supervised job serves the default state
/// directory, so a custom `TM_HOME` never asks it.
pub(crate) fn relaunch_pending() -> bool {
    if std::env::var_os("TM_HOME").is_some() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(config) = external_launchd() else {
            return false;
        };
        let target = config.map_or_else(service_target, |config| config.target);
        launchctl(&["print", &target])
            .ok()
            .is_some_and(|job| job.status.success())
    }
    #[cfg(target_os = "linux")]
    {
        daemon_systemd::show().is_ok_and(|properties| {
            properties.get("LoadState").map(String::as_str) == Some("loaded")
                && matches!(
                    properties.get("ActiveState").map(String::as_str),
                    Some("activating" | "deactivating")
                )
        })
    }
}

/// True while a supervised restart of the local daemon is under way: a boot
/// another process is publishing progress for, or the supervisor still holding
/// the job. An absent, stopped or in-process daemon is not a restart.
pub(crate) fn restart_in_progress() -> bool {
    crate::daemon_restart::launches_closed()
        || crate::startup_progress::load().is_some_and(|progress| {
            progress.phase != crate::startup_progress::Phase::Serving
                && progress.pid != std::process::id()
                && crate::session::pid_is_live(progress.pid)
        })
        || relaunch_pending()
}

/// The running daemon's `serve.info`, waiting out a supervised restart. Only a
/// positively observed restart is a dependency wait; an absent, stopped or
/// in-process daemon still fails at once with the original error.
pub(crate) fn load_serve_info_waiting() -> Result<crate::serve::ServeInfo> {
    crate::serve::ServeInfo::load().or_else(|error| {
        if !restart_in_progress() {
            return Err(error);
        }
        let abort = AtomicBool::new(false);
        if !wait_for_serving("tm client", &abort) {
            return Err(error).context("observed daemon restart did not become ready");
        }
        crate::serve::ServeInfo::load()
    })
}

/// True when the local daemon is bound and answering `/health`.
pub(crate) fn is_serving() -> bool {
    let Ok(info) = crate::serve::ServeInfo::load() else {
        return false;
    };
    pid_is_live(info.pid as i32) && http_status(&info.addr, "/health") == Some(200)
}

/// Block until the local daemon is serving again, or `abort` is set. Returns
/// true only for a daemon that came back.
///
/// For anything supervised alongside the daemon, a restart is a dependency
/// outage rather than its own failure, and this is how it waits one out. The
/// budget bounds SILENCE, not the boot, so a machine rehydrating a large
/// history keeps its wait as long as it is publishing progress.
pub(crate) fn wait_for_serving(label: &str, abort: &AtomicBool) -> bool {
    let served = wait_for_ready(
        label,
        || {
            abort.load(Ordering::SeqCst)
                || (!crate::daemon_restart::launches_closed() && is_serving())
        },
        relaunch_idle_budget(),
    );
    served && !abort.load(Ordering::SeqCst)
}

// --- misc helpers -----------------------------------------------------------

/// Poll `cond` every 100ms until it's true or `timeout` elapses.
pub(crate) fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Pull a value out of launchctl's `key = value` output.
fn grep_launchctl_value(text: &str, key: &str) -> Option<String> {
    let quoted = format!("\"{key}\"");
    let bare = format!("{key} ");
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with(&quoted) || line.starts_with(&bare) {
            let value = line.split('=').nth(1)?.trim().trim_end_matches(';').trim();
            return Some(value.to_string());
        }
    }
    None
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    crate::paths::atomic_write_private(path, content.as_bytes())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn print_dev_loop_hint() {
    println!("Check the service with `tm daemon status` and `tm daemon logs`.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_updates_require_target_identity_and_preserve_exact_artifact_bytes() {
        {
            let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();

            let transfer_id = "0123456789abcdef0123456789abcdef";
            let binary = b"binary-payload";
            let runtime = b"runtime-payload";
            let started = start_peer_update_transfer(
                transfer_id,
                &crate::federation::sha256_hex(binary),
                binary.len() as u64,
                "git-a",
                &crate::federation::sha256_hex(runtime),
                runtime.len() as u64,
            )
            .expect("start transfer");
            assert_eq!(
                started,
                PeerUpdateTransferProgress {
                    binary_received: 0,
                    runtime_received: 0,
                }
            );
            let first = &binary[..6];
            let second = &binary[6..];
            let first_offset = append_peer_update_transfer(
                transfer_id,
                crate::federation::PeerUpdateArtifact::Binary,
                0,
                first,
            )
            .expect("append first binary chunk");
            assert_eq!(first_offset, first.len() as u64);
            let (_, binary_path, runtime_path) = peer_update_transfer_paths().expect("paths");
            let mut interrupted_write = std::fs::OpenOptions::new()
                .append(true)
                .open(&binary_path)
                .expect("open interrupted transfer");
            interrupted_write
                .write_all(b"x")
                .expect("write uncommitted tail");
            interrupted_write
                .sync_data()
                .expect("sync interrupted tail");
            drop(interrupted_write);
            let resumed = start_peer_update_transfer(
                transfer_id,
                &crate::federation::sha256_hex(binary),
                binary.len() as u64,
                "git-a",
                &crate::federation::sha256_hex(runtime),
                runtime.len() as u64,
            )
            .expect("resume transfer");
            assert_eq!(
                resumed,
                PeerUpdateTransferProgress {
                    binary_received: first_offset,
                    runtime_received: 0,
                }
            );
            assert_eq!(
                std::fs::metadata(&binary_path)
                    .expect("binary metadata")
                    .len(),
                first_offset
            );
            let retried_offset = append_peer_update_transfer(
                transfer_id,
                crate::federation::PeerUpdateArtifact::Binary,
                0,
                first,
            )
            .expect("acknowledge identical retried chunk");
            assert_eq!(retried_offset, first_offset);
            assert!(
                append_peer_update_transfer(
                    transfer_id,
                    crate::federation::PeerUpdateArtifact::Binary,
                    0,
                    b"xxxxxx",
                )
                .is_err(),
                "a retried offset with different bytes must fail"
            );
            append_peer_update_transfer(
                transfer_id,
                crate::federation::PeerUpdateArtifact::Binary,
                first_offset,
                second,
            )
            .expect("append second binary chunk");
            append_peer_update_transfer(
                transfer_id,
                crate::federation::PeerUpdateArtifact::Runtime,
                0,
                runtime,
            )
            .expect("append runtime chunk");

            assert_eq!(std::fs::read(binary_path).expect("binary"), binary);
            assert_eq!(std::fs::read(runtime_path).expect("runtime"), runtime);
        }

        {
            // synthetic headers only: no real binary is read or executed here.
            let foreign: &[u8] = if cfg!(target_os = "macos") {
                &[
                    0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 62, 0,
                ]
            } else {
                &[0xcf, 0xfa, 0xed, 0xfe]
            };
            let error = super::verify_candidate_native_target(foreign).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("refused before staging"), "{message}");
            assert!(
                message.contains(&format!(
                    "needs a {}/{} artifact",
                    crate::federation::native_target_os(),
                    crate::federation::native_target_arch()
                )),
                "{message}"
            );

            let native: &[u8] = if cfg!(target_os = "macos") {
                &[0xcf, 0xfa, 0xed, 0xfe]
            } else if cfg!(target_arch = "x86_64") {
                &[
                    0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 62, 0,
                ]
            } else {
                &[
                    0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 183, 0,
                ]
            };
            super::verify_candidate_native_target(native).expect("native bytes pass");
            let unrecognized = super::verify_candidate_native_target(b"").unwrap_err();
            assert!(
                format!("{unrecognized:#}").contains("cannot authorize the candidate"),
                "{unrecognized:#}"
            );
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let current = dir.path().join("team-machine");
            let rollback = dir.path().join(".team-machine.peer-rollback");
            std::fs::write(&current, b"candidate").unwrap();
            std::fs::write(&rollback, b"previous").unwrap();
            let previous_sha256 = crate::federation::sha256_hex(b"previous");

            // Positive control first: the real rename restores the prior bytes.
            restore_peer_binary(&current, &rollback, &previous_sha256).unwrap();
            assert_eq!(std::fs::read(&current).unwrap(), b"previous");
            assert!(!rollback.exists());

            // Negative control: a corrupted rollback cannot report recovery.
            std::fs::write(&rollback, b"corrupt").unwrap();
            assert!(
                restore_peer_binary(&current, &rollback, &previous_sha256)
                    .unwrap_err()
                    .to_string()
                    .contains("sha256 mismatch")
            );
            assert_eq!(std::fs::read(&current).unwrap(), b"previous");
        }
    }

    #[test]
    fn supervisor_changes_require_persistent_login_home() {
        #[cfg(target_os = "linux")]
        let mut env = crate::test_env::EnvGuard::new();
        #[cfg(target_os = "linux")]
        env.remove_var("XDG_CONFIG_HOME");
        let root = tempfile::tempdir().unwrap();
        let real_home = root.path().join("real-home");
        let real_library = real_home.join("Library");
        std::fs::create_dir_all(&real_library).unwrap();
        let real_plist = real_library.join("LaunchAgents/com.team-machine.serve.plist");
        let persistent = Path::new("/var/lib/team-machine-state-test");
        let profile_home = root.path().join("profile-home");
        let profile_plist = profile_home.join("Library/LaunchAgents/com.team-machine.serve.plist");
        for op in ["install", "uninstall"] {
            super::validate_persistent_service_env(
                &real_home,
                &real_home,
                &real_plist,
                persistent,
                op,
            )
            .expect("normal user home passes");
            assert!(
                super::validate_persistent_service_env(
                    &profile_home,
                    &real_home,
                    &profile_plist,
                    persistent,
                    op,
                )
                .is_err()
            );
        }

        for temporary in [std::env::temp_dir(), root.path().join("repro-tm-home")] {
            assert!(
                super::validate_persistent_service_env(
                    &real_home,
                    &real_home,
                    &real_plist,
                    &temporary,
                    "install"
                )
                .is_err()
            );
        }

        #[cfg(unix)]
        {
            std::fs::create_dir(&profile_home).unwrap();
            std::os::unix::fs::symlink(&real_library, profile_home.join("Library")).unwrap();
            assert!(
                super::validate_persistent_service_env(
                    &profile_home,
                    &profile_home,
                    &profile_plist,
                    persistent,
                    "install"
                )
                .is_err()
            );
        }

        #[cfg(target_os = "linux")]
        {
            let config = root.path().join("external-config");
            env.set_var("XDG_CONFIG_HOME", &config);
            let unit = super::daemon_systemd::unit_path(&real_home);
            super::validate_persistent_service_env(
                &real_home, &real_home, &unit, persistent, "install",
            )
            .expect("configured unit path for the login home passes");
        }
    }
}
