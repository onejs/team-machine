use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::serve::{PortHolder, ServeInfo};

pub struct DoctorRequest {
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct Check {
    name: String,
    status: &'static str,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl Check {
    fn result(name: impl Into<String>, result: Result<String>, fix: impl Into<String>) -> Self {
        let name = name.into();
        match result {
            Ok(detail) => Self {
                name,
                status: "ok",
                detail,
                fix: None,
            },
            Err(error) => Self {
                name,
                status: "fail",
                detail: format!("{error:#}"),
                fix: Some(fix.into()),
            },
        }
    }

    fn skipped(name: &str, detail: &str) -> Self {
        Self {
            name: name.into(),
            status: "skip",
            detail: detail.into(),
            fix: None,
        }
    }

    fn optional(mut self) -> Self {
        if self.status == "fail" {
            self.status = "warn";
        }
        self
    }
}

#[derive(Debug, Serialize)]
struct LaunchEnvCheck {
    runner: String,
    variable: String,
    ok: bool,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub fn run(request: DoctorRequest) -> anyhow::Result<i32> {
    let cwd = std::env::current_dir()?;
    let bun = super::setup::check_bun();
    let providers = if bun.is_ok() {
        super::setup::providers()
    } else {
        Vec::new()
    };
    let ready = providers
        .iter()
        .filter(|status| status.sign_in == Some(true))
        .map(|status| status.provider.as_str())
        .collect::<Vec<_>>();
    let provider = if bun.is_err() {
        Check::skipped("provider", "Bun is required to check sign-in")
    } else if ready.is_empty() {
        let fix = providers
            .iter()
            .find(|status| status.version.is_some())
            .map_or_else(
                || "Install and sign in to Claude Code or Codex, then run `tm setup`.".into(),
                |status| {
                    format!(
                        "Run `{}`, then run `tm setup check`.",
                        super::setup::sign_in_command(status.provider.adapter())
                    )
                },
            );
        Check::result(
            "provider",
            Err(anyhow::anyhow!("no coding agent ready")),
            fix,
        )
    } else {
        Check::result("provider", Ok(format!("{} ready", ready.join(", "))), "")
    };
    let daemon = ServeInfo::load()
        .map_err(|_| anyhow::anyhow!("not running"))
        .and_then(|info| {
            ensure!(
                info.verified_pid().is_some(),
                "the daemon in serve.info did not answer"
            );
            let addr = info
                .addr
                .parse::<SocketAddr>()
                .context("parse daemon address")?;
            Ok((info, addr))
        });
    let mut checks = vec![
        provider,
        Check::result(
            "daemon",
            daemon
                .as_ref()
                .map(|(_, addr)| format!("answering at {addr}"))
                .map_err(|error| anyhow::anyhow!("{error:#}")),
            if super::setup::needs_setup()? {
                "Run `tm setup`."
            } else {
                "Run `tm daemon install`."
            },
        ),
        match &daemon {
            Ok((_, addr)) => Check::result(
                "versions",
                compare_versions(*addr),
                "Use the same Team Machine release for the CLI and daemon, then run `tm daemon install`.",
            ),
            Err(_) => Check::skipped("versions", "daemon unavailable"),
        },
        Check::result(
            "disk",
            check_disk(),
            "Free space on the volume holding the Team Machine data directory.",
        ),
    ];

    let launch_env = if bun.is_ok() {
        let config = inspect_config(&cwd);
        let launch_env = config
            .as_ref()
            .map_or_else(|_| Vec::new(), |snapshot| inspect_launch_env(snapshot));
        checks.push(Check::result(
            "config",
            config.map(|_| "valid".into()),
            "Correct the reported configuration error and run `tm context check`.",
        ));
        launch_env
    } else {
        Vec::new()
    };
    checks.push(Check::result(
        "bun",
        bun,
        format!("Run `{}`.", super::setup::BUN_INSTALL),
    ));
    for check in &launch_env {
        let variable = &check.variable;
        checks.push(Check::result(
            format!("environment {} {variable}", check.runner),
            check.error.as_ref().map_or_else(
                || Ok(check.source.into()),
                |error| Err(anyhow::anyhow!("{error}")),
            ),
            format!("Correct {variable} in the profile for {}.", check.runner),
        ));
    }
    let service = super::daemon::service_diagnostic();
    checks.push(if daemon.is_ok() && service.is_err() {
        Check::skipped("service", "foreground daemon is running")
    } else {
        Check::result(
            "service",
            service,
            "Run `tm daemon install` from your login shell.",
        )
        .optional()
    });
    checks.push(check_port(daemon.as_ref().ok().map(|(_, addr)| *addr)));
    checks.push(check_pairing(daemon.as_ref().ok()).optional());
    checks.extend(provider_checks(&providers).into_iter().map(Check::optional));
    checks.extend(wrapper_checks().into_iter().map(Check::optional));

    let ok = checks.iter().all(|check| check.status != "fail");
    if request.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": ok,
                "checks": checks,
                "launch_env": launch_env,
            }))?
        );
    } else {
        for check in &checks {
            println!("{:<5} {} ({})", check.status, check.name, check.detail);
            if let Some(fix) = &check.fix {
                println!("      {fix}");
            }
        }
    }
    Ok(i32::from(!ok))
}

