use super::*;

#[derive(Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub(super) struct WorktreeSpawnBody {
    #[serde(flatten)]
    pub(super) launch: crate::commands::spawn::LaunchSpec,
    /// Stable identity of this logical spawn. A retry with the same id returns
    /// the first result instead of launching another session.
    #[serde(default)]
    pub(super) request_id: Option<String>,
    /// Inline command. Canonical agents own their runner command.
    #[serde(default)]
    pub(super) command: Vec<String>,
    #[serde(default)]
    pub(super) inline_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default)]
    pub(super) inline_capture_provider_raw: Option<bool>,
    #[serde(
        default,
        alias = "summarizer_disabled",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(super) sidecars_off: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) finish_notice_muted: bool,
    /// Session this spawn nests under. Without it every worktree-backed child
    /// landed top-level instead of under its parent.
    #[serde(default)]
    pub(super) parent_id: Option<String>,
}

impl WorktreeSpawnBody {
    pub(super) fn fingerprint(&self, id: &str) -> anyhow::Result<String> {
        let fields = [
            "execution_target",
            "tier_authority",
            "compact_at",
            "selection",
            "request_id",
            "permissions",
            "command",
            "inline_mode",
            "inline_capture_provider_raw",
            "agent",
            "runner",
            "group",
            "options",
            "effort_level",
            "account",
            "account_strategy",
            "account_pool",
            "artifact_overrides",
            "sidecars_off",
            "finish_notice_muted",
            "prompt_override",
            "slug",
            "parent_id",
        ];
        let defaults = [
            ("tier_authority", serde_json::Value::Null),
            ("permissions", serde_json::Value::Null),
            ("agent", serde_json::Value::Null),
            ("runner", serde_json::Value::Null),
            ("group", serde_json::Value::Null),
            ("options", serde_json::json!({})),
            ("effort_level", serde_json::Value::Null),
            ("account", serde_json::Value::Null),
            ("account_strategy", serde_json::Value::Null),
            ("account_pool", serde_json::json!([])),
            ("prompt_override", serde_json::Value::Null),
            ("slug", serde_json::Value::Null),
        ];
        let body = self
            .launch
            .receipt_body(serde_json::to_value(self)?, &fields, &defaults)?;
        Ok(federation::sha256_hex(&serde_json::to_vec(&(id, body))?))
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct WorktreeSpawnResp {
    pub(super) session_id: String,
}

/// The wire body of `POST /api/spawn` — and, by construction (see
/// `cloud_spawn_body`), the *only* shape a cloud-routed spawn command ever
/// carries. The sidecar's `assertSpawnPayload`/`localKeys` allow-list in
/// `gui/server/src/cloud/machine-control.ts` must list exactly this
/// struct's field names; a field added here without a matching key there
/// makes every cloud spawn using it fail with "forbidden fields".
#[derive(Default, Deserialize, Serialize, utoipa::ToSchema)]
pub(super) struct LocalSpawnBody {
    #[serde(flatten)]
    pub(super) launch: crate::commands::spawn::LaunchSpec,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) early_receipt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot_fence: Option<crate::task_slots::SeriesFence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cloud_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cloud_privilege: Option<crate::cloud_spawn_privilege::CloudSpawnPrivilege>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) explicit_machine: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) carried_files: Vec<crate::commands::spawn_files::CarriedFile>,
    /// working directory for the new local agent.
    pub(super) cwd: String,
    /// caller context used by the target's configured checkout mapper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<crate::projects::ProjectIdentity>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) cwd_implicit: bool,
    /// an explicit exec directory stays literal instead of selecting a primary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) exec_explicit_cwd: bool,
    /// Harness invocation, e.g. `["claude"]` or `["codex"]`.
    #[serde(default)]
    pub(super) command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) inline_mode: Option<crate::config_engine::RunnerMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) inline_capture_provider_raw: Option<bool>,
    #[serde(
        default,
        alias = "summarizer_disabled",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(super) sidecars_off: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) finish_notice_muted: bool,
    /// Extra env from the caller. Merged over runner environment after the
    /// daemon resolves account and runner values.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) env: std::collections::BTreeMap<String, String>,
    /// The caller's session id, recorded as the spawned worker's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) spawner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) adopt_session_id: Option<String>,
    /// Piped caller stdin for an explicit exec command, base64-encoded and
    /// capped at 1 MiB. Validated and staged on the launching machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stdin_b64: Option<String>,
    /// The pty captures output bytes verbatim (no ONLCR translation) for a
    /// waited inline command. Absent from older callers, which keep cooked
    /// captures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pty_raw_output: bool,
    /// caller record for a task the target has not received through lane sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_record: Option<String>,
    /// Caller-minted token naming this attempt. The daemon records the
    /// attempt under it before preparation (`crate::launch_attempt`) and
    /// stamps it on the session record, so a caller whose reply was lost
    /// reconciles instead of relaunching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) launch_token: Option<String>,
}

impl std::ops::Deref for LocalSpawnBody {
    type Target = crate::commands::spawn::LaunchSpec;

    fn deref(&self) -> &Self::Target {
        &self.launch
    }
}

impl std::ops::DerefMut for LocalSpawnBody {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.launch
    }
}

impl LocalSpawnBody {
    pub(super) fn privilege_digest(&self) -> Result<String, ApiError> {
        let mut value = serde_json::to_value(self)
            .map_err(|error| ApiError::internal(format!("encode privilege body: {error}")))?;
        value
            .as_object_mut()
            .expect("spawn body object")
            .remove("cloud_privilege");
        value
            .as_object_mut()
            .expect("spawn body object")
            .remove("cloud_origin");
        // object removal may swap a key into the first slot. canonical order
        // makes adding the proof and crossing JavaScript preserve the digest.
        value.sort_all_objects();
        Ok(federation::sha256_hex(
            serde_json::to_string(&value)
                .map_err(|error| ApiError::internal(format!("encode privilege body: {error}")))?
                .as_bytes(),
        ))
    }

    pub(super) fn inline_exec(&self) -> bool {
        self.who.is_empty()
            && self.agent.is_none()
            && self.runner.is_none()
            && self.group.is_none()
            && !self.command.is_empty()
    }

    pub(super) fn cloud_privilege_origin(
        &self,
        machine: &crate::machine::Machine,
        actor: &crate::authorization::Actor,
        headers: &HeaderMap,
    ) -> Result<Option<crate::policy::PrivilegeOrigin>, ApiError> {
        let Some(proof) = &self.cloud_privilege else {
            return Ok(None);
        };
        require_cloud_sidecar(headers)?;
        let source = actor_header(headers, "x-team-machine-cloud-device")?
            .ok_or_else(|| ApiError::unauthorized("missing cloud privilege principal"))?;
        if actor.kind != crate::authorization::ActorKind::Service
            || actor.id != source
            || !self.inline_exec()
            || self.launch_token.as_deref().is_none_or(str::is_empty)
        {
            return Err(ApiError::unauthorized("invalid cloud privilege carrier"));
        }
        proof
            .verify(
                machine,
                source,
                &self.privilege_digest()?,
                crate::session::now_ms(),
            )
            .map(Some)
            .map_err(|_| ApiError::unauthorized("invalid cloud privilege provenance"))
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct LocalSpawnResp {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) launch_token: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) preparing: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) execution: Option<serde_json::Value>,
}

impl LocalSpawnResp {
    pub(super) fn accepted(launch_token: String) -> Self {
        Self {
            session_id: None,
            launch_token: Some(launch_token),
            preparing: true,
            pending: true,
            execution: None,
        }
    }
}

/// Build the exact `/api/spawn` request body a cloud-routed spawn command
/// sends the target daemon (see the call site in `route_remote_spawn_any`).
/// Fields `SpawnSpec` carries that `LocalSpawnBody` has no room for —
/// `source_blocked_models`
/// and `source_tier_rules` (the target's own `runner.blocked_models` and
/// tier policy govern `/api/spawn` regardless of caller, same as a direct
/// local/GUI spawn), `lifecycle_managed`, and raw
/// `privilege_origin` are dropped. Caller cwd context is retained so the
/// target resolves its own configured checkout, just as on the direct route.
/// An inline exec from a verified local agent receives a separate proof,
/// bound to this body and the pinned target machine, at the routing boundary.
/// The verified requester travels in a signed `cloud_origin` at that boundary.
pub(super) fn cloud_spawn_body(spec: &federation::SpawnSpec) -> Result<LocalSpawnBody, String> {
    let cwd = spec
        .cwd
        .clone()
        .ok_or_else(|| "cloud spawn requires a resolved cwd".to_string())?;
    let slot_fence = spec
        .env
        .get(crate::task_slots::SERIES_FENCE_ENV)
        .map(|fence| serde_json::from_str::<crate::task_slots::SeriesFence>(fence))
        .transpose()
        .map_err(|error| format!("decode task slot fence: {error}"))?;
    Ok(LocalSpawnBody {
        launch: spec.launch.clone(),
        early_receipt: spec.early_receipt,
        explicit_machine: slot_fence
            .as_ref()
            .is_none_or(|fence| fence.explicitly_placed()),
        slot_fence,
        cloud_origin: None,
        cloud_privilege: None,
        carried_files: spec.carried_files.clone(),
        cwd,
        source_home: spec.source_home.clone(),
        project: spec.project.clone(),
        cwd_implicit: spec.cwd_implicit,
        exec_explicit_cwd: spec.exec_explicit_cwd,
        command: spec.command.clone(),
        inline_mode: spec.inline_mode,
        inline_capture_provider_raw: spec.inline_capture_provider_raw,
        sidecars_off: spec.sidecars_off,
        finish_notice_muted: spec.finish_notice_muted,
        env: spec
            .env
            .iter()
            .filter(|(key, _)| key.as_str() != crate::task_slots::SERIES_FENCE_ENV)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        parent_id: spec.parent_id.clone(),
        spawner_id: spec.spawner_id.clone(),
        adopt_session_id: spec.adopt_session_id.clone(),
        stdin_b64: spec.stdin_b64.clone(),
        pty_raw_output: spec.pty_raw_output,
        task_record: spec.task_record.clone(),
        launch_token: spec.launch_token.clone(),
    })
}

#[cfg(test)]
mod cloud_spawn_body_tests {
    use super::{cloud_spawn_body, federation};

