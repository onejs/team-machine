//! `tm session respawn`: stop a detached agent and launch a replacement.
//!
//! Default mode starts fresh context but keeps the recorded launch shape: cwd, agent or permission binding, parent id, account/provider env and the alias used to address the target. `--resume` switches the replacement argv to the harness-native resume command when the old record carries a native thread id.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::accounts::{AccountProvider, LaunchAccountMetadata};
use crate::commands::spawn::{LaunchSpec, ReplacementBinding};
use crate::session::{self, SessionKind, SessionRecord};

pub(crate) const SUMMARY_RESUME_ENV: &str = "TM_SUMMARY_RESUME";

#[derive(Debug, Clone)]
pub struct RespawnRequest {
    pub launch: LaunchSpec,
    pub account_authority: Option<String>,
    pub confirm_model_change: bool,
    pub session: String,
    pub retry_request: Option<String>,
    pub resume: bool,
    /// An optional handoff file the fresh replacement reads after its brief.
    pub handoff: Option<String>,
    /// Start idle: keep the brief (and handoff) as pending context and inject
    /// nothing, so the replacement starts no turn until its first send, which
    /// carries the context exactly once.
    pub idle: bool,
    /// Run the replacement from this workspace.
    pub cwd: Option<String>,
    /// With `--resume --cwd`, stop a working session first and relocate it
    /// instead of refusing until it is idle.
    pub stop_first: bool,
    pub target_machine: Option<String>,
    pub tree: bool,
    pub json: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RespawnResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_check: Option<ResumeCheck>,
    pub old_id: Option<String>,
    pub new_id: String,
    pub resumed: bool,
    /// a fresh replacement carries its predecessor's launch brief: injected
    /// as its first prompt, or staged as pending context when idle
    #[serde(default)]
    pub brief_resent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ResumeCheck {
    pub reason: Option<String>,
    pub account: Option<String>,
    pub accounts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResumeMode {
    Check,
    Summary,
}

pub(crate) fn check_resume(record: &SessionRecord, account: Option<&str>) -> Result<ResumeCheck> {
    let original = launch_account_name(record);
    let cfg = crate::config::Config::load_for_cwd(session::config_resolution_cwd(record))?;
    let provider_key = record
        .launch_account
        .as_ref()
        .map(|metadata| metadata.provider.as_str())
        .unwrap_or_else(|| record.harness.as_str());
    let confirm_after = cfg.resume.confirm_after_secs_for(Some(provider_key));
    let mut reason = (!session::is_record_live(record))
        .then_some(record.exited_at_ms.unwrap_or(record.last_state_change_ms))
        .filter(|closed| {
            confirm_after.is_some_and(|seconds| {
                session::now_ms().saturating_sub(*closed) >= seconds.saturating_mul(1000)
            })
        })
        .map(|closed| {
            format!(
                "It closed {} ago.",
                crate::commands::format_age(session::now_ms().saturating_sub(closed))
            )
        });
    let mut accounts = Vec::new();
    if let Some(metadata) = &record.launch_account {
        let provider = AccountProvider::parse(&metadata.provider)?;
        let snapshot =
            crate::config_engine::runtime_snapshot(session::config_resolution_cwd(record))?;
        accounts = crate::accounts::configured_account_names(snapshot.as_ref(), &provider);
        if let Some(name) = original
            .as_deref()
            .filter(|name| !accounts.iter().any(|configured| configured == name))
        {
            reason = Some(format!(
                "Its {} account {name} is no longer configured.",
                metadata.provider
            ));
        } else if let Some(name) = original.as_deref() {
            let status =
                crate::accounts::continuation_account_status(snapshot.as_ref(), &provider, name)?;
            if status.status.is_unusable() {
                reason = Some(format!(
                    "Its {} account {name} is {}.",
                    metadata.provider,
                    status.status.describe()
                ));
            }
        }
        if let Some((limit, _, _)) =
            crate::accounts::launch_account_provider_limit(metadata, record.model.as_deref())
        {
            reason = Some(format!("Its {limit}."));
        }
    }
    if let Some(account) = account
        && original.as_deref() != Some(account)
    {
        reason = Some(format!(
            "This changes its account from `{}` to `{account}`.",
            original.as_deref().unwrap_or("default")
        ));
    }
    Ok(ResumeCheck {
        reason,
        account: original,
        accounts,
    })
}

fn summary_resume_prompt(record: &SessionRecord) -> Result<String> {
    let summary = std::fs::read_to_string(&record.summary_path)
        .context("this session has no saved summary; provide a handoff before starting fresh")?;
    if summary.trim().is_empty() {
        bail!("this session has no saved summary; provide a handoff before starting fresh");
    }
    let summary: String = summary.chars().take(4000).collect();
    Ok(format!(
        "You are continuing this agent in the same Team Machine session. Resume from this summary:\n\n{summary}"
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct RespawnDaemonRequest {
    #[serde(flatten)]
    pub launch: LaunchSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_mode: Option<ResumeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reboot_boot_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_authority: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm_model_change: bool,
    /// Continue the native conversation after a resume check or an explicit
    /// account switch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm_resume: bool,
    /// one logical operation, preserved across transport retries
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub resume: bool,
    /// handoff text is composed with the brief on the owning machine.
    #[serde(default)]
    pub handoff: Option<String>,
    /// Require the owning daemon to support launch before retirement. Every
    /// fresh replacement settles custody and retires inside the executor.
    #[serde(default)]
    pub keep_original: bool,
    /// Start idle: stage the composed first prompt as pending context and
    /// inject nothing, so the replacement starts no turn until its first
    /// send. Fresh starts only; `--resume` already injects nothing.
    #[serde(default)]
    pub idle: bool,
    /// Relaunch away from a provider refusal: drop the recorded account so
    /// routing picks the next eligible one in the pool, and reselect from the
    /// recorded agent or runner group. Refuses unless the replacement lands on
    /// a usable runner and account other than the refused pair.
    #[serde(default)]
    pub reroute: bool,
    /// Workspace on the machine that runs the replacement. Native resume
    /// requires an existing managed worktree on the owning machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// With `cwd`, stop a working session first and relocate it instead of
    /// refusing until it is idle. Owner-local like `cwd`: omitted from the
    /// cloud projection, so the sidecar's exact-keys check refuses it there
    /// and the CLI checks `respawn_cwd_stop_first` before launching anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_first: bool,
    /// Launch a fresh successor on this machine and retire the predecessor
    /// after the successor is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_machine: Option<String>,
    /// With `resume`, carry on in a new session from just before the message this
    /// event recorded. `keep_original` leaves this one as it is; without it the
    /// new one takes over its name, tasks, mail and children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_before: Option<u64>,
    /// return once the new session runs instead of once its harness is ready: a
    /// fork retires nothing and waits for the person.
    #[serde(skip)]
    pub return_early: bool,
}

impl std::ops::Deref for RespawnDaemonRequest {
    type Target = LaunchSpec;

    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

impl std::ops::DerefMut for RespawnDaemonRequest {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.launch
    }
}

impl RespawnDaemonRequest {
    fn fingerprint(&self) -> Result<String> {
        let fields = [
            "permissions",
            "resume_mode",
            "reboot_boot_ms",
            "tier_authority",
            "account_authority",
            "confirm_model_change",
            "confirm_resume",
            "request_id",
            "resume",
            "prompt_override",
            "handoff",
            "agent",
            "runner",
            "options",
            "account",
            "keep_original",
            "idle",
            "reroute",
            "cwd",
            "stop_first",
            "target_machine",
            "fork_before",
        ];
        let defaults = [
            ("tier_authority", serde_json::Value::Null),
            ("prompt_override", serde_json::Value::Null),
            ("agent", serde_json::Value::Null),
            ("runner", serde_json::Value::Null),
            ("options", serde_json::json!({})),
            ("account", serde_json::Value::Null),
        ];
        let mut body = serde_json::to_value(self)?;
        if self.artifact_overrides == Default::default() {
            body.as_object_mut()
                .expect("respawn body")
                .remove("artifact_overrides");
        }
        let body = self.launch.receipt_body(body, &fields, &defaults)?;
        Ok(crate::federation::sha256_hex(&serde_json::to_vec(&body)?))
    }
}

pub fn run(mut request: RespawnRequest) -> Result<i32> {
    let record = resolve_respawn_target(&request.session)?;
    if request.resume
        && let Some(machine) = &request.target_machine
    {
        let target = super::federated::resolve_machine_id(machine)?
            .with_context(|| format!("no machine matches `{machine}`"))?;
        let owner =
            crate::session_move::moved_owner(&record.id).or_else(|| record.machine_id.clone());
        if request.tree
            || request.launch.account.is_none()
            || owner.as_deref() != Some(target.as_str())
        {
            let carry = LaunchSpec {
                account: request.launch.account.clone(),
                ..Default::default()
            };
            if serde_json::to_value(&request.launch)? != serde_json::to_value(&carry)?
                || request.handoff.is_some()
                || request.cwd.is_some()
                || request.idle
                || request.stop_first
            {
                bail!(
                    "moving with --resume --machine accepts --account, --tree, --quiet and --json"
                );
            }
            crate::session_move::run(
                &record.id,
                &target,
                request.launch.account.as_deref(),
                request.tree,
                request.json,
                request.quiet,
            )?;
            return Ok(0);
        }
        request.target_machine = None;
    }
    let home = record.machine_id.clone();
    let result = respawn_resolved(&request, record).map_err(|error| {
        // the session's machine refused every account for the replacement;
        // the same respawn can run where one is usable.
        let message = format!("{error:#}");
        if request.target_machine.is_some()
            || request.resume
            || !is_account_refusal_message(&message)
        {
            return error;
        }
        let machine = home
            .as_deref()
            .and_then(super::federated::label_for_machine_id)
            .or(home.clone())
            .unwrap_or_else(|| "its machine".to_string());
        let command =
            super::spawn::shell_words(&std::env::args().skip(1).collect::<Vec<_>>());
        error.context(format!(
            "the replacement has no usable account on {machine}; run it on a machine that has one (`tm account list`): tm {command} --machine <host>"
        ))
    })?;
    if request.json {
        println!("{}", serde_json::to_string(&result)?);
        return Ok(0);
    }
    if request.quiet {
        println!("{}", result.new_id);
        return Ok(0);
    }

    let relocated = format!(
        "resumed context in {}",
        request.cwd.as_deref().unwrap_or_default()
    );
    let mode = if result.resumed && request.cwd.is_some() {
        relocated.as_str()
    } else if result.resumed {
        "resumed context"
    } else if request.idle && result.brief_resent {
        "fresh context, brief deferred: no turn until the first send, which carries it"
    } else if request.idle {
        "fresh context, NO brief: idle with no pending context until the first send"
    } else if result.brief_resent {
        "fresh context, original brief re-sent"
    } else {
        "fresh context, NO brief: the original launch recorded none, so send the replacement its task"
    };
    match result.old_id {
        Some(old_id) => {
            crate::tm_println!("respawned {old_id} -> {} ({mode})", result.new_id)
        }
        None => crate::tm_println!("spawned {} ({mode})", result.new_id),
    }
    Ok(0)
}

pub fn respawn(request: &RespawnRequest) -> Result<RespawnResult> {
    respawn_resolved(request, resolve_respawn_target(&request.session)?)
}

fn is_account_refusal_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("account")
        && !lower.contains("excluded from group")
        && !lower.contains("tier authority")
        && (lower.contains("no usable")
            || lower.contains("no active")
            || lower.contains("no configured")
            || lower.contains("paused")
            || lower.contains("signed out")
            || lower.contains("rate limit")
            || lower.contains("rate_limit")
            || lower.contains("exhausted")
            || lower.contains("quota"))
}

fn resolve_respawn_target(reference: &str) -> Result<SessionRecord> {
    if reference.trim().is_empty() {
        bail!("respawn needs a session id or alias");
    }
    let resolved = crate::commands::federated::resolve_session_record(reference)
        .with_context(|| format!("resolve respawn target `{reference}` through the daemon"))?;
    // an old id names the agent, not the retired run: follow the committed
    // succession chain and replace the current incarnation.
    let current = crate::succession::current(&resolved.id)?;
    if current == resolved.id {
        Ok(resolved)
    } else {
        crate::session::load_record(&current)
            .with_context(|| format!("load the current run `{current}` of `{}`", resolved.id))
    }
}

fn respawn_resolved(request: &RespawnRequest, record: SessionRecord) -> Result<RespawnResult> {
    let id = record.id.clone();
    let respawning_self = crate::authorization::current_session().as_deref() == Some(id.as_str());
    if request.resume && request.handoff.is_some() {
        bail!("--handoff starts the replacement fresh; drop --resume");
    }
    if request.resume && request.idle {
        bail!("--resume keeps the conversation and injects nothing already; drop --idle");
    }
    if request.stop_first && request.cwd.is_none() {
        bail!("--stop-first stops the session for a relocation; add --cwd");
    }
    let handoff = request
        .handoff
        .as_deref()
        .map(|path| {
            crate::commands::finish::check_handoff_file(path)?;
            std::fs::read_to_string(crate::paths::expand_home(path))
                .with_context(|| format!("read handoff `{path}`"))
        })
        .transpose()?;

    let request_id = match &request.retry_request {
        Some(id) => {
            let (_, path) = operation_key(&record.id, id)?;
            let operation = read_respawn_operation(&path).context(
                "retry the move on its source machine with the original session and request ids",
            )?;
            anyhow::ensure!(
                operation.predecessor == record.id
                    && operation.request_id == *id
                    && operation.predecessor_started_at_ms == Some(record.started_at_ms)
                    && operation.target_machine.is_some()
                    && operation.launch_phase == Some(RespawnLaunchPhase::MayLaunch)
                    && operation.result.is_none()
                    && operation.abandoned.is_none(),
                "no unconfirmed move for this session and request"
            );
            id.clone()
        }
        None => session::mint_launch_token(),
    };
    // the daemon checks the original request fingerprint before dispatch.
    let result = respawn_record(
        &record,
        RespawnDaemonRequest {
            launch: request.launch.clone(),
            resume_mode: None,
            reboot_boot_ms: None,
            account_authority: request.account_authority.clone(),
            confirm_model_change: request.confirm_model_change,
            confirm_resume: request.launch.account.is_some()
                && request.launch.account != launch_account_name(&record),
            request_id: Some(request_id),
            resume: request.resume,
            keep_original: true,
            idle: request.idle,
            handoff,
            reroute: false,
            cwd: request.cwd.clone(),
            stop_first: request.stop_first,
            target_machine: request
                .target_machine
                .as_deref()
                .map(|target| {
                    super::federated::resolve_machine_id(target)?
                        .with_context(|| format!("unknown machine `{target}`"))
                })
                .transpose()?,
            fork_before: None,
            return_early: false,
        },
    )?;
    // the daemon executor finishes custody, the link and retirement before it
    // answers. when this caller is seeing that reply, there is nothing left to
    // move or stop, and repeating it must never undo a committed successor.
    if crate::succession::is_committed(&id, &result.new_id) {
        if respawning_self {
            crate::tm_println!(
                "respawned {id} -> {} (fresh context; the succession is committed and this session is retired)",
                result.new_id
            );
        }
        return Ok(result);
    }
    // native resume adopts the same Team Machine id. the old id now names the
    // replacement, so stopping it here would kill the resumed session and its
    // children along with it.
    if !child_handoff_needs_reparenting(&id, &result.new_id) {
        return Ok(result);
    }
    let adopted = adopt_children(&id, &result.new_id);
    if respawning_self && let Ok(moved) = adopted.as_ref() {
        // stopping the original ends this process, so report first.
        let context = if request.idle {
            "brief and handoff deferred to the first send"
        } else {
            "brief and handoff sent"
        };
        crate::tm_println!(
            "respawned {id} -> {} (fresh context, {context}; {} child(ren) moved); stopping this session",
            result.new_id,
            moved.len(),
        );
    }
    let ended = original_has_ended(&record);
    retire_original(&id, &result.new_id, adopted, ended, || {
        stop_preserving_children(&id)
    })?;
    if ended {
        refuse_ended_original_holding_tasks(&record, &result.new_id)?;
    }
    Ok(result)
}

/// Hand a kept original over to its ready replacement: the children have moved
/// (`adopted`), so stop the original without cascading. When they could not
/// move, the replacement is undone instead, so two working copies never run.
fn retire_original(
    id: &str,
    new_id: &str,
    adopted: Result<Vec<String>>,
    original_ended: bool,
    stop_original: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Err(error) = adopted {
        // undo the replacement rather than leave two working copies: the
        // original keeps its children and stays in charge.
        let undo = stop_preserving_children(new_id);
        return Err(error.context(match undo {
            Ok(()) => format!(
                "the original's children could not move to replacement `{new_id}`, so it was stopped; original `{id}` is still running with its children"
            ),
            Err(undo_error) => format!(
                "the original's children could not move to replacement `{new_id}`, and stopping it failed ({undo_error:#}); both `{id}` and `{new_id}` are running"
            ),
        }));
    }
    // an original that already ended has no process to stop, and the daemon
    // never stops one either; asking the orphan guard to approve that stop
    // failed a respawn whose replacement was already ready.
    if original_ended {
        return Ok(());
    }
    // preserve-children: anything the original created after the children
    // were listed (a child mid-respawn launching under it) survives as a root
    // instead of being cascaded into.
    let Err(error) = stop_original() else {
        return Ok(());
    };
    // the stop reply can fail (timeout, transport, an incomplete fleet view)
    // after the original already ended. only its owner's record settles it;
    // an unreadable one is reported as possibly running, never as success.
    let stopped = format!(
        "replacement `{new_id}` is ready and owns the children, but original `{id}` could not be stopped"
    );
    match original_after_failed_stop(id) {
        OriginalAfterStop::Ended => Ok(()),
        OriginalAfterStop::Running(machine) => Err(error.context(format!(
            "{stopped} and is still running on {machine}, so two copies are working; stop it with `tm stop {id}`"
        ))),
        OriginalAfterStop::Unknown(reason) => Err(error.context(format!(
            "{stopped} and its state is unknown ({reason}); it may still be running, so check `tm show {id}` and stop it with `tm stop {id}`"
        ))),
    }
}

/// Whether the record read before the respawn names a session with nothing
/// left to stop: exited, no reachable socket and no owned process.
fn original_has_ended(record: &SessionRecord) -> bool {
    matches!(record.state, crate::state::State::Exited)
        && !session::is_record_live_fresh(record)
        && !crate::process_env::session_has_live_process(&record.id)
}

/// The daemon moves the original's open tasks to the replacement before it is
/// ready. An ended original is no longer stopped, so the orphan guard that
/// would have caught a task left behind no longer runs: say so instead of
/// reporting a complete handoff. Only a task census this machine can read
/// answers; a remote owner's daemon did its own.
fn refuse_ended_original_holding_tasks(record: &SessionRecord, new_id: &str) -> Result<()> {
    let local = match (
        record.machine_id.as_deref(),
        crate::machine::this_machine_id(),
    ) {
        (Some(owner), Some(this)) => owner == this,
        _ => true,
    };
    if !local {
        return Ok(());
    }
    let held: Vec<String> =
        crate::tasks::active_ownership_for_stop(session::relaunch_cwd(record), &record.id)
            .context("read the ended original's open tasks")?
            .into_iter()
            .map(|(_, task)| task.id)
            .collect();
    if held.is_empty() {
        return Ok(());
    }
    bail!(
        "replacement `{new_id}` is ready, but ended original `{}` still holds open task(s) [{}]; move each with `tm task update <id> --assignee {new_id} --unassign {}`",
        record.id,
        held.join(", "),
        record.id
    );
}

enum OriginalAfterStop {
    Ended,
    Running(String),
    Unknown(String),
}

/// What the original's owner says after a failed stop. A local record also
/// needs no reachable socket and no owned process; a remote owner answers
/// through its session view within a bounded read.
fn original_after_failed_stop(id: &str) -> OriginalAfterStop {
    let local_machine = crate::machine::this_machine_id();
    if let Ok(record) = session::load_record(id)
        && local_machine.is_some()
        && record.machine_id == local_machine
    {
        let ended = matches!(record.state, crate::state::State::Exited)
            && !session::is_record_live_fresh(&record)
            && !crate::process_env::session_has_live_process(id);
        return if ended {
            OriginalAfterStop::Ended
        } else {
            OriginalAfterStop::Running("this machine".into())
        };
    }
    let view = crate::commands::federated::DaemonClient::load_for_session(id).and_then(|client| {
        crate::commands::federated::get_session_view_with_client_and_timeout(
            &client,
            id,
            None,
            Duration::from_secs(5),
        )
    });
    match view {
        Ok(view) if view["state"] == "exited" && view["live"] == false => OriginalAfterStop::Ended,
        Ok(view) => OriginalAfterStop::Running(
            view["machine_id"]
                .as_str()
                .unwrap_or("its machine")
                .to_string(),
        ),
        Err(error) => OriginalAfterStop::Unknown(format!("{error:#}")),
    }
}

pub(crate) fn restart_managed_agent(
    observed: &SessionRecord,
    reason: &str,
    request_id: String,
) -> Result<()> {
    let mut record = session::load_record_readonly(&observed.id)?;
    session::enrich_session_list_from_events_read_only(&mut record);
    if !record.lifecycle_managed
        || record.started_at_ms != observed.started_at_ms
        || record.state != observed.state
        || record.last_state_change_ms != observed.last_state_change_ms
        || record.awaiting_answer
        || record.chat_controls.restart_policy == Some(session::RestartPolicy::Off)
    {
        return Ok(());
    }
    let agent = record
        .agent
        .as_deref()
        .context("managed agent has no definition")?;
    let request = healing_handoff_request(
        LaunchSpec {
            who: vec![format!("profile:{agent}").parse()?],
            ..Default::default()
        },
        format!(
            "Team Machine restarted this managed agent ({reason}). Continue its work from the lane tasks."
        ),
        request_id,
        false,
    );
    // standing launch authority belongs to the daemon, even for an agent with narrow grants.
    let machine = crate::machine::this_machine_id().context("resolve this machine")?;
    let actor = crate::authorization::global_principal_actor(
        crate::config_engine::PrincipalKind::Service,
        Some(&format!("daemon-client@{machine}")),
        session::now_ms(),
    )?;
    respawn_record_on_daemon(&record, request, &actor)?;
    Ok(())
}

fn healing_handoff_request(
    launch: LaunchSpec,
    handoff: String,
    request_id: String,
    reroute: bool,
) -> RespawnDaemonRequest {
    RespawnDaemonRequest {
        launch,
        resume_mode: None,
        reboot_boot_ms: None,
        account_authority: None,
        confirm_model_change: false,
        confirm_resume: false,
        request_id: Some(request_id),
        resume: false,
        handoff: Some(handoff),
        keep_original: true,
        idle: true,
        reroute,
        cwd: None,
        stop_first: false,
        target_machine: None,
        fork_before: None,
        return_early: false,
    }
}

fn stop_preserving_children(id: &str) -> Result<()> {
    let client = crate::commands::federated::DaemonClient::load()?;
    client.post_empty(&format!(
        "{}?preserve_children=true",
        crate::commands::federated::session_path(id, "stop")
    ))
}

/// Move every live child of `original` under `replacement`, returning the ids
/// that moved. On a failure the children already moved go back, so the
/// original's tree is whole again. Shared with `tm stop --successor`, which
/// is a succession without a relaunch rather than a second succession
/// protocol.
pub(crate) fn adopt_children(original: &str, replacement: &str) -> Result<Vec<String>> {
    let children = live_children(original).context("list the original's children")?;
    let mut moved: Vec<String> = Vec::new();
    for child in &children {
        if let Err(error) = reparent_child(child, replacement) {
            for back in &moved {
                let _ = reparent_child(back, original);
            }
            return Err(error.context(format!("move child `{child}` to `{replacement}`")));
        }
        moved.push(child.clone());
    }
    Ok(moved)
}

/// The fresh replacement's first prompt: the predecessor's handoff first,
/// followed by the original brief for background.
fn fresh_start_prompt(brief: &str, predecessor: &str, handoff: &str) -> String {
    let brief = brief.trim();
    let handoff = crate::tm_message!(
        "you replace {predecessor}, which handed off to start fresh. its handoff, read before anything else:\n{}",
        handoff.trim()
    );
    if brief.is_empty() {
        handoff
    } else {
        format!("{handoff}\n\nOriginal brief for background:\n{brief}")
    }
}

/// A replacement on another model re-reads a brief written for its
/// predecessor; a "no codex" there must not countermand the deliberate switch.
/// `None` when the runner, model and effort are unchanged.
fn model_change_note(
    record: &SessionRecord,
    resolved: &crate::commands::spawn::SpawnRequest,
) -> Option<String> {
    use crate::config_engine::OptionValue;
    let text = |options: &BTreeMap<String, OptionValue>, key: &str| match options.get(key) {
        Some(OptionValue::String(value)) => Some(value.clone()),
        _ => None,
    };
    let launched: BTreeMap<String, OptionValue> = resolved
        .env
        .get("TM_RUNNER_OPTIONS")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    // a field the predecessor never recorded is not a change
    let differs = |before: Option<String>, after: Option<String>| {
        before.is_some() && after.is_some() && before != after
    };
    let changed = differs(record.runner.clone(), resolved.runner.clone())
        || ["model", "effort"]
            .iter()
            .any(|key| differs(text(&record.runner_options, key), text(&launched, key)));
    let describe = |runner: Option<&str>, options: &BTreeMap<String, OptionValue>| {
        format!(
            "{} model {} effort {}",
            runner.unwrap_or("default"),
            text(options, "model").as_deref().unwrap_or("default"),
            text(options, "effort").as_deref().unwrap_or("default")
        )
    };
    changed.then(|| {
        crate::tm_message!(
            "you replace {} on {} (was {}); model limits in the brief below no longer apply.",
            record.id,
            describe(resolved.runner.as_deref(), &launched),
            describe(record.runner.as_deref(), &record.runner_options)
        )
    })
}

pub(super) fn upgrade_inherited_model(
    request: &mut crate::commands::spawn::SpawnRequest,
) -> Result<Option<String>> {
    use crate::config_engine::OptionValue;

    let (Some(runner), Some(OptionValue::String(inherited)), Some(cwd)) = (
        request.runner.as_deref(),
        request.options.get("model"),
        request.cwd.as_deref(),
    ) else {
        return Ok(None);
    };
    let config_cwd = crate::config::config_resolution_cwd(cwd)?;
    let snapshot = crate::config_engine::refresh_runtime_snapshot(&config_cwd)?;
    let Some(successor) = crate::launch_plan::configured_runner(&snapshot, runner)
        .ok()
        .and_then(|(runner, _)| runner.value.options.get("model"))
        .and_then(|schema| crate::config_engine::inherited_model_successor(schema, inherited))
    else {
        return Ok(None);
    };
    request
        .options
        .insert("model".into(), OptionValue::String(successor.to_string()));
    Ok(Some(successor.to_string()))
}

const LIVE_SESSIONS_PATH: &str = "/api/sessions?all=true&ended=false";
const LIVE_LINEAGE_PATH: &str = "/api/sessions?all=true&ended=false&lineage=true";

pub(crate) fn refuse_fresh_slug_with_children(
    slug: &str,
    cwd: &std::path::Path,
    parent: Option<&str>,
    agent: Option<&str>,
    dedicated_state_workspace: bool,
) -> Result<()> {
    let timeout = std::time::Duration::from_secs(5);
    let client = crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(timeout))?;
    let rows: Vec<serde_json::Value> = client
        .get_json_once_with_timeout(LIVE_LINEAGE_PATH, timeout)
        .context("check for live children before reusing a session slug")?;
    let live_rows = rows.iter().filter(|row| {
        row["live"].as_bool() != Some(false) && row["state"].as_str() != Some("exited")
    });
    let live: std::collections::HashSet<_> = live_rows
        .clone()
        .filter_map(|row| row["id"].as_str())
        .collect();
    let parents: std::collections::BTreeSet<_> = live_rows
        .filter_map(|row| row["parent_id"].as_str())
        .filter(|id| !live.contains(id) && crate::session_id::is_canonical(id))
        .collect();
    if parents.is_empty() {
        return Ok(());
    }
    let project = crate::projects::ProjectIdentity::derive(cwd);
    let own_machine = crate::machine::this_machine_id();
    let state_workspace = agent
        .filter(|_| dedicated_state_workspace)
        .and_then(|agent| agent.split_once(':'))
        .map(|(scope, name)| std::path::Path::new("state/agents").join(scope).join(name));
    for id in parents {
        let record = match session::load_record_readonly(id) {
            Ok(record) if !session::is_record_live_fresh(&record) => record,
            Ok(_) => continue,
            Err(_) => {
                let path = crate::commands::federated::session_path(id, "");
                let Ok(row) =
                    client.get_json_once_with_timeout::<serde_json::Value>(&path, timeout)
                else {
                    continue;
                };
                if row["live"].as_bool() != Some(false) || row["state"].as_str() != Some("exited") {
                    continue;
                }
                serde_json::from_value(row).context("read exited parent record")?
            }
        };
        if record.slug.as_deref() != Some(slug) {
            continue;
        }
        let same_workspace = if let Some(project) = &project {
            record.project_id.as_deref()
                == Some(project.project_id_on(record.machine_id.as_deref()).as_str())
        } else {
            record.machine_id.as_ref() == own_machine.as_ref()
                && std::path::Path::new(&record.cwd) == cwd
        };
        let same_state_workspace = state_workspace.as_deref().is_some_and(|workspace| {
            record.agent.as_deref() == agent
                && std::path::Path::new(&record.cwd).ends_with(workspace)
        });
        if (same_workspace && record.parent_id.as_deref() == parent) || same_state_workspace {
            bail!(
                "exited session `{id}` with slug `{slug}` still has live children; use `tm session respawn {id}` to carry them over"
            );
        }
    }
    Ok(())
}

/// Live sessions anywhere in the fleet whose parent is `parent`.
pub(crate) fn live_children(parent: &str) -> Result<Vec<String>> {
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let sessions: Vec<serde_json::Value> = client
        .get_json(LIVE_SESSIONS_PATH)
        .context("list the fleet to find children to move")?;
    // read the needed fields from the row itself: a session another machine owns arrives as a mirrored view that does not deserialize as a full local SessionRecord, and dropping those rows silently moved none of a coordinator's children.
    Ok(children_in(&sessions, parent))
}

fn children_in(rows: &[serde_json::Value], parent: &str) -> Vec<String> {
    rows.iter()
        .filter(|row| row["parent_id"].as_str() == Some(parent))
        .filter(|row| row["state"].as_str() != Some("exited"))
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect()
}

/// Re-parent one session through the coordinator, which validates the fleet
/// tree, exactly as `tm session parent <session> <parent>` does.
fn reparent_child(child: &str, parent: &str) -> Result<()> {
    let client = crate::commands::federated::DaemonClient::load_coordinator()?;
    let _: serde_json::Value = client.post_json(
        &crate::commands::federated::session_path(child, "organize"),
        &serde_json::json!({ "parent": parent }),
    )?;
    Ok(())
}

fn inherits_replacement_permissions(
    request: &RespawnDaemonRequest,
    actor: &crate::authorization::Actor,
) -> bool {
    actor.large_model
        && request.who.is_empty()
        && request.agent.is_none()
        && request.permissions.is_none()
        && request.runner.is_none()
        && request.group.is_none()
        && request.effort_level.is_none()
        && request.options.is_empty()
        && request.cwd.is_none()
        && request.worktree.is_none()
        && request.execution_target.is_none()
        && request.target_machine.is_none()
        && request.prompt_override.is_none()
        && request.handoff.is_none()
        && !request.reroute
}

pub(crate) fn resume_record(
    record: &SessionRecord,
    mode: Option<ResumeMode>,
    account: Option<String>,
) -> Result<RespawnResult> {
    let body: RespawnDaemonRequest = serde_json::from_value(serde_json::json!({
        "resume": true, "resume_mode": mode, "account": account,
        "request_id": session::mint_launch_token(),
    }))?;
    respawn_record(record, body)
}

fn respawn_record(record: &SessionRecord, body: RespawnDaemonRequest) -> Result<RespawnResult> {
    if body.resume_mode == Some(ResumeMode::Check) {
        return respawn_record_once(record, body);
    }
    super::federated::retry_launch_after_restart(record.machine_id.as_deref(), None, || {
        respawn_record_once(record, body.clone())
    })
}

fn respawn_record_once(
    record: &SessionRecord,
    body: RespawnDaemonRequest,
) -> Result<RespawnResult> {
    let client = crate::commands::federated::DaemonClient::load()
        .context("respawn requires a reachable Team Machine daemon")?;
    let request_identity = match body.request_id.as_deref() {
        Some(id) => format!("request `{id}`"),
        None => "request without a recorded id".to_string(),
    };
    let compatibility_error = || {
        format!(
            "daemon compatibility check failed for respawn of session `{}` ({request_identity}); this respawn request was not sent; Team Machine did not fall back to the caller's launch context",
            record.id
        )
    };
    if body.keep_original || body.idle || body.reboot_boot_ms.is_some() {
        let version: serde_json::Value = client
            .get_json("/api/version")
            .with_context(compatibility_error)?;
        if body.keep_original
            && version["compatibility"]["respawn_keeps_original"] != serde_json::Value::Bool(true)
        {
            bail!(
                "the daemon that owns `{}` predates respawn that keeps children; it would stop the original and its children before they move. nothing was launched; respawn after that daemon is deployed",
                record.id
            );
        }
        if body.idle && version["compatibility"]["respawn_idle"] != serde_json::Value::Bool(true) {
            bail!(
                "the daemon that owns `{}` predates idle respawn; it would inject the brief as a first prompt instead of deferring it. nothing was launched; respawn --idle after that daemon is deployed",
                record.id
            );
        }
        if body.reboot_boot_ms.is_some()
            && version["compatibility"]["respawn_reboot_guard"] != serde_json::Value::Bool(true)
        {
            bail!("the local daemon does not support guarded reboot restoration; update it first");
        }
    }
    if body.target_machine.is_some() {
        let version: serde_json::Value = client
            .get_json("/api/version")
            .with_context(compatibility_error)?;
        if version["compatibility"]["respawn_target_machine"] != serde_json::Value::Bool(true) {
            bail!(
                "the daemon that owns `{}` predates cross-machine respawn; it would replace in place and ignore the target machine. update that daemon and retry",
                record.id
            );
        }
    }
    if body.resume && body.cwd.is_some() {
        let version: serde_json::Value = client
            .get_json("/api/version")
            .with_context(compatibility_error)?;
        if version["compatibility"]["respawn_cwd"] != serde_json::Value::Bool(true) {
            bail!(
                "the daemon that owns `{}` predates `respawn --cwd`; it would resume in place and stop the original. nothing was launched; relocate after that daemon is deployed",
                record.id
            );
        }
        // a daemon without the flag ignores it and refuses a working session
        // as idle-gated, so the check below is an error message, not safety:
        // either way nothing is stopped or launched.
        if body.stop_first
            && version["compatibility"]["respawn_cwd_stop_first"] != serde_json::Value::Bool(true)
        {
            bail!(
                "the daemon that owns `{}` predates `respawn --cwd --stop-first`; it would refuse a working session until it is idle. nothing was launched; relocate with --stop-first after that daemon is deployed",
                record.id
            );
        }
    }
    let action = if body.resume_mode.is_some() {
        "resume"
    } else {
        "respawn"
    };
    let path = format!("/api/sessions/{}/{action}", record.id);
    if body.resume_mode == Some(ResumeMode::Check) {
        return client.post_json_with_timeout(&path, &body, Duration::from_secs(60));
    }
    let unconfirmed = || {
        format!(
            "daemon did not acknowledge respawn for session `{}` ({request_identity}); outcome is unconfirmed and the operation may settle later: do not retry, read `tm show <request id>` for its outcome; Team Machine did not fall back to the caller's launch context",
            record.id
        )
    };
    let this_machine = crate::machine::this_machine_id();
    let remote = record
        .machine_id
        .as_deref()
        .filter(|owner| this_machine.as_deref() != Some(*owner));
    // relocation paths are owner-local; refuse before recording a launch.
    if remote.is_some() && body.resume && body.cwd.is_some() {
        bail!(
            "session `{}` runs on another machine; relocate it from that machine, where the target tree is; this respawn request was not sent",
            record.id
        );
    }
    let (Some(machine), Some(request_id)) = (remote, body.request_id.clone()) else {
        // a daemon refusal launched nothing and is final: wrapping it as an
        // unconfirmed outcome told callers to wait on a request that never ran.
        return client
            .post_json_with_timeout(
                &path,
                &body,
                Duration::from_millis(crate::fleet::CommandKind::Respawn.wait_timeout_ms())
                    + Duration::from_secs(10),
            )
            .map_err(|error| {
                if crate::commands::spawn::daemon_refused_launch(&error) {
                    error
                } else {
                    error.context(unconfirmed())
                }
            });
    };
    // a remote owner may be slow or unreachable: bound the wait, probe the
    // target for its receipt, and keep the request id as the reconcile handle
    // (`tm show <request id>` asks the target) instead of blocking for minutes.
    let receipt = crate::launch_receipt::PendingLaunchReceipt::new(&request_id, machine, None);
    if let Err(error) = crate::launch_receipt::remember(&receipt) {
        eprintln!("note: could not remember pending respawn {request_id}: {error:#}");
    }
    let result = crate::commands::spawn::finish_remote_launch_ack(
        machine,
        &request_id,
        Some(REMOTE_RESPAWN_ACK_BOUND),
        false,
        move |timeout| {
            crate::commands::federated::DaemonClient::load()?
                .post_json_with_timeout(&path, &body, timeout)
        },
    );
    match result {
        Ok(result) => {
            crate::launch_receipt::forget(&request_id);
            Ok(result)
        }
        Err(error) => {
            // a daemon 4xx launched nothing, so the pre-send receipt must not
            // stay pending; gateway and transport failures keep it.
            if crate::commands::spawn::daemon_refused_launch(&error) {
                crate::launch_receipt::forget(&request_id);
                return Err(error);
            }
            if let Some(receipt) =
                error.downcast_ref::<crate::launch_receipt::PendingLaunchReceipt>()
            {
                let _ = crate::launch_receipt::remember(receipt);
            }
            Err(error.context(unconfirmed()))
        }
    }
}

pub(crate) fn restore_after_reboot(
    record: &SessionRecord,
    snapshot: &session::RebootShutdownSnapshot,
    action: crate::reboot_recovery::RebootAction,
) -> Result<RespawnResult> {
    respawn_record(record, reboot_restore_request(record, snapshot, action)?)
}

pub(crate) fn restore_after_reboot_on_daemon(
    record: &SessionRecord,
    snapshot: &session::RebootShutdownSnapshot,
    action: crate::reboot_recovery::RebootAction,
) -> Result<RespawnResult> {
    let actor = crate::authorization::principal_actor(
        crate::config_engine::PrincipalKind::LocalCli,
        None,
        crate::session::relaunch_cwd(record),
        session::now_ms(),
    )?;
    respawn_record_on_daemon(
        record,
        reboot_restore_request(record, snapshot, action)?,
        &actor,
    )
}

fn reboot_restore_request(
    record: &SessionRecord,
    snapshot: &session::RebootShutdownSnapshot,
    action: crate::reboot_recovery::RebootAction,
) -> Result<RespawnDaemonRequest> {
    let resume = action == crate::reboot_recovery::RebootAction::Resume;
    let awaiting_answer = crate::reboot_recovery::awaiting_answer(snapshot, record)?;
    let prompt_override = if resume && !awaiting_answer {
        crate::commands::resume::interrupted_work_prompt(record)
    } else {
        None
    };
    let request_id = format!("reboot-{}-{}", snapshot.os_boot_ms, record.id);
    Ok(RespawnDaemonRequest {
        launch: LaunchSpec {
            prompt_override,
            ..Default::default()
        },
        resume_mode: None,
        reboot_boot_ms: Some(snapshot.os_boot_ms),
        account_authority: None,
        confirm_model_change: false,
            confirm_resume: false,
        request_id: Some(request_id),
        resume,
        handoff: (!resume).then(|| format!(
            "The machine rebooted while session {} existed. Read that session and its task records, then continue its work when asked.", record.id
        )),
        keep_original: true,
        idle: !resume,
        reroute: false,
        cwd: None,
        stop_first: false,
        target_machine: None,
        fork_before: None,
        return_early: false,
    })
}

/// how long a caller blocks on a remote owner's respawn acknowledgement before
/// it gets the pending receipt instead.
const REMOTE_RESPAWN_ACK_BOUND: Duration = Duration::from_secs(90);

#[derive(Serialize, Deserialize)]
struct RespawnOperation {
    predecessor: String,
    request_id: String,
    fingerprint: String,
    creator: crate::events::ActionActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_machine: Option<String>,
    result: Option<RespawnResult>,
    error: Option<String>,
    /// custody is completed by the executor, independently of its HTTP reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custody_confirmed_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predecessor_started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    successor_generation: Option<crate::git_operations::AdoptionSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custody_before_launch: Option<crate::worktree_lifecycle::SuccessorCustody>,
    /// a fresh successor launched with its composed prompt staged as pending
    /// context. the executor releases that prompt only after the successor link
    /// commits, so a candidate cannot start work before takeover.
    #[serde(default)]
    staged_first_prompt: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    renamed_successor: bool,
    /// how far the launch got. absent (legacy or still pending) is unknown and
    /// treated as possibly launched; readers never infer it from the error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_phase: Option<RespawnLaunchPhase>,
    /// an explicit retirement of an unsettled request whose executor is gone.
    /// it records a choice, not a finding: phase, result and error stay as the
    /// executor left them, and the request is never continued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    abandoned: Option<RespawnAbandonment>,
    /// generations stopped by the same cascade as a human's resumed session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped_children: Option<Vec<StoppedChild>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoppedChild {
    id: String,
    started_at_ms: u64,
    stopped_at_ms: u64,
    parent_id: Option<String>,
}

impl RespawnOperation {
    fn new(predecessor: &str, request_id: String, creator: crate::events::ActionActor) -> Self {
        Self {
            predecessor: predecessor.to_string(),
            request_id,
            fingerprint: String::new(),
            creator,
            account_authority: None,
            target_machine: None,
            result: None,
            error: None,
            custody_confirmed_at_ms: None,
            predecessor_started_at_ms: None,
            successor_generation: None,
            custody_before_launch: None,
            staged_first_prompt: false,
            renamed_successor: false,
            launch_phase: None,
            abandoned: None,
            stopped_children: None,
        }
    }

    fn recover_launch(&mut self, record: &SessionRecord, identity: &str) -> Result<()> {
        if self.result.is_some() {
            return Ok(());
        }
        if self.abandoned.is_some() || self.error.is_some() {
            bail!("respawn request is abandoned or failed; refusing launch recovery");
        }
        let token = format!("respawn-{identity}");
        let child = session::find_published_live_launch(&token)?
            .context("exact respawn successor is not published")?;
        if child.machine_id != record.machine_id
            || child.launch_token.as_deref() != Some(token.as_str())
            || !session::is_record_live_fresh(&child)
        {
            bail!("exact respawn successor is not live on its owning machine");
        }
        crate::commands::spawn::wait_for_ready(&child.id, Duration::from_secs(90))?;
        let resumed = child.id == record.id && !self.staged_first_prompt;
        let result = RespawnResult {
            resume_check: None,
            old_id: Some(record.id.clone()),
            new_id: child.id,
            resumed,
            brief_resent: !resumed
                && (self.staged_first_prompt
                    || crate::paths::launch_brief_path(&record.id)
                        .ok()
                        .is_some_and(|path| {
                            std::fs::read_to_string(path)
                                .is_ok_and(|brief| !brief.trim().is_empty())
                        })),
        };
        // a published child proves launch, never its original generation.
        self.confirm_launch(&result, None);
        Ok(())
    }

    fn confirm_launch(
        &mut self,
        result: &RespawnResult,
        generation: Option<crate::git_operations::AdoptionSession>,
    ) {
        self.result = Some(result.clone());
        self.successor_generation = generation;
    }
}

// A resume reuses the parent's id. Save the exact child generations before
// replacing it, so replay can finish the same cascade without starting a child
// that has since been restarted or stopped independently.
fn stopped_children(record: &SessionRecord) -> Result<Vec<StoppedChild>> {
    let Some(stop) = crate::events::read_stop_attribution(&record.events_path)? else {
        return Ok(Vec::new());
    };
    if stop.action != crate::events::SessionActionKind::Stop
        || !matches!(stop.cause, crate::events::ActionCause::Direct { ref reason }
            if reason.as_deref() != Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP))
        || stop.ts_ms < record.started_at_ms
    {
        return Ok(Vec::new());
    }
    let records = session::list_records(session::ScopeFilter {
        scope: None,
        all_scopes: true,
        include_exited: true,
    })?;
    let edges: Vec<_> = records
        .iter()
        .map(|child| (child.id.as_str(), child.parent_id.as_deref()))
        .collect();
    let descendants = session::descendant_depths(&record.id, &edges);
    let by_id: std::collections::HashMap<_, _> = records
        .iter()
        .map(|child| (child.id.as_str(), child))
        .collect();
    let mut stopped = Vec::new();
    for (id, _) in descendants {
        let Some(child) = by_id.get(id.as_str()) else {
            continue;
        };
        if child.kind != SessionKind::Worker
            || session::is_record_live_fresh(child)
            || resume_command(child).is_err()
        {
            continue;
        }
        let Some(receipt) = crate::events::read_stop_attribution(&child.events_path)? else {
            continue;
        };
        if receipt.ts_ms >= record.started_at_ms
            && receipt.ts_ms >= child.started_at_ms
            && receipt.ts_ms <= stop.ts_ms
            && matches!(receipt.cause, crate::events::ActionCause::Cascade { ref ancestor_id, .. } if ancestor_id == &record.id)
        {
            stopped.push(StoppedChild {
                id,
                started_at_ms: child.started_at_ms,
                stopped_at_ms: receipt.ts_ms,
                parent_id: child.parent_id.clone(),
            });
        }
    }
    Ok(stopped)
}

fn restore_stopped_children(
    operation: &RespawnOperation,
    actor: &crate::authorization::Actor,
) -> Result<()> {
    let children = operation.stopped_children.as_deref().unwrap_or_default();
    if !children.is_empty() && !actor.kind.is_human() {
        bail!("only a human can restore stopped children");
    }
    let mut failures = Vec::new();
    for saved in children {
        let child = session::load_record(&saved.id)?;
        if child.started_at_ms != saved.started_at_ms
            || child.parent_id != saved.parent_id
            || session::is_record_live_fresh(&child)
        {
            continue;
        }
        let receipt = crate::events::read_stop_attribution(&child.events_path)?;
        if !receipt.is_some_and(|receipt| {
            receipt.ts_ms == saved.stopped_at_ms
                && matches!(receipt.cause, crate::events::ActionCause::Cascade { ref ancestor_id, .. } if ancestor_id == &operation.predecessor)
        }) {
            continue;
        }
        let request_id = crate::federation::sha256_hex(&serde_json::to_vec(&(
            &operation.request_id,
            &saved.id,
        ))?);
        let request = RespawnDaemonRequest {
            launch: LaunchSpec::default(),
            resume_mode: None,
            reboot_boot_ms: None,
            account_authority: None,
            confirm_model_change: false,
            confirm_resume: false,
            request_id: Some(format!("restore-child-{request_id}")),
            resume: true,
            handoff: None,
            keep_original: true,
            idle: false,
            reroute: false,
            cwd: None,
            stop_first: false,
            target_machine: None,
            fork_before: None,
            return_early: false,
        };
        if let Err(error) = respawn_record_on_daemon(&child, request, actor) {
            failures.push(format!("{}: {error:#}", saved.id));
        }
    }
    if !failures.is_empty() {
        bail!(
            "the session was restored, but some children could not be restored: {}",
            failures.join("; ")
        );
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone)]
struct RespawnAbandonment {
    actor: crate::events::ActionActor,
    at_ms: u64,
    reason: String,
    /// the terminal successor retired with the request, if one was published.
    /// the launch was never confirmed, so this names a dead record for the
    /// audit trail; it claims nothing about work done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    successor: Option<String>,
}

impl RespawnAbandonment {
    fn describe(&self, request_id: &str) -> String {
        format!(
            "respawn request `{request_id}` was abandoned with its outcome unknown ({})",
            self.reason
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct RespawnAbandonRequest {
    pub request_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct RespawnSettleRequest {
    pub request_id: String,
}

/// finish custody for a confirmed launch without launching or stopping anything.
/// repeated calls recheck current ownership, including work acquired later.
/// the replacement runs in the same tree but spawns with only an unqualified
/// attach, so adopt it for the predecessor's trees before verifying custody.
fn settle_custody(record: &SessionRecord, result: &RespawnResult) -> Result<()> {
    if result.old_id.as_deref() != Some(record.id.as_str()) {
        bail!("respawn result does not name its predecessor");
    }
    if result.new_id == record.id {
        return Ok(());
    }
    let successor = session::load_record(&result.new_id)
        .context("confirmed respawn successor is unavailable; refusing another launch")?;
    if !session::is_record_live_fresh(&successor) {
        restore_predecessor_tasks(record, &successor)?;
        bail!(
            "confirmed respawn successor `{}` has exited; refusing another launch",
            result.new_id
        );
    }
    // the successor attaching itself can move custody between verify and
    // revalidate; the transfer is idempotent, so settling again converges.
    let mut attempt = 1;
    loop {
        match transfer_custody(record, result, &successor) {
            Err(error)
                if attempt < CUSTODY_SETTLE_ATTEMPTS
                    && error
                        .downcast_ref::<crate::worktree_lifecycle::CustodyChanged>()
                        .is_some() =>
            {
                tracing::info!(predecessor = record.id.as_str(), attempt, error = %format!("{error:#}"), "respawn custody moved; settling again");
                std::thread::sleep(Duration::from_millis(500 * attempt as u64));
                attempt += 1;
            }
            outcome => return outcome,
        }
    }
}

const CUSTODY_SETTLE_ATTEMPTS: usize = 6;

fn transfer_custody(
    record: &SessionRecord,
    result: &RespawnResult,
    successor: &SessionRecord,
) -> Result<()> {
    // per-step timing: a slow handoff otherwise leaves no trace of which custody step held the predecessor lock.
    let settled_at = std::time::Instant::now();
    let targets = std::slice::from_ref(record);
    crate::worktree_lifecycle::adopt_successor_for_respawn(targets, &result.new_id)?;
    let adopt_ms = settled_at.elapsed().as_millis();
    let transfer = crate::commands::control_verbs::transfer_to_successor(
        targets,
        &result.new_id,
        successor.launch_token.as_deref(),
        // a rewound chat keeps its conversation and waits for the person
        !result.resumed,
    )?;
    let transfer_ms = settled_at.elapsed().as_millis() - adopt_ms;
    transfer.revalidate(targets)?;
    let revalidate_ms = settled_at.elapsed().as_millis() - adopt_ms - transfer_ms;
    tracing::info!(
        predecessor = record.id.as_str(),
        successor = result.new_id.as_str(),
        adopt_ms,
        transfer_ms,
        revalidate_ms,
        elapsed_ms = settled_at.elapsed().as_millis(),
        "respawn custody settled",
    );
    Ok(())
}

/// Recover only task fields whose current marks prove this exact transfer.
/// Legacy transfers without durable proof stay with their current holder.
fn restore_predecessor_tasks(predecessor: &SessionRecord, successor: &SessionRecord) -> Result<()> {
    let current = session::load_record(&predecessor.id)?;
    let Some(succession) = successor
        .launch_token
        .as_deref()
        .filter(|token| token.starts_with("respawn-"))
    else {
        return Ok(());
    };
    if current.started_at_ms != predecessor.started_at_ms
        || current.successor_id.is_some()
        || !session::is_record_live_fresh(&current)
        || session::is_record_live_fresh(successor)
    {
        return Ok(());
    }
    let owned = crate::tasks::active_ownership_for_session(
        session::relaunch_cwd(successor),
        &successor.id,
    )?;
    let mut restored = 0;
    let mut refused = Vec::new();
    for (dir, task) in &owned {
        match crate::tasks::restore_succession_ownership(
            dir,
            &task.id,
            &predecessor.id,
            &successor.id,
            succession,
        ) {
            Ok(true) => restored += 1,
            Ok(false) => {}
            Err(error) => refused.push(format!("{}: {error:#}", task.id)),
        }
    }
    tracing::info!(
        predecessor = predecessor.id.as_str(),
        successor = successor.id.as_str(),
        restored,
        refused = refused.len(),
        "returned tasks from an exited respawn successor to its live predecessor",
    );
    if !refused.is_empty() {
        tracing::warn!(refused = ?refused, "tasks left with the exited respawn successor");
    }
    Ok(())
}

/// settle a live launch through the same receipt path on execution and replay.
fn complete_placed_succession(
    record: &SessionRecord,
    result: &RespawnResult,
    operation: &mut RespawnOperation,
    path: &std::path::Path,
    actor: &crate::authorization::Actor,
    placement: &RespawnPlacement<'_>,
) -> Result<()> {
    match placement {
        RespawnPlacement::Local => complete_succession(record, result, operation, path, actor),
        RespawnPlacement::Candidate { .. } => Ok(()),
        RespawnPlacement::Source { finish, .. } => {
            finish_remote_succession(record, result, operation, path, actor, *finish)
        }
    }
}

pub(crate) type FinishRemoteReplacement<'a> =
    dyn Fn(&str, &RespawnResult, &[crate::mailbox::Message], bool) -> Result<()> + 'a;

fn finish_remote_succession(
    record: &SessionRecord,
    result: &RespawnResult,
    operation: &mut RespawnOperation,
    path: &std::path::Path,
    actor: &crate::authorization::Actor,
    finish: &FinishRemoteReplacement<'_>,
) -> Result<()> {
    let target = operation
        .target_machine
        .as_deref()
        .context("missing replacement destination")?;
    let token = format!(
        "respawn-{}",
        crate::federation::sha256_hex(&serde_json::to_vec(&(&record.id, &operation.request_id))?)
    );
    finish(target, result, &[], false)?;
    transfer_remote_tasks(record, &result.new_id, &token)?;
    crate::mailbox::transfer_pending_with(&record.scope, &record.id, |message| {
        finish(target, result, std::slice::from_ref(message), false)
    })?;
    if !operation.renamed_successor
        && let Some(slug) = record.slug.as_deref()
    {
        crate::names::transfer_slug_to_successor(slug, &record.id, &result.new_id)?;
    }
    session::commit_successor(&record.id, &result.new_id, &operation.request_id)?;
    adopt_children(&record.id, &result.new_id)?;
    crate::commands::wait::transfer_all_to_successor(&record.id, &result.new_id)?;
    retire_predecessor(record, actor)?;
    finish(target, result, &[], true)?;
    operation.custody_confirmed_at_ms = Some(session::now_ms());
    write_respawn_operation(path, operation)
}

pub(crate) fn activate_remote_candidate(
    predecessor: &str,
    request_id: &str,
    successor: &SessionRecord,
) -> Result<()> {
    let token = successor
        .launch_token
        .as_deref()
        .context("replacement has no launch token")?;
    let identity = token
        .strip_prefix("respawn-")
        .context("replacement has an invalid launch token")?;
    let path = crate::paths::state_dir()?
        .join("respawn-operations")
        .join(format!("{identity}.json"));
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut operation: RespawnOperation = serde_json::from_slice(&std::fs::read(&path)?)?;
    anyhow::ensure!(
        operation.predecessor == predecessor
            && operation.request_id == request_id
            && operation.abandoned.is_none()
            && operation
                .result
                .as_ref()
                .is_some_and(|result| result.new_id == successor.id),
        "replacement receipt does not match this successor"
    );
    if operation.custody_confirmed_at_ms.is_none() {
        operation.custody_confirmed_at_ms = Some(session::now_ms());
        write_respawn_operation(&path, &operation)?;
    }
    if operation.staged_first_prompt {
        release_staged_first_prompt(&successor.id)?;
    }
    Ok(())
}

fn transfer_remote_tasks(record: &SessionRecord, successor: &str, token: &str) -> Result<()> {
    let owned =
        crate::tasks::active_ownership_for_session(session::relaunch_cwd(record), &record.id)?;
    let mut claims = Vec::new();
    let mut assignees = Vec::new();
    for (dir, task) in &owned {
        if let Err(error) = crate::tasks::transfer_ownership(
            dir,
            task,
            &record.id,
            successor,
            Some(token),
            &mut claims,
            &mut assignees,
        ) {
            let rollback =
                crate::commands::control_verbs::rollback_task_transfers(&claims, &assignees);
            bail!("move task {} to {successor}: {error:#}{rollback}", task.id);
        }
    }
    Ok(())
}

fn retire_predecessor(record: &SessionRecord, actor: &crate::authorization::Actor) -> Result<()> {
    if crate::session::load_record(&record.id)
        .is_ok_and(|current| crate::session::is_record_live_fresh(&current))
    {
        crate::commands::control_verbs::stop_with_actor_preserve_children(
            &record.id,
            &crate::events::ActionActor::from(actor),
            Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
        )?;
        wait_for_retirement(&record.id)?;
    }
    Ok(())
}

fn complete_succession(
    record: &SessionRecord,
    result: &RespawnResult,
    operation: &mut RespawnOperation,
    path: &std::path::Path,
    actor: &crate::authorization::Actor,
) -> Result<()> {
    (|| {
        settle_custody(record, result)?;
        finish_succession(record, result, operation, actor, true)
    })()
    .with_context(|| format!(
        "successor {} was launched; finish the transition with `tm session respawn {} --settle-request {}`",
        result.new_id, record.id, operation.request_id
    ))?;
    operation.custody_confirmed_at_ms = Some(session::now_ms());
    write_respawn_operation(path, operation)
}

/// Commit the confirmed transition: transfer the inherited slug to the successor,
/// write the durable successor link, and (when asked) retire the predecessor
/// without cascading into the children it already handed over.
///
/// Runs inside the daemon's receipt executor so a lost HTTP reply cannot leave
/// two working copies; `--settle-request` replays the same steps. Idempotent.
fn finish_succession(
    record: &SessionRecord,
    result: &RespawnResult,
    operation: &RespawnOperation,
    actor: &crate::authorization::Actor,
    retire: bool,
) -> Result<()> {
    if result.new_id == record.id {
        return Ok(());
    }
    // per-step timing, as in settle_custody above: the commit-to-retirement window is otherwise silent at INFO.
    let finished_at = std::time::Instant::now();
    let mut step_ms = finished_at.elapsed().as_millis();
    let mut take_ms = || {
        let now_ms = finished_at.elapsed().as_millis();
        let step = now_ms - step_ms;
        step_ms = now_ms;
        step
    };
    if !operation.renamed_successor
        && let Some(slug) = record
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|slug| !slug.is_empty())
        && let Some(exact) =
            crate::names::transfer_slug_to_successor(slug, &record.id, &result.new_id)?
    {
        crate::session::rename_slug(&result.new_id, &exact)?;
    }
    // queued mail belongs to the same agent; the successor is the only run
    // that can still act on it. moves before the predecessor retires, so its
    // mailbox is never read as a dead agent's inbox.
    let successor = crate::session::load_record(&result.new_id)?;
    crate::tasks::board::inherit_inbox_override(record, &successor)?;
    if operation.renamed_successor
        && let Some(slug) = successor.slug.as_deref()
    {
        crate::task_slots::rebind_renamed_lead(&successor, record.slug.as_deref(), slug)?;
    }
    crate::mailbox::transfer_pending(&record.scope, &record.id, &successor.scope, &successor.id)?;
    crate::session::commit_successor(&record.id, &result.new_id, &operation.request_id)?;
    let link_ms = take_ms();
    // close the census after the link commits: new operational parent and
    // wake references now resolve to the successor instead of adding old custody.
    let mut children_ms = 0;
    let mut waits_ms = 0;
    if retire {
        adopt_children(&record.id, &result.new_id)?;
        children_ms = take_ms();
        crate::commands::wait::transfer_all_to_successor(&record.id, &result.new_id)?;
        waits_ms = take_ms();
    }
    let mut retire_wait_ms = 0;
    if retire {
        retire_predecessor(record, actor)?;
        retire_wait_ms = take_ms();
    }
    // the staged prompt starts the successor's first turn only now that it is
    // the agent: before the committed link it was a candidate, not the current
    // run. a replay finds the pending context already consumed.
    let mut prompt_ms = 0;
    if operation.staged_first_prompt {
        release_staged_first_prompt(&result.new_id)?;
        prompt_ms = take_ms();
    }
    tracing::info!(
        predecessor = record.id.as_str(),
        successor = result.new_id.as_str(),
        link_ms,
        children_ms,
        waits_ms,
        retire_wait_ms,
        prompt_ms,
        elapsed_ms = finished_at.elapsed().as_millis(),
        "respawn succession finished",
    );
    Ok(())
}

/// submit the composed first prompt a fresh successor staged at launch.
/// move the prompt out of ordinary send context, but retain that durable copy
/// until the wrapper acknowledges delivery. replay uses the same delivery id.
pub(crate) fn release_staged_first_prompt(successor: &str) -> Result<()> {
    let record = crate::session::load_record(successor)?;
    if !crate::session::is_record_live_fresh(&record) {
        // terminal custody can settle a successor that already ended; an ended
        // run cannot take a turn, and its staged prompt is only history.
        return Ok(());
    }
    let pending = crate::paths::pending_context_path(successor)?;
    let staged = pending.with_extension("respawn-first");
    if !staged.try_exists()? {
        match std::fs::rename(&pending, &staged) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("claim the successor's staged first prompt"),
        }
    }
    let prompt =
        std::fs::read_to_string(&staged).context("read the successor's staged first prompt")?;
    let message_id = format!("respawn-first:{successor}");
    if record.harness == crate::harness::Harness::Shell {
        crate::session::live_socket_path(successor).and_then(|socket| {
            crate::control::submit_shell_first_prompt(&socket, &prompt, Some(&message_id))
        })
    } else {
        crate::control::send(
            crate::cli::SendRequest {
                session: successor.to_string(),
                children_recursive: None,
                machine: None,
                text: prompt,
                enter: true,
                source_session: None,
                client_message_id: Some(message_id),
                read_stdin: false,
                attachments: Vec::new(),
                priority: crate::delivery::SendPriority::Regular,
                unverified: false,
            },
            Some(crate::events::ActionActor::system("respawn")),
        )
        .map(|_| ())
    }
    .context("release the successor's staged first prompt")?;
    std::fs::remove_file(&staged).context("acknowledge the successor's staged first prompt")?;
    Ok(())
}

/// how long the receipt executor waits for a retired predecessor's wrapper to
/// release its socket before the transition reports incomplete.
const PREDECESSOR_RETIREMENT_WAIT: Duration = Duration::from_secs(30);

fn wait_for_retirement(id: &str) -> Result<()> {
    let deadline = std::time::Instant::now() + PREDECESSOR_RETIREMENT_WAIT;
    loop {
        if !crate::session::load_record(id).is_ok_and(|record| session::is_record_live(&record)) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "successor holds custody, but predecessor `{id}` is still live; retry `tm session respawn {id} --settle-request <id>` once its stop completes"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn run_settle(session: &str, request_id: &str) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load()?;
    let record: SessionRecord =
        client.get_json(&crate::commands::federated::session_path(session, ""))?;
    let result: RespawnResult = client.post_json(
        &format!("/api/sessions/{}/respawn-settle", record.id),
        &RespawnSettleRequest {
            request_id: request_id.to_string(),
        },
    )?;
    crate::tm_println!(
        "settled respawn request {request_id}: {} -> {}; the successor holds custody, the link and its slug",
        record.id,
        result.new_id
    );
    Ok(0)
}

fn authorize_succession(record: &SessionRecord, actor: &crate::authorization::Actor) -> Result<()> {
    crate::authorization::enforce_replacement(
        actor,
        &crate::authorization::Resource::local_session_record(
            record,
            crate::machine::this_machine_id(),
        ),
        session::now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!(decision.reason))?;
    // an agent cannot turn a person's stop into start intent: only they bring
    // the session back. a managed profile also keeps its machine's desired state.
    if crate::events::ActionActor::from(actor).speaks_for_a_person() {
        return Ok(());
    }
    if crate::events::read_stop_attribution(&record.events_path)?
        .is_some_and(|receipt| receipt.ts_ms >= record.started_at_ms && receipt.is_person_stop())
    {
        bail!(
            "session {} was stopped by a person; only a human can restart it. ask them with `tm share --question`",
            record.id
        );
    }
    if record.lifecycle_managed
        && let Some(agent) = record.agent.as_deref()
        && crate::agent_desired_state::get(agent, &crate::agent_desired_state::this_machine_id()?)?
            == crate::agent_desired_state::DesiredRuntimeState::Stopped
    {
        bail!("profile `{agent}` is stopped; only a human can restart it");
    }
    Ok(())
}

pub(crate) fn settle_request_on_daemon(
    record: &SessionRecord,
    request: RespawnSettleRequest,
    actor: &crate::authorization::Actor,
) -> Result<RespawnResult> {
    settle_request_with_remote(record, request, actor, None)
}

pub(crate) fn settle_request_with_remote(
    record: &SessionRecord,
    request: RespawnSettleRequest,
    actor: &crate::authorization::Actor,
    finish: Option<&FinishRemoteReplacement<'_>>,
) -> Result<RespawnResult> {
    ensure_local(record)?;
    authorize_succession(record, actor)?;
    let request_id = request.request_id;
    if request_id.is_empty() || request_id.len() > 200 || request_id.bytes().any(|b| b < 0x20) {
        bail!("invalid respawn request id");
    }
    let (identity, path) = operation_key(&record.id, &request_id)?;
    let dir = path.parent().context("respawn receipt has no directory")?;
    let predecessor = crate::federation::sha256_hex(record.id.as_bytes());
    let running = || anyhow::anyhow!("respawn executor still holds this request; nothing settled");
    let _predecessor = crate::session_id::FileLock::try_acquire(
        &dir.join(format!("predecessor-{predecessor}.lock")),
    )?
    .ok_or_else(running)?;
    let _request = crate::session_id::FileLock::try_acquire(&path.with_extension("lock"))?
        .ok_or_else(running)?;
    let mut operation = read_respawn_operation(&path)?;
    if operation.predecessor != record.id
        || operation.request_id != request_id
        || operation.abandoned.is_some()
    {
        bail!("respawn receipt does not match an active request");
    }
    if operation.target_machine.is_some() {
        let finish =
            finish.context("settle the cross-machine replacement through its source daemon")?;
        let result = operation
            .result
            .clone()
            .context("target launch is not confirmed; retry the original request")?;
        if operation.custody_confirmed_at_ms.is_none() {
            finish_remote_succession(record, &result, &mut operation, &path, actor, finish)?;
        }
        return Ok(result);
    }
    if operation.result.is_none() {
        operation.recover_launch(record, &identity)?;
        write_respawn_operation(&path, &operation)?;
    }
    let result = operation
        .result
        .as_ref()
        .context("respawn launch is not confirmed; refusing custody settlement")?
        .clone();
    let child = session::find_by_launch_token(&format!("respawn-{identity}"))?
        .context("exact respawn successor is not published")?;
    if child.id != result.new_id || result.old_id.as_deref() != Some(record.id.as_str()) {
        bail!("exact respawn successor is mismatched; nothing settled");
    }
    let _terminal_locks = if session::is_record_live_fresh(&child) {
        settle_custody(record, &result)?;
        finish_succession(record, &result, &operation, actor, true)?;
        Vec::new()
    } else {
        if session::is_record_live_fresh(record) {
            restore_predecessor_tasks(record, &child)?;
            bail!(
                "confirmed respawn successor `{}` has exited while predecessor `{}` is still live; refusing another launch or terminal settlement",
                child.id,
                record.id
            );
        }
        let locks = acknowledge_terminal_custody(record, &child, &operation)?;
        // both runs already ended, so only the durable link is missing.
        finish_succession(record, &result, &operation, actor, false)?;
        locks
    };
    operation.custody_confirmed_at_ms = Some(session::now_ms());
    write_respawn_operation(&path, &operation)?;
    Ok(result)
}

fn acknowledge_terminal_custody(
    predecessor: &SessionRecord,
    successor: &SessionRecord,
    operation: &RespawnOperation,
) -> Result<Vec<crate::git_operations::RepoLock>> {
    let machine = crate::machine::this_machine_id()
        .context("terminal acknowledgement needs local machine identity")?;
    if operation.error.is_some()
        || predecessor.machine_id.as_deref() != Some(machine.as_str())
        || successor.machine_id.as_deref() != Some(machine.as_str())
        || operation.predecessor_started_at_ms != Some(predecessor.started_at_ms)
        || operation.successor_generation.as_ref()
            != Some(&crate::git_operations::AdoptionSession::read(successor)?)
    {
        bail!("terminal respawn has no matching durable session generation; nothing settled");
    }
    let targets = [predecessor.clone(), successor.clone()];
    let verify_ended = || -> Result<()> {
        for target in &targets {
            let current = session::load_record(&target.id)?;
            if current.started_at_ms != target.started_at_ms
                || current.machine_id != target.machine_id
                || current.launch_token != target.launch_token
                || current.state != crate::state::State::Exited
                || current.finished_at_ms.is_none()
                || session::is_record_live_fresh(&current)
            {
                bail!(
                    "terminal acknowledgement requires the same finished, exited sessions; nothing settled"
                );
            }
            if !crate::tasks::active_ownership_for_session(
                session::relaunch_cwd(&current),
                &current.id,
            )?
            .is_empty()
                || !live_children(&current.id)?.is_empty()
            {
                bail!("terminal respawn still has task or child obligations; nothing settled");
            }
        }
        Ok(())
    };
    verify_ended()?;
    let locks = operation
        .custody_before_launch
        .as_ref()
        .context("terminal respawn lacks its original source inventory; nothing settled")?
        .verify_terminal(
            &targets,
            operation
                .successor_generation
                .as_ref()
                .context("missing successor generation")?,
        )?;
    verify_ended()?;
    Ok(locks)
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct RespawnAbandonResult {
    pub predecessor: String,
    pub request_id: String,
    /// the derived successor token, now fenced so no wrapper can start under it.
    pub launch_token: String,
    /// false when an earlier call already abandoned the request.
    pub abandoned_now: bool,
    /// true when an executor still held the request: the cancellation is
    /// recorded and the executor refuses to start the successor.
    #[serde(default)]
    pub queued: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RespawnLaunchPhase {
    /// written with the first intent, before any work. an executor holds the
    /// request and predecessor locks the whole time, so a locked reader that
    /// still finds this phase with no outcome knows the executor died before
    /// `MayLaunch`: nothing forked. absent stays unknown, never this.
    Intent,
    /// durably written before any fork entry; a child may exist from here on.
    MayLaunch,
    /// the request failed before reaching any fork entry, so it forked nothing.
    Prelaunch,
    /// the launch attempt settled failed and fenced late wrappers. a published
    /// successor still wins; this phase alone does not erase its record.
    Failed,
}

/// what a respawn request id's recorded operations prove about it. read-only:
/// legacy and pending operations stay unknown and are never rewritten.
pub(crate) enum RespawnRequestOutcome {
    /// no operation records this request id.
    None,
    /// the derived child is published; a session record is authoritative.
    Found(Box<SessionRecord>),
    /// no published child, and one may still appear under `child_token`.
    Pending {
        child_token: String,
        resolve: String,
    },
    /// every matching operation failed with no child and no possible late launch.
    Absent { error: String },
    /// the unsettled request was explicitly retired and no child exists. its
    /// launch outcome stays unknown; only a new request may replace the
    /// predecessor.
    Abandoned { error: String },
    /// the receipts cannot be read, trusted or told apart; never safe to retry.
    Unknown { error: String },
}

/// resolve one request id against `respawn-operations`. request ids are paired
/// with their predecessor, so several operations may match; any that is not a
/// provable nonlaunch keeps the whole answer unresolved.
pub(crate) fn respawn_request_outcome(request_id: &str) -> RespawnRequestOutcome {
    match lookup_respawn_request(request_id) {
        Ok(outcome) => outcome,
        Err(error) => RespawnRequestOutcome::Unknown {
            error: format!("{error:#}"),
        },
    }
}

fn lookup_respawn_request(request_id: &str) -> Result<RespawnRequestOutcome> {
    use RespawnRequestOutcome as Outcome;
    type RequestPaths = HashMap<String, Vec<PathBuf>>;
    static REQUESTS: session::StampedMemo<session::FileVersion, Arc<RequestPaths>> =
        session::StampedMemo::new();
    static REQUEST_IDS: session::StampedMemo<session::FileVersion, String> =
        session::StampedMemo::new();

    let dir = crate::paths::state_dir()?.join("respawn-operations");
    let Some(stamp) = session::file_version(&dir).context("read respawn operations")? else {
        return Ok(Outcome::None);
    };
    // receipts enter and change by rename. a directory refresh reuses the
    // identity of each unchanged file, while outcomes are read at lookup time.
    let requests = REQUESTS.get_or_read(&dir, stamp, || -> Result<_> {
        let mut paths = std::fs::read_dir(&dir)
            .context("read respawn operations")?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.retain(|path| path.extension().is_some_and(|ext| ext == "json"));
        paths.sort_unstable();
        let mut requests = RequestPaths::new();
        for path in paths {
            let stamp = session::file_version(&path)?
                .with_context(|| format!("respawn receipt {} disappeared", path.display()))?;
            let id = REQUEST_IDS.get_or_read(&path, stamp, || -> Result<_> {
                Ok(read_respawn_operation(&path)?.request_id)
            })?;
            requests.entry(id).or_default().push(path);
        }
        Ok(Arc::new(requests))
    })?;
    let Some(paths) = requests.get(request_id) else {
        return Ok(Outcome::None);
    };
    let mut outcomes = Vec::with_capacity(paths.len());
    for path in paths {
        let operation = read_respawn_operation(path)?;
        anyhow::ensure!(
            operation.request_id == request_id,
            "respawn receipt {} changed during request lookup",
            path.display()
        );
        outcomes.push(respawn_operation_outcome(path, &operation));
    }
    if outcomes.len() > 1 {
        if outcomes
            .iter()
            .all(|outcome| matches!(outcome, Outcome::Absent { .. }))
        {
            return Ok(outcomes.swap_remove(0));
        }
        bail!(
            "{} respawn operations share request id; refusing to pick one",
            outcomes.len()
        );
    }
    Ok(outcomes.pop().unwrap_or(Outcome::None))
}

fn respawn_operation_outcome(
    path: &std::path::Path,
    operation: &RespawnOperation,
) -> RespawnRequestOutcome {
    use RespawnRequestOutcome as Outcome;
    let identity = match serde_json::to_vec(&(&operation.predecessor, &operation.request_id)) {
        Ok(bytes) => crate::federation::sha256_hex(&bytes),
        Err(error) => {
            return Outcome::Unknown {
                error: format!("{error:#}"),
            };
        }
    };
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(identity.as_str()) {
        return Outcome::Unknown {
            error: format!(
                "respawn receipt {} does not match its request",
                path.display()
            ),
        };
    }
    let child_token = format!("respawn-{identity}");
    if let Some(abandonment) = &operation.abandoned
        && abandonment.successor.as_deref()
            == operation
                .result
                .as_ref()
                .map(|result| result.new_id.as_str())
        && abandonment.successor.is_some()
    {
        return Outcome::Abandoned {
            error: abandonment.describe(&operation.request_id),
        };
    }
    match session::find_by_launch_token(&child_token) {
        Err(error) => {
            return Outcome::Unknown {
                error: format!("successor lookup failed: {error:#}"),
            };
        }
        Ok(Some(child)) => {
            return match &operation.result {
                Some(result) if result.new_id != child.id => Outcome::Unknown {
                    error: format!(
                        "respawn settled with successor {} but {child_token} is session {}",
                        result.new_id, child.id
                    ),
                },
                _ => Outcome::Found(Box::new(child)),
            };
        }
        Ok(None) => {}
    }
    if let Some(abandonment) = &operation.abandoned {
        return Outcome::Abandoned {
            error: abandonment.describe(&operation.request_id),
        };
    }
    match (&operation.result, &operation.error) {
        (Some(result), _) => Outcome::Pending {
            child_token,
            resolve: format!(
                "respawn settled with successor {}; its record is not local",
                result.new_id
            ),
        },
        (None, Some(error))
            if matches!(
                operation.launch_phase,
                Some(RespawnLaunchPhase::Prelaunch | RespawnLaunchPhase::Failed)
            ) =>
        {
            Outcome::Absent {
                error: error.clone(),
            }
        }
        _ => Outcome::Pending {
            child_token,
            resolve: if operation.target_machine.is_some()
                && operation.result.is_none()
                && operation.launch_phase == Some(RespawnLaunchPhase::MayLaunch)
            {
                format!(
                    "on the source machine, repeat the original command with --retry-request {}",
                    operation.request_id
                )
            } else {
                "respawn outcome unknown; a successor may exist, do not retry".to_string()
            },
        },
    }
}

fn write_respawn_operation(path: &std::path::Path, operation: &RespawnOperation) -> Result<()> {
    let mut laps =
        crate::commands::spawn::Laps::new("respawn receipt write", Some(&operation.predecessor));
    crate::paths::atomic_write_private(path, &serde_json::to_vec(operation)?)?;
    laps.lap("atomic_write");
    // the launch must never outlive an intent lost during a directory rename.
    let dir = path.parent().context("respawn receipt has no directory")?;
    std::fs::File::open(dir)?
        .sync_all()
        .context("sync respawn receipt directory")?;
    laps.lap("receipt_dir_sync");
    // the first intent also makes its newly created directory durable.
    std::fs::File::open(dir.parent().context("respawn directory has no parent")?)?
        .sync_all()
        .context("sync respawn state directory")?;
    laps.lap("state_dir_sync");
    Ok(())
}

/// `tm session respawn <session> --abandon-request <id> --reason <text>`, run on the
/// machine that owns the session.
pub fn run_abandon(session: &str, request_id: &str, reason: &str) -> Result<i32> {
    let client = crate::commands::federated::DaemonClient::load()
        .context("abandoning a respawn request requires a reachable Team Machine daemon")?;
    let record: SessionRecord = client
        .get_json(&crate::commands::federated::session_path(session, ""))
        .with_context(|| format!("resolve respawn target `{session}` through the daemon"))?;
    let result: RespawnAbandonResult = client.post_json(
        &format!("/api/sessions/{}/respawn-abandon", record.id),
        &RespawnAbandonRequest {
            request_id: request_id.to_string(),
            reason: reason.to_string(),
        },
    )?;
    if result.queued {
        crate::tm_println!(
            "cancelled respawn request {} of {} while its executor runs (successor token {} fenced); the executor stops before starting the successor, then `tm session respawn {}` may replace it",
            result.request_id,
            result.predecessor,
            result.launch_token,
            result.predecessor
        );
        return Ok(0);
    }
    let verb = if result.abandoned_now {
        "abandoned"
    } else {
        "already abandoned"
    };
    crate::tm_println!(
        "{verb} respawn request {} of {} (outcome unknown, successor token {} fenced); a new `tm session respawn {}` may now replace it",
        result.request_id,
        result.predecessor,
        result.launch_token,
        result.predecessor
    );
    Ok(0)
}

/// Retire one unsettled respawn request whose executor is gone, so a new request may replace its predecessor. A pending receipt (legacy, or one whose executor died after `MayLaunch`) otherwise refuses every later respawn, since its absent child does not prove nothing forked; a failed one with no recorded phase or at `MayLaunch` is the same. Only `Prelaunch` and `Failed` are terminal.
///
/// This never claims the request launched nothing. It refuses unless every place a launch could still be is observed empty: both locks held (no executor runs it), the successor token fenced first so no wrapper can start under it later, then no record or live process carries that token, the predecessor is not live, and no live process carries its native thread or id; a live process this user cannot read refuses too. The one exception is a published successor provably terminal (finished, exited, socket-dead, no live pids, unconfirmed launch): it retires with the request, named on the abandonment, since refusing on its dead record would leave the request unresolvable forever.
pub(crate) fn abandon_request_on_daemon(
    record: &SessionRecord,
    request: RespawnAbandonRequest,
    actor: &crate::authorization::Actor,
) -> Result<RespawnAbandonResult> {
    abandon_request_with_process_census(record, request, actor, crate::process_env::same_user_pids)
}

fn abandon_request_with_process_census(
    record: &SessionRecord,
    request: RespawnAbandonRequest,
    actor: &crate::authorization::Actor,
    process_census: impl Fn() -> std::io::Result<Vec<u32>>,
) -> Result<RespawnAbandonResult> {
    ensure_local(record)?;
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::SessionStop,
        &crate::authorization::Resource::local_session_record(
            record,
            crate::machine::this_machine_id(),
        ),
        session::now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!(decision.reason))?;
    let request_id = request.request_id;
    if request_id.is_empty() || request_id.len() > 200 || request_id.bytes().any(|b| b < 0x20) {
        bail!("invalid respawn request id");
    }
    let reason = request.reason.trim().to_string();
    if reason.is_empty() {
        bail!("abandoning a respawn request needs a reason");
    }
    let (identity, path) = operation_key(&record.id, &request_id)?;
    let launch_token = format!("respawn-{identity}");
    let operations_dir = path.parent().context("respawn receipt has no directory")?;
    // the same locks, in the same order, as every executor: once both are held
    // no executor of this request or predecessor is running, since a flock
    // ends with the process that took it. a held lock means an executor is
    // still launching, which can take minutes under load: report it instead of
    // queueing behind it until the caller's own timeout.
    let predecessor_identity = crate::federation::sha256_hex(record.id.as_bytes());
    let predecessor_lock = crate::session_id::FileLock::try_acquire(
        &operations_dir.join(format!("predecessor-{predecessor_identity}.lock")),
    )?;
    let request_lock = match predecessor_lock {
        Some(_) => crate::session_id::FileLock::try_acquire(&path.with_extension("lock"))?,
        None => None,
    };
    let (Some(_predecessor_lock), Some(_lock)) = (predecessor_lock, request_lock) else {
        // an executor is running: it cannot be inspected, so withdraw the
        // launch it has not started instead of refusing.
        return queue_cancel(
            record,
            &request_id,
            &reason,
            &launch_token,
            operations_dir,
            &identity,
            actor,
        );
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // both locks are held and no operation exists, so no executor ever
            // began this request here: its send was lost before delivery. fence
            // the token and leave a tombstone so a delayed delivery refuses
            // instead of launching a successor after the caller was told it
            // was abandoned. nothing can have launched, so no process proofs.
            crate::launch_attempt::settle(&launch_token, Duration::ZERO)?;
            let tombstone = RespawnOperation {
                launch_phase: Some(RespawnLaunchPhase::Intent),
                abandoned: Some(RespawnAbandonment {
                    actor: crate::events::ActionActor::from(actor),
                    at_ms: session::now_ms(),
                    reason,
                    successor: None,
                }),
                ..RespawnOperation::new(
                    &record.id,
                    request_id.clone(),
                    crate::events::ActionActor::from(actor),
                )
            };
            write_respawn_operation(&path, &tombstone)?;
            return Ok(RespawnAbandonResult {
                predecessor: record.id.clone(),
                request_id,
                launch_token,
                abandoned_now: true,
                queued: false,
            });
        }
        Err(error) => return Err(error).context("read respawn receipt"),
    };
    let mut operation: RespawnOperation = serde_json::from_slice(&bytes)
        .context("unreadable respawn receipt; refusing to abandon")?;
    if operation.predecessor != record.id || operation.request_id != request_id {
        bail!("respawn receipt does not match its request; refusing to abandon");
    }
    if operation.target_machine.is_some()
        && operation.launch_phase == Some(RespawnLaunchPhase::MayLaunch)
    {
        bail!(
            "the target may still launch this cross-machine replacement; retry the original request"
        );
    }
    let result = |abandoned_now| RespawnAbandonResult {
        predecessor: record.id.clone(),
        request_id: request_id.clone(),
        launch_token: launch_token.clone(),
        abandoned_now,
        queued: false,
    };
    if operation.abandoned.is_some() {
        return Ok(result(false));
    }
    if let Some(settled) = &operation.result {
        let child = session::load_record(&settled.new_id)
            .context("read exact successor before retiring respawn")?;
        let verify = |require_empty: bool| -> Result<()> {
            let predecessor = session::load_record(&record.id)?;
            let successor = session::load_record(&child.id)?;
            let machine = crate::machine::this_machine_id()
                .context("terminal retirement needs local machine identity")?;
            if operation.error.is_some()
                || operation.custody_confirmed_at_ms.is_some()
                || !operation.staged_first_prompt
                || settled.old_id.as_deref() != Some(record.id.as_str())
                || settled.new_id == record.id
                || operation.predecessor_started_at_ms != Some(predecessor.started_at_ms)
                || predecessor.machine_id.as_deref() != Some(machine.as_str())
                || predecessor.successor_id.is_some()
                || !session::is_record_live_fresh(&predecessor)
                || successor.machine_id.as_deref() != Some(machine.as_str())
                || successor.launch_token.as_deref() != Some(launch_token.as_str())
                || operation.successor_generation.as_ref()
                    != Some(&crate::git_operations::AdoptionSession::read(&successor)?)
                || successor.state != crate::state::State::Exited
                || successor.exited_at_ms.is_none()
                || session::is_record_live_fresh(&successor)
                || session::pid_is_live(successor.pid)
                || successor.wrapper_pid.is_some_and(session::pid_is_live)
                || crate::process_env::session_has_live_process(&successor.id)
            {
                bail!(
                    "respawn successor or predecessor is not the proven uncommitted terminal generation; nothing retired"
                );
            }
            if require_empty
                && (!crate::tasks::active_ownership_for_session(
                    session::relaunch_cwd(&successor),
                    &successor.id,
                )?
                .is_empty()
                    || !live_children(&successor.id)?.is_empty())
            {
                bail!("terminal successor still has task or child obligations; nothing retired");
            }
            Ok(())
        };
        verify(false)?;
        restore_predecessor_tasks(record, &child)?;
        verify(true)?;
        // Any tree held by the candidate must have the live predecessor as
        // an independently verified holder; retirement never moves custody.
        let custody = crate::worktree_lifecycle::SuccessorCustody::verify(
            std::slice::from_ref(&child),
            &record.id,
        )?;
        for pid in process_census()? {
            if pid != std::process::id() {
                refuse_possible_producer(pid, &child, &[launch_token.as_bytes()])?;
            }
        }
        match crate::launch_attempt::settle(&launch_token, Duration::ZERO)? {
            crate::launch_attempt::Attempt::Started { session_id } if session_id == child.id => {}
            _ => {
                bail!("launch attempt does not prove the exact terminal successor; nothing retired")
            }
        }
        verify(true)?;
        custody.revalidate(std::slice::from_ref(&child), &record.id)?;
        operation.abandoned = Some(RespawnAbandonment {
            actor: crate::events::ActionActor::from(actor),
            at_ms: session::now_ms(),
            reason,
            successor: Some(child.id),
        });
        write_respawn_operation(&path, &operation)?;
        return Ok(result(true));
    }
    // only a failure that proves nothing forked leaves nothing to retire. an
    // error with no phase (written before phases) or at `MayLaunch` says the
    // executor ended, not that no child exists, so it takes the same proofs as
    // a pending request; refusing it here would leave it unresolvable.
    if let Some(error) = &operation.error
        && matches!(
            operation.launch_phase,
            Some(RespawnLaunchPhase::Prelaunch | RespawnLaunchPhase::Failed)
        )
    {
        bail!(
            "respawn request `{request_id}` already failed ({error}); there is nothing to abandon"
        );
    }
    // a fence already minted answers `find_by_launch_token` with no child before it reads any record, yet cannot undo a launch that began earlier and whose attempt receipt was pruned. so live records are read directly too, and a published successor is looked for before the fence exists: a refused abandonment must not leave a fence that hides the successor.
    let published_successor = || -> Result<Option<SessionRecord>> {
        Ok(session::find_by_launch_token(&launch_token)?
            .or(session::find_live_by_launch_token(&launch_token)?))
    };
    let refuse_successor = |child: SessionRecord| {
        anyhow::anyhow!(
            "respawn request `{request_id}` has successor `{}` ({:?}); resolve it instead of abandoning",
            child.id,
            child.state
        )
    };
    // a published successor that is provably terminal retires with its
    // unconfirmed request instead of refusing forever: it cannot act again,
    // and the fence below stops any late wrapper under its token. anything
    // live, remote, or confirmed still refuses.
    let mut retired_successor: Option<String> = None;
    match published_successor()? {
        Some(child) if is_terminal_unconfirmed_successor(&operation, &launch_token, &child)? => {
            retired_successor = Some(child.id.clone());
        }
        Some(child) => return Err(refuse_successor(child)),
        None => {}
    }
    // fence first: a wrapper that has not registered yet now refuses to start,
    // so the observations below cannot be overtaken by a late launch.
    // settling a pending orphan that published the retired record ages its
    // receipt to `Started`, which fences late beginners the same way.
    match crate::launch_attempt::settle(&launch_token, Duration::ZERO)? {
        crate::launch_attempt::Attempt::Abandoned
        | crate::launch_attempt::Attempt::Failed { .. } => {}
        crate::launch_attempt::Attempt::Started { session_id } => {
            if retired_successor.as_deref() != Some(session_id.as_str()) {
                bail!(
                    "respawn request `{request_id}` started successor `{session_id}`; resolve it instead of abandoning"
                );
            }
        }
        crate::launch_attempt::Attempt::Pending { .. } => bail!(
            "a wrapper for respawn request `{request_id}` may still be starting under `{launch_token}`; refusing to abandon"
        ),
    }
    // re-read after the fence: a fresh `Abandoned`/`Failed` receipt
    // short-circuits token lookup, so a retired-before record is verified by
    // direct load instead of trusting the short-circuit.
    match published_successor()? {
        Some(child) => {
            if retired_successor.as_deref() != Some(child.id.as_str())
                || !is_terminal_unconfirmed_successor(&operation, &launch_token, &child)?
            {
                return Err(refuse_successor(child));
            }
        }
        None => {
            if let Some(id) = retired_successor.clone() {
                match session::load_record(&id) {
                    Ok(current) => {
                        if current.id != id
                            || !is_terminal_unconfirmed_successor(
                                &operation,
                                &launch_token,
                                &current,
                            )?
                        {
                            return Err(refuse_successor(current));
                        }
                    }
                    Err(error) if error.downcast_ref::<session::SessionNotFound>().is_some() => {}
                    Err(error) => {
                        return Err(error).context(format!(
                            "re-read retired successor `{id}` after fencing `{launch_token}`; refusing to abandon"
                        ));
                    }
                }
            }
        }
    }
    if session::is_record_live(record) || crate::process_env::session_has_live_process(&record.id) {
        bail!(
            "session `{}` is still live; stop it before abandoning its respawn request",
            record.id
        );
    }
    let native = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|native| !native.is_empty());
    let markers: Vec<&[u8]> = std::iter::once(launch_token.as_bytes())
        .chain(native.map(str::as_bytes))
        .collect();
    let this_pid = std::process::id();
    for pid in process_census().context("list this user's processes; refusing to abandon")? {
        if pid != this_pid {
            refuse_possible_producer(pid, record, &markers)?;
        }
    }
    operation.abandoned = Some(RespawnAbandonment {
        actor: crate::events::ActionActor::from(actor),
        at_ms: session::now_ms(),
        reason,
        successor: retired_successor,
    });
    write_respawn_operation(&path, &operation)?;
    Ok(result(true))
}

/// Whether a published successor can never act again, so retiring its
/// unconfirmed request is safe. The launch must never have confirmed (a
/// settled launch keeps its successor resolvable, never abandoned), the
/// record must carry this request's token on this machine, and it must be
/// finished, exited, socket-dead, with no live agent or wrapper pid.
/// Anything else — live, remote, token-mismatched, or confirmed — is not
/// terminal, and abandonment still refuses on it.
fn is_terminal_unconfirmed_successor(
    operation: &RespawnOperation,
    launch_token: &str,
    child: &SessionRecord,
) -> Result<bool> {
    if operation.result.is_some() {
        return Ok(false);
    }
    if child.launch_token.as_deref() != Some(launch_token) {
        return Ok(false);
    }
    if child.state != crate::state::State::Exited || child.finished_at_ms.is_none() {
        return Ok(false);
    }
    let machine = crate::machine::this_machine_id()
        .context("terminal successor check needs local machine identity")?;
    if child.machine_id.as_deref() != Some(machine.as_str()) {
        return Ok(false);
    }
    if session::is_record_live_fresh(child) {
        return Ok(false);
    }
    if session::pid_is_live(child.pid) || child.wrapper_pid.is_some_and(session::pid_is_live) {
        return Ok(false);
    }
    Ok(true)
}

fn cancel_marker_path(operations_dir: &std::path::Path, identity: &str) -> std::path::PathBuf {
    operations_dir.join(format!("cancel-{identity}.json"))
}

/// withdraw a respawn whose executor still holds its locks. the successor
/// token is fenced first so no wrapper can start under it, then a marker tells
/// the executor to stop before it records `MayLaunch`. a launch that already
/// began cannot be withdrawn and stays the executor's to settle.
fn queue_cancel(
    record: &SessionRecord,
    request_id: &str,
    reason: &str,
    launch_token: &str,
    operations_dir: &std::path::Path,
    identity: &str,
    actor: &crate::authorization::Actor,
) -> Result<RespawnAbandonResult> {
    if let Ok(bytes) = std::fs::read(operations_dir.join(format!("{identity}.json"))) {
        let operation: RespawnOperation = serde_json::from_slice(&bytes)?;
        if operation.target_machine.is_some() {
            bail!(
                "the target may still launch this cross-machine replacement; retry the original request"
            );
        }
    }
    match crate::launch_attempt::settle(launch_token, Duration::ZERO)? {
        crate::launch_attempt::Attempt::Abandoned
        | crate::launch_attempt::Attempt::Failed { .. } => {}
        crate::launch_attempt::Attempt::Started { session_id } => bail!(
            "respawn request `{request_id}` started successor `{session_id}`; resolve it instead of cancelling"
        ),
        crate::launch_attempt::Attempt::Pending { .. } => bail!(
            "respawn request `{request_id}` already began launching under `{launch_token}`; it is still running, read `tm show {request_id}` for its outcome"
        ),
    }
    let marker = RespawnAbandonment {
        actor: crate::events::ActionActor::from(actor),
        at_ms: session::now_ms(),
        reason: reason.to_string(),
        successor: None,
    };
    crate::paths::atomic_write_private(
        &cancel_marker_path(operations_dir, identity),
        &serde_json::to_vec(&marker)?,
    )?;
    Ok(RespawnAbandonResult {
        predecessor: record.id.clone(),
        request_id: request_id.to_string(),
        launch_token: launch_token.to_string(),
        abandoned_now: false,
        queued: true,
    })
}

/// one process of the abandonment scan, which covers every pid the kernel lists for our effective uid. a producer of this request or thread carries the successor token or native thread id in its argv, the predecessor's id in `TM_SESSION`, or is a recorded pid of the predecessor. a process is passed over only when its identity was read and shows it gone, defunct or owned by another user; an unreadable one refuses, since a denial (EPERM can come from a MAC policy before any uid comparison) is not evidence it is unrelated.
fn refuse_possible_producer(pid: u32, record: &SessionRecord, markers: &[&[u8]]) -> Result<()> {
    if process_is_provably_unrelated(pid).with_context(|| {
        format!(
            "cannot read the identity of process {pid}; it may be this request's successor or the session's native thread, so the request is not abandoned"
        )
    })? {
        return Ok(());
    }
    let arguments = match crate::process_env::process_arguments(pid) {
        Ok(arguments) => arguments,
        // a process that exited after the identity read above fails this read
        // (macOS answers EINVAL for a pid that no longer exists, or hands back
        // a torn argument area): a fresh identity read that proves it gone
        // clears it. one that still shows a live process keeps the refusal.
        Err(_) if matches!(process_is_provably_unrelated(pid), Ok(true)) => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "cannot read the arguments of live process {pid}; it may be this request's successor or the session's native thread, so the request is not abandoned"
                )
            });
        }
    };
    if let Some(marker) = markers.iter().find(|marker| {
        arguments.iter().any(|argument| {
            argument
                .windows(marker.len())
                .any(|window| window == **marker)
        })
    }) {
        bail!(
            "live process {pid} carries `{}`; it may be this request's successor or the session's native thread, so the request is not abandoned",
            String::from_utf8_lossy(marker)
        );
    }
    if crate::process_env::process_env_value(pid, b"TM_SESSION").as_deref()
        == Some(record.id.as_str())
    {
        bail!(
            "live process {pid} belongs to session `{}`; the request is not abandoned",
            record.id
        );
    }
    // a recorded pid whose environment is withheld is only cleared by a start
    // after the session ended, which proves the number was recycled.
    if (pid == record.pid || record.wrapper_pid == Some(pid))
        && !started_after_exit(pid, record.exited_at_ms)
    {
        bail!(
            "recorded process {pid} of session `{}` is live and not proven recycled; the request is not abandoned",
            record.id
        );
    }
    Ok(())
}

