//! launch ownership outlives the HTTP daemon, including worktree preparation
//! and a respawn that must stop its predecessor before starting a replacement.

use super::*;
use std::io::{BufRead, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

static EXECUTOR: AtomicBool = AtomicBool::new(false);
static PAST_PREPARATION: AtomicBool = AtomicBool::new(false);
/// the newest preparation step reported, so a timed-out receipt names where the
/// time went instead of leaving the cause unknown.
static LAST_PHASE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// how long a tracked launch may prepare (resolve, managed worktree, hydrate) before its session
/// record exists. a stalled volume holds git and clonefile calls in uninterruptible wait with no bound
/// of their own.
pub(super) fn preparation_timeout() -> Duration {
    let configured = crate::config_engine::runtime_global_snapshot()
        .ok()
        .and_then(|snapshot| snapshot.engine.as_ref()?.value.launch.prepare_timeout_secs);
    Duration::from_secs(configured.map_or(600, |secs| u64::from(secs.get())))
}

/// how long a failed launch waits for its following caller to read the verdict
/// (that caller polls every five seconds, each lookup bounded at fifteen).
const FAILURE_READ_GRACE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(30)
};

#[derive(Debug)]
pub(super) struct Unconfirmed(pub(super) String);

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "launch outcome unconfirmed; reconcile its receipt before retrying: {}",
            self.0
        )
    }
}

impl std::error::Error for Unconfirmed {}

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Local {
        request: Box<crate::commands::spawn::SpawnRequest>,
        source_home: Option<String>,
        project: Option<crate::projects::ProjectIdentity>,
        cwd_implicit: bool,
        carried_files: Vec<crate::commands::spawn_files::CarriedFile>,
        task_record: Option<String>,
        actor: crate::authorization::Actor,
        machine_id: String,
    },
    Peer(Box<federation::SpawnSpec>),
    Managed {
        request: Box<crate::commands::spawn::SpawnRequest>,
        global_identity: bool,
    },
    RespawnCandidate {
        source: Box<crate::session_move::ReplacementSource>,
        body: Box<crate::commands::respawn::RespawnDaemonRequest>,
        actor: crate::authorization::Actor,
    },
    Respawn {
        id: String,
        body: Box<crate::commands::respawn::RespawnDaemonRequest>,
        actor: crate::authorization::Actor,
    },
}

impl Request {
    fn token(&self) -> Option<&str> {
        match self {
            Self::Local { request, .. } => request.launch_token.as_deref(),
            Self::Peer(spec) => spec.launch_token.as_deref(),
            _ => None,
        }
    }

    fn failure_notice(&self) -> Option<(String, String, String)> {
        let (token, parent, spawner, slug, env) = match self {
            Self::Local { request, .. } => (
                &request.launch_token,
                &request.parent_id,
                &request.spawner_id,
                &request.slug,
                &request.env,
            ),
            Self::Peer(spec) => (
                &spec.launch_token,
                &spec.parent_id,
                &spec.spawner_id,
                &spec.slug,
                &spec.env,
            ),
            _ => return None,
        };
        if env.contains_key(crate::task_slots::SERIES_FENCE_ENV) {
            return None;
        }
        let token = token.clone()?;
        Some((
            token.clone(),
            parent.as_ref().or(spawner.as_ref())?.clone(),
            slug.clone().unwrap_or(token),
        ))
    }

    fn quiet_deferrable(&self) -> Option<Vec<String>> {
        let (env, parent, spawner) = match self {
            Self::Local { request, .. } => (&request.env, &request.parent_id, &request.spawner_id),
            Self::Peer(spec) => (&spec.env, &spec.parent_id, &spec.spawner_id),
            _ => return None,
        };
        (env.contains_key(crate::session::ROSTER_HIDDEN_ENV)
            && !env.contains_key(crate::commands::execution::QUIET_START_ENV)
            && !(env.contains_key(crate::commands::execution::NARROW_START_ENV)
                && crate::windows::configured_local_policy()
                    .is_ok_and(|policy| policy.quiet_admits_narrow)))
        .then(|| parent.iter().chain(spawner).cloned().collect())
    }

    fn actor_mut(&mut self) -> Option<&mut crate::authorization::Actor> {
        match self {
            Self::Local { actor, .. } => Some(actor),
            Self::Peer(spec) => Some(&mut spec.actor),
            _ => None,
        }
    }

