use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::accounts::{
    AccountProvider, LaunchAccountMetadata, LaunchAccountRequest,
    resolve_launch_account_with_prepare,
};
use crate::config_engine::{
    AgentRecord, EffectiveConfigSnapshot, OptionValue, ResolvedRunnerSchema, RunnerDefinition,
    RunnerExecution, RunnerMode, Sourced,
};
use crate::harness::Harness;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LaunchPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    pub execution: RunnerExecution,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub options: BTreeMap<String, OptionValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner_schema: Option<ResolvedRunnerSchema>,
    pub mode: RunnerMode,
    pub capture_provider_raw: bool,
    pub config_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<LaunchAccountMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecars: Option<bool>,
    /// the selected agent's `throttle:` policy, in ms: coalesce inbound agent messages into one delivery
    /// per window. only an agent sets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttle_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<crate::config_engine::RunnerCompactionSetting>,
    pub compact_at: Option<u64>,
    pub compaction_support: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_clamp: Option<crate::config_engine::CpuClamp>,
}

impl LaunchPlan {
    pub(crate) fn harness(&self, snapshot: &EffectiveConfigSnapshot) -> Option<Harness> {
        self.runner
            .as_ref()
            .and_then(|id| snapshot.runners.get(id))
            .and_then(|runner| runner.value.resolve_harness(&self.options).ok())
            .and_then(|harness| Harness::parse(&harness.adapter))
    }
}

/// how a launch resolution may use its environment. a `Preview` (dry-run or federated preview) is
/// read-only: a configured `!command` indirection can write, so it is refused rather than executed.
/// `Launch` runs the same resolution with those commands allowed. one resolver, one mode switch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LaunchResolutionMode {
    #[default]
    Launch,
    Preview,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LaunchOverrides<'a> {
    pub explicit_machine: bool,
    pub compact_at: Option<u64>,
    pub options: Option<&'a BTreeMap<String, OptionValue>>,
    pub effort_level: Option<&'a str>,
    pub inherited_effort: Option<(&'a str, &'a OptionValue)>,
    pub inline_mode: Option<RunnerMode>,
    pub inline_capture_provider_raw: Option<bool>,
    pub model_policy: Option<LaunchModelPolicy<'a>>,
    pub resolution_mode: LaunchResolutionMode,
    pub selection: Option<&'a crate::model_selection::SelectionHints>,
    pub person: bool,
    /// a person launch (mobile/desktop app, human CLI) bypasses account sign-in, pauses and predictive
    /// quota refusals; agents stay refused. reuses the account routing `allow_paused` gate, which also
    /// covers the every-account-out-until-reset bail.
    pub allow_paused: bool,
    /// the catalog shows what a launch most likely runs: a random draw there rewrote the synced catalog on
    /// every rebuild.
    pub likeliest: bool,
    pub execution_target: bool,
    pub required_harness: Option<Harness>,
    pub runner_admission: Option<&'a crate::launch_policy::RunnerAdmission>,
    pub runner_group: bool,
    pub inherited_account: bool,
    pub skip_prepare_home: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LaunchModelPolicy<'a> {
    pub rules: &'a [crate::policy::BlockedModelRule],
    pub tier_rules: &'a [crate::policy::TierRule],
    pub tier_sizes: &'a [crate::policy::ModelSize],
    pub tier_caller_size: Option<usize>,
    pub human: bool,
    pub tier_operator: bool,
    pub tier_authority: Option<&'a str>,
    /// true when launching through `tm run --agent` whose definition explicitly names the runner (not via
    /// `group:`) with no caller model/effort overrides. tier rules with `allow_named_agent` bypass.
    pub via_named_agent: bool,
}

pub(crate) struct LaunchCompileRequest<'a> {
    pub runner: Option<&'a str>,
    pub agent: Option<&'a crate::config_engine::Sourced<AgentRecord>>,
    pub client_command: Vec<String>,
    pub overrides: LaunchOverrides<'a>,
    pub cwd: Option<&'a Path>,
    pub account_request: &'a LaunchAccountRequest,
    pub commit_round_robin: bool,
}

pub(crate) fn compile_from_config_with_context(
    snapshot: &EffectiveConfigSnapshot,
    request: LaunchCompileRequest<'_>,
) -> Result<LaunchPlan> {
    let LaunchCompileRequest {
        runner,
        agent,
        client_command,
        mut overrides,
        cwd,
        account_request,
        commit_round_robin,
    } = request;
    if runner.is_none() {
        if overrides.compact_at.is_some() {
            bail!("--compact-at requires a configured runner or agent");
        }
        if agent.is_some() {
            bail!("an agent launch must resolve one configured runner");
        }
        if client_command.is_empty() {
            bail!("launch requires a configured runner or an explicit command");
        }
        if overrides.options.is_some_and(|values| !values.is_empty())
            || overrides.effort_level.is_some()
        {
            bail!("an inline command does not expose structured runner options");
        }
        if Harness::detect(&client_command).has_conversation_turns()
            && let Some(reason) = snapshot.machine_refuses_runners()
        {
            bail!("inline command `{}`: {reason}", client_command[0]);
        }
        let mode = overrides
            .inline_mode
            .unwrap_or(crate::config_engine::RunnerMode::Terminal);
        let capture_provider_raw = overrides.inline_capture_provider_raw.unwrap_or(false);
        if let Some(policy) = overrides.model_policy {
            enforce_blocked_models(
                policy.rules,
                &client_command,
                &BTreeMap::new(),
                policy.human,
            )?;
            enforce_tier_policy(
                policy,
                &client_command,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &[],
            )?;
        }
        return Ok(LaunchPlan {
            agent: None,
            runner: None,
            execution: RunnerExecution::Process,
            provider: None,
            command: client_command,
            env: BTreeMap::new(),
            options: BTreeMap::new(),
            runner_schema: None,
            mode,
            capture_provider_raw,
            config_revision: snapshot.revision.clone(),
            account: None,
            sidecars: None,
            throttle_interval_ms: None,
            compaction: None,
            compact_at: overrides.compact_at,
            compaction_support: "no native token limit for explicit commands".to_string(),
            cpu_clamp: None,
        });
    }

    let runner_id = runner.expect("checked above");
    if let Some(reason) = snapshot.machine_refuses_runners() {
        bail!("runner `{runner_id}`: {reason}");
    }
    if snapshot
        .local_machine_policy()
        .is_some_and(|policy| policy.placement == crate::config_engine::MachinePlacement::Explicit)
        && !overrides.explicit_machine
    {
        bail!("runner `{runner_id}`: machine policy requires --machine");
    }
    let (configured, spec_options) = configured_runner(snapshot, runner_id)?;
    let agent_runner_defaults = if let Some(agent) = agent {
        let candidates = snapshot
            .runner_ids_for_agent(&agent.value.definition)
            .map_err(anyhow::Error::msg)?;
        let exposed = candidates.iter().any(|candidate| {
            candidate == runner_id
                || candidate == &configured.id
                || crate::launch_shorthand::resolve_runner_spec(candidate, snapshot)
                    .ok()
                    .and_then(|p| p.runner)
                    .as_deref()
                    == Some(&configured.id)
        });
        exposed.then_some(&agent.value.definition)
    } else {
        None
    };

    let implicit_standard = !spec_options.contains_key("effort")
        && (spec_options.contains_key("model")
            || overrides
                .options
                .is_some_and(|options| options.contains_key("model")))
        && agent_runner_defaults
            .is_none_or(|definition| !definition.runner_options().contains_key("effort"));
    let mut options = configured.value.defaults.clone();
    if let Some(definition) = agent_runner_defaults {
        options.extend(definition.runner_options());
    }
    options.extend(spec_options);
    let inherited_effort = overrides.inherited_effort.filter(|(runner, _)| {
        *runner == configured.id
            && overrides
                .options
                .is_none_or(|caller| !caller.contains_key("effort"))
    });
    for (id, value) in inherited_effort
        .map(|(_, value)| ("effort", value))
        .into_iter()
        .chain(
            overrides
                .options
                .into_iter()
                .flat_map(|caller| caller.iter().map(|(id, value)| (id.as_str(), value))),
        )
    {
        insert_validated_option(
            &configured.value.options,
            runner_id,
            &mut options,
            id,
            value,
        )?;
    }
    let harness = configured.value.resolve_harness(&options)?;
    if let Some(policy) = overrides
        .model_policy
        .as_mut()
        .filter(|policy| policy.via_named_agent)
        && (model_from_args(
            Harness::parse(&harness.adapter).unwrap_or_default(),
            &client_command,
        )
        .is_some()
            || crate::session::efforts_from_command(&client_command)
                .next()
                .is_some())
    {
        policy.via_named_agent = false;
    }
    let mut command = harness.command.clone();
    resolve_configured_program_path(&mut command);
    if agent.is_some_and(|agent| {
        agent.value.definition.isolation == Some(crate::config_engine::AgentIsolation::ReadOnly)
    }) && !Harness::detect(&command).supports_read_only_isolation()
    {
        bail!("the selected harness does not support read-only agent isolation");
    }
    // grok's root positional seeds its own TUI and `agent stdio` drops it, so a brief in the raw argv
    // would boot an empty session. the brief is the typed prompt; raw flags take the `--flag=value` form.
    if harness.adapter == "grok"
        && let Some(arg) = client_command.iter().find(|arg| !arg.starts_with('-'))
    {
        bail!(
            "grok raw argument `{}` is a bare positional that the ACP launch drops; pass the brief as trailing words or --prompt and write raw flag values as --flag=value",
            arg.chars().take(40).collect::<String>()
        );
    }
    if harness.adapter == "codex"
        && matches!(
            client_command.first().map(String::as_str),
            Some("resume" | "fork")
        )
        && !command.is_empty()
    {
        let program = command.remove(0);
        let runner_args = command;
        command = vec![program];
        command.extend(client_command);
        command.extend(runner_args);
    } else {
        command.extend(client_command);
    }
    if configured.value.options.contains_key("model")
        && let Some(model) = model_from_command(&command)
    {
        options.insert("model".to_string(), OptionValue::String(model));
    }
    let engine = snapshot.engine.as_ref().map(|engine| &engine.value);
    let model_start = selected_model_choice(&configured.value.options, &options)
        .and_then(|choice| choice.starts_at.as_deref());
    if implicit_standard
        && inherited_effort.is_none()
        && overrides.effort_level.is_none()
        && overrides
            .options
            .is_none_or(|opts| !opts.contains_key("effort"))
        && let Some(start) = model_start
    {
        options.insert("effort".into(), OptionValue::String(start.to_owned()));
    }
    let effort_level = overrides.effort_level.or_else(|| {
        if inherited_effort.is_some() {
            return None;
        }
        agent_runner_defaults
            .and_then(|definition| definition.effort_level.as_deref())
            .or_else(|| {
                (implicit_standard
                    && model_start.is_none()
                    && engine
                        .is_some_and(|engine| engine.validate_effort_level("standard").is_ok()))
                .then_some("standard")
            })
    });
    if let Some(level) = effort_level
        && overrides
            .options
            .is_none_or(|caller| !caller.contains_key("effort"))
    {
        let is_general = engine.is_some_and(|engine| engine.validate_effort_level(level).is_ok());
        let model_id = match options.get("model") {
            Some(OptionValue::String(model)) => Some(model.as_str()),
            _ => None,
        };
        let mapped = if !is_general && crate::config_engine::is_legacy_raw_effort(level) {
            resolve_nearest_supported_raw_effort(
                &configured.value,
                &options,
                level,
                overrides.model_policy,
            )
        } else if let Some(engine) = engine.filter(|engine| !engine.effort_levels.is_empty()) {
            engine
                .resolve_effort_level(runner_id, &configured.id, model_id, level)
                .map_err(anyhow::Error::msg)?
        } else {
            None
        };
        if !configured.value.options.contains_key("effort") {
            if let Some(engine) = engine.filter(|engine| !engine.effort_levels.is_empty())
                && !crate::config_engine::is_legacy_raw_effort(level)
            {
                engine
                    .validate_effort_level(level)
                    .map_err(anyhow::Error::msg)?;
            }
        } else if let Some(mapped) = mapped {
            insert_validated_option(
                &configured.value.options,
                runner_id,
                &mut options,
                "effort",
                &OptionValue::String(mapped),
            )?;
        } else if overrides.effort_level.is_some() {
            let model = model_id.map_or(String::new(), |model| format!(" for model `{model}`"));
            bail!("runner `{runner_id}` cannot map effort level `{level}`{model}");
        }
    }
    crate::config_engine::drop_unavailable_options(&configured.value.options, &mut options);
    let compatibility =
        crate::config_engine::option_compatibility_errors(&configured.value.options, &options);
    if !compatibility.is_empty() {
        bail!("runner `{runner_id}`: {}", compatibility.join("; "));
    }
    if selected_model_choice(&configured.value.options, &options)
        .is_some_and(|choice| choice.contributor)
    {
        let repos = snapshot
            .engine
            .as_ref()
            .map_or(&[][..], |engine| &engine.value.contributor_repos);
        let repo = crate::model_selection::classify_repo(
            cwd.and_then(crate::git::origin_url).as_deref(),
            repos,
        );
        if let Some(reason) = crate::model_selection::contributor_refusal(
            overrides.selection.unwrap_or(&Default::default()),
            &repo,
        ) {
            bail!("{reason}");
        }
    }

    let provider_route = configured
        .value
        .provider
        .as_deref()
        .map(|provider| {
            snapshot.providers.get(provider).with_context(|| {
                format!("runner `{runner_id}` references unknown provider `{provider}`")
            })
        })
        .transpose()?;
    let mut encoded_options = options.clone();
    if configured.value.has_selectable_harness() {
        encoded_options.remove("harness");
    }
    let mut env = match provider_route {
        Some(provider) => resolve_launch_env(
            &provider.id,
            &provider.value.environment,
            overrides.resolution_mode,
        )?,
        None => BTreeMap::new(),
    };
    env.extend(resolve_launch_env(
        runner_id,
        &harness.environment,
        overrides.resolution_mode,
    )?);
    apply_runner_options(
        &mut command,
        &mut env,
        &harness.adapter,
        &encoded_options,
        &configured.value.options,
    )?;
    let supported =
        Harness::parse(&harness.adapter).is_some_and(Harness::supports_native_compaction);
    let agent_compact_at = agent.and_then(|agent| agent.value.definition.compact_at());
    let runner_compact_at = configured
        .value
        .compact_at
        .or_else(|| configured.value.compaction.as_ref().map(|c| c.compact_at));
    let compact_at = if supported {
        let model_cap = configured
            .value
            .options
            .get("model")
            .zip(options.get("model"))
            .and_then(|(schema, model)| schema.values.iter().find(|choice| &choice.value == model))
            .and_then(|choice| choice.compact_at);
        // a model's own limit replaces the shared default; it only caps an agent or runner limit.
        let global = if [overrides.compact_at, agent_compact_at, runner_compact_at]
            .iter()
            .all(Option::is_none)
        {
            model_cap.map_or_else(crate::global_context::global_compact_at, |cap| {
                Ok(Some(cap))
            })?
        } else {
            None
        };
        let configured_limit =
            resolve_compact_at(None, agent_compact_at, runner_compact_at, global)?;
        let configured_limit = match (configured_limit, model_cap) {
            (Some(limit), Some(cap)) => Some(limit.min(cap)),
            (limit, cap) => limit.or(cap),
        };
        resolve_compact_at(overrides.compact_at, None, configured_limit, None)?.map(|limit| {
            configured
                .value
                .compaction
                .as_ref()
                .map_or(limit, |setting| {
                    limit.min(setting.context_window.saturating_sub(1))
                })
        })
    } else {
        None
    };
    let mut compaction = configured.value.compaction.clone();
    if let Some(setting) = compaction.as_mut() {
        setting.compact_at = compact_at.expect("runner compaction sets a threshold");
        setting.validate().map_err(anyhow::Error::msg)?;
    }
    let compaction_support = apply_compact_at(
        &mut command,
        &mut env,
        &harness.adapter,
        compact_at,
        compaction.as_ref(),
    )?;
    ensure_required_env_available(
        &format!("runner `{runner_id}`"),
        &harness.required_environment,
        &env,
        overrides.resolution_mode,
    )?;
    if let Some(provider) = provider_route {
        ensure_required_env_available(
            &format!("provider route `{}`", provider.id),
            &provider.value.required_environment,
            &env,
            overrides.resolution_mode,
        )?;
    }

    if let Some(policy) = overrides.model_policy {
        enforce_blocked_models_with_extra(
            policy.rules,
            &command,
            &env,
            &[runner_id.to_string(), configured.id.clone()],
            policy.human,
        )?;
        enforce_tier_policy(
            policy,
            &command,
            &env,
            &options,
            &[runner_id.to_string(), configured.id.clone()],
        )?;
    }

    let mut resolved_account_request = account_request.clone();
    resolved_account_request.model = model_from_command(&command);
    resolved_account_request.agent = agent
        .map(|record| record.id.clone())
        .or(resolved_account_request.agent);
    if resolved_account_request.pinned_home.is_none()
        && let Some(definition) = agent_runner_defaults
    {
        if resolved_account_request.selector.is_none()
            && !(overrides.person
                && resolved_account_request
                    .strategy
                    .is_some_and(|strategy| strategy.is_automatic()))
        {
            resolved_account_request.selector = definition.account.clone();
        }
        if resolved_account_request.strategy.is_none() {
            resolved_account_request.strategy = definition.account_strategy;
        }
        if resolved_account_request.pool.is_empty() {
            resolved_account_request.pool = definition.account_pool.clone();
        }
    }
    let account_provider = provider_route
        .and_then(|provider| provider.value.account_provider.as_deref())
        .or(harness.account_provider.as_deref());
    if let Some(reason) = snapshot.machine_account_refusal(account_provider, None) {
        bail!("runner `{runner_id}`: {reason}");
    }
    if let Some(name) = resolved_account_request.selector.as_deref()
        && !matches!(name, "active" | "project")
        && let Some(reason) = snapshot.machine_account_refusal(account_provider, Some(name))
    {
        bail!("runner `{runner_id}`: {reason}");
    }
    let account = match account_provider {
        Some(provider) => {
            let provider = AccountProvider::parse(provider)?;
            let mut decisions = match overrides.runner_admission {
                Some(admission) => admission.decisions(
                    snapshot,
                    &provider,
                    resolved_account_request
                        .model
                        .as_deref()
                        .unwrap_or_default(),
                )?,
                None => Default::default(),
            };
            if !overrides.runner_group {
                decisions.clear_denials();
            }
            let chosen = account_request.selector.as_deref().filter(|name| {
                !overrides.inherited_account && !matches!(*name, "active" | "project")
            });
            if let Some(model) = resolved_account_request.model.as_deref()
                && let Some(reason) = decisions.deny_unsupported(
                    snapshot,
                    provider.as_str(),
                    model,
                    chosen,
                    !overrides.allow_paused,
                )
            {
                crate::tm_eprintln!("{reason}; launching on it because it was chosen explicitly");
            }
            // a fresh successor can inherit a login that no longer supports its model.
            if overrides.inherited_account
                && decisions
                    .reason(resolved_account_request.selector.as_deref())
                    .is_some()
            {
                resolved_account_request.selector = Some("active".into());
                resolved_account_request.strategy = None;
            }
            let account = resolve_launch_account_with_prepare(
                snapshot,
                &provider,
                cwd,
                &env,
                &resolved_account_request,
                commit_round_robin,
                overrides.allow_paused,
                !overrides.skip_prepare_home,
                &decisions,
            )?;
            if let Some(reason) = decisions.reason(
                account
                    .as_ref()
                    .and_then(|account| account.metadata.name.as_deref()),
            ) {
                bail!("{reason}");
            }
            account
        }
        None if resolved_account_request.selector.is_some()
            || resolved_account_request
                .strategy
                .is_some_and(|strategy| !overrides.person || !strategy.is_automatic())
            || !resolved_account_request.pool.is_empty() =>
        {
            bail!("runner `{runner_id}` does not support account routing")
        }
        None => None,
    };
    if snapshot
        .local_machine_policy()
        .is_some_and(|policy| policy.allowed_accounts.is_some())
    {
        let metadata = account.as_ref().map(|resolved| &resolved.metadata);
        if metadata
            .and_then(|account| account.name.as_deref())
            .is_none()
        {
            bail!(
                "runner `{runner_id}`: machine account policy requires a configured named account"
            );
        }
        if let Some(reason) = snapshot.machine_account_refusal(
            account_provider,
            metadata.and_then(|account| account.name.as_deref()),
        ) {
            bail!("runner `{runner_id}`: {reason}");
        }
        let metadata = metadata.expect("named account checked above");
        let provider =
            AccountProvider::parse(account_provider.expect("account provider checked above"))?;
        let home = crate::accounts::AccountConfiguration::account_home(
            snapshot,
            &provider,
            metadata
                .name
                .as_deref()
                .expect("named account checked above"),
        )?;
        if metadata.home.as_deref() != Some(home.as_str()) {
            bail!(
                "runner `{runner_id}`: machine account policy requires the configured account home"
            );
        }
    }
    let account = account.map(|resolved| {
        env.extend(resolved.env);
        resolved.metadata
    });
    ensure_runner_sign_in(
        runner_id,
        &harness,
        account.as_ref(),
        snapshot,
        resolved_account_request.model.as_deref(),
        overrides.allow_paused,
    )?;

    Ok(LaunchPlan {
        agent: agent.map(|agent| agent.qualified_id.clone()),
        runner: Some(configured.id.clone()),
        execution: configured.value.execution.clone(),
        provider: configured.value.provider.clone(),
        command,
        env,
        options,
        runner_schema: Some(ResolvedRunnerSchema {
            presentation: configured.value.resolved_presentation(),
            options: configured.value.options.clone(),
        }),
        mode: configured.value.mode,
        capture_provider_raw: configured.value.capture_provider_raw,
        config_revision: snapshot.revision.clone(),
        account,
        sidecars: agent
            .and_then(|agent| agent.value.definition.sidecars)
            .or(configured.value.sidecars),
        throttle_interval_ms: match agent
            .and_then(|agent| agent.value.definition.inbox.as_ref())
            .filter(|inbox| inbox.interval > 0)
        {
            Some(inbox) => Some(inbox.interval),
            None => {
                crate::policy::load_mail_policy_for(
                    snapshot
                        .project_root
                        .as_deref()
                        .unwrap_or(&snapshot.global_root),
                )?
                .throttle_interval_ms
            }
        },
        compaction,
        compact_at,
        compaction_support,
        cpu_clamp: configured.value.cpu_clamp,
    })
}