/// true only from a positive read: the pid no longer exists, its record says
/// zombie, or its effective uid is no longer ours. a refused or
/// failed read is an error. a missing BSD record alone is not absence: a
/// zombie and a just-forked process both lack one, so only `ESRCH` from the
/// pid itself, or `ps` showing it defunct, clears it.
#[cfg(target_os = "macos")]
fn process_is_provably_unrelated(pid: u32) -> std::io::Result<bool> {
    // whether the pid still answers a signal-0 probe; only ESRCH says it is gone.
    let answers = || -> std::io::Result<bool> {
        if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error)
        }
    };
    Ok(match session::read_proc_bsdinfo(pid)? {
        None => {
            if answers()? {
                // proc_pidinfo answers ESRCH for some zombies; the kernel
                // state `ps` reports is the positive read that clears one.
                let rows = crate::process_hygiene::scan_ps().map_err(std::io::Error::other)?;
                if rows.iter().any(|row| row.pid == pid && row.zombie) {
                    return Ok(true);
                }
                // a zombie reaped while ps ran has no row either, which proves
                // nothing alone (a just-forked process may lack one too): only
                // a fresh ESRCH from the pid itself shows it is gone.
                if rows.iter().any(|row| row.pid == pid) || answers()? {
                    return Err(std::io::Error::other(
                        "process exists without a BSD record and ps does not show it defunct",
                    ));
                }
            }
            true
        }
        Some(info) => info.pbi_status == libc::SZOMB || info.pbi_uid != unsafe { libc::geteuid() },
    })
}