    fn admit_task_slot(&self) -> Result<Option<(fs::File, crate::windows::BackgroundWindow)>> {
        let env = match self {
            Self::Local { request, .. } => &request.env,
            Self::Peer(spec) => &spec.env,
            _ => return Ok(None),
        };
        if !env.contains_key(crate::task_slots::SERIES_FENCE_ENV) {
            return Ok(None);
        }

        // count the preceding slot's session before admitting another onto this host.
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths::state_dir()?.join("task-slot-admission.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("{TASK_SLOT_ADMISSION}another task slot launch is preparing")
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let window = crate::windows::BackgroundWindow::try_acquire_launch("task slots")?
            .with_context(|| {
                format!("{TASK_SLOT_ADMISSION}resource windows hold background starts")
            })?;
        Ok(Some((lock, window)))
    }

    fn execute(self, tracked: bool) -> Result<Json> {
        let mut laps = crate::commands::spawn::Laps::new("launch executor", None);
        let _slot = self.admit_task_slot()?;
        match self {
            Self::Local {
                request,
                source_home,
                project,
                cwd_implicit,
                carried_files,
                task_record,
                actor,
                machine_id,
            } => {
                let resolve = || {
                    let mut request = *request.clone();
                    let cwd = request
                        .cwd
                        .as_ref()
                        .map(|cwd| cwd.to_string_lossy().into_owned());
                    let resumed = resolve_launch_cwd_on_target(
                        &mut request,
                        cwd,
                        source_home.as_deref(),
                        project.as_ref(),
                        cwd_implicit,
                        &actor,
                    )?;

                    materialize_spawn_task(&request, task_record.as_deref())?;
                    let request = resolve_spawn_for_daemon(&request, &actor, Some(&machine_id))?;
                    finish_resume_spawn_preparation(resumed, &request)?;
                    crate::commands::spawn_files::materialize_for_spawn(&carried_files, &request)?;
                    Ok(request)
                };
                let token = tracked.then(|| request.launch_token.clone()).flatten();
                let resolve = || resolve_with_pending_proof(token.as_deref(), resolve);
                let request = resolve()?;
                laps.lap("resolve");
                send(Response::Launching);
                let terminal =
                    request.inline_mode == Some(crate::config_engine::RunnerMode::Terminal);
                let announced = Arc::new(StdMutex::new(None));
                let id = crate::commands::spawn::spawn_detached_resolving(
                    request,
                    resolve,
                    Instant::now(),
                    &announced,
                )?;
                laps.identify(&id);
                laps.lap("spawn");
                if !terminal {
                    crate::commands::spawn::wait_for_initial_delivery(&id)?;
                    laps.lap("initial_delivery");
                }
                Ok(Json::String(id))
            }
            Self::Peer(spec) => {
                let token = tracked.then(|| spec.launch_token.clone()).flatten();
                let resolve = || {
                    resolve_with_pending_proof(token.as_deref(), || {
                        resolve_local_spawn(*spec.clone())
                    })
                };
                let request = resolve()?;
                laps.lap("resolve");
                let terminal =
                    request.inline_mode == Some(crate::config_engine::RunnerMode::Terminal);
                let announced = Arc::new(StdMutex::new(None));
                let id = crate::commands::spawn::spawn_detached_resolving(
                    request,
                    resolve,
                    Instant::now(),
                    &announced,
                )?;
                laps.identify(&id);
                laps.lap("spawn");
                if !terminal {
                    crate::commands::spawn::wait_for_initial_delivery(&id)?;
                    laps.lap("initial_delivery");
                }
                Ok(Json::String(id))
            }
            Self::Managed {
                request,
                global_identity,
            } => {
                // launches of one identity serialize on the holder reservation
                // inside the spawn, across daemon boots; this recheck only
                // spares an unmanaged holder the launch attempt.
                let agent = request.agent.as_deref().context("managed launch agent")?;
                let cwd = request.cwd.as_deref().context("managed launch cwd")?;
                let key = agent_session_key(agent, cwd);
                for record in crate::agent_holder::live_holder_sessions(agent)? {
                    if (global_identity && !record.lifecycle_managed)
                        || agent_session_key(agent, session::config_resolution_cwd(&record)) == key
                    {
                        return Ok(Json::String(record.id));
                    }
                }
                if crate::commands::respawn::agent_respawn_in_flight(agent) {
                    bail!("profile `{agent}` is being respawned; its replacement is the holder");
                }
                let request = crate::commands::spawn::resolved_spawn_request(&request)?;
                match crate::commands::spawn::spawn_detached_with_deadline(
                    &request,
                    Instant::now(),
                    crate::commands::spawn::SESSION_START_TIMEOUT,
                    None,
                ) {
                    Ok(id) => Ok(Json::String(id)),
                    Err(error) => match error.downcast_ref::<crate::agent_holder::HolderExists>() {
                        Some(exists) => Ok(Json::String(exists.holder.clone())),
                        None => Err(error),
                    },
                }
            }
            Self::RespawnCandidate {
                mut source,
                body,
                actor,
            } => {
                let brief = source.brief.take();
                let record = source.materialize(
                    &body,
                    crate::events::ActionActor::from(&actor).speaks_for_a_person(),
                )?;
                let result = crate::commands::respawn::respawn_with_placement(
                    &record,
                    *body,
                    &actor,
                    crate::commands::respawn::RespawnPlacement::Candidate { brief },
                )?;
                crate::worktree_lifecycle::adopt_successor_for_respawn(
                    std::slice::from_ref(&record),
                    &result.new_id,
                )?;
                Ok(serde_json::to_value(result)?)
            }
            Self::Respawn { id, body, actor } => {
                let mut record = session::load_record(&id)
                    .with_context(|| format!("load session record for `{id}`"))?;
                session::enrich_derived_from_events(&mut record);
                Ok(serde_json::to_value(
                    crate::commands::respawn::respawn_record_on_daemon(&record, *body, &actor)?,
                )?)
            }
        }
    }
}

fn notify_preparation_failure(notice: Option<(String, String, String)>) {
    let Some((token, parent, name)) = notice else {
        return;
    };
    // a caller still following the token reads the failure within a poll or
    // two and reports it, or places the launch on another machine; mailing
    // then would announce a failure for a launch that runs elsewhere.
    let read_deadline = Instant::now() + FAILURE_READ_GRACE;
    while !crate::launch_attempt::failure_read(&token) && Instant::now() < read_deadline {
        std::thread::sleep(Duration::from_secs(1));
    }
    if crate::launch_attempt::failure_read(&token) {
        return;
    }
    let Ok(Some(crate::launch_attempt::Attempt::Failed {
        error,
        session_absent: true,
    })) = crate::launch_attempt::peek(&token)
    else {
        return;
    };
    let result = (|| -> Result<()> {
        let recipient = crate::commands::handoff::resolve_recipient(&parent)?;
        let message =
            format!("[team-machine] {name} failed to start\n{error}\nlaunch token: {token}");
        let key = format!("launch-failed:{token}");
        crate::commands::handoff::deliver_notice(
            &recipient,
            &token,
            &message,
            Some(&key),
            crate::mailbox::NoticeDelivery::Routine,
        )?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::error!(%token, %parent, error = %format!("{error:#}"), "notify parent of failed preparation");
    }
}

fn resolve_with_pending_proof<T>(
    token: Option<&str>,
    resolve: impl Fn() -> Result<T>,
) -> Result<T> {
    loop {
        match resolve() {
            Err(error) if token.is_some() && error.is::<crate::projects::ClaimedRootPending>() => {
                let token = token.expect("tracked launch token");
                let detail = format!("{error:#}");
                crate::launch_attempt::set_progress(token, Some(&detail))?;
                crate::worktree_lifecycle::phase(&detail);
            }
            result => {
                if let Some(token) = token {
                    crate::launch_attempt::set_progress(token, None)?;
                }
                return result;
            }
        }
    }
}

#[cfg(test)]
mod pending_proof_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_launch_that_waited_is_judged_on_current_permissions() {
        crate::test_env::with_temp_team_machine_home(|home| {
            let write = |relative: &str, body: &str| {
                let path = home.join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, body).unwrap();
            };
            let principal = "config/principals/peer.yaml";
            write(
                "config/permissions/peer.yaml",
                "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n",
            );
            write(
                principal,
                "schema: 1\nkind: service\nsubject: mc-peer\npermissions: global:peer\n",
            );
            let may_spawn = |actor: &crate::authorization::Actor| {
                crate::authorization::authorize(
                    actor,
                    crate::authorization::Action::SessionSpawn,
                    &crate::authorization::Resource::SpawnTarget {
                        machine_id: None,
                        project_id: Some("proj".into()),
                        parent_id: None,
                        team_run_id: None,
                    },
                    crate::session::now_ms(),
                )
                .allowed
            };
            let mut actor = crate::authorization::global_principal_actor(
                crate::config_engine::PrincipalKind::Service,
                Some("mc-peer"),
                crate::session::now_ms() - 11 * 60 * 1_000,
            )
            .unwrap();
            actor.machine_id = Some("mc-peer".into());
            assert!(!may_spawn(&actor));
            renew_actor(&mut actor);
            assert!(may_spawn(&actor));
            assert_eq!(actor.machine_id.as_deref(), Some("mc-peer"));

            std::fs::remove_file(home.join(principal)).unwrap();
            renew_actor(&mut actor);
            assert!(!may_spawn(&actor));
        });
    }