    fn actor() -> crate::authorization::Actor {
        crate::authorization::Actor {
            reply_source_session: None,
            claim_version: 1,
            permission_profile: None,
            large_model: false,
            kind: crate::authorization::ActorKind::AgentSession,
            id: "session-source".to_string(),
            grants: Vec::new(),
            issued_at_ms: 0,
            expires_at_ms: u64::MAX,
            machine_id: None,
            project_id: None,
            parent_id: None,
            team_run_id: None,
        }
    }

    fn full_spec() -> federation::SpawnSpec {
        federation::SpawnSpec {
            launch: crate::commands::spawn::LaunchSpec {
                who: vec![
                    "codex-sol-xhigh".parse().unwrap(),
                    "group:md".parse().unwrap(),
                ],
                compact_at: Some(600_000),
                permissions: Some("plan".to_string()),
                slug: Some("worker".to_string()),
                agent: Some("global:reviewer".to_string()),
                runner: Some("claude".to_string()),
                group: Some("md".to_string()),
                options: std::collections::BTreeMap::from([(
                    "effort".to_string(),
                    crate::config_engine::OptionValue::String("high".to_string()),
                )]),
                effort_level: Some("standard".to_string()),
                account: Some("work".to_string()),
                account_strategy: Some(crate::accounts::AccountRoutingStrategy::RoundRobin),
                account_pool: vec!["work".to_string()],
                artifact_overrides: crate::config::ArtifactConfigOverrides::default(),
                prompt_override: Some("start here".to_string()),
                task: Some("t-1".to_string()),
                worktree: Some("feature".to_string()),
                execution_target: Some("portable".to_string()),
                no_hydrate: true,
                in_place: true,
                ..Default::default()
            },
            early_receipt: true,
            carried_files: vec![crate::commands::spawn_files::CarriedFile {
                relative_path: "brief.md".into(),
                content_base64: "YnJpZWY=".into(),
            }],
            carried_paths: Vec::new(),
            actor: actor(),
            cwd: Some("/Users/alex/team-machine".to_string()),
            parent_id: Some("parent-1".to_string()),
            spawner_id: Some("spawner-1".to_string()),
            privilege_origin: None,
            adopt_session_id: Some("adopt-1".to_string()),
            command: vec!["claude".to_string()],
            inline_mode: Some(crate::config_engine::RunnerMode::Control),
            inline_capture_provider_raw: Some(true),
            sidecars_off: true,
            finish_notice_muted: true,
            lifecycle_managed: true,
            env: std::collections::BTreeMap::from([("FOO".to_string(), "bar".to_string())]),
            source_blocked_models: vec![crate::policy::BlockedModelRule {
                name: "no-fable".to_string(),
                model_regex: "(?i)^fable$".to_string(),
                use_instead: "sonnet".to_string(),
                reason: None,
                except_human: false,
            }],
            source_tier_rules: vec![crate::policy::TierRule {
                name: "no-sol-xhigh".to_string(),
                model_regex: "(?i)sol".to_string(),
                effort_regex: Some("^xhigh$".to_string()),
                use_instead: "--group lg".to_string(),
                reason: None,
                except_human: true,
                allow_named_agent: true,
                allow_documented_authority: true,
                agent_caller_except_regex: None,
                unless_large_caller: false,
                authority_sizes_above_caller: Some(1),
            }],
            source_tier_sizes: vec![crate::policy::ModelSize {
                name: "lg".to_string(),
                model_regex: "(?i)sol".to_string(),
                effort_regex: None,
            }],
            source_tier_caller_size: Some(0),
            source_home: Some("/Users/alex".to_string()),
            project: None,
            cwd_implicit: false,
            exec_explicit_cwd: false,
            stdin_b64: Some("aGk=".to_string()),
            pty_raw_output: true,
            launch_token: None,
            task_record: Some("{}".to_string()),
        }
    }

    /// The keys the sidecar's `localKeys` allow-list in
    /// `gui/server/src/cloud/machine-control.ts` must accept for a `spawn`
    /// command. If this list and that one drift, every field only one of
    /// them knows about breaks cloud spawn for every caller that sets it.
    const EXPECTED_KEYS: &[&str] = &[
        "who",
        "early_receipt",
        "explicit_machine",
        "carried_files",
        "compact_at",
        "cwd",
        "source_home",
        "command",
        "permissions",
        "inline_mode",
        "inline_capture_provider_raw",
        "agent",
        "runner",
        "group",
        "options",
        "effort_level",
        "account",
        "account_strategy",
        "account_pool",
        "artifact_overrides",
        "sidecars_off",
        "finish_notice_muted",
        "env",
        "parent_id",
        "spawner_id",
        "adopt_session_id",
        "prompt_override",
        "stdin_b64",
        "pty_raw_output",
        "slug",
        "task",
        "task_record",
        "worktree",
        "execution_target",
        "no_hydrate",
        "in_place",
    ];

    #[test]
    fn cloud_spawn_body_never_carries_actor_or_source_only_fields() {
        let body = cloud_spawn_body(&full_spec()).expect("resolved cwd");
        let value = serde_json::to_value(&body).expect("serialize");
        let object = value.as_object().expect("spawn body is a JSON object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected: Vec<&str> = EXPECTED_KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert!(!object.contains_key("actor"));
        assert!(!object.contains_key("source_blocked_models"));
        assert!(!object.contains_key("source_tier_rules"));
        assert!(!object.contains_key("project"));
        assert_eq!(object["task_record"], "{}");
        assert!(!object.contains_key("lifecycle_managed"));
        assert_eq!(object["adopt_session_id"], "adopt-1");
        assert_eq!(object["command"], serde_json::json!(["claude"]));
        assert_eq!(object["no_hydrate"], true);
        assert_eq!(object["execution_target"], "portable");
        assert_eq!(object["parent_id"], "parent-1");
        assert_eq!(object["account"], "work");
        assert_eq!(
            object["who"],
            serde_json::json!(["codex-sol-xhigh", "group:md"])
        );
        assert_eq!(object["finish_notice_muted"], true);
    }

    #[test]
    fn cloud_spawn_files_round_trip_and_materialize_in_an_isolated_target_home() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, _state) = crate::test_env::EnvGuard::temp_state_home();
        let mut spec = full_spec();
        spec.task_record =
            Some("---\nid: t-1\ntitle: Carried task\n---\nTask context\n".to_string());
        let encoded = serde_json::to_vec(&spec).unwrap();
        let received: federation::SpawnSpec = serde_json::from_slice(&encoded).unwrap();
        let body = cloud_spawn_body(&received).unwrap();
        let encoded = serde_json::to_vec(&body).unwrap();
        let received: super::LocalSpawnBody = serde_json::from_slice(&encoded).unwrap();
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        crate::commands::spawn_files::materialize(&received.carried_files, home.path(), &repo)
            .unwrap();
        assert_eq!(
            std::fs::read(home.path().join("brief.md")).unwrap(),
            b"brief"
        );
        let mut request = super::spawn_request_from_spec(&spec);
        request.cwd = Some(repo.clone());
        // the independent local executor must receive the record too.
        let local = super::launch_executor::Request::Local {
            request: Box::new(request),
            source_home: received.source_home,
            project: received.project,
            cwd_implicit: received.cwd_implicit,
            carried_files: received.carried_files,
            task_record: received.task_record,
            actor: actor(),
            machine_id: "target".to_string(),
        };
        let encoded = serde_json::to_vec(&local).unwrap();
        let super::launch_executor::Request::Local {
            mut request,
            task_record,
            ..
        } = serde_json::from_slice(&encoded).unwrap()
        else {
            panic!("expected local executor request");
        };
        super::materialize_spawn_task(&request, task_record.as_deref()).unwrap();
        let (dir, id) = crate::tasks::locate_for_read(&repo, "t-1").unwrap();
        let task = crate::tasks::load_record_for_read(&dir, &id).unwrap();
        assert_eq!(task.title, "Carried task");
        assert_eq!(task.body, "Task context");
        // the target's current record wins over a later caller copy.
        let newer = task_record
            .as_ref()
            .unwrap()
            .replace("Carried task", "Caller update");
        super::materialize_spawn_task(&request, Some(&newer)).unwrap();
        assert_eq!(
            crate::tasks::load_record_for_read(&dir, &id).unwrap().title,
            "Carried task"
        );
        request.task = Some("t-other".to_string());
        assert!(super::materialize_spawn_task(&request, task_record.as_deref()).is_err());
        assert!(
            !crate::paths::task_record_path(&dir, "t-other")
                .unwrap()
                .exists()
        );
    }

    #[test]
    fn cloud_exec_maps_an_external_source_checkout_onto_the_target_primary() {
        if crate::test_env::run_in_isolated_process() {
            return;
        }
        let (_guard, global) = crate::test_env::EnvGuard::temp_state_home();
        let source_volume = tempfile::tempdir().unwrap();
        let source = source_volume.path().join("repo");
        let target = global.join("primary");
        std::fs::create_dir(&source).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
        };
        git(&source, &["init", "-q"]);
        git(&source, &["commit", "-q", "--allow-empty", "-m", "root"]);
        git(
            &global,
            &[
                "clone",
                "-q",
                source.to_str().unwrap(),
                target.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(source.join("nested")).unwrap();
        std::fs::create_dir(target.join("nested")).unwrap();
        let mut engine = crate::config_engine::EngineFile::default();
        engine.projects.roots.push(target.clone());
        std::fs::write(
            global.join("config/engine.yaml"),
            serde_yaml::to_string(&engine).unwrap(),
        )
        .unwrap();
        let mut spec = full_spec();
        spec.cwd = Some(source.join("nested").to_string_lossy().into_owned());
        spec.source_home = Some(global.to_string_lossy().into_owned());
        spec.project = crate::projects::ProjectIdentity::derive(&source.join("nested"));
        assert!(spec.project.is_some());
        spec.cwd_implicit = true;
        // the peer cannot see the caller's external volume.
        std::fs::remove_dir_all(&source).unwrap();
        let round_trip = |spec: &federation::SpawnSpec| {
            let encoded = serde_json::to_vec(&cloud_spawn_body(spec).unwrap()).unwrap();
            let received: super::LocalSpawnBody = serde_json::from_slice(&encoded).unwrap();
            super::resolve_spawn_cwd_on_target(
                Some(received.cwd),
                received.source_home.as_deref(),
                received.project.as_ref(),
                received.cwd_implicit,
                received.exec_explicit_cwd,
            )
        };
        assert_eq!(
            round_trip(&spec).unwrap(),
            std::fs::canonicalize(target.join("nested")).unwrap()
        );
        // an unavailable project must not silently become a home launch.
        let identity = spec.project.clone();
        spec.project.as_mut().unwrap().root_commit = "0".repeat(40);
        assert!(round_trip(&spec).is_err());
        spec.project = identity;
        // explicit exec directories remain literal even with a project claim.
        spec.exec_explicit_cwd = true;
        assert!(round_trip(&spec).is_err());
        spec.cwd = Some(target.to_string_lossy().into_owned());
        assert_eq!(round_trip(&spec).unwrap(), target);
    }
}

