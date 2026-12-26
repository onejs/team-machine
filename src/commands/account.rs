use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::accounts::{AccountAdapter, AccountProvider};
use crate::paths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountRequest {
    Add {
        provider: String,
        account: String,
        home: Option<String>,
        config_dir: Option<String>,
        make_default: bool,
    },
    Login {
        provider: String,
        account: String,
        oauth_token_stdin: bool,
    },
    Use {
        provider: String,
        account: String,
    },
    Remove {
        provider: String,
        account: String,
    },
    Env {
        provider: String,
        selector: Option<String>,
    },
    Status {
        provider: Option<String>,
        account: Option<String>,
        refresh: Option<Refresh>,
        json: bool,
    },
    SetStatus {
        /// `None` with `all` means every configured provider.
        provider: Option<String>,
        /// `None` with `all` means every configured account.
        account: Option<String>,
        status: String,
        /// Apply to every matching account instead of one named pair.
        all: bool,
        /// Also apply the same change on every online peer machine.
        fleet: bool,
        json: bool,
    },
    LoginAudit,
}

/// which accounts `tm account status --refresh` probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Refresh {
    /// every named account, now.
    All,
    /// readings older than the refresh interval, with timer-safe probes only,
    /// as a scheduled pass runs it.
    Due,
}

pub fn run(request: AccountRequest) -> Result<i32> {
    match request {
        AccountRequest::Add {
            provider,
            account,
            home,
            config_dir,
            make_default,
        } => {
            let target = LoginTarget::add(&provider, account, home.or(config_dir), make_default)?;
            let home = ensure_account_dir(&target.path)?;
            run_login(&target.provider, &target.account, &home)?;
            target.finish(Path::new(&home), None)?;
            println!("Added {} {}", target.provider.as_str(), target.account);
        }
        AccountRequest::Login {
            provider,
            account,
            oauth_token_stdin,
        } => {
            let target = LoginTarget::existing(&provider, &account)?;
            let home = ensure_account_dir(&target.path)?;
            if oauth_token_stdin {
                crate::account_credentials::read_setup_token(
                    &target.provider,
                    &target.account,
                    Path::new(&home),
                )?;
            } else {
                run_login(&target.provider, &target.account, &home)?;
            }
            target.finish(Path::new(&home), None)?;
        }
        AccountRequest::Remove { provider, account } => {
            change_account(&provider, &account, true)?;
            println!("Removed {provider} {account}");
        }
        AccountRequest::Use { provider, account } => {
            let (provider, selected) = change_account(&provider, &account, false)?;
            let cfg = load_account_config(None)?;
            let env = provider_env(cfg.as_ref(), &provider, &selected)?;
            println!("{} account: {}", provider.as_str(), selected);
            println!("{}", identity_note(cfg.as_ref(), &provider, &selected));
            for (key, value) in env {
                println!("{key}={value}");
            }
        }
        AccountRequest::Env { provider, selector } => {
            let cfg = load_account_config(None)?;
            let provider = crate::accounts::configured_provider(cfg.as_ref(), &provider)?;
            let selector = selector
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            // `env` output is eval'd on wrapper launch; emit export lines to stdout only
            if selector == Some("other") {
                let selected = other_account(cfg.as_ref(), &provider)?;
                for (key, value) in provider_env(cfg.as_ref(), &provider, &selected)? {
                    println!("export {key}={}", shell_quote(&value));
                }
            } else {
                // explicit active routes like an automatic launch but ignores
                // inherited homes and project defaults.
                let request = crate::accounts::LaunchAccountRequest {
                    model: None,
                    agent: None,
                    selector: selector.map(str::to_string),
                    strategy: None,
                    pool: Vec::new(),

                    pinned_home: None,
                    excluded_account: None,
                };
                let cwd = std::env::current_dir().ok();
                // manual binding warns on paused accounts instead of refusing like `tm run`
                let resolved = crate::accounts::resolve_launch_account(
                    cfg.as_ref(),
                    &provider,
                    cwd.as_deref(),
                    &std::collections::BTreeMap::new(),
                    &request,
                    true,
                    true,
                )?
                .with_context(|| {
                    format!(
                        "{} has no configured accounts and no active/default account",
                        provider.as_str()
                    )
                })?;
                for (key, value) in &resolved.env {
                    println!("export {key}={}", shell_quote(value));
                }
                // `tm run` reads this metadata env instead of re-resolving and re-rotating
                let (key, value) = crate::accounts::metadata_env(&resolved.metadata)?;
                println!("export {key}={}", shell_quote(&value));
                // emit capacity warnings on stderr so eval'd stdout stays clean
                if let Some(warning) =
                    launch_capacity_warning(cfg.as_ref(), &provider, &resolved.metadata)
                {
                    eprintln!("{warning}");
                }
            }
        }
        AccountRequest::Status {
            provider,
            account,
            refresh,
            json,
        } => {
            let provider = provider
                .as_deref()
                .map(AccountProvider::parse)
                .transpose()?;
            let provider = provider.as_ref().map(AccountProvider::as_str);
            let failures = match refresh {
                Some(Refresh::All) => {
                    share_measurements(&collect_statuses(provider, account.as_deref())?)
                }
                Some(Refresh::Due) => refresh_due(provider)?,
                None => 0,
            };
            let mut machines = fleet_status()?;
            for machine in &mut machines {
                if let Some(providers) = &mut machine.providers {
                    providers.retain(|entry| provider.is_none_or(|name| entry.provider == name));
                    for entry in providers {
                        entry.accounts.retain(|view| {
                            account
                                .as_deref()
                                .is_none_or(|name| view.snapshot.account == name)
                        });
                    }
                }
            }
            let filtered = provider.is_some() || account.is_some();
            print_statuses(machines, json, filtered)?;
            if failures > 0 {
                eprintln!("local refresh completed; peer propagation had {failures} errors");
                return Ok(1);
            }
        }
        AccountRequest::SetStatus {
            provider,
            account,
            status,
            all,
            fleet,
            json,
        } => {
            let issued_at_ms = fleet.then(crate::events::now_ms);
            let snapshots = apply_account_status(
                provider.as_deref(),
                account.as_deref(),
                &status,
                all,
                !fleet,
                issued_at_ms,
            )?;
            // fail non-zero if any peer missed a fleet change
            let refused = if let Some(issued_at_ms) = issued_at_ms {
                fan_out_account_status(
                    provider.as_deref(),
                    account.as_deref(),
                    &status,
                    all,
                    issued_at_ms,
                )?
            } else {
                0
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&snapshots)?);
            } else if snapshots.is_empty() {
                println!("no account changed; nothing was paused");
            } else {
                for snapshot in &snapshots {
                    match snapshot.status {
                        crate::accounts::AccountStatus::Paused => println!(
                            "{} {}: paused; automatic routing skips it (tm account unpause {} {})",
                            snapshot.provider,
                            snapshot.account,
                            snapshot.provider,
                            snapshot.account
                        ),
                        _ => println!(
                            "{} {}: unpaused; health is {}",
                            snapshot.provider,
                            snapshot.account,
                            snapshot.status.as_str()
                        ),
                    }
                }
            }
            if refused > 0 {
                return Ok(1);
            }
        }
        AccountRequest::LoginAudit => return crate::commands::account_login_audit::run(),
    }
    Ok(0)
}

