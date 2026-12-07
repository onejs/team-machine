use anyhow::{Context, Result};
use serde_json::Value;

use crate::cli::StatusRequest;
use crate::events::{self, Event};
use crate::session::{self, SessionRecord};

#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum LaunchTokenStatus {
    Found {
        session_id: String,
        state: crate::state::State,
        exit_code: Option<i32>,
        started_at_ms: u64,
        exited_at_ms: Option<u64>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        startup_failed: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt: Option<String>,
    },
    Pending {
        launch_token: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        machine: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
        resolve: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt: Option<String>,
        /// the target's stage, idle time and worker liveness.
        #[serde(skip_serializing_if = "Option::is_none")]
        progress: Option<Value>,
    },
    Absent {
        #[serde(skip_serializing_if = "Option::is_none")]
        receipt: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// the caller's own record of a launch that reached a session, shown when
    /// the owner cannot be asked or no longer holds the session.
    Recorded {
        session_id: String,
        machine: String,
        outcome: String,
        exit_code: Option<i32>,
        finished_at_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        startup_error: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_error: Option<String>,
    },
    Unknown {
        error: String,
    },
}

pub fn run_launch_token(token: &str, repair: bool, as_record: bool) -> Result<i32> {
    if let Err(error) = crate::paths::require_state_dir() {
        return print_launch_status(&LaunchTokenStatus::Unknown {
            error: format!("{error:#}"),
        });
    }
    if !as_record && let Some(receipt) = crate::execution_receipt::read(token)? {
        return crate::execution_receipt::print(&receipt);
    }
    // an owner that can still publish a record proves preparation is pending;
    // reading unrelated history cannot resolve it and can exceed the deadline.
    let active =
        crate::paths::require_state_dir().and_then(|_| match crate::launch_attempt::peek(token)? {
            Some(attempt) => attempt.may_still_start(token),
            None => Ok(false),
        });
    match active {
        Ok(true) => {
            return match session::find_live_by_launch_token(token) {
                Ok(Some(record)) => print_found_launch(&record, token, repair, as_record),
                Ok(None) => print_pending_launch(
                    token,
                    None,
                    repair,
                    as_record,
                    crate::launch_attempt::progress(token).ok().flatten(),
                ),
                Err(error) => print_launch_status(&LaunchTokenStatus::Unknown {
                    error: format!("{error:#}"),
                }),
            };
        }
        Err(error) => {
            return print_launch_status(&LaunchTokenStatus::Unknown {
                error: format!("{error:#}"),
            });
        }
        Ok(false) => {}
    }
    // A caller receipt already names the authoritative remote owner. Avoid an
    // unrelated local archive scan before contacting it.
    let origin = match crate::launch_receipt::recall(token) {
        Ok(receipt) => receipt,
        Err(error) => {
            return print_launch_status(&LaunchTokenStatus::Unknown {
                error: format!("{error:#}"),
            });
        }
    };
    if let Some(receipt) = origin
        && !receipt.machine.is_empty()
        && !launch_machine_is_local(&receipt.machine)
    {
        if receipt.session_id.is_some() {
            return print_recorded_launch(&receipt, as_record);
        }
        if !receipt.pending {
            return print_settled_origin_receipt(&receipt, as_record);
        }
        return resolve_remembered_launch(receipt, repair, as_record);
    }
    // require existing state before lookup; never bootstrap a missing home
    // and never mint a machine identity just to inspect a token.
    let result = session::find_by_launch_token(token);
    let record = match result {
        Ok(record) => record,
        Err(error) => {
            return print_launch_status(&LaunchTokenStatus::Unknown {
                error: format!("{error:#}"),
            });
        }
    };
    if let Some(record) = record {
        return print_found_launch(&record, token, repair, as_record);
    }
    // a known respawn request outranks any generic attempt or origin receipt.
    if let Some(code) = print_respawn_request(token, repair, as_record)? {
        return Ok(code);
    }
    // with --repair, age an orphaned pending to its canonical outcome when the
    // evidence proves no session started; a launch that may still be running
    // stays pending. repair never mints a receipt for a missing one.
    let attempt = if repair {
        match crate::launch_attempt::repair(token) {
            Ok(attempt) => attempt,
            Err(error) => {
                return print_launch_status(&LaunchTokenStatus::Unknown {
                    error: format!("{error:#}"),
                });
            }
        }
    } else {
        match crate::launch_attempt::peek(token) {
            Ok(attempt) => attempt,
            Err(error) => {
                return print_launch_status(&LaunchTokenStatus::Unknown {
                    error: format!("{error:#}"),
                });
            }
        }
    };
    if let Some(code) = print_attempt(token, attempt.as_ref(), repair, as_record)? {
        return Ok(code);
    }
    if let Some(receipt) = crate::launch_receipt::recall(token)? {
        if receipt.session_id.is_some() {
            return print_recorded_launch(&receipt, as_record);
        }
        if !receipt.pending {
            return print_settled_origin_receipt(&receipt, as_record);
        }
        return resolve_remembered_launch(receipt, repair, as_record);
    }
    let receipt = repair.then(|| "none".to_string());
    print_launch_status(&LaunchTokenStatus::Absent {
        receipt,
        error: None,
    })
}

