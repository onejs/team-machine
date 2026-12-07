//! `tm workflow schedules list` / `tm workflow schedules run`.

use anyhow::{Context, Result};

use crate::cli::ScheduledCommandsRequest;
use crate::scheduled_commands;

pub fn run(request: ScheduledCommandsRequest) -> Result<i32> {
    match request {
        ScheduledCommandsRequest::List { json } => list(json),
        ScheduledCommandsRequest::Run { id } => run_once(&id),
    }
}

struct LocalSetup {
    schedule: Vec<scheduled_commands::ScheduleEntry>,
    label: String,
    id: String,
}

fn local_setup() -> Result<LocalSetup> {
    let machine = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    let home = crate::paths::login_home_dir().context("resolve home")?;
    let schedule = scheduled_commands::load_schedule(&home)?;
    let setup = LocalSetup {
        schedule,
        label: machine.label().to_string(),
        id: machine.id().to_string(),
    };
    Ok(setup)
}

fn human_span(total_secs: u64) -> String {
    if total_secs < 90 {
        return format!("{total_secs}s");
    }
    if total_secs < 90 * 60 {
        return format!("{}m", total_secs / 60);
    }
    if total_secs < 48 * 3600 {
        let hours = total_secs / 3600;
        let minutes = total_secs % 3600 / 60;
        return if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{minutes:02}m")
        };
    }
    format!("{}d", total_secs / 86400)
}

fn list(json: bool) -> Result<i32> {
    let setup = local_setup()?;
    if json {
        let rows = scheduled_commands::schedule_status_for_entries(
            setup.schedule,
            &setup.label,
            &setup.id,
        )?;
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    let stamps = scheduled_commands::last_run_path()?;
    let store = scheduled_commands::LastRunStore::open(&stamps);
    let now_ms = crate::events::now_ms();
    println!(
        "{:<24} {:<8} {:<14} {:<14} scope",
        "id", "every", "last run", "next fire"
    );
    for entry in &setup.schedule {
        let here = crate::hooks::runner::machine_matches(entry.options(), &setup.id, &setup.label);
        let last = store.last(&entry.key);
        // stamps live on the machine that runs the entry; this one has none.
        let ago = match last {
            _ if !here => "-".to_string(),
            None => "never".to_string(),
            Some(when) => format!("{} ago", human_span(now_ms.saturating_sub(when) / 1000)),
        };
        let next = match scheduled_commands::next_fire_ms(entry, last, now_ms) {
            _ if !here => "-".to_string(),
            None => "due now".to_string(),
            Some(fire) if fire <= now_ms => "due now".to_string(),
            Some(fire) => format!("in {}", human_span((fire - now_ms) / 1000)),
        };
        let scope = if here { "here" } else { "other" };
        println!(
            "{:<24} {:<8} {:<14} {:<14} {scope}",
            entry.hook.id,
            entry
                .options()
                .every
                .map(|every| human_span(every.0.as_secs()))
                .or_else(|| entry
                    .options()
                    .cron
                    .as_ref()
                    .map(|cron| cron.pattern.to_string()))
                .unwrap_or_default(),
            ago,
            next
        );
    }
    Ok(0)
}

fn run_once(id: &str) -> Result<i32> {
    let setup = local_setup()?;
    let entry = setup
        .schedule
        .iter()
        .find(|entry| entry.hook.id == id || entry.key == id)
        .with_context(|| {
            let known: Vec<&str> = setup
                .schedule
                .iter()
                .map(|entry| entry.hook.id.as_str())
                .collect();
            format!("no scheduled command `{id}` (known: {})", known.join(", "))
        })?;
    anyhow::ensure!(
        crate::hooks::runner::machine_matches(entry.options(), &setup.id, &setup.label),
        "scheduled command `{id}` is not in scope on {} ({}); scoped to {}",
        setup.label,
        setup.id,
        entry.options().machines.join(", "),
    );
    let stamps = scheduled_commands::last_run_path()?;
    let mut store = scheduled_commands::LastRunStore::open(&stamps);
    let report = scheduled_commands::fire_entry(entry, &setup.label, &setup.id, &mut store, true)?;
    println!("{}", report.detail);
    Ok(0)
}