/// probes stale accounts via `accounts.health_refresh_machine`; other machines refresh signed-out logins only
fn refresh_due(provider: Option<&str>) -> Result<usize> {
    let cfg = crate::config_engine::runtime_global_snapshot()?;
    let machine = crate::machine::Machine::load_or_init()?;
    let owned = cfg
        .engine
        .as_ref()
        .and_then(|engine| engine.value.accounts.health_refresh_machine.as_deref())
        .is_none_or(|owner| owner == machine.id());
    let mut failures = 0;
    for name in crate::accounts::configured_provider_names(cfg.as_ref()) {
        if provider.is_some_and(|wanted| wanted != name) {
            continue;
        }
        let provider = AccountProvider::parse(&name)?;
        // skip probes that spend a subscription turn on timer passes
        if !provider.probe_on_timer() {
            continue;
        }
        let statuses = match crate::accounts::refresh_due_accounts(cfg.as_ref(), &provider, !owned)
        {
            Ok(statuses) => statuses,
            Err(error) => {
                eprintln!("account refresh ({name}) failed: {error:#}");
                failures += 1;
                continue;
            }
        };
        for status in &statuses {
            if let Some(error) = &status.last_error {
                eprintln!("account probe ({name} {}) failed: {error}", status.account);
            }
        }
        if owned && !statuses.is_empty() {
            failures += share_measurements(&statuses);
        }
    }
    Ok(failures)
}

/// probes configured providers concurrently for account health
pub(crate) fn collect_statuses(
    provider: Option<&str>,
    account: Option<&str>,
) -> Result<Vec<crate::accounts::AccountStatusSnapshot>> {
    let cfg = load_account_config(None)?;
    let providers = match provider {
        Some(raw) => vec![crate::accounts::configured_provider(cfg.as_ref(), raw)?],
        None => crate::accounts::configured_provider_names(cfg.as_ref())
            .iter()
            .map(|name| AccountProvider::parse(name))
            .collect::<Result<Vec<_>>>()?,
    };
    if account.is_some() && providers.len() > 1 {
        bail!("naming an account needs a provider: tm account status <provider> <account>");
    }
    let cfg = cfg.as_ref();
    let collected: Vec<Result<Vec<crate::accounts::AccountStatusSnapshot>>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = providers
                .into_iter()
                .map(|provider| {
                    scope.spawn(move || {
                        crate::accounts::refresh_account_statuses(cfg, &provider, account, true)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| match handle.join() {
                    Ok(statuses) => statuses,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        });
    let mut statuses = Vec::new();
    for result in collected {
        statuses.extend(result?);
    }
    Ok(statuses)
}

fn percent_cell(available: Option<f64>) -> String {
    match available {
        Some(available) => format!("{available:.0}%"),
        None => "—".to_string(),
    }
}

/// tightest per-model weekly window across configured model quotas
fn model_week_cell(available: &std::collections::BTreeMap<String, f64>) -> String {
    match available
        .iter()
        .min_by(|left, right| left.1.total_cmp(right.1))
    {
        Some((model, available)) => format!("{model} {available:.0}%"),
        None => "—".to_string(),
    }
}

fn relative_reset_cell(reset_at_ms: Option<u64>, now_ms: u64) -> String {
    match reset_at_ms {
        // show hours past 24h so a 37h reset does not truncate to "1d"
        Some(reset_at_ms) if reset_at_ms.saturating_sub(now_ms) >= 86_400_000 => {
            let hours = (reset_at_ms - now_ms) / 3_600_000;
            format!("in {}d{}h", hours / 24, hours % 24)
        }
        Some(reset_at_ms) if reset_at_ms > now_ms => {
            format!("in {}", crate::commands::format_age(reset_at_ms - now_ms))
        }
        Some(_) => "due".to_string(),
        None => "—".to_string(),
    }
}

pub(super) fn fleet_status() -> Result<Vec<crate::serve::FleetAccountMachine>> {
    if crate::cloud_outbox::reads_fleet_projection() {
        if crate::cloud_fleet::local_verified_membership()?.is_some() {
            return crate::commands::federated::DaemonClient::load()?.get_json_with_timeout(
                "/api/accounts?fleet=true",
                std::time::Duration::from_secs(15),
            );
        }
    } else if crate::federation::Network::load()?.is_some()
        || !crate::federation::PeerRecord::load_all()?.is_empty()
    {
        return crate::commands::federated::DaemonClient::load_fleet()?.get_json_with_timeout(
            "/api/accounts?fleet=true",
            std::time::Duration::from_secs(15),
        );
    }
    Ok(vec![crate::serve::local_account_status(
        &crate::machine::Machine::load_or_init()?,
    )?])
}

fn print_statuses(
    machines: Vec<crate::serve::FleetAccountMachine>,
    json: bool,
    filtered: bool,
) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&machines)?);
        return Ok(());
    }

    let now = crate::events::now_ms();
    let mut rows = vec![
        [
            "ACCOUNT",
            "MACHINE",
            "SIGN-IN",
            "STATUS",
            "PRIMARY USED",
            "WEEKLY USED",
            "WEEKLY MODEL LEFT",
            "RESETS",
            "CHECKED",
            "IDENTITY",
        ]
        .map(str::to_string),
    ];
    let mut errors = Vec::new();
    let mut signed_out = BTreeMap::<_, Vec<_>>::new();
    for machine in &machines {
        let Some(providers) = &machine.providers else {
            let mut row = std::array::from_fn(|_| "—".to_string());
            row[1] = machine.label.clone();
            row[3] = "unavailable".to_string();
            rows.push(row);
            continue;
        };
        for provider in providers {
            for view in &provider.accounts {
                let status = &view.snapshot;
                let selection = if provider.active_account.as_deref() == Some(&status.account) {
                    " (active)"
                } else if provider.default_account.as_deref() == Some(&status.account) {
                    " (default)"
                } else {
                    ""
                };
                let signed_in = match view.signed_in {
                    Some(true) => "yes",
                    Some(false) => {
                        signed_out
                            .entry((provider.provider.as_str(), status.account.as_str()))
                            .or_default()
                            .push(machine.label.as_str());
                        "no"
                    }
                    None => "unknown",
                };
                let checked = status
                    .last_success_ms
                    .map(|time| crate::commands::format_age(now.saturating_sub(time)))
                    .unwrap_or_else(|| "never".to_string());
                rows.push([
                    format!("{} {}{selection}", provider.provider, status.account),
                    machine.label.clone(),
                    signed_in.to_string(),
                    status.status.as_str().to_string(),
                    percent_cell(view.primary_used_percent),
                    percent_cell(view.secondary_used_percent),
                    model_week_cell(&status.available_model_week_percent),
                    relative_reset_cell(status.reset_at_ms, now),
                    checked,
                    status
                        .identity
                        .as_ref()
                        .map(crate::accounts::AccountIdentity::display)
                        .unwrap_or_else(|| "—".to_string()),
                ]);
                if let Some(error) = &status.last_error {
                    errors.push(format!(
                        "{} {} ({}) {error}",
                        provider.provider, status.account, machine.label
                    ));
                }
            }
        }
    }
    if rows.len() == 1 {
        if filtered {
            println!("No matching accounts");
        } else {
            println!(
                "No accounts added. Sessions use each agent's own sign-in; pool more logins with `tm account add <provider> <name>`."
            );
        }
        return Ok(());
    }
    for ((provider, account), labels) in signed_out {
        println!(
            "{provider} {account} is signed out on {}",
            labels.join(", ")
        );
    }
    super::print_table(&rows);
    for error in errors {
        println!("{error}");
    }
    Ok(())
}