fn inspect_config(
    cwd: &std::path::Path,
) -> Result<std::sync::Arc<crate::config_engine::EffectiveConfigSnapshot>> {
    let _ = crate::config::Config::load_for_cwd(cwd)?;
    let _ = tm_policy::load_model_settings_for(cwd)?;
    crate::global_context::check_config_files()?;
    let report = crate::config_engine::load(cwd)?;
    report.snapshot.with_context(|| {
        report
            .errors
            .iter()
            .map(|error| {
                format!(
                    "{}{}: {}",
                    error.path.display(),
                    error.pointer,
                    error.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn compare_versions(addr: SocketAddr) -> Result<String> {
    let local = crate::build_info::current();
    let live = super::daemon::serving_build(addr)?;
    ensure!(
        local.git_sha == live.git_sha && local.git_dirty == live.git_dirty,
        "CLI build {} differs from daemon build {}",
        local.git_sha_short,
        live.git_sha_short
    );
    Ok(format!(
        "tm {} ({})",
        env!("CARGO_PKG_VERSION"),
        local.git_sha_short
    ))
}

fn check_port(running: Option<SocketAddr>) -> Check {
    if let Some(addr) = running {
        return Check::result("port", Ok(format!("daemon owns {addr}")), "");
    }
    let result = super::daemon::configured_address().and_then(|addr| {
        let listener = TcpListener::bind(addr).with_context(|| format!("cannot bind {addr}"))?;
        if cfg!(target_os = "macos") && addr.ip().is_unspecified() && addr.port() != 0 {
            drop(listener);
            TcpListener::bind(crate::serve::loopback_reachable_addr(addr))
                .with_context(|| format!("loopback port {} is occupied", addr.port()))?;
        }
        Ok(format!("{addr} is available"))
    });
    Check::result(
        "port",
        result,
        "Free the daemon port or run `tm daemon install --port <free-port>`.",
    )
}

fn check_pairing(daemon: Option<&(ServeInfo, SocketAddr)>) -> Check {
    let Some((info, addr)) = daemon else {
        return Check::skipped("phone pairing", "daemon unavailable");
    };
    if addr.ip().is_loopback() {
        return Check::skipped(
            "phone pairing",
            "local-only bind. Run `tm app connect --setup` to enable phone access",
        );
    }
    let result = (|| {
        ensure!(
            info.token.as_ref().is_some_and(|token| !token.is_empty()),
            "the daemon has no pairing token"
        );
        let address = crate::netif::reachable_ipv4s()
            .iter()
            .map(|entry| SocketAddr::from((entry.ip, addr.port())))
            .find(|address| {
                matches!(crate::serve::probe_port_holder(*address, Duration::from_millis(400)),
                PortHolder::TeamMachine { pid: Some(pid) } if pid == info.pid)
            })
            .context("no network address answered from this daemon")?;
        Ok(format!("daemon answers at {address}"))
    })();
    Check::result(
        "phone pairing",
        result,
        "Join the same network as your phone and run `tm app connect --setup`.",
    )
}

fn check_disk() -> Result<String> {
    let bytes = crate::local_health::free_disk_bytes()?;
    ensure!(bytes > 0, "the Team Machine data volume is full");
    Ok(format!(
        "{:.1} GiB free",
        bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    ))
}

fn provider_checks(providers: &[super::setup::ProviderStatus]) -> Vec<Check> {
    let mut checks = provider_diagnostics(providers);
    checks.extend(
        crate::local_health::process_and_login(providers).map(|check| Check {
            name: check.name.to_ascii_lowercase(),
            status: match check.status.as_str() {
                "ok" => "ok",
                "warn" => "warn",
                _ => "skip",
            },
            detail: check.detail,
            fix: None,
        }),
    );
    checks
}

fn provider_diagnostics(providers: &[super::setup::ProviderStatus]) -> Vec<Check> {
    let mut rows = Vec::new();
    for status in providers {
        let name = status.provider.as_str();
        let Some(version) = &status.version else {
            continue;
        };
        let version_check = if version == "version unavailable" {
            Err(anyhow::anyhow!("the executable did not report a version"))
        } else {
            Ok(version.clone())
        };
        rows.push(Check::result(
            format!("{name} version"),
            version_check,
            format!("Reinstall {name}, then verify `{name} --version`."),
        ));
        let sign_in = match status.sign_in {
            Some(true) => Ok("signed in".into()),
            Some(false) => Err(anyhow::anyhow!("signed out")),
            None => Err(anyhow::anyhow!("sign-in could not be verified")),
        };
        rows.push(Check::result(
            format!("{name} sign-in"),
            sign_in,
            format!(
                "Check your account with `{}`.",
                super::setup::sign_in_command(status.provider.adapter())
            ),
        ));
    }
    rows
}

fn wrapper_checks() -> Vec<Check> {
    let mut checks = vec![];
    match super::setup_shell::configured_wrappers() {
        Ok(Some(dir)) => {
            let result = (|| {
                use std::os::unix::fs::PermissionsExt;
                let mut count = 0;
                for entry in std::fs::read_dir(&dir)? {
                    let path = entry?.path();
                    if !path.is_file() {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    if !text
                        .lines()
                        .any(|line| line == "# generated by `tm setup-shell`")
                    {
                        continue;
                    }
                    ensure!(
                        path.metadata()?.permissions().mode() & 0o111 != 0,
                        "{} is not executable",
                        path.display()
                    );
                    count += 1;
                }
                if count == 0 {
                    bail!("no generated wrappers found in {}", dir.display());
                }
                Ok(format!("{count} executable wrappers in {}", dir.display()))
            })();
            checks.push(Check::result(
                "shell wrappers",
                result,
                "Run `tm setup` and reinstall the shell wrappers.",
            ));
        }
        Ok(None) => checks.push(Check::skipped(
            "shell wrappers",
            "no wrapper setup for this shell",
        )),
        Err(error) => checks.push(Check::result(
            "shell wrappers",
            Err(error),
            "Run `tm setup` and reinstall the shell wrappers.",
        )),
    }
    if crate::paths::state_dir().is_ok_and(|path| path.is_dir()) {
        checks.push(Check::result(
            "session wrappers",
            crate::session::require_compatible_wrapper_protocols().map(|fleet| {
                format!(
                    "{} current, {} compatible",
                    fleet.current, fleet.legacy_compatible
                )
            }),
            "Restart the incompatible sessions with the installed Team Machine release.",
        ));
    }
    checks
}

fn inspect_launch_env(
    config: &crate::config_engine::EffectiveConfigSnapshot,
) -> Vec<LaunchEnvCheck> {
    let mut checks = Vec::new();
    for (runner, recipe) in &config.runners {
        for (key, value) in &recipe.value.environment {
            let result = crate::commands::resume::resolve_env_value_checked(value);
            checks.push(LaunchEnvCheck {
                runner: runner.clone(),
                variable: key.clone(),
                ok: result.is_ok(),
                source: if value.starts_with('!') {
                    "command"
                } else {
                    "literal"
                },
                error: result.err().map(|error| error.to_string()),
            });
        }
        for key in &recipe.value.required_environment {
            if !recipe.value.environment.contains_key(key) {
                checks.push(LaunchEnvCheck {
                    runner: runner.clone(),
                    variable: key.clone(),
                    ok: false,
                    source: "required",
                    error: Some("required variable has no configured value".to_string()),
                });
            }
        }
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_each_agent_env_without_exposing_resolved_values() {
        let root = tempfile::tempdir().unwrap();
        let runners = root.path().join("runners");
        std::fs::create_dir_all(&runners).unwrap();
        let runner = |environment: &str, required: &str| {
            format!(
                "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nrequired_environment: {required}\nenvironment:\n{environment}options: {{}}\ndefaults: {{}}\npresentation:\n  label: Test\n"
            )
        };
        std::fs::write(
            runners.join("deepseek-v4.yaml"),
            runner(
                "  ANTHROPIC_AUTH_TOKEN: '!printf secret'\n  ANTHROPIC_BASE_URL: https://example.invalid\n",
                "[]",
            ),
        )
        .unwrap();
        std::fs::write(
            runners.join("empty-key.yaml"),
            runner("  ANTHROPIC_AUTH_TOKEN: \"!printf '  '\"\n", "[]"),
        )
        .unwrap();
        std::fs::write(
            runners.join("missing-required.yaml"),
            runner("  OTHER: value\n", "[OPENAI_API_KEY]"),
        )
        .unwrap();
        let report = crate::config_engine::load_from_roots(root.path(), None);
        let snapshot = report.snapshot.expect("valid runner fixtures");
        let checks = inspect_launch_env(&snapshot);
        assert_eq!(checks.len(), 5);
        assert_eq!(checks.iter().filter(|check| check.ok).count(), 3);
        let failure = checks
            .iter()
            .find(|check| !check.ok)
            .expect("empty resolver failure");
        assert_eq!(failure.runner, "empty-key");
        assert_eq!(failure.variable, "ANTHROPIC_AUTH_TOKEN");
        assert!(
            failure
                .error
                .as_deref()
                .is_some_and(|error| error.contains("empty output"))
        );
        assert!(checks.iter().any(|check| {
            check.runner == "missing-required" && check.variable == "OPENAI_API_KEY" && !check.ok
        }));
        let encoded = serde_json::to_string(&checks).unwrap();
        assert!(!encoded.contains("secret"));
        assert!(!encoded.contains("https://example.invalid"));
    }
}
