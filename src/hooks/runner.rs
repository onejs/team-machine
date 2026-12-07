use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tm_policy::hooks::{Hook, HookEvent, HookOperation, HookOptions};

use super::{HookEnvelope, events::HarnessPayload, process};
use crate::events::now_ms;
use crate::windows::BackgroundWindow;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Decision {
    Allow,
    Warn,
    Block,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Message {
    to: String,
    text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    next_wake: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Reply {
    pub decision: Option<Decision>,
    pub say: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<super::resume::ResumeDirective>,
    #[serde(default)]
    pub messages: Vec<Message>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub hook: String,
    pub event: String,
    /// Run start time, in Unix milliseconds.
    pub ts: u64,
    /// Exit status, or null for a process signal, timeout, or launch error.
    pub exit: Option<i32>,
    /// Elapsed time in milliseconds.
    pub duration: u64,
    pub stderr_tail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) struct Run {
    pub receipt: Receipt,
    pub reply: Reply,
    pub stdout: String,
    pub stderr: String,
}

pub(crate) fn options(hook: &Hook) -> Option<&HookOptions> {
    match &hook.operation {
        HookOperation::Run { options, .. }
        | HookOperation::Module { options, .. }
        | HookOperation::Workflow { options, .. } => Some(options),
        HookOperation::Action(_) => None,
    }
}

pub(crate) fn machine_matches(options: &HookOptions, id: &str, label: &str) -> bool {
    options.machines.is_empty()
        || options
            .machines
            .iter()
            .any(|name| name.eq_ignore_ascii_case(id) || name.eq_ignore_ascii_case(label))
}

pub(crate) fn cwd(hook: &HookOptions, event: &HookEnvelope, base: &Path) -> Result<PathBuf> {
    let home = crate::paths::login_home_dir()?;
    Ok(if let Some(cwd) = hook.cwd.as_deref() {
        base.join(process::expand_home(&home, cwd))
    } else if event.event == HookEvent::SessionResumeBefore {
        base.to_owned()
    } else if let Some(session) = &event.session
        && Path::new(&session.cwd).is_dir()
    {
        PathBuf::from(&session.cwd)
    } else {
        base.to_owned()
    })
}

pub(crate) fn execute(
    hook: &Hook,
    mut event: HookEnvelope,
    base: &Path,
    window: Option<BackgroundWindow>,
    test: bool,
) -> Run {
    let started = Instant::now();
    let ts = now_ms();
    event.hook.clone_from(&hook.id);
    let source_session = event.session.as_ref().map(|session| session.id.clone());
    let mut exit = None;
    let mut stdout = String::new();
    let mut stderr = String::new();

    let result = (|| -> Result<Reply> {
        let options = options(hook).context("this hook uses a built-in verdict")?;
        let sync = hook.event.is_synchronous();
        let timeout = options.timeout.map_or_else(
            || Duration::from_secs(if sync { 5 } else { 300 }),
            |timeout| timeout.0,
        );
        let cwd = cwd(options, &event, base)?;
        match &hook.operation {
            HookOperation::Run { run, .. } => {
                let output = process::run(
                    run,
                    &cwd,
                    &event,
                    timeout,
                    options.background,
                    window,
                    &options.env,
                )?;
                let failure = output.failure(timeout);
                exit = if output.timed_out {
                    None
                } else {
                    output.status.code()
                };
                stdout = output.stdout;
                stderr = output.stderr;
                if let Some(error) = failure {
                    bail!("{error}");
                }
                if sync && !stdout.trim().is_empty() {
                    return serde_json::from_str(&stdout).context("invalid hook response");
                }
                let messages = serde_json::from_str::<serde_json::Value>(&stdout)
                    .ok()
                    .and_then(|mut value| value.as_object_mut()?.remove("messages"));
                Ok(Reply {
                    messages: messages
                        .map(serde_json::from_value)
                        .transpose()
                        .context("invalid hook messages")?
                        .unwrap_or_default(),
                    ..Reply::default()
                })
            }
            HookOperation::Module { module, .. } => {
                let outcome = crate::scripts::run_hook(crate::scripts::HookScriptRequest {
                    module,
                    event: &event,
                    cwd: &cwd,
                    timeout,
                    options,
                    window,
                })?;
                exit = outcome.exit;
                stdout = outcome.stdout;
                stderr = outcome.stderr;
                if let Some(error) = outcome.error {
                    bail!("{error}");
                }
                Ok(outcome.reply)
            }
            HookOperation::Workflow { workflow, .. } => {
                drop(window);
                let outcome =
                    crate::commands::workflow::run_hook_workflow(cwd, workflow, event, timeout)?;
                if outcome.status != crate::commands::workflow::WorkflowRunStatus::Succeeded {
                    bail!(
                        "{}",
                        outcome.error.unwrap_or_else(|| "workflow canceled".into())
                    );
                }
                exit = Some(0);
                match outcome.result {
                    Some(value) if value.is_object() => {
                        serde_json::from_value(value).context("invalid workflow hook response")
                    }
                    _ => Ok(Reply::default()),
                }
            }
            HookOperation::Action(_) => unreachable!("checked executable operation"),
        }
    })();

    let (reply, error) = match result {
        Ok(reply) => (reply, None),
        Err(error) => {
            let reply = if hook.event.is_synchronous() && options(hook).is_some_and(|o| o.required)
            {
                Reply {
                    decision: Some(Decision::Block),
                    say: Some(format!("Required hook `{}` failed: {error:#}", hook.id)),
                    ..Reply::default()
                }
            } else {
                Reply::default()
            };
            (reply, Some(format!("{error:#}")))
        }
    };
    let event_name = hook.event.as_str();
    let receipt = Receipt {
        hook: hook.id.clone(),
        event: event_name.to_owned(),
        ts,
        exit,
        duration: started.elapsed().as_millis() as u64,
        stderr_tail: crate::mailbox::strip_terminal_controls(
            &stderr[stderr.ceil_char_boundary(stderr.len().saturating_sub(4096))..],
        )
        .into_owned(),
        error,
    };
    if !test {
        if let Err(error) = append_receipt(&receipt) {
            tracing::warn!(hook = %hook.id, "write hook receipt: {error:#}");
        }
        for message in &reply.messages {
            let delivery = if message.next_wake {
                let from = source_session
                    .as_deref()
                    .context("next-wake hook mail requires a source session");
                from.and_then(|from| {
                    let recipient = crate::commands::handoff::resolve_recipient(&message.to)?;
                    crate::commands::handoff::deliver_notice(
                        &recipient,
                        from,
                        &message.text,
                        None,
                        crate::mailbox::NoticeDelivery::NextWake,
                    )?;
                    Ok(())
                })
            } else if !hook.event.is_synchronous() {
                crate::commands::federated::post_send(
                    &message.to,
                    None,
                    &message.text,
                    true,
                    Some("service:hooks"),
                    None,
                    crate::delivery::SendPriority::Regular,
                    false,
                )
                .map(|_| ())
            } else {
                continue;
            };
            if let Err(error) = delivery {
                tracing::warn!(hook = %hook.id, to = %message.to, "deliver hook message: {error:#}");
            }
        }
    }
    Run {
        receipt,
        reply,
        stdout,
        stderr,
    }
}

pub(crate) fn evaluate(
    configured: &[Hook],
    input: &tm_policy::PolicyInput<'_>,
    caller: Option<&tm_policy::PrivilegeCaller>,
) -> tm_policy::Verdict {
    let event = HookEvent::from(input.event);
    let Some(cwd) = input.cwd.map(Path::new) else {
        return tm_policy::Verdict::allow();
    };
    let hooks = decision_hooks(configured.iter(), event);
    if hooks.is_empty() {
        return tm_policy::Verdict::allow();
    }
    let session = caller.and_then(|caller| {
        crate::session::load_record_readonly(&caller.session)
            .ok()
            .as_ref()
            .map(super::events::HookSession::from)
    });
    let Ok(event) = HookEnvelope::new(
        event,
        now_ms(),
        session,
        HarnessPayload {
            tool: input.tool.map(str::to_owned),
            command: input.command.unwrap_or_default().to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
        },
    ) else {
        return tm_policy::Verdict::allow();
    };
    run_decision_hooks(&hooks, &event, cwd)
}

pub(crate) fn decision_hooks<'a>(
    configured: impl Iterator<Item = &'a Hook>,
    event: HookEvent,
) -> Vec<&'a Hook> {
    let mut machine = None;
    configured
        .filter(|hook| {
            hook.event == event
                && options(hook).is_some_and(|options| {
                    options.machines.is_empty()
                        || machine
                            .get_or_insert_with(|| crate::machine::Machine::load_existing().ok())
                            .as_ref()
                            .is_some_and(|machine| {
                                machine_matches(options, machine.id(), &machine.current_label())
                            })
                })
        })
        .collect()
}

