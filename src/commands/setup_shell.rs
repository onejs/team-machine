use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::cli::SetupShellRequest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Zsh,
    Bash,
}

impl ShellKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
        }
    }

    fn rc_path(self, home: &Path) -> PathBuf {
        match self {
            Self::Zsh => home.join(".zshrc"),
            Self::Bash => home.join(".bashrc"),
        }
    }
}

const WRAPPER_START: &str = "# >>> tm setup-shell >>>";

pub(super) fn wrapper_setup_description() -> Result<Option<String>> {
    let Ok(shell) = resolve_shell(None) else {
        return Ok(None);
    };
    let home = home_dir()?;
    let rc = display_home(&home, &shell.rc_path(&home));
    Ok(Some(format!(
        "Setup adds a startup block to {rc}, installs a tm link in ~/.local/bin if needed, and adds Git guard blocks to ~/.zshenv, ~/.zlogin and ~/.bashrc. To stop wrapping, remove the `tm setup-shell` block from {rc} and open a new shell. Use `TM_NO_WRAP=1` to bypass a wrapper once."
    )))
}

pub(super) fn configured_wrappers() -> Result<Option<PathBuf>> {
    let Ok(shell) = resolve_shell(None) else {
        return Ok(None);
    };
    let rc = shell.rc_path(&home_dir()?);
    let contents = match fs::read_to_string(&rc) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", rc.display())),
    };
    if !contents.lines().any(|line| line == WRAPPER_START) {
        return Ok(None);
    }
    let snippet =
        crate::paths::state_dir()?.join(format!("shell/team-machine.{}.sh", shell.as_str()));
    let contents =
        fs::read_to_string(&snippet).with_context(|| format!("read {}", snippet.display()))?;
    let binary = crate::paths::installed_binary()?;
    if !binary.is_file()
        || !contents
            .lines()
            .any(|line| line == format!("export TM_COMMAND={}", shell_single_quote(&binary)))
    {
        bail!(
            "{} points to a different or missing tm binary",
            snippet.display()
        );
    }
    recorded_bin_dir(&contents)
        .map(Some)
        .context("wrapper startup script has no TM_BIN_DIR")
}

fn recorded_bin_dir(snippet: &str) -> Option<PathBuf> {
    let dir = snippet
        .lines()
        .find_map(|line| line.strip_prefix("export TM_BIN_DIR='"))
        .and_then(|quoted| quoted.strip_suffix('\''))?;
    Some(PathBuf::from(dir.replace("'\\''", "'")))
}

/// Rewrite every shell setup this home already has from what it installed: the
/// shell whose rc file carries the setup block, the wrapper dir its snippet
/// records, and the wrappers present there. The daemon runs this at boot, so a
/// deployed binary brings its shell files to every machine without changing a
/// machine's choices or opting a new one in.
pub(crate) fn refresh_installed_setup(home: &Path) -> Result<()> {
    let state_dir = crate::paths::state_dir()?;
    let tm_bin = crate::paths::installed_binary()?;
    let mut refreshed = false;
    for shell in [ShellKind::Zsh, ShellKind::Bash] {
        if let Some(plan) = installed_plan(home, &state_dir, &tm_bin, shell) {
            write_setup(&plan)?;
            refreshed = true;
        }
    }
    if !refreshed {
        refresh_git_guard_files(home)?;
    }
    Ok(())
}

fn installed_plan(
    home: &Path,
    state_dir: &Path,
    tm_bin: &Path,
    shell: ShellKind,
) -> Option<InstallPlan> {
    let rc_path = shell.rc_path(home);
    if !fs::read_to_string(&rc_path).is_ok_and(|rc| rc.lines().any(|line| line == WRAPPER_START)) {
        return None;
    }
    let shell_dir = state_dir.join("shell");
    let shell_snippet = shell_dir.join(format!("team-machine.{}.sh", shell.as_str()));
    let bin_dir = recorded_bin_dir(&fs::read_to_string(&shell_snippet).ok()?)?;
    let commands = WRAP_COMMANDS
        .iter()
        .filter(|command| bin_dir.join(command).is_file())
        .map(|command| command.to_string())
        .collect();
    Some(InstallPlan {
        shell,
        home: home.to_path_buf(),
        bin_dir,
        shell_dir,
        shell_snippet,
        rc_path,
        tm_bin: tm_bin.to_path_buf(),
        commands,
        daemon: DaemonInstall::None,
        dry_run: false,
    })
}

