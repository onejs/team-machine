use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config_engine::{OptionValue, ResolvedRunnerSchema};
use crate::harness::Harness;
use crate::session::{self, SessionKind, SessionRecord};
use crate::state::State;

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum SessionSettings {
    Restart(RestartSettings),
    FinalUpdates(FinalUpdatesSettings),
    Runner(SessionSettingsRequest),
    Attention(AttentionSettings),
}

/// the person's Needs attention triage for this chat (see `ChatControls`)
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AttentionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_settled_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_snooze_until_ms: Option<u64>,
}

/// "Send final messages to me": the last assistant message of each completed
/// turn reaches the owner as an update.
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FinalUpdatesSettings {
    pub final_updates: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestartSettings {
    pub restart_policy: session::RestartPolicy,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum SettingsResult {
    Restart(RestartSettings),
    FinalUpdates(FinalUpdatesSettings),
    Runner(SessionSettingsResponse),
    Attention(AttentionSettings),
}

pub fn apply(
    id: &str,
    settings: SessionSettings,
    actor: &crate::authorization::Actor,
) -> Result<SettingsResult> {
    let mut record = session::load_record(id)?;
    match settings {
        SessionSettings::Runner(request) => {
            update_live_session(&mut record, request, actor).map(SettingsResult::Runner)
        }
        SessionSettings::Restart(settings) => {
            set_chat_control(&record, |controls| {
                controls.restart_policy = Some(settings.restart_policy)
            })?;
            Ok(SettingsResult::Restart(settings))
        }
        SessionSettings::FinalUpdates(settings) => {
            set_chat_control(&record, |controls| {
                controls.final_updates = Some(settings.final_updates)
            })?;
            Ok(SettingsResult::FinalUpdates(settings))
        }
        // any chat the person reads can be triaged, agent or not
        SessionSettings::Attention(settings) => {
            session::mutate_record(&record.id, |record| {
                let mut controls = record.chat_controls;
                if let Some(ms) = settings.attention_settled_ms {
                    controls.attention_settled_ms = Some(ms);
                }
                if let Some(ms) = settings.attention_snooze_until_ms {
                    controls.attention_snooze_until_ms = Some(ms);
                }
                record.set_chat_controls(controls)
            })??;
            Ok(SettingsResult::Attention(settings))
        }
    }
}

fn set_chat_control(
    record: &SessionRecord,
    change: impl FnOnce(&mut session::ChatControls),
) -> Result<()> {
    if record.kind != SessionKind::Worker || record.harness == Harness::Shell {
        bail!("session `{}` is not an agent", record.id);
    }
    session::mutate_record(&record.id, |record| {
        let mut controls = record.chat_controls;
        change(&mut controls);
        record.set_chat_controls(controls)
    })??;
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionSettingsRequest {
    pub runner: String,
    #[serde(default)]
    pub options: BTreeMap<String, OptionValue>,
    /// stop the running turn, change the settings, then have the agent continue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct SessionSettingsResponse {
    pub runner: String,
    pub options: BTreeMap<String, OptionValue>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub applies: crate::control::SettingsTiming,
}

pub fn update_live_session(
    record: &mut SessionRecord,
    request: SessionSettingsRequest,
    actor: &crate::authorization::Actor,
) -> Result<SessionSettingsResponse> {
    if record.kind != SessionKind::Worker || !session::is_record_live(record) {
        bail!("session `{}` is not a live worker", record.id);
    }
    if record
        .wrapper_protocol_version
        .is_none_or(|version| version < session::WRAPPER_PROTOCOL_LIVE_SETTINGS)
    {
        bail!(
            "session `{}` started before live model settings were installed; start a new session to use them",
            record.id
        );
    }

    let cwd = session::config_resolution_cwd(record);
    let snapshot = crate::config_engine::runtime_snapshot(cwd)?;
    let runner = snapshot
        .runners
        .get(request.runner.trim())
        .with_context(|| format!("unknown runner `{}`", request.runner))?;
    let public_runner = snapshot
        .public_runner_catalog()
        .runners
        .into_iter()
        .find(|candidate| candidate.id == runner.id)
        .expect("every resolved runner has a public catalog entry");
    if !public_runner.available {
        bail!(
            "runner `{}` is unavailable: {}",
            runner.qualified_id,
            public_runner
                .unavailable_reason
                .as_deref()
                .unwrap_or("configured requirements are not available")
        );
    }
    if let Some(account) = record
        .launch_account
        .as_ref()
        .and_then(|metadata| metadata.name.as_deref())
        && !public_runner.account_ids.iter().any(|id| id == account)
    {
        bail!(
            "runner `{}` is not configured for this session's `{account}` account",
            runner.qualified_id
        );
    }

    let mut options = runner.value.defaults.clone();
    // an app that predates the choice sends the rest of the recipe without it.
    if let Some(current) = record.runner_options.get("approval")
        && runner
            .value
            .options
            .get("approval")
            .is_some_and(|schema| crate::config_engine::option_accepts(schema, current))
    {
        options.insert("approval".to_string(), current.clone());
    }
    for (id, value) in request.options {
        let schema = runner.value.options.get(&id).with_context(|| {
            format!(
                "runner `{}` does not expose option `{id}`",
                runner.qualified_id
            )
        })?;
        let value = match value {
            crate::config_engine::OptionValue::String(raw) => {
                crate::config_engine::resolve_enum_value(schema, &raw)
                    .unwrap_or(crate::config_engine::OptionValue::String(raw))
            }
            other => other,
        };
        if !crate::config_engine::option_accepts(schema, &value) {
            bail!(
                "runner `{}` option `{id}` does not accept `{value}`",
                runner.qualified_id
            );
        }
        options.insert(id, value);
    }
    crate::config_engine::drop_unavailable_options(&runner.value.options, &mut options);
    let compatibility =
        crate::config_engine::option_compatibility_errors(&runner.value.options, &options);
    if !compatibility.is_empty() {
        bail!(
            "runner `{}`: {}",
            runner.qualified_id,
            compatibility.join("; ")
        );
    }

    let selected_harness = runner.value.resolve_harness(&options)?;
    let target_harness = Harness::parse(&selected_harness.adapter).with_context(|| {
        format!(
            "runner `{}` adapter `{}` is not a live harness",
            runner.qualified_id, selected_harness.adapter
        )
    })?;
    if target_harness != record.harness {
        bail!(
            "session `{}` runs {}; changing to the {} harness requires a new session",
            record.id,
            record.harness.as_str(),
            target_harness.as_str()
        );
    }
    let mut target_command = selected_harness.command;
    let mut encoded_options = options.clone();
    if runner.value.has_selectable_harness() {
        encoded_options.remove("harness");
    }
    let mut target_environment = crate::launch_plan::resolve_launch_env(
        &runner.id,
        &selected_harness.environment,
        crate::launch_plan::LaunchResolutionMode::Launch,
    )?;
    crate::launch_plan::apply_runner_options(
        &mut target_command,
        &mut target_environment,
        &selected_harness.adapter,
        &encoded_options,
        &runner.value.options,
    )?;
    let blocked_models = crate::policy::load_blocked_models_for(cwd)?;
    let extra = match options.get("model") {
        Some(OptionValue::String(model)) => vec![model.clone()],
        _ => Vec::new(),
    };
    crate::launch_plan::enforce_blocked_models_with_extra(
        &blocked_models,
        &target_command,
        &target_environment,
        &extra,
        actor.kind.is_human(),
    )?;

    for id in runner
        .value
        .options
        .keys()
        .chain(record.runner_options.keys())
    {
        if matches!(
            id.as_str(),
            "harness" | "model" | "effort" | "service-tier" | "approval"
        ) {
            continue;
        }
        if options.get(id) != record.runner_options.get(id) {
            bail!(
                "changing option `{id}` requires a new session; only model, effort and approval can change live"
            );
        }
    }

    let string_option = |id: &str| match options.get(id) {
        Some(OptionValue::String(value)) => Some(value.clone()),
        _ => None,
    };
    let model = string_option("model");
    let effort = string_option("effort");
    let service_tier = string_option("service-tier");
    let mut reason = format!(
        "settings changed: model {} -> {}; effort {} -> {}",
        record.model.as_deref().unwrap_or("default"),
        model.as_deref().unwrap_or("default"),
        record.effort.as_deref().unwrap_or("default"),
        effort.as_deref().unwrap_or("default")
    );
    let previous_service_tier = record.runner_options.get("service-tier");
    let service_tier_changed = previous_service_tier != options.get("service-tier");
    if service_tier_changed {
        let previous = previous_service_tier
            .map(ToString::to_string)
            .unwrap_or_else(|| "default".to_string());
        reason.push_str(&format!(
            "; service-tier {previous} -> {}",
            service_tier.as_deref().unwrap_or("default")
        ));
    }
    let model_update = (options.get("model") != record.runner_options.get("model"))
        .then(|| model.clone())
        .flatten();
    let effort_update = (options.get("effort") != record.runner_options.get("effort"))
        .then(|| effort.clone())
        .flatten();
    let service_tier_update = service_tier_changed.then(|| service_tier.clone()).flatten();
    let effective_approval = |chosen: &BTreeMap<String, OptionValue>| {
        chosen
            .get("approval")
            .or_else(|| runner.value.defaults.get("approval"))
            .and_then(|value| match value {
                OptionValue::String(value) => Some(value.clone()),
                _ => None,
            })
    };
    let previous_approval = effective_approval(&record.runner_options);
    let approval_update =
        effective_approval(&options).filter(|next| previous_approval.as_ref() != Some(next));
    if let Some(next) = &approval_update {
        if actor.kind == crate::authorization::ActorKind::AgentSession {
            bail!("an agent cannot change what a chat may do without asking");
        }
        reason.push_str(&format!(
            "; approval {} -> {next}",
            previous_approval.as_deref().unwrap_or("default")
        ));
    }
    let mut applies = crate::control::SettingsTiming::Now;
    if model_update.is_some()
        || effort_update.is_some()
        || service_tier_update.is_some()
        || approval_update.is_some()
    {
        let stopped = request.interrupt && stop_running_turn(record)?;
        let changed = crate::control::update_settings(
            &record.socket_path,
            model_update,
            effort_update,
            service_tier_update,
            approval_update,
        );
        if stopped {
            crate::commands::control_verbs::resume_single_receipt(&record.id, Some("Continue"))?;
        }
        applies = changed?;
    }

    record.runner = Some(runner.id.clone());
    record.runner_mode = Some(runner.value.mode);
    record.runner_options = options.clone();
    record.runner_schema = Some(ResolvedRunnerSchema {
        presentation: runner.value.resolved_presentation(),
        options: runner.value.options.clone(),
    });
    record.config_revision = Some(snapshot.revision.clone());
    record.model = model.clone();
    record.effort = effort.clone();
    if let Some(account) = &mut record.launch_account {
        account.service_tier = service_tier;
    }
    session::write_record(record)?;
    crate::events::record_action(
        &record.id,
        &record.scope,
        &record.events_path,
        crate::events::SessionActionKind::Command,
        crate::events::ActionActor::from(actor),
        crate::events::ActionCause::Direct {
            reason: Some(reason),
        },
        None,
    )?;

    Ok(SessionSettingsResponse {
        runner: runner.id.clone(),
        options,
        model,
        effort,
        applies,
    })
}

/// true once a running turn was interrupted, so the agent is owed a continue even when its end was not seen in time; false when nothing was running.
fn stop_running_turn(record: &SessionRecord) -> Result<bool> {
    let running = || {
        session::load_record(&record.id).map(|mut current| {
            session::enrich_delivery_state_from_events(&mut current);
            matches!(
                current.state,
                State::Running | State::Thinking | State::ToolCall
            )
        })
    };
    if !running()? {
        return Ok(false);
    }
    crate::commands::control_verbs::interrupt(&crate::commands::control_verbs::Target::Session(
        record.id.clone(),
    ))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while running().unwrap_or(false) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(true)
}