// a respawn request id is not a launch token: its operation receipt, not a
// generic attempt, records the outcome and the derived child token.
fn print_respawn_request(token: &str, repair: bool, as_record: bool) -> Result<Option<i32>> {
    use crate::commands::respawn::RespawnRequestOutcome;
    match crate::commands::respawn::respawn_request_outcome(token) {
        RespawnRequestOutcome::None => Ok(None),
        RespawnRequestOutcome::Found(record) => {
            let child_token = record.launch_token.clone().unwrap_or_default();
            print_found_launch(&record, &child_token, repair, as_record).map(Some)
        }
        RespawnRequestOutcome::Pending {
            child_token,
            resolve,
        } => print_launch_status(&LaunchTokenStatus::Pending {
            launch_token: child_token,
            machine: String::new(),
            worktree: None,
            resolve,
            receipt: Some("unknown".to_string()),
            progress: None,
        })
        .map(Some),
        RespawnRequestOutcome::Absent { error } => {
            print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("failed".to_string()),
                error: Some(error),
            })
            .map(Some)
        }
        RespawnRequestOutcome::Abandoned { error } => {
            print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("abandoned".to_string()),
                error: Some(error),
            })
            .map(Some)
        }
        RespawnRequestOutcome::Unknown { error } => {
            print_launch_status(&LaunchTokenStatus::Unknown { error }).map(Some)
        }
    }
}

fn print_found_launch(
    record: &SessionRecord,
    token: &str,
    repair: bool,
    as_record: bool,
) -> Result<i32> {
    if as_record {
        return run(crate::cli::StatusRequest {
            session: record.id.clone(),
            machine: None,
        });
    }
    let receipt = if repair {
        match crate::launch_attempt::repair(token) {
            Ok(attempt) => Some(receipt_state(attempt.as_ref())),
            Err(_) => None,
        }
    } else {
        None
    };
    print_launch_status(&found_launch_status(record, receipt))
}

fn found_launch_status(record: &SessionRecord, receipt: Option<String>) -> LaunchTokenStatus {
    LaunchTokenStatus::Found {
        session_id: record.id.clone(),
        state: record.state,
        exit_code: record.exit_code,
        started_at_ms: record.started_at_ms,
        exited_at_ms: record.exited_at_ms,
        startup_failed: record.failed_to_start(),
        exit_reason: record
            .failed_to_start()
            .then(|| record.exit_reason.clone())
            .flatten(),
        receipt,
    }
}

fn print_attempt(
    token: &str,
    attempt: Option<&crate::launch_attempt::Attempt>,
    repair: bool,
    as_record: bool,
) -> Result<Option<i32>> {
    match attempt {
        Some(crate::launch_attempt::Attempt::Pending { .. }) => Ok(Some(print_pending_launch(
            token,
            None,
            repair,
            as_record,
            crate::launch_attempt::progress(token).ok().flatten(),
        )?)),
        Some(crate::launch_attempt::Attempt::Started { session_id }) => {
            if let Ok(record) = session::load_record(session_id) {
                return print_found_launch(&record, token, repair, as_record).map(Some);
            }
            Ok(None)
        }
        Some(crate::launch_attempt::Attempt::Failed { error, .. }) => {
            Ok(Some(print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("failed".to_string()),
                error: Some(error.clone()),
            })?))
        }
        Some(crate::launch_attempt::Attempt::Abandoned) => {
            Ok(Some(print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("abandoned".to_string()),
                error: None,
            })?))
        }
        None => Ok(None),
    }
}

