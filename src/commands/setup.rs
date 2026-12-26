use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

use crate::accounts::{AccountAdapter, AccountProvider};
use crate::serve::ServeInfo;

pub(super) const BUN_INSTALL: &str = "curl -fsSL https://bun.sh/install | bash -s -- bun-v1.5.0";

pub(super) fn check_bun() -> Result<String> {
    let program = super::cloud_writer::bun_program();
    let output = Command::new(&program).arg("--version").output()?;
    ensure!(output.status.success(), "{} did not run", program.display());
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

pub(crate) struct ProviderStatus {
    pub provider: AccountProvider,
    pub version: Option<String>,
    pub sign_in: Option<bool>,
}

pub(crate) fn providers() -> Vec<ProviderStatus> {
    std::thread::scope(|scope| {
        ["claude", "codex", "opencode", "grok", "agy", "muse"]
            .map(|name| scope.spawn(move || inspect_provider(name)))
            .into_iter()
            .map(|probe| probe.join().expect("provider probe"))
            .collect()
    })
}

fn inspect_provider(name: &str) -> ProviderStatus {
    let provider = AccountProvider::named(name);
    let version = crate::scripts::harness_version(name)
        .ok()
        .flatten()
        .and_then(|v| {
            v.installed
                .then(|| v.version.unwrap_or_else(|| "version unavailable".into()))
        });
    let sign_in = version.as_ref().and_then(|_| {
        let cfg = super::account::load_account_config(None).ok()?;
        let home = crate::accounts::active_account_home(cfg.as_ref(), &provider).ok()?;
        crate::scripts::harness_signed_in(
            name,
            home.as_deref().map(std::path::Path::new),
            None,
            true,
            None,
        )
        .ok()
        .flatten()
        .and_then(|s| s.signed_in)
    });
    ProviderStatus {
        provider,
        version,
        sign_in,
    }
}

pub(crate) fn sign_in_command(provider: AccountAdapter) -> &'static str {
    match provider {
        AccountAdapter::Claude => "claude auth login",
        AccountAdapter::Codex => "codex login",
        AccountAdapter::Opencode => "opencode auth login",
        AccountAdapter::Grok => "grok login",
        AccountAdapter::Agy => "agy",
        AccountAdapter::Muse => "muse login",
        AccountAdapter::Unsupported => unreachable!("built-in providers only"),
    }
}

pub(crate) fn display_label(provider: AccountAdapter) -> &'static str {
    match provider {
        AccountAdapter::Claude => "Claude",
        AccountAdapter::Codex => "Codex",
        AccountAdapter::Opencode => "OpenCode",
        AccountAdapter::Grok => "Grok",
        AccountAdapter::Agy => "Gemini",
        AccountAdapter::Muse => "Muse",
        AccountAdapter::Unsupported => unreachable!("built-in providers only"),
    }
}

fn setup_owns_principals() -> Result<bool> {
    Ok(crate::federation::Network::load()?.is_none()
        && crate::federation::PeerRecord::load_all()?.is_empty()
        && crate::cloud_outbox::CloudWriterConfig::load_installed()?.is_none()
        && !crate::cloud_outbox::is_disabled()?)
}

pub(super) fn needs_setup() -> Result<bool> {
    Ok(!crate::paths::config_dir()?
        .join("principals/local.yaml")
        .try_exists()?
        && setup_owns_principals()?)
}

/// a standalone machine's owner grants for its CLI and app; setup and daemon start both write them,
/// so a daemon installed without `tm setup` still lets its own app in.
pub(crate) fn install_principals() -> Result<()> {
    let root = crate::paths::state_dir()?;
    let _lock = crate::session_id::FileLock::acquire(&root.join("setup-authority.lock"))?;
    if !setup_owns_principals()? {
        return Ok(());
    }
    let machine = crate::machine::Machine::load_or_init()?;
    let principals = crate::paths::config_dir()?.join("principals");
    std::fs::create_dir_all(&principals)?;
    for (name, body) in [
        (
            "local.yaml",
            "schema: 1\nkind: local_cli\npermissions: global:admin\n".to_string(),
        ),
        (
            "app.yaml",
            format!(
                "schema: 1\nkind: service\nsubject: daemon-client@{}\npermissions: global:admin\n",
                machine.id()
            ),
        ),
    ] {
        let path = principals.join(name);
        if !path.try_exists()? {
            let mut staged = tempfile::NamedTempFile::new_in(&principals)?;
            staged.write_all(body.as_bytes())?;
            staged
                .persist_noclobber(&path)
                .with_context(|| format!("write {}", path.display()))?;
        }
    }
    Ok(())
}