pub fn run(request: SetupShellRequest) -> Result<i32> {
    let shell = resolve_shell(request.shell.as_deref())?;
    let home = home_dir()?;
    let state_dir = crate::paths::state_dir()?;
    let bin_dir = request
        .bin_dir
        .clone()
        .unwrap_or_else(|| state_dir.join("bin"));
    let shell_dir = state_dir.join("shell");
    let shell_snippet = shell_dir.join(format!("team-machine.{}.sh", shell.as_str()));
    let rc_path = shell.rc_path(&home);
    // the wrappers are long-lived and exec this path on every `claude`/`codex`
    // launch, so they must name the installed binary. `current_exe()` here meant
    // running setup-shell from a fresh `target/release` build baked cargo's
    // output path into every wrapped session's launcher.
    let tm_bin = crate::paths::installed_binary()?;
    let commands = parse_wrap_commands(request.wrap.as_deref())?;
    let daemon = request.daemon.as_deref().unwrap_or("none");
    let daemon = parse_daemon(daemon)?;
    let mut plan = InstallPlan {
        shell,
        home,
        bin_dir,
        shell_dir,
        shell_snippet,
        rc_path,
        tm_bin,
        commands,
        daemon,
        dry_run: request.dry_run,
    };

    if !request.yes {
        if !io::stdin().is_terminal() {
            bail!("setup-shell needs --yes when stdin is not interactive");
        }
        plan = prompt_for_plan(plan)?;
    }

    // unspecified daemon args preserve the current bind, port, and token.
    apply_plan(&plan, || crate::commands::daemon::install(None, None, None))?;
    Ok(0)
}

pub fn check_actor_environment() -> i32 {
    let Some(session_id) = env::var_os("TM_SESSION") else {
        return 0;
    };
    let Some(session_id) = session_id.to_str() else {
        return 1;
    };
    let Some(token) = env::var_os("TM_TOKEN") else {
        return 1;
    };
    let Some(token) = token.to_str() else {
        return 1;
    };
    if crate::authorization::verified_session_actor(session_id, token, crate::session::now_ms())
        .is_err()
    {
        return 1;
    }
    let Ok(record) = crate::session::load_record(session_id) else {
        return 1;
    };
    let Some(wrapper_pid) = crate::process_env::proven_session_wrapper(&record) else {
        return 1;
    };

    let mut pid = std::process::id();
    for _ in 0..256 {
        if pid == wrapper_pid {
            return 0;
        }
        let Some(parent_pid) = crate::session::pid_parent(pid) else {
            return 1;
        };
        if parent_pid <= 1 || parent_pid == pid {
            return i32::from(parent_pid != wrapper_pid);
        }
        pid = parent_pid;
    }
    1
}

struct InstallPlan {
    shell: ShellKind,
    home: PathBuf,
    bin_dir: PathBuf,
    shell_dir: PathBuf,
    shell_snippet: PathBuf,
    rc_path: PathBuf,
    tm_bin: PathBuf,
    commands: Vec<String>,
    daemon: DaemonInstall,
    dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonInstall {
    None,
    /// Install under whichever supervisor this platform has. There is exactly
    /// one, so the choice is the platform's, not the user's.
    Supervisor,
}

/// The word `--daemon` accepts for this platform's supervisor.
#[cfg(target_os = "macos")]
const SUPERVISOR: &str = "launchd";
#[cfg(target_os = "linux")]
const SUPERVISOR: &str = "systemd";

fn resolve_shell(raw: Option<&str>) -> Result<ShellKind> {
    if let Some(raw) = raw
        && raw != "auto"
    {
        return ShellKind::parse(raw).with_context(|| format!("unsupported shell `{raw}`"));
    }
    let shell = env::var("SHELL").unwrap_or_default();
    let name = Path::new(&shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    ShellKind::parse(name).with_context(|| {
        format!("could not detect a supported shell from SHELL={shell:?}; pass --shell zsh or --shell bash")
    })
}

const WRAP_COMMANDS: [&str; 7] = ["claude", "codex", "opencode", "pi", "grok", "agy", "muse"];

fn parse_wrap_commands(raw: Option<&str>) -> Result<Vec<String>> {
    let raw = raw.unwrap_or("claude,codex");
    let mut commands = Vec::new();
    for part in raw.split(',') {
        let command = part.trim();
        if command.is_empty() {
            continue;
        }
        if command.contains('/') || command.contains(char::is_whitespace) {
            bail!("wrapper command `{command}` must be a plain executable name");
        }
        if !WRAP_COMMANDS.contains(&command) {
            bail!(
                "unsupported wrapper `{command}`; expected {}",
                WRAP_COMMANDS.join(",")
            );
        }
        if !commands.iter().any(|existing| existing == command) {
            commands.push(command.to_string());
        }
    }
    if commands.is_empty() {
        bail!("--wrap must include at least one command");
    }
    Ok(commands)
}

fn parse_daemon(raw: &str) -> Result<DaemonInstall> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => Ok(DaemonInstall::None),
        name if name == SUPERVISOR => Ok(DaemonInstall::Supervisor),
        "launchd" => bail!("launchd daemon install is only supported on macOS"),
        "systemd" => bail!("systemd daemon install is only supported on Linux"),
        other => bail!("unsupported daemon install `{other}`; expected none or {SUPERVISOR}"),
    }
}