/// What `tm stop <launch token>` found: a session to stop, or a launch the
/// target has now fenced so it can never start.
pub enum TokenCancel {
    Session(String),
    Fenced,
}

/// Cancel a launch by its canonical token. A started launch yields its session
/// to stop; an unstarted one is fenced on its target (the settling lookup) and
/// the caller's receipt is settled, so a delivery that arrives late refuses.
/// Only a fence or a terminal failure counts as cancelled: a launch the target
/// is still preparing, or an answer that fenced nothing, is an error, because
/// the agent may still start.
pub fn cancel_launch_token(token: &str) -> Result<TokenCancel> {
    use crate::launch_attempt::Attempt;
    let receipt = crate::launch_receipt::recall(token)?;
    if let Some(session_id) = receipt.as_ref().and_then(|r| r.session_id.clone()) {
        return Ok(TokenCancel::Session(session_id));
    }
    if let Some(receipt) = &receipt {
        if !receipt.pending {
            print_settled_origin_receipt(receipt, false)?;
            return Ok(TokenCancel::Fenced);
        }
        if let Some(value) = lookup_remote_launch(receipt, true).with_context(|| {
            format!(
                "launch {token} is not cancelled: its target {} could not be reached to fence it, so it may still start; retry the stop",
                receipt.machine
            )
        })? {
            return cancel_from_target_answer(token, receipt, &value);
        }
    }
    if let Some(record) = session::find_by_launch_token(token)? {
        return Ok(TokenCancel::Session(record.id));
    }
    // this machine owns the attempt. a token it never saw has nothing to fence
    // here and belongs to the machine that launched it.
    if crate::launch_attempt::peek(token)?.is_none() {
        anyhow::bail!(
            "launch {token} is unknown on this machine: stop it from the machine that launched it"
        );
    }
    match crate::launch_attempt::settle(token, std::time::Duration::ZERO)? {
        Attempt::Started { session_id } => Ok(TokenCancel::Session(session_id)),
        Attempt::Pending { .. } => anyhow::bail!(
            "launch {token} is still preparing here, so it cannot be fenced and is not cancelled; once `tm show {token}` names its session, stop that session"
        ),
        Attempt::Failed { error, .. } => {
            print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("failed".to_string()),
                error: Some(error),
            })?;
            Ok(TokenCancel::Fenced)
        }
        Attempt::Abandoned => {
            print_launch_status(&LaunchTokenStatus::Absent {
                receipt: Some("abandoned".to_string()),
                error: None,
            })?;
            Ok(TokenCancel::Fenced)
        }
    }
}

/// Cancel the caller's own in-flight remote launch without reporting on stdout,
/// which a waited command's output owns. Errors while the target is still
/// preparing or unreachable are retryable by the caller.
pub(crate) fn cancel_inflight_launch(
    token: &str,
    timeout: std::time::Duration,
) -> Result<TokenCancel> {
    use crate::launch_receipt::LaunchVerdict;
    let Some(receipt) = crate::launch_receipt::recall(token)? else {
        if let Some(record) = session::find_by_launch_token(token)? {
            return Ok(TokenCancel::Session(record.id));
        }
        anyhow::bail!("launch {token} has no receipt on this machine");
    };
    if let Some(session_id) = receipt.session_id.clone() {
        return Ok(TokenCancel::Session(session_id));
    }
    if !receipt.pending {
        return Ok(TokenCancel::Fenced);
    }
    let value = lookup_remote_launch_with_timeout(&receipt, true, timeout)?
        .with_context(|| format!("launch {token} targets this machine"))?;
    match LaunchVerdict::from_lookup(&value) {
        LaunchVerdict::Session(session_id) => Ok(TokenCancel::Session(session_id)),
        LaunchVerdict::Failed(error) => {
            settle_origin_receipt(&receipt, "failed", Some(error));
            Ok(TokenCancel::Fenced)
        }
        LaunchVerdict::SettledAbsent => {
            settle_origin_receipt(&receipt, "abandoned", None);
            Ok(TokenCancel::Fenced)
        }
        LaunchVerdict::Pending | LaunchVerdict::Unknown => anyhow::bail!(
            "launch {token} is still preparing on {} and could not be fenced",
            receipt.machine
        ),
    }
}