pub fn run(yes: bool) -> Result<i32> {
    ensure!(
        yes || io::stdin().is_terminal(),
        "run `tm setup` in a terminal or use `tm setup --yes`"
    );
    check_bun().with_context(|| {
        format!("Bun is required. Run `{BUN_INSTALL}`, then run `tm setup` again")
    })?;
    println!("Team Machine setup");
    crate::paths::create_state_dir()?;
    install_principals()?;
    let cwd = std::env::current_dir()?;
    crate::config_engine::runtime_snapshot(&cwd)?;
    println!("Checking installed coding agents…");
    let mut providers = providers();
    let mut first_provider = None;
    for status in &providers {
        let name = status.provider.as_str();
        let Some(version) = &status.version else {
            println!("  {name}   not installed");
            continue;
        };
        let sign_in = match status.sign_in {
            Some(true) => {
                first_provider.get_or_insert(name.to_owned());
                "signed in"
            }
            Some(false) => "signed out",
            None => "sign-in unverified",
        };
        println!("  {name}   {version} ({sign_in})");
        if status.sign_in != Some(true) {
            println!(
                "    Sign in with `{}`.",
                sign_in_command(status.provider.adapter())
            );
        }
    }

    let mut failures = false;
    if !yes
        && first_provider.is_none()
        && let Some(status) = providers.iter_mut().find(|status| status.version.is_some())
    {
        let name = status.provider.as_str().to_owned();
        let login = sign_in_command(status.provider.adapter());
        if confirm(&format!("Sign in to {name} now with `{login}`?"), false)? {
            let result = crate::accounts::real_cli_command(&name)
                .args(login.split_whitespace().skip(1))
                .status()
                .with_context(|| format!("run `{login}`"))?;
            failures |= !result.success();
            *status = inspect_provider(&name);
            if status.sign_in == Some(true) {
                println!("  {name} is ready.");
                first_provider = Some(name);
            } else {
                println!(
                    "  {name} sign-in could not be confirmed. Run `{login}`, then `tm setup check`."
                );
            }
        }
    }
    crate::account_credentials::setup_vault(!yes)?;

    let mut daemon = ServeInfo::load()
        .ok()
        .filter(|info| info.verified_pid().is_some());
    if daemon.is_none() {
        let supervisor = if cfg!(target_os = "macos") {
            "launchd"
        } else {
            "systemd"
        };
        println!("{supervisor} runs `tm daemon serve` in the background so the apps can connect.");
        if yes || confirm("Install the daemon service?", true)? {
            failures |= !run_step(&["daemon", "install"]);
            daemon = ServeInfo::load()
                .ok()
                .filter(|info| info.verified_pid().is_some());
        }
    } else {
        println!("The daemon is running.");
    }

    if let Some(provider) = first_provider {
        println!("Open your project folder and run `tm run {provider}` to start a chat.");
    } else if providers.iter().any(|status| status.version.is_some()) {
        println!("After signing in, run `tm setup check` to see which coding agents are ready.");
    } else {
        println!("Install and sign in to Claude Code or Codex, then run `tm setup check`.");
    }

    let wrapped = providers
        .iter()
        .filter(|status| status.version.is_some())
        .map(|status| status.provider.as_str())
        .collect::<Vec<_>>();
    if !yes
        && !wrapped.is_empty()
        && let Some(shell) = super::setup_shell::wrapper_setup_description()?
    {
        println!(
            "Shell wrappers put {} ahead of their original commands on PATH. Interactive launches start in Team Machine.",
            wrapped.join(", ")
        );
        println!("{shell}");
        if confirm("Install shell wrappers?", false)? {
            let selected = wrapped.join(",");
            failures |= !run_step(&["setup", "shell", "--yes", "--wrap", &selected]);
        }
    }

    if let Some(repo) = crate::git::toplevel(&cwd)
        && !crate::config_engine::runtime_global_project_roots()?
            .iter()
            .any(|root| std::fs::canonicalize(root).ok().as_deref() == Some(repo.as_path()))
        && (yes || confirm(&format!("Add {} as a workspace?", repo.display()), true)?)
    {
        workspace(Some(repo), false)?;
    }

    if !yes && let Some(repo) = crate::git::toplevel(&cwd) {
        println!(
            "Git hooks in {} link commits to sessions. Undo with `tm setup git --uninstall`.",
            repo.display()
        );
        if confirm("Install Git hooks here?", false)? {
            failures |= !run_step(&["setup", "git", "--yes"]);
        }
    }

    if let Some(info) = daemon {
        let addr: SocketAddr = info.addr.parse().context("read daemon address")?;
        if !yes && std::env::var_os("TM_SESSION").is_none() {
            let (question, args): (_, &[_]) = if addr.ip().is_loopback() {
                (
                    "Enable network access with a private token and show a phone pairing code?",
                    &["app", "connect", "--setup"],
                )
            } else {
                ("Show a phone pairing code?", &["app", "connect"])
            };
            if confirm(question, false)? {
                failures |= !run_step(args);
            }
        }
        if crate::web_assets::embedded() {
            println!(
                "Web app at http://{}. Open it with `tm app open`.",
                crate::serve::loopback_reachable_addr(addr)
            );
        }
    } else {
        println!("Start the daemon when ready with `tm daemon install`.");
    }
    Ok(i32::from(failures))
}

