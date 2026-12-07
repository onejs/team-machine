//! `tm run` — interactive launcher, or a direct shell create+attach.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::cli::{AttachRequest, NewRequest, ResumeRequest};
use crate::commands::{attach, list, resume, spawn};
use crate::config_engine::{
    OptionValue, PublicRunner, PublicRunnerCatalog, RunnerOptionChoice, RunnerOptionKind,
};
use crate::session::{self, ScopeFilter};
use crate::tui::menu::{Menu, MenuItem, MenuOutcome, run_menu};

pub fn run(request: NewRequest) -> Result<i32> {
    match request.shell.as_deref() {
        None => run_launcher(request),
        Some(shell) => spawn_shell(shell, request.machine, request.cwd),
    }
}

fn spawn_shell(
    shell: &str,
    machine: Option<String>,
    requested_cwd: Option<PathBuf>,
) -> Result<i32> {
    let remote_default = machine.is_some() && requested_cwd.is_none();
    let cwd = requested_cwd.or_else(|| {
        if remote_default {
            Some(PathBuf::from("/"))
        } else {
            std::env::current_dir().ok()
        }
    });
    let command = if remote_default {
        vec![
            "sh".to_string(),
            "-lc".to_string(),
            format!("cd \"$HOME\" && exec {shell}"),
        ]
    } else {
        vec![shell.to_string()]
    };
    let id = spawn::spawn_one(&spawn::SpawnRequest {
        command,
        cwd,
        target_cwd: None,
        machine,
        here: false,
        inline_mode: Some(crate::config_engine::RunnerMode::Terminal),
        inline_capture_provider_raw: Some(false),
        sidecars_off: true,
        ..base_spawn()
    })
    .context("create shell session")?;
    attach_session(&id)
}

fn spawn_runner(
    runner: &PublicRunner,
    options: BTreeMap<String, OptionValue>,
    account: Option<String>,
    machine: Option<String>,
    cwd: Option<PathBuf>,
) -> Result<i32> {
    let cwd = cwd.or_else(|| std::env::current_dir().ok());
    let id = spawn::spawn_one(&spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec {
            runner: Some(runner.id.clone()),
            options,
            account,
            ..Default::default()
        },
        cwd,
        target_cwd: None,
        machine,
        here: false,
        sidecars_off: false,
        ..base_spawn()
    })
    .with_context(|| format!("create {} session", runner.presentation.label))?;
    attach_session(&id)
}

fn attach_session(id: &str) -> Result<i32> {
    attach::run(AttachRequest {
        session: id.to_string(),
    })
    .with_context(|| {
        format!("session {id} was created but could not be attached; run `tm attach {id}`")
    })
}

fn base_spawn() -> spawn::SpawnRequest {
    spawn::SpawnRequest {
        launch: crate::commands::spawn::LaunchSpec::default(),
        finish_notice_muted: false,
        spawner_id: None,
        cwd: None,
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        machine: None,
        here: false,
        parent_id: crate::authorization::current_session(),
        adopt_session_id: None,
        kept_brief: None,
        command: Vec::new(),
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: false,
        throttle_interval_ms: None,
        lifecycle_managed: false,
        dry_run: false,
        json: false,
        quiet: true,
        env: Default::default(),
        stdin_b64: None,
        pty_raw_output: false,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: None,
        privilege_origin: None,
        launch_token: None,
    }
}

fn run_launcher(request: NewRequest) -> Result<i32> {
    if !std::io::stdout().is_terminal() {
        bail!("tm run needs a TTY, or pass a shell such as `tm run sh`");
    }
    let catalog = runner_catalog()?;
    let mut breadcrumb: Vec<String> = Vec::new();
    loop {
        match pick("new", &breadcrumb, root_items(&catalog))? {
            None => return Ok(0),
            Some(id) if id == "shell" => {
                let machine = pick_machine(&breadcrumb, "Shell")?;
                match machine {
                    MachinePick::Cancel => {
                        breadcrumb.clear();
                        continue;
                    }
                    MachinePick::Chosen(machine) => {
                        return spawn_shell(
                            "sh",
                            machine.or(request.machine.clone()),
                            request.cwd.clone(),
                        );
                    }
                }
            }
            Some(id) if id == "sessions" => match run_sessions()? {
                Some(code) => return Ok(code),
                None => {
                    breadcrumb.clear();
                    continue;
                }
            },
            Some(provider) => {
                match launch_provider(&catalog, &provider, &request, &mut breadcrumb)? {
                    Some(code) => return Ok(code),
                    None => {
                        breadcrumb.clear();
                        continue;
                    }
                }
            }
        }
    }
}