fn cancel_from_target_answer(
    token: &str,
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    value: &serde_json::Value,
) -> Result<TokenCancel> {
    use crate::launch_receipt::LaunchVerdict;
    match LaunchVerdict::from_lookup(value) {
        LaunchVerdict::Session(session_id) => Ok(TokenCancel::Session(session_id)),
        LaunchVerdict::Pending => anyhow::bail!(
            "launch {token} is preparing on {}, so it cannot be fenced and is not cancelled; once `tm show {token}` names its session, stop that session",
            receipt.machine
        ),
        LaunchVerdict::Failed(_) | LaunchVerdict::SettledAbsent => {
            print_remote_lookup(receipt, value, false)?;
            Ok(TokenCancel::Fenced)
        }
        LaunchVerdict::Unknown => anyhow::bail!(
            "launch {token} is not cancelled: {} answered without fencing it (it may predate fence support or withhold the spawn right), so it may still start",
            receipt.machine
        ),
    }
}

fn print_pending_launch(
    token: &str,
    remembered: Option<&crate::launch_receipt::PendingLaunchReceipt>,
    repair: bool,
    as_record: bool,
    progress: Option<Value>,
) -> Result<i32> {
    let receipt = remembered
        .cloned()
        .unwrap_or_else(|| crate::launch_receipt::PendingLaunchReceipt::new(token, "", None));
    if as_record {
        let mut view = serde_json::to_value(&receipt)?;
        if let Some(progress) = progress {
            view["progress"] = progress;
        }
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(0);
    }
    if let Some(mut execution) = receipt.execution {
        execution.stale = !matches!(execution.state, crate::execution_receipt::State::Finished);
        return crate::execution_receipt::print_with_progress(&execution, progress);
    }
    print_launch_status(&LaunchTokenStatus::Pending {
        launch_token: receipt.launch_token,
        machine: receipt.machine,
        worktree: receipt.worktree,
        resolve: receipt.resolve,
        receipt: repair.then(|| "pending".to_string()),
        progress,
    })
}

fn resolve_remembered_launch(
    receipt: crate::launch_receipt::PendingLaunchReceipt,
    repair: bool,
    as_record: bool,
) -> Result<i32> {
    match resolve_remote_launch(&receipt, repair, as_record) {
        Ok(Some(code)) => Ok(code),
        Ok(None) => print_launch_status(&LaunchTokenStatus::Unknown {
            error: format!(
                "launch {} on {} has no confirmed outcome; delivery may still be in flight",
                receipt.launch_token, receipt.machine
            ),
        }),
        Err(error) => print_launch_status(&LaunchTokenStatus::Unknown {
            error: format!("{error:#}"),
        }),
    }
}

fn resolve_remote_launch(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    repair: bool,
    as_record: bool,
) -> Result<Option<i32>> {
    let started = std::time::Instant::now();
    let budget = std::time::Duration::from_secs(15);
    if let Some(value) = lookup_remote_launch_with_timeout(receipt, repair, budget)? {
        if let Some(code) = print_remote_lookup(receipt, &value, as_record)? {
            return Ok(Some(code));
        }
        if !repair && crate::launch_receipt::delivery_window_closed(receipt) {
            let remaining = budget.saturating_sub(started.elapsed());
            anyhow::ensure!(
                !remaining.is_zero(),
                "launch lookup deadline expired before settlement"
            );
            if let Some(settled) = lookup_remote_launch_with_timeout(receipt, true, remaining)? {
                return print_remote_lookup(receipt, &settled, as_record);
            }
        }
    }
    Ok(None)
}