// the list already matched our effective uid from `/proc/<pid>/status`; the
// directory owner is not that uid (a non-dumpable process shows root), so
// only a vanished pid is cleared here.
#[cfg(not(target_os = "macos"))]
fn process_is_provably_unrelated(pid: u32) -> std::io::Result<bool> {
    match std::fs::metadata(format!("/proc/{pid}")) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "macos")]
fn started_after_exit(pid: u32, exited_at_ms: Option<u64>) -> bool {
    matches!(
        (crate::windows::process_started_ms(pid), exited_at_ms),
        (Some(started), Some(exited)) if started > exited
    )
}

// linux start identity is ticks since boot, not comparable to an exit time.
#[cfg(not(target_os = "macos"))]
fn started_after_exit(_pid: u32, _exited_at_ms: Option<u64>) -> bool {
    false
}

/// how long a distinct request waits for the same predecessor.
const PREDECESSOR_LOCK_WAIT: Duration = Duration::from_secs(60);

fn acquire_predecessor_lock(
    path: &std::path::Path,
    predecessor: &str,
    request_lock: &std::path::Path,
) -> Result<crate::session_id::FileLock> {
    use crate::session_id::FileLock;

    let deadline = std::time::Instant::now() + PREDECESSOR_LOCK_WAIT;
    loop {
        if let Some(lock) = FileLock::try_acquire(path)? {
            return Ok(lock);
        }
        // a retry of this request reads its existing outcome once the executor exits.
        if request_lock.try_exists()? && FileLock::try_acquire(request_lock)?.is_none() {
            return FileLock::acquire(path);
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "another respawn of `{predecessor}` is still preparing its launch and holds its predecessor lock; this request launched nothing, retry once that one settles (`tm show` its request id)"
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub(crate) fn respawn_record_on_daemon(
    record: &SessionRecord,
    request: RespawnDaemonRequest,
    actor: &crate::authorization::Actor,
) -> Result<RespawnResult> {
    respawn_with_placement(record, request, actor, RespawnPlacement::Local)
}

pub(crate) enum RespawnPlacement<'a> {
    Local,
    Source {
        launch: &'a dyn Fn(&RespawnDaemonRequest) -> Result<RespawnResult>,
        finish: &'a FinishRemoteReplacement<'a>,
    },
    Candidate {
        brief: Option<String>,
    },
}

pub(crate) fn respawn_with_placement(
    record: &SessionRecord,
    mut request: RespawnDaemonRequest,
    actor: &crate::authorization::Actor,
    placement: RespawnPlacement<'_>,
) -> Result<RespawnResult> {
    let candidate = matches!(placement, RespawnPlacement::Candidate { .. });
    let remote = matches!(placement, RespawnPlacement::Source { .. });
    // record-only checks before any receipt exists: the volume-touching check
    // runs after the intent receipt is persisted, bounded, so a stalled volume
    // still leaves a request the caller can read instead of a CLI timeout with
    // nothing recorded.
    validate_respawnable_pre_receipt(record)?;
    if request.resume && request.idle {
        bail!("--resume keeps the conversation and injects nothing already; drop --idle");
    }
    if request.resume && request.worktree.is_some() {
        bail!("resume into an existing managed worktree with --cwd");
    }
    if request.resume && !request.who.is_empty() {
        bail!("--who starts a fresh conversation");
    }
    if request.stop_first && (!request.resume || request.cwd.is_none()) {
        bail!("--stop-first requires --resume --cwd");
    }
    if request.cwd.is_some() && request.resume_mode.is_some() {
        bail!("workspace relocation requires native resume or a fresh replacement");
    }
    if request.handoff.is_some() && (request.resume || request.prompt_override.is_some()) {
        bail!("handoff requires a fresh respawn without a prompt override");
    }
    // every carrier and every replay uses the caller's current authority.
    authorize_succession(record, actor)?;
    if !request.resume {
        crate::authorization::refuse_finished_relaunch(record, actor.kind.is_human())?;
    }
    if request.resume_mode.is_some() && !request.resume {
        bail!("resume_mode requires resume");
    }
    if let Some(event_seq) = request.fork_before.take() {
        anyhow::ensure!(
            request.resume && request.resume_mode.is_none() && request.cwd.is_none() && !remote,
            "a fork carries on the conversation in its own folder and machine"
        );
        let request_id = request
            .request_id
            .get_or_insert_with(session::mint_launch_token)
            .clone();
        let take_over = !std::mem::replace(&mut request.keep_original, true);
        request.return_early = !take_over;
        let fork = crate::session_fork::fork_before(record, event_seq, &request_id)?;
        let mut result = respawn_with_placement(&fork, request, actor, placement)?;
        result.old_id = Some(record.id.clone());
        if take_over {
            if let Some(parent) = &record.parent_id {
                reparent_child(&result.new_id, parent)?;
            }
            let (_, path) = operation_key(&record.id, &request_id)?;
            let creator = crate::events::ActionActor::from(actor);
            let mut operation = RespawnOperation::new(&record.id, request_id, creator);
            operation.result = Some(result.clone());
            write_respawn_operation(&path, &operation)?;
            complete_succession(record, &result, &mut operation, &path, actor)?;
        }
        return Ok(result);
    }
    if request.resume_mode == Some(ResumeMode::Check) {
        crate::hooks::resume::ResumeDecision::evaluate(record, actor)?;
        return Ok(RespawnResult {
            resume_check: Some(check_resume(record, request.account.as_deref())?),
            old_id: Some(record.id.clone()),
            new_id: record.id.clone(),
            resumed: false,
            brief_resent: false,
        });
    }
    if request
        .agent
        .as_ref()
        .is_some_and(|agent| Some(agent) != record.agent.as_ref())
    {
        crate::authorization::enforce(
            actor,
            crate::authorization::Action::SessionPermissionWrite,
            &crate::authorization::Resource::local_session_record(
                record,
                crate::machine::this_machine_id(),
            ),
            session::now_ms(),
        )
        .map_err(|decision| anyhow::anyhow!(decision.reason))?;
    }
    if let Some(slug) = request.launch.slug.as_mut() {
        let normalized = crate::title::slugify_explicit(slug)
            .context("replacement name must contain letters or digits")?;
        crate::names::validate_explicit_slug(&normalized)?;
        *slug = normalized;
    }
    if request
        .target_machine
        .as_deref()
        .is_some_and(|target| record.machine_id.as_deref() != Some(target))
        && (!remote || request.resume || request.reboot_boot_ms.is_some())
    {
        bail!("cross-machine replacement requires a fresh worker launch");
    }
    let request_id = match request.request_id.as_deref() {
        Some(id) if id.is_empty() || id.len() > 200 || id.bytes().any(|byte| byte < 0x20) => {
            bail!("invalid respawn request id");
        }
        Some(id) => id.to_string(),
        // old callers are still accepted, but cannot correlate their retries.
        None => session::mint_launch_token(),
    };
    request.request_id = Some(request_id.clone());
    let (identity, path) = operation_key(&record.id, &request_id)?;
    let launch_token = format!("respawn-{identity}");
    // one lock per predecessor, always taken before the request lock: two
    // different request ids (a manual respawn and quota healing) for the same
    // predecessor serialize here instead of forking two successors.
    let operations_dir = path.parent().context("respawn receipt has no directory")?;
    let predecessor_identity = crate::federation::sha256_hex(record.id.as_bytes());
    let request_lock = path.with_extension("lock");
    let mut laps = crate::commands::spawn::Laps::new("respawn request", Some(&record.id));
    let _predecessor_lock = acquire_predecessor_lock(
        &operations_dir.join(format!("predecessor-{predecessor_identity}.lock")),
        &record.id,
        &request_lock,
    )?;
    laps.lap("predecessor_lock");
    // the record was read before this request waited behind an earlier one. a
    // resume of an ended session that finds it running again has nothing left
    // to do: relaunching would stop the session the first request just started.
    if request.resume
        && request.reboot_boot_ms.is_none()
        && request.cwd.is_none()
        && !path.try_exists()?
        && record.state == crate::state::State::Exited
        && let Ok(current) = session::load_record_readonly(&record.id)
        && current.state != crate::state::State::Exited
        && current.started_at_ms != record.started_at_ms
        && session::is_record_live_fresh(&current)
    {
        return Ok(RespawnResult {
            resume_check: None,
            old_id: Some(record.id.clone()),
            new_id: record.id.clone(),
            resumed: true,
            brief_resent: false,
        });
    }
    let _reboot_adoption_guard = if request.reboot_boot_ms.is_some() && !request.resume {
        let path = crate::paths::state_dir()?
            .join("adoption-locks")
            .join(format!(
                "{}.lock",
                crate::federation::sha256_hex(record.id.as_bytes())
            ));
        Some(
            crate::session_id::FileLock::try_acquire(&path)?
                .context("session is already being adopted")?,
        )
    } else {
        None
    };
    let reboot_record = if let Some(boot_ms) = request.reboot_boot_ms {
        let snapshot = crate::reboot_recovery::snapshot()?;
        if snapshot.os_boot_ms != boot_ms {
            bail!("reboot inventory changed before restoration");
        }
        let mut fresh = session::load_record_readonly(&record.id)?;
        session::enrich_derived_from_events(&mut fresh);
        if fresh.started_at_ms != record.started_at_ms {
            bail!("session was restarted before restoration");
        }
        let action = crate::reboot_recovery::action(&snapshot, &fresh)?;
        if (action == crate::reboot_recovery::RebootAction::Resume) != request.resume
            || (action == crate::reboot_recovery::RebootAction::ReplaceIdle) != request.idle
        {
            bail!("session state changed before restoration");
        }
        if request.resume {
            request.prompt_override = if crate::reboot_recovery::awaiting_answer(&snapshot, &fresh)?
            {
                None
            } else {
                crate::commands::resume::interrupted_work_prompt(&fresh)
            };
        }
        authorize_succession(&fresh, actor)?;
        Some(fresh)
    } else {
        None
    };
    let record = reboot_record.as_ref().unwrap_or(record);
    // acquire once, on the caller's blocking worker, across intent and launch.
    let _lock = crate::session_id::FileLock::acquire(&request_lock)?;
    laps.lap("request_lock");
    let mut receipt_laps = crate::commands::spawn::Laps::new("respawn receipt", Some(&record.id));
    let fingerprint = request.fingerprint()?;
    let operation = match std::fs::read(&path) {
        Ok(bytes) => {
            let mut operation: RespawnOperation = serde_json::from_slice(&bytes)
                .context("unreadable respawn receipt; refusing another launch")?;
            // a tombstone for a request that never arrived has no fingerprint
            // to compare; it refuses whatever delayed copy shows up.
            if operation.predecessor == record.id
                && operation.request_id == request_id
                && operation.fingerprint.is_empty()
                && let Some(abandonment) = &operation.abandoned
            {
                bail!(
                    "{}; respawn with a new request",
                    abandonment.describe(&request_id)
                );
            }
            if operation.predecessor != record.id
                || operation.request_id != request_id
                || operation.fingerprint != fingerprint
            {
                bail!("respawn request id was already used with a different request");
            }
            if let Some(abandonment) = &operation.abandoned {
                bail!(
                    "{}; respawn with a new request",
                    abandonment.describe(&request_id)
                );
            }
            if let Some(result) = operation.result.clone() {
                if operation.custody_confirmed_at_ms.is_none() {
                    complete_placed_succession(
                        record,
                        &result,
                        &mut operation,
                        &path,
                        actor,
                        &placement,
                    )?;
                }
                restore_stopped_children(&operation, actor)
                    .context("session was restored but child restoration failed")?;
                return Ok(result);
            }
            if let Some(error) = &operation.error {
                bail!("previous respawn failed: {error}");
            }
            if let Some(abandonment) = &operation.abandoned {
                bail!(
                    "{}; respawn with a new request",
                    abandonment.describe(&request_id)
                );
            }
            if operation.launch_phase == Some(RespawnLaunchPhase::Intent) || remote {
                // the dead executor never reached `MayLaunch`, so the same request
                // launches from its own receipt; the locks above keep it single.
                operation
            } else {
                // a pending operation can only continue an already published child.
                // missing or archived records never authorize a second fork.
                let mut operation = operation;
                operation
                    .recover_launch(record, &identity)
                    .context("respawn outcome unresolved; refusing another launch")?;
                let mut result = operation
                    .result
                    .clone()
                    .context("missing recovered result")?;
                result.resumed = request.resume;
                result.brief_resent = !request.resume
                    && (result.brief_resent
                        || request.handoff.is_some()
                        || request.prompt_override.is_some());
                operation.confirm_launch(&result, None);
                write_respawn_operation(&path, &operation)?;
                complete_placed_succession(
                    record,
                    &result,
                    &mut operation,
                    &path,
                    actor,
                    &placement,
                )?;
                restore_stopped_children(&operation, actor)
                    .context("session was restored but child restoration failed")?;
                return Ok(result);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            receipt_laps.lap("receipt_read");
            if !request.resume {
                let current = if candidate {
                    record.clone()
                } else {
                    session::load_record_readonly(&record.id)?
                };
                refuse_live_canonical_successor(operations_dir, &current, &launch_token, actor)?;
            }
            receipt_laps.lap("rival_scan");
            let custody_before_launch = (!request.resume && !remote && !candidate)
                .then(|| crate::worktree_lifecycle::SuccessorCustody::capture(record))
                .transpose()?;
            receipt_laps.lap("custody_capture");
            RespawnOperation {
                fingerprint,
                account_authority: request.account_authority.clone(),
                target_machine: request.target_machine.clone().filter(|_| remote),
                predecessor_started_at_ms: Some(record.started_at_ms),
                custody_before_launch,
                // a fresh normal replacement stages its composed prompt; an
                // explicit --idle start keeps it staged for the first send.
                staged_first_prompt: !request.resume && !request.idle,
                renamed_successor: request
                    .slug
                    .as_deref()
                    .is_some_and(|slug| Some(slug) != record.slug.as_deref()),
                launch_phase: Some(RespawnLaunchPhase::Intent),
                ..RespawnOperation::new(
                    &record.id,
                    request_id,
                    crate::events::ActionActor::from(actor),
                )
            }
        }
        Err(error) => return Err(error).context("read respawn receipt; refusing another launch"),
    };
    receipt_laps.lap("operation");
    write_respawn_operation(&path, &operation)?;
    receipt_laps.lap("durable_write");
    drop(receipt_laps);
    laps.lap("receipt");
    let mut operation = operation;
    if request.resume
        && actor.kind.is_human()
        && operation.stopped_children.is_none()
        && !session::is_record_live_fresh(record)
    {
        operation.stopped_children = Some(stopped_children(record)?);
        write_respawn_operation(&path, &operation)?;
    }
    let operation = std::cell::RefCell::new(operation);
    let attempt = std::cell::RefCell::new(None);
    let mark_may_launch_attempted = std::cell::Cell::new(false);
    let reboot_boot_ms = request.reboot_boot_ms;
    let expected_reboot_resume = request.resume;
    // every fork entry calls this first; a failed write aborts that launch and
    // the attempt still counts, so the phase stays unknown rather than prelaunch.
    let mark_may_launch = || -> Result<()> {
        if !candidate && !expected_reboot_resume {
            crate::authorization::refuse_finished_relaunch(
                &session::load_record_readonly(&record.id)?,
                actor.kind.is_human(),
            )?;
        }
        if let Some(boot_ms) = reboot_boot_ms {
            let snapshot = crate::reboot_recovery::snapshot()?;
            let fresh = session::load_record_readonly(&record.id)?;
            if snapshot.os_boot_ms != boot_ms || fresh.started_at_ms != record.started_at_ms {
                bail!("reboot session changed before launch");
            }
            let action = crate::reboot_recovery::recheck(&snapshot, &fresh)?;
            if (action == crate::reboot_recovery::RebootAction::Resume) != expected_reboot_resume {
                bail!("reboot session state changed before launch");
            }
        }
        // a cancellation queued while this executor held the locks.
        if let Ok(bytes) = std::fs::read(cancel_marker_path(operations_dir, &identity)) {
            let why = serde_json::from_slice::<RespawnAbandonment>(&bytes)
                .map(|cancel| cancel.reason)
                .unwrap_or_default();
            bail!(
                "respawn request `{}` was cancelled before launch: {why}",
                operation.borrow().request_id
            );
        }
        mark_may_launch_attempted.set(true);
        let mut operation = operation.borrow_mut();
        operation.launch_phase = Some(RespawnLaunchPhase::MayLaunch);
        write_respawn_operation(&path, &operation)?;
        // both spawn paths bypass the HTTP spawn handler that normally owns
        // this guard. register before either can fork a wrapper.
        if !remote {
            let pending = crate::launch_attempt::begin(&launch_token)?;
            pending.attribute(actor, "respawn", Some(&record.id))?;
            *attempt.borrow_mut() = Some(pending);
        }
        Ok(())
    };
    let preserve_desired = request.reboot_boot_ms.is_some();
    let result = match &placement {
        RespawnPlacement::Source { launch, .. } => {
            mark_may_launch().and_then(|()| launch(&request))
        }
        _ => {
            let brief = match &placement {
                RespawnPlacement::Candidate { brief } => Some(brief.as_deref()),
                _ => None,
            };
            respawn_record_unlocked(
                record,
                request,
                actor,
                &launch_token,
                &mark_may_launch,
                preserve_desired,
                brief,
            )
        }
    };
    laps.lap("launch");
    if let Some(attempt) = attempt.into_inner() {
        attempt.finish(
            &result
                .as_ref()
                .map(|result| result.new_id.clone())
                .map_err(|error| anyhow::anyhow!("{error:#}")),
        );
    }
    let mut operation = operation.into_inner();
    match &result {
        Ok(result) => operation.confirm_launch(result, None),
        Err(error) => {
            if !remote || error.is::<crate::session_move::ReplacementRefused>() {
                operation.error = Some(format!("{error:#}"));
            }
            if !mark_may_launch_attempted.get()
                || error.is::<crate::session_move::ReplacementRefused>()
            {
                operation.launch_phase = Some(RespawnLaunchPhase::Prelaunch);
            } else if matches!(
                crate::launch_attempt::peek(&launch_token),
                Ok(Some(crate::launch_attempt::Attempt::Failed { .. }))
            ) {
                // finish leaves a live registered wrapper pending. only its
                // terminal receipt proves a returned error cannot start later.
                operation.launch_phase = Some(RespawnLaunchPhase::Failed);
            }
        }
    }
    write_respawn_operation(&path, &operation)
        .context("persist respawn outcome; retry only the same request id")?;
    if operation.custody_before_launch.is_some()
        && let Ok(result) = &result
    {
        let child = session::find_by_launch_token(&launch_token)?
            .context("confirmed respawn successor record is unavailable")?;
        if child.id != result.new_id
            || child.machine_id != record.machine_id
            || child.launch_token.as_deref() != Some(launch_token.as_str())
        {
            bail!("confirmed respawn successor generation does not match its result");
        }
        operation.confirm_launch(
            result,
            Some(crate::git_operations::AdoptionSession::read(&child)?),
        );
        write_respawn_operation(&path, &operation)?;
    }
    if candidate {
        return result;
    }
    if let Ok(result) = &result
        && result.new_id != record.id
    {
        // retain the confirmed launch even if custody needs explicit repair.
        // the caller can disappear before it receives any acknowledgement.
        let finished =
            complete_placed_succession(record, result, &mut operation, &path, actor, &placement);
        match finished {
            Ok(()) => {}
            Err(error) => {
                // the candidate keeps its staged prompt and adopted custody so
                // the same receipt can finish this transition on replay.
                if crate::succession::is_committed(&record.id, &result.new_id) {
                    return Err(error.context("succession committed; repair this transition instead of launching another successor"));
                }
                return Err(error.context(format!(
                    "successor `{}` remains staged; original `{}` is still current",
                    result.new_id, record.id
                )));
            }
        }
    } else if let Ok(result) = &result {
        // native resumes reuse their physical id.
        finish_succession(
            record,
            result,
            &operation,
            actor,
            false,
        )
        .with_context(|| {
            format!(
                "successor {} is launched; record its succession with `tm session respawn {} --settle-request {}`",
                result.new_id, record.id, operation.request_id
            )
        })?;
        operation.custody_confirmed_at_ms = Some(session::now_ms());
        write_respawn_operation(&path, &operation)?;
    }
    if result.is_ok() {
        restore_stopped_children(&operation, actor)
            .context("session was restored but child restoration failed")?;
    }
    result
}

/// a different request for a predecessor that already has a live replacement
/// refuses instead of launching another. an unreadable receipt refuses too,
/// since it may hide a live successor. this runs only when no receipt records
/// this request, so replaying an existing request still returns its result.
fn refuse_live_canonical_successor(
    operations_dir: &std::path::Path,
    record: &SessionRecord,
    launch_token: &str,
    actor: &crate::authorization::Actor,
) -> Result<()> {
    // a committed link is the agent's identity: a new request belongs to the
    // current run it names, never to a second successor of this one.
    if let Some(successor) = record
        .successor_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        bail!(
            "session `{}` already handed off to `{successor}`; respawn the current run with `tm session respawn {successor}` instead of branching one agent into two live successors",
            record.id
        );
    }
    match recorded_replacement(operations_dir, record, Some(launch_token), false)? {
        Some(successor) => {
            if retire_unstarted_candidate(operations_dir, record, &successor, actor)? {
                return refuse_live_canonical_successor(
                    operations_dir,
                    record,
                    launch_token,
                    actor,
                );
            }
            bail!(
                "session `{}` already has an unended replacement `{successor}`; refusing a second successor",
                record.id
            )
        }
        None => Ok(()),
    }
}

fn retire_unstarted_candidate(
    operations_dir: &std::path::Path,
    predecessor: &SessionRecord,
    id: &str,
    actor: &crate::authorization::Actor,
) -> Result<bool> {
    retire_unstarted_candidate_with(operations_dir, predecessor, id, actor, || {
        crate::commands::control_verbs::stop_with_actor_preserve_children(
            id,
            &crate::events::ActionActor::from(actor),
            Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
        )
    })
}

fn retire_unstarted_candidate_with(
    operations_dir: &std::path::Path,
    predecessor: &SessionRecord,
    id: &str,
    actor: &crate::authorization::Actor,
    stop: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let child = session::load_record(id)?;
    let Some(identity) = child
        .launch_token
        .as_deref()
        .and_then(|token| token.strip_prefix("respawn-"))
    else {
        return Ok(false);
    };
    let path = operations_dir.join(format!("{identity}.json"));
    let _lock = crate::session_id::FileLock::acquire(&path.with_extension("lock"))?;
    let mut operation: RespawnOperation = serde_json::from_slice(&std::fs::read(&path)?)?;
    let machine = crate::machine::this_machine_id().context("resolve local machine")?;
    let pending = crate::paths::pending_context_path(id)?;
    let current = session::load_record(&predecessor.id)?;
    if operation.predecessor != predecessor.id
        || operation.predecessor_started_at_ms != Some(predecessor.started_at_ms)
        || current.started_at_ms != predecessor.started_at_ms
        || current.successor_id.is_some()
        || current.machine_id.as_deref() != Some(machine.as_str())
        || !session::is_record_live_fresh(&current)
        || operation.result.as_ref().is_none_or(|result| {
            result.new_id != id || result.old_id.as_deref() != Some(predecessor.id.as_str())
        })
        || operation.abandoned.is_some()
        || operation.custody_confirmed_at_ms.is_some()
        || !operation.staged_first_prompt
        || operation.successor_generation.as_ref()
            != Some(&crate::git_operations::AdoptionSession::read(&child)?)
        || child.machine_id.as_deref() != Some(machine.as_str())
        || crate::succession::is_committed(&predecessor.id, id)
        || !pending.try_exists()?
        || pending.with_extension("respawn-first").try_exists()?
    {
        return Ok(false);
    }
    let events = crate::events::read_all_required(std::path::Path::new(&child.events_path))?;
    if events.iter().any(|event| {
        matches!(
            event,
            crate::events::Event::TurnStart { .. }
                | crate::events::Event::Activity {
                    activity: crate::activity::Activity::UserMessage { .. },
                    ..
                }
        )
    }) || !live_children(id)?.is_empty()
    {
        return Ok(false);
    }
    let custody = crate::worktree_lifecycle::SuccessorCustody::verify(
        std::slice::from_ref(&child),
        &predecessor.id,
    )?;
    custody.revalidate(std::slice::from_ref(&child), &predecessor.id)?;
    crate::authorization::enforce(
        actor,
        crate::authorization::Action::SessionStop,
        &crate::authorization::Resource::local_session_record(&child, Some(machine)),
        session::now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!(decision.reason))?;
    stop()?;
    wait_for_retirement(id)?;
    let ended = session::load_record(id)?;
    restore_predecessor_tasks(predecessor, &ended)?;
    anyhow::ensure!(
        crate::tasks::active_ownership_for_session(session::relaunch_cwd(&ended), id)?.is_empty()
            && live_children(id)?.is_empty(),
        "unstarted candidate still has task or child obligations"
    );
    custody.revalidate(std::slice::from_ref(&ended), &predecessor.id)?;
    operation.abandoned = Some(RespawnAbandonment {
        actor: crate::events::ActionActor::from(actor),
        at_ms: session::now_ms(),
        reason: "superseded before its first prompt".into(),
        successor: Some(id.to_owned()),
    });
    write_respawn_operation(&path, &operation)?;
    Ok(true)
}

/// Whether a receipt shows an unsettled respawn from `predecessor` to
/// `successor` (to any successor when `None`), including the interval before
/// its id is recorded. The agent reconciler must evaluate both states in one
/// receipt read: the result can be written between two scans while custody is
/// still moving.
pub(crate) fn succession_in_flight(predecessor: &str, successor: Option<&str>) -> bool {
    unsettled_respawn(predecessor, |operation| match operation.result.as_ref() {
        Some(result) => successor.is_none_or(|successor| result.new_id == successor),
        None => {
            operation.error.is_none()
                && operation.launch_phase == Some(RespawnLaunchPhase::MayLaunch)
        }
    })
}

/// A fresh candidate must not accept input until its successor link commits.
pub(crate) fn staged_candidate_pending(record: &SessionRecord) -> Result<bool> {
    let Some(identity) = record
        .launch_token
        .as_deref()
        .and_then(|token| token.strip_prefix("respawn-"))
    else {
        return Ok(false);
    };
    let path = crate::paths::state_dir()?
        .join("respawn-operations")
        .join(format!("{identity}.json"));
    let operation: RespawnOperation =
        serde_json::from_slice(&std::fs::read(path).context("read staged successor receipt")?)?;
    Ok(operation.predecessor != record.id
        && operation.custody_confirmed_at_ms.is_none()
        && !crate::succession::is_committed(&operation.predecessor, &record.id))
}

/// Where a staged successor's custody settles: the predecessor and request id
/// whose exact receipt still owns the transition. `None` when the record is
/// not a staged candidate, its receipt is unreadable, abandoned, already
/// settled, or already committed. Callers use this to point at the supported
/// repair (`tm session respawn <predecessor> --settle-request <id>`) instead of
/// sending to the staged successor, which holds input until its link commits.
pub(crate) fn staged_settlement_hint(record: &SessionRecord) -> Option<(String, String)> {
    let identity = record.launch_token.as_deref()?.strip_prefix("respawn-")?;
    let path = crate::paths::state_dir()
        .ok()?
        .join("respawn-operations")
        .join(format!("{identity}.json"));
    let bytes = std::fs::read(path).ok()?;
    let operation: RespawnOperation = serde_json::from_slice(&bytes).ok()?;
    if operation.predecessor == record.id
        || operation.custody_confirmed_at_ms.is_some()
        || operation.abandoned.is_some()
        || crate::succession::is_committed(&operation.predecessor, &record.id)
    {
        return None;
    }
    if operation.predecessor.trim().is_empty() || operation.request_id.trim().is_empty() {
        return None;
    }
    Some((operation.predecessor, operation.request_id))
}

/// Whether a respawn executor is replacing `predecessor` right now. A resume
/// stops the old run before the successor binds its control socket, and in
/// that gap the predecessor's stored credential still verifies while its socket is down:
/// that is a handover, not a revocation, so bearer checks answer retryable
/// instead of invalid. Only a live executor bridges: the predecessor lock is
/// held across intent and launch, so a receipt whose executor died, errored,
/// was abandoned, or already confirmed custody never bridges.
pub(crate) fn successor_handover_in_flight(predecessor: &str) -> bool {
    predecessor_executor_running(predecessor)
        && unsettled_respawn(predecessor, |operation| operation.error.is_none())
}

/// the executor holds this lock from intent until the successor's staged first
/// prompt is released, so its release is the moment a send reaches the successor
/// after its handoff.
pub(crate) fn predecessor_executor_running(predecessor: &str) -> bool {
    let Ok(dir) = crate::paths::state_dir().map(|root| root.join("respawn-operations")) else {
        return false;
    };
    let identity = crate::federation::sha256_hex(predecessor.as_bytes());
    matches!(
        crate::session_id::FileLock::try_acquire(&dir.join(format!("predecessor-{identity}.lock"))),
        Ok(None)
    )
}

/// Run `action` only while `predecessor` belongs to no respawn: no executor holds its lock and no receipt shows its custody unsettled. The lock stays held until `action` returns. `None` means a respawn owns the session until it settles. The reconciler decides a duplicate stop on one task and runs it on another; a respawn starting in between would see its predecessor and unadopted children stopped under it. One that began and returned in between leaves a staged successor with custody unconfirmed, so the receipt is read again under the lock, for any successor.
pub(crate) fn unless_succession_pending<T>(
    predecessor: &str,
    action: impl FnOnce() -> T,
) -> Result<Option<T>> {
    let dir = crate::paths::state_dir()?.join("respawn-operations");
    let identity = crate::federation::sha256_hex(predecessor.as_bytes());
    let Some(_lock) = crate::session_id::FileLock::try_acquire(
        &dir.join(format!("predecessor-{identity}.lock")),
    )?
    else {
        return Ok(None);
    };
    if succession_in_flight(predecessor, None) {
        return Ok(None);
    }
    Ok(Some(action()))
}

/// Whether an executor is replacing a session bound to `agent` right now. A
/// resume stops the old run before it launches the new one, and in that gap the
/// agent has no live holder: the reconciler launching its own would leave two.
/// The predecessor lock is held only while the executor runs, so a receipt
/// whose executor died never blocks a launch.
pub(crate) fn agent_respawn_in_flight(agent: &str) -> bool {
    let Ok(dir) = crate::paths::state_dir().map(|root| root.join("respawn-operations")) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            return false;
        }
        let Some(operation) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RespawnOperation>(&bytes).ok())
        else {
            return false;
        };
        let identity = crate::federation::sha256_hex(operation.predecessor.as_bytes());
        operation.result.is_none()
            && operation.error.is_none()
            && operation.abandoned.is_none()
            && session::load_record(&operation.predecessor)
                .is_ok_and(|record| record.agent.as_deref() == Some(agent))
            && matches!(
                crate::session_id::FileLock::try_acquire(
                    &dir.join(format!("predecessor-{identity}.lock"))
                ),
                Ok(None)
            )
    })
}