pub(crate) struct LoginTarget {
    pub provider: AccountProvider,
    pub account: String,
    pub path: String,
    vault: bool,
    register: Option<bool>,
}

impl LoginTarget {
    pub(crate) fn add(
        raw: &str,
        account: String,
        home: Option<String>,
        make_default: bool,
    ) -> Result<Self> {
        validate_account_name(&account)?;
        let provider = AccountProvider::parse(raw)?;
        let vault = crate::account_credentials::guided_login_saves_to_vault()?;
        let configured_path = account_path_for_provider(&provider, &account, home)?;
        let cfg = load_account_config(None)?;
        if let Some(settings) = provider_settings(cfg.as_ref(), provider.as_str()) {
            if settings.accounts.contains_key(&account) {
                bail!(
                    "{} {account} is already configured; use `tm account login {} {account}`",
                    provider.as_str(),
                    provider.as_str()
                );
            }
            let resolved = crate::accounts::expand_configured_account_home(&configured_path)?;
            for existing in settings.accounts.values() {
                if crate::accounts::expand_configured_account_home(
                    &existing.home.to_string_lossy(),
                )? == resolved
                {
                    bail!(
                        "{} already has an account at {configured_path}",
                        provider.as_str()
                    );
                }
            }
        }
        if vault {
            crate::account_credentials::validate_portable_home(&configured_path)?;
        }

        Ok(Self {
            provider,
            account,
            path: configured_path,
            vault,
            register: Some(make_default),
        })
    }

    pub(crate) fn existing(raw: &str, name: &str) -> Result<Self> {
        let cfg = load_account_config(None)?;
        let provider = crate::accounts::configured_provider(cfg.as_ref(), raw)?;
        let account = resolve_named_account(cfg.as_ref(), &provider, name)?;
        let vault = crate::account_credentials::guided_login_saves_to_vault()?;
        let settings = provider_settings(cfg.as_ref(), provider.as_str())
            .and_then(|settings| settings.accounts.get(&account))
            .context("configured account has no home")?;
        Ok(Self {
            provider,
            account,
            path: settings.home.to_string_lossy().into_owned(),
            vault,
            register: None,
        })
    }

