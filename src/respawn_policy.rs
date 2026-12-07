use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::authorization::Actor;
use crate::commands::spawn::SpawnRequest;
use crate::config_engine::OptionValue;
use crate::session::SessionRecord;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RespawnVerdict {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RespawnPolicyDecision {
    pub decision: RespawnVerdict,
    pub reason: String,
}

#[derive(Serialize)]
struct EndpointState<'a> {
    model: Option<&'a str>,
    model_rank: Option<u8>,
    account: Option<&'a str>,
    provider: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherited_successor: Option<bool>,
}

#[derive(Serialize)]
struct RespawnPolicyState<'a> {
    session_id: &'a str,
    session_state: &'a str,
    has_conversation_turns: bool,
    actor_kind: &'static str,
    speaks_for_a_person: bool,
    handoff: bool,
    before: EndpointState<'a>,
    after: EndpointState<'a>,
}

#[derive(Serialize)]
struct RespawnPolicyRequest {
    operation: &'static str,
    confirm_model_change: bool,
    has_account_authority: bool,
}

pub(crate) struct RespawnCheck<'a> {
    pub record: &'a SessionRecord,
    pub resolved: &'a SpawnRequest,
    pub actor: &'a Actor,
    pub handoff: bool,
    pub confirm_model_change: bool,
    pub account_authority: Option<&'a str>,
    pub inherited_successor: Option<&'a str>,
}

fn before_model(record: &SessionRecord) -> Option<&str> {
    record
        .model
        .as_deref()
        .or_else(|| {
            record
                .launch_receipt
                .as_ref()
                .and_then(|receipt| receipt.model.as_deref())
        })
        .or_else(|| match record.runner_options.get("model") {
            Some(OptionValue::String(model)) => Some(model.as_str()),
            _ => None,
        })
}

fn after_model(resolved: &SpawnRequest) -> Option<String> {
    let options: BTreeMap<String, OptionValue> = resolved
        .env
        .get("TM_RUNNER_OPTIONS")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    match options.get("model") {
        Some(OptionValue::String(model)) => Some(model.clone()),
        _ => None,
    }
}

/// Ask `rules/respawn.ts` whether a respawn or handoff may change model or account.
pub(crate) fn evaluate(check: RespawnCheck<'_>) -> Result<()> {
    let cwd = check
        .resolved
        .cwd
        .as_deref()
        .unwrap_or_else(|| crate::session::config_resolution_cwd(check.record));
    let ranks = tm_policy::load_model_settings_for(cwd)
        .map(|settings| settings.ranks)
        .unwrap_or_default();
    let before_m = before_model(check.record);
    let after_m = after_model(check.resolved);
    let before_rank = before_m.and_then(|m| crate::codex_modal::model_tier_rank_with(m, &ranks));
    let after_rank = after_m
        .as_deref()
        .and_then(|m| crate::codex_modal::model_tier_rank_with(m, &ranks));
    let before_account = check
        .record
        .launch_account
        .as_ref()
        .and_then(|account| account.name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let before_provider = check
        .record
        .launch_account
        .as_ref()
        .map(|account| account.provider.as_str());
    let after_account = check
        .resolved
        .launch_account
        .as_ref()
        .and_then(|account| account.name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let after_provider = check
        .resolved
        .launch_account
        .as_ref()
        .map(|account| account.provider.as_str());

    let state = RespawnPolicyState {
        session_id: &check.record.id,
        session_state: check.record.state.as_str(),
        has_conversation_turns: check.record.harness.has_conversation_turns(),
        actor_kind: check.actor.kind.as_str(),
        speaks_for_a_person: crate::events::ActionActor::from(check.actor).speaks_for_a_person(),
        handoff: check.handoff,
        before: EndpointState {
            model: before_m,
            model_rank: before_rank,
            account: before_account,
            provider: before_provider,
            inherited_successor: None,
        },
        after: EndpointState {
            model: after_m.as_deref(),
            model_rank: after_rank,
            account: after_account,
            provider: after_provider,
            inherited_successor: Some(
                check
                    .inherited_successor
                    .is_some_and(|successor| after_m.as_deref() == Some(successor)),
            ),
        },
    };
    let request = RespawnPolicyRequest {
        operation: "respawn_policy",
        confirm_model_change: check.confirm_model_change,
        has_account_authority: check
            .account_authority
            .is_some_and(|text| !text.trim().is_empty()),
    };
    let decision: RespawnPolicyDecision =
        crate::policy_command::decide("respawn", &state, &request)?;
    match decision.decision {
        RespawnVerdict::Allow => Ok(()),
        RespawnVerdict::Deny => bail!("{}", decision.reason),
    }
}