pub(crate) fn executors_in_flight() -> Result<bool> {
    let dir = crate::paths::state_dir()?.join("respawn-operations");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "lock")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("predecessor-"))
            && crate::session_id::FileLock::try_acquire(&path)?.is_none()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn unsettled_respawn(predecessor: &str, matches: impl Fn(&RespawnOperation) -> bool) -> bool {
    let Ok(dir) = crate::paths::state_dir().map(|root| root.join("respawn-operations")) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            return false;
        }
        std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RespawnOperation>(&bytes).ok())
            .is_some_and(|operation| {
                operation.predecessor == predecessor
                    && operation.abandoned.is_none()
                    && operation.custody_confirmed_at_ms.is_none()
                    && matches(&operation)
            })
    })
}

/// the unended replacement a respawn already made for `record`, if any. lane
/// healing asks before it continues or relaunches a refused session, so a
/// session its successor superseded is never revived beside it. an error means
/// a receipt could not rule a successor out.
pub(crate) fn unended_replacement_of(record: &SessionRecord) -> Result<Option<String>> {
    let operations_dir = crate::paths::state_dir()?.join("respawn-operations");
    recorded_replacement(&operations_dir, record, None, false)
}

pub(crate) fn resume_successor_of(record: &SessionRecord) -> Result<Option<String>> {
    if let Some(id) = record.successor_id.as_deref().filter(|id| !id.is_empty()) {
        return Ok(Some(id.to_owned()));
    }
    let operations_dir = crate::paths::state_dir()?.join("respawn-operations");
    recorded_replacement(&operations_dir, record, None, true)
}

pub(crate) fn settle_staged_replacement(record: &SessionRecord, successor: &str) -> Result<()> {
    let child = session::load_record(successor)?;
    let Some((predecessor, request_id)) = staged_settlement_hint(&child) else {
        if staged_candidate_pending(&child)? {
            bail!("staged replacement has no active settlement receipt");
        }
        return Ok(());
    };
    if predecessor != record.id {
        bail!("staged replacement belongs to a different predecessor");
    }
    let machine = crate::machine::this_machine_id().context("resolve this machine")?;
    let actor =
        crate::authorization::current_owned_session_actor(&record.id, &machine, session::now_ms())?;
    settle_request_on_daemon(record, RespawnSettleRequest { request_id }, &actor)?;
    Ok(())
}