/// Print a target lookup answer. Returns nothing for an unproved absence, so
/// the caller keeps asking instead of reporting the launch absent.
fn print_remote_lookup(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    value: &serde_json::Value,
    as_record: bool,
) -> Result<Option<i32>> {
    if !as_record && let Some(execution) = value.get("execution").filter(|value| !value.is_null()) {
        let execution: crate::execution_receipt::Receipt =
            serde_json::from_value(execution.clone())?;
        let mut remembered = receipt.clone();
        remembered.execution = Some(Box::new(execution.clone()));
        remembered.session_id = execution.session_id.clone();
        if matches!(execution.state, crate::execution_receipt::State::Finished) {
            remembered.exit_code = execution.exit_code;
            remembered.error = execution.error.clone();
            remembered.status = "finished".to_string();
            remembered.pending = false;
            remembered.finished_at_ms = execution.finished_at_ms;
        }
        crate::launch_receipt::remember(&remembered)?;
        return crate::execution_receipt::print_with_progress(
            &execution,
            value.get("progress").filter(|p| !p.is_null()).cloned(),
        )
        .map(Some);
    }
    if let Some(session_id) = crate::launch_receipt::session_id_from_lookup(value) {
        return print_resolved_session(&session_id, receipt, value, as_record).map(Some);
    }
    if value.get("pending").and_then(serde_json::Value::as_bool) == Some(true) {
        return print_pending_launch(
            &receipt.launch_token,
            Some(receipt),
            false,
            as_record,
            value.get("progress").filter(|p| !p.is_null()).cloned(),
        )
        .map(Some);
    }
    if let Some(error) = value.get("failed").and_then(serde_json::Value::as_str) {
        // the target's failure is final: record it on the caller's receipt so
        // this machine stops reporting the launch pending.
        settle_origin_receipt(receipt, "failed", Some(error.to_string()));
        return print_launch_status(&LaunchTokenStatus::Absent {
            receipt: Some("failed".to_string()),
            error: Some(error.to_string()),
        })
        .map(Some);
    }
    if value
        .get("settled_absent")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        settle_origin_receipt(receipt, "abandoned", None);
        return print_launch_status(&LaunchTokenStatus::Absent {
            receipt: Some("abandoned".to_string()),
            error: None,
        })
        .map(Some);
    }
    Ok(None)
}

/// Rewrite the caller's receipt terminal once the target proves the launch
/// never arrived or failed, so later reads settle locally. The fence on the
/// target is the safety; a rewrite failure only costs another lookup round trip.
fn settle_origin_receipt(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    status: &str,
    error: Option<String>,
) {
    let mut terminal = receipt.clone();
    terminal.pending = false;
    terminal.status = status.to_string();
    terminal.error = error;
    terminal.preparing = false;
    if let Err(error) = crate::launch_receipt::remember(&terminal) {
        eprintln!(
            "note: could not settle origin receipt {}: {error:#}",
            receipt.launch_token
        );
    }
}

fn print_settled_origin_receipt(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    as_record: bool,
) -> Result<i32> {
    if !as_record && let Some(execution) = &receipt.execution {
        return crate::execution_receipt::print(execution);
    }
    if as_record {
        println!("{}", serde_json::to_string_pretty(receipt)?);
        return Ok(0);
    }
    print_launch_status(&LaunchTokenStatus::Absent {
        receipt: Some(receipt.status.clone()),
        error: receipt.error.clone(),
    })
}

/// Answer from a receipt that resolved to a session: ask the owner for the
/// live record, and fall back to what this caller recorded when the owner is
/// unreachable or no longer holds the session. Never reports absent.
fn print_recorded_launch(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    as_record: bool,
) -> Result<i32> {
    if !as_record {
        match lookup_remote_launch(receipt, false) {
            Ok(Some(value)) => {
                if let Some(code) = print_remote_lookup(receipt, &value, false)? {
                    return Ok(code);
                }
            }
            Err(_) | Ok(None) => {
                if let Some(execution) = &receipt.execution {
                    let mut execution = execution.clone();
                    execution.stale =
                        !matches!(execution.state, crate::execution_receipt::State::Finished);
                    return crate::execution_receipt::print(&execution);
                }
            }
        }
    }
    let session_id = receipt.session_id.as_deref().unwrap_or_default();
    if as_record {
        println!("{}", serde_json::to_string_pretty(receipt)?);
        return Ok(0);
    }
    print_launch_status(&LaunchTokenStatus::Recorded {
        session_id: session_id.to_string(),
        machine: receipt.machine.clone(),
        outcome: receipt.status.clone(),
        exit_code: receipt.exit_code,
        finished_at_ms: receipt.finished_at_ms,
        startup_error: (receipt.status == "startup_failed")
            .then(|| receipt.error.clone())
            .flatten(),
        owner_error: Some("target lookup unavailable or returned no record".to_string()),
    })
}