fn launch_provider(
    catalog: &PublicRunnerCatalog,
    provider: &str,
    request: &NewRequest,
    breadcrumb: &mut Vec<String>,
) -> Result<Option<i32>> {
    breadcrumb.clear();
    breadcrumb.push(provider_label(catalog, provider));
    let model = match pick_or_skip(breadcrumb, "model", models_for(catalog, provider))? {
        None => return Ok(None),
        Some(value) => value,
    };
    if let Some(model) = model.as_ref() {
        breadcrumb.push(model.label.clone());
    }
    let effort = match pick_or_skip(
        breadcrumb,
        "effort",
        efforts_for(
            catalog,
            provider,
            model.as_ref().map(|value| value.id.as_str()),
        ),
    )? {
        None => return Ok(None),
        Some(value) => value,
    };
    if let Some(effort) = effort.as_ref() {
        breadcrumb.push(effort.label.clone());
    }
    let account = match pick_or_skip(breadcrumb, "account", accounts_for(catalog, provider))? {
        None => return Ok(None),
        Some(value) => value,
    };
    if let Some(account) = account.as_ref() {
        breadcrumb.push(account.label.clone());
    }
    let machine = match pick_machine(breadcrumb, "machine")? {
        MachinePick::Cancel => return Ok(None),
        MachinePick::Chosen(machine) => machine.or(request.machine.clone()),
    };
    let runner = pick_runner(
        catalog,
        provider,
        model.as_ref().map(|value| value.id.as_str()),
        effort.as_ref().map(|value| value.id.as_str()),
    )
    .with_context(|| format!("no available runner for {provider}"))?;
    let mut options = BTreeMap::new();
    if let Some(model) = model {
        options.insert("model".to_string(), OptionValue::String(model.id));
    }
    if let Some(effort) = effort {
        options.insert("effort".to_string(), OptionValue::String(effort.id));
    }
    Ok(Some(spawn_runner(
        &runner,
        options,
        account.map(|value| value.id),
        machine,
        request.cwd.clone(),
    )?))
}

struct Choice {
    id: String,
    label: String,
}

enum MachinePick {
    Cancel,
    Chosen(Option<String>),
}

fn pick_or_skip(
    breadcrumb: &[String],
    axis: &str,
    choices: Vec<Choice>,
) -> Result<Option<Option<Choice>>> {
    match choices.len() {
        0 => Ok(Some(None)),
        1 => Ok(Some(choices.into_iter().next())),
        _ => {
            let items = choices
                .iter()
                .map(|choice| MenuItem::Action {
                    id: choice.id.clone(),
                    label: choice.label.clone(),
                })
                .collect();
            match pick(axis, breadcrumb, items)? {
                None => Ok(None),
                Some(id) => Ok(Some(choices.into_iter().find(|choice| choice.id == id))),
            }
        }
    }
}

fn pick_machine(breadcrumb: &[String], axis: &str) -> Result<MachinePick> {
    let machines = machine_choices();
    match machines.len() {
        0 | 1 => Ok(MachinePick::Chosen(None)),
        _ => {
            let items = machines
                .iter()
                .map(|(id, label)| MenuItem::Action {
                    id: id.clone(),
                    label: label.clone(),
                })
                .collect();
            match pick(axis, breadcrumb, items)? {
                None => Ok(MachinePick::Cancel),
                Some(id) => Ok(MachinePick::Chosen(Some(id))),
            }
        }
    }
}

fn pick(axis: &str, breadcrumb: &[String], items: Vec<MenuItem>) -> Result<Option<String>> {
    let title = if breadcrumb.is_empty() {
        None
    } else {
        Some(breadcrumb.join(" › "))
    };
    let menu = Menu {
        title,
        hint: Some(format!("{axis}   ↑/↓ move · enter · q back")),
        items,
    };
    match run_menu(&menu)? {
        MenuOutcome::Cancel => Ok(None),
        MenuOutcome::Chosen(id) => Ok(Some(id)),
    }
}