fn prompt_for_plan(mut plan: InstallPlan) -> Result<InstallPlan> {
    println!("Team Machine shell setup");
    println!("shell: {}", plan.shell.as_str());
    println!("rc file: {}", display_home(&plan.home, &plan.rc_path));
    println!("wrappers: {}", plan.commands.join(", "));
    println!("daemon: {}", daemon_label(plan.daemon));
    println!();

    if !confirm("Install shell wrappers for these commands?", true)? {
        plan.commands.clear();
    }
    if confirm(
        &format!("Install a {SUPERVISOR} user daemon for `tm daemon serve`?"),
        false,
    )? {
        plan.daemon = DaemonInstall::Supervisor;
    }
    if !confirm("Apply this setup now?", true)? {
        bail!("setup cancelled");
    }
    Ok(plan)
}

fn confirm(prompt: &str, default: bool) -> Result<bool> {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    print!("{prompt} {suffix} ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let value = line.trim().to_ascii_lowercase();
    Ok(match value.as_str() {
        "" => default,
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    })
}

fn apply_plan(plan: &InstallPlan, install_daemon: impl FnOnce() -> Result<i32>) -> Result<()> {
    println!("Team Machine setup-shell plan:");
    println!("- shell: {}", plan.shell.as_str());
    println!(
        "- command: {} -> {}",
        display_home(
            &plan.home,
            &plan.home.join(".local/bin").join(crate::paths::BINARY_NAME)
        ),
        plan.tm_bin.display()
    );
    println!("- bin dir: {}", plan.bin_dir.display());
    println!("- shell snippet: {}", plan.shell_snippet.display());
    println!("- rc file: {}", plan.rc_path.display());
    println!("- wrappers: {}", plan.commands.join(", "));
    println!("- daemon: {}", daemon_label(plan.daemon));
    println!("- git guard: ~/.zshenv, ~/.zlogin and start of ~/.bashrc");
    if plan.shell == ShellKind::Zsh {
        println!("- tm on PATH for non-login ssh: ~/.zshenv (append-only, wrapper-safe)");
    }
    if plan.dry_run {
        println!("dry run: no files changed");
        return Ok(());
    }

    if plan.daemon != DaemonInstall::None {
        // daemon installation is the bootstrap for `.deploy/tm`. run it before
        // shell setup so a fresh install cannot validate a canonical binary
        // that has not been promoted yet.
        install_daemon()?;
    }
    write_setup(plan)?;

    println!("installed. restart your shell, or run:");
    println!("  . {}", shell_single_quote(&plan.shell_snippet));
    Ok(())
}

fn write_setup(plan: &InstallPlan) -> Result<()> {
    fs::create_dir_all(&plan.bin_dir)
        .with_context(|| format!("create {}", plan.bin_dir.display()))?;
    fs::create_dir_all(&plan.shell_dir)
        .with_context(|| format!("create {}", plan.shell_dir.display()))?;
    if plan.daemon == DaemonInstall::None {
        install_cli_links(&plan.home, &plan.tm_bin)?;
    }
    write_shell_snippet(plan)?;
    for command in &plan.commands {
        write_wrapper(plan, command)?;
    }
    update_rc_file(plan)?;
    update_tm_path_file(&plan.home, plan.shell)?;
    update_git_guard_files(&plan.home)
}

pub(crate) fn install_cli_links(home: &Path, installed: &Path) -> Result<()> {
    validate_installed_binary_name(installed)?;
    let metadata =
        fs::metadata(installed).with_context(|| format!("inspect {}", installed.display()))?;
    if !metadata.is_file() {
        bail!("installed binary is not a file: {}", installed.display());
    }
    let bin_dir = home.join(".local/bin");
    fs::create_dir_all(&bin_dir).with_context(|| format!("create {}", bin_dir.display()))?;
    let primary = bin_dir.join(crate::paths::BINARY_NAME);
    if primary == installed {
        return Ok(());
    }
    match fs::symlink_metadata(&primary) {
        Ok(metadata) if metadata.file_type().is_symlink() => {}
        Ok(_) => {
            bail!(
                "refusing to replace non-symlink command at {}; move it aside and retry",
                primary.display()
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("inspect {}", primary.display())),
    }
    if fs::read_link(&primary).ok().as_deref() == Some(installed) {
        return Ok(());
    }
    let staged = primary.with_file_name(format!(".tm.link-{}", std::process::id()));
    if fs::symlink_metadata(&staged).is_ok() {
        bail!("staged command link already exists at {}", staged.display());
    }
    std::os::unix::fs::symlink(installed, &staged)
        .with_context(|| format!("link {} -> {}", staged.display(), installed.display()))?;
    if let Err(error) = fs::rename(&staged, &primary) {
        let _ = fs::remove_file(&staged);
        return Err(error).with_context(|| format!("replace {}", primary.display()));
    }
    Ok(())
}

fn validate_installed_binary_name(installed: &Path) -> Result<()> {
    if installed.file_name() != Some(std::ffi::OsStr::new(crate::paths::BINARY_NAME)) {
        bail!(
            "installed Team Machine binary must be named `{}`: {}",
            crate::paths::BINARY_NAME,
            installed.display()
        );
    }
    Ok(())
}

fn write_shell_snippet(plan: &InstallPlan) -> Result<()> {
    // this snippet only sets up PATH so the wrappers in TM_BIN_DIR are
    // found, plus the env vars they need. it deliberately does NOT define any
    // account/convenience shell functions (c, cx, cwork, ...). those are
    // user-owned: define them in your own ~/.zshrc using the `tm account
    // env <provider> <account>` and `tm account use ...` subcommands.
    let interactive_path_guard = match plan.shell {
        ShellKind::Zsh => {
            r#"# Repository toolchain hooks such as mise can rebuild PATH after this file is
# sourced. Restore the wrapper immediately before command lookup so direct
# `claude`/`codex` launches cannot silently bypass Team Machine.
autoload -Uz add-zsh-hook
add-zsh-hook -d preexec __team_machine_path_front 2>/dev/null || true
add-zsh-hook preexec __team_machine_path_front
"#
        }
        ShellKind::Bash => "",
    };
    let stale_nested_process_env = std::iter::once(crate::headless_cli::NO_WRAP_ENV)
        .chain(
            crate::process_env::CLAUDE_PARENT_IDENTITY_ENV
                .iter()
                .copied(),
        )
        .collect::<Vec<_>>()
        .join(" ");
    let content = format!(
        r#"# generated by `tm setup-shell`
export TM_BIN_DIR={bin_dir}
export TM_COMMAND={tm_bin}
# a gui terminal can outlive the Team Machine session that launched it and copy
# that dead actor and its internal no-wrap marker into unrelated new tabs. keep
# them only when this shell is actually below the recorded live session wrapper.
if [ -z "${{TM_SESSION:-}}" ] || ! "$TM_COMMAND" _shell-env-check >/dev/null 2>&1; then
  unset TM_SESSION TM_TOKEN TM_ROLE TM_ROLE_TOKEN TM_AGENT TM_PERMISSIONS TM_MACHINE_ID
  unset {stale_nested_process_env}
fi
# the wrapper dir must be FIRST, not merely present. a shell that inherits a
# PATH already holding it behind another `claude`/`codex` (~/.local/bin, a
# version manager's shims) would otherwise run the real CLI, and the session is
# silently never captured. drop any inherited copy, then take the front.
__team_machine_path_front() {{
  case "$PATH" in
    "$TM_BIN_DIR"|"$TM_BIN_DIR:"*) return ;;
  esac
  case ":$PATH:" in
    *":$TM_BIN_DIR:"*)
      PATH=":$PATH:"
      PATH=${{PATH//":$TM_BIN_DIR:"/:}}
      PATH=${{PATH#:}}
      PATH=${{PATH%:}}
      ;;
  esac
  if [ -n "$PATH" ]; then
    export PATH="$TM_BIN_DIR:$PATH"
  else
    export PATH="$TM_BIN_DIR"
  fi
}}
__team_machine_path_front
{interactive_path_guard}
"#,
        bin_dir = shell_single_quote(&plan.bin_dir),
        tm_bin = shell_single_quote(&plan.tm_bin),
        interactive_path_guard = interactive_path_guard,
        stale_nested_process_env = stale_nested_process_env,
    );
    write_text(&plan.shell_snippet, &content)?;
    Ok(())
}

fn write_wrapper(plan: &InstallPlan, command: &str) -> Result<()> {
    let path = plan.bin_dir.join(command);
    let autoupdate_pin: String = crate::harness::Harness::parse(command)
        .into_iter()
        .flat_map(crate::harness::Harness::autoupdate_opt_out)
        .map(|(key, value)| format!("export {key}={value}\n"))
        .collect();
    let content = format!(
        r#"#!/bin/sh
# generated by `tm setup-shell`
set -eu
wrapper_dir=$(CDPATH= cd -P -- "$(dirname -- "$0")" && pwd)
clean_path=
clean_path_set=false
old_ifs=$IFS
IFS=:
for part in $PATH; do
  part_dir=$part
  if [ -n "$part" ]; then
    part_dir=$(CDPATH= cd -P -- "$part" 2>/dev/null && pwd || printf '%s\n' "$part")
  fi
  if [ "$part_dir" = "$wrapper_dir" ]; then
    continue
  fi
  if [ "$clean_path_set" = false ]; then
    clean_path=$part
    clean_path_set=true
  else
    clean_path=$clean_path:$part
  fi
done
IFS=$old_ifs
real_command=$(PATH=$clean_path command -v "{command}" || true)
if [ -z "$real_command" ]; then
  echo "Team Machine: original {command} not found after removing $wrapper_dir from PATH" >&2
  exit 127
fi
{credential_pin}{autoupdate_pin}# a child shell can put the tracking shim back on PATH.
if [ -n "${{TM_NO_WRAP:-}}" ]; then
  PATH=$clean_path exec "$real_command" "$@"
fi
{passthrough}
TM_RUNNER="{command}" PATH=$clean_path exec {tm_bin} _session --permissions admin --harness "{command}" -- "$real_command" "$@"
"#,
        tm_bin = shell_single_quote(&plan.tm_bin),
        passthrough = wrapper_passthrough_block(command),
        credential_pin = wrapper_credential_pin(command),
    );
    write_text(&path, &content)?;
    let mut perms = fs::metadata(&path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms)?;
    Ok(())
}

/// The credential backend a wrapped CLI must run with on every path through
/// its wrapper.
///
/// The pass-through branches and the `TM_NO_WRAP` branch exec the real binary
/// directly, so they run with whatever environment the caller's shell happens
/// to carry. That is safe for most CLIs but not for Muse Code: its default
/// backend pulls the profile's `auth.json` token into one macOS keychain item
/// shared by every profile, silently collapsing them all onto one account
/// (see `accounts::muse_profile_env`). Pin the file backend for the whole
/// wrapper — the account environment a Team Machine launch carries sets the
/// same value, so both routes agree.
fn wrapper_credential_pin(command: &str) -> &'static str {
    match command {
        "muse" => "export TBH_CREDENTIAL_BACKEND=file\n",
        _ => "",
    }
}

fn wrapper_passthrough_block(command: &str) -> &'static str {
    match command {
        "claude" => {
            r#"for arg in "$@"; do
  case "$arg" in
    --)
      break
      ;;
    -*)
      continue
      ;;
    auth|install|mcp|plugin|plugins|project|setup-token|ultrareview|update|upgrade|doctor|agents|auto-mode|help)
      PATH=$clean_path exec "$real_command" "$@"
      ;;
  esac
  break
done
case "${1-}" in
  -h|--help|-v|--version)
    PATH=$clean_path exec "$real_command" "$@"
    ;;
esac
"#
        }
        "grok" => {
            r#"for arg in "$@"; do
  case "$arg" in
    --)
      break
      ;;
    -*)
      continue
      ;;
    agent|completions|doctor|du|export|help|inspect|leader|login|logout|mcp|memory|models|plugin|sessions|setup|trace|update|version|worktree|wrap)
      PATH=$clean_path exec "$real_command" "$@"
      ;;
  esac
  break