fn print_resolved_session(
    session_id: &str,
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    lookup: &serde_json::Value,
    as_record: bool,
) -> Result<i32> {
    // the target named the session: keep that on this caller's receipt so the
    // next read is answered here.
    if !receipt.machine.is_empty()
        && let Err(error) =
            crate::launch_receipt::resolve(&receipt.launch_token, &receipt.machine, session_id)
    {
        eprintln!(
            "note: could not record resolved launch {}: {error:#}",
            receipt.launch_token
        );
    }
    if lookup.get("startup_failed").and_then(Value::as_bool) == Some(true) {
        let reason = lookup
            .get("exit_reason")
            .and_then(Value::as_str)
            .unwrap_or("session exited while it was starting");
        let exit_code = lookup
            .pointer("/record/exit_code")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok());
        if let Err(error) = crate::launch_receipt::record_startup_failure(
            &receipt.launch_token,
            session_id,
            reason,
            exit_code,
        ) {
            eprintln!(
                "note: could not record startup failure {}: {error:#}",
                receipt.launch_token
            );
        }
    }
    if let Some(view) = lookup.get("record") {
        return print_session_view(view.clone(), as_record);
    }
    print_launch_status(&LaunchTokenStatus::Recorded {
        session_id: session_id.to_string(),
        machine: receipt.machine.clone(),
        outcome: if lookup.get("startup_failed").and_then(Value::as_bool) == Some(true) {
            "startup_failed"
        } else {
            "started"
        }
        .to_string(),
        exit_code: None,
        finished_at_ms: None,
        startup_error: lookup
            .get("exit_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        owner_error: Some("target returned a session id without its record".to_string()),
    })
}

fn print_session_view(view: Value, as_record: bool) -> Result<i32> {
    if as_record {
        return print_daemon_view(view).map(|()| 0);
    }
    let record: SessionRecord = serde_json::from_value(view)?;
    print_launch_status(&found_launch_status(&record, None))
}

/// read the exact target's verdict without letting daemon readiness or HTTP
/// lookup extend the caller's command deadline. errors and late answers carry
/// no authority; the caller retains its existing pending receipt.
pub(crate) fn launch_verdict_on_target(
    token: &str,
    machine: &str,
    timeout: std::time::Duration,
) -> crate::launch_receipt::LaunchVerdict {
    use crate::launch_receipt::LaunchVerdict;
    if timeout.is_zero() {
        return LaunchVerdict::Unknown;
    }
    let timeout = timeout.min(std::time::Duration::from_secs(15));
    let receipt = crate::launch_receipt::PendingLaunchReceipt::new(token, machine, None);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let verdict = lookup_remote_launch_with_timeout(&receipt, false, timeout)
            .ok()
            .flatten()
            .filter(|value| {
                let Some(id) = crate::launch_receipt::session_id_from_lookup(value) else {
                    return true;
                };
                crate::session_id::is_canonical(&id)
                    && value.get("record").is_none_or(|record| {
                        record.get("id").and_then(Value::as_str) == Some(id.as_str())
                            && (!receipt.machine.starts_with("mc-")
                                || record.get("machine_id").and_then(Value::as_str)
                                    == Some(receipt.machine.as_str()))
                    })
            })
            // records redact their launch token. the authenticated exact-token
            // request establishes that binding, not the redacted record field.
            .map(|value| {
                if value.get("startup_failed").and_then(Value::as_bool) == Some(true) {
                    return LaunchVerdict::Failed(
                        value
                            .get("exit_reason")
                            .and_then(Value::as_str)
                            .unwrap_or("session exited while it was starting")
                            .to_string(),
                    );
                }
                LaunchVerdict::from_lookup(&value)
            })
            .unwrap_or(LaunchVerdict::Unknown);
        let _ = tx.send(verdict);
    });
    rx.recv_timeout(timeout).unwrap_or(LaunchVerdict::Unknown)
}

/// Ask the target named on a caller's receipt. Query errors leave its outcome
/// unknown, distinct from an authenticated target answer that it is preparing.
/// With repair, the target may fence a missing attempt as abandoned.
fn lookup_remote_launch(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    repair: bool,
) -> Result<Option<serde_json::Value>> {
    lookup_remote_launch_with_timeout(receipt, repair, std::time::Duration::from_secs(15))
}