fn root_items(catalog: &PublicRunnerCatalog) -> Vec<MenuItem> {
    let mut items = vec![
        MenuItem::Action {
            id: "shell".into(),
            label: "Shell".into(),
        },
        MenuItem::Action {
            id: "sessions".into(),
            label: "Sessions".into(),
        },
        MenuItem::Separator,
        MenuItem::Disabled {
            label: "New Session".into(),
        },
    ];
    let mut seen = std::collections::BTreeSet::new();
    for runner in catalog
        .runners
        .iter()
        .filter(|runner| runner.available && runner.presentation.create_session)
    {
        let provider = runner
            .presentation
            .provider
            .clone()
            .unwrap_or_else(|| runner.id.clone());
        if !seen.insert(provider.clone()) {
            continue;
        }
        items.push(MenuItem::Action {
            id: provider,
            label: runner.presentation.label.clone(),
        });
    }
    items
}

fn provider_label(catalog: &PublicRunnerCatalog, provider: &str) -> String {
    catalog
        .runners
        .iter()
        .find(|runner| {
            runner.presentation.provider.as_deref() == Some(provider) || runner.id == provider
        })
        .map(|runner| runner.presentation.label.clone())
        .unwrap_or_else(|| provider.to_string())
}

fn models_for(catalog: &PublicRunnerCatalog, provider: &str) -> Vec<Choice> {
    let mut seen = std::collections::BTreeSet::new();
    let mut models = Vec::new();
    for runner in provider_runners(catalog, provider) {
        for choice in option_choices(runner, "model", &BTreeMap::new()) {
            if seen.insert(choice.id.clone()) {
                models.push(choice);
            }
        }
    }
    models
}

fn efforts_for(catalog: &PublicRunnerCatalog, provider: &str, model: Option<&str>) -> Vec<Choice> {
    let mut selected = BTreeMap::new();
    if let Some(model) = model {
        selected.insert("model".to_string(), OptionValue::String(model.to_string()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut efforts = Vec::new();
    for runner in provider_runners(catalog, provider) {
        if let Some(model) = model
            && !runner_accepts(runner, "model", model)
        {
            continue;
        }
        for choice in option_choices(runner, "effort", &selected) {
            if seen.insert(choice.id.clone()) {
                efforts.push(choice);
            }
        }
    }
    efforts
}

fn accounts_for(catalog: &PublicRunnerCatalog, provider: &str) -> Vec<Choice> {
    let mut seen = std::collections::BTreeSet::new();
    let mut accounts = Vec::new();
    for runner in provider_runners(catalog, provider) {
        for account in &runner.account_ids {
            if seen.insert(account.clone()) {
                accounts.push(Choice {
                    id: account.clone(),
                    label: account.clone(),
                });
            }
        }
    }
    accounts
}

fn provider_runners<'a>(catalog: &'a PublicRunnerCatalog, provider: &str) -> Vec<&'a PublicRunner> {
    catalog
        .runners
        .iter()
        .filter(|runner| {
            runner.available
                && runner.presentation.create_session
                && (runner.presentation.provider.as_deref() == Some(provider)
                    || runner.id == provider)
        })
        .collect()
}

fn pick_runner(
    catalog: &PublicRunnerCatalog,
    provider: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Option<PublicRunner> {
    provider_runners(catalog, provider)
        .into_iter()
        .find(|runner| {
            model.is_none_or(|value| runner_accepts(runner, "model", value))
                && effort.is_none_or(|value| runner_accepts(runner, "effort", value))
        })
        .cloned()
}

fn option_choices(
    runner: &PublicRunner,
    name: &str,
    selected: &BTreeMap<String, OptionValue>,
) -> Vec<Choice> {
    let Some(option) = runner.options.get(name) else {
        return runner
            .defaults
            .get(name)
            .and_then(|value| match value {
                OptionValue::String(value) if !value.is_empty() => Some(vec![Choice {
                    id: value.clone(),
                    label: value.clone(),
                }]),
                _ => None,
            })
            .unwrap_or_default();
    };
    if option.kind != RunnerOptionKind::Enum || option.values.is_empty() {
        return runner
            .defaults
            .get(name)
            .and_then(|value| match value {
                OptionValue::String(value) if !value.is_empty() => Some(vec![Choice {
                    id: value.clone(),
                    label: option_label(&option.values, value),
                }]),
                _ => None,
            })
            .unwrap_or_default();
    }
    option
        .values
        .iter()
        .filter(|choice| choice_allowed(choice, selected))
        .filter_map(|choice| match &choice.value {
            OptionValue::String(value) if !value.is_empty() => Some(Choice {
                id: value.clone(),
                label: if choice.label.is_empty() {
                    value.clone()
                } else {
                    choice.label.clone()
                },
            }),
            _ => None,
        })
        .collect()
}

fn option_label(choices: &[RunnerOptionChoice], value: &str) -> String {
    choices
        .iter()
        .find(|choice| match &choice.value {
            OptionValue::String(candidate) => candidate == value,
            _ => false,
        })
        .map(|choice| choice.label.clone())
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| value.to_string())
}

fn choice_allowed(choice: &RunnerOptionChoice, selected: &BTreeMap<String, OptionValue>) -> bool {
    choice.compatible_with.iter().all(|(key, allowed)| {
        selected
            .get(key)
            .is_none_or(|value| allowed.contains(value))
    })
}

fn runner_accepts(runner: &PublicRunner, name: &str, value: &str) -> bool {
    if let Some(option) = runner.options.get(name)
        && option.kind == RunnerOptionKind::Enum
        && !option.values.is_empty()
    {
        return option.values.iter().any(|choice| match &choice.value {
            OptionValue::String(candidate) => candidate == value,
            _ => false,
        });
    }
    match runner.defaults.get(name) {
        Some(OptionValue::String(default)) => default == value,
        _ => true,
    }
}

fn runner_catalog() -> Result<PublicRunnerCatalog> {
    let global = crate::paths::state_dir()?;
    let cwd = std::env::current_dir().ok();
    let project = cwd.as_deref().map(crate::scope::project_root);
    let report = crate::config_engine::load_from_roots(&global, project.as_deref());
    let snapshot = report
        .snapshot
        .context("engine configuration did not load")?;
    Ok(snapshot.public_runner_catalog())
}

fn machine_choices() -> Vec<(String, String)> {
    let Ok(client) = crate::commands::federated::DaemonClient::load_fleet() else {
        return Vec::new();
    };
    let Ok(machines) = list::known_machines(&client) else {
        return Vec::new();
    };
    machines
        .into_iter()
        .map(|machine| (machine.machine_id, machine.label))
        .collect()
}

fn run_sessions() -> Result<Option<i32>> {
    let rows = session_rows()?;
    if rows.is_empty() {
        pick(
            "sessions",
            &["Sessions".into()],
            vec![
                MenuItem::Disabled {
                    label: "no sessions".into(),
                },
                MenuItem::Action {
                    id: "back".into(),
                    label: "Back".into(),
                },
            ],
        )?;
        return Ok(None);
    }
    let items = rows
        .iter()
        .map(|row| MenuItem::Action {
            id: row.id.clone(),
            label: row.label.clone(),
        })
        .collect();
    match pick("sessions", &["Sessions".into()], items)? {
        None => Ok(None),
        Some(id) => {
            let live = rows
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.live)
                .unwrap_or(false);
            if live {
                return Ok(Some(attach::run(AttachRequest { session: id })?));
            }
            Ok(Some(resume::run(ResumeRequest {
                summary: false,
                query: id,
                model: None,
                scope: None,
                all_scopes: true,
                machine: None,
                account: None,
                json: false,
            })?))
        }
    }
}