done
case "${1-}" in
  -h|--help|-v|--version)
    PATH=$clean_path exec "$real_command" "$@"
    ;;
esac
"#
        }
        "agy" => {
            r#"for arg in "$@"; do
  case "$arg" in
    --)
      break
      ;;
    -*)
      continue
      ;;
    agent|agents|changelog|help|install|mcp|models|plugin|plugins|update)
      PATH=$clean_path exec "$real_command" "$@"
      ;;
  esac
  break
done
case "${1-}" in
  -h|--help|-v|--version)
    PATH=$clean_path exec "$real_command" "$@"
    ;;
esac
"#
        }
        "muse" => {
            r#"for arg in "$@"; do
  case "$arg" in
    --)
      break
      ;;
    -*)
      continue
      ;;
    auth|config|exec|export|init|login|logout|mcp|plugins|sandbox|schema|serve|session-message|skills|trace)
      PATH=$clean_path exec "$real_command" "$@"
      ;;
  esac
  break
done
case "${1-}" in
  -h|--help|-V|--version)
    PATH=$clean_path exec "$real_command" "$@"
    ;;
esac
"#
        }
        _ => "",
    }
}

fn update_rc_file(plan: &InstallPlan) -> Result<()> {
    let marker_start = WRAPPER_START;
    let marker_end = "# <<< tm setup-shell <<<";
    let block = format!(
        "{marker_start}\n[ -r {snippet} ] && . {snippet}\n{marker_end}\n",
        snippet = shell_single_quote(&plan.shell_snippet)
    );
    let existing = fs::read_to_string(&plan.rc_path).unwrap_or_default();
    let next = replace_marked_block(&existing, marker_start, marker_end, &block);
    if existing != next {
        write_rc_text(&plan.rc_path, &next)?;
    }
    Ok(())
}