    #[test]
    fn remote_launch_preparation_requires_a_proven_receipt() {
        {
            use std::os::unix::fs::PermissionsExt;
            crate::test_env::with_temp_team_machine_home(|home| {
                let adapter = home.join("failing-adapter");
                std::fs::write(
                    &adapter,
                    "#!/bin/sh\necho 'ssh timed out during target allocation' >&2\nexit 1\n",
                )
                .unwrap();
                std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o755)).unwrap();
                let mut snapshot = crate::config_engine::load_from_roots(home, None)
                    .snapshot
                    .unwrap();
                let snapshot = Arc::make_mut(&mut snapshot);
                snapshot.engine = Some(crate::config_engine::Sourced {
                    id: "engine".into(),
                    qualified_id: "global:engine".into(),
                    scope: crate::config_engine::ConfigScope::Global,
                    path: home.join("engine.yaml"),
                    value: crate::config_engine::EngineFile::default(),
                });
                snapshot
                    .engine
                    .as_mut()
                    .unwrap()
                    .value
                    .execution_targets
                    .insert(
                        "test".into(),
                        crate::config_engine::ExecutionTarget {
                            label: "test".into(),
                            description: None,
                            adapter,
                            config: serde_json::Value::Null,
                            auto: None,
                        },
                    );
                let parent: crate::session::SessionRecord = serde_json::from_value(serde_json::json!({
                "id": "p-parent", "pid": 1, "command": ["codex"], "cwd": home,
                "scope": "project", "harness": "codex", "started_at_ms": 1,
                "socket_path": home.join("parent.sock"), "pty_log_path": home.join("parent.pty"),
                "events_path": home.join("parent.events"), "summary_path": home.join("parent.md")
            }))
            .unwrap();
                crate::session::write_record(&parent).unwrap();
                let mut request: crate::commands::spawn::SpawnRequest = serde_json::from_value(serde_json::json!({
                "cwd": home, "cwd_implicit": false, "exec_explicit_cwd": false, "here": false,
                "command": ["codex"], "options": {}, "account_pool": [], "sidecars_off": false,
                "lifecycle_managed": false, "dry_run": false, "json": false,
                "quiet": true, "artifact_overrides": {}, "env": {}, "idle": false,
                "tier_via_named_agent": false, "in_place": false, "wait": false, "pty_raw_output": false,
                "execution_target": "test", "parent_id": parent.id, "slug": "worker", "launch_token": "lt-preparation-test"
            })).unwrap();
                let notice = (
                    "lt-preparation-test".to_string(),
                    parent.id.clone(),
                    "worker".to_string(),
                );
                let pending = crate::launch_attempt::begin(&notice.0).unwrap();
                let failure = match crate::execution_target::prepare(&mut request, snapshot) {
                    Err(error) => error,
                    Ok(_) => panic!("the adapter must refuse preparation"),
                };
                pending.finish(&Err(failure));
                notify_preparation_failure(Some(notice.clone()));
                let messages = crate::mailbox::read_all(&parent.scope, &parent.id).unwrap();
                assert_eq!(messages.len(), 1);
                assert!(
                    messages[0]
                        .body
                        .contains("ssh timed out during target allocation")
                );
                let execution = crate::execution_receipt::read(&notice.0).unwrap().unwrap();
                assert!(
                    execution
                        .error
                        .unwrap()
                        .contains("ssh timed out during target allocation")
                );
                assert!(crate::launch_attempt::begin(&notice.0).is_err());
                assert!(crate::launch_attempt::register_wrapper(&notice.0).is_err());
            });
        }

        (|| {
            let _home = crate::machine::TempStateHome::new();
            let token = "lt-pending-root-proof";
            let attempt = crate::launch_attempt::begin(token).unwrap();
            let calls = Cell::new(0);
            let result = resolve_with_pending_proof(Some(token), || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    return Err(crate::projects::ClaimedRootPending(
                        "git cat-file commit root in /checkout timed out".into(),
                    )
                    .into());
                }
                assert!(
                    crate::launch_attempt::peek(token)
                        .unwrap()
                        .unwrap()
                        .is_pending()
                );
                assert!(crate::launch_attempt::begin(token).is_err());
                assert!(
                    crate::launch_attempt::progress(token).unwrap().unwrap()["detail"]
                        .as_str()
                        .unwrap()
                        .contains("git cat-file commit root in /checkout timed out")
                );
                Ok("p-started".to_string())
            })
            .unwrap();
            assert_eq!(calls.get(), 2);
            attempt.finish(&Ok(result));
            assert!(matches!(
                crate::launch_attempt::peek(token).unwrap(),
                Some(crate::launch_attempt::Attempt::Started { .. })
            ));
            assert!(crate::launch_attempt::progress(token).unwrap().is_none());

            let calls = Cell::new(0);
            let refusal = resolve_with_pending_proof(Some(token), || -> Result<()> {
                calls.set(calls.get() + 1);
                anyhow::bail!("no checkout of the project")
            })
            .unwrap_err();
            assert!(refusal.to_string().contains("no checkout"));
            assert_eq!(calls.get(), 1);
        })();
    }
}