fn insert_validated_option(
    schemas: &BTreeMap<String, crate::config_engine::RunnerOptionSchema>,
    runner_id: &str,
    options: &mut BTreeMap<String, OptionValue>,
    id: &str,
    value: &OptionValue,
) -> Result<()> {
    let schema = schemas
        .get(id)
        .with_context(|| format!("runner `{runner_id}` does not expose option `{id}`"))?;
    let value = match (schema.kind, value) {
        (
            crate::config_engine::RunnerOptionKind::Enum,
            crate::config_engine::OptionValue::String(raw),
        ) => crate::config_engine::resolve_enum_value(schema, raw).unwrap_or_else(|| value.clone()),
        _ => value.clone(),
    };
    if !crate::config_engine::option_accepts(schema, &value) {
        let accepted = schema
            .values
            .iter()
            .map(|choice| match &choice.value {
                crate::config_engine::OptionValue::String(s) => s.as_str(),
                crate::config_engine::OptionValue::Boolean(b) => {
                    if *b {
                        "true"
                    } else {
                        "false"
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if accepted.is_empty() {
            bail!("runner `{runner_id}` option `{id}` does not accept `{value}`");
        } else {
            bail!(
                "runner `{runner_id}` option `{id}` does not accept `{value}` (accepted: {accepted})"
            );
        }
    }
    options.insert(id.to_string(), value);
    Ok(())
}

pub(crate) fn runner_supports_shell_hook(
    snapshot: &EffectiveConfigSnapshot,
    spec: &str,
    agent: Option<&str>,
    caller: &BTreeMap<String, OptionValue>,
) -> Result<bool> {
    let (runner, spec_options) = configured_runner(snapshot, spec)?;
    let mut options = runner.value.defaults.clone();
    if let Some(agent) = agent.and_then(|agent| snapshot.resolve_agent(agent)) {
        options.extend(agent.value.definition.runner_options());
    }
    options.extend(spec_options);
    if let Some(value) = caller.get("harness") {
        insert_validated_option(&runner.value.options, spec, &mut options, "harness", value)?;
    }
    let harness = runner.value.resolve_harness(&options)?;
    Ok(crate::pty::supports_execution_shell_hook(&harness.command))
}

pub(crate) fn configured_runner<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    spec: &str,
) -> Result<(&'a Sourced<RunnerDefinition>, BTreeMap<String, OptionValue>)> {
    if let Some(configured) = snapshot
        .runners
        .get(spec)
        .or_else(|| snapshot.runners.values().find(|r| r.qualified_id == spec))
    {
        return Ok((configured, BTreeMap::new()));
    }
    let parsed = crate::launch_shorthand::resolve_runner_spec(spec, snapshot)?;
    let base_id = parsed
        .runner
        .as_deref()
        .with_context(|| format!("runner spec `{spec}` did not resolve to a runner"))?;
    let configured = snapshot
        .runners
        .get(base_id)
        .with_context(|| format!("unknown runner `{spec}` (base runner `{base_id}` not found)"))?;
    Ok((configured, parsed.options))
}

fn resolve_configured_program_path(command: &mut [String]) {
    let Some(program) = command.first_mut() else {
        return;
    };
    if program == "~" || program.starts_with("~/") || program.contains("$HOME") {
        *program = crate::paths::expand_home(program);
    }
}

/// make runner-owned compaction explicit in the selected native harness. Claude maps its threshold
/// through environment variables; Codex accepts a direct token limit, so the threshold stays exact.
pub(crate) fn resolve_compact_at(
    flag: Option<u64>,
    agent: Option<u64>,
    runner: Option<u64>,
    global: Option<u64>,
) -> Result<Option<u64>> {
    let limit = flag.or(agent).or(runner).or(global);
    if limit == Some(0) {
        bail!("compact_at must be greater than zero");
    }
    Ok(limit)
}

pub(crate) fn compaction_support(adapter: &str) -> String {
    match adapter {
        "claude" => "CLAUDE_CODE_AUTO_COMPACT_WINDOW (next resume or respawn)".to_string(),
        "codex" => "model_auto_compact_token_limit (next resume or respawn)".to_string(),
        _ => format!("no native token limit for {adapter}"),
    }
}

fn apply_compact_at(
    command: &mut Vec<String>,
    env: &mut BTreeMap<String, String>,
    adapter: &str,
    compact_at: Option<u64>,
    compaction: Option<&crate::config_engine::RunnerCompactionSetting>,
) -> Result<String> {
    let support = compaction_support(adapter);
    let Some(limit) = compact_at else {
        return Ok(support);
    };
    match adapter {
        "claude" => {
            if let Some(compaction) = compaction {
                apply_claude_compaction_env(env, compaction)?;
            } else {
                env.insert(
                    crate::session::CLAUDE_AUTO_COMPACT_WINDOW_ENV.to_string(),
                    limit.to_string(),
                );
            }
        }
        "codex" => {
            if let Some(compaction) = compaction {
                command.push("-c".to_string());
                command.push(format!(
                    "model_context_window={}",
                    compaction.context_window
                ));
            }
            command.push("-c".to_string());
            command.push(format!("model_auto_compact_token_limit={}", limit));
            command.push("-c".to_string());
            command.push("model_auto_compact_token_limit_scope=\"total\"".to_string());
        }
        _ => {}
    }
    Ok(support)
}

/// Claude Code takes one number here: the auto-compact window in tokens. it holds back a fixed buffer
/// at the top of that window, so compaction fires shortly before `compact_at` fills. pinning the window
/// keeps the runner independent from the per-machine `autoCompactWindow` setting.
fn apply_claude_compaction_env(
    env: &mut BTreeMap<String, String>,
    compaction: &crate::config_engine::RunnerCompactionSetting,
) -> Result<()> {
    compaction.validate().map_err(anyhow::Error::msg)?;
    env.insert(
        crate::session::CLAUDE_MAX_CONTEXT_ENV.to_string(),
        compaction.context_window.to_string(),
    );
    env.insert(
        crate::session::CLAUDE_AUTO_COMPACT_WINDOW_ENV.to_string(),
        compaction.compact_at.to_string(),
    );
    Ok(())
}

pub(crate) fn resolve_launch_env(
    agent: &str,
    env: &BTreeMap<String, String>,
    mode: LaunchResolutionMode,
) -> Result<BTreeMap<String, String>> {
    env.iter()
        .map(|(key, value)| {
            // a read-only preview never runs the command, so selection can still weigh a runner whose key comes
            // from one.
            if mode == LaunchResolutionMode::Preview && value.starts_with('!') {
                return Ok((key.clone(), "<resolved at launch>".to_string()));
            }
            crate::commands::resume::resolve_env_value_checked(value)
                .map(|resolved| (key.clone(), resolved))
                .with_context(|| {
                    format!("launch agent `{agent}` environment variable `{key}` failed")
                })
        })
        .collect()
}

fn ensure_required_env_available(
    owner: &str,
    required_environment: &[String],
    env: &BTreeMap<String, String>,
    mode: LaunchResolutionMode,
) -> Result<()> {
    for key in required_environment {
        let raw = env.get(key);
        if mode == LaunchResolutionMode::Preview && raw.is_some_and(|value| value.starts_with('!'))
        {
            continue;
        }
        let available = raw
            .and_then(|value| crate::commands::resume::resolve_env_value(value))
            .is_some_and(|value| !value.trim().is_empty());
        if !available {
            bail!(
                "{owner} requires machine-local environment `{key}`, but this machine has no usable value configured"
            );
        }
    }
    Ok(())
}

fn ensure_runner_sign_in(
    runner_id: &str,
    harness: &crate::config_engine::ResolvedRunnerHarness,
    account: Option<&LaunchAccountMetadata>,
    snapshot: &EffectiveConfigSnapshot,
    model: Option<&str>,
    allow_paused: bool,
) -> Result<()> {
    if let Some(reason) = snapshot.machine_excludes_adapter(&harness.adapter) {
        bail!("runner `{runner_id}`: {reason}");
    }
    if !allow_paused && let Some(sign_in) = &harness.sign_in {
        check_sign_in_declaration(
            &format!("runner `{runner_id}`"),
            sign_in,
            account.and_then(|a| a.home.as_deref()),
        )?;
    }
    // a harness without account routing runs on the machine's one login, so its quota refusal is the
    // only thing keeping a launch off a login that will refuse the first turn. a person launch tries anyway;
    // a missing sign-in above still refuses.
    if !allow_paused
        && account.is_none()
        && !snapshot.runner_brings_credential(runner_id)
        && let Some(reason) =
            crate::accounts::unrouted_login_refusal(Some(snapshot), &harness.adapter, model)
    {
        bail!("runner `{runner_id}`: {reason}");
    }

    if !allow_paused && let Some(account) = account {
        ensure_account_sign_in(snapshot, account)?;
    }
    Ok(())
}

pub(crate) fn ensure_account_sign_in(
    snapshot: &EffectiveConfigSnapshot,
    account_meta: &LaunchAccountMetadata,
) -> Result<()> {
    let account_sign_in = snapshot
        .engine
        .as_ref()
        .and_then(|e| e.value.accounts.providers.get(&account_meta.provider))
        .and_then(|provider| {
            account_meta
                .name
                .as_deref()
                .and_then(|name| provider.accounts.get(name))
                .and_then(|acc| acc.sign_in.as_ref())
                .or(provider.sign_in.as_ref())
        });
    if let Some(sign_in) = account_sign_in {
        let account_name = account_meta.name.as_deref().unwrap_or("default");
        check_sign_in_declaration(
            &format!("{} account `{account_name}`", account_meta.provider),
            sign_in,
            account_meta.home.as_deref(),
        )?;
    }
    Ok(())
}

fn check_sign_in_declaration(
    owner_label: &str,
    sign_in: &crate::config_engine::RunnerSignIn,
    account_home: Option<&str>,
) -> Result<()> {
    for path in sign_in.all_paths() {
        let raw_str = path.to_string_lossy();
        let resolved = if raw_str == "~" || raw_str.starts_with("~/") || raw_str.contains("$HOME") {
            PathBuf::from(crate::paths::expand_home(&raw_str))
        } else if path.is_relative() {
            if let Some(home) = account_home {
                Path::new(home).join(&path)
            } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                home.join(&path)
            } else {
                PathBuf::from(crate::paths::expand_home(&raw_str))
            }
        } else {
            path.clone()
        };

        if !resolved.exists() {
            let display_path = resolved.display();
            if let Some(cmd) = &sign_in.command {
                bail!(
                    "{owner_label} is not signed in on this machine (`{display_path}` is missing); sign in with `{cmd}`"
                );
            } else {
                bail!(
                    "{owner_label} is not signed in on this machine (`{display_path}` is missing); sign in before launching"
                );
            }
        }
    }
    Ok(())
}

/// one candidate [`select_available_runner`] passed over, with the resolved account (when compilation
/// got that far) and the reason it was skipped, so a launch refusal shows every candidate and why it lost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RunnerSkip {
    pub runner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub reason: String,
}

impl std::fmt::Display for RunnerSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.runner)?;
        if let Some(account) = &self.account {
            write!(f, " ({account})")?;
        }
        write!(f, ": {}", self.reason)
    }
}

pub(crate) struct RunnerSelection {
    pub runner: Option<String>,
    pub skipped: Vec<RunnerSkip>,
    pub report: Option<crate::model_selection::SelectionReport>,
}

#[derive(Default)]
pub(crate) struct SelectionTrace {
    pub skipped: Vec<RunnerSkip>,
    pub report: Option<crate::model_selection::SelectionReport>,
}

impl RunnerSelection {
    pub(crate) fn into_trace(self) -> SelectionTrace {
        SelectionTrace {
            skipped: self.skipped,
            report: self.report,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RunnerSet<'a> {
    pub name: Option<&'a str>,
    pub runners: &'a [String],
    /// take the first available runner instead of drawing one.
    pub ordered: bool,
}

impl<'a> RunnerSet<'a> {
    pub(crate) fn one(runner: &'a String) -> Self {
        Self {
            name: None,
            runners: std::slice::from_ref(runner),
            ordered: true,
        }
    }
}

fn selected_model_choice<'a>(
    schemas: &'a BTreeMap<String, crate::config_engine::RunnerOptionSchema>,
    options: &BTreeMap<String, OptionValue>,
) -> Option<&'a crate::config_engine::RunnerOptionChoice> {
    let model = options.get("model")?;
    schemas
        .get("model")?
        .values
        .iter()
        .find(|choice| &choice.value == model)
}

/// the catalog entry of the model a compiled launch runs.
fn planned_model<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    plan: &LaunchPlan,
) -> Option<&'a crate::config_engine::RunnerOptionChoice> {
    let configured = snapshot.runners.get(plan.runner.as_ref()?)?;
    selected_model_choice(&configured.value.options, &plan.options)
}

/// renders `skipped` as the tail of a launch refusal (`: runner: reason; …`), or an explanatory line
/// when there were no candidates at all.
pub(crate) fn format_runner_skips(skipped: &[RunnerSkip]) -> String {
    if skipped.is_empty() {
        return ": no candidate runners were configured for this group".to_string();
    }
    let cells = skipped.iter().map(ToString::to_string).collect::<Vec<_>>();
    format!(": {}", cells.join("; "))
}

fn one_line_error(error: &anyhow::Error) -> String {
    const LIMIT: usize = 240;
    let text: String = format!("{error:#}")
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > LIMIT {
        format!("{}…", text.chars().take(LIMIT).collect::<String>())
    } else {
        text
    }
}

fn skip_account_cell(account: &LaunchAccountMetadata) -> String {
    match &account.name {
        Some(name) => format!(
            "{} account `{name}` ({})",
            account.provider,
            account.status_at_start.as_str()
        ),
        None => format!(
            "{} account ({})",
            account.provider,
            account.status_at_start.as_str()
        ),
    }
}

struct Evaluated {
    runner: String,
    provider: String,
    pace: crate::accounts::PoolPace,
    prefer: f64,
    refusal: Option<RunnerSkip>,
}

struct Stage<'a> {
    group: RunnerSet<'a>,
    fallback: bool,
    paused: bool,
    evaluated: Vec<Evaluated>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunnerSelectDecision {
    runner: Option<String>,
    #[serde(default)]
    fallback: bool,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    odds_percent: f64,
    #[serde(default)]
    odds: Vec<(String, f64)>,
}

pub(crate) fn agent_group_name(definition: &crate::config_engine::AgentDefinition) -> Option<&str> {
    (definition.runner.is_none() && definition.runners.is_empty())
        .then_some(definition.group.as_deref())
        .flatten()
}

/// compile the preferred runners and the operator's fallback group, with usable accounts and, for a
/// person launch, with paused accounts too, then pick one runner. the launch decide command picks when
/// there is a choice; otherwise the first available candidate wins. a paused or signed-out account never
/// refuses a person launch whose runner otherwise compiles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn select_runner_with_fallback(
    snapshot: &EffectiveConfigSnapshot,
    preferred: RunnerSet<'_>,
    fallback_group: Option<&str>,
    agent: Option<&crate::config_engine::Sourced<AgentRecord>>,
    overrides: LaunchOverrides<'_>,
    cwd: Option<&Path>,
    account_request: &LaunchAccountRequest,
) -> Result<RunnerSelection> {
    let fallback = fallback_group
        .map(|name| {
            snapshot
                .engine
                .as_ref()
                .and_then(|engine| engine.value.runner_groups.get(name))
                .with_context(|| format!("unknown runner group `{name}`"))
                .map(|group| RunnerSet {
                    name: Some(name),
                    runners: &group.runners,
                    ordered: group.ordered,
                })
        })
        .transpose()?;
    let modes: &[bool] = if overrides.allow_paused {
        &[false, true]
    } else {
        &[false]
    };
    let mut stages = Vec::new();
    for &paused in modes {
        let mode = LaunchOverrides {
            allow_paused: paused,
            ..overrides
        };
        stages.push(Stage {
            group: preferred,
            fallback: false,
            paused,
            evaluated: evaluate_runners(snapshot, preferred, agent, mode, cwd, account_request)?,
        });
        if let Some(group) = fallback {
            let mut mode = mode;
            if let Some(policy) = mode.model_policy.as_mut() {
                policy.via_named_agent = false;
            }
            stages.push(Stage {
                group,
                fallback: true,
                paused,
                evaluated: evaluate_runners(snapshot, group, agent, mode, cwd, account_request)?,
            });
        }
    }
    choose_runner(snapshot, &stages, agent, overrides, cwd)
}

pub(crate) fn select_available_runner(
    snapshot: &EffectiveConfigSnapshot,
    group: RunnerSet<'_>,
    agent: Option<&crate::config_engine::Sourced<AgentRecord>>,
    overrides: LaunchOverrides<'_>,
    cwd: Option<&Path>,
    account_request: &LaunchAccountRequest,
) -> Result<RunnerSelection> {
    let stage = Stage {
        group,
        fallback: false,
        paused: false,
        evaluated: evaluate_runners(snapshot, group, agent, overrides, cwd, account_request)?,
    };
    choose_runner(snapshot, &[stage], agent, overrides, cwd)
}

fn choose_runner(
    snapshot: &EffectiveConfigSnapshot,
    stages: &[Stage<'_>],
    agent: Option<&crate::config_engine::Sourced<AgentRecord>>,
    overrides: LaunchOverrides<'_>,
    cwd: Option<&Path>,
) -> Result<RunnerSelection> {
    fn eligible<'s>(stage: &'s Stage<'_>) -> Vec<&'s str> {
        stage
            .evaluated
            .iter()
            .filter(|candidate| candidate.refusal.is_none())
            .map(|candidate| candidate.runner.as_str())
            .collect()
    }
    let choices: std::collections::BTreeSet<&str> = stages.iter().flat_map(eligible).collect();
    let first = stages
        .iter()
        .enumerate()
        .find_map(|(index, stage)| Some((index, eligible(stage).first()?.to_string())));
    let draws = choices.len() > 1
        && first
            .as_ref()
            .is_some_and(|(index, _)| !stages[*index].group.ordered);
    let chosen = if draws {
        let decision = decide_runner(stages, overrides)?;
        let runner = decision
            .runner
            .context("runner selection must pick one of the eligible runners")?;
        let index = stages
            .iter()
            .position(|stage| {
                stage.fallback == decision.fallback
                    && stage.paused == decision.paused
                    && eligible(stage).contains(&runner.as_str())
            })
            .with_context(|| {
                format!("runner selection picked `{runner}`, which is not an eligible candidate")
            })?;
        Some((index, runner, decision.odds_percent, decision.odds))
    } else {
        first.map(|(index, runner)| (index, runner.clone(), 100.0, vec![(runner, 100.0)]))
    };
    let Some((index, runner, odds_percent, odds)) = chosen else {
        let paused = stages.last().is_some_and(|stage| stage.paused);
        return Ok(RunnerSelection {
            runner: None,
            skipped: stages
                .iter()
                .filter(|stage| stage.paused == paused)
                .flat_map(|stage| stage.evaluated.iter().filter_map(|c| c.refusal.clone()))
                .collect(),
            report: None,
        });
    };
    let stage = &stages[index];
    let preferred_skips: Vec<RunnerSkip> = stages
        .iter()
        .filter(|other| !other.fallback && other.paused == stage.paused)
        .flat_map(|other| other.evaluated.iter().filter_map(|c| c.refusal.clone()))
        .collect();
    let mut skipped = preferred_skips.clone();
    if stage.fallback {
        skipped.extend(stage.evaluated.iter().filter_map(|c| c.refusal.clone()));
    }
    let mut pace: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for candidate in stage.evaluated.iter().filter(|c| c.refusal.is_none()) {
        if !seen.contains(&candidate.provider.as_str()) {
            seen.push(&candidate.provider);
            pace.push(crate::model_selection::pace_cell(
                &candidate.provider,
                candidate.pace,
            ));
        }
    }
    let hints = overrides.selection.cloned().unwrap_or_default();
    let repo = crate::model_selection::classify_repo(
        cwd.and_then(crate::git::origin_url).as_deref(),
        snapshot
            .engine
            .as_ref()
            .map_or(&[][..], |engine| &engine.value.contributor_repos),
    );
    let report = crate::model_selection::SelectionReport {
        group: stage
            .group
            .name
            .or_else(|| agent.map(|agent| agent.qualified_id.as_str()))
            .unwrap_or("runners")
            .to_string(),
        runner: runner.clone(),
        fallback_from: if stage.fallback {
            preferred_skips
                .into_iter()
                .map(|skip| (skip.runner, skip.reason))
                .collect()
        } else {
            Vec::new()
        },
        tier: 0,
        odds_percent,
        repo: crate::model_selection::repo_summary(&hints, &repo),
        hints,
        pace,
        odds,
    };
    Ok(RunnerSelection {
        runner: Some(runner),
        skipped,
        report: Some(report),
    })
}

fn decide_runner(
    stages: &[Stage<'_>],
    overrides: LaunchOverrides<'_>,
) -> Result<RunnerSelectDecision> {
    #[derive(Serialize)]
    struct Candidate<'a> {
        runner: &'a str,
        fallback: bool,
        provider: &'a str,
        pace: crate::accounts::PoolPace,
        prefer: f64,
        refusal: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        paused_refusal: Option<Option<&'a str>>,
    }
    #[derive(Serialize)]
    struct Request<'a> {
        operation: &'static str,
        likeliest: bool,
        person: bool,
        candidates: Vec<Candidate<'a>>,
    }
    let person = stages.iter().any(|stage| stage.paused);
    let mut candidates = Vec::new();
    for stage in stages.iter().filter(|stage| !stage.paused || !person) {
        let paused = stages
            .iter()
            .find(|other| other.paused && other.fallback == stage.fallback && person);
        for (index, candidate) in stage.evaluated.iter().enumerate() {
            candidates.push(Candidate {
                runner: &candidate.runner,
                fallback: stage.fallback,
                provider: &candidate.provider,
                pace: candidate.pace,
                prefer: candidate.prefer,
                refusal: candidate.refusal.as_ref().map(|skip| skip.reason.as_str()),
                paused_refusal: paused.map(|paused| {
                    paused.evaluated[index]
                        .refusal
                        .as_ref()
                        .map(|skip| skip.reason.as_str())
                }),
            });
        }
    }
    let request = Request {
        operation: "runner_select",
        likeliest: overrides.likeliest,
        person,
        candidates,
    };
    crate::policy_command::decide("runner-select", &serde_json::json!({}), &request)
        .context("runner selection")
}

