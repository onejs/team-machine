//! receiver-owned landing checks; this authority never reaches session spawning.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::authorization::{Action, Actor, ActorKind, Resource};

// only explicit request refusals are definitive; every other error retains custody.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Rejection {
    Invalid,
    Forbidden,
    Conflict,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "landing request {:?}", self)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Binding {
    pub machine_id: String,
    pub source_machine_id: String,
    pub repository: PathBuf,
    /// receiver-owned Git identity, independent of the grant's project resource.
    pub repository_project_id: String,
    /// a receiver-configured git fetch URL, never a request field.
    pub source_repository: String,
    pub transport_config: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub request_id: String,
    pub project_id: String,
    pub base: String,
    pub head: String,
    pub checker: String,
    pub shard: u8,
    pub shards: u8,
    #[serde(default)]
    pub repair: bool,
    pub prefix_parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Start {
        check: Check,
    },
    Cancel {
        project_id: String,
        request_id: String,
    },
    Release {
        project_id: String,
        request_id: String,
    },
}

impl Request {
    pub fn project(&self) -> &str {
        match self {
            Self::Start { check } => &check.project_id,
            Self::Cancel { project_id, .. } | Self::Release { project_id, .. } => project_id,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Start { check } => &check.request_id,
            Self::Cancel { request_id, .. } | Self::Release { request_id, .. } => request_id,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.project().starts_with("proj-") && self.project().len() <= 128,
            "invalid landing project"
        );
        ensure!(
            self.id().len() == 36
                && self.id().bytes().enumerate().all(|(i, byte)| {
                    if [8, 13, 18, 23].contains(&i) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
                    }
                }),
            "invalid landing request id"
        );
        if let Self::Start { check } = self {
            for oid in [&check.base, &check.head, &check.checker]
                .into_iter()
                .chain(check.prefix_parent.iter())
            {
                ensure!(
                    oid.len() == 40
                        && oid
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "landing source requires full commit ids"
                );
            }
            ensure!(
                (1..=8).contains(&check.shards) && check.shard < check.shards,
                "invalid landing shard"
            );
            ensure!(
                check.shard == 0 || (!check.repair && check.prefix_parent.is_none()),
                "only shard zero accepts repair or prefix inputs"
            );
        }
        Ok(())
    }
}

pub fn require_grant(actor: &Actor, request: &Request, machine: &str) -> Result<()> {
    request.validate().context(Rejection::Invalid)?;
    if actor.kind != ActorKind::Service {
        return Err(anyhow::anyhow!("landing checks require an authenticated machine principal; session delegation is not supported"))
            .context(Rejection::Forbidden);
    }
    crate::authorization::enforce(
        actor,
        Action::LandingCheck,
        &Resource::project(request.project(), Some(machine.to_owned())),
        crate::session::now_ms(),
    )
    .map_err(|decision| anyhow::anyhow!("landing check denied: {}", decision.reason))
    .context(Rejection::Forbidden)
}

pub fn authorize<'a>(
    actor: &Actor,
    request: &Request,
    machine: &str,
    bindings: &'a BTreeMap<String, Binding>,
) -> Result<&'a Binding> {
    require_grant(actor, request, machine)?;
    let binding = bindings
        .get(request.project())
        .context("no receiver landing binding for this project")
        .context(Rejection::Forbidden)?;
    if binding.machine_id != machine {
        return Err(anyhow::anyhow!(
            "landing binding belongs to another machine"
        ))
        .context(Rejection::Forbidden);
    }
    if actor.id != binding.source_machine_id {
        return Err(anyhow::anyhow!(
            "landing binding belongs to another source principal"
        ))
        .context(Rejection::Forbidden);
    }
    ensure!(
        binding.repository.is_absolute()
            && binding.transport_config.is_absolute()
            && binding.repository_project_id.starts_with("proj-")
            && binding.repository_project_id.len() <= 128
            && !binding.source_repository.is_empty(),
        "incomplete receiver landing binding"
    );
    Ok(binding)
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Stored {
    source_machine: String,
    binding: Binding,
    check: Check,
}

fn require_same_acceptance(prior: &Stored, requested: &Stored) -> Result<()> {
    if prior != requested {
        return Err(anyhow::anyhow!(
            "landing request id is already bound to different contents"
        ))
        .context(Rejection::Conflict);
    }
    Ok(())
}