fn lookup_remote_launch_with_timeout(
    receipt: &crate::launch_receipt::PendingLaunchReceipt,
    repair: bool,
    timeout: std::time::Duration,
) -> Result<Option<serde_json::Value>> {
    if receipt.machine.is_empty() || launch_machine_is_local(&receipt.machine) {
        return Ok(None);
    }
    let started = std::time::Instant::now();
    // look up through the coordinator's peer links: a participant's local
    // daemon holds no link to other participants, and its cloud lane cannot
    // reach cloud-off peers. load_fleet still falls back to the local daemon
    // when the coordinator is unreachable.
    let client = crate::commands::federated::DaemonClient::load_fleet_with_timeout(Some(
        timeout.min(std::time::Duration::from_secs(5)),
    ))
    .context("could not load the daemon for launch lookup")?;
    let remaining = timeout.saturating_sub(started.elapsed());
    anyhow::ensure!(
        !remaining.is_zero(),
        "launch lookup deadline expired before contacting {}",
        receipt.machine
    );
    let path = format!("/api/machines/{}/launch-lookup", receipt.machine);
    client
        .post_json_with_timeout(
            &path,
            &serde_json::json!({ "launch_token": receipt.launch_token, "settle": repair }),
            remaining,
        )
        .map(Some)
        .with_context(|| {
            format!(
                "launch lookup for {} on {} failed",
                receipt.launch_token, receipt.machine
            )
        })
}

fn launch_machine_is_local(machine: &str) -> bool {
    let Ok(local) = crate::machine::Machine::load_existing() else {
        return false;
    };
    machine.eq_ignore_ascii_case(local.id())
        || machine.eq_ignore_ascii_case(local.label())
        || machine.eq_ignore_ascii_case(&local.current_label())
        || machine.eq_ignore_ascii_case(&local.hostname)
}

fn print_launch_status(status: &LaunchTokenStatus) -> Result<i32> {
    let code = if matches!(status, LaunchTokenStatus::Unknown { .. }) {
        2
    } else {
        0
    };
    println!("{}", serde_json::to_string_pretty(status)?);
    Ok(code)
}

fn receipt_state(receipt: Option<&crate::launch_attempt::Attempt>) -> String {
    match receipt {
        None => "none".to_string(),
        Some(crate::launch_attempt::Attempt::Pending { .. }) => "pending".to_string(),
        Some(crate::launch_attempt::Attempt::Started { .. }) => "started".to_string(),
        Some(crate::launch_attempt::Attempt::Failed { .. }) => "failed".to_string(),
        Some(crate::launch_attempt::Attempt::Abandoned) => "abandoned".to_string(),
    }
}

pub fn run(request: StatusRequest) -> Result<i32> {
    // an unresolved reference stays unresolved: the daemon is asked with the
    // reference as given, and a failed resolution is reported instead of being
    // read as the session not existing.
    let (id, resolve_error) = match session::resolve_id(&request.session) {
        Ok(id) => (id, None),
        Err(error) => (request.session.clone(), Some(error)),
    };
    let mut record = match session::load_record(&id) {
        // A socket that answers here proves this machine owns the session's
        // current state. Anything else local — a corpse, a move remnant, a
        // previous incarnation's archive — yields to the fleet authority
        // (which routes to the owning machine), falling back to the local
        // copy only when no daemon answers.
        Ok(record) if session::is_record_live(&record) => record,
        Ok(record) if request.session.contains('@') => record,
        Ok(record) => {
            match crate::commands::federated::DaemonClient::load_fleet().and_then(|client| {
                crate::commands::federated::get_session_view_with_client(
                    &client,
                    &id,
                    request.machine.as_deref(),
                )
            }) {
                Ok(view) => {
                    print_daemon_view(view)?;
                    return Ok(0);
                }
                // A dead local copy is only authority when the fleet confirms
                // the miss or cannot be reached at all. When it positively
                // reports the owner's route down (or a queued command), the
                // stale copy must not silently win over that error.
                Err(fleet_err)
                    if crate::commands::federated::remote_authority_unavailable(&fleet_err) =>
                {
                    return Err(fleet_err);
                }
                Err(_) => record,
            }
        }
        Err(local_err) => {
            let view = crate::commands::federated::session_lookup_context(
                crate::commands::federated::get_session_view(&id, request.machine.as_deref()),
                &id,
                Some(resolve_error.as_ref().unwrap_or(&local_err)),
            )?;
            print_daemon_view(view)?;
            return Ok(0);
        }
    };
    if request.machine.is_some() {
        let mut local_view = serde_json::to_value(&record)?;
        if let Value::Object(ref mut map) = local_view {
            map.insert(
                "live".to_string(),
                Value::Bool(session::is_record_live(&record)),
            );
        }
        crate::commands::federated::ensure_machine(&local_view, request.machine.as_deref())?;
    }
    // read-time enrichments so `status` shows the derived title, including
    // summary-derived replacements for raw prompt chrome, and the
    // harness↔Team Machine session-id mapping.
    session::enrich_latest_summary(&mut record);
    session::enrich_derived_from_events(&mut record);
    session::enrich_pty_retention(&mut record);
    session::clear_authorization_fields_for_output(&mut record);
    let mut json = serde_json::to_value(&record)?;
    if let Value::Object(ref mut map) = json {
        let live = session::is_record_live(&record);
        map.insert("live".to_string(), Value::Bool(live));
        if let Some(last) = recent_state_event(&record)? {
            map.insert("last_state_event".to_string(), serde_json::to_value(&last)?);
        }
        let receipts = events::read_receipts(&record.events_path).unwrap_or_default();
        if let Some(history) = events::read_cause_history(&record.events_path)? {
            let cause = history.display_cause().map(|receipt| receipt.summary());
            map.insert("lifecycle_cause".to_string(), serde_json::to_value(cause)?);
            map.insert("lifecycle".to_string(), serde_json::to_value(history)?);
        }
        if !live {
            let term = receipts.termination.unwrap_or_else(|| {
                crate::events::TerminationAttribution::unknown_origin(record.last_state_change_ms)
            });
            map.insert(
                "lifecycle_cause".to_string(),
                serde_json::to_value(term.summary())?,
            );
            map.insert("termination".to_string(), serde_json::to_value(&term)?);
        }
        if let Some(interrupt) = receipts.last_interrupt {
            map.insert(
                "last_interrupt".to_string(),
                serde_json::to_value(&interrupt)?,
            );
        }
    }
    print_daemon_view(json)?;
    Ok(0)
}

