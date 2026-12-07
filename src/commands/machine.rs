//! `tm machine show` / `tm machine list` / `tm machine set` / `tm machine policy`.

use anyhow::{Context, Result};

use crate::cli::{MachineLaunchScope, MachineRequest};
use crate::machine::Machine;

pub fn run(request: MachineRequest) -> Result<i32> {
    match request {
        MachineRequest::Show { json } => show(json),
        MachineRequest::List {
            launch_state: Some(scope),
            ..
        } => launch_state(scope),
        MachineRequest::List { json, .. } => list(json),
        MachineRequest::Status { json } => status(json),
        MachineRequest::SetLabel { label } => set_label(&label),
        MachineRequest::SetSessionPrefix { prefix } => set_session_prefix(&prefix),
        MachineRequest::Policy { machine, all, json } => policy(machine.as_deref(), all, json),
        MachineRequest::Run {
            script,
            machine,
            all,
            args,
        } => run_script(script.as_deref(), machine.as_deref(), all, &args),
    }
}

fn status(json: bool) -> Result<i32> {
    let machines = super::account::fleet_status()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&machines)?);
        return Ok(0);
    }
    let mut rows = vec![["MACHINE", "HARNESS", "VERSION", "ACCOUNT SIGN-INS"].map(str::to_string)];
    for machine in &machines {
        let providers = machine.providers.as_deref().unwrap_or_default();
        let harnesses: std::collections::BTreeSet<&str> = providers
            .iter()
            .map(|provider| provider.provider.as_str())
            .chain(
                machine
                    .harness_versions
                    .iter()
                    .flat_map(|versions| versions.keys().map(String::as_str)),
            )
            .collect();
        if harnesses.is_empty() {
            rows.push([
                machine.label.clone(),
                "—".into(),
                "unknown".into(),
                "—".into(),
            ]);
        }
        for name in harnesses {
            let version = match machine
                .harness_versions
                .as_ref()
                .and_then(|versions| versions.get(name))
            {
                Some(harness) if !harness.installed => "missing",
                Some(harness) => harness.version.as_deref().unwrap_or("unavailable"),
                None => "unknown",
            };
            let sign_ins = providers
                .iter()
                .filter(|provider| provider.provider == name)
                .flat_map(|provider| &provider.accounts)
                .map(|account| {
                    let status = match account.signed_in {
                        Some(true) => "in",
                        Some(false) => "out",
                        None => "unknown",
                    };
                    format!("{} ({status})", account.snapshot.account)
                })
                .collect::<Vec<_>>()
                .join(", ");
            rows.push([
                machine.label.clone(),
                name.into(),
                version.into(),
                if sign_ins.is_empty() {
                    "—".into()
                } else {
                    sign_ins
                },
            ]);
        }
    }
    super::print_table(&rows);
    Ok(0)
}

/// `tm machine run`: a thin runner for the scripts in the team-machine
/// checkout's scripts/machine. a peer runs its own checkout's copy through
/// `tm exec`, so push a script change before running it on other machines.
fn run_script(
    script: Option<&str>,
    machine: Option<&str>,
    all: bool,
    args: &[String],
) -> Result<i32> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let repo = exe
        .ancestors()
        .find(|dir| dir.join("scripts/machine").is_dir())
        .context("no scripts/machine above the tm binary; use the tm installed from a team-machine checkout")?
        .to_path_buf();
    let Some(script) = script else {
        let mut names: Vec<String> = std::fs::read_dir(repo.join("scripts/machine"))?
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                name.strip_suffix(".sh").map(str::to_string)
            })
            .collect();
        names.sort();
        for name in names {
            println!("{name}");
        }
        return Ok(0);
    };
    let relative = format!("scripts/machine/{script}.sh");
    anyhow::ensure!(
        repo.join(&relative).is_file(),
        "no script `{script}` in {}",
        repo.join("scripts/machine").display()
    );
    let local = Machine::load_or_init().context("loading machine identity")?;
    let is_local = |name: &str| {
        name.eq_ignore_ascii_case(local.id()) || name.eq_ignore_ascii_case(&local.current_label())
    };
    let targets: Vec<String> = if all {
        let client = crate::commands::federated::DaemonClient::load_fleet()?;
        let mut machines = crate::commands::list::known_machines(&client)?;
        machines.sort_by_key(|m| (m.role != "self", m.label.to_ascii_lowercase()));
        machines
            .into_iter()
            .filter_map(|m| {
                if m.role == "self" || m.online {
                    Some(m.label)
                } else {
                    println!("== {}: skipped ({})", m.label, m.status_label());
                    None
                }
            })
            .collect()
    } else {
        vec![machine.unwrap_or(local.label()).to_string()]
    };
    let mut failed = Vec::new();
    for target in &targets {
        println!("== {target}: {script}");
        let status = if is_local(target) {
            std::process::Command::new(repo.join(&relative))
                .args(args)
                .current_dir(&repo)
                .status()?
        } else {
            let cwd = crate::commands::spawn::resolve_project_cwd_for_machine(target, &repo)?;
            std::process::Command::new(&exe)
                .args(["run", "--wait", "--machine"])
                .arg(target)
                .arg("--cwd")
                .arg(cwd)
                .args(["--wait-timeout", "15m", "--"])
                .arg(&relative)
                .args(args)
                .status()?
        };
        if !status.success() {
            failed.push(format!("{target} ({status})"));
        }
    }
    if failed.is_empty() {
        Ok(0)
    } else {
        eprintln!("{script} failed on: {}", failed.join(", "));
        Ok(1)
    }
}