/// `POST /api/spawn` — spawn a local agent from the daemon's clean launch
/// environment. The CLI uses this when a daemon is available so spawned workers
/// do not inherit the caller's shell wrappers or personal sandbox process.
/// Resolve a daemon-side spawn request, logging every refusal with its
/// reason. A rejected launch otherwise surfaces only as a 400 body to the
/// caller, leaving `tm daemon logs` silent about why a run never started.
pub(super) fn resolve_spawn_for_daemon(
    request: &crate::commands::spawn::SpawnRequest,
    actor: &crate::authorization::Actor,
    target_machine_id: Option<&str>,
) -> Result<crate::commands::spawn::SpawnRequest> {
    crate::commands::spawn::resolved_spawn_request_for_actor(
        request,
        true,
        actor,
        target_machine_id,
    )
    .map_err(|error| {
        tracing::warn!(
            agent = request.agent.as_deref().unwrap_or("-"),
            runner = request.runner.as_deref().unwrap_or("-"),
            group = request.group.as_deref().unwrap_or("-"),
            account = request.account.as_deref().unwrap_or("-"),
            cwd = ?request.cwd,
            error = format!("{error:#}"),
            "launch refused"
        );
        error
    })
}

/// Settle a begun launch attempt as refused, naming the refusal reason on
/// the receipt. A tokened request that passes authentication, capacity, and
/// shape checks always holds a receipt from the handler's begin onward, so
/// every later refusal settles it explicitly instead of dropping it with a
/// generic message.
fn settle_refused_launch(
    attempt: &mut Option<crate::launch_attempt::PendingAttempt>,
    reason: String,
) {
    if let Some(pending) = attempt.take() {
        pending.finish(&Err(anyhow::Error::msg(reason)));
    }
}

#[utoipa::path(post, path = "/api/spawn", tag = "sessions",
    request_body = LocalSpawnBody,
    responses((status = 200, body = LocalSpawnResp), (status = 400, description = "invalid spawn request")))]
pub(super) async fn local_spawn_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<LocalSpawnBody>,
) -> Result<axum::Json<LocalSpawnResp>, ApiError> {
    if body.slot_fence.is_some() && body.cloud_origin.is_none() {
        return Err(ApiError::forbidden(
            "task slot launches require daemon authority",
        ));
    }
    local_spawn(&state, actor, headers, body).await
}

pub(super) async fn local_spawn(
    state: &AppState,
    actor: crate::authorization::Actor,
    headers: HeaderMap,
    body: LocalSpawnBody,
) -> Result<axum::Json<LocalSpawnResp>, ApiError> {
    let gate = hold_launch_gate(state).map_err(|error| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: format!("{error:#}"),
    })?;
    let cloud_privilege_origin = body.cloud_privilege_origin(&state.machine, &actor, &headers)?;
    let actor = if let Some(origin) = &body.cloud_origin {
        require_cloud_sidecar(&headers)?;
        let source = actor_header(&headers, "x-team-machine-cloud-device")?
            .ok_or_else(|| ApiError::unauthorized("missing cloud origin principal"))?;
        if actor.kind != crate::authorization::ActorKind::Service || actor.id != source {
            return Err(ApiError::unauthorized("invalid cloud origin carrier"));
        }
        crate::cloud_launch_authority::CloudLaunchAuthority::decode(origin)
            .and_then(|origin| {
                origin.verify_body(
                    &state.machine,
                    source,
                    body.launch_token.as_deref().unwrap_or_default(),
                    crate::cloud_launch_authority::LaunchOperation::Spawn,
                    &body
                        .privilege_digest()
                        .map_err(|error| anyhow::anyhow!(error.message))?,
                    session::now_ms(),
                )
            })
            .map_err(|_| ApiError::unauthorized("invalid cloud spawn origin"))?
    } else {
        actor
    };
    // track the accepted operation before its first await, tokened or not.
    // the guard moves to the launch thread below, so a dropped connection
    // cannot erase surviving work; every early return drops it instead.
    // only fingerprints and a token digest are recorded, never payload.
    let spawn_guard = state
        .spawn_inventory
        .clone()
        .track(
            crate::session::now_ms(),
            body.launch_token.is_some(),
            body.launch_token
                .as_deref()
                .map(crate::spawn_inventory::launch_token_digest),
            crate::spawn_inventory::command_fingerprint(
                &body.command,
                body.runner.as_deref(),
                body.agent.as_deref(),
                body.group.as_deref(),
            ),
        )
        .map_err(|full| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: full.to_string(),
        })?;
    if let Some(slug) = body.slug.as_deref() {
        let normalized = crate::title::slugify_explicit(slug).ok_or_else(|| {
            ApiError::bad_request(format!(
                "`slug` `{slug}` has no usable slug characters (need letters or digits)"
            ))
        })?;
        crate::names::validate_explicit_slug(&normalized)
            .map_err(|error| ApiError::bad_request(format!("invalid slug `{slug}`: {error:#}")))?;
    }
    let adopt_session_id = match body.adopt_session_id {
        Some(id) if !id.trim().is_empty() => {
            let id = id.trim().to_string();
            paths::validate_session_id(&id)
                .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
            Some(id)
        }
        _ => None,
    };
    // Record the attempt before anything that reads the record store, the
    // fleet, or the configuration: parent resolution, the person-stop scan,
    // privilege load, config resolution, and the launch itself can each
    // stall past every client budget under load, and a tokened request must
    // leave its receipt within milliseconds of arriving so the caller
    // reconciles from it instead of finding nothing (t-mvbtvcg0-bdf0).
    // Authentication, capacity, and pure shape checks stay ahead of it, so
    // their retries reuse the token; every refusal below settles the receipt
    // it names.
    if let Some(token) = body.launch_token.as_deref() {
        crate::launch_attempt::bind_payload(
            token,
            &(
                &body.cwd,
                &body.command,
                &body.env,
                &body.launch.permissions,
            ),
            body.stdin_b64.as_deref(),
        )
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    }
    let mut attempt = match body.launch_token.as_deref() {
        Some(token) => {
            match crate::launch_attempt::begin_for_session(token, adopt_session_id.as_deref()) {
                Ok(attempt) => Some(attempt),
                Err(error) => {
                    // the http and federation paths answer the same launch receipt.
                    // a completed start is the existing session, never a second launch.
                    if let Some(ack) = duplicate_spawn_receipt(token).await {
                        let pending = ack
                            .payload
                            .as_ref()
                            .and_then(|p| p.get("pending"))
                            .and_then(Json::as_bool)
                            .unwrap_or(false);
                        let Some(session_id) = ack.session_id else {
                            if body.early_receipt && pending {
                                return Ok(axum::Json(LocalSpawnResp::accepted(token.to_string())));
                            }
                            return Err(session_start_api_error(anyhow::Error::new(
                                crate::commands::spawn::SessionPreparationPending {
                                    token: token.to_string(),
                                },
                            )));
                        };
                        project_spawned_session_immediately(state, &session_id).await;
                        return Ok(axum::Json(LocalSpawnResp {
                            session_id: Some(session_id),
                            launch_token: None,
                            preparing: false,
                            pending,
                            execution: ack
                                .payload
                                .and_then(|payload| payload.get("execution").cloned()),
                        }));
                    }
                    return Err(ApiError {
                        status: StatusCode::CONFLICT,
                        message: used_launch_token_message(token, &error),
                    });
                }
            }
        }
        None => None,
    };
    if let Some(pending) = &attempt {
        pending
            .attribute(&actor, "local_spawn", adopt_session_id.as_deref())
            .map_err(|error| ApiError::internal(format!("attribute launch: {error:#}")))?;
    }
    let parent_id = match body.parent_id {
        Some(parent_id) if !parent_id.trim().is_empty() => {
            let id = match resolve_spawn_parent(state, &parent_id).await {
                Ok(id) => id,
                Err(error) => {
                    settle_refused_launch(&mut attempt, error.message.clone());
                    return Err(error);
                }
            };
            match paths::validate_session_id(&id) {
                Ok(()) => Some(id),
                Err(error) => {
                    let error = ApiError::bad_request(format!("{error:#}"));
                    settle_refused_launch(&mut attempt, error.message.clone());
                    return Err(error);
                }
            }
        }
        _ => None,
    };
    // Name the spawner for the first prompt's assignment frame. Only an agent
    // session identifies who launched this; anything else is the operator.
    let spawner_id = body.spawner_id.or_else(|| {
        matches!(actor.kind, crate::authorization::ActorKind::AgentSession)
            .then(|| actor.id.clone())
    });
    // a person's stop holds against a fresh launch under the same name from
    // any parent and against a same-id resume alike.
    if let Some(slug) = body
        .launch
        .slug
        .as_deref()
        .and_then(crate::title::slugify_explicit)
        && let Some(stopped) =
            crate::session::person_stop_holding(&crate::events::ActionActor::from(&actor), &slug)
    {
        let error = ApiError {
            status: StatusCode::CONFLICT,
            message: format!(
                "`{slug}` was stopped by a person ({}); an agent may not relaunch it. ask them with `tm share --question`; they relaunch it themselves",
                stopped.id
            ),
        };
        settle_refused_launch(&mut attempt, error.message.clone());
        return Err(error);
    }
    // Attest the privilege facts an inline shell borrows for the root gate,
    // from the verified session actor's own record. Agent launches carry
    // their own model; anything else keeps today's deny-unknown behavior.
    let privilege_origin = match actor.kind {
        crate::authorization::ActorKind::AgentSession
            if body.launch.who.is_empty()
                && body.launch.agent.is_none()
                && body.launch.runner.is_none()
                && body.launch.group.is_none()
                && !body.command.is_empty() =>
        {
            crate::session::load_record(&actor.id)
                .ok()
                .and_then(|record| crate::session::privilege_origin_from_record(&record))
        }
        _ => cloud_privilege_origin,
    };
    let mut env = body.env;
    env.remove(crate::agent_holder::SUCCEEDS_ENV);
    env.remove(crate::task_slots::SERIES_FENCE_ENV);
    if let Some(fence) = body.slot_fence {
        fence
            .validate_source(&actor, parent_id.as_deref())
            .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
        env.insert(
            crate::task_slots::SERIES_FENCE_ENV.into(),
            serde_json::to_string(&fence).map_err(|error| ApiError::internal(error.to_string()))?,
        );
    }
    let request = crate::commands::spawn::SpawnRequest {
        launch: body.launch,
        finish_notice_muted: body.finish_notice_muted,
        spawner_id,
        cwd: Some(std::path::PathBuf::from(body.cwd)),
        target_cwd: None,
        cwd_implicit: false,
        exec_explicit_cwd: body.exec_explicit_cwd,
        machine: body.explicit_machine.then(|| state.machine_id.to_string()),
        here: false,
        parent_id,
        adopt_session_id,
        kept_brief: None,
        command: body.command,
        inline_mode: body.inline_mode,
        inline_capture_provider_raw: body.inline_capture_provider_raw,
        sidecars_off: body.sidecars_off,
        throttle_interval_ms: None,
        lifecycle_managed: false,
        dry_run: false,
        json: false,
        quiet: true,
        env,
        stdin_b64: body.stdin_b64,
        pty_raw_output: body.pty_raw_output,
        idle: false,
        tier_via_named_agent: false,
        wait: false,
        wait_timeout: None,
        launch_account: None,
        privilege_origin,
        launch_token: body.launch_token,
    };
    let execution_id = request.launch_token.clone();
    spawn_guard.set_phase(crate::spawn_inventory::SpawnPhase::Preparing);
    let early_receipt = body.early_receipt;
    let result = launch_executor::execute::<String>(
        launch_executor::Request::Local {
            request: Box::new(request),
            source_home: body.source_home,
            project: body.project,
            cwd_implicit: body.cwd_implicit,
            carried_files: body.carried_files,
            task_record: body.task_record,
            actor,
            machine_id: state.machine_id.to_string(),
        },
        attempt,
        gate,
        Some(spawn_guard),
        if early_receipt {
            launch_executor::LaunchWait::Accepted
        } else {
            launch_executor::LaunchWait::Deadline
        },
    )
    .await;
    let session_id = match result {
        Err(error) if early_receipt => {
            match error.downcast::<crate::commands::spawn::SessionPreparationPending>() {
                Ok(pending) => return Ok(axum::Json(LocalSpawnResp::accepted(pending.token))),
                Err(error) => return Err(session_start_api_error(error)),
            }
        }
        result => result.map_err(session_start_api_error)?,
    };

    project_spawned_session_immediately(state, &session_id).await;

    let execution = execution_id
        .as_deref()
        .map(crate::execution_receipt::read)
        .transpose()
        .map_err(|error| ApiError::internal(format!("{error:#}")))?
        .flatten()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(axum::Json(LocalSpawnResp {
        session_id: Some(session_id),
        launch_token: None,
        preparing: false,
        pending: false,
        execution,
    }))
}