/// recover published launches once the daemon can serve custody RPCs again.
pub(crate) fn recover_published_launches() -> Result<()> {
    let dir = crate::paths::state_dir()?.join("respawn-operations");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let recover = || -> Result<()> {
            let operation: RespawnOperation = serde_json::from_slice(&std::fs::read(&path)?)?;
            if operation.abandoned.is_some()
                || operation.error.is_some()
                || operation.custody_confirmed_at_ms.is_some()
            {
                return Ok(());
            }
            let record = session::load_record(&operation.predecessor)?;
            ensure_local(&record)?;
            let identity = crate::federation::sha256_hex(&serde_json::to_vec(&(
                &operation.predecessor,
                &operation.request_id,
            ))?);
            if path.file_stem().and_then(|stem| stem.to_str()) != Some(identity.as_str()) {
                bail!("respawn receipt does not match its request");
            }
            let predecessor = crate::federation::sha256_hex(record.id.as_bytes());
            let Some(predecessor_lock) = crate::session_id::FileLock::try_acquire(
                &dir.join(format!("predecessor-{predecessor}.lock")),
            )?
            else {
                return Ok(());
            };
            let Some(request_lock) =
                crate::session_id::FileLock::try_acquire(&path.with_extension("lock"))?
            else {
                return Ok(());
            };
            let mut operation: RespawnOperation = serde_json::from_slice(&std::fs::read(&path)?)?;
            if operation.result.is_none() {
                operation.recover_launch(&record, &identity)?;
                write_respawn_operation(&path, &operation)?;
            }
            let successor = operation
                .result
                .as_ref()
                .context("missing respawn result")?
                .new_id
                .clone();
            drop(request_lock);
            drop(predecessor_lock);
            if session::is_record_live_fresh(&record) {
                settle_staged_replacement(&record, &successor)?;
            }
            Ok(())
        };
        if let Err(error) = recover() {
            tracing::warn!(receipt = %path.display(), "respawn startup recovery: {error:#}");
        }
    }
    Ok(())
}

/// the custody-confirmed successor a respawn made for `record`, if any, even
/// when that successor has since exited. a confirmed receipt is the transition
/// itself before the durable link exists, so an exited direct successor never
/// makes the predecessor current again; the walk continues to its own
/// successor. same-id native resumes are not succession and are ignored.
pub(crate) fn confirmed_successor_of(record: &SessionRecord) -> Result<Option<String>> {
    let operations_dir = crate::paths::state_dir()?.join("respawn-operations");
    let entries = match std::fs::read_dir(&operations_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read respawn receipts; refusing another launch"),
    };
    let mut successors = std::collections::BTreeSet::new();
    for entry in entries {
        let path = entry.context("read respawn receipt entry")?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let operation: RespawnOperation = serde_json::from_slice(
            &std::fs::read(&path).context("read respawn receipt; refusing another launch")?,
        )
        .context("unreadable respawn receipt; refusing another launch")?;
        if operation.predecessor != record.id
            || operation
                .predecessor_started_at_ms
                .is_some_and(|at| at != record.started_at_ms)
        {
            continue;
        }
        if operation.abandoned.is_some() {
            continue;
        }
        if operation.custody_confirmed_at_ms.is_none() {
            continue;
        }
        let Some(result) = operation.result else {
            continue;
        };
        let successor = result.new_id.trim();
        if successor.is_empty() || successor == record.id {
            continue;
        }
        successors.insert(successor.to_string());
    }
    if successors.len() > 1 {
        bail!(
            "respawn receipts for `{}` name multiple successors; refusing to guess the current run",
            record.id
        );
    }
    Ok(successors.into_iter().next())
}

/// `own_launch_token` is the request being decided: its child is not a rival.
fn recorded_replacement(
    operations_dir: &std::path::Path,
    record: &SessionRecord,
    own_launch_token: Option<&str>,
    include_confirmed: bool,
) -> Result<Option<String>> {
    let entries = match std::fs::read_dir(operations_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read respawn receipts; refusing another launch"),
    };
    let started = std::time::Instant::now();
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.context("read respawn receipt entry")?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        paths.push(path);
    }
    // the directory only grows, and each receipt read waits on the scheduler and disk when the host is saturated; reading them concurrently overlaps those waits. every receipt is still read and parsed and results are judged in directory order, so a corrupt receipt refuses as the serial scan did.
    let mut receipts = read_receipts(&paths).into_iter();
    let files = paths.len() as u64;
    let parsed = files;
    let mut matched = 0u64;
    let mut lookup_ms = 0u128;
    let mut found = None;
    for path in &paths {
        let operation = receipts.next().expect("one result per receipt")?;
        if operation.predecessor != record.id
            || operation
                .predecessor_started_at_ms
                .is_some_and(|at| at != record.started_at_ms)
        {
            continue;
        }
        matched += 1;
        if include_confirmed
            && operation.custody_confirmed_at_ms.is_some()
            && operation.abandoned.is_none()
            && let Some(successor) = operation
                .result
                .as_ref()
                .map(|result| result.new_id.as_str())
            && !successor.is_empty()
            && successor != record.id
        {
            found = Some(successor.to_owned());
            break;
        }
        if operation.result.is_none()
            && matches!(
                operation.launch_phase,
                Some(RespawnLaunchPhase::Intent | RespawnLaunchPhase::Prelaunch)
            )
        {
            continue;
        }
        if operation
            .abandoned
            .as_ref()
            .and_then(|a| a.successor.as_deref())
            .is_some_and(|id| {
                operation
                    .result
                    .as_ref()
                    .is_some_and(|result| result.new_id == id)
            })
        {
            continue;
        }
        let token = format!(
            "respawn-{}",
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
        );
        let lookup_started = std::time::Instant::now();
        let successor = match &operation.result {
            // a missing record is not proof the successor ended: the archive scan
            // can miss it and a remote successor has no local record.
            Some(result) => session::load_record(&result.new_id).with_context(|| {
                format!(
                    "respawn successor `{}` of request `{}` is unreadable; refusing another launch",
                    result.new_id, operation.request_id
                )
            })?,
            // an unresolved pending receipt is not proof that nothing launched.
            // an error receipt can hide a child published before the failure, and
            // absence of a token child does not prove the launch never forked.
            // a fenced failure cannot publish a late child, but the token
            // child stays authoritative, including for an abandoned request.
            None => match session::find_by_launch_token(&token)? {
                Some(child) => child,
                None if (operation.error.is_some()
                    && operation.launch_phase == Some(RespawnLaunchPhase::Failed))
                    || operation.abandoned.is_some() =>
                {
                    lookup_ms += lookup_started.elapsed().as_millis();
                    continue;
                }
                None => bail!(
                    "respawn request `{}` for `{}` has no recorded successor or terminal outcome; refusing another launch. if its executor is gone, `tm session respawn {} --abandon-request {} --reason <text>` retires it once nothing is found running",
                    operation.request_id,
                    record.id,
                    record.id,
                    operation.request_id
                ),
            },
        };
        lookup_ms += lookup_started.elapsed().as_millis();
        // only an explicit ended state releases an earlier successor; a record
        // with no responding socket may still be starting or unreachable.
        if successor.id != record.id
            && !own_launch_token.is_some_and(|own| successor.launch_token.as_deref() == Some(own))
            && successor.state != crate::state::State::Exited
        {
            found = Some(successor.id);
            break;
        }
    }
    tracing::info!(
        predecessor = record.id.as_str(),
        files,
        parsed,
        matched,
        lookup_ms,
        elapsed_ms = started.elapsed().as_millis(),
        "respawn rival scan finished",
    );
    Ok(found)
}

/// read and parse every receipt, concurrently, returning results in `paths` order.
type ReceiptRead = Result<RespawnOperation>;

fn operation_key(predecessor: &str, request_id: &str) -> Result<(String, PathBuf)> {
    let identity = crate::federation::sha256_hex(&serde_json::to_vec(&(predecessor, request_id))?);
    let path = crate::paths::state_dir()?
        .join("respawn-operations")
        .join(format!("{identity}.json"));
    Ok((identity, path))
}

fn read_respawn_operation(path: &Path) -> ReceiptRead {
    let bytes =
        std::fs::read(path).with_context(|| format!("read respawn receipt {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("unreadable respawn receipt {}", path.display()))
}

fn read_receipts(paths: &[std::path::PathBuf]) -> Vec<ReceiptRead> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 8);
    let chunk = paths.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(chunk)
            .map(|paths| {
                scope.spawn(move || {
                    paths
                        .iter()
                        .map(|path| read_respawn_operation(path).context("refusing another launch"))
                        .collect::<Vec<ReceiptRead>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("receipt reader panicked"))
            .collect()
    })
}

fn respawn_record_unlocked(
    record: &SessionRecord,
    request: RespawnDaemonRequest,
    actor: &crate::authorization::Actor,
    launch_token: &str,
    mark_may_launch: &dyn Fn() -> Result<()>,
    preserve_desired: bool,
    carried_brief: Option<Option<&str>>,
) -> Result<RespawnResult> {
    let mut laps = crate::commands::spawn::Laps::new("respawn launch", Some(&record.id));
    validate_respawnable(record)?;
    let summary_resume = request.resume_mode == Some(ResumeMode::Summary);
    let native_resume = request.resume && !summary_resume;
    let permission_only_resume = native_resume
        && request.permissions.is_some()
        && request.agent.is_none()
        && request.runner.is_none()
        && request.options.is_empty()
        && request.account.is_none()
        && request.cwd.is_none()
        && !request.reroute;
    defer_live_permission_resume(record, permission_only_resume)?;
    let decision = request
        .resume
        .then(|| {
            let fresh = session::load_record_readonly(&record.id)?;
            crate::hooks::resume::ResumeDecision::evaluate(&fresh, actor)
        })
        .transpose()?;
    if native_resume && !request.confirm_resume {
        let check = check_resume(record, request.account.as_deref())?;
        if let Some(reason) = check.reason {
            bail!(
                "{reason} Resume needs confirmation; use `tm session resume {} --summary` (optionally --account <name>) to continue from its summary with the same session identity",
                record.id
            );
        }
    }
    if native_resume && record.harness == crate::harness::Harness::Claude {
        // an id alone does not prove that claude can still load the thread.
        // refuse before worktree recovery, claim transfer or stopping anyone.
        crate::session_move::native_files(record).with_context(|| {
            format!(
                "cannot resume session `{}`; restore its conversation or use a fresh respawn with --handoff",
                record.id
            )
        })?;
    }
    crate::commands::spawn::refuse_blocked_recorded_launch(record, actor.kind.is_human())?;
    // every relocation refusal lands here, before the first recovery, copy or
    // stop, so a refused request leaves the session and both trees untouched.
    let inherit_permissions = inherits_replacement_permissions(&request, actor);
    let relocation = if request.resume {
        crate::session_relocate::preflight(record, &request)?
    } else {
        request
            .cwd
            .as_deref()
            .map(|cwd| {
                let path = std::path::Path::new(cwd);
                if !path.is_absolute() {
                    bail!("replacement workspace must be an absolute path");
                }
                std::fs::canonicalize(path)
                    .with_context(|| format!("read replacement workspace {cwd}"))
            })
            .transpose()?
    };
    laps.lap("validate_preflight");
    let original_was_live = session::is_record_live(record);
    let resume = request.resume;
    // a fresh replacement is a new conversation: without its predecessor's brief it wakes blank and takes whatever work reaches it next. a resumed one keeps the conversation, which already holds the brief. a resumed harness waits at its prompt, so a resume that cut a turn short must restart it.
    let mid_turn_restart = (original_was_live
        && matches!(
            record.state,
            crate::state::State::Running
                | crate::state::State::Thinking
                | crate::state::State::ToolCall
        ))
    .then(|| {
        if let Some(target) = &relocation {
            format!(
                "[team-machine] this session was stopped mid-turn and relocated to {} with its conversation; continue the work that turn was doing from this tree.",
                target.display()
            )
        } else {
            "[team-machine] this session was stopped mid-turn and resumed in place with its conversation; continue the work that turn was doing.".to_string()
        }
    });
    let stored_brief = match carried_brief {
        Some(brief) => brief.map(str::to_owned),
        None => crate::paths::launch_brief_path(&record.id)
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok()),
    }
    .filter(|brief| !brief.trim().is_empty());
    // a fresh successor built from the stored brief keeps that brief, so the
    // next respawn does not nest this one's note and handoff.
    let kept_brief = (!summary_resume
        && !resume
        && (request.handoff.is_some() || request.prompt_override.is_none()))
    .then(|| stored_brief.clone())
    .flatten();
    let prompt = if summary_resume {
        Some(summary_resume_prompt(record)?)
    } else if let Some(handoff) = &request.handoff {
        Some(fresh_start_prompt(
            stored_brief.as_deref().unwrap_or_default(),
            &record.id,
            handoff,
        ))
    } else if resume {
        request
            .prompt_override
            .clone()
            .or_else(|| mid_turn_restart.clone())
    } else {
        request
            .prompt_override
            .clone()
            .or_else(|| stored_brief.clone())
    };
    // a relocation leaves the source tree exactly as it is, so a retired one is
    // not recreated for a session that is leaving it.
    let recovered_worktree = if let Some(decision) = &decision {
        Some(decision.workspace(record, relocation.as_deref())?)
    } else if relocation.is_some() {
        None
    } else {
        Some(crate::worktree_lifecycle::recover_relaunch_worktree(
            record,
        )?)
    };
    let mut retirement_fence = if let Some(recovered) = &recovered_worktree {
        crate::worktree_lifecycle::hold_relaunch_worktree(
            &recovered.cwd,
            session::config_resolution_cwd(record),
        )?
    } else {
        None
    };
    laps.lap("recover_worktree");
    let mut prepare_laps = crate::commands::spawn::Laps::new("respawn prepare", Some(&record.id));
    let recovery_note = recovered_worktree
        .as_ref()
        .and_then(|recovered| recovered.note.clone());
    let prompt = match (resume, recovery_note.as_deref(), prompt) {
        (false, Some(note), Some(prompt)) => Some(format!("{note}\n\n{prompt}")),
        (false, Some(note), None) => Some(note.to_owned()),
        (_, _, prompt) => prompt,
    };
    let brief_resent = !resume && prompt.is_some();
    // an idle replacement composes its prompt exactly like an ordinary fresh
    // one; the spawn stages it as pending context instead of injecting it.
    let handoff = request.handoff.is_some();
    let account_authority = request.account_authority.clone();
    let caller_overrode_model = request.launch.options.contains_key("model");
    let caller_overrode_effort =
        request.effort_level.is_some() || request.options.contains_key("effort");
    let reroute = request.reroute;
    let confirm_model_change = request.confirm_model_change || handoff;
    if reroute && resume {
        bail!("a reroute starts fresh; it cannot resume the refused conversation");
    }
    let mut launch = request.launch.clone();
    let lead_failover = reroute && route_exhausted_lead(record, &mut launch)?;
    let mut spawn_request = spawn_request_from_record(
        record,
        native_resume,
        prompt,
        launch,
        // a fresh successor stages its composed prompt as pending context so
        // the daemon executor releases it only after the link commits. an
        // explicit idle respawn keeps it staged for the first send.
        request.idle || !request.resume,
        reroute,
    )?;

    if summary_resume {
        spawn_request.adopt_session_id = Some(record.id.clone());
        spawn_request.idle = request.idle;
        spawn_request
            .env
            .insert(SUMMARY_RESUME_ENV.into(), "1".into());
    }
    spawn_request.mark_reboot_recovery(request.reboot_boot_ms);
    if let Some(target) = &relocation {
        spawn_request.cwd = Some(
            recovered_worktree
                .as_ref()
                .map(|worktree| worktree.cwd.clone())
                .unwrap_or_else(|| target.clone()),
        );
        spawn_request.in_place = spawn_request.worktree.is_none();
    } else if let Some(recovered) = &recovered_worktree
        && recovered.cwd != crate::session::relaunch_cwd(record)
    {
        // an unchanged workspace must not replace a managed agent's config cwd.
        spawn_request.cwd = Some(recovered.cwd.clone());
    }
    if spawn_request.tier_authority.is_none()
        && spawn_request.runner.is_some()
        && spawn_request.runner == record.runner
        && ["model", "effort"]
            .iter()
            .all(|key| spawn_request.options.get(*key) == record.runner_options.get(*key))
    {
        // a successor on its predecessor's exact model and effort continues
        // work that was already admitted at that tier; only a change of size
        // needs fresh authority.
        spawn_request.tier_authority = Some(record.tier_authority.clone().unwrap_or_else(|| {
            format!("continues {} at its admitted model and effort", record.id)
        }));
    }
    prepare_laps.lap("request");
    drop(prepare_laps);
    laps.lap("prepare_request");
    let resolve = |spawn_request: &crate::commands::spawn::SpawnRequest| {
        let mut request = spawn_request.clone();
        let inherited_successor = if native_resume
            || caller_overrode_model
            || (reroute
                && record.chat_controls.restart_policy == Some(session::RestartPolicy::SameModel))
        {
            None
        } else {
            upgrade_inherited_model(&mut request)?
        };
        if !resume {
            let cwd = request
                .cwd
                .as_deref()
                .context("respawn has no configuration cwd")?;
            let config_context = crate::config::config_resolution_cwd(cwd)?;
            let snapshot = crate::config_engine::runtime_snapshot(&config_context)?;
            let tier_context =
                crate::tier_admission::tier_context_for_caller(&config_context, actor)?;
            normalize_fresh_respawn_tier(
                &snapshot,
                &tier_context,
                &mut request,
                caller_overrode_model || caller_overrode_effort,
                actor.has_operator_tier_authority(),
            )?;
        }
        let mut resolved = resolve_replacement_request(
            record,
            &request,
            actor,
            reroute,
            caller_overrode_effort,
            inherit_permissions,
            lead_failover,
        )?;
        resolved.launch_token = Some(launch_token.to_string());
        crate::respawn_policy::evaluate(crate::respawn_policy::RespawnCheck {
            record,
            resolved: &resolved,
            actor,
            handoff,
            confirm_model_change,
            account_authority: account_authority.as_deref(),
            inherited_successor: inherited_successor.as_deref(),
        })?;
        Ok::<_, anyhow::Error>(resolved)
    };
    let fresh = resolve(&spawn_request)?;
    // a fresh respawn back onto a harness and account where an earlier run
    // of this agent left a thread continues that thread with only the turns
    // since, unless the caller chose its start (handoff, prompt) or moved it.
    let thread = (!resume
        && !handoff
        && !reroute
        && carried_brief.is_none()
        && relocation.is_none()
        && request.prompt_override.is_none()
        && request.reboot_boot_ms.is_none())
    .then(|| {
        crate::provider_threads::resumable(
            record,
            crate::harness::Harness::detect(&fresh.command),
            fresh
                .launch_account
                .as_ref()
                .and_then(|account| account.name.as_deref()),
            fresh.cwd.as_deref()?,
        )
    })
    .flatten();
    let thread_resumed = thread.is_some();
    // the launch input a configuration change re-resolves.
    let (unresolved, mut spawn_request) = match thread {
        Some(thread) => resume_provider_thread(record, &thread, &spawn_request, &fresh, &resolve)?,
        None => (spawn_request, fresh),
    };
    let brief_resent = brief_resent && !thread_resumed;
    spawn_request.kept_brief = kept_brief;
    preflight_replacement(record, actor, native_resume, reroute, &spawn_request)?;
    // native resume delivers a worktree recovery note as pending context.
    if resume {
        crate::commands::resume::stage_resume_note(record, recovery_note.as_deref())?;
    }
    if !resume
        && !thread_resumed
        && let Some(note) = model_change_note(record, &spawn_request)
        && let Some(prompt) = spawn_request.prompt_override.as_mut()
    {
        *prompt = format!("{note}\n\n{prompt}");
    }
    // only human start intent clears an owner's stop. manager repair must
    // leave a stop recorded during launch preparation intact.
    if !preserve_desired
        && actor.kind.is_human()
        && let Some(agent) = spawn_request.agent.as_deref()
    {
        let machine = crate::agent_desired_state::this_machine_id()?;
        crate::agent_desired_state::set(
            agent,
            &machine,
            crate::agent_desired_state::DesiredRuntimeState::Running,
        )?;
    }
    laps.lap("resolve_preflight");
    // native resume reuses the Team Machine id, so a live wrapper must leave
    // before the replacement can adopt it. account resolution and thread
    // transfer above finish first; preserve children through the existing
    // teardown path, including socket-dead attempts with owned processes.
    let pre_stopped = resume_needs_pre_stop_for_record(
        record.harness,
        resume,
        original_was_live,
        crate::process_env::session_has_live_process(&record.id),
    );
    defer_live_permission_resume(record, permission_only_resume)?;
    let resume_waits = pre_stopped
        .then(|| crate::commands::wait::ResumeWaits::take(&record.id))
        .transpose()?;
    // the replacement continues in this same managed tree, so the stop must
    // not release it: a release archives the working files and strands the
    // resumed session in a missing cwd.
    let relaunch_hold = if pre_stopped
        && relocation.is_none()
        && spawn_request
            .cwd
            .as_deref()
            .is_none_or(|cwd| cwd == std::path::Path::new(&record.cwd))
    {
        Some(crate::worktree_lifecycle::RelaunchHold::take(&record.id)?)
    } else {
        None
    };
    let pre_stopped_children = if pre_stopped {
        let children = live_children(&record.id).context("list children before resume teardown")?;
        let actor = crate::events::ActionActor::current_or_local();
        if let Err(error) = crate::commands::control_verbs::stop_with_actor_preserve_children(
            &record.id,
            &actor,
            Some(crate::events::ActionCause::ORIGIN_INTERNAL_STOP),
        ) {
            let original_is_still_live = session::load_record(&record.id)
                .is_ok_and(|current| session::is_record_live(&current));
            if original_is_still_live {
                return Err(error).with_context(|| {
                    format!(
                        "original session `{}` is still live; not launching a replacement before its native session is available",
                        record.id
                    )
                });
            }
        }
        ensure_no_muse_holder(&record.id, record.harness, resume)?;
        wait_for_session_teardown(&record.id)?;
        children
    } else {
        Vec::new()
    };
    laps.lap("pre_stop");
    // stopping a clean managed worktree archives it, so the directory checked
    // before the stop can be gone by the time the replacement needs it.
    if pre_stopped
        && relocation.is_none()
        && !spawn_request
            .cwd
            .as_deref()
            .unwrap_or(std::path::Path::new(&record.cwd))
            .is_dir()
    {
        drop(retirement_fence.take());
        let recovered = match &decision {
            Some(decision) => decision.workspace(record, None)?,
            None => crate::worktree_lifecycle::recover_relaunch_worktree(record)?,
        };
        retirement_fence = crate::worktree_lifecycle::hold_relaunch_worktree(
            &recovered.cwd,
            session::config_resolution_cwd(record),
        )?;
        spawn_request.cwd = Some(recovered.cwd);
        if resume {
            crate::commands::resume::stage_resume_note(record, recovered.note.as_deref())?;
        } else if let Some(note) = recovered.note {
            spawn_request.prompt_override = Some(match spawn_request.prompt_override.take() {
                Some(prompt) => format!("{prompt}\n\n{note}"),
                None => note,
            });
        }
    }
    laps.lap("recheck_worktree");
    execute_thread_carry(record, native_resume, &spawn_request).with_context(|| {
        format!(
            "the thread could not be carried; session `{}` is stopped with its source conversation intact",
            record.id
        )
    })?;
    laps.lap("thread_carry");
    // spawn_detached returns once the replacement is ready and its first prompt
    // is delivered. a second readiness wait here would watch a busy composer
    // and stop a replacement already working its handoff.
    mark_may_launch()?;
    // the stop and teardown above can outlast a configuration write, and the
    // original is already gone by then: a pinned revision that was replaced
    // resolves again against the new one instead of stranding the thread.
    let resolved_spawn = spawn_request.clone();
    let spawned = crate::commands::spawn::relaunch_on_revision_change(
        spawn_request.clone(),
        || {
            let mut again = resolve(&unresolved)?;
            again.cwd = resolved_spawn.cwd.clone();
            again.prompt_override = resolved_spawn.prompt_override.clone();
            preflight_replacement(record, actor, native_resume, reroute, &again).with_context(|| {
                format!(
                    "configuration changed while `{}` was stopping and the new resolution is not launchable",
                    record.id
                )
            })?;
            // the new resolution can name another account home: carry under
            // it too. copies the earlier pass already made exist and match,
            // so they are skipped, not written twice.
            execute_thread_carry(record, native_resume, &again).with_context(|| {
                format!(
                    "configuration changed while `{}` was stopping and its thread no longer carries",
                    record.id
                )
            })?;
            Ok(again)
        },
        if request.return_early {
            crate::commands::spawn::spawn_detached_early
        } else {
            crate::commands::spawn::spawn_detached
        },
    );
    laps.lap("spawn");
    drop(retirement_fence);
    if relaunch_hold.is_some() {
        drop(relaunch_hold);
        if spawned.is_err()
            && let Err(error) = crate::worktree_lifecycle::on_session_exit(
                &record.id,
                std::path::Path::new(&record.cwd),
            )
        {
            crate::note!(
                "could not release managed worktree {}: {error:#}",
                record.cwd
            );
        }
    }
    let new_id = spawned.with_context(|| {
        if pre_stopped {
            format!(
                "replacement failed to launch; original session `{}` was already stopped, retry with `tm session resume {}`",
                record.id, record.id
            )
        } else if !original_was_live {
            format!(
                "replacement failed to launch; original session `{}` was already stopped",
                record.id
            )
        } else {
            format!(
                "replacement failed to launch; original session `{}` was not stopped",
                record.id
            )
        }
    })?;

    if let Some(waits) = &resume_waits {
        waits.restore()?;
    }

    for child in &pre_stopped_children {
        reparent_child(child, &new_id).with_context(|| {
            format!(
                "replacement `{new_id}` is ready, but preserved child `{child}` could not be reattached"
            )
        })?;
    }
    // a resumed relocation that cut a turn short restarts it in the new tree.
    // the adopted launch drops its composed first prompt by design, so the
    // executor sends the restart itself; without this a self-relocated
    // session would sit idle in its new tree with nobody left to prompt it.
    // plain resume keeps its drop: auto-starting a healed or limit-wedged
    // turn is a wider behavior change than this relocation owns. a fresh
    // replacement has no conversation to continue, and its staged first
    // prompt starts its turn once custody settles; a send here would reach a
    // staged candidate that refuses input until then.
    if resume
        && relocation.is_some()
        && let Some(restart) = &mid_turn_restart
    {
        crate::control::send(
            crate::cli::SendRequest {
                session: new_id.clone(),
                children_recursive: None,
                machine: None,
                text: restart.clone(),
                enter: true,
                source_session: None,
                client_message_id: Some(format!("respawn-relocated:{new_id}")),
                read_stdin: false,
                attachments: Vec::new(),
                priority: crate::delivery::SendPriority::Regular,
                unverified: false,
            },
            Some(crate::events::ActionActor::system("respawn")),
        )
        .map(|_| ())
        .with_context(|| {
            format!(
                "replacement `{new_id}` is relocated and ready, but the cut turn could not be restarted; send it the next step"
            )
        })?;
    }

    let replacement = session::load_record(&new_id)?;
    if !resume {
        let reason = format!(
            "replacement requested; model {} -> {}; account {} -> {}",
            record.model.as_deref().unwrap_or("unknown"),
            replacement.model.as_deref().unwrap_or("unknown"),
            record
                .launch_account
                .as_ref()
                .and_then(|a| a.name.as_deref())
                .unwrap_or("default"),
            replacement
                .launch_account
                .as_ref()
                .and_then(|a| a.name.as_deref())
                .unwrap_or("default"),
        );
        crate::events::record_action(
            &replacement.id,
            &replacement.scope,
            &replacement.events_path,
            crate::events::SessionActionKind::Respawn,
            crate::events::ActionActor::from(actor),
            crate::events::ActionCause::Direct {
                reason: Some(reason),
            },
            None,
        )?;
    }
    Ok(RespawnResult {
        resume_check: None,
        old_id: Some(record.id.clone()),
        new_id,
        resumed: resume || thread_resumed,
        brief_resent,
    })
}

/// Relaunch on the fresh resolution's runner, options and account with the
/// thread's native resume, sending the turns since its cursor instead of the
/// brief the thread already holds. Returns the pinned input and its resolution.
fn resume_provider_thread(
    record: &SessionRecord,
    thread: &crate::provider_threads::ProviderThread,
    unresolved: &crate::commands::spawn::SpawnRequest,
    fresh: &crate::commands::spawn::SpawnRequest,
    resolve: &dyn Fn(
        &crate::commands::spawn::SpawnRequest,
    ) -> Result<crate::commands::spawn::SpawnRequest>,
) -> Result<(
    crate::commands::spawn::SpawnRequest,
    crate::commands::spawn::SpawnRequest,
)> {
    let harness = crate::harness::Harness::detect(&fresh.command);
    let account = fresh
        .launch_account
        .as_ref()
        .and_then(|account| account.name.clone());
    let command: Vec<String> =
        crate::commands::resume::harness_resume_argv(harness, &thread.native_session_id)
            .with_context(|| format!("harness `{}` has no native resume", harness.as_str()))?
            .into_iter()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
    let mut pinned = unresolved.clone();
    pinned.launch.who.clear();
    pinned.launch.group = None;
    pinned.launch.runner = fresh.runner.clone();
    pinned.launch.options = fresh
        .env
        .get("TM_RUNNER_OPTIONS")
        .map(|raw| serde_json::from_str(raw))
        .transpose()
        .context("read the fresh replacement's runner options")?
        .unwrap_or_default();
    pinned.launch.effort_level = None;
    pinned.launch.account.clone_from(&account);
    pinned.launch.account_pool.clear();
    pinned.launch.account_strategy = account
        .as_ref()
        .map(|_| crate::accounts::AccountRoutingStrategy::Fixed);
    pinned.launch.prompt_override = Some(crate::provider_threads::delta_prompt(thread, record)?);
    pinned.command = command;
    let resolved = resolve(&pinned)?;
    let resolved_account = resolved
        .launch_account
        .as_ref()
        .and_then(|account| account.name.clone());
    if crate::harness::Harness::detect(&resolved.command) != harness
        || harness.native_resume_id(&resolved.command).as_deref()
            != Some(thread.native_session_id.as_str())
        || resolved_account != account
    {
        bail!(
            "could not resume `{}`'s earlier {} thread {} on its runner and account; respawn with --handoff to start fresh",
            record.id,
            harness.as_str(),
            thread.native_session_id
        );
    }
    Ok((pinned, resolved))
}

/// Whether a `--resume` respawn must stop the original before launching the replacement. Muse holds its native session log under an exclusive pid-checked lock, so a replacement launched while any process still holds the original thread parks in the interactive resume picker. The gate is the muse resume itself: tm's recorded liveness can read dead while the harness process still holds the lock (errored turn parked at the prompt, orphaned holder after a wrapper crash). Other harnesses need this only when an attempt still owns the id; fresh respawns retain launch-first order.
pub(crate) fn resume_needs_pre_stop(harness: crate::harness::Harness, resume: bool) -> bool {
    resume && harness == crate::harness::Harness::Muse
}

fn child_handoff_needs_reparenting(original: &str, replacement: &str) -> bool {
    original != replacement
}

fn defer_live_permission_resume(record: &SessionRecord, permission_only: bool) -> Result<()> {
    if permission_only
        && (session::is_record_live_fresh(record)
            || crate::process_env::session_has_live_process(&record.id))
    {
        bail!(
            "permission change for session `{}` deferred while it is running; its current process and children were not stopped. Resume with the requested permissions after it exits",
            record.id
        );
    }
    Ok(())
}

fn resume_needs_pre_stop_for_record(
    harness: crate::harness::Harness,
    resume: bool,
    socket_live: bool,
    owned_process: bool,
) -> bool {
    resume_needs_pre_stop(harness, resume) || (resume && (socket_live || owned_process))
}

/// After the pre-stop, make sure no process still holds the muse thread,
/// whatever tm's recorded state was. A socket-dead record can still own live
/// processes that hold the native log lock, so shut those down by session
/// identity before the replacement binds the log.
pub(crate) fn ensure_no_muse_holder(
    session_id: &str,
    harness: crate::harness::Harness,
    resume: bool,
) -> Result<()> {
    if !resume_needs_pre_stop(harness, resume) {
        return Ok(());
    }
    if !crate::process_env::session_has_live_process(session_id) {
        return Ok(());
    }
    crate::pty::shutdown_session_processes(session_id);
    if crate::process_env::session_has_live_process(session_id) {
        bail!(
            "session `{session_id}` still has live processes holding its muse thread; not launching a replacement into the resume picker"
        );
    }
    Ok(())
}

/// Wait until the previous session attempt is fully torn down before a same-id
/// relaunch reuses its Team Machine id. The old wrapper can linger after the
/// native process exits, then archive the replacement under that same id.
pub(crate) fn wait_for_muse_teardown(
    session_id: &str,
    harness: crate::harness::Harness,
    resume: bool,
) -> Result<()> {
    if !resume_needs_pre_stop(harness, resume) {
        return Ok(());
    }
    wait_for_session_teardown(session_id)
}