/// resolved per-machine policy, for people and for scripts (sim-claim.sh,
/// build dispatchers) that must not keep their own copy of it.
fn policy(machine: Option<&str>, all: bool, json: bool) -> Result<i32> {
    let mut targets = if all || machine.is_some() {
        let mut snapshot = crate::commands::network::daemon_fleet_state()?;
        if let Some(name) = machine {
            snapshot.machines.retain(|machine| {
                machine.machine_id.eq_ignore_ascii_case(name)
                    || machine.label.eq_ignore_ascii_case(name)
            });
            anyhow::ensure!(!snapshot.machines.is_empty(), "no known machine `{name}`");
        }
        snapshot
            .machines
            .into_iter()
            .map(|machine| {
                let policy = snapshot.policies[&machine.machine_id].clone();
                (machine.machine_id, machine.label, policy)
            })
            .collect::<Vec<_>>()
    } else {
        let engine = crate::config_engine::runtime_global_engine()?;
        let local = Machine::load_or_init().context("loading machine identity")?;
        let label = local.current_label();
        let decision = crate::window_policy::evaluate(
            crate::events::now_ms(),
            &[crate::window_policy::Observation {
                machine_id: local.id(),
                label: &label,
                load: Default::default(),
            }],
            crate::window_policy::Terms::policy_projection(),
        )?;
        let policy = crate::fleet_state::FleetMachinePolicy::new(
            engine.machine_policy(local.id(), &label),
            decision.get(local.id()),
        );
        vec![(local.id().into(), label, policy)]
    };
    targets.sort_by_key(|(_, label, _)| label.to_ascii_lowercase());
    let resolved: Vec<serde_json::Value> = targets
        .iter()
        .map(|(id, label, policy)| {
            let mut value = serde_json::to_value(policy).expect("policy serializes");
            value["machine_id"] = id.clone().into();
            value["label"] = label.clone().into();
            value
        })
        .collect();
    if json {
        // one machine prints an object, so a script reads `.simulators` directly.
        let out = if all {
            serde_json::Value::Array(resolved)
        } else {
            resolved[0].clone()
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(0);
    }
    println!(
        "{:<12} {:<12} {:>8} {:>8} {:>9} {:>6} {:>5}  {:<14} worktrees",
        "machine", "placement", "disk GiB", "home GiB", "sessions", "heavy", "sims", "heavy data"
    );
    // serde_json values ignore width, so every cell becomes a string first.
    let cell = |value: &serde_json::Value| match value {
        serde_json::Value::Null => "-".to_string(),
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    for value in resolved {
        println!(
            "{:<12} {:<12} {:>8} {:>8} {:>9} {:>6} {:>5}  {:<14} {}",
            cell(&value["label"]),
            cell(&value["placement"]),
            cell(&value["minimum_free_disk_gib"]),
            cell(&value["minimum_home_free_disk_gib"]),
            cell(&value["max_sessions"]),
            cell(&value["heavy_windows"]),
            cell(&value["simulators"]),
            cell(&value["heavy_data_dir"]),
            cell(&value["worktree_root"]),
        );
    }
    Ok(0)
}

fn launch_state(scope: MachineLaunchScope) -> Result<i32> {
    use crate::launch_policy::LaunchDecisions;
    use crate::placement::{PlacementRequest, valid_cpu_idle, verify_launch_safety};

    let snapshot = crate::commands::network::daemon_fleet_state()?;
    let local = Machine::load_or_init()?;
    let shells = match scope {
        MachineLaunchScope::Local => vec!["local"],
        MachineLaunchScope::Remote => snapshot
            .execution_targets
            .keys()
            .map(String::as_str)
            .collect(),
    };
    let decisions = shells
        .into_iter()
        .map(|shell| {
            let request = PlacementRequest {
                source_machine_id: local.id().to_owned(),
                execution_target: Some(shell.to_owned()),
                ..Default::default()
            };
            Ok((
                shell,
                LaunchDecisions::evaluate(&snapshot, &request)?,
                request,
            ))
        })
        .collect::<Result<Vec<_>>>()?;

    let rows = snapshot
        .machines
        .iter()
        .map(|machine| {
            let policy = &snapshot.policies[&machine.machine_id].machine;
            let load = machine.load.as_ref();
            let idle_cores = load.and_then(|load| {
                valid_cpu_idle(load).map(|idle| crate::admission::free_cores(load, idle))
            });
            let safety = verify_launch_safety(
                machine.online,
                load,
                machine.last_seen_ms,
                policy,
                false,
                snapshot.observed_at_ms,
            );
            let shells = decisions
                .iter()
                .map(|(shell, verdicts, request)| {
                    let result = safety.clone().and_then(|()| {
                        verdicts.choose_shell(&machine.machine_id, request, |_| Ok(()))
                    });
                    let row = match result {
                        Ok((_, verdict, ())) => serde_json::json!({
                            "accepted": true, "seats": verdict.remaining_seats,
                        }),
                        Err(reason) => serde_json::json!({"accepted": false, "reason": reason}),
                    };
                    (*shell, row)
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            serde_json::json!({
                "machine": machine.label,
                "placement": policy.placement,
                "online": machine.online,
                "idle_cores": idle_cores,
                "shells": shells,
            })
        })
        .collect::<Vec<_>>();
    println!("{}", serde_json::to_string(&rows)?);
    Ok(0)
}

fn show(json: bool) -> Result<i32> {
    let machine = Machine::load_or_init().context("loading machine identity")?;
    if json {
        // identity output is public metadata, never the durable key store.
        let mut identity = serde_json::json!({
            "id": machine.id,
            "label": machine.label,
            "session_prefix": machine.session_prefix,
            "hostname": machine.hostname,
            "created_at_ms": machine.created_at_ms,
            "keypair": { "public": machine.keypair.public },
        });
        if let Some(keypair) = &machine.encryption_keypair {
            identity["encryption_keypair"] = serde_json::json!({
                "version": keypair.version,
                "algorithm": keypair.algorithm,
                "public_key": keypair.public_key,
            });
        }
        let text = serde_json::to_string_pretty(&identity)
            .context("serializing public machine identity")?;
        println!("{text}");
    } else {
        println!("id        {}", machine.id());
        println!("label     {}", machine.label());
        println!("hostname  {}", machine.hostname);
        println!("prefix    {}", machine.session_prefix());
        println!("created   {}", machine.created_at_ms);
        println!("pubkey    {}", machine.keypair.public);
    }
    Ok(0)
}

fn list(json: bool) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let mut machines = crate::commands::list::known_machines(&client)?;
    machines.sort_by_key(|machine| (machine.role != "self", machine.label.to_ascii_lowercase()));

    if json {
        // `online` is the coordinator's socket; `reachability` is what the
        // machine reports about its own transports, so a lost tailnet reads
        // degraded while the LAN socket keeps the machine online.
        let rows = machines
            .iter()
            .map(|machine| {
                let mut row = serde_json::to_value(machine)?;
                row["reachability"] = serde_json::json!({
                    "state": if machine.degraded().is_some() { "degraded" } else { "ok" },
                    "detail": machine.degraded(),
                });
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }

    println!("{:<16} {:<20} {:<12} role", "machine", "id", "status");
    for machine in machines {
        println!(
            "{:<16} {:<20} {:<12} {}{}",
            machine.label,
            machine.machine_id,
            machine.status_label(),
            machine.role,
            machine
                .degraded()
                .map_or(String::new(), |why| format!("  ({why})")),
        );
    }
    Ok(0)
}

fn set_label(label: &str) -> Result<i32> {
    let mut machine = Machine::load_or_init().context("loading machine identity")?;
    machine
        .set_label(label)
        .context("persisting machine label")?;
    println!(
        "machine {} relabeled to `{}`",
        machine.id(),
        machine.label()
    );
    Ok(0)
}

fn set_session_prefix(prefix: &str) -> Result<i32> {
    let mut machine = Machine::load_or_init().context("loading machine identity")?;
    machine
        .set_session_prefix(prefix)
        .context("persisting machine session prefix")?;
    println!(
        "machine {} will mint compact sessions as `{}000`, `{}001`, ...",
        machine.id(),
        machine.session_prefix(),
        machine.session_prefix()
    );
    Ok(0)
}