#[derive(Serialize, Deserialize)]
enum Response {
    Accepted,
    Phase(String),
    Launching,
    Announced(String),
    Finished(std::result::Result<Json, String>),
}

fn send(response: Response) -> bool {
    // the daemon can exit or its HTTP caller can disappear. neither transfers
    // launch ownership back: finish the operation and its durable receipts.
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, &response).is_ok()
        && output.write_all(b"\n").is_ok()
        && output.flush().is_ok()
}

fn send_finished(
    outcome: std::result::Result<Json, String>,
    failure_notice: Option<(String, String, String)>,
) {
    if !send(Response::Finished(outcome)) {
        notify_preparation_failure(failure_notice);
    }
}

pub(crate) fn announce(id: &str) {
    PAST_PREPARATION.store(true, Ordering::Relaxed);
    if EXECUTOR.load(Ordering::Relaxed) {
        send(Response::Announced(id.to_string()));
    }
}

/// true while the token's receipt is unsettled and its launch is not proven gone, or when
/// the receipt cannot be read. either way the outcome is unknown, never a settled failure.
fn launch_may_still_start(token: &str) -> bool {
    match crate::launch_attempt::peek(token) {
        Ok(Some(attempt)) => {
            matches!(attempt, crate::launch_attempt::Attempt::Started { .. })
                || attempt.may_still_start(token).unwrap_or(true)
        }
        Ok(None) => false,
        Err(_) => true,
    }
}