    pub(crate) fn from_browser(
        provider: &AccountProvider,
        selected: Option<&str>,
        source: &Path,
    ) -> Result<serde_json::Value> {
        static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = SAVE.lock().unwrap();
        let email =
            crate::accounts::account_identity_from_home(provider, &source.to_string_lossy())
                .and_then(|id| id.email)
                .filter(|mail| mail.contains('@'))
                .context("missing sign-in email")?;
        let cfg = load_account_config(None)?;
        let names = account_names(&cfg, provider);
        let mut matched = None;
        for name in &names {
            let known = crate::accounts::account_identity(cfg.as_ref(), provider, name)?
                .and_then(|id| id.email)
                .or_else(|| {
                    provider_settings(&cfg, provider.as_str())?
                        .accounts
                        .get(name)?
                        .display_email
                        .clone()
                });
            if known
                .as_ref()
                .is_some_and(|mail| mail.eq_ignore_ascii_case(&email))
            {
                matched = Some(name.as_str());
                break;
            }
            if selected == Some(name.as_str()) && known.is_some() {
                bail!("different account");
            }
        }
        let target = if let Some(name) = matched.or(selected) {
            anyhow::ensure!(
                selected.is_none_or(|expected| expected == name),
                "different account"
            );
            Self::existing(provider.as_str(), name)?
        } else {
            let stem = email
                .split('@')
                .next()
                .unwrap()
                .to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            let stem = if stem.is_empty() {
                provider.as_str()
            } else {
                &stem
            };
            let mut account = stem.to_owned();
            for n in 2.. {
                if !names.iter().any(|name| name.eq_ignore_ascii_case(&account)) {
                    break;
                }
                account = format!("{stem}-{n}");
            }
            Self::add(provider.as_str(), account, None, names.is_empty())?
        };
        target.finish(source, Some(email.clone()))?;
        Ok(
            serde_json::json!({"account": target.account, "email": email, "refreshed": target.register.is_none()}),
        )
    }

    fn finish(&self, source: &Path, display_email: Option<String>) -> Result<()> {
        let Self {
            provider,
            account,
            path,
            register,
            vault,
        } = self;
        if *vault {
            crate::account_credentials::save(
                provider,
                account,
                source,
                register.map(
                    |make_default| crate::account_credentials::AccountRegistration {
                        home: path.clone(),
                        make_default,
                        display_email,
                    },
                ),
            )?;
        } else {
            let home = ensure_account_dir(path)?;
            if source != Path::new(&home) {
                crate::account_credentials::install_login(
                    provider,
                    account,
                    source,
                    Path::new(&home),
                )?;
            }
            if let Some(make_default) = *register {
                let configured_path = path.clone();
                crate::global_context::project_account_contract(provider, &home, || {
                    crate::config_engine::update_accounts(|accounts| {
                        let settings = accounts
                            .providers
                            .entry(provider.as_str().into())
                            .or_default();
                        settings.accounts.insert(
                            account.clone(),
                            crate::config_engine::AccountSettings {
                                home: PathBuf::from(configured_path),
                                display_email,
                                sign_in: None,
                                unsupported_models: Vec::new(),
                            },
                        );
                        if make_default {
                            settings.default_account = Some(account.clone());
                        }
                        Ok(())
                    })
                })?;
            }
        }
        if register.is_none() {
            crate::accounts::invalidate_restored_account_status(provider, account)?;
        }
        Ok(())
    }
}

fn run_login(provider: &AccountProvider, account: &str, home: &str) -> Result<()> {
    let Some((mut command, _)) = login_command(provider, account, home, false)? else {
        return Ok(());
    };
    let program = provider.as_str();
    println!("Signing in to {program} {account}");
    let status = command
        .status()
        .with_context(|| format!("start {program} sign-in"))?;
    if !status.success() {
        bail!("{program} sign-in exited with {status}");
    }
    Ok(())
}

pub(crate) fn login_command(
    provider: &AccountProvider,
    account: &str,
    home: &str,
    browser: bool,
) -> Result<Option<(std::process::Command, Option<String>)>> {
    if provider.adapter() == AccountAdapter::Muse {
        ensure_muse_profile_dirs(home)?;
    }
    let env = crate::accounts::account_env_for_home(provider, account, home);
    let program = provider.as_str();
    let plan = crate::scripts::harness_login(program, account, home, &env, browser)?;
    let command = match plan {
        Some(crate::scripts::HarnessLoginResult::Done { .. }) => return Ok(None),
        Some(crate::scripts::HarnessLoginResult::Command {
            command,
            args,
            env: extra_env,
            env_remove,
            cwd,
            browser_origin,
            browser_args,
        }) => {
            let mut cmd = crate::accounts::real_cli_command(&command);
            cmd.args(if browser {
                browser_args.unwrap_or(args)
            } else {
                args
            })
            .envs(&env)
            .envs(extra_env);
            for key in env_remove {
                cmd.env_remove(key);
            }
            if let Some(harness) = crate::harness::Harness::parse(program) {
                crate::accounts::disable_cli_autoupdate(&mut cmd, harness);
            }
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            (cmd, browser_origin)
        }
        None => bail!("guided sign-in is unavailable for {program}"),
    };
    Ok(Some(command))
}

pub(crate) fn validate_account_name(account: &str) -> Result<()> {
    if account.is_empty() {
        bail!("account name must not be empty");
    }
    if account
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Ok(());
    }
    bail!("account name `{account}` must contain only letters, numbers, `_`, or `-`")
}

pub(crate) fn account_path_for_provider(
    provider: &AccountProvider,
    account: &str,
    home: Option<String>,
) -> Result<String> {
    if let Some(home) = home {
        let home = home.trim();
        if home.is_empty() {
            bail!("account home must not be empty");
        }
        let login_home = crate::accounts::login_home()?;
        if let Ok(relative) = Path::new(home).strip_prefix(login_home) {
            return Ok(format!("~/{}", relative.display()));
        }
        return Ok(home.to_string());
    }
    let profile = if crate::scripts::has_account_harness(provider.as_str()) {
        crate::scripts::harness_credentials(
            provider.as_str(),
            &crate::scripts::HarnessCredentialsRequest {
                action: Some(crate::scripts::HarnessCredentialsAction::Describe),
                account: Some(account),
                ..Default::default()
            },
        )?
        .and_then(|description| description.profile_home)
    } else {
        None
    };
    Ok(profile.unwrap_or_else(|| format!("~/.{}-profiles/{account}", provider.as_str())))
}

fn ensure_account_dir(raw: &str) -> Result<String> {
    let expanded = crate::accounts::expand_configured_account_home(raw)?;
    let path = PathBuf::from(&expanded);
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .context("resolve current directory for account path")?
            .join(path)
    };
    fs::create_dir_all(&absolute).with_context(|| format!("create {}", absolute.display()))?;
    if !absolute.is_dir() {
        bail!("{} is not a directory", absolute.display());
    }
    Ok(absolute.to_string_lossy().into_owned())
}