fn print_daemon_view(mut view: Value) -> Result<()> {
    if let Value::Object(ref mut map) = view {
        map.remove("role_token_hash");
        map.remove("actor_claims");
        if let Some(id) = map.get("machine_id").and_then(Value::as_str) {
            let local = crate::machine::Machine::load_existing()?;
            let label = if id == local.id() {
                Some(local.current_label())
            } else {
                crate::federation::PeerRecord::load(id)?.map(|peer| peer.label)
            };
            if let Some(label) = label {
                map.insert("machine_label".to_string(), Value::String(label));
            }
        }
    }
    crate::redaction::redact_json_value(&mut view);
    println!("{}", serde_json::to_string_pretty(&view)?);
    Ok(())
}

fn recent_state_event(record: &SessionRecord) -> Result<Option<Event>> {
    let mut events = events::read_all(&record.events_path)?;
    while let Some(event) = events.pop() {
        if matches!(event, Event::State { .. }) {
            return Ok(Some(event));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_abort_remains_visible_on_exact_session_receipt() {
        let (_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let record: SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "resume-fixture", "pid": 0, "command": ["claude"], "cwd": "/tmp",
            "scope": "project", "harness": "claude", "started_at_ms": 1,
            "state": "exited", "exit_code": 1, "startup_failed": true,
            "exit_reason": "startup aborted: no ready input", "socket_path": "/tmp/socket",
            "pty_log_path": "/tmp/pty", "events_path": "/tmp/events", "summary_path": "/tmp/summary"
        }))
        .unwrap();
        let receipt = serde_json::to_value(found_launch_status(&record, None)).unwrap();
        assert_eq!(receipt["status"], "found");
        assert_eq!(receipt["session_id"], record.id);
        assert_eq!(receipt["startup_failed"], true);
        assert_eq!(receipt["exit_reason"], "startup aborted: no ready input");
        let pending =
            crate::launch_receipt::PendingLaunchReceipt::new("lt-resume-fixture", "mc-peer", None);
        crate::launch_receipt::remember(&pending).unwrap();
        let lookup = serde_json::json!({"session_id": record.id, "startup_failed": true,
            "exit_reason": record.exit_reason, "record": record});
        print_resolved_session("resume-fixture", &pending, &lookup, false).unwrap();
        let saved = crate::launch_receipt::recall("lt-resume-fixture")
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "startup_failed");
        assert_eq!(saved.session_id.as_deref(), Some("resume-fixture"));
        assert_eq!(
            saved.error.as_deref(),
            Some("startup aborted: no ready input")
        );
    }
}