#[derive(Default)]
pub(super) struct LaunchGate {
    pub(super) closed: AtomicBool,
    in_flight: Arc<RwLock<()>>,
}

impl LaunchGate {
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub(super) fn try_drain(&self) -> Result<bool> {
        let Ok(_guard) = self.in_flight.try_write() else {
            return Ok(false);
        };
        crate::daemon_restart::close_admission(true)
    }
}

pub(super) fn hold_launch_gate(state: &AppState) -> Result<tokio::sync::OwnedRwLockReadGuard<()>> {
    let launch_gate = &state.launch_gate;
    if !launch_gate.closed.load(Ordering::Acquire)
        && let Ok(guard) = launch_gate.in_flight.clone().try_read_owned()
        && !launch_gate.closed.load(Ordering::Acquire)
        && !crate::daemon_restart::launches_closed()
    {
        return Ok(guard);
    }
    bail!(
        "daemon is shutting down; retry the launch on the next daemon (started_at={})",
        state.boot_started_at_ms
    )
}

/// `GET /api/spawn/inventory` — accepted local spawns still preparing or
/// launching, tokened or not, before any session record exists.
///
/// The envelope names its own coverage and daemon identity/start, so an
/// empty `spawns` list reads as "no tracked active spawns", never as proof
/// nothing is launching: memory-only since `tracking_since_ms`, no
/// retroactive coverage of older binaries or pre-start launches, and an
/// explicit 503 instead of a silent truncation past the bound. a listed spawn
/// is still active; await its completion instead of relaunching. an absent
/// spawn may never have reached the daemon or may already have settled.
/// tokened launches may have a receipt (`show launch-token`); untokened
/// launches and early refusals need not leave one.
#[utoipa::path(get, path = "/api/spawn/inventory", tag = "sessions",
    responses((status = 200, body = crate::spawn_inventory::SpawnInventoryResponse)))]
pub(super) async fn spawn_inventory_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
) -> Result<axum::Json<crate::spawn_inventory::SpawnInventoryResponse>, ApiError> {
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::machine(state.machine_id.as_ref()),
    )?;
    let spawns = state.spawn_inventory.snapshot().map_err(|full| ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: full.to_string(),
    })?;
    Ok(axum::Json(crate::spawn_inventory::SpawnInventoryResponse {
        coverage: crate::spawn_inventory::COVERAGE.to_string(),
        machine_id: state.machine_id.to_string(),
        daemon_started_at_ms: state.boot_started_at_ms,
        tracking_since_ms: state.boot_started_at_ms,
        spawns,
    }))
}

// keep the original signed keys for peers on the previous daemon version.
fn cloud_respawn_body(body: &crate::commands::respawn::RespawnDaemonRequest) -> serde_json::Value {
    let mut value = serde_json::json!({
        "tier_authority": body.tier_authority,
        "request_id": body.request_id,
        "resume": body.resume,
        "prompt_override": body.prompt_override,
        "handoff": body.handoff,
        "agent": body.agent,
        "runner": body.runner,
        "options": body.options,
        "account": body.account,
        "keep_original": body.keep_original,
        "idle": body.idle,
        "reroute": body.reroute,
    });
    let mut choices = serde_json::to_value(&body.launch).expect("serialize launch spec");
    let choices = choices.as_object_mut().expect("launch spec object");
    if body.artifact_overrides == Default::default() {
        choices.remove("artifact_overrides");
    }
    value
        .as_object_mut()
        .expect("respawn body object")
        .append(choices);
    if !body.resume
        && let Some(cwd) = &body.cwd
    {
        value["cwd"] = serde_json::Value::String(cwd.clone());
    }
    if let Some(target) = &body.target_machine {
        value["target_machine"] = serde_json::Value::String(target.clone());
    }
    if let Some(authority) = &body.account_authority {
        value["account_authority"] = serde_json::Value::String(authority.clone());
    }
    if body.confirm_model_change {
        value["confirm_model_change"] = serde_json::Value::Bool(true);
    }
    if body.confirm_resume {
        value["confirm_resume"] = serde_json::Value::Bool(true);
    }
    if let Some(mode) = body.resume_mode {
        value["resume_mode"] = serde_json::to_value(mode).expect("resume mode");
    }
    value
}

pub(super) fn respawn_authority_digest(
    id: &str,
    body: &crate::commands::respawn::RespawnDaemonRequest,
) -> Result<String, ApiError> {
    let mut value = cloud_respawn_body(body);
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&(id, value))
        .map_err(|error| ApiError::internal(format!("encode respawn authority: {error}")))?;
    Ok(federation::sha256_hex(&bytes))
}

#[cfg(test)]
mod cloud_respawn_body_tests {
    use super::cloud_respawn_body;

    fn normal_request() -> crate::commands::respawn::RespawnDaemonRequest {
        crate::commands::respawn::RespawnDaemonRequest {
            launch: crate::commands::spawn::LaunchSpec {
                tier_authority: Some("plans/approved-repair.md".to_string()),
                runner: Some("codex-sol".to_string()),
                options: std::collections::BTreeMap::from([(
                    "effort".to_string(),
                    crate::config_engine::OptionValue::String("high".to_string()),
                )]),
                account: Some("work".to_string()),
                ..Default::default()
            },
            resume_mode: None,
            reboot_boot_ms: None,
            account_authority: None,
            confirm_model_change: true,
            confirm_resume: true,
            request_id: Some("lt-logical-respawn".to_string()),
            resume: false,
            handoff: Some("continue the assigned fix".to_string()),
            keep_original: true,
            idle: true,
            reroute: false,
            cwd: None,
            stop_first: false,
            target_machine: None,
        }
    }

    fn resume_request() -> crate::commands::respawn::RespawnDaemonRequest {
        crate::commands::respawn::RespawnDaemonRequest {
            launch: crate::commands::spawn::LaunchSpec::default(),
            request_id: Some("lt-logical-resume".to_string()),
            resume: true,
            ..normal_request()
        }
    }

    #[test]
    fn replacement_launch_choices_survive_cloud_projection() {
        let summary = crate::commands::respawn::RespawnDaemonRequest {
            launch: crate::commands::spawn::LaunchSpec::default(),
            resume_mode: Some(crate::commands::respawn::ResumeMode::Summary),
            ..resume_request()
        };
        let mut authorized = resume_request();
        authorized.account_authority = Some("owner approved this move".into());
        let mut full = normal_request();
        full.launch.group = Some("md".to_string());
        full.launch.execution_target = Some("builder".to_string());
        full.launch.worktree = Some("new-review".to_string());
        full.launch.slug = Some("review".to_string());
        full.launch.task = Some("t-review".to_string());
        full.launch.account_strategy = Some(crate::accounts::AccountRoutingStrategy::RoundRobin);
        full.launch.account_pool = vec!["work".to_string(), "spare".to_string()];
        full.cwd = Some("/target/project".to_string());
        for body in [
            full,
            normal_request(),
            resume_request(),
            summary,
            authorized,
        ] {
            let projected = cloud_respawn_body(&body);
            let serialized = serde_json::to_value(&body).expect("respawn request serializes");
            let received: crate::commands::respawn::RespawnDaemonRequest =
                serde_json::from_value(projected).expect("projected request decodes");
            assert_eq!(serde_json::to_value(received).unwrap(), serialized);
        }
    }
}