fn evaluate_runners(
    snapshot: &EffectiveConfigSnapshot,
    group: RunnerSet<'_>,
    agent: Option<&crate::config_engine::Sourced<AgentRecord>>,
    overrides: LaunchOverrides<'_>,
    cwd: Option<&Path>,
    account_request: &LaunchAccountRequest,
) -> Result<Vec<Evaluated>> {
    let runner_group_name = group.name;
    let exclusions = if overrides.person {
        Vec::new()
    } else {
        crate::policy::load_group_exclusions_for(
            snapshot
                .project_root
                .as_deref()
                .unwrap_or(&snapshot.global_root),
        )?
    };
    let hints = overrides.selection.cloned().unwrap_or_default();
    let mut paces: BTreeMap<String, crate::accounts::PoolPace> = BTreeMap::new();
    let mut compiled: Vec<(&String, Result<LaunchPlan>)> = Vec::new();
    let mut homes: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for runner in group.runners {
        if !snapshot.runners.contains_key(runner)
            && crate::launch_shorthand::resolve_runner_spec(runner, snapshot).is_err()
        {
            bail!("unknown runner `{runner}` in configured runner group");
        }
        let result = compile_from_config_with_context(
            snapshot,
            LaunchCompileRequest {
                runner: Some(runner),
                agent,
                client_command: Vec::new(),
                overrides: LaunchOverrides {
                    skip_prepare_home: true,
                    runner_group: runner_group_name.is_some(),
                    ..overrides
                },
                cwd,
                account_request,
                commit_round_robin: false,
            },
        );
        if let Ok(plan) = &result
            && !overrides.allow_paused
            && let Some(account) = plan.account.as_ref()
            && let Some(home) = account.home.as_deref()
        {
            homes
                .entry(account.provider.clone())
                .or_default()
                .push(PathBuf::from(home));
        }
        compiled.push((runner, result));
    }
    for (provider, homes) in &homes {
        let refs: Vec<&Path> = homes.iter().map(PathBuf::as_path).collect();
        let _ = crate::scripts::harness_signed_in_batch(provider, &refs, None);
    }
    let mut evaluated = Vec::with_capacity(compiled.len());
    for (runner, plan_result) in compiled {
        let plan = match plan_result {
            Ok(plan) => plan,
            Err(error) => {
                evaluated.push(Evaluated {
                    runner: runner.clone(),
                    provider: runner.clone(),
                    pace: crate::accounts::PoolPace::Unmeasured,
                    prefer: 1.0,
                    refusal: Some(RunnerSkip {
                        runner: runner.clone(),
                        account: None,
                        reason: one_line_error(&error),
                    }),
                });
                continue;
            }
        };
        let refusal = plan_refusal(
            snapshot,
            runner,
            &plan,
            overrides,
            &hints,
            &exclusions,
            runner_group_name,
        );
        let (provider, pace) = match plan
            .account
            .as_ref()
            .and_then(|account| AccountProvider::parse(&account.provider).ok())
        {
            Some(provider) => {
                let label = provider.as_str().to_string();
                let pace = *paces
                    .entry(label.clone())
                    .or_insert_with(|| crate::accounts::pool_pace_now(snapshot, &provider));
                (label, pace)
            }
            None => (
                plan.provider.clone().unwrap_or_else(|| runner.clone()),
                crate::accounts::PoolPace::Unmeasured,
            ),
        };
        evaluated.push(Evaluated {
            runner: runner.clone(),
            provider,
            pace,
            prefer: planned_model(snapshot, &plan)
                .and_then(|model| model.prefer)
                .map_or(1.0, f64::from),
            refusal,
        });
    }
    Ok(evaluated)
}

#[allow(clippy::too_many_arguments)]
fn plan_refusal(
    snapshot: &EffectiveConfigSnapshot,
    runner: &String,
    plan: &LaunchPlan,
    overrides: LaunchOverrides<'_>,
    hints: &crate::model_selection::SelectionHints,
    exclusions: &[crate::policy::GroupModelRule],
    runner_group_name: Option<&str>,
) -> Option<RunnerSkip> {
    if overrides
        .required_harness
        .is_some_and(|required| plan.harness(snapshot) != Some(required))
    {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: None,
            reason: "automatic recovery retains the session harness".to_string(),
        });
    }
    if overrides.execution_target && !crate::pty::supports_execution_shell_hook(&plan.command) {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: None,
            reason: "execution targets require a runner with a shell hook".to_string(),
        });
    }
    if let Some(reason) = plan
        .runner
        .as_deref()
        .filter(|_| !cfg!(test))
        .and_then(|id| crate::agents::runner_binary_refusal(snapshot, id, runner, &plan.options))
    {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: None,
            reason,
        });
    }
    if let Some(reason) = hints.model_refusal(planned_model(snapshot, plan)) {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: None,
            reason,
        });
    }
    let mut models = launch_identity_candidates(&plan.env, std::slice::from_ref(runner));
    if let Some(OptionValue::String(model)) = plan.options.get("model") {
        models.push(model.clone());
    }
    if let Some(model) = model_from_command(&plan.command) {
        models.push(model);
    }
    if let Some(definition) = snapshot.runners.get(runner) {
        if let Some(OptionValue::String(model)) = definition.value.defaults.get("model") {
            models.push(model.clone());
        }
        if let Some(model) = model_from_command(&definition.value.command) {
            models.push(model);
        }
    }
    if let Some(reason) =
        crate::policy::group_exclusion_reason(exclusions, runner_group_name, &models)
    {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: plan.account.as_ref().map(skip_account_cell),
            reason: reason.to_string(),
        });
    }
    if let Some(reason) = plan
        .env
        .get("OPENCODE_CONFIG_CONTENT")
        .and_then(|config| crate::activity::opencode_launch_blocker(config))
    {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: plan.account.as_ref().map(skip_account_cell),
            reason,
        });
    }
    // the account's harness says whether its home can launch: a launch without a login there dies before
    // its first turn. when no account is configured yet, check the provider's default home so catalog
    // ranking prefers signed-in providers.
    if !overrides.allow_paused {
        let sign_in_check = if let Some(account) = plan.account.as_ref() {
            account
                .home
                .as_deref()
                .map(|home| (account.provider.as_str(), Some(Path::new(home))))
        } else if !cfg!(test) {
            snapshot
                .runners
                .get(runner)
                .and_then(|configured| configured.value.account_provider.as_deref())
                .map(|provider| (provider, None))
        } else {
            None
        };
        if let Some((provider, home)) = sign_in_check
            && let Some(reason) = crate::accounts::harness_sign_in_refusal(provider, home)
        {
            return Some(RunnerSkip {
                runner: runner.clone(),
                account: plan.account.as_ref().map(skip_account_cell),
                reason,
            });
        }
    }
    // a paid API runner has no account pool; its empty balance is held on the runner.
    // a person launch tries anyway and lets the provider decide.
    if !overrides.allow_paused
        && plan.account.is_none()
        && let Some(message) = crate::accounts::runner_quota_refusal(runner)
    {
        return Some(RunnerSkip {
            runner: runner.clone(),
            account: None,
            reason: format!("quota refused: {message}"),
        });
    }
    plan_capacity_refusal(plan, overrides.allow_paused).map(|reason| RunnerSkip {
        runner: runner.clone(),
        account: plan.account.as_ref().map(skip_account_cell),
        reason,
    })
}

/// why `plan` cannot serve a launch, or `None` when it has capacity. the refusal text joins the skip
/// list of a "no available runner" error, so it states the cause without repeating the runner/account
/// cell it hangs under. a person launch leaves account and quota refusals out of admission and lets the
/// harness show its own sign-in or quota state.
pub(crate) fn plan_capacity_refusal(plan: &LaunchPlan, allow_paused: bool) -> Option<String> {
    let account = plan.account.as_ref()?;
    if account.status_at_start.is_unusable() && !allow_paused {
        return Some(account.status_at_start.describe().to_string());
    }
    if allow_paused {
        return None;
    }
    let (provider, name, model) = (
        crate::accounts::AccountProvider::parse(&account.provider).ok()?,
        account.name.as_deref()?,
        model_from_command(&plan.command)?,
    );
    match crate::accounts::model_week_remaining(&provider, name, &model) {
        Some(remaining) if remaining <= 0.0 => {
            Some(format!("model `{model}` weekly window is spent"))
        }
        _ => None,
    }
}

pub(crate) fn model_from_command(command: &[String]) -> Option<String> {
    model_from_args(
        Harness::detect(command),
        command.get(1..).unwrap_or_default(),
    )
}

fn model_from_args(harness: Harness, args: &[String]) -> Option<String> {
    let mut model = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let mut value = None;
        if matches!(arg, "--model" | "-m") {
            value = args.next();
        } else if let Some(inline) = arg.strip_prefix("--model=") {
            value = Some(inline);
        } else if harness == Harness::Codex && matches!(arg, "-c" | "--config") {
            value = args.next().and_then(config_model_override);
        } else if harness == Harness::Codex
            && let Some(config) = arg.strip_prefix("--config=")
        {
            value = config_model_override(config);
        } else if harness == Harness::Codex
            && let Some(config) = arg.strip_prefix("-c").filter(|config| !config.is_empty())
        {
            value = config_model_override(config);
        }
        if let Some(value) = value
            .map(clean_model_value)
            .filter(|value| !value.is_empty())
        {
            model = Some(value.to_string());
        }
    }
    model
}

fn config_model_override(config: &str) -> Option<&str> {
    let (key, value) = config.split_once('=')?;
    (key.trim() == "model").then_some(value)
}

fn clean_model_value(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

fn claude_fallback_model(command: &[String]) -> Option<String> {
    let mut model = None;
    let mut index = 1;
    while index < command.len() {
        let arg = &command[index];
        if arg == "--" {
            break;
        }
        let mut value = None;
        if arg == "--fallback-model" {
            index += 1;
            value = command.get(index).map(String::as_str);
        } else if let Some(inline) = arg.strip_prefix("--fallback-model=") {
            value = Some(inline);
        }
        if let Some(value) = value
            .map(clean_model_value)
            .filter(|value| !value.is_empty())
        {
            model = Some(value.to_string());
        }
        index += 1;
    }
    model
}

pub(crate) fn configured_harness_model(
    harness: Harness,
    env: &BTreeMap<String, String>,
    account: Option<&LaunchAccountMetadata>,
) -> Option<String> {
    let account_home = |provider: &str| {
        account
            .filter(|account| account.provider == provider)
            .and_then(|account| account.home.as_deref())
    };
    match harness {
        Harness::Claude => {
            if let Some(model) = env
                .get("ANTHROPIC_MODEL")
                .map(String::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                return Some(model.to_string());
            }
            let home = env
                .get("CLAUDE_CONFIG_DIR")
                .map(String::as_str)
                .map(str::trim)
                .filter(|home| !home.is_empty())
                .or_else(|| account_home("claude"))?;
            let home = crate::paths::expand_home(home);
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(Path::new(&home).join("settings.json")).ok()?)
                    .ok()?;
            let model = value
                .get("env")
                .and_then(|env| env.get("ANTHROPIC_MODEL"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("model").and_then(serde_json::Value::as_str))?
                .trim();
            (!model.is_empty()).then(|| model.to_string())
        }
        Harness::Codex => {
            let home = env
                .get("CODEX_HOME")
                .map(String::as_str)
                .map(str::trim)
                .filter(|home| !home.is_empty())
                .or_else(|| account_home("codex"))?;
            let home = crate::paths::expand_home(home);
            let value: toml::Value = fs::read_to_string(Path::new(&home).join("config.toml"))
                .ok()?
                .parse()
                .ok()?;
            let model = value.get("model").and_then(toml::Value::as_str)?.trim();
            (!model.is_empty()).then(|| model.to_string())
        }
        Harness::OpenCode => env
            .get("OPENCODE_CONFIG_CONTENT")
            .and_then(|raw| opencode_model_from_config_content(raw)),
        _ => None,
    }
}

pub(crate) fn opencode_model_from_config_content(content: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    let model = value
        .get("model")
        .and_then(serde_json::Value::as_str)?
        .trim();
    (!model.is_empty()).then(|| model.to_string())
}

pub(crate) fn effective_claude_model(
    env: &BTreeMap<String, String>,
    harness_model: &str,
) -> Option<String> {
    let Some(base_url) = env
        .get("ANTHROPIC_BASE_URL")
        .map(String::as_str)
        .map(str::trim)
        .filter(|base_url| !base_url.is_empty())
    else {
        return Some(harness_model.to_string());
    };
    if crate::session::is_anthropic_base_url(base_url) {
        return Some(harness_model.to_string());
    }

    let configured = [
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    ]
    .into_iter()
    .filter_map(|key| env.get(key))
    .map(String::as_str)
    .map(str::trim)
    .filter(|model| !model.is_empty())
    .collect::<std::collections::BTreeSet<_>>();
    if configured.contains(harness_model) {
        return Some(harness_model.to_string());
    }

    let requested = harness_model.to_ascii_lowercase();
    if let Some(model) = ["OPUS", "SONNET", "HAIKU"]
        .into_iter()
        .find(|family| requested.contains(&family.to_ascii_lowercase()))
        .and_then(|family| env.get(&format!("ANTHROPIC_DEFAULT_{family}_MODEL")))
        .map(String::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        return Some(model.to_string());
    }

    (configured.len() == 1).then(|| configured.into_iter().next().unwrap().to_string())
}

pub(crate) fn effective_serving_models(
    command: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    if command.is_empty()
        && env
            .get("TM_RUNNER_EXECUTION")
            .is_some_and(|value| value.starts_with("embedded:"))
    {
        let raw = env
            .get("TM_RUNNER_OPTIONS")
            .context("embedded runner has no typed option payload")?;
        let options: BTreeMap<String, OptionValue> =
            serde_json::from_str(raw).context("parse embedded runner options")?;
        let model = options
            .get("model")
            .and_then(|value| match value {
                OptionValue::String(value) => Some(value.trim()),
                OptionValue::Boolean(_) => None,
            })
            .filter(|value| !value.is_empty())
            .context("embedded runner has no effective `model` option")?;
        return Ok(vec![model.to_string()]);
    }
    if command
        .first()
        .is_some_and(|head| Path::new(head).file_name().and_then(|n| n.to_str()) == Some("env"))
    {
        let mut env = env.clone();
        let mut rest = &command[1..];
        while let Some(arg) = rest.first() {
            if arg == "--" {
                rest = &rest[1..];
                break;
            } else if matches!(arg.as_str(), "-u" | "--unset") {
                if let Some(name) = rest.get(1) {
                    env.remove(name);
                }
                rest = rest.get(2..).unwrap_or_default();
            } else if matches!(arg.as_str(), "-i" | "--ignore-environment" | "-") {
                env.clear();
                rest = &rest[1..];
            } else if let Some((name, value)) = arg.split_once('=')
                && !name.is_empty()
                && !name.starts_with('-')
            {
                env.insert(name.to_string(), value.to_string());
                rest = &rest[1..];
            } else if arg.starts_with('-') {
                bail!("cannot resolve the effective model through `env` option `{arg}`");
            } else {
                break;
            }
        }
        return effective_serving_models(rest, &env);
    }
    if command.is_empty() {
        bail!("cannot resolve the effective model for an empty command");
    }
    let harness = Harness::detect(command);
    if matches!(harness, Harness::Shell | Harness::Other) {
        return Ok(Vec::new());
    }
    let command_model = model_from_command(command);
    if harness == Harness::Codex
        && command_model.is_none()
        && command
            .iter()
            .skip(1)
            .any(|arg| matches!(arg.as_str(), "-p" | "--profile") || arg.starts_with("--profile="))
    {
        bail!("cannot resolve the Codex model selected through `--profile`");
    }
    let harness_model = command_model
        .or_else(|| {
            (harness == Harness::Claude)
                .then(|| env.get("ANTHROPIC_MODEL"))
                .flatten()
                .map(String::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            (harness == Harness::OpenCode)
                .then(|| {
                    env.get("OPENCODE_CONFIG_CONTENT")
                        .and_then(|raw| opencode_model_from_config_content(raw))
                })
                .flatten()
        });
    if harness == Harness::Claude && harness_model.is_none() {
        let base_url = env
            .get("ANTHROPIC_BASE_URL")
            .map(String::as_str)
            .map(str::trim)
            .filter(|base_url| !base_url.is_empty());
        if base_url.is_some_and(|base_url| !crate::session::is_anthropic_base_url(base_url)) {
            let configured = [
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            ]
            .into_iter()
            .filter_map(|key| env.get(key))
            .map(String::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .collect::<std::collections::BTreeSet<_>>();
            if configured.len() == 1 {
                return Ok(vec![configured.into_iter().next().unwrap().to_string()]);
            }
        }
    }
    let harness_model = harness_model.ok_or_else(|| {
        anyhow::anyhow!(
            "cannot resolve the effective model for the `{}` harness from an explicit command or environment selector",
            harness.as_str()
        )
    })?;
    let mut harness_models = vec![harness_model];
    if harness == Harness::Claude {
        harness_models.extend(claude_fallback_model(command));
        return harness_models
            .into_iter()
            .map(|model| {
                effective_claude_model(env, &model).ok_or_else(|| {
                    anyhow::anyhow!(
                        "cannot resolve the effective model for redirected Claude harness model `{model}`"
                    )
                })
            })
            .collect();
    }
    Ok(harness_models)
}

pub(crate) fn enforce_blocked_models(
    rules: &[crate::policy::BlockedModelRule],
    command: &[String],
    env: &BTreeMap<String, String>,
    human: bool,
) -> Result<()> {
    enforce_blocked_models_with_extra(rules, command, env, &[], human)
}

pub(crate) fn enforce_blocked_models_with_extra(
    rules: &[crate::policy::BlockedModelRule],
    command: &[String],
    env: &BTreeMap<String, String>,
    extra: &[String],
    human: bool,
) -> Result<()> {
    if rules.is_empty() || human {
        return Ok(());
    }
    crate::policy::validate_blocked_model_rules(rules)?;
    let rules = rules.iter().collect::<Vec<_>>();
    if rules.is_empty() {
        return Ok(());
    }
    let extras = launch_identity_candidates(env, extra);
    let models = match effective_serving_models(command, env) {
        Ok(mut models) => {
            models.extend(option_launch_model(env));
            if models.is_empty() {
                models = extras;
            }
            models
        }
        Err(error) if extras.is_empty() => {
            let configured = rules
                .iter()
                .map(|rule| format!("`{}` (use {})", rule.name, rule.use_instead))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error).with_context(|| {
                format!(
                    "spawn blocked because policy runner.blocked_models rules {configured} are configured and the effective model is unknown"
                )
            });
        }
        Err(_) => extras,
    };
    if models.is_empty() {
        return Ok(());
    }
    for model in models {
        for rule in &rules {
            let matcher = regex::Regex::new(&rule.model_regex).with_context(|| {
                format!(
                    "blocked model rule `{}` has invalid model_regex `{}`",
                    rule.name, rule.model_regex
                )
            })?;
            if matcher.is_match(&model) {
                let reason = rule
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default();
                bail!(
                    "spawn blocked by policy runner.blocked_models rule `{}`: use {} instead; effective model `{model}`{reason}",
                    rule.name,
                    rule.use_instead
                );
            }
        }
    }
    Ok(())
}

fn option_launch_model(env: &BTreeMap<String, String>) -> Option<String> {
    let raw = env.get("TM_RUNNER_OPTIONS")?;
    let options = serde_json::from_str::<BTreeMap<String, OptionValue>>(raw).ok()?;
    match options.get("model") {
        Some(OptionValue::String(model)) if !model.trim().is_empty() => {
            Some(model.trim().to_string())
        }
        _ => None,
    }
}

/// runner ids and the `TM_RUNNER` transport name (`codex`) identify how a launch is configured, not
/// which model serves it. they stand in for the model only when no actual model resolved.
fn launch_identity_candidates(env: &BTreeMap<String, String>, extra: &[String]) -> Vec<String> {
    let runner = env
        .get("TM_RUNNER")
        .map(String::as_str)
        .map(str::trim)
        .filter(|runner| !runner.is_empty());
    runner
        .into_iter()
        .chain(extra.iter().map(String::as_str).map(str::trim))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// enforce xl/xxl tier admission for one effective launch: extract model candidates like blocked-model
/// enforcement (so aliases and runner ids match) plus the effective `effort`, then delegate to the
/// tier module. fails closed on an unknown model while tier rules apply.
fn enforce_tier_policy(
    policy: LaunchModelPolicy<'_>,
    command: &[String],
    env: &BTreeMap<String, String>,
    options: &BTreeMap<String, OptionValue>,
    extra: &[String],
) -> Result<()> {
    if policy.tier_rules.is_empty() || policy.human {
        return Ok(());
    }
    let applicable = policy
        .tier_rules
        .iter()
        .filter(|rule| !(rule.except_human && policy.tier_operator))
        .filter(|rule| !(rule.allow_named_agent && policy.via_named_agent))
        .filter(|rule| {
            !(rule.allow_documented_authority
                && rule.authority_sizes_above_caller.is_none()
                && policy
                    .tier_authority
                    .is_some_and(|text| !text.trim().is_empty()))
        })
        .collect::<Vec<_>>();
    if applicable.is_empty() {
        return Ok(());
    }
    let identities = launch_identity_candidates(env, extra);
    let mut extras = Vec::new();
    extras.extend(option_launch_model(env));
    if let Some(OptionValue::String(model)) = options.get("model") {
        let model = model.trim();
        if !model.is_empty() {
            extras.push(model.to_string());
        }
    }
    let effort = match options.get("effort") {
        Some(OptionValue::String(effort)) => {
            let effort = effort.trim();
            (!effort.is_empty()).then_some(effort)
        }
        _ => None,
    };
    let models = match effective_serving_models(command, env) {
        Ok(mut models) => {
            models.extend(extras);
            if models.is_empty() {
                models = identities;
            }
            models
        }
        Err(error) if extras.is_empty() && identities.is_empty() => {
            let configured = applicable
                .iter()
                .map(|rule| format!("`{}` (use {})", rule.name, rule.use_instead))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error).with_context(|| {
                format!(
                    "spawn blocked because policy runner.tier_rules rules {configured} are configured and the effective model is unknown"
                )
            });
        }
        Err(_) if extras.is_empty() => identities,
        Err(_) => extras,
    };
    if models.is_empty() {
        return Ok(());
    }
    let caller = crate::tier_admission::TierCaller {
        sizes: policy.tier_sizes,
        caller_size: policy.tier_caller_size,
    };
    let mut argv_efforts = crate::session::efforts_from_command(command).peekable();
    if argv_efforts.peek().is_none() {
        return crate::tier_admission::enforce_tier_rules(
            policy.tier_rules,
            &models,
            effort,
            policy.tier_operator,
            policy.via_named_agent,
            policy.tier_authority,
            caller,
        );
    }
    for effort in argv_efforts {
        crate::tier_admission::enforce_tier_rules(
            policy.tier_rules,
            &models,
            Some(effort),
            policy.tier_operator,
            policy.via_named_agent,
            policy.tier_authority,
            caller,
        )?;
    }
    Ok(())
}

/// enforce tier rules for an already-resolved federated launch, where the effective options ride in
/// `TM_RUNNER_OPTIONS` rather than a typed map.
pub(crate) fn enforce_tier_rules_for_resolved(
    rules: &[crate::policy::TierRule],
    caller: crate::tier_admission::TierCaller<'_>,
    command: &[String],
    env: &BTreeMap<String, String>,
    tier_operator: bool,
    tier_authority: Option<&str>,
    via_named_agent: bool,
) -> Result<()> {
    let options = env
        .get("TM_RUNNER_OPTIONS")
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, OptionValue>>(raw).ok())
        .unwrap_or_default();
    enforce_tier_policy(
        LaunchModelPolicy {
            rules: &[],
            tier_rules: rules,
            tier_sizes: caller.sizes,
            tier_caller_size: caller.caller_size,
            human: false,
            tier_operator,
            tier_authority,
            via_named_agent,
        },
        command,
        env,
        &options,
        &[],
    )
}

const RAW_EFFORT_SCALE: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn raw_effort_rank(value: &str) -> Option<usize> {
    let normalized = value.trim().to_ascii_lowercase();
    RAW_EFFORT_SCALE
        .iter()
        .position(|candidate| *candidate == normalized)
}

/// validate a legacy raw effort (`low`, `medium`, `high`, `xhigh`, `max`) against the selected runner and
/// model, keeping the exact value when supported and otherwise the nearest supported one.
fn resolve_nearest_supported_raw_effort(
    runner: &crate::config_engine::RunnerDefinition,
    base_options: &BTreeMap<String, OptionValue>,
    requested: &str,
    model_policy: Option<LaunchModelPolicy<'_>>,
) -> Option<String> {
    let schema = runner.options.get("effort")?;
    let target = requested.trim().to_ascii_lowercase();
    let target_rank = raw_effort_rank(&target)?;
    let harness = runner.resolve_harness(base_options).ok();

    let mut supported: Vec<(String, usize, bool)> = Vec::new();
    for choice in &schema.values {
        let OptionValue::String(candidate) = &choice.value else {
            continue;
        };
        let Some(rank) = raw_effort_rank(candidate.as_str()) else {
            continue;
        };
        let mut trial = base_options.clone();
        trial.insert("effort".to_string(), choice.value.clone());
        if !crate::config_engine::option_compatibility_errors(&runner.options, &trial).is_empty() {
            continue;
        }
        let mut scratch_cmd = harness
            .as_ref()
            .map(|h| h.command.clone())
            .unwrap_or_default();
        let mut scratch_env = BTreeMap::new();
        if let Some(ref h) = harness
            && apply_runner_options(
                &mut scratch_cmd,
                &mut scratch_env,
                &h.adapter,
                &trial,
                &runner.options,
            )
            .is_err()
        {
            continue;
        }
        let policy_ok = model_policy.is_none_or(|policy| {
            enforce_tier_policy(policy, &scratch_cmd, &scratch_env, &trial, &[]).is_ok()
        });
        supported.push((candidate.clone(), rank, policy_ok));
    }
    if supported.is_empty() {
        return None;
    }
    let any_policy_ok = supported.iter().any(|(_, _, ok)| *ok);
    let pool: Vec<&(String, usize, bool)> = if any_policy_ok {
        supported.iter().filter(|(_, _, ok)| *ok).collect()
    } else {
        supported.iter().collect()
    };
    if let Some((exact, _, _)) = pool
        .iter()
        .find(|(candidate, _, _)| candidate.eq_ignore_ascii_case(&target))
    {
        return Some(exact.clone());
    }
    pool.into_iter()
        .min_by_key(|(_, rank, _)| {
            let dist = rank.abs_diff(target_rank);
            (dist, *rank < target_rank)
        })
        .map(|(candidate, _, _)| candidate.clone())
}

pub(crate) fn apply_runner_options(
    command: &mut Vec<String>,
    env: &mut BTreeMap<String, String>,
    adapter: &str,
    options: &BTreeMap<String, OptionValue>,
    schemas: &BTreeMap<String, crate::config_engine::RunnerOptionSchema>,
) -> Result<()> {
    match adapter {
        "claude" => apply_claude_runner_options(command, options),
        "codex" => apply_codex_runner_options(command, options),
        "grok" => apply_grok_runner_options(command, options),
        "agy" => apply_agy_runner_options(command, options),
        "muse" => apply_muse_runner_options(
            command,
            options,
            selected_model_choice(schemas, options).is_some_and(|choice| choice.contributor),
        ),
        "fx" => apply_fx_runner_options(options),
        "opencode" => apply_opencode_runner_options(command, env, options),
        "pi" | "shell" if options.is_empty() => Ok(()),
        "pi" | "shell" => bail!("adapter `{adapter}` does not encode structured options"),
        adapter => bail!("unknown runner adapter `{adapter}`"),
    }
}

fn apply_agy_runner_options(
    command: &mut Vec<String>,
    options: &BTreeMap<String, OptionValue>,
) -> Result<()> {
    reject_unknown_options("agy", options, &["model", "effort", "approval"])?;
    let acp = command.get(1).is_some_and(|arg| arg == "acp");
    if !acp
        && let Some(model) = option_string(options, "model")?
        && !has_any_arg(command, &["-m", "--model"])
        && !has_prefixed_arg(command, "--model=")
    {
        command.push("--model".to_string());
        command.push(model.to_string());
    }
    if !acp
        && let Some(effort) = option_string(options, "effort")?
        && !has_any_arg(command, &["--effort"])
        && !has_prefixed_arg(command, "--effort=")
    {
        command.push("--effort".to_string());
        command.push(effort.to_string());
    }
    // planning first still launches with full access, for the plan that is approved.
    if matches!(option_string(options, "approval")?, Some("bypass" | "plan"))
        && !has_any_arg(command, &["--dangerously-skip-permissions"])
    {
        command.push("--dangerously-skip-permissions".to_string());
    }
    Ok(())
}

fn apply_muse_runner_options(
    command: &mut Vec<String>,
    options: &BTreeMap<String, OptionValue>,
    contributor_model: bool,
) -> Result<()> {
    reject_unknown_options("muse", options, &["model", "effort", "approval"])?;
    if let Some(model) = option_string(options, "model")?
        && !has_any_arg(command, &["--model"])
        && !has_prefixed_arg(command, "--model=")
    {
        command.push("--model".to_string());
        command.push(model.to_string());
    }
    if contributor_model
        && !has_any_arg(command, &["--contributor-mode"])
        && !has_prefixed_arg(command, "--contributor-mode=")
    {
        command.push("--contributor-mode".to_string());
        command.push("on".to_string());
    }
    if let Some(effort) = option_string(options, "effort")?
        && !has_any_arg(command, &["--reasoning-effort"])
        && !has_prefixed_arg(command, "--reasoning-effort=")
    {
        command.push("--reasoning-effort".to_string());
        command.push(effort.to_string());
    }
    if option_string(options, "approval")? == Some("bypass")
        && !has_any_arg(
            command,
            &["--approval-mode", "--disable-approval", "--yolo"],
        )
        && !has_prefixed_arg(command, "--approval-mode=")
    {
        // bypass opens both gates: `--approval-mode never` leaves the OS sandbox on while prompts are off, so
        // an unsandboxed command dies with "requires human approval" and a detached session wedges.
        // `--yolo` disables approval and the sandbox and trusts the workspace.
        command.push("--yolo".to_string());
    }
    // workspace trust is a separate gate from the approval policy, so it must close whatever the approval
    // option says. muse asks "Do you trust this workspace?" on a new directory, and a detached launch has
    // nobody to answer: the first-prompt paste lands in that modal and the brief is discarded. every `tm run
    // --worktree` makes a new directory. a pty probe shows the modal under `--approval-mode never` and the
    // composer under either `--yolo` or `--trust-workspace`.
    if !has_any_arg(command, &["--yolo", "--trust-workspace"]) {
        command.push("--trust-workspace".to_string());
    }
    Ok(())
}

fn apply_grok_runner_options(
    command: &mut Vec<String>,
    options: &BTreeMap<String, OptionValue>,
) -> Result<()> {
    reject_unknown_options("grok", options, &["model", "effort", "approval"])?;
    if command.iter().any(|arg| arg == "--no-alt-screen") {
        bail!("Grok ACP control launches cannot use the TUI-only --no-alt-screen flag");
    }
    if !command.iter().any(|arg| arg == "agent") {
        command.push("agent".to_string());
    }
    if let Some(model) = option_string(options, "model")?
        && !has_any_arg(command, &["-m", "--model"])
        && !has_prefixed_arg(command, "--model=")
    {
        command.push("--model".to_string());
        command.push(model.to_string());
    }
    if let Some(effort) = option_string(options, "effort")?
        && !has_any_arg(command, &["--effort", "--reasoning-effort"])
        && !has_prefixed_arg(command, "--effort=")
        && !has_prefixed_arg(command, "--reasoning-effort=")
    {
        if !matches!(effort, "low" | "medium" | "high" | "xhigh") {
            bail!("grok effort `{effort}` is not advertised by Grok Build ACP");
        }
        command.push("--reasoning-effort".to_string());
        command.push(effort.to_string());
    }
    if option_string(options, "approval")? == Some("bypass")
        && !has_any_arg(
            command,
            &["--permission-mode", "--always-approve", "--yolo"],
        )
        && !has_prefixed_arg(command, "--permission-mode=")
    {
        command.push("--always-approve".to_string());
    }
    if !command.iter().any(|arg| arg == "stdio") {
        command.push("stdio".to_string());
    }
    Ok(())
}

fn apply_fx_runner_options(options: &BTreeMap<String, OptionValue>) -> Result<()> {
    reject_unknown_options("fx", options, &["model", "effort"])?;
    for id in ["model", "effort"] {
        let _ = option_string(options, id)?;
    }
    Ok(())
}

fn option_string<'a>(
    options: &'a BTreeMap<String, OptionValue>,
    id: &str,
) -> Result<Option<&'a str>> {
    match options.get(id) {
        Some(OptionValue::String(value)) => Ok(Some(value)),
        Some(OptionValue::Boolean(_)) => bail!("runner option `{id}` must be a string"),
        None => Ok(None),
    }
}