fn write_acceptance(directory: &std::path::Path, stored: &Stored) -> Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(directory.join("request.json"))?;
    file.write_all(&serde_json::to_vec(stored)?)?;
    file.sync_all()?;
    std::fs::File::open(directory)?.sync_all()?;
    std::fs::File::open(directory.parent().context("missing acceptance root")?)?.sync_all()?;
    Ok(())
}

fn backend_script(name: &str) -> Result<PathBuf> {
    let dispatcher = crate::commands::execution::configured_dispatcher()?
        .context("landing checks require an installed execution backend")?;
    Ok(dispatcher
        .parent()
        .context("execution dispatcher has no directory")?
        .join(name))
}

pub fn apply(actor: &Actor, request: Request, machine: &str) -> Result<serde_json::Value> {
    let id = request.id().to_owned();
    apply_inner(actor, request, machine).with_context(|| {
        format!("landing request {id}; retain this id if the outcome is unresolved")
    })
}

fn apply_inner(actor: &Actor, request: Request, machine: &str) -> Result<serde_json::Value> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let binding = authorize(actor, &request, machine, &engine.execution.landing_checks)?;
    let project = crate::projects::configured_project_for_path(&binding.repository, Some(machine))?;
    if project.project_id != binding.repository_project_id {
        return Err(anyhow::anyhow!(
            "receiver repository does not match configured repository project identity"
        ))
        .context(Rejection::Forbidden);
    }
    let root = crate::paths::state_dir()?.join("landing-checks");
    std::fs::create_dir_all(&root)?;
    let directory = root.join(request.id());
    if let Request::Start { check } = request {
        let stored = Stored {
            source_machine: actor.id.clone(),
            binding: binding.clone(),
            check,
        };
        match std::fs::create_dir(&directory) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
                }
                // acceptance is durable before launch. a crash here stays unknown;
                // neither a duplicate nor altered request may start another check.
                write_acceptance(&directory, &stored)?;
                let output = std::fs::File::create(directory.join("output"))?;
                let mut command = Command::new("bun");
                command.env_clear();
                for key in ["HOME", "PATH", "SSH_AUTH_SOCK", "TM_HOME"] {
                    if let Some(value) = std::env::var_os(key) {
                        command.env(key, value);
                    }
                }
                command
                    .arg(backend_script("backend/landing-check.ts")?)
                    .arg(&directory)
                    .env(
                        "TM_EXEC_RECEIPT_SETTINGS",
                        serde_json::to_string(&crate::execution_receipt::settings()?)?,
                    )
                    .stdin(Stdio::null())
                    .stdout(output.try_clone()?)
                    .stderr(output)
                    .env_remove("TM_SESSION")
                    .env_remove("TM_TOKEN");
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    command.process_group(0);
                }
                let child = command.spawn().context("start receiver landing recipe")?;
                let receipt = serde_json::json!({ "request_id": stored.check.request_id, "directory": directory, "pid": child.id() });
                // reap without tying the check's lifetime to an HTTP connection.
                std::thread::spawn(move || {
                    let mut child = child;
                    let _ = child.wait();
                });
                std::fs::write(
                    directory.join("receipt.json"),
                    serde_json::to_vec(&receipt)?,
                )?;
                Ok(receipt)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let prior: Stored =
                    serde_json::from_slice(&std::fs::read(directory.join("request.json"))?)?;
                require_same_acceptance(&prior, &stored)?;
                serde_json::from_slice(&std::fs::read(directory.join("receipt.json")).context("landing acceptance exists but launch outcome is unknown; do not resubmit with another id")?).map_err(Into::into)
            }
            Err(error) => Err(error.into()),
        }
    } else {
        let stored: Stored =
            serde_json::from_slice(&std::fs::read(directory.join("request.json"))?)?;
        if stored.source_machine != actor.id
            || stored.binding != *binding
            || stored.check.project_id != request.project()
        {
            return Err(anyhow::anyhow!("landing request ownership changed"))
                .context(Rejection::Conflict);
        }
        match request {
            Request::Cancel { .. } => {
                // the receiver runner owns this socket and its exact child group;
                // a persisted pid is never used to signal a possibly reused process.
                if !directory.join("exit").is_file() {
                    use std::io::Write;
                    let mut socket = std::os::unix::net::UnixStream::connect(
                        directory.join("control.sock"),
                    )
                    .context(
                        "check has not acknowledged cancellation; launch outcome remains unknown",
                    )?;
                    socket.write_all(b"cancel\n")?;
                }
                Ok(serde_json::json!({ "cancellation_requested": true }))
            }
            Request::Release { .. } => {
                ensure!(
                    directory.join("exit").is_file(),
                    "landing check is still running; retain its evidence"
                );
                let ownership: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(directory.join("ownership.json"))?)?;
                ensure!(
                    ownership
                        .get("released")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true),
                    "landing descendant cleanup remains unconfirmed"
                );
                // retain acceptance as a tombstone so delayed cloud redelivery
                // cannot execute an already released request again.
                for name in ["source", "snapshot", "delivery", "backend-join"] {
                    let path = directory.join(name);
                    if path.is_dir() {
                        std::fs::remove_dir_all(path)?;
                    }
                }
                Ok(serde_json::json!({ "released": true }))
            }
            Request::Start { .. } => unreachable!(),
        }
    }
}

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    #[arg(long)]
    machine: String,
    #[arg(long)]
    request_json: String,
    #[arg(long, requires = "delivery_dir")]
    follow_host: Option<String>,
    #[arg(long, requires = "follow_host")]
    delivery_dir: Option<PathBuf>,
}