/// `POST /api/sessions/{id}/respawn` launches an exact replacement from the
/// recorded request in the daemon's login context. The original remains live
/// until the replacement reaches an input-ready prompt.
#[utoipa::path(post, path = "/api/sessions/{id}/respawn", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    request_body = crate::commands::respawn::RespawnDaemonRequest,
    responses(
        (status = 200, body = crate::commands::respawn::RespawnResult),
        (status = 400, description = "session cannot be respawned"),
        (status = 502, description = "session belongs to a peer")
    ))]
pub(super) async fn respawn_session_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::respawn::RespawnDaemonRequest>,
) -> Result<axum::Json<crate::commands::respawn::RespawnResult>, ApiError> {
    // a participant's fleet view can lack a peer's rows while its coordinator,
    // which relays below, resolves the same id; a canonical id already names
    // its owner, so only the coordinator resolves it.
    let id = if state.participant
        && crate::session_id::is_canonical(id.trim())
        && !local_session_exists(id.trim()).await
    {
        id.trim().to_string()
    } else {
        resolve_session_ref(&state, &id).await?
    };
    let actor = if let Some(origin) =
        actor_header(&headers, crate::cloud_launch_authority::RESPAWN_HEADER)?
    {
        require_cloud_sidecar(&headers)?;
        let source = actor_header(&headers, "x-team-machine-cloud-device")?
            .ok_or_else(|| ApiError::unauthorized("missing cloud origin principal"))?;
        if actor.kind != crate::authorization::ActorKind::Service || actor.id != source {
            return Err(ApiError::unauthorized("invalid cloud origin carrier"));
        }
        crate::cloud_launch_authority::CloudLaunchAuthority::decode(origin)
            .and_then(|origin| {
                origin.verify_body(
                    &state.machine,
                    source,
                    body.request_id.as_deref().unwrap_or_default(),
                    crate::cloud_launch_authority::LaunchOperation::Respawn,
                    &respawn_authority_digest(&id, &body)
                        .map_err(|error| anyhow::anyhow!(error.message))?,
                    session::now_ms(),
                )
            })
            .map_err(|_| ApiError::unauthorized("invalid cloud respawn origin"))?
    } else {
        actor
    };
    require_replacement_actor(&state, &id, &actor).await?;
    if !local_session_exists(&id).await {
        if body.resume && body.cwd.is_some() {
            return Err(ApiError::bad_request(format!(
                "session `{id}` runs on another machine; relocate it from that machine, where the target tree is"
            )));
        }
        // a participant holds no links to other participants; its coordinator
        // does, and vouches for this daemon's verified caller like a worktree
        // attachment relay.
        if state.participant && peer_for_session(&state, &id).await.is_err() {
            let relay = RespawnRelay { body, actor };
            let action = if relay.body.resume_mode.is_some() {
                "resume"
            } else {
                "respawn"
            };
            let path = format!("/api/sessions/{id}/{action}-relay");
            let timeout =
                Duration::from_millis(crate::fleet::CommandKind::Respawn.wait_timeout_ms())
                    + Duration::from_secs(10);
            return tokio::task::spawn_blocking(move || {
                crate::commands::federated::DaemonClient::load_coordinator()?
                    .post_json_with_timeout(&path, &relay, timeout)
            })
            .await
            .map_err(|error| ApiError::internal(format!("respawn relay join: {error}")))?
            .map(axum::Json)
            .map_err(|error| ApiError {
                // a coordinator refusal started nothing; keeping its 4xx lets the
                // origin drop its pending receipt. only a lost relay stays a 502.
                status: crate::commands::spawn::daemon_refused_launch(&error)
                    .then(|| crate::commands::federated::daemon_rejection_status(&error))
                    .flatten()
                    .and_then(|status| StatusCode::from_u16(status).ok())
                    .unwrap_or(StatusCode::BAD_GATEWAY),
                message: format!("respawn relay failed: {error:#}"),
            });
        }
        return respawn_remote(&state, id, body, actor)
            .await
            .map(axum::Json);
    }
    execute_local_respawn(&state, id, body, actor)
        .await
        .map(axum::Json)
}

/// a participant's verified caller asking its coordinator to respawn a
/// session owned by another machine.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RespawnRelay {
    pub(super) body: crate::commands::respawn::RespawnDaemonRequest,
    pub(super) actor: crate::authorization::Actor,
}

pub(super) async fn respawn_relay_handler(
    State(state): State<AppState>,
    Extension(carrier): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(relay): axum::Json<RespawnRelay>,
) -> Result<axum::Json<crate::commands::respawn::RespawnResult>, ApiError> {
    let source = carrier.machine_id.as_deref();
    if !state.coordinator
        || state.participant
        || carrier.kind != crate::authorization::ActorKind::Service
        || source != Some(carrier.id.as_str())
        || relay.actor.machine_id.as_deref() != source
    {
        return Err(ApiError::forbidden("invalid respawn relay"));
    }
    let id = resolve_session_ref(&state, &id).await?;
    require_replacement_actor(&state, &id, &relay.actor).await?;
    if local_session_exists(&id).await {
        return execute_local_respawn(&state, id, relay.body, relay.actor)
            .await
            .map(axum::Json);
    }
    respawn_remote(&state, id, relay.body, relay.actor)
        .await
        .map(axum::Json)
}

/// Respawn a session another machine owns, over its federation link or the cloud.
pub(super) async fn respawn_remote(
    state: &AppState,
    id: String,
    mut body: crate::commands::respawn::RespawnDaemonRequest,
    actor: crate::authorization::Actor,
) -> Result<crate::commands::respawn::RespawnResult, ApiError> {
    if body.reboot_boot_ms.is_some() {
        return Err(ApiError::bad_request(
            "restore reboot sessions on their owning machine",
        ));
    }
    // Older callers may omit the id. Assign it once before any dispatch so
    // every resend reaches the owner's existing idempotency receipt.
    body.request_id
        .get_or_insert_with(crate::session::mint_launch_token);
    // the federation link reaches the owner without the cloud; with cloud
    // off a queued command would never be acknowledged, so refuse instead.
    // A respawn resends under its same request id, which the owner dedups by
    // request id and fingerprint, so a link dropped mid-respawn (the owner's
    // deploy restart) retries within the same budget instead of failing the
    // transition with a 502.
    let budget = Duration::from_millis(crate::fleet::CommandKind::Respawn.wait_timeout_ms());
    let started = Instant::now();
    let mut attempted = false;
    let payload = loop {
        if let Ok(peer) = peer_for_session(state, &id).await {
            attempted = true;
            let sid = id.clone();
            let owner_actor = actor.clone();
            let request_body = Box::new(body.clone());
            let remaining = budget.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(ApiError {
                    status: StatusCode::BAD_GATEWAY,
                    message: "remote request timed out".to_string(),
                });
            }
            match peer_request(&peer, remaining, move |request_id| {
                FedServerMsg::AuthorizedLifecycle {
                    actor: owner_actor,
                    session_id: sid,
                    request_id,
                    action: federation::LifecycleAction::Respawn { body: request_body },
                }
            })
            .await
            {
                Ok(ack) => {
                    break ack.payload.ok_or_else(|| {
                        ApiError::internal("owner did not return a respawn result")
                    })?;
                }
                Err(error) if error.is_retryable() && started.elapsed() < budget => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                Err(error) => {
                    // only an owner that answered with its own status says what
                    // happened: a 4xx started nothing, so the origin drops its
                    // pending receipt, and a 5xx keeps the owner's status and
                    // body because the operation may have started. an ack with
                    // no status (an older owner) and a lost link stay a 502
                    // that keeps the receipt.
                    let status = match &error {
                        PeerRequestError::Answered { status, .. } => {
                            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
                        }
                        _ => StatusCode::BAD_GATEWAY,
                    };
                    return Err(ApiError {
                        status,
                        message: String::from(error),
                    });
                }
            }
        } else if crate::commands::cloud_writer::command_transport_available() {
            let command_id = body.request_id.clone();
            let target = remote_capability_target(state, &id).await?;
            let mut payload = cloud_respawn_body(&body);
            let origin = crate::cloud_launch_authority::CloudLaunchAuthority::mint_body(
                &state.machine,
                &target.machine_id,
                command_id.as_deref().unwrap_or_default(),
                crate::cloud_launch_authority::LaunchOperation::Respawn,
                &actor,
                respawn_authority_digest(&id, &body)?,
                session::now_ms(),
            )
            .map_err(|error| {
                ApiError::forbidden(format!("attest cloud respawn origin: {error:#}"))
            })?;
            payload["cloud_origin"] = Json::String(origin);
            break cloud_session_command(
                state,
                &id,
                crate::fleet::CommandKind::Respawn,
                payload,
                command_id.as_deref(),
            )
            .await
            .map_err(|error| {
                // a failed ack proves a refusal only when the sidecar's own
                // leading status is one the launch path treats as a refusal
                // (see daemon_refused_launch); 409 may already run, and older
                // sidecars also send failed for unreadable results, so every
                // other failure keeps the origin's receipt. embedded daemon
                // text follows the status and is never searched.
                let failed = error.code == crate::fleet::FleetErrorCode::CommandFailed;
                let refused = failed
                    && error
                        .data
                        .as_ref()
                        .and_then(|data| data.get("error"))
                        .and_then(|text| text.as_str())
                        .is_some_and(|text| {
                            text.strip_prefix("local daemon rejected cloud command: ")
                                .and_then(|rest| rest.get(..3))
                                .is_some_and(|status| {
                                    matches!(status, "400" | "401" | "403" | "404")
                                })
                        });
                let mut api = fleet_error_to_api(error);
                if failed {
                    api.status = if refused {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::BAD_GATEWAY
                    };
                }
                api
            })?;
        } else if attempted {
            // A request already went out over a link that has since dropped,
            // so "nothing was sent" no longer holds and the origin must keep
            // its pending receipt instead of dropping it on a 4xx.
            return Err(ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!(
                    "session `{id}` owner link dropped mid-respawn and the cloud is off"
                ),
            });
        } else {
            // a definite refusal, not a gateway failure: the origin drops its
            // pending receipt on a 4xx, so the token never reads unconfirmed.
            return Err(ApiError::bad_request(format!(
                "session `{id}` runs on a machine with no federation link and the cloud is off; nothing was sent"
            )));
        }
    };
    let result: crate::commands::respawn::RespawnResult = serde_json::from_value(payload)
        .map_err(|error| ApiError::internal(format!("decode remote respawn: {error}")))?;
    // the acknowledgement establishes ownership before projection catches up.
    let mut owners = state.fleet_session_authorization.write().await;
    // a federated owner has no cloud-resolved entry; its mirror projects the successor.
    if let Some(owner) = owners.get(&id).cloned() {
        owners.insert(result.new_id.clone(), owner);
    }
    Ok(result)
}