/// Make `tm` and the mise toolchain (node) reachable for non-login ssh
/// commands (`ssh <machine> tm ...`), which source `~/.zshenv` but never
/// `~/.zshrc` or `~/.zprofile`. Appends the tm symlink dir (`~/.local/bin`)
/// and the mise shims dir when missing, and only those dirs: never the wrapper
/// dir, so wrapped `claude`/`codex` launches keep resolving through their
/// wrappers, and never anything already on PATH, so no existing resolution
/// order changes. Appending (not prepending) is what makes that safe: the
/// lookup only gains a fallback. zsh-only: bash has no equivalent file for
/// non-interactive non-login shells (it reads only `$BASH_ENV`, which the
/// session owns per-launch), so a bash setup leaves remote `tm` to `zsh -lc`.
fn update_tm_path_file(home: &Path, shell: ShellKind) -> Result<()> {
    if shell != ShellKind::Zsh {
        return Ok(());
    }
    let marker_start = "# >>> tm command PATH >>>";
    let marker_end = "# <<< tm command PATH <<<";
    let block = format!(
        "{marker_start}\n\
         # non-login ssh (`ssh <machine> tm ...`) never reads ~/.zshrc or\n\
         # ~/.zprofile, so append the tm symlink dir and the mise shims here.\n\
         # only these dirs: never the wrapper dir, so agent commands keep\n\
         # resolving through their wrappers.\n\
         case \":$PATH:\" in\n  \
         *\":$HOME/.local/bin:\"*) ;;\n  \
         *) export PATH=\"$PATH:$HOME/.local/bin\" ;;\n\
         esac\n\
         case \":$PATH:\" in\n  \
         *\":$HOME/.local/share/mise/shims:\"*) ;;\n  \
         *) [ -d \"$HOME/.local/share/mise/shims\" ] && export PATH=\"$PATH:$HOME/.local/share/mise/shims\" ;;\n\
         esac\n\
         {marker_end}\n"
    );
    let path = home.join(".zshenv");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let next = replace_marked_block(&existing, marker_start, marker_end, &block);
    if existing != next {
        write_rc_text(&path, &next)?;
    }
    Ok(())
}