/// creates real `config/` and `data/` XDG dirs inside a muse home so bare `muse` calls never mutate `~/.config`
fn ensure_muse_profile_dirs(home: &str) -> Result<()> {
    for sub in ["config", "data"] {
        let dir = PathBuf::from(home).join(sub);
        if let Ok(target) = std::fs::read_link(&dir) {
            bail!(
                "{} is a symlink to {}; replace it with a real directory so the profile is isolated",
                dir.display(),
                target.display()
            );
        }
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    }
    Ok(())
}

type AccountConfig = crate::config_engine::EffectiveConfigSnapshot;

pub(crate) fn load_account_config(
    _cwd: Option<&Path>,
) -> Result<std::sync::Arc<crate::config_engine::EffectiveConfigSnapshot>> {
    crate::config_engine::runtime_global_snapshot()
}

/// warns when routing picks an unhealthy or `Low` account; returns None when healthy
fn launch_capacity_warning(
    cfg: &AccountConfig,
    provider: &AccountProvider,
    metadata: &crate::accounts::LaunchAccountMetadata,
) -> Option<String> {
    let name = metadata.name.as_deref()?;
    let status = metadata.status_at_start;
    if !status.is_unusable() && status != crate::accounts::AccountStatus::Low {
        return None;
    }
    let snapshot = crate::accounts::account_statuses(cfg, provider, Some(name))
        .ok()?
        .into_iter()
        .next()?;
    let mut remaining = Vec::new();
    if let Some(primary) = snapshot.available_primary_percent {
        remaining.push(format!("{primary:.0}% session"));
    }
    if let Some(secondary) = snapshot.available_secondary_percent {
        remaining.push(format!("{secondary:.0}% weekly"));
    }
    let remaining = if remaining.is_empty() {
        String::new()
    } else {
        // include reading age and any newer failure so stale quotas stay visible
        let age = match (snapshot.last_success_ms, snapshot.last_checked_ms) {
            (Some(success), checked) => {
                let age =
                    crate::commands::format_age(crate::events::now_ms().saturating_sub(success));
                if checked.is_some_and(|checked| checked > success) {
                    format!(", measured {age} ago; a newer check failed")
                } else {
                    format!(", measured {age} ago")
                }
            }
            (None, _) => ", unmeasured age".to_string(),
        };
        format!(" ({} left{age})", remaining.join(", "))
    };
    let reset = snapshot
        .reset_at_ms
        .map(|ms| format!(" resets {}", crate::timeutil::format_timestamp_utc(ms)))
        .unwrap_or_default();
    let scope = match metadata.fallback_reason.as_deref() {
        Some(reason) if reason.contains("exhausted") => {
            " (no configured account was fully healthy)"
        }
        _ => "",
    };
    let paused = if status == crate::accounts::AccountStatus::Paused {
        format!(
            " automatic launches stay blocked until `tm account unpause {} {name}`.",
            provider.as_str()
        )
    } else {
        String::new()
    };
    Some(crate::tm_message!(
        "{provider} `{name}` is {described}{remaining}{scope}.{reset}{paused}",
        provider = provider.as_str(),
        described = status.describe(),
    ))
}

fn active_account(cfg: &AccountConfig, provider: &AccountProvider) -> Result<String> {
    let account = crate::accounts::active_account_name(cfg, provider)?;
    account.with_context(|| {
        format!(
            "{} has no configured accounts and no active/default account",
            provider.as_str()
        )
    })
}

fn other_account(cfg: &AccountConfig, provider: &AccountProvider) -> Result<String> {
    let active = active_account(cfg, provider)?;
    let others: Vec<String> = account_names(cfg, provider)
        .into_iter()
        .filter(|name| name != &active)
        .collect();
    match others.as_slice() {
        [name] => Ok(name.clone()),
        [] => bail!("{} has no account other than `{active}`", provider.as_str()),
        _ => bail!(
            "{} has more than two accounts; name the account explicitly",
            provider.as_str()
        ),
    }
}

fn resolve_named_account(
    cfg: &AccountConfig,
    provider: &AccountProvider,
    account: &str,
) -> Result<String> {
    // use configured_account instead of account_env so missing local homes do not block pauses
    crate::accounts::configured_account(cfg, provider, account)
}

fn provider_env(
    cfg: &AccountConfig,
    provider: &AccountProvider,
    account: &str,
) -> Result<Vec<(String, String)>> {
    // redact launch token from human-facing `use`/`show` output
    Ok(crate::accounts::account_env(cfg, provider, account)?
        .into_iter()
        .map(|(key, value)| {
            if key == "CLAUDE_CODE_OAUTH_TOKEN" {
                (key, "<set>".to_string())
            } else {
                (key, value)
            }
        })
        .collect())
}

fn account_names(cfg: &AccountConfig, provider: &AccountProvider) -> Vec<String> {
    crate::accounts::configured_account_names(cfg, provider)
}