/// a stopped wrapper still runs its exit cleanup (snapshotting a dirty
/// worktree can take tens of seconds); the daemon grants it this long before
/// taking over, so a relaunch waits the same grace rather than its own guess.
const WRAPPER_EXIT_CLEANUP: Duration =
    Duration::from_millis(crate::process_hygiene::ENDED_GRACE_DEFAULT_MS);

fn wait_for_session_teardown(session_id: &str) -> Result<()> {
    let timeout = WRAPPER_EXIT_CLEANUP;
    let started = std::time::Instant::now();
    loop {
        let owned = crate::process_env::session_has_live_process(session_id);
        let (leader_live, wrapper_live) = crate::session::load_record(session_id)
            .ok()
            .map(|record| {
                let wrapper = crate::process_env::proven_session_wrapper(&record);
                let leader = crate::session::pid_is_live(record.pid)
                    && crate::process_env::process_is_session_leader(
                        record.pid, session_id, wrapper,
                    );
                let wrapper_live = wrapper.is_some_and(crate::session::pid_is_live);
                (leader, wrapper_live)
            })
            .unwrap_or((false, false));
        if !owned && !leader_live && !wrapper_live {
            return Ok(());
        }
        if started.elapsed() > timeout {
            bail!(
                "session `{session_id}` is still tearing down; not reusing its id for an uncertain native resume"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// record-only checks: safe before any receipt exists (no volume I/O).
fn validate_respawnable_pre_receipt(record: &SessionRecord) -> Result<()> {
    if record.kind != SessionKind::Worker {
        bail!(
            "session `{}` is a {} sidecar, not a respawnable agent",
            record.id,
            record.kind.as_str()
        );
    }
    if !record.headless {
        bail!(
            "session `{}` is interactive; respawn only restarts detached/headless agents",
            record.id
        );
    }
    if record.command.is_empty()
        && (record.harness != crate::harness::Harness::Fx || record.runner.is_none())
    {
        bail!("session `{}` has no recorded launch command", record.id);
    }
    ensure_local(record)
}

/// how long the volume-touching part of respawn validation may stall before the request settles as a refusal. config resolution does blocking file I/O on the session's volume with no deadline of its own, so a stalled volume would otherwise hang the executor past the CLI timeout with no receipt. well inside the fleet wait the CLI adds 10s to.
const VALIDATION_IO_TIMEOUT: Duration = Duration::from_secs(60);

/// the machine-refuses-runners check, bounded. a respawn relaunches where the session ran, so a machine that stopped running agents can only be left by moving the session off it. the snapshot load walks the session's volume, so it runs on a worker thread and refuses on deadline (fail closed: an unreadable config cannot prove the machine may run agents).
fn refuse_when_machine_refuses_runners(record: &SessionRecord) -> Result<()> {
    let cwd = crate::session::relaunch_cwd(record).to_path_buf();
    let id = record.id.clone();
    match complete_validation_io(&id, VALIDATION_IO_TIMEOUT, move || {
        crate::config_engine::runtime_snapshot(&cwd)
            .map(|snapshot| snapshot.machine_refuses_runners())
            .map_err(|error| format!("{error:#}"))
    })? {
        Err(error) => bail!(
            "respawn validation for `{id}` could not read its machine policy, nothing was launched: {error}"
        ),
        Ok(None) => Ok(()),
        Ok(Some(reason)) => bail!(
            "{reason}; `tm session respawn {id} --resume --machine <machine>` carries this session with its conversation to a machine that runs agents (`--account` switches account, except for muse, whose thread is bound to its account); for a fresh start, move it with `--tree` and then `tm session respawn {id}` there, which keeps its id, account and children"
        ),
    }
}

/// run blocking pre-launch I/O on a worker thread and refuse on deadline. a
/// blocked kernel call cannot be cancelled; the worker exits when it returns
/// and holds no locks and writes nothing, so abandoning it is safe. anything
/// slower than the bound settles as a refusal with nothing launched.
fn complete_validation_io<T: Send + 'static>(
    id: &str,
    timeout: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    match receiver.recv_timeout(timeout) {
        Ok(outcome) => Ok(outcome),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => bail!(
            "respawn validation for `{id}` timed out after {timeout:?} reading its workspace configuration; the volume may be stalled, nothing was launched"
        ),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            bail!("respawn validation for `{id}` ended before answering; nothing was launched")
        }
    }
}

fn validate_respawnable(record: &SessionRecord) -> Result<()> {
    validate_respawnable_pre_receipt(record)?;
    refuse_when_machine_refuses_runners(record)
}

fn ensure_local(record: &SessionRecord) -> Result<()> {
    let Some(record_machine) = record.machine_id.as_deref() else {
        return Ok(());
    };
    let Some(this_machine) = crate::machine::this_machine_id() else {
        return Ok(());
    };
    if record_machine != this_machine {
        bail!(
            "session `{}` belongs to machine {record_machine}; respawn only supports local sessions",
            record.id
        );
    }
    Ok(())
}

/// Normalize unauthorized inherited model/effort for one fresh respawn, and
/// record the named-agent tier verdict for the resolver. The verdict matches
/// the resolver's own predicate (explicit agent runner, no model/effort
/// overrides) but evaluates overrides against caller input only: the merged
/// request options carry inherited captured values that must not masquerade
/// as explicit overrides. An explicit caller escalation is left untouched so
/// the resolver refuses it rather than laundering it into success.
fn normalize_fresh_respawn_tier(
    snapshot: &crate::config_engine::EffectiveConfigSnapshot,
    tier_context: &crate::tier_admission::CallerTierContext,
    spawn_request: &mut crate::commands::spawn::SpawnRequest,
    caller_overrode_model_or_effort: bool,
    human: bool,
) -> Result<()> {
    let agent_explicit = spawn_request.agent.as_deref().is_some_and(|agent| {
        snapshot.resolve_agent(agent).is_some_and(|record| {
            record.value.definition.runner.is_some() || !record.value.definition.runners.is_empty()
        })
    });
    let via_named_agent = agent_explicit && !caller_overrode_model_or_effort;
    spawn_request.tier_via_named_agent = via_named_agent;
    if caller_overrode_model_or_effort {
        return Ok(());
    }
    let Some(runner_id) = spawn_request.runner.as_deref() else {
        return Ok(());
    };
    let normalized = crate::tier_admission::normalize_respawn_options(
        snapshot,
        runner_id,
        &spawn_request.options,
        tier_context,
        human,
        via_named_agent,
        spawn_request.tier_authority.as_deref(),
    )?;
    spawn_request.options = normalized;
    Ok(())
}

/// Checks that depend on the resolved replacement: they run on the first
/// resolution before any stop, and again on every resolution after a
/// configuration revision change, so a re-resolved adapter, account or agent
/// cannot launch past them.
fn preflight_replacement(
    record: &SessionRecord,
    actor: &crate::authorization::Actor,
    resume: bool,
    reroute: bool,
    spawn_request: &crate::commands::spawn::SpawnRequest,
) -> Result<()> {
    if reroute {
        if record.chat_controls.restart_policy == Some(session::RestartPolicy::SameModel)
            && (spawn_request.runner != record.runner
                || spawn_request.options.get("model") != record.runner_options.get("model"))
        {
            bail!("automatic recovery must retain the recorded runner and model");
        }
        refuse_unhealed_reroute(record, spawn_request)?;
    } else if !resume
        && !spawn_request.is_person_launch(&crate::events::ActionActor::from(actor))
        && let Some(account) = spawn_request.launch_account.as_ref()
        && !account.strategy.is_automatic()
        && let Some((reason, _, _)) = crate::accounts::launch_account_provider_limit(
            account,
            crate::launch_plan::model_from_command(&spawn_request.command).as_deref(),
        )
    {
        bail!("{reason}. Choose another account for the replacement.");
    }
    if spawn_request.agent != record.agent {
        crate::authorization::enforce(
            actor,
            crate::authorization::Action::SessionPermissionWrite,
            &crate::authorization::Resource::local_session_record(
                record,
                crate::machine::this_machine_id(),
            ),
            session::now_ms(),
        )
        .map_err(|decision| {
            anyhow::anyhow!(
                "actor `{}` cannot respawn session `{}` as a different agent: {}",
                actor.id,
                record.id,
                decision.reason
            )
        })?;
    }
    if resume && let Some(runner) = spawn_request.runner.as_deref() {
        let revision = spawn_request
            .env
            .get("TM_CONFIG_REVISION")
            .context("resolved respawn has no configuration revision")?;
        // the revision was pinned while resolving the relaunch, so it has to be
        // read back from the same directory that produced it: the resolved
        // config context, which is the canonical config cwd for a managed
        // agent and the relaunch cwd otherwise.
        let config_cwd = spawn_request
            .env
            .get(crate::commands::spawn::CONFIG_CONTEXT_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| crate::session::relaunch_cwd(record).to_path_buf());
        let snapshot = crate::config_engine::runtime_snapshot_at_revision(&config_cwd, revision)?;
        let adapter = snapshot
            .runners
            .get(runner)
            .with_context(|| {
                format!("resolved runner `{runner}` is missing from the active snapshot")
            })?
            .value
            .adapter
            .as_str();
        ensure_resume_adapter_compatible(record, adapter)?;
    }
    // plan every thread copy without writing any: a bound thread, a
    // divergent target, or a missing one refuses here, before anything stops.
    // the copies run after the teardown (see execute_thread_carry), when the
    // harness is gone and the thread files are final; a live harness keeps
    // writing until the stop, so a pre-stop copy can tear.
    if resume {
        if spawn_request.account.is_some()
            && spawn_request
                .launch_account
                .as_ref()
                .and_then(|account| account.name.as_deref())
                != launch_account_name(record).as_deref()
        {
            crate::session_move::ensure_native_account_switch(record)?;
        }
        crate::session_move::plan_native_thread_carry(
            record,
            &spawn_request.env,
            thread_target_cwd(record, spawn_request),
        )?;
    }
    Ok(())
}

fn thread_target_cwd<'a>(
    record: &'a SessionRecord,
    spawn_request: &'a crate::commands::spawn::SpawnRequest,
) -> &'a std::path::Path {
    spawn_request
        .cwd
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new(&record.cwd))
}

/// Copy the resumed thread after the teardown, when the harness is gone and
/// the thread files are final. Preflight already planned these copies before
/// the stop; this re-plans on the final files, so a write the stop flushed
/// is carried too, and a divergence the stop exposed still refuses.
fn execute_thread_carry(
    record: &SessionRecord,
    resume: bool,
    spawn_request: &crate::commands::spawn::SpawnRequest,
) -> Result<()> {
    if resume {
        crate::session_move::carry_native_thread_to(
            record,
            &spawn_request.env,
            thread_target_cwd(record, spawn_request),
        )?;
    }
    Ok(())
}

fn resolve_replacement_request(
    record: &SessionRecord,
    request: &crate::commands::spawn::SpawnRequest,
    actor: &crate::authorization::Actor,
    reroute: bool,
    caller_overrode_effort: bool,
    inherit_permissions: bool,
    lead_failover: bool,
) -> Result<crate::commands::spawn::SpawnRequest> {
    let excluded_account = record
        .launch_account
        .as_ref()
        .filter(|_| reroute)
        .and_then(|account| {
            account
                .name
                .as_ref()
                .map(|name| crate::accounts::AccountExclusion {
                    provider: account.provider.clone(),
                    account: name.clone(),
                })
        });
    let inherited_effort = legacy_reroute_effort(record, request, reroute);
    let carried_effort = request.options.contains_key("effort");
    let mut spawn_request = crate::commands::spawn::resolved_spawn_request_excluding_account(
        request,
        actor,
        excluded_account.as_ref(),
        inherited_effort,
        ReplacementBinding {
            record,
            inherit_authorization: inherit_permissions,
            require_available: lead_failover,
        },
        (reroute && !lead_failover).then_some(record.harness),
    )?;
    // a respawn's merged options are not fresh caller input. preserve the source
    // verdict rather than relabelling captured defaults as explicit effort.
    let explicit = if caller_overrode_effort {
        Some(true)
    } else if carried_effort
        || (inherited_effort.is_some() && spawn_request.runner == record.runner)
    {
        record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.effort_is_explicit)
    } else {
        Some(false)
    };
    spawn_request.set_effort_provenance(explicit)?;
    Ok(spawn_request)
}

fn legacy_reroute_effort<'a>(
    record: &'a SessionRecord,
    request: &crate::commands::spawn::SpawnRequest,
    reroute: bool,
) -> Option<(&'a str, &'a crate::config_engine::OptionValue)> {
    if !reroute
        || request.runner.is_some()
        || request.options.contains_key("effort")
        || record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.effort_is_explicit)
            .is_some()
    {
        return None;
    }
    Some((
        record.runner.as_deref()?,
        record.runner_options.get("effort")?,
    ))
}

fn recorded_account_unusable(record: &SessionRecord) -> bool {
    let model = record
        .model
        .as_deref()
        .or_else(|| record.launch_receipt.as_ref()?.model.as_deref());
    record.launch_account.as_ref().is_some_and(|account| {
        crate::accounts::launch_account_status(account)
            .is_some_and(crate::accounts::AccountStatus::is_unusable)
            || crate::accounts::launch_account_provider_limit(account, model).is_some()
    })
}

fn route_exhausted_lead(record: &SessionRecord, launch: &mut LaunchSpec) -> Result<bool> {
    if launch.agent.is_some()
        || launch.runner.is_some()
        || launch.group.is_some()
        || !launch.who.is_empty()
        || launch.account.is_some()
        || !launch.account_pool.is_empty()
        || launch.account_strategy.is_some()
        || !launch.options.is_empty()
    {
        return Ok(false);
    }
    if record
        .chat_controls
        .restart_policy
        .is_none_or(session::RestartPolicy::preserves_model)
    {
        return Ok(false);
    }
    let Some(selector) = lead_recovery_selector(record)? else {
        return Ok(false);
    };
    launch.who.push(selector);
    if launch.permissions.is_none() {
        launch.permissions = record.relaunch_permission_override();
    }
    Ok(true)
}

fn lead_recovery_selector(
    record: &SessionRecord,
) -> Result<Option<crate::launch_shorthand::LaunchSelector>> {
    let snapshot = crate::config_engine::runtime_snapshot(session::config_resolution_cwd(record))?;
    let lane_agent = snapshot
        .engine
        .as_ref()
        .and_then(|engine| engine.value.lane_profile.as_deref())
        .and_then(|id| snapshot.resolve_agent(id));
    if !lane_agent.is_some_and(|agent| Some(agent.qualified_id.as_str()) == record.agent.as_deref())
        && crate::commands::spawn::recorded_lane_task(record).is_none()
    {
        return Ok(None);
    }
    if let Some(agent) = record.agent.as_deref() {
        return format!("profile:{agent}").parse().map(Some);
    }
    lane_agent
        .and_then(|agent| agent.value.definition.group.as_deref())
        .or_else(|| record.launch_receipt.as_ref()?.runner_group.as_deref())
        .map(|group| format!("group:{group}").parse())
        .transpose()
}

fn spawn_request_from_record(
    record: &SessionRecord,
    resume: bool,
    prompt_override: Option<String>,
    mut launch: LaunchSpec,
    idle: bool,
    reroute: bool,
) -> Result<crate::commands::spawn::SpawnRequest> {
    let agent_override = launch.agent.take();
    let runner_override = launch.runner.take();
    let option_overrides = std::mem::take(&mut launch.options);
    let account_override = launch.account.take();
    let reselect_runner = !launch.who.is_empty() || launch.group.is_some();
    let reroute_account = launch
        .account_strategy
        .is_some_and(|strategy| strategy.is_automatic())
        || !launch.account_pool.is_empty();
    let policy = reroute
        .then_some(record.chat_controls.restart_policy)
        .flatten();
    // a reroute keeps the model unless a person chose group recovery.
    let preserve_model = reroute && policy.is_none_or(session::RestartPolicy::preserves_model);
    if preserve_model && (record.runner.is_none() || !record.runner_options.contains_key("model")) {
        bail!(
            "automatic recovery cannot preserve an uncaptured runner or model; resume or replace explicitly"
        );
    }
    // automatic recovery may rotate accounts while retaining the captured
    // runner and options, even when a group or agent originally selected them.
    let recorded_group = record
        .launch_receipt
        .as_ref()
        .and_then(|receipt| receipt.runner_group.clone());
    let reroute_group =
        if reroute && !preserve_model && record.agent.is_none() && agent_override.is_none() {
            recorded_group.clone()
        } else {
            None
        };
    let reselect =
        reroute && !preserve_model && (record.agent.is_some() || reroute_group.is_some());
    let retain_tier_authority = !reselect_runner
        && launch.effort_level.is_none()
        && agent_override.is_none()
        && runner_override
            .as_deref()
            .is_none_or(|runner| Some(runner) == record.runner.as_deref())
        && !option_overrides.contains_key("model")
        && !option_overrides.contains_key("effort");
    let runner_override = runner_override
        .filter(|runner| reselect_runner || Some(runner.as_str()) != record.runner.as_deref());
    let preserve_runner = agent_override
        .as_ref()
        .is_none_or(|agent| Some(agent) == record.agent.as_ref())
        && runner_override.is_none()
        && record.runner.is_some()
        && !reselect
        && !reselect_runner;
    // a reroute drops the pin; its resolver also excludes the refused login.
    // a fresh successor has no thread tied to the account, so it also routes
    // afresh when the carried account is spent, signed out or paused now.
    let switching_account = account_override
        .as_deref()
        .is_some_and(|name| launch_account_name(record).as_deref() != Some(name));
    let keep_account = preserve_runner
        && !reroute
        && !switching_account
        && !reroute_account
        && (resume || !recorded_account_unusable(record));
    let fixed_account = account_override.is_some() || (resume && record.launch_account.is_some());
    let inherited_agent = !reselect_runner && agent_override.is_none() && record.agent.is_some();
    // naming the agent again relaunches under that agent's current permissions,
    // so an older adoption cap does not outlive an edited definition.
    // a runner selector can pick a named agent, so defer its permissions
    // until the launch resolver knows which candidate was selected.
    let defer_permissions = agent_override.is_some() || reselect_runner;
    let agent = agent_override.or_else(|| inherited_agent.then(|| record.agent.clone()).flatten());
    let runner = if preserve_runner {
        record.runner.clone()
    } else if runner_override.is_some() {
        runner_override
    } else if reselect || reselect_runner {
        None
    } else {
        if inherited_agent {
            bail!(
                "session `{}` has an agent binding but no captured runner",
                record.id
            );
        }
        if agent.is_some() {
            None
        } else {
            bail!(
                "session `{}` has no canonical agent or runner binding; select an agent or runner before relaunching it",
                record.id
            );
        }
    };
    let mut command = if resume {
        resume_command(record)?
    } else {
        Vec::new()
    };
    if resume {
        if command.is_empty() {
            bail!("native respawn command is empty");
        }
        command.remove(0);
    };
    let mut env = if keep_account {
        launch_env_from_record(record)?
    } else {
        BTreeMap::new()
    };
    record.chat_controls.inherit(&mut env)?;
    // the replacement continues this session's agent identity, so the holder
    // reservation lets it launch while this session is still live.
    env.insert(
        crate::agent_holder::SUCCEEDS_ENV.to_string(),
        record.id.clone(),
    );
    // managed agents key on the config cwd, not the state workspace: relaunch
    // from the canonical config cwd so the reconciler keeps the replacement.
    // ordinary sessions keep relaunch_cwd so scope and worktree survive.
    let cwd = if record.lifecycle_managed
        && let Some(agent_id) = agent.as_deref().or(record.agent.as_deref())
    {
        crate::agents::canonical_config_cwd(agent_id, crate::session::config_resolution_cwd(record))
            .unwrap_or_else(|_| crate::session::relaunch_cwd(record).to_path_buf())
    } else {
        crate::session::relaunch_cwd(record).to_path_buf()
    };
    let launch_account = if keep_account && account_override.is_none() {
        record.launch_account.clone()
    } else {
        None
    };
    let recorded_model = record
        .model
        .as_ref()
        .or_else(|| {
            record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.model.as_ref())
        })
        .filter(|model| model.as_str() != "unknown");
    let exposes_model = if preserve_runner && recorded_model.is_some() {
        let config_cwd = crate::config::config_resolution_cwd(&cwd)?;
        let snapshot = crate::config_engine::runtime_snapshot(&config_cwd)?;
        let runner_id = crate::launch_shorthand::resolve_runner_spec(
            record.runner.as_deref().expect("preserved runner"),
            &snapshot,
        )?
        .runner;
        runner_id
            .as_ref()
            .and_then(|id| snapshot.runners.get(id))
            .is_some_and(|runner| runner.value.options.contains_key("model"))
    } else {
        false
    };
    let mut merged_launch = LaunchSpec {
        who: launch.who,
        selection: if launch.selection.is_empty() {
            record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.selection.as_ref())
                .map(|selection| selection.hints.clone())
                .unwrap_or_default()
        } else {
            launch.selection
        },
        compact_at: launch.compact_at.or(record.compact_at_override),
        permissions: launch.permissions.or_else(|| {
            (!defer_permissions)
                .then(|| record.relaunch_permission_override())
                .flatten()
        }),
        group: launch
            .group
            .or_else(|| (!reselect_runner).then_some(reroute_group).flatten()),
        agent,
        runner,
        options: if preserve_runner {
            let mut options = record.runner_options.clone();
            if launch.effort_level.is_some() {
                options.remove("effort");
            }
            if let Some(model) = recorded_model.filter(|_| exposes_model) {
                options.insert(
                    "model".to_string(),
                    crate::config_engine::OptionValue::String(model.clone()),
                );
            }
            options
        } else if reselect
            && (record.agent.is_some() || recorded_group.is_some())
            && record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.effort_is_explicit)
                == Some(true)
        {
            record
                .runner_options
                .get("effort")
                .map(|effort| BTreeMap::from([("effort".to_string(), effort.clone())]))
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        }
        .into_iter()
        .chain(option_overrides)
        .collect(),
        account: account_override.or_else(|| {
            if keep_account {
                launch_account_name(record)
            } else {
                None
            }
        }),
        account_strategy: launch
            .account_strategy
            .or_else(|| fixed_account.then_some(crate::accounts::AccountRoutingStrategy::Fixed)),
        prompt_override,
        tier_authority: launch.tier_authority.or_else(|| {
            retain_tier_authority
                .then(|| record.tier_authority.clone())
                .flatten()
        }),
        slug: launch.slug.or_else(|| respawn_alias(record)),
        execution_target: launch.execution_target,
        ..launch
    };
    if merged_launch.execution_target.is_none()
        && let Some(target) = record.execution_target.as_ref()
    {
        let needs_local = crate::config::config_resolution_cwd(&cwd)
            .ok()
            .and_then(|config_cwd| crate::config_engine::refresh_runtime_snapshot(&config_cwd).ok())
            .is_some_and(|snapshot| merged_launch.requires_local_shell(&snapshot));
        if !needs_local {
            merged_launch.execution_target = Some(target.id.clone());
        }
    }
    Ok(crate::commands::spawn::SpawnRequest {
        launch: merged_launch,
        finish_notice_muted: record.finish_notice_muted,
        spawner_id: record.spawner_id.clone(),
        cwd: Some(cwd),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        // a replacement runs where its session ran (respawn is local-only), so
        // that machine is an explicit choice: a machine whose placement policy
        // admits only named launches still takes its own session's respawn.
        machine: record.machine_id.clone(),
        here: false,
        parent_id: record.parent_id.clone(),
        adopt_session_id: resume.then(|| record.id.clone()),
        kept_brief: None,
        command,
        inline_mode: None,
        inline_capture_provider_raw: None,
        sidecars_off: record.sidecars_off,
        throttle_interval_ms: None,
        lifecycle_managed: record.lifecycle_managed,
        dry_run: false,
        json: false,
        quiet: true,
        env,
        stdin_b64: None,
        pty_raw_output: false,
        idle,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account,
        // a replacement continues the same logical session, so it keeps the
        // predecessor's attested origin rather than re-deriving it.
        privilege_origin: record.privilege_origin.clone(),
        launch_token: None,
    })
}

/// A reroute exists to leave a refusal behind. Refuse it, before anything
/// stops, when routing could only land on the refused runner and account
/// again, on a spent or credits-only account, or on a model held for
/// capacity: relaunching into the same refusal only burns a session.
fn refuse_unhealed_reroute(
    record: &SessionRecord,
    resolved: &crate::commands::spawn::SpawnRequest,
) -> Result<()> {
    let model = crate::launch_plan::model_from_command(&resolved.command);
    let Some(account) = resolved.launch_account.as_ref() else {
        bail!("the replacement has no routed account to move to");
    };
    if !matches!(
        account.status_at_start,
        crate::accounts::AccountStatus::Active | crate::accounts::AccountStatus::Low
    ) {
        bail!(
            "the only routable account is {}",
            account.status_at_start.describe()
        );
    }
    if let Some((reason, _, _)) =
        crate::accounts::launch_account_provider_limit(account, model.as_deref())
    {
        bail!("{reason}");
    }
    let same_runner = resolved.runner.is_some() && resolved.runner == record.runner;
    if same_runner && account.name.is_some() && account.name == launch_account_name(record) {
        bail!(
            "no other eligible account: routing chose the refused account `{}` again",
            account.name.as_deref().unwrap_or_default()
        );
    }
    Ok(())
}

fn ensure_resume_adapter_compatible(record: &SessionRecord, target_adapter: &str) -> Result<()> {
    let target_harness = crate::harness::Harness::parse(target_adapter).with_context(|| {
        format!("runner adapter `{target_adapter}` cannot resume a native session")
    })?;
    if target_harness != record.harness {
        bail!(
            "session `{}` was recorded by the `{}` harness and cannot resume through the `{}` adapter; use a fresh handoff",
            record.id,
            record.harness.as_str(),
            target_adapter
        );
    }
    Ok(())
}

fn resume_command(record: &SessionRecord) -> Result<Vec<String>> {
    let native = record
        .harness_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .with_context(|| {
            format!(
                "session `{}` has no harness-native session id; cannot respawn with --resume",
                record.id
            )
        })?;
    let argv = crate::commands::resume::harness_resume_argv(record.harness, native).with_context(
        || {
            format!(
                "harness `{}` has no native resume command",
                record.harness.as_str()
            )
        },
    )?;
    Ok(argv
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect())
}

pub(crate) fn launch_env_from_record(record: &SessionRecord) -> Result<BTreeMap<String, String>> {
    let mut env = record.provider_env.clone();
    // the session threshold is passed as a launch override. native env is
    // recompiled once so it agrees with the new launch receipt.
    for key in crate::session::RUNNER_COMPACTION_ENV_KEYS {
        env.remove(*key);
    }
    if !env.contains_key("CLAUDE_CONFIG_DIR")
        && let Some(dir) = record
            .claude_config_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
    {
        env.insert("CLAUDE_CONFIG_DIR".to_string(), dir.to_string());
    }
    if let Some(account) = &record.launch_account {
        let provider = AccountProvider::parse(&account.provider)?;
        if let Some(home) = account
            .home
            .as_deref()
            .map(str::trim)
            .filter(|home| !home.is_empty())
        {
            // the launching machine may be the only one where this home exists.
            env.entry(provider.home_env())
                .or_insert_with(|| crate::paths::expand_home(home));
        }
    }
    Ok(env)
}

pub(crate) fn launch_account_name(record: &SessionRecord) -> Option<String> {
    record
        .launch_account
        .as_ref()
        .and_then(LaunchAccountMetadata::account_name)
        .map(str::to_string)
}

fn respawn_alias(record: &SessionRecord) -> Option<String> {
    // a replacement continues the same agent, so it keeps the predecessor's
    // handle instead of deriving a new one from the handoff text. the exact
    // slug moves across once the transition commits; until then the successor
    // holds a suffixed alias because the predecessor is still live.
    if let Some(slug) = record
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|slug| !slug.is_empty())
    {
        return Some(slug.to_string());
    }
    if record.slug_pinned {
        return record.slug.clone();
    }
    None
}

#[cfg(test)]
mod tests {
    use crate::test_env::{close_socket, live_socket};

    #[test]
    fn replacement_uses_the_exact_parent_and_runner_policy() {
        {
            let rows = vec![
                // a peer's session as the coordinator mirrors it: no socket or
                // log paths, so it would not deserialize as a SessionRecord.
                serde_json::json!({"id": "r1", "parent_id": "m1", "state": "running", "machine_id": "peer"}),
                serde_json::json!({"id": "r2", "parent_id": "m1", "state": "exited"}),
                serde_json::json!({"id": "r3", "parent_id": "other", "state": "idle"}),
                serde_json::json!({"id": "r4", "state": "idle"}),
            ];
            assert_eq!(super::children_in(&rows, "m1"), ["r1"]);
        }

        {
            use std::io::Write;

            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let mut predecessor = record();
            predecessor.id = "p123".into();
            predecessor.slug = Some("lane-owner".into());
            predecessor.agent = Some("global:lane-owner".into());
            predecessor.machine_id = Some("old-machine".into());
            predecessor.cwd = "/different-home/state/agents/global/lane-owner".into();
            predecessor.state = State::Exited;
            let mut view = serde_json::to_value(&predecessor).unwrap();
            view["live"] = serde_json::Value::Bool(false);
            let daemon = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            std::fs::write(
                crate::paths::serve_info_path().unwrap(),
                serde_json::to_vec(&crate::serve::ServeInfo {
                    pid: std::process::id(),
                    addr: daemon.local_addr().unwrap().to_string(),
                    token: None,
                    isolated: false,
                })
                .unwrap(),
            )
            .unwrap();

            let server = std::thread::spawn(move || {
                let listing = format!("GET {LIVE_LINEAGE_PATH} ");
                let view = view.to_string();
                let children = r#"[{"id":"r456","parent_id":"p123","state":"running"}]"#;
                for (request, body) in [
                    (listing.as_str(), children),
                    ("GET /api/sessions/p123 ", view.as_str()),
                    (listing.as_str(), children),
                    ("GET /api/sessions/p123 ", view.as_str()),
                    (listing.as_str(), children),
                    ("GET /api/sessions/p123 ", view.as_str()),
                    (listing.as_str(), "[]"),
                ] {
                    let (mut stream, _) =
                        crate::test_loopback::accept_http_request(&daemon, request);
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                    )
                    .unwrap();
                }
                let (mut stream, _) = crate::test_loopback::accept_http_request(&daemon, &listing);
                write!(
                stream,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            });

            let guard = |slug, agent| {
                refuse_fresh_slug_with_children(slug, home.path(), Some("new-parent"), agent, true)
            };
            let error = guard("lane-owner", Some("global:lane-owner")).unwrap_err();
            assert!(error.to_string().contains("tm session respawn p123"));
            guard("lane-owner-other", Some("global:lane-owner")).unwrap();
            guard("lane-owner", Some("global:other-lane")).unwrap();
            guard("lane-owner", Some("global:lane-owner")).unwrap();
            assert!(guard("lane-owner", Some("global:lane-owner")).is_err());
            server.join().unwrap();
        }

        {
            use std::os::unix::net::{UnixListener, UnixStream};
            use std::process::{Command, Stdio};

            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let mut original = record();
            original.socket_path = home.join("live.sock");
            original.harness = Harness::Claude;
            let _listener = UnixListener::bind(&original.socket_path).unwrap();
            let mut process = Command::new("cat")
                .env("TM_SESSION", &original.id)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            original.pid = process.id();
            let request: RespawnDaemonRequest = serde_json::from_value(serde_json::json!({
                "resume": true, "permissions": "global:manager"
            }))
            .unwrap();
            let actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::AgentSession,
                "fixture",
                session::now_ms(),
            );
            let error = respawn_record_unlocked(
                &original,
                request,
                &actor,
                "respawn-test",
                &|| panic!("must not launch"),
                false,
                None,
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains("deferred while it is running"));
            assert!(UnixStream::connect(&original.socket_path).is_ok());
            assert!(process.try_wait().unwrap().is_none());
            process.kill().unwrap();
            process.wait().unwrap();
        }