fn reject_unknown_options(
    adapter: &str,
    options: &BTreeMap<String, OptionValue>,
    supported: &[&str],
) -> Result<()> {
    if let Some(id) = options.keys().find(|id| !supported.contains(&id.as_str())) {
        bail!("adapter `{adapter}` does not encode runner option `{id}`");
    }
    Ok(())
}

fn apply_claude_runner_options(
    command: &mut Vec<String>,
    options: &BTreeMap<String, OptionValue>,
) -> Result<()> {
    reject_unknown_options("claude", options, &["model", "effort", "approval"])?;
    if let Some(model) = option_string(options, "model")?
        && !has_any_arg(command, &["--model"])
        && !has_prefixed_arg(command, "--model=")
    {
        command.push("--model".to_string());
        command.push(model.to_string());
    }
    if let Some(effort) = option_string(options, "effort")?
        && !has_any_arg(command, &["--effort"])
        && !has_prefixed_arg(command, "--effort=")
    {
        command.push("--effort".to_string());
        command.push(effort.to_string());
    }
    if let Some(approval) = option_string(options, "approval")?
        && !has_any_arg(
            command,
            &[
                "--dangerously-skip-permissions",
                "--permission-mode",
                "-p",
                "--print",
            ],
        )
        && !has_prefixed_arg(command, "--permission-mode=")
    {
        if approval == "bypass" {
            command.push("--dangerously-skip-permissions".to_string());
        } else if let Some(mode) = crate::codex_modal::claude_mode_flag(approval) {
            // full access stays one choice away, for a plan that is approved or a later change.
            command.push("--allow-dangerously-skip-permissions".to_string());
            command.push("--permission-mode".to_string());
            command.push(mode.to_string());
        }
    }
    Ok(())
}

fn apply_codex_runner_options(
    command: &mut Vec<String>,
    options: &BTreeMap<String, OptionValue>,
) -> Result<()> {
    reject_unknown_options(
        "codex",
        options,
        &["model", "effort", "service-tier", "approval"],
    )?;
    if let Some(model) = option_string(options, "model")?
        && model_from_command(command).is_none()
    {
        command.push("-m".to_string());
        command.push(model.to_string());
    }
    if let Some(effort) = option_string(options, "effort")?
        && !command
            .iter()
            .any(|arg| arg.contains("model_reasoning_effort"))
    {
        command.push("-c".to_string());
        command.push(format!("model_reasoning_effort=\"{effort}\""));
    }
    if let Some(service_tier) = option_string(options, "service-tier")?
        && !command.iter().any(|arg| arg.contains("service_tier"))
    {
        command.push("-c".to_string());
        command.push(format!("service_tier=\"{service_tier}\""));
    }
    if option_string(options, "approval")? == Some("bypass")
        && !has_any_arg(
            command,
            &[
                "--dangerously-bypass-approvals-and-sandbox",
                "--ask-for-approval",
                "-a",
                "--sandbox",
                "-s",
                "--approval-policy",
                "--sandbox-mode",
                "--full-auto",
                "--yolo",
            ],
        )
        && !has_prefixed_arg(command, "--ask-for-approval=")
        && !has_prefixed_arg(command, "--sandbox=")
        && !has_prefixed_arg(command, "--approval-policy=")
        && !has_prefixed_arg(command, "--sandbox-mode=")
        && !command.windows(2).any(|pair| {
            matches!(pair[0].as_str(), "-c" | "--config")
                && matches!(
                    pair[1].split_once('=').map(|(key, _)| key),
                    Some("approval_policy" | "default_permissions")
                )
        })
    {
        command.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    Ok(())
}

fn apply_opencode_runner_options(
    command: &mut Vec<String>,
    env: &mut BTreeMap<String, String>,
    options: &BTreeMap<String, OptionValue>,
) -> Result<()> {
    reject_unknown_options("opencode", options, &["model"])?;
    if !has_any_arg(command, &["--standalone"]) {
        command.push("--standalone".to_string());
    }
    let config_object = match env.get("OPENCODE_CONFIG_CONTENT") {
        Some(raw) => {
            let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
                anyhow::anyhow!(
                    "runner environment OPENCODE_CONFIG_CONTENT is not valid JSON: {err}"
                )
            })?;
            match parsed {
                serde_json::Value::Object(map) => Some(map),
                other => {
                    let kind = match other {
                        serde_json::Value::Null => "null",
                        serde_json::Value::Bool(_) => "boolean",
                        serde_json::Value::Number(_) => "number",
                        serde_json::Value::String(_) => "string",
                        serde_json::Value::Array(_) => "array",
                        serde_json::Value::Object(_) => unreachable!(),
                    };
                    bail!(
                        "runner environment OPENCODE_CONFIG_CONTENT must be a JSON object, found {kind}"
                    );
                }
            }
        }
        None => None,
    };
    if let Some(model) = option_string(options, "model")?
        && !has_any_arg(command, &["-m", "--model"])
        && !has_prefixed_arg(command, "--model=")
    {
        let mut map = config_object.unwrap_or_default();
        map.insert("model".to_string(), serde_json::json!(model));
        env.insert(
            "OPENCODE_CONFIG_CONTENT".to_string(),
            serde_json::to_string(&map)?,
        );
    }
    Ok(())
}

fn has_any_arg(command: &[String], needles: &[&str]) -> bool {
    command.iter().any(|arg| needles.contains(&arg.as_str()))
}

fn has_prefixed_arg(command: &[String], prefix: &str) -> bool {
    command.iter().any(|arg| arg.starts_with(prefix))
}

pub(crate) fn group_permission<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    group: Option<&str>,
) -> Option<&'a str> {
    let group_name = group?;
    snapshot
        .engine
        .as_ref()?
        .value
        .group_permissions
        .get(group_name)
        .map(String::as_str)
}

/// the set a bare `tm run` (no --who, agent or group) takes when nothing names one: the configured
/// `authorization.default_permissions`, else the shipped `global:worker`.
pub(crate) fn implicit_run_permissions(snapshot: &EffectiveConfigSnapshot) -> String {
    snapshot
        .default_launch_permissions()
        .unwrap_or("global:worker")
        .to_string()
}