/// propagates account status across online peers individually; returns failure count for exit code
fn fan_out_account_status(
    provider: Option<&str>,
    account: Option<&str>,
    status: &str,
    all: bool,
    issued_at_ms: u64,
) -> Result<usize> {
    let body = serde_json::json!({
        "provider": provider,
        "account": account,
        "status": status,
        "all": all,
        "issued_at_ms": issued_at_ms,
    });
    let mut refused = 0usize;
    for (label, sent) in post_to_every_peer("account-status", &body)? {
        match sent {
            Ok(response) => match account_status_response_message(response) {
                Ok(message) => println!("{label}: {message}"),
                Err(error) => {
                    refused += 1;
                    println!("{label}: FAILED — {error:#}");
                }
            },
            Err(error) => {
                refused += 1;
                println!("{label}: FAILED — {error:#}");
            }
        }
    }
    Ok(refused)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccountStatusSkip {
    ProviderNotConfigured,
    AccountNotConfigured,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AccountStatusChange {
    changed: usize,
    accounts: Vec<crate::accounts::AccountStatusSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skipped: Option<AccountStatusSkip>,
}

fn account_status_response_message(response: serde_json::Value) -> Result<String> {
    let result: AccountStatusChange = serde_json::from_value(
        response
            .get("payload")
            .context("missing account-status payload")?
            .clone(),
    )
    .context("invalid account-status payload")?;
    if result.changed != result.accounts.len() || (result.skipped.is_some() && result.changed != 0)
    {
        bail!("inconsistent account-status payload");
    }
    Ok(match result.skipped {
        Some(AccountStatusSkip::ProviderNotConfigured) => {
            "skipped; provider is not configured here".to_string()
        }
        Some(AccountStatusSkip::AccountNotConfigured) => {
            "skipped; account is not configured here".to_string()
        }
        None => format!("{} account(s) changed", result.changed),
    })
}

static PENDING_SHARES: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

fn spawn_share(share: impl FnOnce() + Send + 'static) {
    let handle = std::thread::spawn(share);
    let mut pending = PENDING_SHARES.lock().expect("pending shares");
    pending.retain(|handle| !handle.is_finished());
    pending.push(handle);
}

/// waits up to `budget` for pending share threads before exit so fast-failing runs still publish refusals
pub(crate) fn finish_pending_shares(budget: std::time::Duration) {
    let deadline = std::time::Instant::now() + budget;
    let pending = std::mem::take(&mut *PENDING_SHARES.lock().expect("pending shares"));
    for handle in pending {
        while !handle.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// broadcasts an observed quota refusal in the background without blocking transcript reads
pub(crate) fn share_quota_refusal(
    provider: &str,
    account: &str,
    refusal: crate::accounts::QuotaRefusal,
) {
    // tests swap temp TM_HOMEs mid-run and must never hit a live fleet
    if cfg!(test) {
        return;
    }
    let body = serde_json::json!({
        "provider": provider,
        "account": account,
        "refusal": refusal,
    });
    let key = format!("{provider} {account}");
    spawn_share(move || match post_to_every_peer("quota-refusal", &body) {
        Ok(results) => {
            for (label, sent) in results {
                if let Err(error) = sent {
                    crate::note!("quota refusal for {key} not shared with {label}: {error:#}");
                }
            }
        }
        Err(error) => crate::note!("quota refusal for {key} not shared: {error:#}"),
    });
}

/// shares routing holds/clears; coordinator exchanges persisted state on reconnect
pub(crate) fn share_quota_state(state: crate::accounts::QuotaState) {
    if cfg!(test) {
        return;
    }
    spawn_share(move || {
        let body = serde_json::json!(state);
        match post_to_every_peer("runner-balance", &body) {
            Ok(results) => {
                for (label, sent) in results {
                    if let Err(error) = sent {
                        crate::note!("quota state not shared with {label}: {error:#}");
                    }
                }
            }
            Err(error) => crate::note!("quota state not shared: {error:#}"),
        }
    });
}

/// shares fresh measurements in the background so launch routing stays non-blocking
pub(crate) fn share_measurements_background(statuses: Vec<crate::accounts::AccountStatusSnapshot>) {
    if cfg!(test) {
        return;
    }
    spawn_share(move || {
        share_measurements(&statuses);
    });
}

pub(crate) fn share_measurements(statuses: &[crate::accounts::AccountStatusSnapshot]) -> usize {
    if cfg!(test) {
        return 0;
    }
    let cfg = match load_account_config(None) {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("measurements not shared: {error:#}");
            return 1;
        }
    };
    let mut failures = 0;
    for row in statuses {
        let Ok(provider) = AccountProvider::parse(&row.provider) else {
            continue;
        };
        let Some(mut snapshot) = crate::accounts::shareable_measurement(&provider, &row.account)
        else {
            continue;
        };
        snapshot.identity =
            crate::accounts::account_identity(cfg.as_ref(), &provider, &row.account)
                .ok()
                .flatten();
        let body = serde_json::json!({
            "provider": row.provider,
            "account": row.account,
            "snapshot": snapshot,
        });
        match post_to_selected_peers("account-measurement", &body, |peer| {
            measurement_peer_eligible(
                cfg.engine.as_ref().map(|engine| &engine.value),
                &peer.machine_id,
                &peer.label,
                &row.provider,
                &row.account,
            )
        }) {
            Ok(results) => {
                for (label, sent) in results {
                    if let Err(error) = sent {
                        failures += 1;
                        eprintln!(
                            "{} {}: not shared with {label}: {error:#}",
                            row.provider, row.account
                        );
                    }
                }
            }
            Err(error) => {
                failures += 1;
                eprintln!("{} {}: not shared: {error:#}", row.provider, row.account);
            }
        }
    }
    failures
}

fn measurement_peer_eligible(
    engine: Option<&crate::config_engine::EngineFile>,
    machine_id: &str,
    label: &str,
    provider: &str,
    account: &str,
) -> bool {
    engine.is_none_or(|engine| {
        let policy = engine.machine_policy(machine_id, label);
        policy.allowed_accounts.as_ref().is_none_or(|allowed| {
            allowed
                .get(provider)
                .is_some_and(|accounts| accounts.iter().any(|name| name == account))
        })
    })
}

/// applies a peer measurement only when this machine maps the name to the same identity
pub(crate) fn apply_account_measurement(
    provider: &str,
    account: &str,
    snapshot: crate::accounts::AccountStatusSnapshot,
) -> Result<bool> {
    let cfg = load_account_config(None)?;
    let Ok(provider) = crate::accounts::configured_provider(cfg.as_ref(), provider) else {
        return Ok(false);
    };
    if !account_names(cfg.as_ref(), &provider)
        .iter()
        .any(|name| name == account)
    {
        return Ok(false);
    }
    let account = resolve_named_account(cfg.as_ref(), &provider, account)?;
    let here = crate::accounts::account_identity(cfg.as_ref(), &provider, &account)
        .ok()
        .flatten()
        .and_then(|identity| identity.email);
    let sent = snapshot
        .identity
        .as_ref()
        .and_then(|identity| identity.email.clone());
    if let (Some(here), Some(sent)) = (here, sent)
        && !here.eq_ignore_ascii_case(&sent)
    {
        bail!(
            "{} account `{account}` is {here} here but {sent} on the sender",
            provider.as_str()
        );
    }
    crate::accounts::adopt_shared_measurement(&provider, &account, snapshot)
}

/// posts `body` to `/api/machines/{id}/{route}` for each eligible peer individually
fn post_to_every_peer(
    route: &str,
    body: &serde_json::Value,
) -> Result<Vec<(String, Result<serde_json::Value>)>> {
    post_to_selected_peers(route, body, |_| true)
}

fn post_to_selected_peers(
    route: &str,
    body: &serde_json::Value,
    eligible: impl Fn(&crate::commands::network::MachineInfo) -> bool,
) -> Result<Vec<(String, Result<serde_json::Value>)>> {
    if !crate::cloud_outbox::is_configured()
        && crate::federation::Network::load()?.is_none()
        && crate::federation::PeerRecord::load_all()?.is_empty()
    {
        return Ok(Vec::new());
    }
    // only the coordinator holds live peer sockets
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let self_machine_id = crate::machine::Machine::load_or_init()?.id().to_string();
    let peers = crate::commands::network::target_peers(&client, "all")?;
    Ok(peers
        .into_iter()
        .filter(|peer| peer.machine_id != self_machine_id && eligible(peer))
        .map(|peer| {
            let sent =
                client.post_json(&format!("/api/machines/{}/{route}", peer.machine_id), body);
            let label = if peer.label.is_empty() {
                peer.machine_id
            } else {
                peer.label
            };
            (label, sent)
        })
        .collect())
}

/// merges peer pause decisions and returns this machine's decisions in one round trip
pub(crate) fn apply_account_pauses(
    decisions: Vec<crate::accounts::PauseDecision>,
) -> Result<Vec<crate::accounts::PauseDecision>> {
    let cfg = load_account_config(None)?;
    crate::accounts::merge_pause_decisions(cfg.as_ref(), decisions)?;
    crate::accounts::pause_decision_table()
}

pub(crate) fn apply_quota_refusal(
    provider: &str,
    account: &str,
    refusal: crate::accounts::QuotaRefusal,
) -> Result<bool> {
    let cfg = load_account_config(None)?;
    let provider = AccountProvider::parse(provider)?;
    let account = account.trim();
    validate_account_name(account)?;
    if !account_names(cfg.as_ref(), &provider)
        .iter()
        .any(|name| name == account)
    {
        return Ok(false);
    }
    Ok(crate::accounts::store_quota_refusal(&provider, account, refusal)?.unwrap_or(false))
}

/// sets status for one or all matching accounts (shared by CLI and federated updates)
pub(crate) fn apply_account_status(
    provider: Option<&str>,
    account: Option<&str>,
    status: &str,
    all: bool,
    local: bool,
    issued_at_ms: Option<u64>,
) -> Result<Vec<crate::accounts::AccountStatusSnapshot>> {
    Ok(change_account_status(
        provider,
        account,
        Some(status),
        None,
        all,
        false,
        local,
        issued_at_ms,
    )?
    .accounts)
}

/// ignores unconfigured peer accounts; preserves invalid-request and I/O errors
pub(crate) fn apply_peer_account_status(
    provider: Option<&str>,
    account: Option<&str>,
    status: Option<&str>,
    disabled_agents: Option<&[String]>,
    all: bool,
    issued_at_ms: Option<u64>,
) -> Result<AccountStatusChange> {
    change_account_status(
        provider,
        account,
        status,
        disabled_agents,
        all,
        true,
        false,
        issued_at_ms,
    )
}

#[allow(clippy::too_many_arguments)]
fn change_account_status(
    provider: Option<&str>,
    account: Option<&str>,
    status: Option<&str>,
    disabled_agents: Option<&[String]>,
    all: bool,
    skip_unconfigured: bool,
    local: bool,
    issued_at_ms: Option<u64>,
) -> Result<AccountStatusChange> {
    let cfg = load_account_config(None)?;
    let status = status
        .map(crate::accounts::AccountStatus::parse)
        .transpose()?;
    if status.is_none() && disabled_agents.is_none() {
        bail!("account status request must set status or disabled_agents");
    }
    let parsed_provider = provider.map(AccountProvider::parse).transpose()?;
    if !all && (provider.is_none() || account.is_none()) {
        bail!("name a PROVIDER and ACCOUNT, or pass --all");
    }
    if !all && account.is_some_and(|name| name.trim().is_empty()) {
        bail!("account name must not be empty");
    }
    if skip_unconfigured && let Some(provider) = &parsed_provider {
        let skipped = if !crate::accounts::configured_provider_names(cfg.as_ref())
            .iter()
            .any(|name| name == provider.as_str())
        {
            Some(AccountStatusSkip::ProviderNotConfigured)
        } else if !all
            && !account_names(cfg.as_ref(), provider)
                .iter()
                .any(|name| Some(name.as_str()) == account.map(str::trim))
        {
            Some(AccountStatusSkip::AccountNotConfigured)
        } else {
            None
        };
        if skipped.is_some() {
            return Ok(AccountStatusChange {
                changed: 0,
                accounts: Vec::new(),
                skipped,
            });
        }
    }
    let targets: Vec<(AccountProvider, String)> = if all {
        let providers = match provider {
            Some(raw) => vec![crate::accounts::configured_provider(cfg.as_ref(), raw)?],
            None => crate::accounts::configured_provider_names(cfg.as_ref())
                .iter()
                .map(|name| AccountProvider::parse(name))
                .collect::<Result<Vec<_>>>()?,
        };
        providers
            .into_iter()
            .flat_map(|provider| {
                account_names(cfg.as_ref(), &provider)
                    .into_iter()
                    .map(move |name| (provider.clone(), name))
            })
            .collect()
    } else {
        let (Some(provider), Some(account)) = (provider, account) else {
            bail!("name a PROVIDER and ACCOUNT, or pass --all");
        };
        let provider = crate::accounts::configured_provider(cfg.as_ref(), provider)?;
        vec![(
            provider.clone(),
            resolve_named_account(cfg.as_ref(), &provider, account)?,
        )]
    };

    let mut snapshots = Vec::new();
    for (provider, account) in targets {
        let mut latest_snapshot = None;
        if let Some(disabled_agents) = disabled_agents {
            let (_changed, snapshot) = crate::accounts::change_account_disabled_agents(
                cfg.as_ref(),
                &provider,
                &account,
                disabled_agents,
                issued_at_ms,
                local,
            )?;
            latest_snapshot = Some(snapshot);
        }
        if let Some(status) = status {
            if matches!(
                status,
                crate::accounts::AccountStatus::Paused | crate::accounts::AccountStatus::Unknown
            ) {
                let paused = status == crate::accounts::AccountStatus::Paused;
                let (changed, snapshot) = crate::accounts::change_account_pause(
                    cfg.as_ref(),
                    &provider,
                    &account,
                    paused,
                    issued_at_ms,
                    local,
                )?;
                let matches = (snapshot.status == crate::accounts::AccountStatus::Paused) == paused;
                if !matches && !all {
                    bail!(
                        "{} account `{account}` has a newer pause decision",
                        provider.as_str()
                    );
                }
                if matches && (!all || paused || changed) {
                    latest_snapshot = Some(snapshot);
                }
            } else {
                latest_snapshot = Some(crate::accounts::set_account_status(
                    cfg.as_ref(),
                    &provider,
                    &account,
                    status,
                    "manual",
                )?);
            }
        }
        if let Some(snapshot) = latest_snapshot {
            snapshots.push(snapshot);
        }
    }
    Ok(AccountStatusChange {
        changed: snapshots.len(),
        accounts: snapshots,
        skipped: None,
    })
}

fn active_account_file<'a>(cfg: &'a AccountConfig, provider: &str) -> Option<&'a Path> {
    provider_settings(cfg, provider).and_then(|settings| settings.active_account_file.as_deref())
}

fn provider_settings<'a>(
    cfg: &'a AccountConfig,
    provider: &str,
) -> Option<&'a crate::config_engine::ProviderAccountsSettings> {
    cfg.engine.as_ref()?.value.accounts.providers.get(provider)
}