/// Source the git guard's PATH snippet (src/git_guard.rs) from the tail of
/// the zsh files that run after anything can reorder PATH: `~/.zshenv` for
/// every zsh, `~/.zlogin` for login shells after /etc/zprofile's path_helper.
/// The zsh block stays last. bash reads .bashrc for ssh commands, so its block
/// precedes any early return for noninteractive shells.
pub(crate) fn update_git_guard_files(home: &Path) -> Result<()> {
    crate::git_guard::install_shims()?;
    let marker_start = GIT_GUARD_START;
    let marker_end = "# <<< tm git-guard <<<";
    let front = shell_single_quote(&crate::git_guard::front_script()?);
    let block = format!(
        "{marker_start}\n# keep last: puts Team Machine's git guard back first in agent sessions\n[ -r {front} ] && . {front}\n{marker_end}\n"
    );
    for name in [".zshenv", ".zlogin"] {
        let path = home.join(name);
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let without = replace_marked_block(&existing, marker_start, marker_end, "");
        let next = replace_marked_block(&without, marker_start, marker_end, &block);
        if existing != next {
            write_rc_text(&path, &next)?;
        }
    }
    let path = home.join(".bashrc");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let without = replace_marked_block(&existing, marker_start, marker_end, "");
    let next = format!("{block}{}", without.trim_start_matches('\n'));
    if existing != next {
        write_rc_text(&path, &next)?;
    }
    Ok(())
}

const GIT_GUARD_START: &str = "# >>> tm git-guard >>>";

fn refresh_git_guard_files(home: &Path) -> Result<()> {
    // keep deployed guards current without opting a new user into shell edits.
    if [".zshenv", ".zlogin", ".bashrc"].iter().any(|name| {
        fs::read_to_string(home.join(name)).is_ok_and(|text| text.contains(GIT_GUARD_START))
    }) {
        update_git_guard_files(home)?;
    }
    Ok(())
}

fn replace_marked_block(existing: &str, start: &str, end: &str, block: &str) -> String {
    if let Some(start_idx) = existing.find(start)
        && let Some(relative_end) = existing[start_idx..].find(end)
    {
        let end_idx = start_idx + relative_end + end.len();
        let mut out = String::new();
        out.push_str(&existing[..start_idx]);
        out.push_str(block);
        let rest = &existing[end_idx..];
        out.push_str(rest.trim_start_matches('\n'));
        return out;
    }
    let mut out = existing.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(block);
    out
}

fn write_text(path: &Path, content: &str) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|existing| existing == content) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = tmp_path(path);
    fs::write(&tmp, content).with_context(|| format!("write {}", tmp.display()))?;
    if let Ok(metadata) = fs::metadata(path) {
        fs::set_permissions(&tmp, metadata.permissions())
            .with_context(|| format!("preserve permissions for {}", path.display()))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

fn write_rc_text(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    if fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        fs::write(path, content).with_context(|| format!("write {}", path.display()))?;
        return Ok(());
    }
    write_text(path, content)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name: OsString = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("team-machine.tmp"));
    name.push(".tmp");
    path.with_file_name(name)
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn shell_single_quote(path: &Path) -> String {
    shell_single_quote_str(&path.to_string_lossy())
}

fn shell_single_quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn daemon_label(daemon: DaemonInstall) -> &'static str {
    match daemon {
        DaemonInstall::None => "none",
        DaemonInstall::Supervisor => SUPERVISOR,
    }
}