pub(super) async fn require_replacement_actor(
    state: &AppState,
    id: &str,
    actor: &crate::authorization::Actor,
) -> Result<(), ApiError> {
    let resource = session_authorization_resource(state, id).await;
    crate::authorization::enforce_replacement(actor, &resource, session::now_ms()).map_err(
        |decision| {
            ApiError::forbidden(format!(
                "actor `{}` cannot replace session `{id}`: {}",
                actor.id, decision.reason
            ))
        },
    )
}

/// Respawn a session this machine owns, for the HTTP route and the federation
/// lifecycle action alike.
pub(super) async fn execute_local_respawn(
    state: &AppState,
    id: String,
    body: crate::commands::respawn::RespawnDaemonRequest,
    actor: crate::authorization::Actor,
) -> Result<crate::commands::respawn::RespawnResult, ApiError> {
    if body.resume_mode == Some(crate::commands::respawn::ResumeMode::Check) {
        return tokio::task::spawn_blocking(move || {
            let record = session::load_record_readonly(&id)?;
            crate::commands::respawn::respawn_record_on_daemon(&record, body, &actor)
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")));
    }
    let gate =
        hold_launch_gate(state).map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if let Some(target) = body
        .target_machine
        .clone()
        .filter(|id| id != state.machine.id())
    {
        paths::validate_machine_id(&target)
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        require_actor(
            &actor,
            crate::authorization::Action::SessionSpawn,
            &crate::authorization::Resource::machine(&target),
        )?;
        let state_for_move = state.clone();
        let id_for_move = id.clone();
        let runtime = tokio::runtime::Handle::current();
        let mut actor = actor;
        actor.expires_at_ms = actor
            .expires_at_ms
            .max(session::now_ms() + crate::session_move::MOVE_REQUEST_TIMEOUT.as_millis() as u64);
        let result = tokio::task::spawn_blocking(move || {
            let _gate = gate;
            let mut record = session::load_record_readonly(&id_for_move)?;
            session::enrich_derived_from_events(&mut record);
            let launch = |request: &crate::commands::respawn::RespawnDaemonRequest| {
                let mut body = request.clone();
                body.target_machine = None;
                let source = crate::session_move::ReplacementSource::capture(
                    &session::load_record_readonly(&id_for_move)?,
                    request,
                )
                .map_err(|error| crate::session_move::ReplacementRefused(format!("{error:#}")))?;
                let response = runtime
                    .block_on(run_session_move_step(
                        &state_for_move,
                        &actor,
                        target.clone(),
                        crate::session_move::SessionMoveAction::LaunchReplacement {
                            source: Box::new(source),
                            body: Box::new(body),
                        },
                    ))
                    .map_err(|error| launch_executor::Unconfirmed(error.message))?;
                serde_json::from_value::<std::result::Result<_, String>>(response)?
                    .map_err(|error| crate::session_move::ReplacementRefused(error).into())
            };
            let request_id = body
                .request_id
                .clone()
                .unwrap_or_else(session::mint_launch_token);
            let finish =
                replacement_finisher(&state_for_move, &runtime, &actor, &id_for_move, &request_id);
            let mut body = body;
            body.request_id = Some(request_id.clone());
            crate::commands::respawn::respawn_with_placement(
                &record,
                body,
                &actor,
                crate::commands::respawn::RespawnPlacement::Source {
                    launch: &launch,
                    finish: &finish,
                },
            )
        })
        .await
        .map_err(|error| ApiError::internal(format!("cross-machine replacement join: {error}")))?
        .map_err(session_start_api_error)?;
        project_retired_predecessor_immediately(state, &id).await;
        return Ok(result);
    }
    // the executor owns even a self-respawn whose caller disappears when its
    // predecessor stops. its operation and task transfers survive this daemon.
    let result: crate::commands::respawn::RespawnResult = launch_executor::execute(
        launch_executor::Request::Respawn {
            id: id.clone(),
            body: Box::new(body),
            actor,
        },
        None,
        gate,
        None,
        launch_executor::LaunchWait::Complete,
    )
    .await
    .map_err(|error| {
        tracing::warn!(session_id = id, "respawn failed: {error:#}");
        session_start_api_error(error)
    })?;
    if result.resume_check.is_none() {
        project_retired_predecessor_immediately(state, &id).await;
        project_spawned_session_immediately(state, &result.new_id).await;
    }
    Ok(result)
}

fn replacement_finisher<'a>(
    state: &'a AppState,
    runtime: &'a tokio::runtime::Handle,
    actor: &'a crate::authorization::Actor,
    predecessor: &'a str,
    request_id: &'a str,
) -> impl Fn(
    &str,
    &crate::commands::respawn::RespawnResult,
    &[crate::mailbox::Message],
    bool,
) -> Result<()>
+ 'a {
    move |target, result, mail, activate| {
        runtime
            .block_on(run_session_move_step(
                state,
                actor,
                target.to_string(),
                crate::session_move::SessionMoveAction::FinishReplacement {
                    predecessor: predecessor.to_string(),
                    successor: result.new_id.clone(),
                    request_id: request_id.to_string(),
                    mail: mail.to_vec(),
                    activate,
                },
            ))
            .map_err(|error| anyhow::anyhow!(error.message))?;
        Ok(())
    }
}

/// `POST /api/sessions/{id}/respawn-abandon` retires one unsettled respawn
/// request whose executor is gone, on the machine that owns its receipt.
#[utoipa::path(post, path = "/api/sessions/{id}/respawn-abandon", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    request_body = crate::commands::respawn::RespawnAbandonRequest,
    responses(
        (status = 200, body = crate::commands::respawn::RespawnAbandonResult),
        (status = 400, description = "request is settled, live, or not local")
    ))]
pub(super) async fn respawn_abandon_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::respawn::RespawnAbandonRequest>,
) -> Result<axum::Json<crate::commands::respawn::RespawnAbandonResult>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_replacement_actor(&state, &id, &actor).await?;
    // the receipt and every process it could name live on the owning machine.
    if !local_session_exists(&id).await {
        return Err(ApiError::bad_request(format!(
            "session `{id}` runs on another machine; abandon its respawn request there (`tm run --wait --machine <machine> -- tm session respawn {id} --abandon-request <id> --reason <text>`)"
        )));
    }
    let result = tokio::task::spawn_blocking(move || {
        let record =
            session::load_record(&id).with_context(|| format!("load session record for `{id}`"))?;
        crate::commands::respawn::abandon_request_on_daemon(&record, body, &actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(result))
}

#[utoipa::path(post, path = "/api/sessions/{id}/respawn-settle", tag = "sessions",
    params(("id" = String, Path, description = "predecessor session id")),
    request_body = crate::commands::respawn::RespawnSettleRequest,
    responses(
        (status = 200, body = crate::commands::respawn::RespawnResult),
        (status = 400, description = "request is running, unconfirmed, mismatched, or not local")
    ))]
pub(super) async fn respawn_settle_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::respawn::RespawnSettleRequest>,
) -> Result<axum::Json<crate::commands::respawn::RespawnResult>, ApiError> {
    let id = resolve_session_ref(&state, &id).await?;
    require_replacement_actor(&state, &id, &actor).await?;
    if !local_session_exists(&id).await {
        return Err(ApiError::bad_request(
            "settle this exact respawn request on its owning machine",
        ));
    }
    let runtime = tokio::runtime::Handle::current();
    let result = tokio::task::spawn_blocking(move || {
        let record = session::load_record(&id)?;
        let request_id = body.request_id.clone();
        let finish = replacement_finisher(&state, &runtime, &actor, &id, &request_id);
        crate::commands::respawn::settle_request_with_remote(&record, body, &actor, Some(&finish))
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking task join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(axum::Json(result))
}

/// Stop a global agent on the machine that runs it and record the stop, so its
/// restart policy leaves it down. The addressed machine applies it: this daemon,
/// or that machine through the fleet command carrier. A network agent's
/// decision belongs to the network host alone.
#[utoipa::path(post, path = "/api/machines/{id}/agent-stop", tag = "federation",
    params(("id" = String, Path, description = "machine that runs the agent")),
    request_body = crate::agents::AgentControlRequest,
    responses((status = 200, body = MachineActionResp),
        (status = 400, description = "agent is not a global agent, or a network agent addressed to a participant")))]