pub(crate) fn run() -> Result<i32> {
    // stdout carries executor responses; lifecycle timings belong on stderr.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(crate::diag::tracing_filter("info"))
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    let (request, tracked): (Request, bool) =
        serde_json::from_slice(&bytes).context("read launch executor request")?;
    let attempt = if tracked {
        Some(crate::launch_attempt::PendingAttempt::adopt(
            request.token().context("tracked launch requires a token")?,
        )?)
    } else {
        None
    };
    EXECUTOR.store(true, Ordering::Relaxed);
    let failure_notice = request.failure_notice();
    crate::worktree_lifecycle::report_phases_with(|phase| {
        *LAST_PHASE.lock().unwrap_or_else(|e| e.into_inner()) = Some(phase.to_string());
        send(Response::Phase(phase.to_string()));
    });
    if tracked && matches!(request, Request::Local { .. } | Request::Peer(_)) {
        let token = request.token().map(str::to_owned);
        let timeout = preparation_timeout();
        let failure_notice = failure_notice.clone();
        std::thread::spawn(move || {
            std::thread::sleep(timeout);
            if PAST_PREPARATION.load(Ordering::Relaxed) {
                return;
            }
            // settle the receipt before exiting: a failed receipt fences any
            // wrapper that would register later, so a retry cannot duplicate.
            let phase = LAST_PHASE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| "no phase reported".to_string());
            let message = format!(
                "launch preparation exceeded {}s without creating a session (last phase: {phase})",
                timeout.as_secs()
            );
            if let Some(attempt) = token
                .as_deref()
                .and_then(|token| crate::launch_attempt::PendingAttempt::adopt(token).ok())
            {
                attempt.finish(&Err(anyhow::anyhow!("{message}")));
            }
            send_finished(Err(message), failure_notice);
            std::process::exit(1);
        });
    }
    let outcome = request.execute(tracked);
    PAST_PREPARATION.store(true, Ordering::Relaxed);
    if let Some(attempt) = attempt {
        let result = outcome
            .as_ref()
            .map(|value| {
                value
                    .as_str()
                    .expect("spawn result is a session id")
                    .to_string()
            })
            .map_err(|error| anyhow::anyhow!("{error:#}"));
        attempt.finish(&result);
    }
    send_finished(
        outcome.map_err(|error| format!("{error:#}")),
        failure_notice,
    );
    Ok(0)
}