fn display_home(home: &Path, path: &Path) -> String {
    path.strip_prefix(home)
        .map(|rest| format!("~/{}", rest.display()))
        .unwrap_or_else(|_| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_executable(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    // a deploy refreshes every machine's shell setup at daemon boot; it must keep
    // the machine's own wrapper set (a default set would unwrap opencode).
    #[test]
    fn installed_plan_keeps_the_recorded_wrapper_set() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let state = home.join("state");
        let bin_dir = home.join("it's bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        for name in ["opencode", "claude", "bootstrap-machine.sh"] {
            std::fs::write(bin_dir.join(name), "").unwrap();
        }
        let tm_bin = home.join("tm");
        assert!(installed_plan(home, &state, &tm_bin, ShellKind::Zsh).is_none());
        std::fs::write(home.join(".zshrc"), format!("{WRAPPER_START}\n")).unwrap();
        std::fs::create_dir_all(state.join("shell")).unwrap();
        std::fs::write(
            state.join("shell/team-machine.zsh.sh"),
            format!("export TM_BIN_DIR={}\n", shell_single_quote(&bin_dir)),
        )
        .unwrap();
        let plan = installed_plan(home, &state, &tm_bin, ShellKind::Zsh).unwrap();
        assert_eq!(plan.bin_dir, bin_dir);
        assert_eq!(plan.commands, ["claude", "opencode"]);
        assert!(installed_plan(home, &state, &tm_bin, ShellKind::Bash).is_none());
    }

    #[test]
    fn shell_wrappers_preserve_config_symlinks_and_native_commands() {
        {
            let dir = tempfile::tempdir().unwrap();
            let real_bin = dir.path().join("real-bin");
            std::fs::create_dir_all(&real_bin).unwrap();
            let plan = InstallPlan {
                shell: ShellKind::Zsh,
                home: dir.path().to_path_buf(),
                bin_dir: dir.path().join("bin"),
                shell_dir: dir.path().join("shell"),
                shell_snippet: dir.path().join("shell").join("team-machine.zsh.sh"),
                rc_path: dir.path().join(".zshrc"),
                tm_bin: dir.path().join("tm"),
                commands: vec!["claude".to_string()],
                daemon: DaemonInstall::None,
                dry_run: false,
            };
            std::fs::create_dir_all(&plan.bin_dir).unwrap();
            write_executable(
                &plan.tm_bin,
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$TM_CAPTURE\"\nprintf '%s\\n' \"$PATH\" > \"$PATH_CAPTURE\"\nprintf '%s\\n' \"$TM_RUNNER\" > \"$RUNNER_CAPTURE\"\n",
            );
            write_executable(
                &real_bin.join("claude"),
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$REAL_CAPTURE\"\n",
            );
            write_wrapper(&plan, "claude").unwrap();
            let capture = dir.path().join("tm-args");
            let path_capture = dir.path().join("tm-path");
            let runner_capture = dir.path().join("runner");
            let real_capture = dir.path().join("real-args");
            let output = std::process::Command::new(plan.bin_dir.join("claude"))
                .args(["--model", "test-model"])
                .env(
                    "PATH",
                    format!(
                        "{}:{}:/usr/bin:/bin",
                        plan.bin_dir.display(),
                        real_bin.display()
                    ),
                )
                .env("TM_CAPTURE", &capture)
                .env("PATH_CAPTURE", &path_capture)
                .env("RUNNER_CAPTURE", &runner_capture)
                .env("REAL_CAPTURE", &real_capture)
                .env_remove(crate::headless_cli::NO_WRAP_ENV)
                .output()
                .unwrap();

            assert!(output.status.success());
            assert_eq!(
                std::fs::read_to_string(capture).unwrap(),
                format!(
                    "_session\n--permissions\nadmin\n--harness\nclaude\n--\n{}\n--model\ntest-model\n",
                    real_bin.join("claude").display()
                )
            );
            assert_eq!(
                std::fs::read_to_string(path_capture).unwrap(),
                format!("{}:/usr/bin:/bin\n", real_bin.display())
            );
            assert!(!real_capture.exists());
            assert_eq!(std::fs::read_to_string(runner_capture).unwrap(), "claude\n");
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("dotfiles").join("zshrc");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, "# existing\n").unwrap();
            let link = dir.path().join(".zshrc");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let plan = InstallPlan {
                shell: ShellKind::Zsh,
                home: dir.path().to_path_buf(),
                bin_dir: dir.path().join("bin"),
                shell_dir: dir.path().join("shell"),
                shell_snippet: dir.path().join("shell").join("team-machine.zsh.sh"),
                rc_path: link.clone(),
                tm_bin: dir.path().join("tm"),
                commands: vec!["claude".to_string()],
                daemon: DaemonInstall::None,
                dry_run: false,
            };

            update_rc_file(&plan).unwrap();

            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            let target_text = std::fs::read_to_string(&target).unwrap();
            assert!(target_text.contains("# >>> tm setup-shell >>>"));
            assert!(target_text.contains("# existing"));
        }

        // Non-login `zsh -c` (what sshd runs) sources `~/.zshenv` on its own, so
        // this exercises the production path: `tm` resolves out of the appended
        // dir while a wrapper-dir `claude` keeps its existing precedence. It is
        // the live half of "cannot unwrap claude/codex fleet-wide".
        {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            update_tm_path_file(home, ShellKind::Zsh).unwrap();

            let local_bin = home.join(".local/bin");
            std::fs::create_dir_all(&local_bin).unwrap();
            let wrappers = home.join("wrappers");
            std::fs::create_dir_all(&wrappers).unwrap();
            let mise_shims = home.join(".local/share/mise/shims");
            std::fs::create_dir_all(&mise_shims).unwrap();
            for path in [
                local_bin.join("tm"),
                wrappers.join("claude"),
                mise_shims.join("node"),
            ] {
                std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
                let mut permissions = std::fs::metadata(&path).unwrap().permissions();
                permissions.set_mode(0o755);
                std::fs::set_permissions(&path, permissions).unwrap();
            }

            let out = std::process::Command::new("zsh")
                .arg("-c")
                .arg("command -v tm; command -v claude; command -v node")
                .env("HOME", home)
                .env("ZDOTDIR", home)
                .env("PATH", format!("{}:/usr/bin:/bin", wrappers.display()))
                .output()
                .unwrap();
            assert!(out.status.success(), "zsh failed: {out:?}");
            let stdout = String::from_utf8(out.stdout).unwrap();
            let mut lines = stdout.lines();
            assert_eq!(
                lines.next(),
                Some(local_bin.join("tm").to_str().unwrap()),
                "tm must resolve out of the appended dir: {stdout}"
            );
            assert_eq!(
                lines.next(),
                Some(wrappers.join("claude").to_str().unwrap()),
                "the wrapper must keep its precedence: {stdout}"
            );
            assert_eq!(
                lines.next(),
                Some(mise_shims.join("node").to_str().unwrap()),
                "node must resolve out of the appended mise shims: {stdout}"
            );
        }
    }

    /// The Muse CLI's default credential backend migrates a profile's
    /// `auth.json` token into one macOS keychain item shared by every profile,
    /// collapsing them onto one account. `accounts::muse_profile_env` pins the
    /// file backend for Team Machine sessions; the shell wrapper is the other
    /// way a bare `muse` starts, so every path through it must pin the same
    /// value and must override a caller that has it unset or wrong.
    #[test]
    fn muse_wrapper_pins_credentials_and_disables_self_update() {
        assert!(parse_wrap_commands(Some("muse")).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let real_bin = dir.path().join("real-bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        let plan = InstallPlan {
            shell: ShellKind::Zsh,
            home: dir.path().to_path_buf(),
            bin_dir: dir.path().join("bin"),
            shell_dir: dir.path().join("shell"),
            shell_snippet: dir.path().join("shell").join("team-machine.zsh.sh"),
            rc_path: dir.path().join(".zshrc"),
            tm_bin: dir.path().join("tm"),
            commands: vec!["muse".to_string()],
            daemon: DaemonInstall::None,
            dry_run: false,
        };
        std::fs::create_dir_all(&plan.bin_dir).unwrap();
        write_executable(&plan.tm_bin, "#!/bin/sh\nexit 0\n");
        write_executable(
            &real_bin.join("muse"),
            "#!/bin/sh\nprintf '%s\\n' \"$TBH_CREDENTIAL_BACKEND\" \"$MUSE_NO_AUTO_UPDATE\" \"$MUSE_LAUNCHER_INSTALL\" > \"$REAL_CAPTURE\"\n",
        );
        write_wrapper(&plan, "muse").unwrap();
        let path = format!(
            "{}:{}:/usr/bin:/bin",
            plan.bin_dir.display(),
            real_bin.display()
        );

        // every direct-exec path: one-shot pass-throughs, --help, and the
        // no-wrap shortcut for a shell already inside a Team Machine launch.
        for (label, args, no_wrap) in [
            ("exec", vec!["exec", "hi"], false),
            ("help", vec!["--help"], false),
            ("login", vec!["login"], false),
            ("exec-no-wrap", vec!["exec", "hi"], true),
        ] {
            let capture = dir.path().join(format!("real-cred-{label}"));
            let mut command = std::process::Command::new(plan.bin_dir.join("muse"));
            command
                .args(&args)
                .env("PATH", &path)
                .env("REAL_CAPTURE", &capture)
                .env("TBH_CREDENTIAL_BACKEND", "keychain")
                .env("MUSE_NO_AUTO_UPDATE", "0")
                .env("MUSE_LAUNCHER_INSTALL", "1");
            if no_wrap {
                command.env(crate::headless_cli::NO_WRAP_ENV, "1");
            } else {
                command.env_remove(crate::headless_cli::NO_WRAP_ENV);
            }
            let status = command.status().unwrap();
            assert!(status.success(), "{label}");
            assert_eq!(
                std::fs::read_to_string(&capture).unwrap(),
                "file\n1\n0\n",
                "{label}: the wrapper must pin credentials and disable updates"
            );
        }
    }

    // a shell that inherits a PATH already holding the wrapper dir behind
    // another `claude` runs the real CLI and is never captured: no session, no
    // banner, and nothing to notice. run the snippet for real in both shells we
    // generate for and check where the dir lands.
}