pub(super) async fn machine_agent_stop_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<crate::agents::AgentControlRequest>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionStop,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = if machine_id == state.machine_id.as_ref() {
        let participant = state.participant;
        tokio::task::spawn_blocking(move || {
            crate::agents::stop_agent_here(&body.agent, participant)
        })
        .await
        .map_err(|error| ApiError::internal(format!("agent stop task: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
    } else {
        // the carrier result is the host's stop result alone; reject any other
        // shape here instead of forwarding it to the CLI.
        let carried = cloud_command(
            &state,
            machine_id.clone(),
            None,
            crate::fleet::CommandKind::AgentStop,
            serde_json::to_value(body).map_err(|error| ApiError::internal(error.to_string()))?,
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        serde_json::from_value::<crate::agents::AgentStopResult>(carried).map_err(|error| {
            ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!("network host returned a malformed stop result: {error}"),
            }
        })?
    };
    let payload =
        serde_json::to_value(payload).map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

/// Start a global agent on the machine that runs it, clearing a recorded stop
/// so its restart policy applies again. Routed like [`machine_agent_stop_handler`].
#[utoipa::path(post, path = "/api/machines/{id}/agent-start", tag = "federation",
    params(("id" = String, Path, description = "machine that runs the agent")),
    request_body = crate::agents::AgentControlRequest,
    responses((status = 200, body = MachineActionResp),
        (status = 400, description = "agent is not a global agent, or a network agent addressed to a participant")))]
pub(super) async fn machine_agent_start_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(machine_id): Path<String>,
    axum::Json(body): axum::Json<crate::agents::AgentControlRequest>,
) -> Result<axum::Json<MachineActionResp>, ApiError> {
    paths::validate_machine_id(&machine_id)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionSpawn,
        &crate::authorization::Resource::machine(&machine_id),
    )?;
    let payload = if machine_id == state.machine_id.as_ref() {
        let participant = state.participant;
        tokio::task::spawn_blocking(move || {
            crate::agents::start_agent_here(&body.agent, participant)
        })
        .await
        .map_err(|error| ApiError::internal(format!("agent start task: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
    } else {
        let carried = cloud_command(
            &state,
            machine_id.clone(),
            None,
            crate::fleet::CommandKind::AgentStart,
            serde_json::to_value(body).map_err(|error| ApiError::internal(error.to_string()))?,
            None,
        )
        .await
        .map_err(fleet_error_to_api)?;
        serde_json::from_value::<crate::agents::AgentStartResult>(carried).map_err(|error| {
            ApiError {
                status: StatusCode::BAD_GATEWAY,
                message: format!("machine returned a malformed start result: {error}"),
            }
        })?
    };
    let payload =
        serde_json::to_value(payload).map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(axum::Json(MachineActionResp {
        machine_id,
        payload,
    }))
}

#[utoipa::path(post, path = "/api/sessions/{id}/agent", tag = "sessions",
    params(("id" = String, Path, description = "existing live session")),
    request_body = crate::agents::AgentAdoptionRequest,
    responses((status = 200, body = crate::agents::AgentAdoptionResult),
        (status = 400, description = "role is active, stopped or already owned")))]
pub(super) async fn agent_adoption_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::agents::AgentAdoptionRequest>,
) -> Result<axum::Json<crate::agents::AgentAdoptionResult>, ApiError> {
    if state.participant {
        return Err(ApiError::bad_request(
            "agent adoption requires the fleet coordinator",
        ));
    }
    let _identity_guard = state.session_organization_lock.lock().await;
    let id = resolve_session_ref(&state, &id).await?;
    let resource = session_authorization_resource(&state, &id).await;
    for action in [
        crate::authorization::Action::SessionControl,
        crate::authorization::Action::SessionPermissionWrite,
    ] {
        require_actor(&actor, action, &resource)?;
    }
    require_actor(
        &actor,
        crate::authorization::Action::FleetObserve,
        &crate::authorization::Resource::Network,
    )?;
    let agent = crate::agents::adoption_agent(&body.agent)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if state.agent_demand.lock().await.contains(&agent) {
        return Err(ApiError::bad_request("agent has a pending start request"));
    }
    let projection = crate::fleet::Client::new(state.fleet_registry.clone())
        .snapshot(&crate::fleet::SnapshotRequest {
            version: crate::fleet::VERSION,
            deadline_ms: session::now_ms().saturating_add(4_000),
            machines: None,
            sessions: crate::fleet::SessionBounds {
                limit_per_machine: crate::fleet::MAX_SESSIONS_PER_MACHINE,
                cursor: None,
                session_id: None,
            },
            include_self: true,
            allow_truncated: false,
            metadata: crate::fleet::MetadataBounds {
                accounts: false,
                messages_per_session: 0,
            },
        })
        .await;
    match projection {
        // adoption binds only network agents, so a stale peer's last rows are
        // exact: a peer whose projection lags for days must not block a
        // succession it cannot be part of.
        Ok(projection) => {
            let conflict = agent_owners_in_snapshot(&projection)?
                .into_iter()
                .find(|entry| entry.agent == agent && entry.id != id);
            if let Some(owner) = conflict {
                return Err(ApiError::bad_request(format!(
                    "profile `{agent}` is already owned by {}",
                    owner.id
                )));
            }
        }
        // with the cloud writer off the fleet runs on federation leases and
        // there is no projection: the local holders and peer mirrors below
        // are the whole proof, as in `network_owner_proof`.
        Err(error)
            if error.code == crate::fleet::FleetErrorCode::CloudUnconfigured
                && !crate::cloud_outbox::is_configured() =>
        {
            let local_agent = agent.clone();
            let local = tokio::task::spawn_blocking(move || {
                crate::agent_holder::live_holder_sessions(&local_agent)
            })
            .await
            .map_err(|error| ApiError::internal(format!("read local owners: {error}")))?
            .map_err(|error| ApiError::internal(format!("read local owners: {error:#}")))?;
            if let Some(owner) = local.iter().find(|record| record.id != id) {
                return Err(ApiError::bad_request(format!(
                    "profile `{agent}` is already owned by {}",
                    owner.id
                )));
            }
        }
        Err(error) => return Err(fleet_error_to_api(error)),
    }
    // owner replies update the normal mirror before releasing the identity
    // lock, so a second adoption cannot race the cloud projection's lag.
    for peer in state.peers.read().await.values() {
        if let Some(owner) = peer.sessions.read().await.values().find(|record| {
            record.id != id
                && record.agent.as_deref() == Some(&agent)
                && record.state != crate::state::State::Exited
                && record.exited_at_ms.is_none()
        }) {
            return Err(ApiError::bad_request(format!(
                "profile `{agent}` is already owned by {}",
                owner.id
            )));
        }
    }
    let mut record = if is_remote_session(&state, &id).await {
        let payload = route_remote_data_request(
            &state,
            &actor,
            &id,
            DataRequestKind::AgentAdopt,
            serde_json::json!({ "agent": agent }),
        )
        .await
        .map_err(|error| error.api(StatusCode::BAD_GATEWAY, "remote agent adoption"))?;
        let record: SessionRecord = serde_json::from_value(payload)
            .map_err(|error| ApiError::internal(format!("decode adopted owner: {error}")))?;
        if record.id != id || record.agent.as_deref() != Some(&agent) {
            return Err(ApiError::internal(
                "owner returned a different adoption identity",
            ));
        }
        let peer = peer_for_session(&state, &id)
            .await
            .map_err(|error| ApiError::internal(format!("adopted owner vanished: {error}")))?;
        let mut sessions = peer.sessions.write().await;
        if let Some(mirrored) = sessions.get_mut(&id) {
            mirrored.agent.clone_from(&record.agent);
            mirrored.permissions.clone_from(&record.permissions);
            mirrored
                .permission_override
                .clone_from(&record.permission_override);
            if let Some(receipt) = &mut mirrored.launch_receipt {
                receipt.model_permission_floor = None;
            }
        }
        drop(sessions);
        publish_session_identity(&state, &record, Some(peer.machine_id.clone())).await;
        record
    } else {
        let owner_id = id.clone();
        let role = agent.clone();
        let actor = actor.clone();
        let record = tokio::task::spawn_blocking(move || {
            crate::agents::adopt_local_session(&owner_id, &role, &actor)
        })
        .await
        .map_err(|error| ApiError::internal(format!("adopt owner task: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        if let Some(fanout) = state.fanouts.read().await.get(&id).cloned() {
            *fanout.record.lock().expect("fanout record lock poisoned") = record.clone();
        }
        publish_session_identity(&state, &record, None).await;
        record
    };
    state.participant_identity_notify.notify_waiters();
    Ok(axum::Json(crate::agents::AgentAdoptionResult {
        session: id,
        agent,
        permissions: record
            .permissions
            .take()
            .ok_or_else(|| ApiError::internal("adopted owner lacks permissions"))?,
    }))
}

#[utoipa::path(post, path = "/api/sessions/{id}/settings", tag = "sessions",
    params(("id" = String, Path, description = "session id")),
    request_body = crate::commands::session_settings::SessionSettings,
    responses(
        (status = 200, body = crate::commands::session_settings::SettingsResult),
        (status = 400, description = "settings are invalid or unavailable"),
        (status = 502, description = "session owner rejected the update")
    ))]
pub(super) async fn session_settings_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<crate::commands::session_settings::SessionSettings>,
) -> Result<axum::Json<crate::commands::session_settings::SettingsResult>, ApiError> {
    let id = resolve_operational_ref(&state, &id).await?;
    require_actor(
        &actor,
        crate::authorization::Action::SessionControl,
        &session_authorization_resource(&state, &id).await,
    )?;
    if let Some(transport) = remote_session_transport(&state, &id).await {
        let body = serde_json::to_value(body).map_err(ApiError::from_serde)?;
        let payload = match transport {
            RemoteTransport::Federation => route_remote_data_request(
                &state,
                &actor,
                &id,
                DataRequestKind::SessionSettings,
                body,
            )
            .await
            .map_err(|err| err.api(StatusCode::BAD_GATEWAY, "remote session settings failed"))?,
            RemoteTransport::Cloud => cloud_session_command(
                &state,
                &id,
                crate::fleet::CommandKind::SessionSettings,
                body,
                None,
            )
            .await
            .map_err(fleet_error_to_api)?,
        };
        let result: crate::commands::session_settings::SettingsResult =
            serde_json::from_value(payload).map_err(|error| {
                ApiError::internal(format!("decode remote session settings: {error}"))
            })?;
        use crate::commands::session_settings::SettingsResult;
        let patch = crate::sync::mutation::SessionChatControls {
            id: id.clone(),
            ..Default::default()
        };
        let patch = match &result {
            SettingsResult::Restart(settings) => Some(crate::sync::mutation::SessionChatControls {
                restart_policy: Some(settings.restart_policy),
                ..patch
            }),
            SettingsResult::FinalUpdates(settings) => {
                Some(crate::sync::mutation::SessionChatControls {
                    final_updates: Some(settings.final_updates),
                    ..patch
                })
            }
            SettingsResult::Attention(settings) => {
                Some(crate::sync::mutation::SessionChatControls {
                    attention_settled_ms: settings.attention_settled_ms,
                    attention_snooze_until_ms: settings.attention_snooze_until_ms,
                    ..patch
                })
            }
            SettingsResult::Runner(_) => None,
        };
        if let Some(patch) = patch {
            apply_remote_chat_controls(&state, &patch).await;
        }
        return Ok(axum::Json(result));
    }
    let owner_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::commands::session_settings::apply(&owner_id, body, &actor)
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking settings join: {error}")))?
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    reproject_session(&state, &id).await;
    Ok(axum::Json(result))
}