/// a workspace is a Git project folder listed in `projects.roots`; the apps start new chats only in workspaces.
pub fn workspace(path: Option<PathBuf>, remove: bool) -> Result<()> {
    let path = match path {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let path = std::fs::canonicalize(crate::paths::expand_home(&path.to_string_lossy()))
        .with_context(|| format!("{} does not exist", path.display()))?;
    let root = if remove {
        path
    } else {
        crate::git::toplevel(&path).with_context(|| {
            format!(
                "{} is not a Git project. Run `git init` there first, or pick your project's folder",
                path.display()
            )
        })?
    };
    let changed = crate::config_engine::update_projects(|projects| {
        let same = |entry: &PathBuf| {
            std::fs::canonicalize(crate::paths::expand_home(&entry.to_string_lossy()))
                .is_ok_and(|entry| entry == root)
                || *entry == root
        };
        let had = projects.roots.iter().any(same);
        if remove {
            projects.roots.retain(|entry| !same(entry));
        } else if !had {
            projects.roots.push(root.clone());
        }
        Ok(had == remove)
    })?;
    let name = root.display();
    match (remove, changed) {
        (false, true) => {
            println!("Added {name} as a workspace. New chats can start there from any app.")
        }
        (false, false) => println!("{name} is already a workspace."),
        (true, true) => println!("Removed the workspace {name}."),
        (true, false) => bail!("{name} is not a workspace"),
    }
    Ok(())
}

fn run_step(args: &[&str]) -> bool {
    let result = std::env::current_exe().and_then(|exe| Command::new(exe).args(args).status());
    match result {
        Ok(status) => status.success(),
        Err(error) => {
            eprintln!("Could not run tm {} ({error})", args.join(" "));
            false
        }
    }
}

fn prompt(text: &str) -> Result<Option<String>> {
    print!("{text} ");
    io::stdout().flush()?;
    let mut answer = String::new();
    ensure!(
        io::stdin().read_line(&mut answer)? != 0,
        "Setup ended before confirmation. Run `tm setup` to continue."
    );
    let answer = answer.trim();
    Ok((!answer.is_empty()).then(|| answer.to_string()))
}

fn confirm(text: &str, default: bool) -> Result<bool> {
    let text = format!("{text} {}", if default { "[Y/n]" } else { "[y/N]" });
    match prompt(&text)?.as_deref() {
        None => Ok(default),
        Some(value) if value.eq_ignore_ascii_case("y") || value.eq_ignore_ascii_case("yes") => {
            Ok(true)
        }
        Some(value) if value.eq_ignore_ascii_case("n") || value.eq_ignore_ascii_case("no") => {
            Ok(false)
        }
        Some(_) => bail!("Please answer yes or no and rerun `tm setup`."),
    }
}