pub fn run(args: Args) -> Result<i32> {
    let request: Request = serde_json::from_str(&args.request_json)?;
    request.validate()?;
    ensure!(
        args.follow_host.is_none() || matches!(request, Request::Start { .. }),
        "only a start request can follow output"
    );
    let machine = args.machine;
    crate::paths::validate_machine_id(&machine)?;
    let response: serde_json::Value = crate::commands::federated::DaemonClient::load()?
        .post_json(&format!("/api/machines/{machine}/landing-check"), &request)
        .with_context(|| {
            format!(
                "landing request {}; retain this id if the outcome is unresolved",
                request.id()
            )
        })?;
    let receipt = response.get("payload").with_context(|| {
        format!(
            "landing request {} has no receipt; retain this id",
            request.id()
        )
    })?;
    if matches!(request, Request::Start { .. }) {
        ensure!(
            receipt
                .get("request_id")
                .and_then(serde_json::Value::as_str)
                == Some(request.id()),
            "landing receipt names another request; retain requested id {}",
            request.id()
        );
    }
    if let (Some(host), Some(delivery)) = (args.follow_host, args.delivery_dir) {
        let status = Command::new("bun")
            .arg("--no-env-file")
            .arg(backend_script("landing-check-follow.ts")?)
            .arg(&machine)
            .arg(host)
            .arg(delivery)
            .arg(serde_json::to_string(receipt)?)
            .arg(request.project())
            .status()?;
        Ok(status.code().unwrap_or(1))
    } else {
        println!("{}", serde_json::to_string(receipt)?);
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authorization::{ACTOR_CLAIM_VERSION, ActorGrant};
    use crate::config_engine::{ExplicitResourceKind, PermissionScope};

    #[test]
    fn landing_authority_binds_machine_project_recipe_and_acceptance_without_delegating_shell() {
        let (_guard, home) = crate::test_env::EnvGuard::isolated_home();
        let repository = home.path().join("repository");
        std::fs::create_dir(&repository).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "seed",
            ],
        ] {
            let output = Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let now = crate::session::now_ms();
        let check = Check {
            request_id: "00000000-0000-0000-0000-000000000001".into(),
            project_id: "proj-target".into(),
            base: "a".repeat(40),
            head: "b".repeat(40),
            checker: "c".repeat(40),
            shard: 0,
            shards: 1,
            repair: false,
            prefix_parent: None,
        };
        let request = Request::Start {
            check: check.clone(),
        };
        let binding = Binding {
            machine_id: "mc-target".into(),
            source_machine_id: "mc-source".into(),
            repository: repository.clone(),
            repository_project_id: crate::projects::ProjectRecord::derive(
                &repository,
                Some("mc-target"),
            )
            .project_id,
            source_repository: "ssh://source/repo".into(),
            transport_config: "/tmp/receiver-transport.json".into(),
        };
        let bindings = BTreeMap::from([(check.project_id.clone(), binding.clone())]);
        let actor = Actor {
            claim_version: ACTOR_CLAIM_VERSION,
            permission_profile: None,
            large_model: false,
            kind: ActorKind::Service,
            id: "mc-source".into(),
            grants: vec![ActorGrant {
                action: Action::LandingCheck.as_str().into(),
                scope: PermissionScope::Resource {
                    kind: ExplicitResourceKind::Project,
                    resource: check.project_id.clone(),
                },
            }],
            issued_at_ms: now,
            expires_at_ms: now + 60_000,
            machine_id: Some("mc-source".into()),
            project_id: None,
            parent_id: None,
            reply_source_session: None,
            team_run_id: None,
        };
        assert_eq!(
            authorize(&actor, &request, "mc-target", &bindings).unwrap(),
            &binding
        );
        let mut wrong = actor.clone();
        wrong.id = "mc-other".into();
        assert!(authorize(&wrong, &request, "mc-target", &bindings).is_err());
        assert!(authorize(&actor, &request, "mc-other", &bindings).is_err());
        let mut other = check.clone();
        other.project_id = "proj-other".into();
        assert!(
            authorize(
                &actor,
                &Request::Start { check: other },
                "mc-target",
                &bindings
            )
            .is_err()
        );
        let mut delegated = actor.clone();
        delegated.kind = ActorKind::AgentSession;
        assert!(authorize(&delegated, &request, "mc-target", &bindings).is_err());
        let mut purpose = actor.clone();
        purpose.grants[0].action = Action::SessionSpawn.as_str().into();
        assert!(authorize(&purpose, &request, "mc-target", &bindings).is_err());
        assert!(authorize(&actor, &request, "mc-target", &BTreeMap::new()).is_err());
        assert!(
            !crate::authorization::authorize(
                &actor,
                Action::SessionSpawn,
                &Resource::spawn_target(
                    Some("mc-target".into()),
                    Some(check.project_id.clone()),
                    None,
                    None
                ),
                now
            )
            .allowed
        );
        for field in [
            "command",
            "params",
            "env",
            "permissions",
            "stdin_b64",
            "source_repository",
            "repository_project_id",
        ] {
            let mut payload = serde_json::to_value(&request).unwrap();
            payload["check"][field] = serde_json::json!("arbitrary");
            assert!(
                serde_json::from_value::<Request>(payload).is_err(),
                "accepted {field}"
            );
        }
        let mut payload = serde_json::to_value(&request).unwrap();
        payload["command"] = serde_json::json!(["sh", "-c", "arbitrary"]);
        assert!(serde_json::from_value::<Request>(payload).is_err());
        let prior = Stored {
            source_machine: actor.id.clone(),
            binding,
            check,
        };
        require_same_acceptance(&prior, &prior).unwrap();
        let mut altered = prior.clone();
        altered.check.head = "d".repeat(40);
        assert!(require_same_acceptance(&prior, &altered).is_err());
        let mut altered = prior.clone();
        altered.binding.repository_project_id = "proj-other-repo".into();
        assert!(require_same_acceptance(&prior, &altered).is_err());
        let mut incomplete = serde_json::to_value(&prior.binding).unwrap();
        incomplete
            .as_object_mut()
            .unwrap()
            .remove("repository_project_id");
        assert!(serde_json::from_value::<Binding>(incomplete).is_err());

        // replay an inert acceptance through the real Git/configuration path.
        // no dispatcher is installed and no check process may be launched.
        assert_ne!(prior.binding.repository_project_id, prior.check.project_id);
        let mut engine = crate::config_engine::EngineFile::default();
        engine.projects.roots = vec![repository];
        engine.execution.landing_checks = bindings;
        let save_engine = |engine: &crate::config_engine::EngineFile| {
            std::fs::write(
                home.path().join("config/engine.yaml"),
                serde_yaml::to_string(engine).unwrap(),
            )
            .unwrap();
            crate::config_engine::forget_runtime_global_snapshot_for_test().unwrap();
        };
        save_engine(&engine);
        let directory = home
            .path()
            .join("landing-checks")
            .join(&prior.check.request_id);
        std::fs::create_dir_all(&directory).unwrap();
        write_acceptance(&directory, &prior).unwrap();
        let receipt = serde_json::json!({ "request_id": prior.check.request_id, "inert": true });
        std::fs::write(
            directory.join("receipt.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        assert_eq!(
            apply(&actor, request.clone(), "mc-target").unwrap(),
            receipt
        );

        // the authority resource cannot stand in for the receiver's Git identity.
        engine
            .execution
            .landing_checks
            .get_mut(request.project())
            .unwrap()
            .repository_project_id = request.project().into();
        save_engine(&engine);
        let error = format!(
            "{:#}",
            apply(&actor, request.clone(), "mc-target").unwrap_err()
        );
        assert!(
            error.contains("configured repository project identity"),
            "{error}"
        );
        engine
            .execution
            .landing_checks
            .get_mut(request.project())
            .unwrap()
            .repository_project_id = prior.binding.repository_project_id.clone();
        engine.projects.roots.clear();
        save_engine(&engine);
        assert!(apply(&actor, request.clone(), "mc-target").is_err());
        engine.projects.roots = vec![prior.binding.repository.clone()];
        save_engine(&engine);
        std::fs::remove_file(directory.join("receipt.json")).unwrap();
        let error = format!(
            "{:#}",
            apply(&actor, request.clone(), "mc-target").unwrap_err()
        );
        assert!(error.contains("launch outcome is unknown"), "{error}");
        assert!(error.contains(request.id()), "{error}");
        assert!(!directory.join("receipt.json").exists());
        let persisted: Stored =
            serde_json::from_slice(&std::fs::read(directory.join("request.json")).unwrap())
                .unwrap();
        assert_eq!(persisted, prior);
        let status = |error| {
            let response = axum::response::IntoResponse::into_response(
                crate::serve::landing_check_error(error),
            );
            response.status().as_u16()
        };
        assert_eq!(
            status(apply(&actor, request.clone(), "mc-target").unwrap_err()),
            503
        );
        let mut denied = actor.clone();
        denied.grants.clear();
        assert_eq!(
            status(apply(&denied, request.clone(), "mc-target").unwrap_err()),
            403
        );
        let mut invalid = prior.check.clone();
        invalid.shards = 0;
        assert_eq!(
            status(apply(&actor, Request::Start { check: invalid }, "mc-target").unwrap_err()),
            400
        );
        let mut conflict = prior.check.clone();
        conflict.head = "d".repeat(40);
        assert_eq!(
            status(apply(&actor, Request::Start { check: conflict }, "mc-target").unwrap_err()),
            409
        );
        for operation in [
            Request::Cancel {
                project_id: prior.check.project_id.clone(),
                request_id: prior.check.request_id.clone(),
            },
            Request::Release {
                project_id: prior.check.project_id.clone(),
                request_id: prior.check.request_id.clone(),
            },
        ] {
            assert_eq!(
                status(apply(&actor, operation, "mc-target").unwrap_err()),
                503
            );
        }
        for code in [400, 403, 409, 503] {
            let error = crate::serve::landing_check_cloud_result(serde_json::json!({
                "daemon_error": { "status": code, "body": { "error": "fixture" } }
            }))
            .unwrap_err();
            assert_eq!(
                axum::response::IntoResponse::into_response(error)
                    .status()
                    .as_u16(),
                code
            );
        }
        // malformed persisted acceptance cannot prove a refusal or permit relaunch.
        std::fs::write(directory.join("request.json"), b"{").unwrap();
        assert_eq!(
            status(apply(&actor, request.clone(), "mc-target").unwrap_err()),
            503
        );
        write_acceptance(&directory, &prior).unwrap();
        let mut shard = prior.check.clone();
        shard.shard = 1;
        assert!(Request::Start { check: shard }.validate().is_err());
        let mut shard = prior.check.clone();
        shard.shards = 9;
        assert!(Request::Start { check: shard }.validate().is_err());
        let mut source = prior.check;
        source.head = "HEAD; arbitrary".into();
        assert!(Request::Start { check: source }.validate().is_err());
    }
}