pub(crate) fn run_decision_hooks(
    hooks: &[&Hook],
    event: &HookEnvelope,
    cwd: &Path,
) -> tm_policy::Verdict {
    collect_decisions(hooks, event, cwd).0
}

pub(crate) fn collect_decisions(
    hooks: &[&Hook],
    event: &HookEnvelope,
    cwd: &Path,
) -> (tm_policy::Verdict, Option<super::resume::ResumeDirective>) {
    let mut verdict = tm_policy::Verdict::allow();
    let mut resume = None;
    // parallel hooks share the provider adapter's deadline; configuration order breaks ties.
    std::thread::scope(|scope| {
        let runs: Vec<_> = hooks
            .iter()
            .copied()
            .map(|hook| {
                let event = event.clone();
                scope.spawn(move || execute(hook, event, cwd, None, false))
            })
            .collect();
        for (hook, run) in hooks.iter().copied().zip(runs) {
            let reply = match run.join() {
                Ok(run) => run.reply,
                Err(_) if options(hook).is_some_and(|o| o.required) => Reply {
                    decision: Some(Decision::Block),
                    say: Some(format!("Required hook `{}` panicked", hook.id)),
                    ..Reply::default()
                },
                Err(_) => continue,
            };
            if let Some(directive) = reply.resume {
                resume = Some(directive);
            }
            let action = match reply.decision {
                Some(Decision::Warn) => tm_policy::Action::Warn,
                Some(Decision::Block) => tm_policy::Action::Block,
                _ => continue,
            };
            verdict = verdict.clone().strongest(tm_policy::Verdict {
                action,
                reason: reply.say,
                message_to: None,
            });
        }
    });
    (verdict, resume)
}

fn receipt_dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("hooks"))
}

fn append_receipt(receipt: &Receipt) -> Result<()> {
    let dir = receipt_dir()?;
    std::fs::create_dir_all(&dir)?;
    let date = chrono::Utc::now().format("%Y-%m-%d");
    let mut row = serde_json::to_vec(receipt)?;
    row.push(b'\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join(format!("{date}.jsonl")))?
        .write_all(&row)?;
    Ok(())
}

pub(crate) fn log(hook: Option<&str>, mut out: impl Write) -> Result<()> {
    let dir = receipt_dir()?;
    let paths = match std::fs::read_dir(dir) {
        Ok(paths) => paths,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = paths
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    for path in paths
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
    {
        for line in BufReader::new(File::open(path)?).lines() {
            let line = line?;
            if hook.is_none()
                || serde_json::from_str::<Receipt>(&line)
                    .is_ok_and(|row| Some(row.hook.as_str()) == hook)
            {
                writeln!(out, "{line}")?;
            }
        }
    }
    Ok(())
}