pub(crate) fn resolve_launch_permissions<'a>(
    snapshot: &'a EffectiveConfigSnapshot,
    group: Option<&str>,
    explicit_permissions: Option<&'a str>,
) -> Option<&'a str> {
    explicit_permissions
        .or_else(|| group_permission(snapshot, group))
        .or_else(|| snapshot.default_launch_permissions())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_engine::RunnerDefinition;
    use crate::test_env::with_temp_team_machine_home;

    #[test]
    fn effective_tier_policy_follows_verified_runner_options() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let rules = crate::test_policy::example_tier_rules();
            let policy = LaunchModelPolicy {
                rules: &[],
                tier_rules: &rules,
                tier_sizes: &[],
                tier_caller_size: None,
                human: false,
                tier_operator: false,
                tier_authority: None,
                via_named_agent: false,
            };
            let command = [
                "codex",
                "--model",
                "alpha",
                "-c",
                "model_reasoning_effort=\"xhigh\"",
            ]
            .map(String::from);
            let options = BTreeMap::from([("effort".into(), OptionValue::String("high".into()))]);
            let error = enforce_tier_policy(policy, &command, &BTreeMap::new(), &options, &[])
                .expect_err("actual xhigh argv must refuse despite a typed high effort");
            assert!(format!("{error:#}").contains("tier_rules"));
            let env = BTreeMap::from([(
                "TM_RUNNER_OPTIONS".into(),
                serde_json::to_string(&options).unwrap(),
            )]);
            let error = enforce_tier_rules_for_resolved(
                &rules,
                crate::tier_admission::NO_TIER_CALLER,
                &command,
                &env,
                false,
                None,
                false,
            )
            .expect_err("federated actual argv must refuse despite typed high metadata");
            assert!(format!("{error:#}").contains("tier_rules"));
            enforce_tier_rules_for_resolved(
                &rules,
                crate::tier_admission::NO_TIER_CALLER,
                &command,
                &env,
                false,
                Some("plans/approved.md"),
                false,
            )
            .expect("documented authority admits federated actual effort");
            enforce_tier_policy(
                LaunchModelPolicy {
                    tier_authority: Some("Owner: use extra high"),
                    ..policy
                },
                &command,
                &BTreeMap::new(),
                &options,
                &[],
            )
            .expect("documented authority admits configured actual effort");
        }

        {
            let rules = crate::test_policy::example_tier_rules();
            let policy = LaunchModelPolicy {
                rules: &[],
                tier_rules: &rules,
                tier_sizes: &[],
                tier_caller_size: None,
                human: false,
                tier_operator: false,
                tier_authority: None,
                via_named_agent: false,
            };
            let options = BTreeMap::from([("effort".into(), OptionValue::String("max".into()))]);
            let env = BTreeMap::from([("TM_RUNNER".into(), "codex".into())]);
            let extra = ["codex-zeta-xhigh".to_string()];
            let launch = |model: &str| {
                let command = ["codex", "--model", model].map(String::from);
                enforce_tier_policy(policy, &command, &env, &options, &extra)
            };
            launch("gpt-6.1-zeta").expect("zeta max launches through the codex transport");
            launch("alpha").expect_err("another model still refuses max");
        }

        {
            let rules = crate::test_policy::example_tier_rules();
            let policy = LaunchModelPolicy {
                rules: &[],
                tier_rules: &rules,
                tier_sizes: &[],
                tier_caller_size: None,
                human: false,
                tier_operator: false,
                tier_authority: None,
                via_named_agent: false,
            };
            let options = BTreeMap::from([("effort".into(), OptionValue::String("high".into()))]);
            for overrides in [
                vec![
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "--config=model_reasoning_effort=\"xhigh\"",
                ],
                vec!["--config", "model_reasoning_effort = 'xhigh'"],
                vec!["-cmodel_reasoning_effort=\"xhigh\""],
            ] {
                let mut command = ["codex", "--model", "alpha"].map(String::from).to_vec();
                command.extend(overrides.into_iter().map(String::from));
                enforce_tier_policy(policy, &command, &BTreeMap::new(), &options, &[])
                    .expect_err("no configured effort can conceal a restricted raw override");
            }
            let command = [
                "codex",
                "--model",
                "alpha",
                "-c",
                "model_reasoning_effort=\"high\"",
                "--",
                "Describe model_reasoning_effort=\"xhigh\"",
            ]
            .map(String::from);
            enforce_tier_policy(policy, &command, &BTreeMap::new(), &options, &[])
                .expect("prompt text is not an effort flag");
        }

        {
            let snapshot = snapshot(&[]);
            let rules = crate::test_policy::example_tier_rules();
            let blocked = vec![crate::policy::BlockedModelRule {
                name: "operator-model-block".into(),
                model_regex: "^beta$".into(),
                use_instead: "another-model".into(),
                reason: None,
                except_human: true,
            }];
            let compile = |tier_rules: &[crate::policy::TierRule],
                           blocked: &[crate::policy::BlockedModelRule],
                           tier_operator: bool| {
                compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        client_command: ["claude", "--model", "beta", "--effort", "high"]
                            .map(String::from)
                            .to_vec(),
                        overrides: LaunchOverrides {
                            model_policy: Some(LaunchModelPolicy {
                                rules: blocked,
                                tier_rules,
                                tier_sizes: &[],
                                tier_caller_size: None,
                                human: false,
                                tier_operator,
                                tier_authority: None,
                                via_named_agent: false,
                            }),
                            ..LaunchOverrides::default()
                        },
                        ..compile_request(None, &LaunchAccountRequest::default())
                    },
                )
            };
            compile(&rules, &[], true).expect("operator chooses its own tier");
            let error = compile(&rules, &[], false).unwrap_err();
            assert!(error.to_string().contains("beta-high-plus"), "{error:#}");
            let error = compile(&rules, &blocked, true).unwrap_err();
            assert!(
                error.to_string().contains("operator-model-block"),
                "{error:#}"
            );
            let mut unconditional = rules;
            for rule in &mut unconditional {
                rule.except_human = false;
            }
            let error = compile(&unconditional, &[], true).unwrap_err();
            assert!(error.to_string().contains("beta-high-plus"), "{error:#}");
        }

        {
            let rules = crate::test_policy::example_tier_rules();
            let snapshot = snapshot(&[]);
            let compile = |command: Vec<String>, human: bool| {
                compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        client_command: command,
                        overrides: LaunchOverrides {
                            model_policy: Some(LaunchModelPolicy {
                                rules: &[],
                                tier_rules: &rules,
                                tier_sizes: &[],
                                tier_caller_size: None,
                                human,
                                tier_operator: human,
                                tier_authority: None,
                                via_named_agent: false,
                            }),
                            ..LaunchOverrides::default()
                        },
                        ..compile_request(None, &LaunchAccountRequest::default())
                    },
                )
            };
            let command = [
                "codex",
                "--model",
                "alpha",
                "-c",
                "model_reasoning_effort=\"xhigh\"",
            ]
            .map(String::from)
            .to_vec();
            compile(command.clone(), false)
                .expect_err("an inline model command cannot bypass tier admission");
            compile(command, true).expect("authenticated humans retain explicit tier authority");
            compile(["/bin/zsh", "-c", "true"].map(String::from).to_vec(), false)
                .expect("ordinary shell commands remain available");
        }

        {
            let rules = crate::test_policy::example_tier_rules();
            let definition = "schema: 1\nadapter: codex\ncommand: [codex, --model, alpha]\nmode: control\ncapture_provider_raw: true\noptions:\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: high\n        label: High\n      - value: xhigh\n        label: Xhigh\ndefaults:\n  effort: xhigh\npresentation:\n  label: Alpha\n";
            let snapshot = snapshot(&[("runners/trial.yaml", definition)]);
            let compile = |command: Vec<String>, human: bool| {
                compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        client_command: command,
                        overrides: LaunchOverrides {
                            model_policy: Some(LaunchModelPolicy {
                                rules: &[],
                                tier_rules: &rules,
                                tier_sizes: &[],
                                tier_caller_size: None,
                                human,
                                tier_operator: human,
                                tier_authority: None,
                                via_named_agent: true,
                            }),
                            ..LaunchOverrides::default()
                        },
                        ..compile_request(Some("trial"), &LaunchAccountRequest::default())
                    },
                )
            };
            compile(Vec::new(), false).expect("the trusted recipe keeps its own authorized effort");
            let raw = ["-c", "model_reasoning_effort=\"xhigh\""]
                .map(String::from)
                .to_vec();
            compile(raw.clone(), false)
                .expect_err("caller argv cannot borrow named recipe authority");
            compile(raw, true).expect("authenticated human retains its direct override");
            compile(vec!["--model=alpha".to_string()], false)
                .expect_err("a caller model flag cannot borrow named recipe authority");
            compile(
                ["-c", "model_reasoning_effort=\"high\""]
                    .map(String::from)
                    .to_vec(),
                false,
            )
            .expect("a permitted actual argv effort overrides the preset");
        }
    }

    #[test]
    fn launch_options_preserve_approval_and_validate_selection() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let snapshot = snapshot(&[
                (
                    "runners/claude.yaml",
                    "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\ncompact_at: 300000\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n    - value: claude-opus-5-5\n      label: Opus\n    - value: claude-haiku-5-5\n      label: Haiku\n      compact_at: 200000\npresentation:\n  label: claude\n",
                ),
                ("permissions/test.yaml", test_permission()),
            ]);
            for (model, flag, expected) in [
                ("claude-haiku-5-5", None, 200_000),
                ("claude-opus-5-5", None, 300_000),
                ("claude-haiku-5-5", Some(250_000), 250_000),
            ] {
                let options =
                    BTreeMap::from([("model".to_string(), OptionValue::String(model.to_string()))]);
                let plan = compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            compact_at: flag,
                            options: Some(&options),
                            ..Default::default()
                        },
                        ..compile_request(Some("claude"), &LaunchAccountRequest::default())
                    },
                )
                .unwrap();
                assert_eq!(plan.compact_at, Some(expected), "{model} {flag:?}");
                assert_eq!(
                    plan.env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
                    Some(&expected.to_string())
                );
            }
        }

        {
            with_temp_team_machine_home(|_| {
                let snapshot = snapshot(&[
                    (
                        "runners/configured-large.yaml",
                        "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\ncompaction:\n  context_window: 1048576\n  compact_at: 300000\npresentation:\n  label: Configured Large\n",
                    ),
                    (
                        "runners/configured-other.yaml",
                        "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\ncompaction:\n  context_window: 1048576\n  compact_at: 250000\npresentation:\n  label: Configured Other\n",
                    ),
                    (
                        "runners/control.yaml",
                        "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\npresentation:\n  label: Control\n",
                    ),
                    ("permissions/test.yaml", test_permission()),
                ]);
                let compile = |runner| {
                    compile_from_config_with_context(
                        &snapshot,
                        compile_request(Some(runner), &LaunchAccountRequest::default()),
                    )
                    .unwrap()
                };

                let configured = compile("configured-large");
                assert_eq!(
                    configured
                        .env
                        .get("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
                        .map(String::as_str),
                    Some("1048576")
                );
                assert_eq!(
                    configured
                        .env
                        .get("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
                        .map(String::as_str),
                    Some("300000")
                );
                assert_eq!(
                    compile("configured-other")
                        .env
                        .get("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
                        .map(String::as_str),
                    Some("250000")
                );

                let control = compile("control");
                for key in [
                    "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
                    "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
                    "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE",
                ] {
                    assert!(!control.env.contains_key(key), "unexpected {key}");
                }

                let receipt = snapshot
                    .launch_receipt(crate::config_engine::LaunchReceiptRequest {
                        machine_id: "machine-test",
                        project_id: None,
                        runner_id: "configured-large",
                        options: &configured.options,
                        account: None,
                        permission_set: Some("global:test"),
                        mode: configured.mode,
                        resolved_at_ms: 1,
                    })
                    .unwrap();
                assert_eq!(receipt.compaction, configured.compaction);
                assert_eq!(receipt.compaction.unwrap().compact_at, 300_000);
            });
        }

        {
            let snapshot = snapshot(&[
                (
                    "runners/deepseek-v4-flash.yaml",
                    "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\ncompaction:\n  context_window: 1048576\n  compact_at: 400000\nrequired_environment: [DEEPSEEK_API_KEY]\nenvironment:\n  DEEPSEEK_API_KEY: configured-key\nharnesses:\n  claude:\n    adapter: claude\n    command: [claude]\n    required_environment: [ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, ANTHROPIC_DEFAULT_HAIKU_MODEL, ANTHROPIC_DEFAULT_OPUS_MODEL, ANTHROPIC_DEFAULT_SONNET_MODEL]\n    environment:\n      ANTHROPIC_AUTH_TOKEN: configured-key\n      ANTHROPIC_BASE_URL: https://api.deepseek.com/anthropic\n      ANTHROPIC_DEFAULT_HAIKU_MODEL: deepseek-v4-flash\n      ANTHROPIC_DEFAULT_OPUS_MODEL: deepseek-v4-flash\n      ANTHROPIC_DEFAULT_SONNET_MODEL: deepseek-v4-flash\noptions:\n  harness:\n    type: enum\n    label: Harness\n    values:\n      - value: codex\n        label: Codex\n      - value: claude\n        label: Claude\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: deepseek-v4-flash\n        label: Flash\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: high\n        label: High\n  approval:\n    type: enum\n    label: Approval\n    values:\n      - value: bypass\n        label: Bypass\ndefaults:\n  harness: codex\n  model: deepseek-v4-flash\n  effort: high\n  approval: bypass\npresentation:\n  label: DeepSeek V4 Flash\n",
                ),
                ("permissions/test.yaml", test_permission()),
            ]);
            let compile = |options| {
                compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            options,
                            ..Default::default()
                        },
                        ..compile_request(
                            Some("deepseek-v4-flash"),
                            &LaunchAccountRequest::default(),
                        )
                    },
                )
                .expect("configured selectable runner compiles")
            };

            let codex = compile(None);
            assert_eq!(codex.command.first().map(String::as_str), Some("codex"));
            assert!(
                codex
                    .command
                    .windows(2)
                    .any(|pair| pair == ["-m", "deepseek-v4-flash"])
            );
            assert!(
                codex
                    .command
                    .windows(2)
                    .any(|pair| pair == ["-c", "model_context_window=1048576"])
            );
            assert!(
                codex
                    .command
                    .windows(2)
                    .any(|pair| pair == ["-c", "model_auto_compact_token_limit=400000"])
            );
            assert!(codex.env.contains_key("DEEPSEEK_API_KEY"));
            assert!(!codex.env.contains_key("ANTHROPIC_AUTH_TOKEN"));
            assert!(codex.account.is_none());
            assert_eq!(
                snapshot
                    .provider_capability_catalog("machine-test")
                    .expect("capability catalog")
                    .entries
                    .into_iter()
                    .find(|entry| entry.runner_ids == ["deepseek-v4-flash"])
                    .expect("selectable runner entry")
                    .harnesses,
                ["codex", "claude"]
            );

            let claude_options = BTreeMap::from([(
                "harness".to_string(),
                OptionValue::String("claude".to_string()),
            )]);
            let claude = compile(Some(&claude_options));
            assert_eq!(claude.command.first().map(String::as_str), Some("claude"));
            assert!(
                claude
                    .command
                    .windows(2)
                    .any(|pair| pair == ["--model", "deepseek-v4-flash"])
            );
            assert!(claude.env.contains_key("ANTHROPIC_AUTH_TOKEN"));
            assert!(!claude.env.contains_key("DEEPSEEK_API_KEY"));
            assert!(claude.account.is_none());

            let codex_receipt = snapshot
                .launch_receipt(crate::config_engine::LaunchReceiptRequest {
                    machine_id: "machine-test",
                    project_id: None,
                    runner_id: "deepseek-v4-flash",
                    options: &codex.options,
                    account: None,
                    permission_set: Some("global:test"),
                    mode: codex.mode,
                    resolved_at_ms: 1,
                })
                .expect("codex receipt");
            let claude_receipt = snapshot
                .launch_receipt(crate::config_engine::LaunchReceiptRequest {
                    machine_id: "machine-test",
                    project_id: None,
                    runner_id: "deepseek-v4-flash",
                    options: &claude.options,
                    account: None,
                    permission_set: Some("global:test"),
                    mode: claude.mode,
                    resolved_at_ms: 1,
                })
                .expect("claude receipt");
            assert_eq!(codex_receipt.harness, "codex");
            assert_eq!(claude_receipt.harness, "claude");
            assert_ne!(codex_receipt.route_id, claude_receipt.route_id);
        }

        {
            let agent = reviewer_agent("runners: [codex, shell]\n", "");
            let shell = runner_yaml("shell", "zsh");
            let other = runner_yaml("shell", "bash");
            let snapshot = snapshot(&[
                ("runners/codex.yaml", configurable_codex_runner()),
                ("runners/shell.yaml", &shell),
                ("runners/other.yaml", &other),
                ("permissions/test.yaml", test_permission()),
                ("profiles/reviewer/profile.md", &agent),
            ]);
            let selected = snapshot.resolve_agent("reviewer").expect("agent");
            for runner in ["codex", "shell"] {
                compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        agent: Some(selected),
                        ..compile_request(Some(runner), &LaunchAccountRequest::default())
                    },
                )
                .expect("declared runner");
            }
            compile_isolated(
                &snapshot,
                LaunchCompileRequest {
                    agent: Some(selected),
                    ..compile_request(Some("other"), &LaunchAccountRequest::default())
                },
            )
            .expect("a profile's runners are defaults, not a limit");
        }

        {
            let compatible = "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: sol\n        label: Sol\n        compatible_with:\n          effort: [high]\n      - value: luna\n        label: Luna\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: medium\n        label: Medium\n      - value: high\n        label: High\ndefaults:\n  model: luna\n  effort: medium\npresentation:\n  label: Codex\n";
            let snapshot = snapshot(&[("runners/codex.yaml", compatible)]);
            let options = BTreeMap::from([
                ("model".to_string(), OptionValue::String("sol".to_string())),
                (
                    "effort".to_string(),
                    OptionValue::String("medium".to_string()),
                ),
            ]);
            for (client_command, options) in [
                (Vec::new(), Some(&options)),
                (vec!["--model=sol".to_string()], None),
            ] {
                let error = compile_isolated(
                    &snapshot,
                    LaunchCompileRequest {
                        client_command,
                        overrides: LaunchOverrides {
                            options,
                            ..LaunchOverrides::default()
                        },
                        ..compile_request(Some("codex"), &LaunchAccountRequest::default())
                    },
                )
                .expect_err("incompatible values")
                .to_string();
                assert!(error.contains("incompatible"), "{error}");
            }
            let snapshot =
                self::snapshot(&[("runners/codex.yaml", &compatible.replace("[high]", "[]"))]);
            let plan = compile_isolated(
                &snapshot,
                LaunchCompileRequest {
                    overrides: LaunchOverrides {
                        options: Some(&options),
                        ..LaunchOverrides::default()
                    },
                    ..compile_request(Some("codex"), &LaunchAccountRequest::default())
                },
            )
            .expect("a model without effort levels");
            assert!(!plan.options.contains_key("effort"));
        }

        {
            let available = "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nrequired_environment: [TOKEN]\nenvironment:\n  TOKEN: configured\npresentation:\n  label: Shell\n";
            let missing = available.replace("  TOKEN: configured\n", "");
            let snapshot = snapshot(&[
                ("runners/available.yaml", available),
                ("runners/missing.yaml", &missing),
            ]);
            let plan = compile_isolated(
                &snapshot,
                compile_request(Some("available"), &LaunchAccountRequest::default()),
            )
            .expect("available environment");
            assert_eq!(
                plan.env.get("TOKEN").map(String::as_str),
                Some("configured")
            );
            assert!(
                compile_isolated(
                    &snapshot,
                    compile_request(Some("missing"), &LaunchAccountRequest::default()),
                )
                .is_err()
            );
        }

        {
            assert_eq!(implicit_run_permissions(&snapshot(&[])), "global:worker");
            assert_eq!(
                implicit_run_permissions(&snapshot(&[
                    (
                        "engine.yaml",
                        "schema: 1\nauthorization: {default_permissions: custom}\n",
                    ),
                    ("permissions/custom.yaml", test_permission()),
                ])),
                "global:custom"
            );
            assert_eq!(
                resolve_launch_permissions(&snapshot(&[]), None, None).as_deref(),
                Some("global:worker")
            );
            let snapshot = snapshot(&[
                (
                    "engine.yaml",
                    "schema: 1\nauthorization: {default_permissions: custom}\ngroup_permissions:\n  xxs: global:worker-small\n  xs: global:worker-small\n  sm: global:worker-small\n",
                ),
                ("permissions/worker.yaml", test_permission()),
                ("permissions/worker-small.yaml", test_permission()),
                ("permissions/custom.yaml", test_permission()),
            ]);

            assert_eq!(
                resolve_launch_permissions(&snapshot, Some("sm"), Some("global:custom")),
                Some("global:custom")
            );
            assert_eq!(
                resolve_launch_permissions(&snapshot, None, Some("global:custom")),
                Some("global:custom")
            );

            assert_eq!(
                group_permission(&snapshot, Some("sm")),
                Some("global:worker-small")
            );
            assert_eq!(
                group_permission(&snapshot, Some("xs")),
                Some("global:worker-small")
            );
            assert_eq!(
                group_permission(&snapshot, Some("xxs")),
                Some("global:worker-small")
            );
            assert_eq!(
                group_permission(&snapshot, Some("lg")),
                Some("global:manager")
            );
            assert_eq!(group_permission(&snapshot, Some("md")), None);
            assert_eq!(group_permission(&snapshot, None), None);

            assert_eq!(
                resolve_launch_permissions(&snapshot, Some("sm"), None),
                Some("global:worker-small")
            );
            assert_eq!(
                resolve_launch_permissions(&snapshot, Some("xs"), None),
                Some("global:worker-small")
            );

            assert_eq!(
                resolve_launch_permissions(&snapshot, Some("lg"), None),
                Some("global:manager")
            );
            assert_eq!(
                resolve_launch_permissions(&snapshot, Some("md"), None),
                Some("global:custom")
            );
            assert_eq!(
                resolve_launch_permissions(&snapshot, None, None),
                Some("global:custom")
            );
        }
    }

    /// compiles inside an empty state home: the compaction default is read from the state directory, so a
    /// compile outside this helper can see another running test's `autoCompactWindow` fixture.
    fn compile_isolated(
        snapshot: &EffectiveConfigSnapshot,
        request: LaunchCompileRequest<'_>,
    ) -> Result<LaunchPlan> {
        with_temp_team_machine_home(|_| compile_from_config_with_context(snapshot, request))
    }

    fn compile_request<'a>(
        runner: Option<&'a str>,
        account_request: &'a LaunchAccountRequest,
    ) -> LaunchCompileRequest<'a> {
        LaunchCompileRequest {
            runner,
            agent: None,
            client_command: Vec::new(),
            overrides: LaunchOverrides::default(),
            cwd: None,
            account_request,
            commit_round_robin: false,
        }
    }

    fn write(root: &Path, relative: &str, body: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture parent");
        std::fs::write(path, body).expect("write fixture");
    }

    fn snapshot(files: &[(&str, &str)]) -> std::sync::Arc<EffectiveConfigSnapshot> {
        let mut guard = crate::test_env::EnvGuard::new();
        let _home = std::env::var_os("TM_HOME")
            .is_none()
            .then(|| guard.set_temp_state_home());
        let root = tempfile::tempdir().expect("config root");
        for (relative, body) in files {
            write(root.path(), relative, body);
        }
        let report = crate::config_engine::load_from_roots(root.path(), None);
        assert_eq!(
            report.errors,
            Vec::<crate::config_engine::ConfigError>::new()
        );
        report.snapshot.expect("valid snapshot")
    }

    fn runner_yaml(adapter: &str, command: &str) -> String {
        format!(
            "schema: 1\nadapter: {adapter}\ncommand: [{command}]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: {adapter}\n"
        )
    }

    #[test]
    fn automatic_routing_skips_an_account_whose_plan_refused_the_model() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        with_temp_team_machine_home(|home| {
            for name in ["work", "spare"] {
                write(home, &format!("{name}/auth.json"), "{}");
            }
            let engine = format!(
                "schema: 1\naccounts:\n  default_strategy: preferred_then_fallback\n  providers:\n    codex:\n      default_account: work\n      accounts:\n        work: {{home: {}}}\n        spare: {{home: {}}}\n",
                home.join("work").display(),
                home.join("spare").display()
            );
            let runner = format!(
                "{}account_provider: codex\noptions:\n  model:\n    type: enum\n    label: Model\n    values: [{{value: gpt-6.1-sol, label: sol}}]\ndefaults:\n  model: gpt-6.1-sol\n",
                runner_yaml("codex", "codex")
            );
            let snapshot = snapshot(&[("engine.yaml", &engine), ("runners/trial.yaml", &runner)]);
            let routed = |person: bool, selector: Option<&str>| {
                let request = LaunchAccountRequest {
                    selector: selector.map(str::to_string),
                    ..Default::default()
                };
                compile_from_config_with_context(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            explicit_machine: true,
                            allow_paused: person,
                            ..Default::default()
                        },
                        ..compile_request(Some("trial"), &request)
                    },
                )
                .unwrap()
                .account
                .unwrap()
                .name
                .unwrap()
            };
            assert_eq!(routed(false, None), "work");
            crate::accounts::record_quota_refusal(
                &crate::accounts::LaunchAccountMetadata {
                    provider: "codex".into(),
                    requested: "active".into(),
                    strategy: crate::accounts::AccountRoutingStrategy::PreferredThenFallback,
                    pool: Vec::new(),
                    name: Some("work".into()),
                    home: None,
                    service_tier: None,
                    fallback_reason: None,
                    status_at_start: crate::accounts::AccountStatus::Active,
                    project_id: None,
                },
                "The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account.",
                true,
                Some("gpt-6.1-sol"),
            )
            .unwrap();
            assert_eq!(routed(false, None), "spare");
            // a person's launch and an explicit choice still run where they asked.
            assert_eq!(routed(true, None), "work");
            assert_eq!(routed(false, Some("work")), "work");
            // a new saved login clears the refusal.
            write(
                &crate::global_context::context_state().unwrap(),
                "account-credentials/envelopes/codex/work.json",
                r#"{"updated_at_ms": 2}"#,
            );
            assert_eq!(routed(false, None), "work");
        });
    }

    #[test]
    fn account_selection_respects_human_bypass_and_provider_binding() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            with_temp_team_machine_home(|home| {
                let personal = home.join("trial-personal");
                let work = home.join("trial-work");
                std::fs::create_dir_all(&personal).unwrap();
                std::fs::create_dir_all(&work).unwrap();
                let engine = format!(
                    "schema: 1\nmachines:\n  defaults:\n    placement: explicit\n    allowed_accounts: {{codex: [personal]}}\naccounts:\n  providers:\n    codex:\n      default_account: personal\n      accounts:\n        personal: {{home: {}}}\n        work: {{home: {}}}\n",
                    personal.display(),
                    work.display()
                );
                let runner = format!("{}account_provider: codex\n", runner_yaml("codex", "codex"));
                let other = format!(
                    "{}account_provider: claude\n",
                    runner_yaml("claude", "claude")
                );
                let snapshot = snapshot(&[
                    ("engine.yaml", &engine),
                    ("runners/trial.yaml", &runner),
                    ("runners/other.yaml", &other),
                ]);
                let compile = |runner, name: Option<&str>, explicit_machine| {
                    compile_from_config_with_context(
                        &snapshot,
                        LaunchCompileRequest {
                            overrides: LaunchOverrides {
                                explicit_machine,
                                ..Default::default()
                            },
                            ..compile_request(
                                Some(runner),
                                &LaunchAccountRequest {
                                    selector: name.map(str::to_string),
                                    ..Default::default()
                                },
                            )
                        },
                    )
                };
                let allowed = compile("trial", Some("personal"), true).unwrap();
                assert_eq!(allowed.account.unwrap().name.as_deref(), Some("personal"));
                assert!(
                    compile("trial", Some("personal"), false)
                        .unwrap_err()
                        .to_string()
                        .contains("requires --machine")
                );
                assert!(
                    compile("trial", Some("work"), true)
                        .unwrap_err()
                        .to_string()
                        .contains("machine account policy")
                );
                assert!(
                    compile("other", Some("personal"), true)
                        .unwrap_err()
                        .to_string()
                        .contains("machine account policy")
                );
                let catalog = snapshot.public_runner_catalog();
                let trial = catalog.runners.iter().find(|r| r.id == "trial").unwrap();
                assert_eq!(trial.account_ids, vec!["personal"]);
                assert!(trial.available);
                assert!(
                    !catalog
                        .runners
                        .iter()
                        .find(|r| r.id == "other")
                        .unwrap()
                        .available
                );
                let _env = crate::test_env::EnvGuard::set("TM_CODEX_HOME", &work);
                assert_eq!(
                    crate::accounts::direct_account_home(&AccountProvider::parse("codex").unwrap())
                        .unwrap(),
                    Some(
                        std::fs::canonicalize(&work)
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    ),
                );
                assert!(
                    compile("trial", None, true)
                        .unwrap_err()
                        .to_string()
                        .contains("configured named account")
                );
            });
        }

        {
            for status in [
                crate::accounts::AccountStatus::RateLimited,
                crate::accounts::AccountStatus::SignedOut,
                crate::accounts::AccountStatus::Paused,
            ] {
                let metadata = crate::accounts::LaunchAccountMetadata {
                    provider: "codex".to_string(),
                    requested: "explicit".to_string(),
                    strategy: crate::accounts::AccountRoutingStrategy::Fixed,
                    pool: vec!["tamagui".to_string()],
                    name: Some("tamagui".to_string()),
                    home: Some("/tmp/codex-tamagui".to_string()),
                    service_tier: None,
                    fallback_reason: None,
                    status_at_start: status,
                    project_id: None,
                };
                let error =
                    crate::accounts::ensure_explicit_account_usable(&metadata, false, false)
                        .expect_err("an explicitly selected unusable account must be refused");
                assert!(error.to_string().contains(status.describe()));
                if status == crate::accounts::AccountStatus::Paused {
                    crate::accounts::ensure_explicit_account_usable(&metadata, false, true)
                        .expect("a person may still pick a paused account");
                }
            }
        }

        {
            for status in [
                crate::accounts::AccountStatus::SignedOut,
                crate::accounts::AccountStatus::RateLimited,
                crate::accounts::AccountStatus::QuotaExceeded,
            ] {
                let metadata = crate::accounts::LaunchAccountMetadata {
                    provider: "configured-provider".to_string(),
                    requested: "explicit".to_string(),
                    strategy: crate::accounts::AccountRoutingStrategy::Fixed,
                    pool: vec!["personal".to_string()],
                    name: Some("personal".to_string()),
                    home: Some("/tmp/provider-personal".to_string()),
                    service_tier: None,
                    fallback_reason: None,
                    status_at_start: status,
                    project_id: None,
                };
                let result =
                    crate::accounts::ensure_explicit_account_usable(&metadata, true, false);
                assert_eq!(
                    result.is_ok(),
                    status == crate::accounts::AccountStatus::SignedOut
                );
            }
        }

        {
            with_temp_team_machine_home(|root| {
                let config = root.join("config");
                write(
                    &config,
                    "engine.yaml",
                    "schema: 1\nlaunch:\n  decide_command: ['script:policy/decide.ts']\n",
                );
                write(&config, "runners/a.yaml", &runner_yaml("codex", "codex"));
                write(&config, "runners/b.yaml", &runner_yaml("codex", "codex"));
                write(&config, "permissions/test.yaml", test_permission());
                let report = crate::config_engine::load_from_roots(&config, None);
                assert!(report.errors.is_empty(), "{:?}", report.errors);
                let snapshot = report.snapshot.expect("valid fixtures");
                let pair = ["a".to_string(), "b".to_string()];
                let selection = select_runner_with_fallback(
                    &snapshot,
                    RunnerSet {
                        name: Some("pair"),
                        runners: &pair,
                        ordered: false,
                    },
                    None,
                    None,
                    LaunchOverrides {
                        likeliest: true,
                        ..Default::default()
                    },
                    Some(root),
                    &LaunchAccountRequest::default(),
                )
                .unwrap();
                assert_eq!(selection.runner.as_deref(), Some("a"));
                let report = selection.report.expect("a selection report");
                assert_eq!(
                    report.odds,
                    [("a".to_string(), 50.0), ("b".to_string(), 50.0)]
                );
            });
        }

        {
            let runner_content = "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nsign_in:\n  path: rel-credential-token\n  command: test-auth login\npresentation:\n  label: reltest\n";
            let snapshot = snapshot(&[("runners/reltest.yaml", runner_content)]);
            let request = LaunchAccountRequest::default();
            with_temp_team_machine_home(|_| {
                let mut env = crate::test_env::EnvGuard::new();
                let home = tempfile::tempdir().expect("fake home");
                env.set_var("HOME", home.path());
                std::fs::write(home.path().join("rel-credential-token"), b"{}")
                    .expect("write credential");
                let plan = compile_from_config_with_context(
                    &snapshot,
                    compile_request(Some("reltest"), &request),
                )
                .expect("credential under HOME must launch");
                assert_eq!(plan.runner.as_deref(), Some("reltest"));
            });
        }

        {
            let agy = runner_yaml("agy", "agy");
            let snapshot = snapshot(&[("runners/agy-high.yaml", &agy)]);
            let plan = compile_from_config_with_context(
                &snapshot,
                LaunchCompileRequest {
                    overrides: LaunchOverrides {
                        execution_target: true,
                        ..Default::default()
                    },
                    ..compile_request(Some("agy-high"), &LaunchAccountRequest::default())
                },
            )
            .expect("a named runner compiles before execution-target admission");
            assert_eq!(plan.runner.as_deref(), Some("agy-high"));
        }
    }

    fn configurable_codex_runner() -> &'static str {
        "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\nsidecars: true\nenvironment:\n  SAFE_VALUE: configured\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: sol\n        label: Sol\n      - value: luna\n        label: Luna\n  effort:\n    type: enum\n    label: Effort\n    values:\n      - value: medium\n        label: Medium\n      - value: high\n        label: High\ndefaults:\n  model: sol\n  effort: medium\npresentation:\n  label: Codex\n"
    }

    fn reviewer_agent(runner_selector: &str, options: &str) -> String {
        format!(
            "---\nschema: 1\npermissions: global:test\n{runner_selector}\n{options}spawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: never\n  auto_reap: false\n  project_activity: false\nworkspace:\n  kind: project\npresentation:\n  label: Reviewer\n---\nReview.\n"
        )
    }

    fn test_permission() -> &'static str {
        "schema: 1\ngrants:\n  - action: session.spawn\n    scope: network\n"
    }

    fn blocked_model_rule(model_regex: &str) -> crate::policy::BlockedModelRule {
        crate::policy::BlockedModelRule {
            name: "no-fable".to_string(),
            model_regex: model_regex.to_string(),
            use_instead: "--group lg".to_string(),
            reason: Some("cost policy".to_string()),
            except_human: false,
        }
    }

    fn runner(adapter: &str, command: &[&str]) -> RunnerDefinition {
        RunnerDefinition {
            compact_at: None,
            schema: 1,
            adapter: adapter.to_string(),
            harnesses: BTreeMap::new(),
            execution: crate::config_engine::RunnerExecution::Process,
            provider: None,
            command: command.iter().map(|value| (*value).to_string()).collect(),
            mode: RunnerMode::Terminal,
            capture_provider_raw: false,
            sidecars: None,
            account_provider: None,
            required_environment: Vec::new(),
            environment: BTreeMap::new(),
            options: BTreeMap::new(),
            defaults: BTreeMap::new(),
            request_body: None,
            presentation: crate::config_engine::RunnerPresentation {
                provider: None,
                label: adapter.to_string(),
                description: None,
                icon: None,
                create_session: true,
            },
            compaction: None,
            idle_finish: None,
            sign_in: None,
            cpu_clamp: None,
        }
    }

    #[test]
    fn blocked_models_follow_the_resolved_launch_and_human_grants() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            let rules = vec![blocked_model_rule("(?i)^(fable|claude-fable-)")];
            let command = vec![
                "claude".to_string(),
                "--model".to_string(),
                "claude-fable-5[1m]".to_string(),
            ];

            let error = enforce_blocked_models(&rules, &command, &BTreeMap::new(), false)
                .expect_err("Anthropic Fable must be blocked")
                .to_string();
            assert!(error.contains("no-fable"), "{error}");
            assert!(error.contains("claude-fable-5[1m]"), "{error}");

            let redirected_env = BTreeMap::from([
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "https://api.deepseek.com/anthropic".to_string(),
                ),
                (
                    "ANTHROPIC_DEFAULT_OPUS_MODEL".to_string(),
                    "deepseek-v4".to_string(),
                ),
                (
                    "ANTHROPIC_DEFAULT_SONNET_MODEL".to_string(),
                    "deepseek-v4".to_string(),
                ),
                (
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
                    "deepseek-v4".to_string(),
                ),
            ]);
            enforce_blocked_models(&rules, &command, &redirected_env, false)
                .expect("redirected serving model is not blocked");
        }

        {
            let rules = vec![blocked_model_rule("fable")];

            let error =
                enforce_blocked_models(&rules, &["claude".to_string()], &BTreeMap::new(), false)
                    .expect_err("unresolved model must not bypass configured rules");
            assert!(format!("{error:#}").contains("effective model is unknown"));

            enforce_blocked_models(&rules, &["/bin/zsh".to_string()], &BTreeMap::new(), false)
                .expect("shell sessions do not serve model requests");
        }

        {
            let rules = vec![blocked_model_rule("(?i)fable")];
            let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();

            for command in [
                argv(&["node", "--version"]),
                argv(&["python3", "-u", "-m", "http.server", "8769"]),
                argv(&["/bin/cat"]),
                argv(&[
                    "/usr/bin/env",
                    "WATCH_CI_REPO=onejs/one",
                    "bun",
                    "scripts/watch/ci.ts",
                ]),
            ] {
                enforce_blocked_models(&rules, &command, &BTreeMap::new(), false)
                    .unwrap_or_else(|error| panic!("{command:?} launches no model: {error:#}"));
            }

            let error = enforce_blocked_models(
                &rules,
                &argv(&["claude", "--model", "claude-fable-5"]),
                &BTreeMap::new(),
                false,
            )
            .expect_err("a blocked agent model is still refused");
            assert!(error.to_string().contains("no-fable"), "{error:#}");

            let error = enforce_blocked_models(
                &rules,
                &argv(&[
                    "/usr/bin/env",
                    "-u",
                    "FOO",
                    "X=1",
                    "claude",
                    "--model",
                    "claude-fable-5",
                ]),
                &BTreeMap::new(),
                false,
            )
            .expect_err("an env-wrapped agent harness keeps its model policy");
            assert!(error.to_string().contains("no-fable"), "{error:#}");

            let error = enforce_blocked_models(
                &rules,
                &argv(&["env", "ANTHROPIC_MODEL=claude-fable-5", "claude"]),
                &BTreeMap::new(),
                false,
            )
            .expect_err("env assignments select the wrapped agent's model");
            assert!(error.to_string().contains("no-fable"), "{error:#}");
        }

        {
            let mut agent_only = blocked_model_rule("^restricted$");
            agent_only.except_human = true;
            let rules = [agent_only, blocked_model_rule("^always-blocked$")];
            let mut rules = rules;
            rules[1].name = "always-blocked".to_string();
            let command = vec![
                "codex".to_string(),
                "-m".to_string(),
                "restricted".to_string(),
            ];
            enforce_blocked_models(&rules, &command, &BTreeMap::new(), false).unwrap_err();
            enforce_blocked_models(&rules, &command, &BTreeMap::new(), true).unwrap();
            let command = vec![
                "codex".to_string(),
                "-m".to_string(),
                "always-blocked".to_string(),
            ];
            enforce_blocked_models(&rules, &command, &BTreeMap::new(), false).unwrap_err();
            enforce_blocked_models(&rules, &command, &BTreeMap::new(), true).unwrap();
        }

        {
            let error = enforce_blocked_models(
                &[blocked_model_rule("^fable$")],
                &[
                    "claude".to_string(),
                    "--model".to_string(),
                    "sonnet".to_string(),
                    "--fallback-model=fable".to_string(),
                ],
                &BTreeMap::new(),
                false,
            )
            .expect_err("blocked fallback")
            .to_string();
            assert!(error.contains("fable"), "{error}");
        }

        {
            let rules = vec![crate::policy::BlockedModelRule {
            name: "no-deepseek-pro".to_string(),
            model_regex:
                r"(?i)(?:^|.*/)(?:deepseek-pro|deepseek[-.]v4-pro|deepseek[-.]v4)(?:$|[^a-z0-9.-])"
                    .to_string(),
            use_instead: "deepseek-v4-flash".to_string(),
            reason: Some("DeepSeek pro is not allowed".to_string()),
            except_human: false,
        }];

            for model in [
                "deepseek-v4-pro",
                "deepseek-pro",
                "deepseek-v4",
                "DeepSeek-V4-Pro",
                "deepseek/deepseek-v4-pro",
                "deepseek-v4-pro[1m]",
            ] {
                let command = vec![
                    "claude".to_string(),
                    "--model".to_string(),
                    model.to_string(),
                ];
                let error = enforce_blocked_models(&rules, &command, &BTreeMap::new(), false)
                    .expect_err(model)
                    .to_string();
                assert!(error.contains("no-deepseek-pro"), "{model}: {error}");
                assert!(error.contains(model), "{error}");
            }

            enforce_blocked_models(
                &rules,
                &[
                    "codex".to_string(),
                    "-m".to_string(),
                    "deepseek-v4-flash".to_string(),
                ],
                &BTreeMap::new(),
                false,
            )
            .expect("flash must stay allowed");

            let leftover = BTreeMap::from([("TM_RUNNER".to_string(), "deepseek-pro".to_string())]);
            let error = enforce_blocked_models(&rules, &["claude".to_string()], &leftover, false)
                .expect_err("leftover runner id")
                .to_string();
            assert!(error.contains("deepseek-pro"), "{error}");

            enforce_blocked_models(
                &rules,
                &["claude".to_string()],
                &BTreeMap::from([("TM_RUNNER".to_string(), "claude".to_string())]),
                false,
            )
            .expect("unresolved default claude is not DeepSeek pro");
        }
    }

    #[test]
    fn launch_adapters_enforce_trust_and_effective_model() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            // trust is a separate gate from approval: left open, a detached launch pastes its first prompt into the
            // "Do you trust this workspace?" modal and loses the brief.
            let definition = runner("muse", &["muse"]);
            let mut command = vec!["muse".to_string()];
            apply_runner_options(
                &mut command,
                &mut BTreeMap::new(),
                &definition.adapter,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .expect("no options is a valid muse launch");
            assert_eq!(
                command,
                vec!["muse".to_string(), "--trust-workspace".to_string()]
            );

            let options = BTreeMap::from([(
                "approval".to_string(),
                OptionValue::String("bypass".to_string()),
            )]);
            let mut command = vec!["muse".to_string()];
            apply_runner_options(
                &mut command,
                &mut BTreeMap::new(),
                &definition.adapter,
                &options,
                &BTreeMap::new(),
            )
            .expect("bypass is a valid muse approval");
            assert_eq!(command, ["muse", "--yolo"]);

            let mut command = vec!["muse".to_string(), "--trust-workspace".to_string()];
            apply_runner_options(
                &mut command,
                &mut BTreeMap::new(),
                &definition.adapter,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .expect("explicit trust flag is a valid muse launch");
            assert_eq!(
                command,
                vec!["muse".to_string(), "--trust-workspace".to_string()]
            );
        }

        // builds a snapshot rooted at a temp TM_HOME holding one claude account and a `fable-low` runner naming
        // `--model fable`, with the account's per-model weekly window recorded under `model_week_key`.
        // returns whether `runner_has_capacity` accepts that runner.
        {
            let mut claude = vec!["claude".to_string(), "--permission-mode=plan".to_string()];
            apply_runner_options(
                &mut claude,
                &mut BTreeMap::new(),
                "claude",
                &BTreeMap::from([
                    ("model".to_string(), OptionValue::String("opus".to_string())),
                    (
                        "effort".to_string(),
                        OptionValue::String("high".to_string()),
                    ),
                    (
                        "approval".to_string(),
                        OptionValue::String("bypass".to_string()),
                    ),
                ]),
                &BTreeMap::new(),
            )
            .expect("claude options");
            assert_eq!(
                claude,
                [
                    "claude",
                    "--permission-mode=plan",
                    "--model",
                    "opus",
                    "--effort",
                    "high"
                ]
            );

            let mut opencode = vec!["opencode".to_string(), "--model=caller".to_string()];
            let mut env = BTreeMap::new();
            apply_runner_options(
                &mut opencode,
                &mut env,
                "opencode",
                &BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("default".to_string()),
                )]),
                &BTreeMap::new(),
            )
            .expect("opencode options");
            assert_eq!(opencode, ["opencode", "--model=caller", "--standalone"]);
            assert!(!env.contains_key("OPENCODE_CONFIG_CONTENT"));
        }

        {
            let mut command = vec![
                "/Users/alex/.opencode/bin/opencode".to_string(),
                "--auto".to_string(),
            ];
            let mut env = BTreeMap::from([(
                "OPENCODE_CONFIG_CONTENT".to_string(),
                r#"{"theme":"dark","share":"disabled","model":"previous-model"}"#.to_string(),
            )]);
            apply_runner_options(
                &mut command,
                &mut env,
                "opencode",
                &BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("opencode-go/deepseek-v4.1-flash".to_string()),
                )]),
                &BTreeMap::new(),
            )
            .expect("apply opencode options");
            assert_eq!(
                command,
                [
                    "/Users/alex/.opencode/bin/opencode",
                    "--auto",
                    "--standalone",
                ]
            );
            let config_raw = env.get("OPENCODE_CONFIG_CONTENT").expect("config content");
            let config: serde_json::Value = serde_json::from_str(config_raw).expect("valid json");
            assert_eq!(config["model"], "opencode-go/deepseek-v4.1-flash");
            assert_eq!(config["theme"], "dark");
            assert_eq!(config["share"], "disabled");
            assert_eq!(
                effective_serving_models(&command, &env).unwrap(),
                vec!["opencode-go/deepseek-v4.1-flash".to_string()]
            );
        }

        {
            let command = vec!["opencode".to_string(), "--auto".to_string()];
            let options = BTreeMap::from([(
                "model".to_string(),
                OptionValue::String("opencode-go/deepseek-v4.1-flash".to_string()),
            )]);

            let secret = "sk-opencode-secret-key-987654321";
            let mut malformed_env = BTreeMap::from([(
                "OPENCODE_CONFIG_CONTENT".to_string(),
                format!("{{\"apiKey\": \"{secret}\", invalid_json"),
            )]);
            let err = apply_runner_options(
                &mut command.clone(),
                &mut malformed_env,
                "opencode",
                &options,
                &BTreeMap::new(),
            )
            .expect_err("malformed JSON must fail");
            let rendered_err = err.to_string();
            let debug_err = format!("{err:?}");
            assert!(
            rendered_err.contains("runner environment OPENCODE_CONFIG_CONTENT is not valid JSON: key must be a string at line 1 column"),
            "unexpected error message: {rendered_err}"
        );
            assert!(
                !rendered_err.contains(secret),
                "secret leaked into rendered error: {rendered_err}"
            );
            assert!(
                !debug_err.contains(secret),
                "secret leaked into debug error: {debug_err}"
            );

            for (raw, kind) in [
                (r#"["plugin1", "plugin2"]"#, "array"),
                (r#""just a string""#, "string"),
                ("42", "number"),
            ] {
                let mut env =
                    BTreeMap::from([("OPENCODE_CONFIG_CONTENT".to_string(), raw.to_string())]);
                let err = apply_runner_options(
                    &mut command.clone(),
                    &mut env,
                    "opencode",
                    &options,
                    &BTreeMap::new(),
                )
                .expect_err("non-object JSON must fail");
                assert!(
                    err.to_string()
                        .contains(&format!("must be a JSON object, found {kind}")),
                    "unexpected error message: {err}"
                );
            }
        }

        {
            with_temp_team_machine_home(|_| {
                let agent = reviewer_agent(
                    "runner: codex\n",
                    "options:\n  model: sol\n  effort: high\n",
                );
                let snapshot = snapshot(&[
                    ("runners/codex.yaml", configurable_codex_runner()),
                    ("permissions/test.yaml", test_permission()),
                    ("profiles/reviewer/profile.md", &agent),
                ]);
                let selected = snapshot.resolve_agent("reviewer").expect("agent");
                let plan = compile_from_config_with_context(
                    &snapshot,
                    LaunchCompileRequest {
                        agent: Some(selected),
                        ..compile_request(Some("codex-luna"), &LaunchAccountRequest::default())
                    },
                )
                .expect("configured launch");
                assert_eq!(plan.agent.as_deref(), Some("global:reviewer"));
                assert_eq!(plan.runner.as_deref(), Some("codex"));
                assert_eq!(
                    plan.options["model"],
                    OptionValue::String("luna".to_string())
                );
                assert_eq!(
                    plan.options["effort"],
                    OptionValue::String("high".to_string())
                );
                assert_eq!(
                    plan.env.get("SAFE_VALUE").map(String::as_str),
                    Some("configured")
                );
                assert_eq!(plan.sidecars, Some(true));
                assert_eq!(
                    plan.command,
                    [
                        "codex",
                        "-m",
                        "luna",
                        "-c",
                        "model_reasoning_effort=\"high\""
                    ]
                );
            });
        }

        {
            let snapshot = snapshot(&[("runners/codex.yaml", configurable_codex_runner())]);
            for options in [
                BTreeMap::from([(
                    "unknown".to_string(),
                    OptionValue::String("value".to_string()),
                )]),
                BTreeMap::from([(
                    "model".to_string(),
                    OptionValue::String("fable".to_string()),
                )]),
            ] {
                assert!(
                    compile_isolated(
                        &snapshot,
                        LaunchCompileRequest {
                            overrides: LaunchOverrides {
                                options: Some(&options),
                                ..LaunchOverrides::default()
                            },
                            ..compile_request(Some("codex"), &LaunchAccountRequest::default())
                        },
                    )
                    .is_err()
                );
            }
        }

        {
            with_temp_team_machine_home(|_state| {
                let machine = crate::machine::Machine::load_or_init().expect("machine");
                let sol = runner_yaml("codex", "codex-sol");
                let compile = |engine: &str, runner: Option<&str>, command: Vec<String>| {
                    let snapshot = snapshot(&[
                        ("engine.yaml", engine),
                        ("permissions/test.yaml", test_permission()),
                        ("runners/codex-sol.yaml", &sol),
                    ]);
                    compile_from_config_with_context(
                        &snapshot,
                        LaunchCompileRequest {
                            client_command: command,
                            ..compile_request(runner, &LaunchAccountRequest::default())
                        },
                    )
                };
                let excluded = format!(
                    "schema: 1\nmachines:\n  {}:\n    placement: excluded\n",
                    machine.id()
                );

                let error = compile(&excluded, Some("codex-sol"), Vec::new())
                    .expect_err("an excluded machine runs no agent runner");
                let message = format!("{error:#}");
                assert!(
                    message.contains("machine policy is `excluded`"),
                    "{message}"
                );
                assert!(message.contains("Launch without --machine"), "{message}");

                compile(
                    &excluded,
                    None,
                    vec!["sh".into(), "-c".into(), "true".into()],
                )
                .expect("a shell command still runs on an excluded machine");
                compile("schema: 1\n", Some("codex-sol"), Vec::new())
                    .expect("the same runner plans on a pool machine");
            });
        }

        {
            let snapshot = snapshot(&[(
                "runners/claude.yaml",
                "schema: 1\ndefaults: {model: claude-opus-5-5}\n",
            )]);
            let compile = |runner: &str, model: Option<&str>| {
                let mut opts = BTreeMap::new();
                if let Some(model) = model {
                    opts.insert(
                        "model".to_string(),
                        crate::config_engine::OptionValue::String(model.to_string()),
                    );
                }
                compile_from_config_with_context(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            options: if opts.is_empty() { None } else { Some(&opts) },
                            ..Default::default()
                        },
                        ..compile_request(Some(runner), &LaunchAccountRequest::default())
                    },
                )
            };
            for (runner, model) in [
                ("claude-sonnet-medium", None),
                ("claude", Some("sonnet")),
                ("claude", Some("claude-sonnet-5-5")),
            ] {
                let plan = compile(runner, model)
                    .unwrap_or_else(|error| panic!("{runner} {model:?} launches: {error}"));
                let position = plan
                    .command
                    .iter()
                    .position(|arg| arg == "--model")
                    .expect("--model flag");
                assert_eq!(
                    plan.command.get(position + 1).map(String::as_str),
                    Some("claude-sonnet-5-5"),
                    "{runner} {model:?}"
                );
            }
            let stale = compile("claude", Some("claude-sonnet-5"))
                .expect_err("stale sonnet 5 id is rejected");
            assert!(
                stale.to_string().contains("claude-sonnet-5-5"),
                "error names the pinned id: {stale}"
            );
        }

        {
            assert_eq!(
                model_from_command(&[
                    "codex".to_string(),
                    "--model".to_string(),
                    "first".to_string(),
                    "-c".to_string(),
                    "model='second'".to_string(),
                    "--".to_string(),
                    "--model".to_string(),
                    "ignored".to_string(),
                ]),
                Some("second".to_string())
            );
        }
    }

    #[test]
    fn embedded_fx_compatible_provider_injects_endpoint_key_without_argv() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        let provider = "schema: 1\nadapter: openai_compatible\nendpoint: https://api.example.com/v1\nrequired_environment: [EXAMPLE_API_KEY]\nenvironment:\n  EXAMPLE_API_KEY: test-key\npresentation:\n  label: Example\n";
        let runner = "schema: 1\nadapter: fx\nexecution:\n  kind: embedded\n  engine: fx\nprovider: example\ncommand: []\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: string\n    label: Model\ndefaults:\n  model: example-model\npresentation:\n  label: fx example\n";
        let snapshot = snapshot(&[
            ("providers/example.yaml", provider),
            ("runners/fx-example.yaml", runner),
        ]);

        let plan = compile_isolated(
            &snapshot,
            compile_request(Some("fx-example"), &LaunchAccountRequest::default()),
        )
        .expect("compile compatible fx runner");

        assert_eq!(plan.provider.as_deref(), Some("example"));
        assert!(plan.command.is_empty());
        assert_eq!(
            plan.options["model"],
            OptionValue::String("example-model".to_string())
        );
        assert_eq!(plan.env["EXAMPLE_API_KEY"], "test-key");
    }

    #[test]
    fn runner_selection_skips_ineligible_candidates_and_honors_options() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        // a group never hands out an opencode Go runner on a machine without Go auth: it falls through to the
        // next runner, and takes the Go runner again once the machine has a key.
        {
            let opencode = "schema: 1\nadapter: opencode\ncommand: [opencode]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n    - { value: opencode-go/deepseek-v4.1-flash, label: deepseek }\ndefaults:\n  model: opencode-go/deepseek-v4.1-flash\npresentation:\n  label: opencode-deepseek\n";
            let sol = runner_yaml("codex", "codex-sol");
            let snapshot = snapshot(&[
                (
                    "engine.yaml",
                    "schema: 1\nrunner_groups:\n  xs: [opencode-deepseek, codex-sol]\n",
                ),
                ("permissions/test.yaml", test_permission()),
                ("runners/opencode-deepseek.yaml", opencode),
                ("runners/codex-sol.yaml", &sol),
            ]);
            let select = || {
                select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("xs"),
                        runners: &["opencode-deepseek".to_string(), "codex-sol".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
            };
            with_temp_team_machine_home(|state| {
                let mut guard = crate::test_env::EnvGuard::new();
                guard.set_var("HOME", state);
                guard.remove_var("OPENCODE_API_KEY");

                let unauthed = select();
                assert_eq!(unauthed.runner.as_deref(), Some("codex-sol"));
                assert!(
                    unauthed
                        .skipped
                        .iter()
                        .any(|skip| skip.runner == "opencode-deepseek"
                            && skip.reason.contains("Go auth is missing")),
                    "skips: {}",
                    format_runner_skips(&unauthed.skipped)
                );

                write(
                    state,
                    ".local/share/opencode/auth.json",
                    r#"{"opencode-go": {"type": "api", "key": "k"}}"#,
                );
                assert_eq!(select().runner.as_deref(), Some("opencode-deepseek"));
            });
        }

        {
            with_temp_team_machine_home(|home| {
                let mut guard = crate::test_env::EnvGuard::new();
                let account_home = home.join(".gemini/antigravity-cli");
                guard.set_var("HOME", home);
                guard.set_var("AGY_HOME", home.join("wrong-inherited-home"));
                guard.set_var("TM_AGY_HOME", &account_home);
                write(
                    &account_home,
                    "cache/onboarding.json",
                    r#"{"onboardingComplete":true}"#,
                );
                write(
                    &account_home,
                    "antigravity-oauth-token",
                    r#"{"token":{"refresh_token":"fixture"}}"#,
                );
                let engine = serde_json::json!({
                    "schema": 1,
                    "accounts": {"providers": {"agy": {
                        "default_account": "personal",
                        "accounts": {"personal": {"home": account_home}}
                    }}}
                })
                .to_string();
                let runner = serde_json::json!({
                    "schema": 1, "adapter": "agy", "command": ["agy"],
                    "mode": "control", "capture_provider_raw": false,
                    "account_provider": "agy",
                    "environment": {"AGY_HOME": "/wrong-home"},
                    "presentation": {"label": "Gemini"}
                })
                .to_string();
                let alternate = serde_json::json!({
                    "schema": 1, "adapter": "shell", "command": ["echo"],
                    "mode": "control", "capture_provider_raw": false,
                    "harnesses": {"agy": {
                        "adapter": "agy", "command": ["agy"], "account_provider": "agy"
                    }},
                    "options": {"harness": {"type": "enum", "label": "Harness", "values": [
                        {"value": "shell", "label": "Shell"},
                        {"value": "agy", "label": "Gemini"}
                    ]}},
                    "defaults": {"harness": "shell"},
                    "presentation": {"label": "Gemini"}
                })
                .to_string();
                let snapshot = snapshot(&[
                    ("engine.yaml", &engine),
                    ("runners/agy.yaml", &runner),
                    ("runners/alternate.yaml", &alternate),
                    ("runners/fallback.yaml", &runner_yaml("shell", "echo")),
                    ("permissions/test.yaml", test_permission()),
                    (
                        "profiles/test/profile.md",
                        "---\nschema: 1\npermissions: global:test\nrunner: agy\nspawn_parenting: owned\nlifecycle:\n  activation: manual\n  placement: project\n  restart: on-failure\n  auto_reap: false\n  project_activity: true\nworkspace:\n  kind: project\npresentation:\n  label: test\n---\nbrief\n",
                    ),
                ]);
                let provider = AccountProvider::parse("agy").unwrap();
                let set_status = |status| {
                    crate::accounts::set_account_status(
                        snapshot.as_ref(),
                        &provider,
                        "personal",
                        status,
                        "manual",
                    )
                    .unwrap()
                };
                let request = LaunchAccountRequest::default();
                let options = BTreeMap::from([(
                    "harness".to_string(),
                    OptionValue::String("agy".to_string()),
                )]);
                for runner in ["agy", "alternate"] {
                    let compile = |agent, allow_paused, account_request| {
                        compile_from_config_with_context(
                            &snapshot,
                            LaunchCompileRequest {
                                agent,
                                overrides: LaunchOverrides {
                                    options: (runner == "alternate").then_some(&options),
                                    allow_paused,
                                    ..Default::default()
                                },
                                ..compile_request(Some(runner), account_request)
                            },
                        )
                    };
                    set_status(crate::accounts::AccountStatus::Paused);
                    for agent in [None, snapshot.agents.values().next()] {
                        if runner == "alternate" && agent.is_some() {
                            continue;
                        }
                        let error = compile(agent, false, &request).unwrap_err();
                        assert!(format!("{error:#}").contains("paused"), "{error:#}");
                    }
                    let pinned = LaunchAccountRequest {
                        selector: Some("personal".to_string()),
                        ..Default::default()
                    };
                    let plan = compile(None, true, &pinned)
                        .expect("human may explicitly use a paused account");
                    let account = plan.account.unwrap();
                    assert_eq!(account.provider, "agy");
                    assert_eq!(account.name.as_deref(), Some("personal"));
                    assert_eq!(
                        account.status_at_start,
                        crate::accounts::AccountStatus::Paused
                    );
                    crate::accounts::ensure_explicit_account_usable(&account, false, false)
                        .expect_err("an automated explicit pin cannot bypass a pause");
                    for key in ["AGY_HOME", "TM_AGY_HOME"] {
                        assert_eq!(plan.env.get(key).map(String::as_str), account_home.to_str());
                    }
                    assert_eq!(
                        plan.env.get("TM_AGY_ACCOUNT").map(String::as_str),
                        Some("personal")
                    );
                    let select = || {
                        select_available_runner(
                            &snapshot,
                            RunnerSet {
                                name: None,
                                runners: &["agy".to_string(), "fallback".to_string()],
                                ordered: true,
                            },
                            None,
                            LaunchOverrides::default(),
                            None,
                            &request,
                        )
                        .unwrap()
                    };
                    let selection = select();
                    assert_eq!(selection.runner.as_deref(), Some("fallback"));
                    assert!(
                        selection
                            .skipped
                            .iter()
                            .any(|skip| skip.runner == "agy" && skip.reason.contains("paused"))
                    );
                    set_status(crate::accounts::AccountStatus::Unknown);
                    assert_eq!(select().runner.as_deref(), Some("agy"));
                    compile(None, false, &pinned)
                        .expect("unpause permits automated launches again");
                }
            });
        }

        // a group never hands out an agy runner on a machine where agy is not onboarded or signed in: it falls
        // through to the next runner, and takes it again once onboarding completes and a token exists.
        {
            crate::test_env::with_temp_team_machine_home(|home| {
                let config = home.join("config");
                let sol = runner_yaml("codex", "codex-sol");
                let scoped = runner_yaml("codex", "codex-scoped");
                let excluded = runner_yaml("claude", "excluded-high");
                let claude_excluded = runner_yaml("claude", "claude-excluded-high");
                let generic_scoped = runner_yaml("codex", "codex -m gpt-6-scoped");
                let excluded_agent = reviewer_agent("runner: excluded-high\n", "");
                let sm_agent = reviewer_agent("group: sm\n", "");
                let files = &[
                    (
                        "hooks.yaml",
                        r#"runner:
  group_exclusions:
    - name: excluded
      model_regex: excluded
      reason: example
    - name: scoped
      model_regex: scoped
      groups: [sm, lg]
      reason: example
"#,
                    ),
                    (
                        "engine.yaml",
                        "schema: 1\nrunner_groups:\n  sm: [codex-sol, codex-scoped]\n",
                    ),
                    ("permissions/test.yaml", test_permission()),
                    ("runners/codex-sol.yaml", &sol),
                    ("runners/codex-scoped.yaml", &scoped),
                    ("runners/excluded-high.yaml", &excluded),
                    ("runners/claude-excluded-high.yaml", &claude_excluded),
                    ("runners/generic-scoped.yaml", &generic_scoped),
                    ("profiles/excluded-worker/profile.md", &excluded_agent),
                    ("profiles/sm-worker/profile.md", &sm_agent),
                ];
                for (relative, body) in files {
                    write(&config, relative, body);
                }
                let snapshot = crate::config_engine::load_from_roots(&config, None)
                    .snapshot
                    .expect("valid snapshot");

                let selected = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("lg"),
                        runners: &["codex-scoped".to_string(), "codex-sol".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected, Some("codex-sol".to_string()));

                let selected_generic = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("lg"),
                        runners: &["generic-scoped".to_string(), "codex-sol".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected_generic, Some("codex-sol".to_string()));

                let selected_xl = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("xl"),
                        runners: &["codex-scoped".to_string(), "codex-sol".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected_xl, Some("codex-scoped".to_string()));

                let selected_excluded = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("xl"),
                        runners: &[
                            "excluded-high".to_string(),
                            "claude-excluded-high".to_string(),
                            "codex-sol".to_string(),
                        ],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected_excluded, Some("codex-sol".to_string()));

                let excluded_agent_record =
                    snapshot.resolve_agent("excluded-worker").expect("agent");
                let selected_direct_excluded = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: None,
                        runners: &["excluded-high".to_string()],
                        ordered: true,
                    },
                    Some(excluded_agent_record),
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected_direct_excluded, Some("excluded-high".to_string()));

                let sm_agent_record = snapshot.resolve_agent("sm-worker").expect("agent");
                let selected_sm_agent = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: agent_group_name(&sm_agent_record.value.definition),
                        runners: &["codex-scoped".to_string(), "codex-sol".to_string()],
                        ordered: true,
                    },
                    Some(sm_agent_record),
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(selected_sm_agent, Some("codex-sol".to_string()));

                // explicit model selection (e.g. respawn --who model:fable on a group-backed lead) passes name: None
                // and is not a group launch, so group exclusions do not fire.
                let selected_explicit_override = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: None,
                        runners: &["excluded-high".to_string()],
                        ordered: true,
                    },
                    Some(sm_agent_record),
                    LaunchOverrides::default(),
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("selection")
                .runner;
                assert_eq!(
                    selected_explicit_override,
                    Some("excluded-high".to_string())
                );
            });
        }

        {
            let good = runner_yaml("shell", "echo good");
            let broken = format!(
                "schema: 1\nadapter: shell\ncommand: [echo broken]\nmode: terminal\ncapture_provider_raw: false\nrequired_environment:\n  - TOTALLY_MISSING_ENV_VAR_XYZ\npresentation:\n  label: broken\n"
            );
            let snapshot = snapshot(&[
                ("runners/good.yaml", &good),
                ("runners/broken.yaml", &broken),
            ]);
            let selected = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: None,
                    runners: &["broken".to_string(), "good".to_string()],
                    ordered: true,
                },
                None,
                LaunchOverrides::default(),
                None,
                &LaunchAccountRequest::default(),
            )
            .expect("selection must succeed by skipping broken runner")
            .runner;
            assert_eq!(selected, Some("good".to_string()));
        }

        {
            // a Muse profile with no auth.json must not be handed a launch: it parks at Muse's login picker.
            with_temp_team_machine_home(|root| {
                let muse_home = root.join("muse-personal");
                std::fs::create_dir_all(&muse_home).expect("muse account home");
                write(
                    root,
                    "engine.yaml",
                    &format!(
                        "schema: 1\naccounts:\n  providers:\n    muse:\n      default_account: personal\n      accounts:\n        personal:\n          home: {}\n",
                        muse_home.display()
                    ),
                );
                write(
                    root,
                    "runners/muse-x.yaml",
                    "schema: 1\nadapter: muse\ncommand: [muse]\nmode: control\ncapture_provider_raw: true\naccount_provider: muse\npresentation:\n  label: Muse\n",
                );
                write(
                    root,
                    "runners/codex-sol.yaml",
                    &runner_yaml("codex", "codex-sol"),
                );
                let report = crate::config_engine::load_from_roots(root, None);
                let snapshot = report.snapshot.expect("valid snapshot");
                let select = || {
                    select_available_runner(
                        &snapshot,
                        RunnerSet {
                            name: Some("lg"),
                            runners: &["muse-x".to_string(), "codex-sol".to_string()],
                            ordered: true,
                        },
                        None,
                        LaunchOverrides::default(),
                        None,
                        &LaunchAccountRequest::default(),
                    )
                    .expect("selection")
                };
                let signed_out = select();
                assert_eq!(signed_out.runner.as_deref(), Some("codex-sol"));
                assert!(
                    signed_out.skipped.iter().any(
                        |skip| skip.runner == "muse-x" && skip.reason.contains("not logged in")
                    ),
                    "skips: {}",
                    format_runner_skips(&signed_out.skipped)
                );
                write(
                    &muse_home,
                    "config/muse/auth.json",
                    r#"{"schema_version":2,"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
                );
                assert_eq!(select().runner.as_deref(), Some("muse-x"));
            });
        }

        {
            let claude = "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: opus\n        label: Opus\n      - value: sonnet\n        label: Sonnet\ndefaults:\n  model: opus\npresentation:\n  label: claude\n";
            let codex = "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n      - value: gpt-5.6-sol\n        label: Sol\ndefaults:\n  model: gpt-5.6-sol\npresentation:\n  label: codex\n";
            let snapshot = snapshot(&[
                ("runners/claude.yaml", claude),
                ("runners/codex.yaml", codex),
            ]);

            let candidates = ["opus".to_string(), "sol".to_string()];

            let pick_default = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: Some("coordinator"),
                    runners: &candidates,
                    ordered: true,
                },
                None,
                LaunchOverrides::default(),
                None,
                &LaunchAccountRequest::default(),
            )
            .expect("pick default")
            .runner;
            assert_eq!(pick_default.as_deref(), Some("opus"));

            let mut sol_opts = BTreeMap::new();
            sol_opts.insert(
                "model".to_string(),
                crate::config_engine::OptionValue::String("sol".to_string()),
            );
            let pick_sol = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: Some("coordinator"),
                    runners: &candidates,
                    ordered: true,
                },
                None,
                LaunchOverrides {
                    selection: Default::default(),
                    explicit_machine: false,
                    compact_at: None,
                    options: Some(&sol_opts),
                    inherited_effort: None,
                    inline_mode: None,
                    inline_capture_provider_raw: None,
                    model_policy: None,
                    resolution_mode: LaunchResolutionMode::Launch,
                    allow_paused: false,
                    likeliest: false,
                    ..Default::default()
                },
                None,
                &LaunchAccountRequest::default(),
            )
            .expect("pick sol")
            .runner;
            assert_eq!(pick_sol.as_deref(), Some("sol"));

            let mut opus_opts = BTreeMap::new();
            opus_opts.insert(
                "model".to_string(),
                crate::config_engine::OptionValue::String("opus".to_string()),
            );
            let pick_opus = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: Some("coordinator"),
                    runners: &candidates,
                    ordered: true,
                },
                None,
                LaunchOverrides {
                    selection: Default::default(),
                    explicit_machine: false,
                    compact_at: None,
                    options: Some(&opus_opts),
                    inherited_effort: None,
                    inline_mode: None,
                    inline_capture_provider_raw: None,
                    model_policy: None,
                    resolution_mode: LaunchResolutionMode::Launch,
                    allow_paused: false,
                    likeliest: false,
                    ..Default::default()
                },
                None,
                &LaunchAccountRequest::default(),
            )
            .expect("pick opus")
            .runner;
            assert_eq!(pick_opus.as_deref(), Some("opus"));
        }
    }

    #[test]
    fn runner_selection_keeps_authorized_candidates_available() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            // a grok home with no auth.json must not be handed a launch: it dies at "Grok ACP did not advertise
            // cached_token authentication".
            with_temp_team_machine_home(|root| {
                let grok_home = root.join("grok-personal");
                std::fs::create_dir_all(&grok_home).expect("grok account home");
                write(
                    root,
                    "engine.yaml",
                    &format!(
                        "schema: 1\naccounts:\n  providers:\n    grok:\n      default_account: personal\n      accounts:\n        personal:\n          home: {}\n",
                        grok_home.display()
                    ),
                );
                write(
                    root,
                    "runners/grok-x.yaml",
                    "schema: 1\nadapter: grok\ncommand: [grok]\nmode: control\ncapture_provider_raw: false\naccount_provider: grok\npresentation:\n  label: Grok\n",
                );
                write(
                    root,
                    "runners/codex-sol.yaml",
                    &runner_yaml("codex", "codex-sol"),
                );
                let report = crate::config_engine::load_from_roots(root, None);
                let snapshot = report.snapshot.expect("valid snapshot");
                let select = || {
                    select_available_runner(
                        &snapshot,
                        RunnerSet {
                            name: Some("md"),
                            runners: &["grok-x".to_string(), "codex-sol".to_string()],
                            ordered: true,
                        },
                        None,
                        LaunchOverrides::default(),
                        None,
                        &LaunchAccountRequest::default(),
                    )
                    .expect("selection")
                };
                let signed_out = select();
                assert_eq!(signed_out.runner.as_deref(), Some("codex-sol"));
                assert!(
                signed_out
                    .skipped
                    .iter()
                    .any(|skip| skip.runner == "grok-x" && skip.reason.contains("no xAI login")),
                "skips: {}",
                format_runner_skips(&signed_out.skipped)
            );
                write(&grok_home, "auth.json", "{}");
                assert_eq!(select().runner.as_deref(), Some("codex-sol"));
                write(
                    &grok_home,
                    "auth.json",
                    r#"{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"example","user_id":"example"}}"#,
                );
                assert_eq!(select().runner.as_deref(), Some("grok-x"));
            });
        }

        {
            with_temp_team_machine_home(|root| {
                let home = root.join("codex-work");
                std::fs::create_dir(&home).unwrap();
                write(
                    root,
                    "engine.yaml",
                    &format!(
                        "schema: 1\naccounts:\n  providers:\n    codex:\n      usage_credits_enabled: true\n      default_account: work\n      accounts:\n        work:\n          home: {}\n",
                        home.display()
                    ),
                );
                write(
                    root,
                    "runners/codex.yaml",
                    "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\naccount_provider: codex\npresentation:\n  label: Codex\n",
                );
                write(
                    root,
                    "runners/shell.yaml",
                    "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\npresentation:\n  label: Shell\n",
                );
                write(
                    root,
                    "accounts/state.json",
                    r#"{"statuses":{"codex:work":{"provider":"codex","account":"work","status":"active","available_primary_percent":0,"credits_balance":38616,"last_success_ms":1,"source":"codex_app_server"}}}"#,
                );
                let report = crate::config_engine::load_from_roots(root, None);
                assert!(report.errors.is_empty(), "{:?}", report.errors);
                let snapshot = report.snapshot.expect("valid runner fixtures");
                let candidates = ["codex".to_string(), "shell".to_string()];
                let request = LaunchAccountRequest::default();
                let selected = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("credit-test"),
                        runners: &candidates,
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    None,
                    &request,
                )
                .unwrap();
                assert_eq!(selected.runner.as_deref(), Some("codex"));
                let plan = compile_from_config_with_context(
                    &snapshot,
                    compile_request(selected.runner.as_deref(), &request),
                )
                .unwrap();
                assert_eq!(
                    plan.account.unwrap().status_at_start,
                    crate::accounts::AccountStatus::Credits
                );
            });
        }

        {
            let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
            let cred_dir = tempfile::tempdir().expect("temp cred dir");
            let missing_path = cred_dir.path().join("missing_token.json");
            let custom_runner = format!(
                "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nsign_in:\n  path: {}\n  command: test-auth login\npresentation:\n  label: custom\n",
                missing_path.display()
            );
            let fallback_runner = runner_yaml("shell", "fallback");
            let snapshot = snapshot(&[
                (
                    "engine.yaml",
                    "schema: 1\nrunner_groups:\n  test_group: [custom, fallback]\n",
                ),
                ("runners/custom.yaml", &custom_runner),
                ("runners/fallback.yaml", &fallback_runner),
            ]);

            let selection = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: Some("test_group"),
                    runners: &["custom".to_string(), "fallback".to_string()],
                    ordered: true,
                },
                None,
                LaunchOverrides::default(),
                None,
                &LaunchAccountRequest::default(),
            )
            .expect("selection");

            assert_eq!(selection.runner.as_deref(), Some("fallback"));
            let custom_skip = selection
                .skipped
                .iter()
                .find(|skip| skip.runner == "custom")
                .expect("custom runner skip entry");
            assert!(
                custom_skip.reason.contains("not signed in on this machine"),
                "skip reason: {}",
                custom_skip.reason
            );
            assert!(
                custom_skip
                    .reason
                    .contains("sign in with `test-auth login`"),
                "skip reason: {}",
                custom_skip.reason
            );
        }

        {
            let bin_dir = tempfile::tempdir().expect("temp bin");
            for bin in ["grok", "claude"] {
                let path = bin_dir.path().join(bin);
                std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write dummy bin");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                        .expect("chmod dummy bin");
                }
            }
            let grok = runner_yaml("grok", "grok");
            let claude = runner_yaml("claude", "claude");
            let snapshot = snapshot(&[
                (
                    "engine.yaml",
                    "schema: 1\nrunner_groups:\n  md: [grok-high, claude-sonnet-high]\n",
                ),
                ("runners/grok-high.yaml", &grok),
                ("runners/claude-sonnet-high.yaml", &claude),
            ]);
            let local_only = crate::commands::spawn::LaunchSpec {
                who: vec!["model:grok-high".parse().unwrap()],
                ..Default::default()
            };
            let remote_capable = crate::commands::spawn::LaunchSpec {
                runner: Some("claude-sonnet-high".into()),
                ..Default::default()
            };
            assert!(local_only.requires_local_shell(&snapshot));
            assert!(!remote_capable.requires_local_shell(&snapshot));
            with_temp_team_machine_home(|_| {
                let mut env = crate::test_env::EnvGuard::new();
                let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                    .map(|dir| dir.join("bun"))
                    .find(|path| path.is_file())
                    .unwrap_or_else(crate::commands::cloud_writer::bun_program);
                env.set_var("BUN", &bun);
                env.set_var("PATH", bin_dir.path());
                let selection = select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("md"),
                        runners: &["grok-high".to_string(), "claude-sonnet-high".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides {
                        execution_target: true,
                        ..Default::default()
                    },
                    None,
                    &LaunchAccountRequest::default(),
                )
                .expect("execution target draw");
                assert_eq!(selection.runner.as_deref(), Some("claude-sonnet-high"));
                let grok_skip = selection
                    .skipped
                    .iter()
                    .find(|skip| skip.runner == "grok-high")
                    .expect("grok runner skipped");
                assert!(
                    grok_skip
                        .reason
                        .contains("execution targets require a runner with a shell hook"),
                    "unexpected skip reason: {}",
                    grok_skip.reason
                );
            });
        }
    }

    #[test]
    fn person_bypass_launches_through_paused_and_signed_out_pools() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        with_temp_team_machine_home(|home| {
            let mut env = crate::test_env::EnvGuard::new();
            for key in [
                "TM_CODEX_ACCOUNT",
                "TM_CODEX_HOME",
                "CODEX_HOME",
                "CODEX_ACTIVE_ACCOUNT",
            ] {
                env.remove_var(key);
            }
            let personal = home.join("personal");
            let work = home.join("work");
            std::fs::create_dir_all(&personal).unwrap();
            std::fs::create_dir_all(&work).unwrap();
            let engine = format!(
                "schema: 1\nmachines:\n  defaults:\n    placement: explicit\naccounts:\n  providers:\n    codex:\n      default_account: personal\n      accounts:\n        personal:\n          home: \"{}\"\n        work:\n          home: \"{}\"\n",
                personal.display(),
                work.display()
            );
            let runner = format!("{}account_provider: codex\n", runner_yaml("codex", "codex"));
            let snapshot = snapshot(&[("engine.yaml", &engine), ("runners/codex.yaml", &runner)]);
            let write_status = |personal_status: &str, work_status: &str| {
                let path = crate::paths::state_dir()
                    .unwrap()
                    .join("accounts")
                    .join("state.json");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(
                    &path,
                    format!(
                        r#"{{"statuses":{{"codex:personal":{{"provider":"codex","account":"personal","status":"{personal_status}","last_success_ms":1,"source":"codex_app_server"}},"codex:work":{{"provider":"codex","account":"work","status":"{work_status}","last_success_ms":1,"source":"codex_app_server"}}}}}}"#
                    ),
                )
                .unwrap();
            };
            let compile = |allow_paused: bool| {
                compile_from_config_with_context(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            explicit_machine: true,
                            allow_paused,
                            ..Default::default()
                        },
                        ..compile_request(Some("codex"), &LaunchAccountRequest::default())
                    },
                )
            };
            write_status("paused", "paused");
            compile(false).expect_err("an agent launch refuses an all-paused pool");
            let plan = compile(true).expect("a person launch bypasses an account pause");
            let account = plan.account.expect("resolved account");
            assert_eq!(
                account.status_at_start,
                crate::accounts::AccountStatus::Paused,
                "a person launch keeps the paused account instead of rerouting"
            );
            for (personal_status, work_status, expected_account) in [
                ("paused", "signed_out", "personal"),
                ("signed_out", "paused", "work"),
            ] {
                write_status(personal_status, work_status);
                compile(false)
                    .expect_err("an agent launch refuses when only paused/signed-out remain");
                let plan = compile(true).expect("a person launch uses the paused account");
                let account = plan.account.expect("resolved account");
                assert_eq!(account.name.as_deref(), Some(expected_account));
                assert_eq!(
                    account.status_at_start,
                    crate::accounts::AccountStatus::Paused
                );
            }
            write_status("signed_out", "signed_out");
            compile(false).expect_err("an agent still refuses an all-signed-out pool");
            let plan = compile(true).expect("a person opens the harness to sign in");
            assert_eq!(
                plan.account.unwrap().status_at_start,
                crate::accounts::AccountStatus::SignedOut
            );
        });
    }

    /// the contract of specs/model-selection.md: a contributor model never runs in a repo not cleared for it,
    /// and a group with nothing eligible says when capacity returns.
    #[test]
    fn contributor_models_stay_out_of_private_repos() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        use crate::model_selection::SelectionHints;
        let origin_repo = |root: &Path, name: &str, origin: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for args in [vec!["init", "-q"], vec!["remote", "add", "origin", origin]] {
                assert!(
                    std::process::Command::new("git")
                        .args(&args)
                        .current_dir(&dir)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            dir
        };
        let model_runner = |adapter: &str, extra: &str, flags: &str| {
            format!(
                "schema: 1\nadapter: {adapter}\ncommand: [{adapter}]\nmode: terminal\ncapture_provider_raw: false\n{extra}options:\n  model:\n    type: enum\n    label: Model\n    values:\n    - {{ value: m, label: M{flags} }}\ndefaults:\n  model: m\npresentation:\n  label: {adapter}\n"
            )
        };
        with_temp_team_machine_home(|root| {
            let claude_home = root.join("claude-work");
            let config = root.join("config");
            std::fs::create_dir_all(&claude_home).unwrap();
            write(
                &config,
                "engine.yaml",
                &format!(
                    "schema: 1\naccounts:\n  quota_refusal_ttl_ms: 60000\n  providers:\n    claude:\n      default_account: work\n      accounts:\n        work:\n          home: {}\ncontributor_repos:\n- {{ origin: github.com/acme/open, scope: all }}\n- {{ origin: github.com/acme/ask, scope: on_request }}\nrunner_groups:\n  md: [sonnet, contrib, open]\n",
                    claude_home.display()
                ),
            );
            write(
                &config,
                "runners/sonnet.yaml",
                &model_runner("claude", "account_provider: claude\n", ""),
            );
            write(
                &config,
                "runners/contrib.yaml",
                &model_runner("opencode", "", ", contributor: true"),
            );
            write(
                &config,
                "runners/open.yaml",
                &model_runner("codex", "", ", good_for: [video, vision]"),
            );
            write(
                &config,
                "runners/paid.yaml",
                &model_runner("opencode", "", ""),
            );
            write(&config, "permissions/test.yaml", test_permission());
            // half the week used a quarter of the way in: the pool burns three times too fast to last until its
            // reset, so its F is 3.
            let now = crate::events::now_ms();
            let week = 7 * 24 * 3600 * 1000u64;
            write(
                root,
                "accounts/state.json",
                &format!(
                    r#"{{"statuses":{{"claude:work":{{"provider":"claude","account":"work","status":"active","available_secondary_percent":50.0,"secondary_reset_at_ms":{},"secondary_window_ms":{week},"last_success_ms":{now},"source":"claude_usage_ax"}}}}}}"#,
                    now + week * 3 / 4
                ),
            );
            let report = crate::config_engine::load_from_roots(&config, None);
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            let snapshot = report.snapshot.expect("valid selection fixtures");
            let public = origin_repo(root, "public", "git@github.com:acme/open.git");
            let ask = origin_repo(root, "ask", "https://github.com/acme/ask");
            let private = origin_repo(root, "private", "git@github.com:acme/closed.git");
            let md = ["sonnet", "contrib", "open"].map(str::to_string);
            let select = |cwd: &Path, hints: &SelectionHints| {
                select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("md"),
                        runners: &md,
                        ordered: false,
                    },
                    None,
                    LaunchOverrides {
                        selection: Some(hints),
                        ..Default::default()
                    },
                    Some(cwd),
                    &LaunchAccountRequest::default(),
                )
                .unwrap()
            };
            let skips = |selection: &RunnerSelection| {
                selection
                    .skipped
                    .iter()
                    .map(|skip| skip.runner.clone())
                    .collect::<Vec<_>>()
            };
            let none = SelectionHints::default();

            assert!(skips(&select(&public, &none)).is_empty());

            let refused = select(&private, &none);
            assert_eq!(skips(&refused), ["contrib"]);
            assert!(
                refused.skipped.iter().any(|skip| skip.runner == "contrib"
                    && skip.reason == "contributor, repo not cleared"),
                "{:?}",
                refused.skipped
            );

            let ask_first = select(&ask, &none);
            assert!(
                ask_first.skipped.iter().any(|skip| skip.runner == "contrib"
                    && skip.reason
                        == "contributor, repo clears only on request; pass --contributor"),
                "{:?}",
                ask_first.skipped
            );
            let requested = SelectionHints {
                contributor: true,
                ..Default::default()
            };
            assert!(skips(&select(&ask, &requested)).is_empty());
            let private_flag = SelectionHints {
                private: true,
                contributor: true,
                ..Default::default()
            };
            assert_eq!(skips(&select(&public, &private_flag)), ["contrib"]);

            let video = SelectionHints {
                need: vec!["video".to_string()],
                ..Default::default()
            };
            let selected = select(&public, &video);
            assert_eq!(selected.runner.as_deref(), Some("open"));
            assert_eq!(skips(&selected), ["sonnet", "contrib"]);

            let compile = |cwd: &Path| {
                compile_from_config_with_context(
                    &snapshot,
                    LaunchCompileRequest {
                        overrides: LaunchOverrides {
                            selection: Some(&none),
                            ..Default::default()
                        },
                        cwd: Some(cwd),
                        ..compile_request(Some("contrib"), &LaunchAccountRequest::default())
                    },
                )
            };
            assert!(compile(&public).is_ok());
            let error = compile(&private).unwrap_err().to_string();
            assert!(error.contains("contributor, repo not cleared"), "{error}");

            let reset = now + 3 * 3600 * 1000;
            crate::accounts::store_quota_refusal(
                &AccountProvider::parse("claude").expect("configured provider"),
                "work",
                crate::accounts::QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "usage limit reached".to_string(),
                    reset_at_ms: Some(reset),
                },
            )
            .unwrap();
            let spent = select_available_runner(
                &snapshot,
                RunnerSet {
                    name: Some("md"),
                    runners: &["sonnet".to_string()],
                    ordered: true,
                },
                None,
                LaunchOverrides::default(),
                Some(&public),
                &LaunchAccountRequest::default(),
            )
            .unwrap();
            assert_eq!(spent.runner, None);
            let message = format_runner_skips(&spent.skipped);
            assert!(
                message.contains(&crate::timeutil::format_timestamp_utc(reset)),
                "{message}"
            );

            // a paid API runner has no pool: its empty balance holds the runner out of groups until a call on it
            // succeeds.
            let paid = || {
                select_available_runner(
                    &snapshot,
                    RunnerSet {
                        name: Some("paid"),
                        runners: &["paid".to_string()],
                        ordered: true,
                    },
                    None,
                    LaunchOverrides::default(),
                    Some(&public),
                    &LaunchAccountRequest::default(),
                )
                .unwrap()
            };
            assert_eq!(paid().runner.as_deref(), Some("paid"));
            crate::accounts::record_runner_quota_refusal("paid", "AI.Error: Insufficient Balance")
                .unwrap();
            let empty = paid();
            assert_eq!(empty.runner, None);
            assert!(
                format_runner_skips(&empty.skipped).contains("Insufficient Balance"),
                "{:?}",
                empty.skipped
            );
            crate::accounts::clear_runner_quota_refusal("paid").unwrap();
            assert_eq!(paid().runner.as_deref(), Some("paid"));
        });
    }

    #[test]
    fn capacity_selection_falls_through_an_unusable_provider_account() {
        let (_home_guard, _home) = crate::test_env::EnvGuard::temp_state_home();
        {
            with_temp_team_machine_home(|root| {
                let codex_home = root.join("codex-work");
                let claude_home = root.join("claude-work");
                let config = root.join("config");
                std::fs::create_dir_all(&codex_home).expect("codex account home");
                std::fs::create_dir_all(&claude_home).expect("claude account home");
                write(
                    &config,
                    "engine.yaml",
                    &format!(
                        "schema: 1\naccounts:\n  quota_refusal_ttl_ms: 60000\n  providers:\n    codex:\n      accounts:\n        work:\n          home: {}\n    claude:\n      accounts:\n        work:\n          home: {}\n",
                        codex_home.display(),
                        claude_home.display()
                    ),
                );
                write(
                    &config,
                    "runners/codex.yaml",
                    "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\naccount_provider: codex\npresentation:\n  label: Codex\n",
                );
                write(
                    &config,
                    "runners/claude.yaml",
                    "schema: 1\nadapter: claude\ncommand: [claude]\nmode: control\ncapture_provider_raw: true\naccount_provider: claude\npresentation:\n  label: Claude\n",
                );
                write(
                    root,
                    "accounts/state.json",
                    r#"{"statuses":{"codex:work":{"provider":"codex","account":"work","status":"rate_limited","last_success_ms":1,"source":"codex_app_server"}}}"#,
                );
                let report = crate::config_engine::load_from_roots(&config, None);
                let snapshot = report.snapshot.expect("valid snapshot");
                let request = LaunchAccountRequest {
                    selector: Some("work".to_string()),
                    ..Default::default()
                };
                let select = || {
                    select_available_runner(
                        &snapshot,
                        RunnerSet {
                            name: None,
                            runners: &["codex".to_string(), "claude".to_string()],
                            ordered: true,
                        },
                        None,
                        LaunchOverrides::default(),
                        None,
                        &request,
                    )
                    .expect("capacity selection")
                    .runner
                };
                assert_eq!(select().as_deref(), Some("codex"));
                crate::accounts::store_quota_refusal(
                    &AccountProvider::parse("codex").expect("configured provider"),
                    "work",
                    crate::accounts::QuotaRefusal {
                        model: None,
                        provider_event: true,
                        observed_at_ms: crate::session::now_ms(),
                        message: "You've hit your usage limit".to_string(),
                        reset_at_ms: None,
                    },
                )
                .expect("record an actual refused request");
                assert_eq!(select().as_deref(), Some("claude"));
            });
        }

        {
            let cred_dir = tempfile::tempdir().expect("temp cred dir");
            let cred_path = cred_dir.path().join("antigravity-oauth-token");
            let runner_content = format!(
                "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nsign_in:\n  path: {}\n  command: custom-cli login\npresentation:\n  label: custom\n",
                cred_path.display()
            );
            let snapshot = snapshot(&[("runners/custom.yaml", &runner_content)]);

            let request = LaunchAccountRequest::default();
            let err = compile_isolated(&snapshot, compile_request(Some("custom"), &request))
                .expect_err("runner with missing credential must refuse");

            let err_msg = err.to_string();
            assert!(
                err_msg.contains("runner `custom` is not signed in on this machine"),
                "expected error naming missing sign-in: {err_msg}"
            );
            assert!(
                err_msg.contains("antigravity-oauth-token` is missing"),
                "expected error naming missing file: {err_msg}"
            );
            assert!(
                err_msg.contains("sign in with `custom-cli login`"),
                "expected error naming fix command: {err_msg}"
            );

            compile_isolated(
                &snapshot,
                LaunchCompileRequest {
                    overrides: LaunchOverrides {
                        allow_paused: true,
                        ..Default::default()
                    },
                    ..compile_request(Some("custom"), &request)
                },
            )
            .expect("a person can launch with a missing credential");

            std::fs::write(&cred_path, b"{}").expect("write credential");
            let plan = compile_isolated(&snapshot, compile_request(Some("custom"), &request))
                .expect("present credential must launch");
            assert_eq!(plan.runner.as_deref(), Some("custom"));
        }

        {
            let mut env = crate::test_env::EnvGuard::new();
            env.set_temp_state_home();
            for key in [
                "TM_CODEX_ACCOUNT",
                "CODEX_ACTIVE_ACCOUNT",
                "TM_CODEX_HOME",
                "CODEX_HOME",
            ] {
                env.remove_var(key);
            }
            let root = tempfile::tempdir().expect("temp root");
            let account_home = root.path().join("my-account");
            std::fs::create_dir_all(&account_home).expect("create account home");
            let cred_path = account_home.join("account_auth.json");

            let engine = format!(
                "schema: 1\naccounts:\n  providers:\n    codex:\n      default_account: personal\n      accounts:\n        personal:\n          home: {}\n          sign_in:\n            path: account_auth.json\n            command: codex auth login\n",
                account_home.display()
            );
            let runner = "schema: 1\nadapter: codex\ncommand: [codex]\nmode: control\ncapture_provider_raw: true\naccount_provider: codex\npresentation:\n  label: testrunner\n";
            let snapshot = snapshot(&[
                ("engine.yaml", &engine),
                ("runners/testrunner.yaml", runner),
            ]);

            let request = LaunchAccountRequest::default();
            let err = compile_isolated(&snapshot, compile_request(Some("testrunner"), &request))
                .expect_err("missing account credential must refuse");

            let err_msg = err.to_string();
            assert!(
                err_msg.contains("codex account `personal` is not signed in on this machine"),
                "{err_msg}"
            );
            assert!(
                err_msg.contains("sign in with `codex auth login`"),
                "{err_msg}"
            );

            std::fs::write(&cred_path, b"{}").expect("write credential");
            let plan = compile_isolated(&snapshot, compile_request(Some("testrunner"), &request))
                .expect("present account credential must succeed");
            assert_eq!(plan.runner.as_deref(), Some("testrunner"));
        }

        {
            let root = tempfile::tempdir().expect("config root");
            write(
                root.path(),
                "runners/empty.yaml",
                "schema: 1\nadapter: shell\ncommand: [sh]\nmode: terminal\ncapture_provider_raw: false\nsign_in:\n  path: \"\"\n  command: some login\npresentation:\n  label: empty\n",
            );
            let report = crate::config_engine::load_from_roots(root.path(), None);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|error| error.message.contains("at least one credential path")),
                "errors: {:?}",
                report.errors
            );
        }
    }
}