/// describes the resolved home's credential identity or flags a missing login
fn identity_note(cfg: &AccountConfig, provider: &AccountProvider, account: &str) -> String {
    match crate::accounts::account_identity(cfg, provider, account) {
        Ok(Some(identity)) => format!("identity: {}", identity.display()),
        _ => "identity: (no auth.json — not logged in)".to_string(),
    }
}

pub(crate) fn change_account(
    raw: &str,
    name: &str,
    remove: bool,
) -> Result<(AccountProvider, String)> {
    use crate::account_credentials::CredentialChange;
    let cfg = load_account_config(None)?;
    let provider = crate::accounts::configured_provider(cfg.as_ref(), raw)?;
    let account = resolve_named_account(cfg.as_ref(), &provider, name)?;
    if crate::global_context::load_applied()?.is_some()
        || crate::global_context::manifest_path()?.is_file()
    {
        let provider = provider.as_str().to_string();
        crate::account_credentials::send_change(if remove {
            CredentialChange::Remove {
                provider,
                account: account.clone(),
            }
        } else {
            CredentialChange::Select {
                provider,
                default_account: account.clone(),
            }
        })?;
    } else {
        crate::config_engine::update_accounts(|accounts| {
            let settings = accounts
                .providers
                .get_mut(provider.as_str())
                .context("unknown provider")?;
            if remove {
                settings
                    .accounts
                    .remove(&account)
                    .context("unknown account")?;
                if settings
                    .default_account
                    .as_ref()
                    .is_none_or(|active| active == &account)
                {
                    settings.default_account = settings.accounts.keys().next().cloned();
                }
            } else {
                settings.default_account = Some(account.clone());
            }
            Ok(())
        })?;
        if let Some(file) = active_account_file(cfg.as_ref(), provider.as_str())
            && (!remove
                || crate::accounts::active_account_name(cfg.as_ref(), &provider)?.as_ref()
                    == Some(&account))
        {
            let path = PathBuf::from(paths::expand_home(&file.to_string_lossy()));
            let next = if remove {
                crate::accounts::active_account_name(
                    load_account_config(None)?.as_ref(),
                    &provider,
                )?
                .unwrap_or_default()
            } else {
                account.clone()
            };
            crate::paths::atomic_write_private(&path, format!("{next}\n").as_bytes())?;
        }
    }
    Ok((provider, account))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_operations_respect_destination_policy_and_distinct_profile_homes() {
        {
            let engine: crate::config_engine::EngineFile = serde_yaml::from_str(
            "schema: 1\nmachines:\n  builder: {placement: excluded, allowed_accounts: {claude: [con]}}\n",
        ).unwrap();
            assert!(measurement_peer_eligible(
                Some(&engine),
                "mc-builder",
                "builder",
                "claude",
                "con"
            ));
            assert!(!measurement_peer_eligible(
                Some(&engine),
                "mc-builder",
                "builder",
                "claude",
                "other"
            ));
            assert!(!measurement_peer_eligible(
                Some(&engine),
                "mc-builder",
                "builder",
                "codex",
                "con"
            ));
            assert!(measurement_peer_eligible(
                Some(&engine),
                "mc-other",
                "other",
                "claude",
                "other"
            ));
        }

        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("muse-linked");
            std::fs::create_dir_all(&home).unwrap();
            std::os::unix::fs::symlink(tmp.path(), home.join("config")).unwrap();
            let err = ensure_muse_profile_dirs(home.to_str().unwrap()).unwrap_err();
            assert!(format!("{err:#}").contains("is a symlink"));
        }
    }
}