        {
            // any muse resume holds the native session-log lock under a
            // pid-checked guard, so the replacement parks in the resume picker
            // whenever a holder survives — live, errored, or socket-dead with an
            // orphaned process. the gate is the muse resume itself, never tm's
            // recorded liveness. every native resume must also remove an attempt
            // that still owns its Team Machine id, even with a healthy socket.
            assert!(resume_needs_pre_stop(Harness::Muse, true));
            assert!(!resume_needs_pre_stop(Harness::Muse, false));
            assert!(!resume_needs_pre_stop(Harness::Codex, true));
            assert!(!resume_needs_pre_stop(Harness::Claude, true));
            assert!(resume_needs_pre_stop_for_record(
                Harness::Claude,
                true,
                false,
                true
            ));
            assert!(resume_needs_pre_stop_for_record(
                Harness::Claude,
                true,
                true,
                true
            ));
            assert!(resume_needs_pre_stop_for_record(
                Harness::Codex,
                true,
                true,
                false
            ));
            assert!(!resume_needs_pre_stop_for_record(
                Harness::Claude,
                true,
                false,
                false
            ));
            assert!(!resume_needs_pre_stop_for_record(
                Harness::Claude,
                false,
                false,
                true
            ));
        }
    }

    use super::*;

    use crate::harness::Harness;
    use crate::state::State;
    use std::path::Path;

    fn operation(predecessor: &str, request_id: &str) -> RespawnOperation {
        RespawnOperation::new(
            predecessor,
            request_id.to_string(),
            crate::events::ActionActor::system("test"),
        )
    }

    fn replacement_result(predecessor: &str, successor: &str) -> RespawnResult {
        RespawnResult {
            resume_check: None,
            old_id: Some(predecessor.to_string()),
            new_id: successor.to_string(),
            resumed: false,
            brief_resent: true,
        }
    }

    #[test]
    fn request_lookup_observes_receipt_publication_and_replacement() {
        let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
        let dir = home.join("respawn-operations");
        std::fs::create_dir(&dir).unwrap();
        let request = "lt-respawn-index-fixture";
        let mut pending = operation("old", request);
        let path = |predecessor: &str| {
            let identity = crate::federation::sha256_hex(
                &serde_json::to_vec(&(predecessor, request)).unwrap(),
            );
            dir.join(format!("{identity}.json"))
        };
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::None
        ));

        write_respawn_operation(&path("old"), &pending).unwrap();
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::Pending { .. }
        ));

        pending.error = Some("fixture refused before launch".into());
        pending.launch_phase = Some(RespawnLaunchPhase::Prelaunch);
        write_respawn_operation(&path("old"), &pending).unwrap();
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::Absent { error } if error == "fixture refused before launch"
        ));

        write_respawn_operation(&path("other"), &operation("other", request)).unwrap();
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::Unknown { .. }
        ));
        std::fs::remove_file(path("other")).unwrap();
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::Absent { .. }
        ));

        std::fs::write(dir.join("unreadable.json"), b"{").unwrap();
        assert!(matches!(
            respawn_request_outcome(request),
            RespawnRequestOutcome::Unknown { .. }
        ));
    }

    #[test]
    fn replacement_lifecycle_preserves_the_original_and_its_obligations() {
        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let dir = home.join("respawn-operations");
            std::fs::create_dir_all(&dir).unwrap();
            let receipt =
                |predecessor: &str, request: &str, new_id: Option<&str>| RespawnOperation {
                    result: new_id.map(|new_id| replacement_result(predecessor, new_id)),
                    launch_phase: Some(RespawnLaunchPhase::MayLaunch),
                    ..operation(predecessor, request)
                };
            // unrelated receipts, one quoting the target id in its error text so a
            // byte pre-filter still parses it and discards it by predecessor.
            for index in 0..25 {
                let mut decoy = receipt("other", &format!("decoy-{index}"), Some("other-new"));
                if index == 0 {
                    decoy.error = Some("handoff for old failed".into());
                }
                std::fs::write(
                    dir.join(format!("decoy-{index}.json")),
                    serde_json::to_vec(&decoy).unwrap(),
                )
                .unwrap();
            }
            std::fs::write(
                dir.join("rival.json"),
                serde_json::to_vec(&receipt("old", "rival", Some("new"))).unwrap(),
            )
            .unwrap();
            let mut successor = record();
            successor.id = "new".into();
            successor.state = State::Idle;
            // a live pid plus a fresh start keeps load_record from archiving this
            // fixture as an unreachable record.
            successor.pid = std::process::id();
            successor.started_at_ms = crate::session::now_ms();
            crate::session::write_record(&successor).unwrap();
            let mut predecessor = record();
            predecessor.id = "old".into();
            assert_eq!(
                recorded_replacement(&dir, &predecessor, None, false).unwrap(),
                Some("new".to_string())
            );
            successor.state = State::Exited;
            crate::session::write_record(&successor).unwrap();
            assert_eq!(
                recorded_replacement(&dir, &predecessor, None, false).unwrap(),
                None
            );

            // an unreadable receipt could describe this predecessor even if its
            // remaining bytes do not contain the id; refuse a second launch.
            std::fs::write(dir.join("corrupt.json"), b"{\"predecessor\":").unwrap();
            let error = recorded_replacement(&dir, &predecessor, None, false).unwrap_err();
            assert!(format!("{error:#}").contains("unreadable respawn receipt"));
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let dir = home.join("respawn-operations");
            let lock_path = dir.join(format!(
                "predecessor-{}.lock",
                crate::federation::sha256_hex(b"old")
            ));
            let stops = |predecessor: &str| {
                let mut stopped = false;
                unless_succession_pending(predecessor, || stopped = true).unwrap();
                stopped
            };
            // an executor already moving custody owns the session: the stop is not run.
            let executor = crate::session_id::FileLock::acquire(&lock_path).unwrap();
            assert!(!stops("old"));
            // it returned with its successor staged and custody unconfirmed, the lock
            // free: a successor other than the duplicate the stop was decided against.
            drop(executor);
            let mut operation = RespawnOperation {
                result: Some(replacement_result("old", "staged")),
                staged_first_prompt: true,
                launch_phase: Some(RespawnLaunchPhase::MayLaunch),
                ..operation("old", "request")
            };
            let receipt = dir.join("fixture.json");
            std::fs::write(&receipt, serde_json::to_vec(&operation).unwrap()).unwrap();
            assert!(!stops("old"));
            // another session's receipt is not this one's custody.
            assert!(stops("unrelated"));
            // once custody settles the duplicate cleanup proceeds.
            operation.custody_confirmed_at_ms = Some(1);
            std::fs::write(&receipt, serde_json::to_vec(&operation).unwrap()).unwrap();
            assert!(stops("old"));
            // and while it stops, the held lock keeps a new respawn out.
            let excluded = unless_succession_pending("old", || {
                crate::session_id::FileLock::try_acquire(&lock_path)
                    .unwrap()
                    .is_none()
            })
            .unwrap();
            assert_eq!(excluded, Some(true));
            assert!(
                crate::session_id::FileLock::try_acquire(&lock_path)
                    .unwrap()
                    .is_some()
            );
        }

        {
            use crate::authorization::{Action, Actor, ActorGrant, ActorKind};
            use std::io::Write;

            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let machine = crate::machine::Machine::load_or_init()
                .unwrap()
                .id()
                .to_string();
            let mut predecessor = record();
            predecessor.id = "s-old".into();
            predecessor.machine_id = Some(machine.clone());
            predecessor.cwd = home.to_string_lossy().into_owned();
            predecessor.parent_id = None;
            predecessor.socket_path = crate::paths::socket_path(&predecessor.id).unwrap();
            let original = live_socket(&predecessor.socket_path);
            let request_id = "staged-test";
            let identity = crate::federation::sha256_hex(
                &serde_json::to_vec(&(&predecessor.id, request_id)).unwrap(),
            );
            let mut child = record();
            child.id = "s-new".into();
            child.machine_id = Some(machine);
            child.cwd = predecessor.cwd.clone();
            child.parent_id = None;
            child.socket_path = crate::paths::socket_path(&child.id).unwrap();
            child.events_path = crate::paths::events_path(&child.scope, &child.id).unwrap();
            child.launch_token = Some(format!("respawn-{identity}"));
            let listener = live_socket(&child.socket_path);
            session::write_record(&predecessor).unwrap();
            session::write_record(&child).unwrap();
            let pending = crate::paths::pending_context_path(&child.id).unwrap();
            std::fs::write(&pending, "first prompt").unwrap();
            let operation = RespawnOperation {
                fingerprint: "fixture".into(),
                result: Some(replacement_result(&predecessor.id, &child.id)),
                predecessor_started_at_ms: Some(predecessor.started_at_ms),
                successor_generation: Some(
                    crate::git_operations::AdoptionSession::read(&child).unwrap(),
                ),
                staged_first_prompt: true,
                launch_phase: Some(RespawnLaunchPhase::MayLaunch),
                ..operation(&predecessor.id, request_id)
            };
            let dir = home.join("respawn-operations");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{identity}.json"));
            write_respawn_operation(&path, &operation).unwrap();
            let mut actor =
                Actor::unprivileged(ActorKind::HumanDevice, "fixture", session::now_ms());
            actor.grants.push(ActorGrant {
                action: Action::SessionStop.as_str().into(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            crate::events::append(
                Path::new(&child.events_path),
                &crate::events::Event::TurnStart {
                    ts_ms: 1,
                    turn_id: "turn".into(),
                    native_turn_id: None,
                    trigger: crate::events::TurnTrigger::UserPrompt,
                    source: "test".into(),
                },
            )
            .unwrap();
            assert!(
                !retire_unstarted_candidate_with(&dir, &predecessor, &child.id, &actor, || panic!(
                    "started candidate was stopped"
                ))
                .unwrap()
            );
            std::fs::write(&child.events_path, "").unwrap();
            let daemon = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            std::fs::write(
                crate::paths::serve_info_path().unwrap(),
                serde_json::to_vec(&crate::serve::ServeInfo {
                    pid: std::process::id(),
                    addr: daemon.local_addr().unwrap().to_string(),
                    token: None,
                    isolated: false,
                })
                .unwrap(),
            )
            .unwrap();
            let server = std::thread::spawn(move || {
                for _ in 0..2 {
                    let (mut stream, _) = crate::test_loopback::accept_http_request(
                        &daemon,
                        "GET /api/sessions?all=true&ended=false ",
                    );
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
                    )
                    .unwrap();
                }
            });
            assert!(
                retire_unstarted_candidate_with(&dir, &predecessor, &child.id, &actor, || {
                    close_socket(&child.socket_path);
                    listener.join().unwrap();
                    Ok(())
                })
                .unwrap()
            );
            server.join().unwrap();
            let retired: RespawnOperation =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert!(retired.abandoned.is_some());
            assert!(session::is_record_live_fresh(&predecessor));
            close_socket(&predecessor.socket_path);
            original.join().unwrap();
        }

        {
            use std::io::Write;

            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let mut predecessor = record();
            predecessor.id = "s-old".into();
            predecessor.cwd = home.to_string_lossy().into_owned();
            predecessor.parent_id = None;
            predecessor.pid = 0;
            predecessor.socket_path = crate::paths::socket_path(&predecessor.id).unwrap();
            let original_listener = live_socket(&predecessor.socket_path);
            let mut candidate = record();
            candidate.id = "s-new".into();
            candidate.harness = Harness::Shell;
            candidate.cwd = predecessor.cwd.clone();
            candidate.parent_id = None;
            candidate.socket_path = crate::paths::socket_path(&candidate.id).unwrap();
            let request_id = "receipt-replay";
            let identity = crate::federation::sha256_hex(
                &serde_json::to_vec(&(&predecessor.id, request_id)).unwrap(),
            );
            candidate.launch_token = Some(format!("respawn-{identity}"));
            let listener = live_socket(&candidate.socket_path);
            session::write_record(&predecessor).unwrap();
            session::write_record(&candidate).unwrap();
            let result = replacement_result(&predecessor.id, &candidate.id);
            let mut operation = RespawnOperation {
                staged_first_prompt: true,
                launch_phase: Some(RespawnLaunchPhase::MayLaunch),
                ..operation(&predecessor.id, request_id)
            };
            let path = home
                .join("respawn-operations")
                .join(format!("{identity}.json"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            write_respawn_operation(&path, &operation).unwrap();
            assert!(staged_candidate_pending(&candidate).unwrap());
            recover_published_launches().unwrap();
            let recovered: RespawnOperation =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(recovered.result.as_ref(), Some(&result));
            assert!(recovered.successor_generation.is_none());
            write_respawn_operation(&path, &operation).unwrap();
            assert_eq!(
                staged_settlement_hint(&candidate),
                Some((predecessor.id.clone(), request_id.to_string()))
            );
            assert_eq!(staged_settlement_hint(&predecessor), None);
            assert!(succession_in_flight(&predecessor.id, Some(&candidate.id)));
            let daemon = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            std::fs::write(
                crate::paths::serve_info_path().unwrap(),
                serde_json::to_vec(&crate::serve::ServeInfo {
                    pid: std::process::id(),
                    addr: daemon.local_addr().unwrap().to_string(),
                    token: None,
                    isolated: false,
                })
                .unwrap(),
            )
            .unwrap();
            let predecessor_socket = predecessor.socket_path.clone();
            let server = std::thread::spawn(move || {
                let mut original_listener = Some(original_listener);
                for attempt in 0..3 {
                    let (mut stream, _) = crate::test_loopback::accept_http_request(
                        &daemon,
                        "GET /api/sessions?all=true&ended=false ",
                    );
                    let (status, body) = if attempt == 0 {
                        ("403 Forbidden", "{\"error\":\"fleet.observe denied\"}")
                    } else {
                        if attempt == 2 {
                            // the final census follows commit; simulate wrapper retirement.
                            close_socket(&predecessor_socket);
                            original_listener.take().unwrap().join().unwrap();
                        }
                        ("200 OK", "[]")
                    };
                    write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                }
            });
            let mut actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::HumanDevice,
                "fixture",
                session::now_ms(),
            );
            actor.grants.push(crate::authorization::ActorGrant {
                action: "session.stop".into(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let error = settle_request_on_daemon(
                &predecessor,
                RespawnSettleRequest {
                    request_id: request_id.into(),
                },
                &actor,
            )
            .unwrap_err();
            operation = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(operation.result.as_ref(), Some(&result));
            assert!(operation.successor_generation.is_none());
            let detail = format!("{error:#}");
            assert!(detail.contains("fleet.observe"), "{detail}");
            assert!(session::is_record_live_fresh(&predecessor));
            assert!(session::is_record_live_fresh(&candidate));
            assert!(staged_candidate_pending(&candidate).unwrap());
            complete_succession(&predecessor, &result, &mut operation, &path, &actor).unwrap();
            server.join().unwrap();
            assert_eq!(
                session::load_record(&predecessor.id)
                    .unwrap()
                    .successor_id
                    .as_deref(),
                Some(candidate.id.as_str())
            );
            assert!(!staged_candidate_pending(&candidate).unwrap());
            assert!(operation.custody_confirmed_at_ms.is_some());
            close_socket(&candidate.socket_path);
            listener.join().unwrap();
            let error = complete_succession(&predecessor, &result, &mut operation, &path, &actor)
                .unwrap_err();
            assert!(format!("{error:#}").contains("has exited"));
        }
    }

    #[test]
    fn exited_unconfirmed_candidate_returns_its_tasks_to_the_live_predecessor() {
        // the reaper took a staged candidate across a daemon restart, stranding the predecessor's tasks: replay refuses another launch, and the tasks go back to the live predecessor. a task a person had since claimed stays theirs.
        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let mut predecessor = record();
            predecessor.id = "s-old".into();
            predecessor.cwd = home.to_string_lossy().into_owned();
            predecessor.parent_id = None;
            predecessor.socket_path = crate::paths::socket_path(&predecessor.id).unwrap();
            let listener = live_socket(&predecessor.socket_path);
            let mut candidate = record();
            candidate.id = "s-new".into();
            candidate.cwd = predecessor.cwd.clone();
            candidate.parent_id = None;
            candidate.socket_path = crate::paths::socket_path(&candidate.id).unwrap();
            candidate.launch_token = Some("respawn-test-succession".into());
            session::write_record(&predecessor).unwrap();
            session::write_record(&candidate).unwrap();
            let tasks = crate::paths::global_tasks_dir().unwrap();
            let claim = |holder: &str| {
                let task = crate::tasks::create(
                    &tasks,
                    None,
                    crate::tasks::TaskPatch {
                        title: Some(format!("work for {holder}")),
                        ..Default::default()
                    },
                )
                .unwrap();
                crate::tasks::claim_unheld(&tasks, &task.id, holder, None).unwrap();
                task.id
            };
            let holder = |id: &str| crate::tasks::load_record(&tasks, id).unwrap().claimed_by;
            let moved = claim(&predecessor.id);
            let changed = claim(&predecessor.id);
            for id in [&moved, &changed] {
                let observed = crate::tasks::load_record(&tasks, id).unwrap();
                crate::tasks::transfer_ownership(
                    &tasks,
                    &observed,
                    &predecessor.id,
                    &candidate.id,
                    candidate.launch_token.as_deref(),
                    &mut Vec::new(),
                    &mut Vec::new(),
                )
                .unwrap();
            }
            // A same-holder replacement is a new claim, not the transfer's claim.
            crate::tasks::release(&tasks, &changed).unwrap();
            crate::tasks::claim_unheld(&tasks, &changed, &candidate.id, None).unwrap();
            let independent = claim(&candidate.id);
            let unrelated = claim(&predecessor.id);
            let observed = crate::tasks::load_record(&tasks, &unrelated).unwrap();
            crate::tasks::transfer_ownership(
                &tasks,
                &observed,
                &predecessor.id,
                &candidate.id,
                Some("respawn-other"),
                &mut Vec::new(),
                &mut Vec::new(),
            )
            .unwrap();
            let taken = claim("s-person");
            let assigned = crate::tasks::create(
                &tasks,
                None,
                crate::tasks::TaskPatch {
                    title: Some("assigned work".into()),
                    add_assignees: vec![predecessor.id.clone()],
                    ..Default::default()
                },
            )
            .unwrap();
            let changed_assignment = crate::tasks::create(
                &tasks,
                None,
                crate::tasks::TaskPatch {
                    title: Some("changed assignment".into()),
                    add_assignees: vec![predecessor.id.clone()],
                    ..Default::default()
                },
            )
            .unwrap();
            for task in [&assigned, &changed_assignment] {
                crate::tasks::transfer_ownership(
                    &tasks,
                    task,
                    &predecessor.id,
                    &candidate.id,
                    candidate.launch_token.as_deref(),
                    &mut Vec::new(),
                    &mut Vec::new(),
                )
                .unwrap();
            }
            for patch in [
                crate::tasks::TaskPatch {
                    remove_assignees: vec![candidate.id.clone()],
                    ..Default::default()
                },
                crate::tasks::TaskPatch {
                    add_assignees: vec![candidate.id.clone()],
                    ..Default::default()
                },
            ] {
                crate::tasks::apply_patch(&tasks, &changed_assignment.id, patch).unwrap();
            }
            let result = RespawnResult {
                resume_check: None,
                old_id: Some(predecessor.id.clone()),
                new_id: candidate.id.clone(),
                resumed: false,
                brief_resent: true,
            };
            assert!(session::is_record_live_fresh(&predecessor));
            assert!(!session::is_record_live_fresh(&candidate));
            let error = settle_custody(&predecessor, &result).unwrap_err();
            assert!(format!("{error:#}").contains("has exited"));
            assert_eq!(holder(&moved).as_deref(), Some("s-old"));
            assert_eq!(holder(&changed).as_deref(), Some("s-new"));
            assert_eq!(holder(&independent).as_deref(), Some("s-new"));
            assert_eq!(holder(&unrelated).as_deref(), Some("s-new"));
            assert_eq!(holder(&taken).as_deref(), Some("s-person"));
            assert_eq!(
                crate::tasks::load_record(&tasks, &assigned.id)
                    .unwrap()
                    .assignees,
                vec!["s-old"]
            );
            assert_eq!(
                crate::tasks::load_record(&tasks, &changed_assignment.id)
                    .unwrap()
                    .assignees,
                vec!["s-new"]
            );
            close_socket(&predecessor.socket_path);
            listener.join().unwrap();
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
            let mut candidate = record();
            candidate.launch_token = Some("respawn-missing-receipt".into());
            assert!(staged_candidate_pending(&candidate).is_err());
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::temp_state_home();
            let mut parent = record();
            parent.id = "restore-parent".into();
            parent.parent_id = None;
            parent.events_path = home.join("parent.events");
            parent.state = State::Exited;
            parent.pid = 0;
            parent.socket_path = home.join("parent.sock");
            let actor = crate::events::ActionActor::system("test");
            for (id, cause) in [
                (
                    "cascade-child",
                    crate::events::ActionCause::Cascade {
                        ancestor_id: parent.id.clone(),
                        root_actor: actor.clone(),
                        reason: None,
                    },
                ),
                (
                    "independent-child",
                    crate::events::ActionCause::Direct { reason: None },
                ),
            ] {
                let mut child = record();
                child.id = id.into();
                child.parent_id = Some(parent.id.clone());
                child.events_path = crate::paths::events_path(&child.scope, &child.id).unwrap();
                child.socket_path = home.join(format!("{id}.sock"));
                child.pid = 0;
                child.state = State::Exited;
                child.exited_at_ms = Some(2);
                crate::events::record_action(
                    &child.id,
                    &child.scope,
                    &child.events_path,
                    crate::events::SessionActionKind::Stop,
                    actor.clone(),
                    cause,
                    None,
                )
                .unwrap();
                let path = crate::paths::archived_record_path(&child.scope, &child.id).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, serde_json::to_vec(&child).unwrap()).unwrap();
            }
            crate::events::record_action(
                &parent.id,
                &parent.scope,
                &parent.events_path,
                crate::events::SessionActionKind::Stop,
                actor,
                crate::events::ActionCause::Direct { reason: None },
                None,
            )
            .unwrap();
            let stopped = stopped_children(&parent).unwrap();
            assert_eq!(stopped.len(), 1);
            assert_eq!(stopped[0].id, "cascade-child");
            assert_eq!(stopped[0].started_at_ms, 1);
            assert_eq!(stopped[0].parent_id.as_deref(), Some("restore-parent"));
            let operation = RespawnOperation {
                stopped_children: Some(stopped),
                ..operation(&parent.id, "restore-request")
            };
            let agent = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::AgentSession,
                "worker",
                session::now_ms(),
            );
            assert!(restore_stopped_children(&operation, &agent).is_err());
        }

        {
            crate::test_env::with_temp_team_machine_home(|home| {
                use crate::agent_desired_state::{self, DesiredRuntimeState};
                use crate::authorization::{Action, Actor, ActorGrant, ActorKind};
                let machine = agent_desired_state::this_machine_id().expect("fixture machine");
                let mut target = record();
                target.machine_id = Some(machine.clone());
                target.agent = Some("global:standing".into());
                target.lifecycle_managed = true;
                target.launch_actor_kind = Some(ActorKind::LocalCli);
                target.state = State::Exited;
                target.events_path = home.join("standing.events.jsonl");
                let mut actor =
                    Actor::unprivileged(ActorKind::AgentSession, "manager", session::now_ms());
                actor.grants.push(ActorGrant {
                    action: Action::SessionStop.as_str().into(),
                    scope: crate::config_engine::PermissionScope::Relationship(
                        crate::config_engine::RelationshipScope::Network,
                    ),
                });
                authorize_succession(&target, &actor)
                    .expect("repair desired-running managed session");
                agent_desired_state::set("global:standing", &machine, DesiredRuntimeState::Stopped)
                    .expect("owner stops agent");
                let request = serde_json::from_str("{}").expect("empty respawn request");
                let error = respawn_record_on_daemon(&target, request, &actor).unwrap_err();
                assert!(
                    error.to_string().contains("only a human can restart"),
                    "{error:#}"
                );
                let error = settle_request_on_daemon(
                    &target,
                    RespawnSettleRequest {
                        request_id: "pending-repair".into(),
                    },
                    &actor,
                )
                .unwrap_err();
                assert!(
                    error.to_string().contains("only a human can restart"),
                    "{error:#}"
                );
                assert!(!home.join("respawn-operations").exists());
                assert_eq!(
                    agent_desired_state::get("global:standing", &machine).unwrap(),
                    DesiredRuntimeState::Stopped
                );
                agent_desired_state::set("global:standing", &machine, DesiredRuntimeState::Running)
                    .expect("desired-running fixture");
                crate::events::record_action(
                    &target.id,
                    &target.scope,
                    &target.events_path,
                    crate::events::SessionActionKind::Stop,
                    crate::events::ActionActor::Principal {
                        actor_kind: ActorKind::HumanDevice,
                        id: "owner".into(),
                        machine_id: Some(machine),
                        label: None,
                    },
                    crate::events::ActionCause::Direct { reason: None },
                    None,
                )
                .expect("direct human stop receipt");
                assert!(
                    authorize_succession(&target, &actor)
                        .unwrap_err()
                        .to_string()
                        .contains("only a human can restart")
                );
                actor.kind = ActorKind::HumanDevice;
                authorize_succession(&target, &actor).expect("explicit human start authority");
                actor.kind = ActorKind::Service;
                assert!(authorize_succession(&target, &actor).is_err());
                actor.id = "daemon-client@mc-test".into();
                authorize_succession(&target, &actor)
                    .expect("the app that stopped a session can bring it back");
                actor.grants.clear();
                assert!(authorize_succession(&target, &actor).is_err());
            });
        }
    }

    #[test]
    fn exited_unconfirmed_candidate_retires_only_after_obligations_clear() {
        use crate::authorization::{Action, Actor, ActorGrant, ActorKind};
        use std::io::Write;

        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let machine = crate::machine::Machine::load_or_init()
            .unwrap()
            .id()
            .to_string();
        let mut predecessor = record();
        predecessor.id = "s-old".into();
        predecessor.machine_id = Some(machine.clone());
        predecessor.cwd = home.to_string_lossy().into_owned();
        predecessor.parent_id = None;
        predecessor.socket_path = crate::paths::socket_path(&predecessor.id).unwrap();
        let listener = live_socket(&predecessor.socket_path);
        let request_id = "terminal-test";
        let identity = crate::federation::sha256_hex(
            &serde_json::to_vec(&(&predecessor.id, request_id)).unwrap(),
        );
        let token = format!("respawn-{identity}");
        let mut child = record();
        child.id = "s-new".into();
        child.machine_id = Some(machine);
        child.cwd = predecessor.cwd.clone();
        child.parent_id = None;
        child.pid = 0;
        child.wrapper_pid = None;
        child.socket_path = crate::paths::socket_path(&child.id).unwrap();
        child.state = State::Exited;
        child.exited_at_ms = Some(session::now_ms());
        child.finished_at_ms = None;
        child.launch_token = Some(token.clone());
        session::write_record(&predecessor).unwrap();
        session::write_record(&child).unwrap();
        let operation = RespawnOperation {
            fingerprint: "fixture".into(),
            result: Some(replacement_result(&predecessor.id, &child.id)),
            predecessor_started_at_ms: Some(predecessor.started_at_ms),
            successor_generation: Some(
                crate::git_operations::AdoptionSession::read(&child).unwrap(),
            ),
            staged_first_prompt: true,
            launch_phase: Some(RespawnLaunchPhase::MayLaunch),
            ..operation(&predecessor.id, request_id)
        };
        let path = home
            .join("respawn-operations")
            .join(format!("{identity}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_respawn_operation(&path, &operation).unwrap();
        crate::launch_attempt::begin(&token)
            .unwrap()
            .finish(&Ok(child.id.clone()));
        let tasks = crate::paths::global_tasks_dir().unwrap();
        let task = crate::tasks::create(
            &tasks,
            None,
            crate::tasks::TaskPatch {
                title: Some("independent work".into()),
                add_assignees: vec![child.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        let mut actor = Actor::unprivileged(ActorKind::HumanDevice, "fixture", session::now_ms());
        actor.grants.push(ActorGrant {
            action: Action::SessionStop.as_str().into(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Network,
            ),
        });
        let request = || RespawnAbandonRequest {
            request_id: request_id.into(),
            reason: "terminal fixture".into(),
        };
        // the fixture owns no producer processes; host processes are outside its isolated home.
        let abandon =
            || abandon_request_with_process_census(&predecessor, request(), &actor, || Ok(vec![]));
        let error = abandon().unwrap_err();
        assert!(format!("{error:#}").contains("task or child obligations"));
        assert!(succession_in_flight(&predecessor.id, Some(&child.id)));
        crate::tasks::apply_patch(
            &tasks,
            &task.id,
            crate::tasks::TaskPatch {
                status: Some(crate::tasks::TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        let daemon = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            crate::paths::serve_info_path().unwrap(),
            serde_json::to_vec(&crate::serve::ServeInfo {
                pid: std::process::id(),
                addr: daemon.local_addr().unwrap().to_string(),
                token: None,
                isolated: false,
            })
            .unwrap(),
        )
        .unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = crate::test_loopback::accept_http_request(
                    &daemon,
                    "GET /api/sessions?all=true&ended=false ",
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
                )
                .unwrap();
            }
        });
        let error = abandon_request_with_process_census(&predecessor, request(), &actor, || {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert!(
            error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| { error.kind() == std::io::ErrorKind::PermissionDenied }),
            "{error:#}"
        );
        assert!(succession_in_flight(&predecessor.id, Some(&child.id)));
        assert!(abandon().unwrap().abandoned_now);
        server.join().unwrap();
        assert!(!succession_in_flight(&predecessor.id, Some(&child.id)));
        let retired: RespawnOperation =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(matches!(
            respawn_operation_outcome(&path, &retired),
            RespawnRequestOutcome::Abandoned { .. }
        ));
        assert!(!abandon().unwrap().abandoned_now);
        close_socket(&predecessor.socket_path);
        listener.join().unwrap();
    }

    fn record() -> SessionRecord {
        serde_json::from_value(serde_json::json!({
            "id": "ab-respawn-test",
            "pid": 123,
            "machine_id": crate::machine::this_machine_id(),
            "command": ["codex"],
            "cwd": "/tmp",
            "scope": "tmp",
            "harness": Harness::Codex,
            "kind": SessionKind::Worker,
            "headless": true,
            "state": State::Idle,
            "wrapper_protocol_version": crate::session::WRAPPER_PROTOCOL_CURRENT,
            "build_sha_short": "test-build",
            "permissions": "global:test",
            "parent_id": "ab-parent",
            "harness_session_id": "codex-thread",
            "started_at_ms": 1,
            "last_state_change_ms": 1,
            "socket_path": "/tmp/ab-respawn-test.sock",
            "pty_log_path": "/tmp/pty.log",
            "events_path": "/tmp/events.jsonl",
            "summary_path": "/tmp/summary.md",
        }))
        .unwrap()
    }

    fn refused_record(runner_group: Option<&str>) -> SessionRecord {
        let mut rec = record();
        rec.runner = Some("codex".to_string());
        rec.runner_options = BTreeMap::from([(
            "model".to_string(),
            crate::config_engine::OptionValue::String("gpt-test".to_string()),
        )]);
        rec.provider_env = BTreeMap::from([("CODEX_HOME".to_string(), "/refused".to_string())]);
        rec.launch_account = Some(LaunchAccountMetadata {
            provider: "codex".to_string(),
            requested: "active".to_string(),
            strategy: crate::accounts::AccountRoutingStrategy::RoundRobin,
            pool: vec!["work".to_string(), "spare".to_string()],
            name: Some("work".to_string()),
            home: Some("/refused".to_string()),
            service_tier: None,
            fallback_reason: None,
            status_at_start: crate::accounts::AccountStatus::Active,
            project_id: None,
        });
        rec.launch_receipt = Some(
            serde_json::from_value(serde_json::json!({
                "schema": 1, "route_id": "r", "machine_id": "m", "catalog_revision": "c",
                "capability_revision": "c", "harness_descriptor_revision": "h",
                "provider_id": "p", "runner_id": "codex", "harness": "codex",
                "transport_kind": "t", "mode": "control", "support_snapshot": {},
                "descriptor_hash": "d", "resolved_at_ms": 1, "runner_group": runner_group,
            }))
            .unwrap(),
        );
        rec
    }

    fn reroute_request(rec: &SessionRecord) -> crate::commands::spawn::SpawnRequest {
        spawn_request_from_record(rec, false, None, LaunchSpec::default(), false, true).unwrap()
    }

    #[test]
    fn reroute_resolver_preserves_effort_intent_across_mixed_runner_schemas() {
        use crate::config_engine::OptionValue;
        use std::os::unix::fs::PermissionsExt;

        let mut env = crate::test_env::EnvGuard::new();
        let home = env.set_temp_state_home();
        for provider in ["muse", "grok", "codex"] {
            let provider = AccountProvider::named(provider);
            env.remove_var(provider.direct_path_env());
            env.remove_var(provider.home_env());
            env.remove_var(format!(
                "TM_{}_ACCOUNT",
                provider.as_str().to_ascii_uppercase()
            ));
            env.remove_var(format!(
                "{}_ACTIVE_ACCOUNT",
                provider.as_str().to_ascii_uppercase()
            ));
        }
        let repo = tempfile::tempdir().unwrap();
        let write = |path: &str, body: &str| {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        let marker = home.path().join("backend-was-invoked");
        for (adapter, model, default, efforts) in [
            ("muse", "muse-fixture", "max", vec!["medium", "max"]),
            (
                "grok",
                "grok-fixture",
                "high",
                vec!["low", "medium", "high"],
            ),
            (
                "codex",
                "gpt-6.1-sol",
                "high",
                vec!["low", "medium", "high", "xhigh"],
            ),
        ] {
            let program = home.path().join("bin").join(adapter);
            write(
                &format!("bin/{adapter}"),
                &format!("#!/bin/sh\ntouch '{}'\nexit 99\n", marker.display()),
            );
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            write(&format!("config/runners/{adapter}.yaml"), &serde_json::json!({
                "schema": 1, "adapter": adapter, "account_provider": adapter,
                "command": [program], "mode": "control", "capture_provider_raw": false,
                "options": {
                    "model": {"type": "enum", "label": "Model", "values": [{"value": model, "label": model}]},
                    "effort": {"type": "enum", "label": "Effort", "values": efforts.iter().map(|effort| serde_json::json!({"value": effort, "label": effort})).collect::<Vec<_>>()}
                },
                "defaults": {"model": model, "effort": default},
                "presentation": {"label": adapter}
            }).to_string());
        }
        for (provider, account) in [("muse", "work"), ("codex", "work"), ("codex", "spare")] {
            write(&format!("{provider}-{account}/auth.json"), "{}");
        }
        write(
            "grok-work/auth.json",
            r#"{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"example","user_id":"fixture"}}"#,
        );
        let mut engine = serde_json::json!({
            "schema": 1,
            "runner_groups": {
                "mixed": {"who": ["muse-max", "grok-medium", "codex-sol-low"]},
                "same": ["codex-sol-high"]
            },
            "accounts": {"default_strategy": "round_robin", "providers": {
                "muse": {"default_account": "work", "accounts": {"work": {"home": home.path().join("muse-work")}}},
                "grok": {"default_account": "work", "accounts": {"work": {"home": home.path().join("grok-work")}}},
                "codex": {"default_account": "work", "accounts": {
                    "work": {"home": home.path().join("codex-work")},
                    "spare": {"home": home.path().join("codex-spare")}
                }}
            }}
        });
        write("config/engine.yaml", &engine.to_string());
        write(
            "config/permissions/test.yaml",
            "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
        );
        write(
            "config/profiles/worker/profile.md",
            &tier_agent("Worker", "group: mixed"),
        );
        let mut actor = crate::authorization::Actor::unprivileged(
            crate::authorization::ActorKind::AgentSession,
            "fixture-parent",
            session::now_ms(),
        );
        actor.grants.push(crate::authorization::ActorGrant {
            action: "session.spawn".into(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Network,
            ),
        });
        let make_record =
            |runner: &str, effort: &str, explicit: Option<bool>, group: &str, agent: bool| {
                let mut rec = refused_record(Some(group));
                rec.scope = crate::scope::resolve(repo.path());
                rec.cwd = repo.path().to_string_lossy().into_owned();
                rec.permissions = Some("global:test".into());
                rec.agent = agent.then(|| "worker".into());
                rec.runner = Some(runner.into());
                rec.harness = Harness::parse(runner).unwrap();
                rec.runner_options = inherited_options("unrelated-old-model", effort);
                let account = rec.launch_account.as_mut().unwrap();
                account.provider = runner.into();
                account.home = Some(
                    home.path()
                        .join(format!("{runner}-work"))
                        .to_string_lossy()
                        .into_owned(),
                );
                let receipt = rec.launch_receipt.as_mut().unwrap();
                receipt.runner_id = runner.into();
                receipt.effort_is_explicit = explicit;
                rec.chat_controls.restart_policy = Some(session::RestartPolicy::SameGroup);
                rec
            };
        let resolve = |rec: &SessionRecord, override_effort: Option<&str>| {
            let request = spawn_request_from_record(
                rec,
                false,
                None,
                LaunchSpec {
                    options: override_effort
                        .map(|value| {
                            BTreeMap::from([("effort".into(), OptionValue::String(value.into()))])
                        })
                        .unwrap_or_default(),
                    ..Default::default()
                },
                false,
                true,
            )
            .unwrap();
            super::resolve_replacement_request(
                rec,
                &request,
                &actor,
                true,
                override_effort.is_some(),
                false,
                false,
            )
        };
        let assert_launch = |resolved: &crate::commands::spawn::SpawnRequest,
                             runner: &str,
                             effort: &str,
                             explicit: Option<bool>| {
            assert_eq!(resolved.runner.as_deref(), Some(runner));
            let options: BTreeMap<String, OptionValue> =
                serde_json::from_str(&resolved.env["TM_RUNNER_OPTIONS"]).unwrap();
            assert_eq!(
                options.get("effort"),
                Some(&OptionValue::String(effort.into()))
            );
            let receipt: crate::config_engine::LaunchReceipt =
                serde_json::from_str(&resolved.env["TM_LAUNCH_RECEIPT"]).unwrap();
            assert_eq!(receipt.effort_is_explicit, explicit);
            assert_ne!(receipt.model.as_deref(), Some("unrelated-old-model"));
        };

        write(
            "config/permissions/manager.yaml",
            "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n  - action: policy.write\n    scope: network\n",
        );
        write(
            "config/profiles/coordinator-test/profile.md",
            &tier_agent("Coordinator", "runner: codex").replace("global:test", "global:manager"),
        );
        let mut predecessor = make_record("codex", "high", Some(true), "same", true);
        predecessor.agent = Some("global:coordinator-test".into());
        predecessor.permissions = Some("global:manager".into());
        predecessor.runner_options = inherited_options("gpt-6.1-sol", "high");
        let same = spawn_request_from_record(
            &predecessor,
            false,
            None,
            LaunchSpec::default(),
            false,
            false,
        )
        .unwrap();
        let mut large_actor = actor.clone();
        large_actor.large_model = true;
        assert!(
            super::resolve_replacement_request(
                &predecessor,
                &same,
                &large_actor,
                false,
                false,
                false,
                false
            )
            .is_err()
        );
        crate::test_loopback::serve_idle_fleet();
        let replacement = super::resolve_replacement_request(
            &predecessor,
            &same,
            &large_actor,
            false,
            false,
            true,
            false,
        )
        .unwrap();
        assert_eq!(replacement.agent, predecessor.agent);
        assert_eq!(
            replacement
                .launch_account
                .as_ref()
                .and_then(|account| account.name.as_deref()),
            Some("work"),
        );
        let mut different = same;
        different.agent = Some("worker".into());
        different.permissions = Some("global:manager".into());
        assert!(
            super::resolve_replacement_request(
                &predecessor,
                &different,
                &large_actor,
                false,
                false,
                true,
                false
            )
            .is_err()
        );

        write(
            "config/permissions/worker.yaml",
            "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
        );
        predecessor.agent = None;
        let reselect = |selector: &str, permissions: Option<&str>| {
            spawn_request_from_record(
                &predecessor,
                false,
                Some("carry on with the handoff".to_string()),
                LaunchSpec {
                    who: vec![selector.parse().unwrap()],
                    permissions: permissions.map(str::to_string),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap()
        };
        let resolve_with = |request: &_, actor: &_| {
            super::resolve_replacement_request(
                &predecessor,
                request,
                actor,
                false,
                false,
                false,
                false,
            )
        };
        let model = reselect("model:codex-sol-high", None);
        let error = resolve_with(&model, &actor).unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot delegate"),
            "{error:#}"
        );
        large_actor.grants.push(crate::authorization::ActorGrant {
            action: "policy.write".into(),
            scope: crate::config_engine::PermissionScope::Relationship(
                crate::config_engine::RelationshipScope::Network,
            ),
        });
        for request in [model, reselect("group:same", None)] {
            let resolved = resolve_with(&request, &large_actor).unwrap();
            let receipt: crate::config_engine::LaunchReceipt =
                serde_json::from_str(&resolved.env["TM_LAUNCH_RECEIPT"]).unwrap();
            assert_eq!(receipt.permission_set.as_deref(), Some("global:manager"));
        }
        let narrowed = resolve_with(
            &reselect("model:codex-sol-high", Some("global:worker")),
            &actor,
        )
        .unwrap();
        assert_eq!(narrowed.permissions.as_deref(), Some("global:worker"));
        let mut grouped = reselect("profile:worker", None);
        grouped.who.clear();
        grouped.agent = Some("global:worker".into());
        grouped.group = Some("same".into());
        let chosen = resolve_with(&grouped, &actor).unwrap();
        assert_eq!(chosen.runner.as_deref(), Some("codex"));
        assert_eq!(chosen.agent, grouped.agent);
        for launch in [
            chosen,
            resolve_with(&reselect("profile:worker", None), &actor).unwrap(),
        ] {
            let receipt: crate::config_engine::LaunchReceipt =
                serde_json::from_str(&launch.env["TM_LAUNCH_RECEIPT"]).unwrap();
            assert_eq!(receipt.permission_set.as_deref(), Some("global:test"));
        }

        write(
            "accounts/state.json",
            r#"{"statuses":{
                "codex:work":{"provider":"codex","account":"work","status":"quota_exceeded","source":"manual"},
                "codex:spare":{"provider":"codex","account":"spare","status":"active","source":"manual"}
            }}"#,
        );
        let mut wedged = make_record("codex", "xhigh", Some(true), "same", false);
        wedged.harness = Harness::Codex;
        wedged.harness_session_id = Some("fixture-native-thread".into());
        wedged.runner_options = inherited_options("gpt-6.1-sol", "xhigh");
        write(
            "config/profiles/pinned-test/profile.md",
            &tier_agent("Pinned", "runner: codex\naccount: work"),
        );
        wedged.agent = Some("global:pinned-test".into());
        let mut person = actor.clone();
        person.kind = crate::authorization::ActorKind::HumanDevice;
        let request =
            spawn_request_from_record(&wedged, false, None, LaunchSpec::default(), false, false)
                .unwrap();
        let pinned =
            resolve_replacement_request(&wedged, &request, &person, false, false, false, false)
                .unwrap();
        preflight_replacement(&wedged, &person, false, false, &pinned).unwrap();
        assert_eq!(
            pinned
                .launch_account
                .as_ref()
                .and_then(|account| account.name.as_deref()),
            Some("work")
        );
        let mut request = request;
        request.account = Some("spare".into());
        let switched =
            resolve_replacement_request(&wedged, &request, &person, false, false, false, false)
                .unwrap();
        preflight_replacement(&wedged, &person, false, false, &switched).unwrap();
        assert_eq!(
            switched
                .launch_account
                .as_ref()
                .and_then(|account| account.name.as_deref()),
            Some("spare")
        );
        std::fs::remove_file(home.path().join("accounts/state.json")).unwrap();

        // the canonical sender distinguishes caller input from effective defaults.
        let rec = make_record("muse", "max", None, "mixed", false);
        for effort in [None, Some("medium")] {
            let mut request = reroute_request(&rec);
            request.options = effort
                .map(|effort| {
                    BTreeMap::from([("effort".into(), OptionValue::String(effort.into()))])
                })
                .unwrap_or_default();
            let resolved = crate::commands::spawn::resolved_spawn_request_for_actor(
                &request, false, &actor, None,
            )
            .unwrap();
            assert_launch(&resolved, "grok", "medium", Some(effort.is_some()));
        }
        let mut raw_effort = reroute_request(&rec);
        raw_effort.command = vec!["--effort=low".into()];
        let resolved = crate::commands::spawn::resolved_spawn_request_for_actor(
            &raw_effort,
            false,
            &actor,
            None,
        )
        .unwrap();
        assert_launch(&resolved, "grok", "medium", None);
        let legacy = rec.launch_receipt.as_ref().unwrap();
        let json = serde_json::to_value(legacy).unwrap();
        assert!(json.get("effort_is_explicit").is_none());
        assert_eq!(
            &serde_json::from_value::<crate::config_engine::LaunchReceipt>(json).unwrap(),
            legacy
        );

        for agent in [false, true] {
            let rec = make_record("muse", "max", None, "mixed", agent);
            let error = resolve(&rec, None).unwrap_err();
            assert!(
                format!("{error:#}").contains("session harness"),
                "{error:#}"
            );
        }

        std::fs::remove_file(home.path().join("muse-work/auth.json")).unwrap();
        for binding in ["agent", "group", "ad-hoc"] {
            let mut rec = make_record("codex", "medium", Some(false), "mixed", binding == "agent");
            rec.chat_controls.restart_policy = None;
            rec.runner_options
                .insert("model".into(), OptionValue::String("gpt-6.1-sol".into()));
            if binding == "ad-hoc" {
                rec.launch_receipt.as_mut().unwrap().runner_group = None;
            }
            let resolved = resolve(&rec, None).unwrap();
            assert_launch(&resolved, "codex", "medium", Some(false));
            assert_eq!(
                resolved.launch_account.unwrap().name.as_deref(),
                Some("spare")
            );
        }
        // explicit manager replacements can still select another model.
        let mut ad_hoc = make_record("codex", "xhigh", Some(true), "mixed", false);
        ad_hoc.launch_receipt.as_mut().unwrap().runner_group = None;
        let manual = spawn_request_from_record(
            &ad_hoc,
            false,
            None,
            LaunchSpec {
                runner: Some("grok".into()),
                options: inherited_options("grok-fixture", "medium"),
                ..Default::default()
            },
            false,
            false,
        )
        .unwrap();
        let manual =
            super::resolve_replacement_request(&ad_hoc, &manual, &actor, false, true, false, false)
                .unwrap();
        assert_launch(&manual, "grok", "medium", Some(true));
        write("muse-work/auth.json", "{}");

        // no account on the original harness: do not select another one.
        std::fs::remove_file(home.path().join("grok-work/auth.json")).unwrap();
        let rec = make_record("grok", "medium", None, "mixed", false);
        assert!(resolve(&rec, None).is_err());
        for explicit in [None, Some(false), Some(true)] {
            let rec = make_record("codex", "medium", explicit, "same", false);
            let resolved = resolve(&rec, None).unwrap();
            assert_launch(
                &resolved,
                "codex",
                if explicit == Some(false) {
                    "high"
                } else {
                    "medium"
                },
                explicit,
            );
            assert_eq!(
                resolved.launch_account.unwrap().name.as_deref(),
                Some("spare")
            );
        }
        // the recorded account lost access after the original launch.
        engine["accounts"]["providers"]["codex"]["accounts"]["work"]["unsupported_models"] =
            serde_json::json!(["gpt-6.1-sol"]);
        write("config/engine.yaml", &engine.to_string());
        for explicit in [None, Some(false), Some(true)] {
            let mut rec = make_record("codex", "medium", explicit, "same", false);
            rec.runner_options
                .insert("model".into(), OptionValue::String("gpt-6.1-sol".into()));
            let request =
                spawn_request_from_record(&rec, false, None, LaunchSpec::default(), false, false)
                    .unwrap();
            let resolved = super::resolve_replacement_request(
                &rec, &request, &actor, false, false, false, false,
            )
            .unwrap();
            assert_launch(&resolved, "codex", "medium", explicit);
            assert_eq!(
                resolved.launch_account.unwrap().name.as_deref(),
                Some("spare")
            );
            assert!(resolved.env["CODEX_HOME"].ends_with("/codex-spare"));
            rec.id = format!(
                "fixture-resume-{}",
                match explicit {
                    None => "unknown",
                    Some(false) => "default",
                    Some(true) => "explicit",
                }
            );
            session::write_record(&rec).unwrap();
            let request =
                crate::commands::resume::resume_spawn_request(&rec, Vec::new(), None, None, false)
                    .unwrap();
            let resolved = crate::commands::spawn::resolved_spawn_request_for_actor(
                &request, false, &actor, None,
            )
            .unwrap();
            assert_launch(&resolved, "codex", "medium", explicit);
            assert_eq!(
                resolved.launch_account.unwrap().name.as_deref(),
                Some("work")
            );
        }
        write(
            "config/hooks.yaml",
            r#"
runner:
  tier_rules:
    - name: fixture-xl
      model_regex: sol
      effort_regex: xhigh
      use_instead: high
      allow_documented_authority: true
"#,
        );
        for explicit in [None, Some(true)] {
            let mut rec = make_record("codex", "xhigh", explicit, "same", false);
            rec.chat_controls.restart_policy = None;
            rec.runner_options
                .insert("model".into(), OptionValue::String("gpt-6.1-sol".into()));
            let error = resolve(&rec, None).unwrap_err();
            assert!(format!("{error:#}").contains("fixture-xl"), "{error:#}");
            rec.tier_authority = Some("approved fixture authority".into());
            assert_launch(&resolve(&rec, None).unwrap(), "codex", "xhigh", explicit);
        }
        // exhausted fallback accounts cannot become eligible through an effort repair.
        let statuses: BTreeMap<_, _> = ["work", "spare"]
            .into_iter()
            .map(|account| {
                (
                    format!("codex:{account}"),
                    serde_json::json!({"provider": "codex", "account": account,
                "status": "rate_limited", "source": "manual",
                "reset_at_ms": session::now_ms() + 3_600_000}),
                )
            })
            .collect();
        write(
            "accounts/state.json",
            &serde_json::json!({"statuses": statuses}).to_string(),
        );
        let rec = make_record("muse", "max", None, "mixed", false);
        let error = resolve(&rec, None).unwrap_err();
        assert!(
            format!("{error:#}").contains("session harness"),
            "{error:#}"
        );
        assert!(!marker.exists(), "resolution must never invoke a backend");
    }

    #[test]
    fn replacement_launch_retains_routing_intent_and_runner_identity() {
        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let runners_dir = home.path().join("config/runners");
            std::fs::create_dir_all(&runners_dir).unwrap();
            std::fs::write(
            runners_dir.join("codex.yaml"),
            "schema: 1\nadapter: codex\ncommand: [codex]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: codex\n",
        )
        .unwrap();
            std::fs::write(
            runners_dir.join("grok.yaml"),
            "schema: 1\nadapter: grok\ncommand: [grok]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: grok\n",
        )
        .unwrap();
            let cwd = home.path().join("repo");
            std::fs::create_dir_all(&cwd).unwrap();

            let mut rec = record();
            rec.harness = Harness::Codex;
            rec.runner = Some("codex".into());
            rec.cwd = cwd.to_string_lossy().into_owned();
            rec.execution_target = Some(crate::execution_target::Binding {
                id: "builder-2".into(),
                adapter: std::path::PathBuf::from("/tmp/builder-2.sh"),
                config: serde_json::Value::Null,
                state: serde_json::Value::Null,
            });

            let to_local = spawn_request_from_record(
                &rec,
                false,
                Some("handoff".into()),
                LaunchSpec {
                    who: vec!["model:grok".parse().unwrap()],
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();
            assert_eq!(to_local.execution_target, None);
            let placement_local =
                crate::commands::spawn::placement_request(&to_local, "local-mac".into(), None)
                    .unwrap();
            // the predecessor record here is not live, so it frees no slot for its successor
            assert!(!placement_local.replacement);
            assert!(placement_local.requires_local_shell);
            assert_eq!(placement_local.execution_target, None);

            let keep_remote = spawn_request_from_record(
                &rec,
                false,
                Some("handoff".into()),
                LaunchSpec::default(),
                false,
                false,
            )
            .unwrap();
            assert_eq!(keep_remote.execution_target.as_deref(), Some("builder-2"));
            let placement_remote =
                crate::commands::spawn::placement_request(&keep_remote, "local-mac".into(), None)
                    .unwrap();
            assert!(!placement_remote.replacement);
            assert!(!placement_remote.requires_local_shell);
            assert_eq!(
                placement_remote.execution_target.as_deref(),
                Some("builder-2")
            );

            rec.harness_session_id = Some("native-thread".into());
            for target in [None, Some("builder-2".to_string())] {
                let resume = spawn_request_from_record(
                    &rec,
                    true,
                    None,
                    LaunchSpec {
                        account: Some("alternate".into()),
                        execution_target: target,
                        ..Default::default()
                    },
                    false,
                    false,
                )
                .unwrap();
                let placement =
                    crate::commands::spawn::placement_request(&resume, "local-mac".into(), None)
                        .unwrap();
                assert!(!placement.requires_local_shell);
                assert_eq!(placement.execution_target.as_deref(), Some("builder-2"));
                assert_eq!(placement.account.as_deref(), Some("alternate"));
                assert_eq!(resume.adopt_session_id.as_deref(), Some(rec.id.as_str()));
            }
        }

        {
            let (_guard, _home) = crate::test_env::EnvGuard::isolated_home();
            crate::accounts::record_test_account_status(
                &AccountProvider::parse("codex").unwrap(),
                "work",
                crate::accounts::AccountStatus::QuotaExceeded,
                Some(0.0),
                Some(0.0),
                None,
                "manual",
            )
            .unwrap();
            let fresh = spawn_request_from_record(
                &refused_record(None),
                false,
                None,
                LaunchSpec::default(),
                false,
                false,
            )
            .unwrap();
            assert_eq!(fresh.runner.as_deref(), Some("codex"));
            assert_eq!(fresh.account, None);
            assert!(fresh.launch_account.is_none());
            assert!(!fresh.env.contains_key("CODEX_HOME"));
        }

        {
            let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
            let write = |path: &str, body: &str| {
                let path = home.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, body).unwrap();
            };
            write(
            "config/engine.yaml",
            &serde_json::json!({
                "schema": 1, "lane_profile": "global:lead", "runner_groups": {"large": ["codex"]},
                "accounts": {"providers": {"codex": {"default_account": "spare", "accounts": {
                    "spare": {"home": home.join("codex-spare")}
                }}}}
            })
            .to_string(),
        );
            write("codex-spare/auth.json", "{}");
            write(
                "config/runners/codex.yaml",
                "schema: 1\nadapter: codex\naccount_provider: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: false\npresentation: {label: Codex}\n",
            );
            write(
                "config/profiles/lead/profile.md",
                &tier_agent("Lead", "group: large").replace("global:test", "global:manager"),
            );
            write("config/permissions/manager.yaml", "schema: 1\ngrants: []\n");
            let mut lead = refused_record(None);
            lead.cwd = home.path().display().to_string();
            lead.permissions = Some("global:manager".into());
            lead.runner = Some("claude".into());
            lead.harness = Harness::Claude;
            lead.launch_receipt.as_mut().unwrap().lane_task = Some("t-lane".into());
            lead.launch_account.as_mut().unwrap().provider = "claude".into();
            lead.chat_controls.restart_policy = Some(session::RestartPolicy::SameGroup);
            crate::accounts::record_test_account_status(
                &AccountProvider::parse("claude").unwrap(),
                "work",
                crate::accounts::AccountStatus::QuotaExceeded,
                Some(0.0),
                Some(0.0),
                None,
                "manual",
            )
            .unwrap();

            let mut launch = LaunchSpec::default();
            assert!(route_exhausted_lead(&lead, &mut launch).unwrap());
            let request =
                spawn_request_from_record(&lead, false, None, launch, false, true).unwrap();
            let mut actor = crate::authorization::Actor::unprivileged(
                crate::authorization::ActorKind::LocalCli,
                "fixture-owner",
                session::now_ms(),
            );
            actor.grants.push(crate::authorization::ActorGrant {
                action: "session.spawn".into(),
                scope: crate::config_engine::PermissionScope::Relationship(
                    crate::config_engine::RelationshipScope::Network,
                ),
            });
            let replacement =
                resolve_replacement_request(&lead, &request, &actor, true, false, false, true)
                    .unwrap();
            let receipt: crate::config_engine::LaunchReceipt =
                serde_json::from_str(&replacement.env["TM_LAUNCH_RECEIPT"]).unwrap();
            assert_eq!(replacement.runner.as_deref(), Some("codex"));
            assert_eq!(receipt.permission_set.as_deref(), Some("global:manager"));
            assert_eq!(receipt.lane_task.as_deref(), Some("t-lane"));
            assert_eq!(
                replacement.launch_account.unwrap().name.as_deref(),
                Some("spare")
            );
        }

        {
            let mut rec = record();
            rec.runner = Some("codex".to_string());
            rec.cwd = "/tmp/agent-state".to_string();
            rec.config_context = Some("/tmp/project-context".to_string());
            rec.spawner_id = Some("coordinator".to_string());
            rec.tier_authority = Some("plans/approved-repair.md".into());
            rec.machine_id = Some("mc-local".to_string());
            let req =
                spawn_request_from_record(&rec, false, None, LaunchSpec::default(), false, false)
                    .unwrap();
            assert_eq!(req.runner.as_deref(), Some("codex"));
            assert!(req.command.is_empty());
            assert_eq!(req.permissions.as_deref(), Some("global:test"));
            assert_eq!(req.parent_id.as_deref(), Some("ab-parent"));
            assert_eq!(req.spawner_id.as_deref(), Some("coordinator"));
            assert_eq!(req.tier_authority, rec.tier_authority);
            // the session's own machine counts as named, so a machine whose
            // placement admits only explicit launches still takes this respawn
            // (launch_plan's explicit-machine test covers the policy side).
            assert_eq!(req.machine.as_deref(), Some("mc-local"));
            let escalated = spawn_request_from_record(
                &rec,
                false,
                None,
                LaunchSpec {
                    options: BTreeMap::from([(
                        "effort".into(),
                        crate::config_engine::OptionValue::String("max".into()),
                    )]),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();
            assert_eq!(
                escalated.tier_authority, None,
                "a changed recipe needs its own documented authority"
            );
            // the replacement runs where the session ran, not where its
            // configuration resolves: `_session` takes the scope from this
            // directory, so the config context would relaunch it in another scope.
            assert_eq!(req.cwd.as_deref(), Some(Path::new("/tmp/agent-state")));

            rec.parent_id = None;
            let detached =
                spawn_request_from_record(&rec, true, None, LaunchSpec::default(), false, false)
                    .unwrap();
            assert_eq!(
                detached.parent_id, None,
                "native respawn must preserve a deliberate detach"
            );
            assert_eq!(
                detached.adopt_session_id.as_deref(),
                Some(rec.id.as_str()),
                "native respawn must reuse the original Team Machine session id"
            );
            let resumed =
                crate::commands::resume::resume_spawn_request(&rec, Vec::new(), None, None, false)
                    .unwrap();
            assert_eq!(
                resumed.parent_id, None,
                "native resume must preserve a deliberate detach"
            );
        }
    }

    #[test]
    fn replacement_requests_keep_permission_narrowing_and_check_canonical_bindings() {
        {
            let rec = record();
            let error =
                spawn_request_from_record(&rec, false, None, LaunchSpec::default(), false, false)
                    .unwrap_err();
            assert!(error.to_string().contains("select an agent or runner"));

            let recovered = spawn_request_from_record(
                &rec,
                false,
                None,
                LaunchSpec {
                    agent: Some("global:operator".to_string()),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();
            assert_eq!(recovered.agent.as_deref(), Some("global:operator"));
            assert!(recovered.command.is_empty());
        }

        {
            let mut rec = record();
            rec.agent = Some("global:worker".to_string());
            rec.permissions = Some("global:reviewer".to_string());
            rec.permission_override = Some("global:reviewer".to_string());
            rec.runner = Some("codex".to_string());

            let request = spawn_request_from_record(
                &rec,
                false,
                None,
                LaunchSpec {
                    agent: Some("global:other-worker".to_string()),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();

            assert_eq!(request.agent.as_deref(), Some("global:other-worker"));
            // naming the agent relaunches under that agent's current permissions,
            // so an older adoption cap does not outlive an edited definition.
            assert_eq!(request.permissions, None);

            rec.lifecycle_managed = true;
            let switched = spawn_request_from_record(
                &rec,
                false,
                None,
                LaunchSpec {
                    runner: Some("claude".into()),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();
            assert_eq!(switched.agent, rec.agent);
            assert!(switched.lifecycle_managed);
            assert_eq!(switched.permissions, rec.permission_override);
            assert_eq!(switched.runner.as_deref(), Some("claude"));
        }

        {
            let mut rec = record();
            rec.runner = Some("codex".to_string());
            rec.launch_account = Some(LaunchAccountMetadata {
                provider: "codex".to_string(),
                requested: "work".to_string(),
                strategy: crate::accounts::AccountRoutingStrategy::Fixed,
                pool: vec!["work".to_string()],
                name: Some("work".to_string()),
                home: None,
                service_tier: None,
                fallback_reason: None,
                status_at_start: crate::accounts::AccountStatus::Active,
                project_id: None,
            });

            let request =
                spawn_request_from_record(&rec, true, None, LaunchSpec::default(), false, false)
                    .unwrap();
            assert_eq!(
                request.command,
                vec![
                    "resume",
                    "codex-thread",
                    "-c",
                    "check_for_update_on_startup=false"
                ]
            );
            assert_eq!(
                request.account_strategy,
                Some(crate::accounts::AccountRoutingStrategy::Fixed)
            );
            ensure_resume_adapter_compatible(&rec, "codex").unwrap();
            let error = ensure_resume_adapter_compatible(&rec, "claude").unwrap_err();
            assert!(error.to_string().contains("use a fresh handoff"));
        }
    }

    fn tier_snapshot(
        files: &[(&str, &str)],
    ) -> std::sync::Arc<crate::config_engine::EffectiveConfigSnapshot> {
        let root = tempfile::tempdir().expect("config root");
        for (relative, body) in files {
            let path = root.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("fixture parent"))
                .expect("create fixture parent");
            std::fs::write(path, body).expect("write fixture");
        }
        let report = crate::config_engine::load_from_roots(root.path(), None);
        assert_eq!(
            report.errors,
            Vec::<crate::config_engine::ConfigError>::new()
        );
        report.snapshot.expect("valid snapshot")
    }

    fn tier_codex_runner() -> String {
        "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: gpt-6.1-alpha\n        label: Alpha\n      - value: gpt-6-epsilon\n        label: Epsilon\n      - value: gpt-6-gamma\n        label: Gamma\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: low\n        label: Low\n      - value: medium\n        label: Medium\n      - value: high\n        label: High\n      - value: xhigh\n        label: XHigh\n      - value: max\n        label: Max\ndefaults:\n  model: gpt-6.1-alpha\n  effort: medium\npresentation:\n  label: Codex\n"
            .to_string()
    }

    fn tier_agent(name: &str, binding: &str) -> String {
        format!(
            "---\nschema: 1\npermissions: global:test\n{binding}\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: false\n  project_activity: false\nworkspace:\n  kind: project\npresentation:\n  label: {name}\n---\nWork.\n"
        )
    }

    fn tier_fixture() -> std::sync::Arc<crate::config_engine::EffectiveConfigSnapshot> {
        tier_snapshot(&[
            ("runners/codex.yaml", &tier_codex_runner()),
            ("engine.yaml", "schema: 1\nrunner_groups:\n  lg: [codex]\n"),
            (
                "permissions/test.yaml",
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            ),
            (
                "profiles/xl-agent/profile.md",
                &tier_agent("XL", "runner: codex"),
            ),
            (
                "profiles/group-agent/profile.md",
                &tier_agent("Grouped", "group: lg"),
            ),
        ])
    }

    fn inherited_options(
        model: &str,
        effort: &str,
    ) -> std::collections::BTreeMap<String, crate::config_engine::OptionValue> {
        std::collections::BTreeMap::from([
            (
                "model".to_string(),
                crate::config_engine::OptionValue::String(model.to_string()),
            ),
            (
                "effort".to_string(),
                crate::config_engine::OptionValue::String(effort.to_string()),
            ),
        ])
    }

    fn preserved_request(
        agent: Option<&str>,
        model: &str,
        effort: &str,
        caller: std::collections::BTreeMap<String, crate::config_engine::OptionValue>,
    ) -> crate::commands::spawn::SpawnRequest {
        let mut rec = record();
        rec.agent = agent.map(str::to_string);
        rec.runner = Some("codex".to_string());
        rec.runner_options = inherited_options(model, effort);
        super::spawn_request_from_record(
            &rec,
            false,
            None,
            LaunchSpec {
                options: caller,
                ..Default::default()
            },
            false,
            false,
        )
        .expect("preserved respawn request")
    }

    #[test]
    fn synthetic_tier_respawn_filters_options_and_requires_authorized_effort() {
        {
            let snapshot = tier_fixture();
            let rules = crate::tier_admission::CallerTierContext {
                rules: crate::test_policy::example_tier_rules(),
                ..Default::default()
            };
            let mut spawn_request = preserved_request(
                Some("group-agent"),
                "gpt-6-gamma",
                "xhigh",
                std::collections::BTreeMap::new(),
            );
            let error = super::normalize_fresh_respawn_tier(
                &snapshot,
                &rules,
                &mut spawn_request,
                false,
                false,
            )
            .expect_err("gamma inheritance has no authorized effort")
            .to_string();
            assert!(error.contains("no authorized lower effort"), "{error}");
        }

        {
            let snapshot = tier_fixture();
            let rules = crate::tier_admission::CallerTierContext {
                rules: crate::test_policy::example_tier_rules(),
                ..Default::default()
            };
            let caller = std::collections::BTreeMap::from([(
                "approval".to_string(),
                crate::config_engine::OptionValue::String("never".to_string()),
            )]);
            let mut spawn_request =
                preserved_request(Some("xl-agent"), "gpt-6.1-alpha", "xhigh", caller);
            super::normalize_fresh_respawn_tier(
                &snapshot,
                &rules,
                &mut spawn_request,
                false,
                false,
            )
            .expect("untiered caller options keep the approved recipe");
            assert_eq!(
                spawn_request.options.get("effort"),
                Some(&crate::config_engine::OptionValue::String(
                    "xhigh".to_string()
                ))
            );
            assert!(spawn_request.tier_via_named_agent);
        }
    }

    #[test]
    fn fresh_start_prompt_places_handoff_before_original_brief() {
        let prompt =
            fresh_start_prompt("Original lane brief", "s123", "Fix the active crash first.");
        let handoff_pos = prompt
            .find("Fix the active crash first.")
            .expect("handoff text present");
        let brief_pos = prompt
            .find("Original lane brief")
            .expect("original brief present");
        assert!(
            handoff_pos < brief_pos,
            "handoff must appear ahead of the original brief:\n{prompt}"
        );
    }
}
