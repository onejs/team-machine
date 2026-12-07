mod dispatch;
pub(crate) mod events;
mod process;
pub(crate) mod resume;
pub(crate) mod runner;
pub(crate) mod task;

pub(crate) use dispatch::{FleetEvent, available as dispatch_available, publish, run as dispatch};
pub(crate) use events::{HookEnvelope, observe_load_pressure, observe_pressure};
pub(crate) use runner::{evaluate, machine_matches};

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use tm_policy::hooks::{HookEvent, HookOperation};

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// List the global and project hooks in effect here.
    List,
    /// Read hook receipts as JSON lines.
    Log {
        #[arg(long)]
        hook: Option<String>,
    },
    /// Run a hook for a saved event and print its result.
    Test {
        id: String,
        #[arg(long, value_name = "FILE")]
        event: PathBuf,
    },
    /// Print an example event.
    Sample {
        #[arg(value_parser = parse_event_name)]
        event: HookEvent,
    },
    #[command(hide = true)]
    Schema,
}

fn parse_event_name(name: &str) -> Result<HookEvent> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .with_context(|| format!("unknown hook event `{name}`"))
}

pub(crate) fn run(command: Command) -> Result<i32> {
    match command {
        Command::List => {
            for entry in &crate::config_engine::runtime_snapshot(&std::env::current_dir()?)?.hooks {
                let kind = match &entry.value.operation {
                    HookOperation::Action(_) => "action",
                    HookOperation::Run { .. } => "run",
                    HookOperation::Module { .. } => "module",
                    HookOperation::Workflow { .. } => "workflow",
                };
                println!(
                    "{}\t{}\t{}\t{}",
                    entry.qualified_id,
                    entry.value.event.as_str(),
                    kind,
                    entry.path.display()
                );
            }
            Ok(0)
        }
        Command::Log { hook } => {
            runner::log(hook.as_deref(), io::stdout().lock())?;
            Ok(0)
        }
        Command::Test { id, event } => test(&id, &event),
        Command::Sample { event } => {
            print_json(&events::sample(event)?)?;
            Ok(0)
        }
        Command::Schema => {
            print_json(&events::schema()?)?;
            Ok(0)
        }
    }
}

fn test(id: &str, path: &Path) -> Result<i32> {
    let event: HookEnvelope = serde_json::from_reader(std::fs::File::open(path)?)
        .with_context(|| format!("decode event from {}", path.display()))?;
    ensure!(
        event.payload.is_object(),
        "event payload must be a JSON object"
    );
    let cwd = event
        .session
        .as_ref()
        .map(|session| PathBuf::from(&session.cwd));
    let cwd = if event.event == HookEvent::SessionResumeBefore {
        event
            .payload
            .pointer("/repo/primary_checkout")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .or_else(|| cwd.filter(|path| path.is_dir()))
    } else {
        cwd
    }
    .unwrap_or(std::env::current_dir()?);
    let snapshot = crate::config_engine::runtime_snapshot(&cwd)?;
    let mut matches = snapshot
        .hooks
        .iter()
        .filter(|entry| entry.qualified_id == id || entry.id == id);
    let entry = matches
        .next()
        .with_context(|| format!("hook `{id}` is not configured"))?;
    ensure!(
        matches.next().is_none(),
        "hook `{id}` is ambiguous, use the id shown by tm context hooks list"
    );
    let hook = &entry.value;
    ensure!(
        event.event == hook.event,
        "hook `{id}` listens for {}",
        hook.event.as_str()
    );
    if matches!(hook.operation, HookOperation::Action(_)) {
        let event_type = hook
            .event
            .harness_event()
            .context("expected a provider event")?;
        let payload: events::HarnessPayload =
            serde_json::from_value(event.payload).context("decode provider event payload")?;
        let input = tm_policy::PolicyInput {
            event: event_type,
            tool: payload.tool.as_deref(),
            command: Some(&payload.command),
            cwd: Some(&payload.cwd),
        };
        let caller = event
            .session
            .map(|session| tm_policy::PrivilegeCaller::from_session(session.id));
        let verdict = hook.test_action(&input, caller.as_ref())?;
        print_json(&serde_json::json!({"decision":verdict.action, "say":verdict.reason}))?;
        return Ok(0);
    }
    let run = runner::execute(hook, event, &cwd, None, true);
    print_json(
        &serde_json::json!({"receipt":run.receipt,"response":run.reply,"stdout":run.stdout}),
    )?;
    Ok(i32::from(run.receipt.error.is_some()))
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}