/// a machine or device credential lasts five minutes, and a launch can wait longer than that for a
/// quiet window. its permissions are read again when the wait ends, so a grant removed meanwhile
/// refuses the launch and the time spent waiting does not.
fn renew_actor(actor: &mut crate::authorization::Actor) {
    use crate::authorization::ActorKind;
    if !matches!(actor.kind, ActorKind::Service | ActorKind::HumanDevice) {
        return;
    }
    match refresh_long_lived_principal(actor) {
        Ok(mut renewed) => {
            renewed.machine_id = actor.machine_id.take();
            *actor = renewed;
        }
        Err(error) => {
            tracing::warn!(actor = %actor.id, error = %error.message, "renew launch actor")
        }
    }
}

async fn wait_outside_quiet(
    owners: Vec<String>,
    token: Option<&str>,
    inventory: Option<&crate::spawn_inventory::ActiveSpawn>,
) {
    let mut last_blocker = None;
    loop {
        let owners = owners.clone();
        let blocker =
            tokio::task::spawn_blocking(move || crate::windows::quiet_launch_blocker(&owners))
                .await
                .unwrap_or_default()
                .filter(|_| token.is_none_or(launch_may_still_start));
        if blocker != last_blocker {
            if let Some(token) = token
                && let Err(error) = crate::launch_attempt::set_progress(token, blocker.as_deref())
            {
                tracing::warn!(%token, %error, "record quiet launch progress");
            }
            if let Some(detail) = &blocker {
                tracing::info!(?token, %detail, "command launch deferred");
                if let Some(inventory) = inventory {
                    inventory.set_detail(detail.clone());
                }
            } else if let Some(inventory) = inventory {
                inventory.set_phase(crate::spawn_inventory::SpawnPhase::Preparing);
            }
        }
        if blocker.is_none() {
            return;
        }
        last_blocker = blocker;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub(super) enum LaunchWait {
    Complete,
    Deadline,
    Accepted,
}

pub(super) fn handoff(
    attempt: Option<crate::launch_attempt::PendingAttempt>,
    pid: u32,
    mut input: impl Write,
    bytes: &[u8],
    gate: tokio::sync::OwnedRwLockReadGuard<()>,
) -> Result<Option<tokio::sync::OwnedRwLockReadGuard<()>>> {
    let tracked = attempt.is_some();
    if let Some(attempt) = attempt {
        attempt.transfer(pid)?;
    }
    input
        .write_all(bytes)
        .context("deliver launch executor request")?;
    drop(input);
    // callers with a receipt can recover a reply after exec closes the pipe.
    Ok((!tracked).then_some(gate))
}

pub(super) async fn execute<T: serde::de::DeserializeOwned>(
    mut request: Request,
    attempt: Option<crate::launch_attempt::PendingAttempt>,
    gate: tokio::sync::OwnedRwLockReadGuard<()>,
    inventory: Option<crate::spawn_inventory::ActiveSpawn>,
    wait: LaunchWait,
) -> Result<T> {
    let pending_token = attempt
        .as_ref()
        .and_then(|_| request.token().map(str::to_owned));
    let early_receipt = matches!(wait, LaunchWait::Accepted) && pending_token.is_some();
    let failure_notice = request.failure_notice();
    if let Some(owners) = request.quiet_deferrable() {
        wait_outside_quiet(owners, pending_token.as_deref(), inventory.as_ref()).await;
        request = tokio::task::spawn_blocking(move || {
            request.actor_mut().map(renew_actor);
            request
        })
        .await
        .context("renew launch actor")?;
    }
    let (sender, mut receiver) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("launch-executor".to_string())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let bytes = serde_json::to_vec(&(request, attempt.is_some()))?;
                let mut command = Command::new(paths::running_binary()?);
                command
                    .arg("_launch-executor")
                    .current_dir(paths::state_dir()?)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit());
                crate::commands::spawn::apply_spawn_wrapper_bypass_env(&mut command);
                crate::process_env::mark_detached(&mut command);
                let mut child = command
                    .spawn()
                    .context("start independent launch executor")?;
                let output = child.stdout.take().context("launch executor stdout")?;
                let input = child.stdin.take().context("launch executor stdin")?;
                let pid = child.id();
                // always reap, including a failed transfer. an EOF without a request
                // exits the child before any launch or respawn side effect.
                crate::reaper::reap_detached(child);
                let _reply_gate = handoff(attempt, pid, input, &bytes, gate)?;
                if early_receipt {
                    let _ = sender.send(Ok(Response::Accepted));
                }
                let mut inventory = inventory;
                for line in std::io::BufReader::new(output).lines() {
                    let response = line
                        .context("read launch executor response")
                        .and_then(|line| {
                            serde_json::from_str(&line).context("decode launch executor response")
                        });
                    match response {
                        Ok(Response::Phase(detail)) => {
                            if let Some(inventory) = &inventory {
                                inventory.set_detail(detail);
                            }
                        }
                        Ok(Response::Launching) => {
                            if let Some(inventory) = &inventory {
                                inventory.set_phase(crate::spawn_inventory::SpawnPhase::Launching);
                            }
                        }
                        Ok(response) => {
                            if matches!(&response, Response::Finished(_))
                                && let Some(inventory) = inventory.take()
                            {
                                inventory.finish();
                            }
                            // a reply nobody receives (the caller timed out or left)
                            // is the only failure the parent must hear by mail.
                            let finished = matches!(&response, Response::Finished(_));
                            if (sender.send(Ok(response)).is_err() || early_receipt) && finished {
                                notify_preparation_failure(failure_notice.clone());
                            }
                        }
                        Err(error) => {
                            let _ = sender
                                .send(Err(anyhow::Error::new(Unconfirmed(format!("{error:#}")))));
                            break;
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                let _ = sender.send(Err(error));
            }
        })
        .context("start launch executor owner thread")?;

    let deadline = tokio::time::sleep(crate::commands::spawn::SESSION_START_TIMEOUT);
    tokio::pin!(deadline);
    let mut expired = false;
    let mut announced = None;
    loop {
        tokio::select! {
            response = receiver.recv() => {
                match response.context(Unconfirmed("executor exited without an outcome".to_string()))?? {
                    Response::Accepted if early_receipt && pending_token.is_some() => {
                        return Err(anyhow::Error::new(crate::commands::spawn::SessionPreparationPending {
                            token: pending_token.expect("accepted launch token"),
                        }));
                    }
                    Response::Accepted => {},
                    Response::Launching | Response::Phase(_) => {},
                    Response::Announced(id) => announced = Some(id),
                    Response::Finished(result) => {
                        let value = result.map_err(|message| {
                            // a failure is a refusal only once the receipt says the launch
                            // is settled. a live wrapper keeps it pending, and a caller that
                            // reads this as a rejection retries on another machine while the
                            // first session keeps running.
                            if pending_token.as_deref().is_some_and(launch_may_still_start) {
                                anyhow::Error::new(Unconfirmed(message))
                            } else {
                                anyhow::Error::msg(message)
                            }
                        })?;
                        return serde_json::from_value(value)
                            .context("decode launch executor outcome");
                    }
                }
            }
            _ = &mut deadline, if !expired => expired = true,
        }
        if matches!(wait, LaunchWait::Deadline) && expired {
            if let Some(id) = announced.take() {
                return Err(anyhow::Error::new(
                    crate::commands::spawn::SessionStartPending { id },
                ));
            }
            if let Some(token) = pending_token {
                return Err(anyhow::Error::new(
                    crate::commands::spawn::SessionPreparationPending { token },
                ));
            }
        }
    }
}
