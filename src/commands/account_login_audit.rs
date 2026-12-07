//! Scheduled login audit: keep every runner launchable without a person noticing.
//!
//! Reconcile deployed vault snapshots and report account and runner problems
//! through the existing scheduled hook.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};

use crate::accounts::{AccountProvider, AccountStatus};

/// A routing verdict the audit stays silent about: the login works, or this
/// machine is not a place agents run. An excluded host (CI, builders) refuses
/// every runner on purpose, which is not a broken login.
fn refusal_is_expected_routing_state(reason: &str) -> bool {
    reason.contains("no unpaused account can replace it")
        || reason.contains("out of quota until")
        || reason.contains("machine policy is `excluded`")
}

/// A refusal that means nobody is signed in, used to avoid reporting the same
/// broken login twice (once per account from the restore loop, once per
/// runner here).
fn refusal_is_sign_in(reason: &str) -> bool {
    reason.contains("signed in") || reason.contains("logged in")
}

fn one_line(message: &str) -> String {
    message.lines().next().unwrap_or(message).trim().to_string()
}

pub fn run() -> Result<i32> {
    let cfg = crate::commands::account::load_account_config(None)?;
    let mut lines: Vec<String> = Vec::new();
    let mut reported_providers: BTreeSet<String> = BTreeSet::new();

    if let Err(error) = crate::account_credentials::reconcile_installed_snapshots() {
        lines.extend(format!("{error:#}").lines().map(str::to_owned));
    }
    for provider_name in crate::accounts::configured_provider_names(cfg.as_ref()) {
        let provider = AccountProvider::parse(&provider_name)?;
        for snapshot in crate::accounts::account_statuses(cfg.as_ref(), &provider, None)? {
            if snapshot.status != AccountStatus::SignedOut {
                continue;
            }
            let account = snapshot.account;
            let resolution = if !crate::account_credentials::vault_unlocked() {
                "run `tm setup` to unlock the account vault".to_string()
            } else {
                format!(
                    "run `tm account login {provider_name} {account}` on a machine with this account to sync a fresh login"
                )
            };
            lines.push(format!(
                "{provider_name} {account} is signed out; {resolution}"
            ));
            reported_providers.insert(provider_name.clone());
        }
    }

    // then launchability: every runner the groups name, through placement's
    // own per-runner verdict on this machine's current catalog.
    let cwd = std::env::current_dir().unwrap_or_else(|_| {
        crate::paths::login_home_dir().unwrap_or_else(|_| std::path::PathBuf::from("/tmp"))
    });
    let catalog = crate::agents::catalog(&cwd)
        .context("build this machine's agent catalog for the login audit")?;
    let runner_provider: HashMap<&str, &str> = catalog
        .runners
        .runners
        .iter()
        .filter_map(|runner| {
            runner
                .account_provider
                .as_deref()
                .map(|provider| (runner.id.as_str(), provider))
        })
        .collect();
    let groups = cfg.public_runner_groups();
    let mut runners: Vec<&str> = Vec::new();
    for group in &groups {
        for runner in group.runners() {
            if !runners.iter().any(|seen| *seen == runner) {
                runners.push(runner);
            }
        }
    }
    for runner in runners {
        let Some(reason) = crate::placement::audit_runner_refusal(
            &catalog,
            cfg.as_ref(),
            &cwd.to_string_lossy(),
            runner,
        ) else {
            continue;
        };
        let reason = one_line(&reason);
        if refusal_is_expected_routing_state(&reason) {
            continue;
        }
        if refusal_is_sign_in(&reason)
            && runner_provider
                .get(runner)
                .is_some_and(|provider| reported_providers.contains(*provider))
        {
            continue;
        }
        lines.push(format!("runner {runner}: {reason}"));
    }

    for line in &lines {
        println!("{line}");
    }
    Ok(0)
}