pub(super) fn worktree_spawn_request_key(
    actor: &crate::authorization::Actor,
    request_id: &str,
) -> Result<String, ApiError> {
    serde_json::to_string(&(
        "worktree-spawn",
        actor.kind,
        &actor.id,
        &actor.machine_id,
        request_id,
    ))
    .map_err(|error| ApiError::internal(format!("encode spawn identity: {error}")))
}

pub(super) fn worktree_spawn_lookup_result(
    ack: RequestAck,
    token: &str,
) -> Result<String, ApiError> {
    let payload = ack.payload.unwrap_or(Json::Null);
    if payload.get("pending").and_then(Json::as_bool) == Some(true) {
        return Err(session_start_api_error(anyhow::Error::new(
            crate::commands::spawn::SessionPreparationPending {
                token: token.to_string(),
            },
        )));
    }
    if payload.get("startup_failed").and_then(Json::as_bool) == Some(true) {
        return Err(ApiError::bad_request(
            payload
                .get("exit_reason")
                .and_then(Json::as_str)
                .unwrap_or("session failed to start"),
        ));
    }
    if let Some(session_id) = ack.session_id {
        return Ok(session_id);
    }
    if let Some(error) = payload.get("failed").and_then(Json::as_str) {
        return Err(ApiError::bad_request(error));
    }
    if payload.get("settled_absent").and_then(Json::as_bool) == Some(true) {
        return Err(ApiError::bad_request(
            "spawn request settled without a session",
        ));
    }
    Err(ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: format!("launch {token} outcome is unknown; retry this request id to reconcile"),
    })
}

/// `POST /api/worktrees/{id}/spawn` — spawn inside the resolved tree path.
/// Local trees spawn on this daemon; peer-owned trees route over federation.
#[utoipa::path(post, path = "/api/worktrees/{id}/spawn", tag = "projects",
    params(("id" = String, Path, description = "worktree id")),
    request_body = WorktreeSpawnBody,
    responses((status = 200, body = WorktreeSpawnResp), (status = 400, description = "empty command"), (status = 404, description = "no such worktree"), (status = 502, description = "peer unreachable")))]
pub(super) async fn worktree_spawn_handler(
    State(state): State<AppState>,
    Extension(actor): Extension<crate::authorization::Actor>,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<WorktreeSpawnBody>,
) -> Result<axum::Json<WorktreeSpawnResp>, ApiError> {
    let mut laps = crate::commands::spawn::Laps::new("worktree spawn request", None);
    let request_id = body
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if request_id
        .as_deref()
        .is_some_and(|value| value.len() > 200 || value.bytes().any(|byte| byte < 0x20))
    {
        return Err(ApiError::bad_request("invalid spawn request id"));
    }
    let request_fingerprint = body
        .fingerprint(&id)
        .map_err(|error| ApiError::internal(format!("encode spawn request: {error}")))?;
    let projects = combined_projects(&state).await;
    // local derivation first, then the federation-reported peer inventories —
    // a peer task worktree exists only there (its git tree is on the peer).
    let worktree = match crate::worktrees::find_worktree(&id, &projects, &[]) {
        Some(worktree) => worktree,
        None => find_peer_inventory_worktree(&state, &id)
            .await
            .ok_or_else(|| ApiError::not_found(format!("no worktree {id}")))?,
    };
    laps.lap("worktree_lookup");

    let request_key = request_id
        .as_deref()
        .map(|request_id| worktree_spawn_request_key(&actor, request_id))
        .transpose()?;
    let spawner_id = matches!(actor.kind, crate::authorization::ActorKind::AgentSession)
        .then(|| actor.id.clone());
    let parent_id = match body.parent_id {
        Some(parent_id) if !parent_id.trim().is_empty() => {
            let id = resolve_spawn_parent(&state, &parent_id).await?;
            paths::validate_session_id(&id)
                .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
            Some(id)
        }
        _ => None,
    };
    let mut spec = federation::SpawnSpec {
        launch: body.launch,
        early_receipt: false,
        carried_files: Vec::new(),
        carried_paths: Vec::new(),
        actor,
        cwd: Some(worktree.path),
        parent_id,
        spawner_id,
        privilege_origin: None,
        adopt_session_id: None,
        command: body.command,
        inline_mode: body.inline_mode,
        inline_capture_provider_raw: body.inline_capture_provider_raw,
        sidecars_off: body.sidecars_off,
        finish_notice_muted: body.finish_notice_muted,
        lifecycle_managed: false,
        env: std::collections::BTreeMap::new(),
        source_blocked_models: Vec::new(),
        source_tier_rules: Vec::new(),
        source_tier_sizes: Vec::new(),
        source_tier_caller_size: None,
        source_home: None,
        project: None,
        cwd_implicit: false,
        exec_explicit_cwd: false,
        stdin_b64: None,
        pty_raw_output: false,
        task_record: None,
        launch_token: None,
    };
    let machine_id = worktree
        .machine_id
        .unwrap_or_else(|| state.machine_id.to_string());
    // replay is still an authenticated action. check current grants before
    // consulting custody, as well as the executor's full launch validation.
    crate::commands::spawn::authorize_spawn_target(
        &spawn_request_from_spec(&spec),
        &spec.actor,
        Some(&machine_id),
    )
    .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
    let local_gate = if machine_id == state.machine_id.as_ref() {
        Some(hold_launch_gate(&state).map_err(|error| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: format!("{error:#}"),
        })?)
    } else {
        None
    };
    let bound = if let Some(key) = request_key {
        let fingerprint = request_fingerprint;
        let local_machine_id = state.machine_id.to_string();
        let target = machine_id.clone();
        Some(
            tokio::task::spawn_blocking(move || {
                crate::launch_attempt::bind_request(&key, &fingerprint, &target, &local_machine_id)
            })
            .await
            .map_err(|error| ApiError::internal(format!("bind spawn request: {error}")))?
            .map_err(|error| {
                if error.is::<crate::launch_attempt::RequestPayloadConflict>() {
                    ApiError::bad_request(error.to_string())
                } else {
                    ApiError::internal(format!("bind spawn request: {error:#}"))
                }
            })?,
        )
    } else {
        None
    };
    let launch_state = state.clone();
    laps.lap("authorize_and_bind");
    // the task survives a caller disconnect. the receipt and executor survive
    // a daemon restart; remote logical requests dispatch only from a retained
    // target reservation, consumed once even if several frames arrive.
    let session_id = tokio::spawn(async move {
        let mut attempt = None;
        let target = if let Some((binding, pending, first)) = bound {
            spec.launch_token = Some(binding.token.clone());
            crate::commands::spawn::authorize_spawn_target(
                &spawn_request_from_spec(&spec),
                &spec.actor,
                Some(&binding.machine_id),
            )
            .map_err(|error| ApiError::forbidden(format!("{error:#}")))?;
            let reserved = if binding.remote_reserved {
                let lookup = remote_spawn_token_lookup(
                    &launch_state,
                    &spec.actor,
                    &binding.machine_id,
                    &binding.token,
                    tokio::time::Instant::now() + SPAWN_LOOKUP_TIMEOUT,
                )
                .await
                .ok_or_else(|| ApiError {
                    status: StatusCode::BAD_GATEWAY,
                    message: format!(
                        "launch target `{}` is offline; retry this request",
                        binding.machine_id
                    ),
                })?
                .map_err(|error| {
                    remote_spawn_error_to_api(
                        PeerRequestError::Unreachable(format!(
                            "could not reserve launch request on `{}`: {error}",
                            binding.machine_id
                        ))
                        .into(),
                    )
                })?;
                lookup
                    .payload
                    .as_ref()
                    .and_then(|body| body.get("reserved"))
                    .and_then(Json::as_bool)
                    == Some(true)
            } else {
                false
            };
            if !reserved && (!first || binding.remote_reserved) {
                if binding.machine_id == launch_state.machine_id.as_ref() {
                    return tokio::task::spawn_blocking(move || {
                        let ack = answer_spawn_lookup(&binding.token).map_err(|error| {
                            ApiError::internal(format!("lookup spawn request: {error:#}"))
                        })?;
                        worktree_spawn_lookup_result(ack, &binding.token)
                    })
                    .await
                    .map_err(|error| {
                        ApiError::internal(format!("lookup spawn request: {error}"))
                    })?;
                }
                return reconcile_lost_spawn_token(
                    &launch_state,
                    &spec.actor,
                    &binding.machine_id,
                    &binding.token,
                    spec.inline_mode == Some(crate::config_engine::RunnerMode::Terminal),
                )
                .await
                .map_err(|error| remote_spawn_error_to_api(error.into()));
            }
            attempt = pending;
            binding.machine_id
        } else {
            machine_id
        };
        if target != launch_state.machine_id.as_ref() {
            match route_remote_spawn_any(&launch_state, &target, spec).await {
                Ok(RemoteSpawnOutcome::Started { session_id, .. }) => Ok(session_id),
                Ok(RemoteSpawnOutcome::Pending(receipt)) => Err(ApiError {
                    status: StatusCode::BAD_GATEWAY,
                    message: receipt.to_string(),
                }),
                Err(error) => Err(remote_spawn_error_to_api(error)),
            }
        } else {
            start_local_spawn(&launch_state, spec, attempt, local_gate)
                .await
                .map_err(session_start_api_error)
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("worktree spawn task: {error}")))??;

    laps.identify(&session_id);
    laps.lap("launch");
    project_spawned_session_immediately(&state, &session_id).await;
    laps.lap("zero_session_commit");

    Ok(axum::Json(WorktreeSpawnResp { session_id }))
}

/// Look up a worktree id in the federation-reported peer inventories.
pub(super) async fn find_peer_inventory_worktree(
    state: &AppState,
    worktree_id: &str,
) -> Option<crate::worktrees::WorktreeRecord> {
    let inventories = state.peer_inventories.read().await;
    inventories.values().find_map(|inventory| {
        inventory
            .worktrees
            .iter()
            .find(|wt| wt.worktree_id == worktree_id)
            .cloned()
    })
}