struct SessionRow {
    id: String,
    live: bool,
    label: String,
}

fn session_rows() -> Result<Vec<SessionRow>> {
    let now = session::now_ms();
    let mut records = session::list_records(ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: false,
    })?;
    records.extend(session::list_recent_exited_records(
        ScopeFilter {
            scope: None,
            all_scopes: true,
            include_exited: true,
        },
        200,
        Some(now.saturating_sub(30 * 60 * 1_000)),
    )?);
    let mut seen = std::collections::HashSet::new();
    records.retain(|record| seen.insert(record.id.clone()));
    records.sort_by_key(|record| {
        std::cmp::Reverse(record.last_state_change_ms.max(record.started_at_ms))
    });
    Ok(records
        .into_iter()
        .map(|mut record| {
            session::enrich_latest_summary_read_only(&mut record);
            let live = session::is_record_live(&record);
            let slug = record
                .slug
                .as_deref()
                .filter(|slug| !slug.is_empty())
                .unwrap_or(&record.id);
            let headline = record
                .latest_summary
                .as_ref()
                .map(|preview| preview.headline.trim())
                .filter(|headline| !headline.is_empty())
                .unwrap_or("");
            let age = crate::commands::format_age(
                now.saturating_sub(record.last_state_change_ms.max(record.started_at_ms)),
            );
            let state = if live { record.state.as_str() } else { "exit" };
            SessionRow {
                id: record.id.clone(),
                live,
                label: format!("{slug}  {state}  {age}  {headline}"),
            }
        })
        .collect())
}
