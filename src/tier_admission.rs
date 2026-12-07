//! Apply configured runner tier rules to new launches and inherited respawn options.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::config_engine::{EffectiveConfigSnapshot, OptionValue};

/// The configured size ladder plus the caller agent session's rung on it,
/// as enforce sees them. `NO_TIER_CALLER` is the empty ladder with no rung.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TierCaller<'a> {
    pub sizes: &'a [crate::policy::ModelSize],
    pub caller_size: Option<usize>,
}

#[cfg(test)]
pub(crate) const NO_TIER_CALLER: TierCaller<'static> = TierCaller {
    sizes: &[],
    caller_size: None,
};

/// Refuse an explicit xl-tier launch before it plans. `models` are the
/// effective serving candidates (command model, runner ids, option model);
/// `effort` is the effective `effort` option when the runner exposes one.
/// Human callers bypass rules with `except_human`; launches through
/// `tm run --agent` whose definition explicitly names the runner bypass rules
/// with `allow_named_agent`. A rule with no `effort_regex` matches the model
/// at every effort. `caller` carries the configured ladder and the caller
/// agent session's rung: a rule with `authority_sizes_above_caller` lets
/// documented authority through only within that many rungs above it.
pub(crate) fn enforce_tier_rules(
    rules: &[crate::policy::TierRule],
    models: &[String],
    effort: Option<&str>,
    human: bool,
    via_named_agent: bool,
    tier_authority: Option<&str>,
    caller: TierCaller<'_>,
) -> Result<()> {
    let TierCaller { sizes, caller_size } = caller;
    if rules.is_empty() || models.is_empty() {
        return Ok(());
    }
    crate::policy::validate_tier_rules(rules)?;
    let documented = tier_authority.is_some_and(|text| !text.trim().is_empty());
    let applicable = rules.iter().filter(|rule| {
        !(rule.except_human && human
            || rule.allow_named_agent && via_named_agent
            || rule.allow_documented_authority
                && documented
                && rule.authority_sizes_above_caller.is_none())
    });
    for model in models {
        for rule in applicable.clone() {
            if !regex::Regex::new(&rule.model_regex)?.is_match(model) {
                continue;
            }
            if let Some(pattern) = rule.effort_regex.as_deref() {
                let Some(effort) = effort else {
                    continue;
                };
                if !regex::Regex::new(pattern)?.is_match(effort) {
                    continue;
                }
            }
            let target_size = crate::policy::model_size_index(sizes, Some(model), effort);
            if rule.allow_documented_authority
                && documented
                && let Some(above) = rule.authority_sizes_above_caller
                && let Some(caller) = caller_size
                && let Some(target) = target_size
                && target <= caller + usize::from(above)
            {
                continue;
            }
            let reason = rule
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|reason| !reason.is_empty())
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            let effort_cell = effort.unwrap_or("default");
            let size_note = rule.authority_sizes_above_caller.map_or_else(
                String::new,
                |above| {
                    let name = |index: Option<usize>| {
                        index
                            .and_then(|index| crate::policy::model_size_names(sizes).nth(index))
                            .unwrap_or("unknown")
                    };
                    format!(
                        " (documented authority covers at most {above} size(s) above caller size `{}`; target size `{}`)",
                        name(caller_size),
                        name(target_size)
                    )
                },
            );
            let approval = match (rule.allow_documented_authority, rule.allow_named_agent) {
                (true, true) => {
                    "--tier-authority <owner quote or approved plan path>, a human direction or an agent definition that explicitly names this runner"
                }
                (true, false) => {
                    "--tier-authority <owner quote or approved plan path> or a human direction"
                }
                (false, true) => {
                    "a human direction or an agent definition that explicitly names this runner"
                }
                (false, false) => "a human direction",
            };
            bail!(
                "spawn blocked by policy runner.tier_rules rule `{}`: use {} instead; effective model `{model}` effort `{effort_cell}`{reason}{size_note} (xl-tier needs {approval})",
                rule.name,
                rule.use_instead
            );
        }
    }
    Ok(())
}

/// The tier rules configured for `cwd` that bind this caller, with the
/// configured size ladder and the caller agent session's own rung on it.
#[derive(Debug, Default)]
pub(crate) struct CallerTierContext {
    pub rules: Vec<crate::policy::TierRule>,
    pub sizes: Vec<crate::policy::ModelSize>,
    pub caller_size: Option<usize>,
}

pub(crate) fn tier_context_for_caller(
    cwd: &std::path::Path,
    actor: &crate::authorization::Actor,
) -> Result<CallerTierContext> {
    let crate::policy::TierAdmissionPolicy {
        rules,
        sizes,
        allowed_models,
    } = crate::policy::load_tier_admission_for(cwd)?;
    let (rules, caller_size) = filter_tier_rules_for_caller(rules, &allowed_models, &sizes, actor)?;
    Ok(CallerTierContext {
        rules,
        sizes,
        caller_size,
    })
}

// a runner launch records its effort only in its command, not `effort`.
pub(crate) fn caller_effort(record: &crate::session::SessionRecord) -> Option<&str> {
    record
        .effort
        .as_deref()
        .or_else(|| crate::session::efforts_from_command(&record.command).next())
}

/// Drop the rules that do not bind this caller: a rule with
/// `agent_caller_except_regex` binds only agent sessions whose agent id
/// misses the regex, and a rule with `unless_large_caller` binds
/// only agent sessions whose own model and effort are not large. An
/// unreadable caller record stays bound. A rule's
/// `authority_sizes_above_caller` cap binds only local agent sessions: for
/// other callers it is cleared, since a remote caller's home daemon already
/// applied it against the real record. Returns the caller session's rung on
/// `sizes` alongside the kept rules.
fn filter_tier_rules_for_caller(
    rules: Vec<crate::policy::TierRule>,
    large_models: &[crate::policy::ModelEffortRule],
    sizes: &[crate::policy::ModelSize],
    actor: &crate::authorization::Actor,
) -> Result<(Vec<crate::policy::TierRule>, Option<usize>)> {
    if rules.iter().all(|rule| {
        rule.agent_caller_except_regex.is_none()
            && !rule.unless_large_caller
            && rule.authority_sizes_above_caller.is_none()
    }) {
        return Ok((rules, None));
    }
    // a caller on another machine has no record here; its home daemon already
    // enforced these rules against its real record before forwarding.
    let local_agent = actor.kind == crate::authorization::ActorKind::AgentSession
        && !actor.machine_id.as_deref().is_some_and(|machine| {
            crate::machine::this_machine_id().is_some_and(|this| this != machine)
        });
    let record = local_agent
        .then(|| crate::session::load_record(&actor.id).ok())
        .flatten();
    let agent = record.as_ref().and_then(|record| record.agent.as_deref());
    let model = record.as_ref().and_then(|record| record.model.as_deref());
    let effort = record.as_ref().and_then(caller_effort);
    let large_caller = crate::policy::model_effort_allowed(large_models, model, effort);
    let caller_size = crate::policy::model_size_index(sizes, model, effort);
    let mut kept = Vec::with_capacity(rules.len());
    for mut rule in rules {
        if let Some(pattern) = rule.agent_caller_except_regex.as_deref() {
            let exempt = regex::Regex::new(pattern)?;
            if !local_agent || agent.is_some_and(|agent| exempt.is_match(agent)) {
                continue;
            }
        }
        if rule.unless_large_caller {
            if !local_agent || large_caller {
                continue;
            }
            let model = model.unwrap_or("unknown");
            let effort = effort.unwrap_or("default");
            let binds = format!(
                "it binds this session because its own model `{model}` at effort `{effort}` is not large under privilege.allowed_models; ask your parent to launch it"
            );
            rule.reason = Some(match rule.reason.as_deref().map(str::trim) {
                Some(reason) if !reason.is_empty() => format!("{reason}; {binds}"),
                _ => binds,
            });
        }
        if !local_agent {
            rule.authority_sizes_above_caller = None;
        }
        kept.push(rule);
    }
    Ok((kept, caller_size))
}

/// Pick the highest supported lower effort if the inherited pair needs a downgrade.
pub(crate) fn normalize_respawn_options(
    snapshot: &EffectiveConfigSnapshot,
    runner_id: &str,
    inherited: &BTreeMap<String, OptionValue>,
    context: &CallerTierContext,
    human: bool,
    via_named_agent: bool,
    tier_authority: Option<&str>,
) -> Result<BTreeMap<String, OptionValue>> {
    if human || via_named_agent || context.rules.is_empty() {
        return Ok(inherited.clone());
    }
    let option = |name| match inherited.get(name) {
        Some(OptionValue::String(value)) if !value.trim().is_empty() => Some(value.trim()),
        _ => None,
    };
    let (Some(model), Some(effort)) = (option("model"), option("effort")) else {
        return Ok(inherited.clone());
    };
    let models = [model.to_string()];
    // normalization only ever probes the inherited pair and efforts below it,
    // so the relative cap is measured from the predecessor's own rung: an
    // unchanged successor continues an admission that already happened, and
    // a smaller caller restarting it is not an escalation.
    let probe_caller = TierCaller {
        sizes: &context.sizes,
        caller_size: crate::policy::model_size_index(&context.sizes, Some(model), Some(effort))
            .or(context.caller_size),
    };
    let authorized = |effort| {
        enforce_tier_rules(
            &context.rules,
            &models,
            Some(effort),
            false,
            false,
            tier_authority,
            probe_caller,
        )
        .is_ok()
    };
    if authorized(effort) {
        return Ok(inherited.clone());
    }
    let (configured, _) = crate::launch_plan::configured_runner(snapshot, runner_id)
        .with_context(|| format!("unknown runner `{runner_id}` for tier normalization"))?;
    let supported: Vec<_> = configured
        .value
        .options
        .get("effort")
        .into_iter()
        .flat_map(|schema| &schema.values)
        .filter_map(|choice| match &choice.value {
            OptionValue::String(value) => Some(value.as_str()),
            OptionValue::Boolean(_) => None,
        })
        .collect();
    // runner choices are ordered by their author, from lower to higher effort.
    let Some(current) = supported.iter().position(|value| value == &effort) else {
        bail!("runner `{runner_id}` inherited unknown effort `{effort}`");
    };
    for candidate in supported[..current].iter().rev() {
        if !authorized(candidate) {
            continue;
        }
        let mut normalized = inherited.clone();
        normalized.insert(
            "effort".to_string(),
            OptionValue::String(candidate.to_string()),
        );
        let errors = crate::config_engine::option_compatibility_errors(
            &configured.value.options,
            &normalized,
        );
        if !errors.is_empty() {
            continue;
        }
        return Ok(normalized);
    }
    bail!(
        "runner `{runner_id}` model `{model}` effort `{effort}` is xl-tier and has no authorized lower effort for this caller; respawn needs a human direction"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::TierRule;

    fn tier_rule(model_regex: &str, effort_regex: Option<&str>) -> TierRule {
        TierRule {
            name: "test-tier".to_string(),
            model_regex: model_regex.to_string(),
            effort_regex: effort_regex.map(str::to_string),
            use_instead: "--group lg".to_string(),
            reason: Some("test tier".to_string()),
            except_human: true,
            allow_named_agent: true,
            allow_documented_authority: true,
            agent_caller_except_regex: None,
            unless_large_caller: false,
            authority_sizes_above_caller: None,
        }
    }

    fn enforce(
        rules: &[TierRule],
        models: &[String],
        effort: Option<&str>,
        human: bool,
        via_named_agent: bool,
        tier_authority: Option<&str>,
    ) -> Result<()> {
        enforce_tier_rules(
            rules,
            models,
            effort,
            human,
            via_named_agent,
            tier_authority,
            NO_TIER_CALLER,
        )
    }

    fn default_rules() -> Vec<TierRule> {
        crate::test_policy::example_tier_rules()
    }

    #[test]
    fn documented_authority_covers_one_size_above_caller_only() {
        let sizes = vec![
            crate::policy::ModelSize {
                name: "small".to_string(),
                model_regex: "(?i)alpha".to_string(),
                effort_regex: None,
            },
            crate::policy::ModelSize {
                name: "medium".to_string(),
                model_regex: "(?i)beta".to_string(),
                effort_regex: None,
            },
            crate::policy::ModelSize {
                name: "large".to_string(),
                model_regex: "(?i)gamma".to_string(),
                effort_regex: None,
            },
        ];
        let mut capped = tier_rule("(?i)(beta|gamma)", None);
        capped.authority_sizes_above_caller = Some(1);
        let rules = vec![capped];
        let quote = Some("Owner: start one size up for this");
        let run = |model: &str, authority: Option<&str>, caller: Option<usize>| {
            enforce_tier_rules(
                &rules,
                &[model.to_string()],
                Some("high"),
                false,
                false,
                authority,
                TierCaller {
                    sizes: &sizes,
                    caller_size: caller,
                },
            )
        };
        // small caller: one rung up passes with the quote, two refuse.
        run("beta", quote, Some(0)).expect("one size above the caller");
        let error = run("gamma", quote, Some(0)).expect_err("two sizes above the caller");
        assert!(
            error.to_string().contains("caller size `small`"),
            "{error:#}"
        );
        assert!(
            error.to_string().contains("target size `large`"),
            "{error:#}"
        );
        // medium caller reaches large; unknown caller size stays bound.
        run("gamma", quote, Some(1)).expect("one size above a medium caller");
        run("gamma", quote, None).expect_err("unknown caller size keeps the cap");
        // the quote is still required at every rung.
        run("beta", None, Some(0)).expect_err("one size up still needs the quote");
        // without a ladder entry the target has no size and stays bound.
        run("gamma", quote, Some(0)).expect_err("covered above");
        enforce_tier_rules(
            &rules,
            &["gamma".to_string()],
            Some("high"),
            false,
            false,
            quote,
            TierCaller {
                sizes: &[],
                caller_size: Some(0),
            },
        )
        .expect_err("no configured ladder means no relative bypass");
        // an uncapped rule keeps the previous reading: any rung with a quote.
        let uncapped = vec![tier_rule("(?i)(beta|gamma)", None)];
        enforce_tier_rules(
            &uncapped,
            &["gamma".to_string()],
            Some("high"),
            false,
            false,
            quote,
            TierCaller {
                sizes: &sizes,
                caller_size: Some(0),
            },
        )
        .expect("uncapped documented authority is unchanged");
    }

    #[test]
    fn documented_authority_admits_xl_and_owner_requested_models() {
        let rules = default_rules();
        // xhigh-tier (but not max/ultra) admits documented authority.
        for (model, effort) in [("alpha", "xhigh"), ("beta", "high"), ("beta", "xhigh")] {
            for authority in [None, Some(""), Some(" \n ")] {
                let error = enforce(
                    &rules,
                    &[model.into()],
                    Some(effort),
                    false,
                    false,
                    authority,
                )
                .expect_err("restricted tier requires documented authority");
                assert!(error.to_string().contains("--tier-authority"), "{error:#}");
            }
            for authority in [
                "Owner: use extra high for this repair",
                "plans/approved-repair.md",
            ] {
                enforce(
                    &rules,
                    &[model.into()],
                    Some(effort),
                    false,
                    false,
                    Some(authority),
                )
                .expect("documented direction authorizes this tier");
            }
        }
        // separate max/ultra rules deny these models without any bypass.
        for (model, effort, expected_rule) in [
            ("alpha", "max", "example-no-max-effort"),
            ("alpha", "ultra", "example-no-ultra-effort"),
            ("beta", "max", "example-no-max-effort"),
            ("beta", "ultra", "example-no-ultra-effort"),
            ("gpt-6-epsilon", "max", "example-no-max-effort"),
            ("gpt-6-epsilon", "ultra", "example-no-ultra-effort"),
        ] {
            for authority in [
                None,
                Some(""),
                Some(" \n "),
                Some("Owner: use extra high for this repair"),
                Some("plans/approved-repair.md"),
            ] {
                let error = enforce(
                    &rules,
                    &[model.to_string()],
                    Some(effort),
                    false,
                    false,
                    authority,
                )
                .expect_err("max/ultra stay denied even with documented authority");
                assert!(error.to_string().contains(expected_rule), "{error:#}");
            }
            for (human, via_named_agent) in [(false, true), (true, false)] {
                let error = enforce(
                    &rules,
                    &[model.to_string()],
                    Some(effort),
                    human,
                    via_named_agent,
                    None,
                )
                .expect_err("neither a named agent nor a human bypasses max/ultra rules");
                assert!(error.to_string().contains(expected_rule), "{error:#}");
            }
        }
        for model in ["gamma", "gpt-6-gamma", "delta", "claude-delta-5"] {
            for effort in [None, Some("low"), Some("xhigh")] {
                for authority in [None, Some(" ")] {
                    let error = enforce(&rules, &[model.into()], effort, false, false, authority)
                        .expect_err("an owner-requested model needs the owner's quote");
                    assert!(error.to_string().contains("--tier-authority"), "{error:#}");
                }
                enforce(&rules, &[model.into()], effort, false, true, None)
                    .expect_err("an agent definition never grants an owner-requested model");
                enforce(
                    &rules,
                    &[model.into()],
                    effort,
                    false,
                    false,
                    Some("Owner: Actually, do Gamma"),
                )
                .expect("the owner's quoted request admits the model");
            }
        }
    }

    #[test]
    fn resolved_launch_authority_checks_humans_agents_and_tier_scope() {
        {
            let rules = default_rules();
            for (model, effort) in [
                ("gpt-6.1-alpha", "xhigh"),
                ("beta", "high"),
                ("beta", "xhigh"),
                ("gpt-6-gamma", "low"),
                ("delta", "high"),
            ] {
                enforce(
                    &rules,
                    &[model.to_string()],
                    Some(effort),
                    true,
                    false,
                    None,
                )
                .expect("human must bypass {model} {effort}");
            }
            // approved agent recipe bypasses alpha/beta xl
            enforce(
                &rules,
                &["gpt-6.1-alpha".to_string()],
                Some("xhigh"),
                false,
                true,
                None,
            )
            .expect("named agent must allow alpha xhigh");
            enforce(
                &rules,
                &["beta".to_string()],
                Some("xhigh"),
                false,
                true,
                None,
            )
            .expect("named agent must allow beta xhigh");
            // but never gamma/delta
            enforce(
                &rules,
                &["gpt-6-gamma".to_string()],
                Some("low"),
                false,
                true,
                None,
            )
            .expect_err("named agent must not allow gamma");
            enforce(
                &rules,
                &["delta".to_string()],
                Some("high"),
                false,
                true,
                None,
            )
            .expect_err("named agent must not allow delta");
        }

        {
            // a federated target enforces the source daemon's tier rules after its
            // own resolution; only a human actor bypasses there.
            let command = vec![
                "codex".to_string(),
                "-m".to_string(),
                "gpt-6.1-alpha".to_string(),
                "-c".to_string(),
                "model_reasoning_effort=\"xhigh\"".to_string(),
            ];
            let env = BTreeMap::from([
                ("TM_RUNNER".to_string(), "codex".to_string()),
                (
                    "TM_RUNNER_OPTIONS".to_string(),
                    r#"{"effort":"xhigh","model":"gpt-6.1-alpha"}"#.to_string(),
                ),
            ]);
            let rules = default_rules();
            crate::launch_plan::enforce_tier_rules_for_resolved(
                &rules,
                crate::tier_admission::NO_TIER_CALLER,
                &command,
                &env,
                false,
                None,
                false,
            )
            .expect_err("remote agent xl must refuse on target");
            crate::launch_plan::enforce_tier_rules_for_resolved(
                &rules,
                crate::tier_admission::NO_TIER_CALLER,
                &command,
                &env,
                true,
                None,
                false,
            )
            .expect("remote human xl must allow on target");
            // the target resolved a named agent whose definition names this
            // runner, so the source's alpha-xhigh rule admits it like a local launch
            crate::launch_plan::enforce_tier_rules_for_resolved(
                &rules,
                crate::tier_admission::NO_TIER_CALLER,
                &command,
                &env,
                false,
                None,
                true,
            )
            .expect("target-verified named agent must allow");
            // epsilon at xhigh passes the same federated gate while epsilon at max
            // stays fleet-denied there too
            let epsilon_xhigh_env = BTreeMap::from([
                ("TM_RUNNER".to_string(), "codex".to_string()),
                (
                    "TM_RUNNER_OPTIONS".to_string(),
                    r#"{"effort":"xhigh","model":"gpt-6-epsilon"}"#.to_string(),
                ),
            ]);
            let epsilon_command = vec![
                "codex".to_string(),
                "-m".to_string(),
                "gpt-6-epsilon".to_string(),
            ];
            crate::launch_plan::enforce_tier_rules_for_resolved(
                &epsilon_rules(),
                crate::tier_admission::NO_TIER_CALLER,
                &epsilon_command,
                &epsilon_xhigh_env,
                false,
                None,
                false,
            )
            .expect("remote epsilon xhigh must allow on target");
            let epsilon_max_env = BTreeMap::from([
                ("TM_RUNNER".to_string(), "codex".to_string()),
                (
                    "TM_RUNNER_OPTIONS".to_string(),
                    r#"{"effort":"max","model":"gpt-6-epsilon"}"#.to_string(),
                ),
            ]);
            let error = crate::launch_plan::enforce_tier_rules_for_resolved(
                &epsilon_rules(),
                crate::tier_admission::NO_TIER_CALLER,
                &epsilon_command,
                &epsilon_max_env,
                false,
                None,
                false,
            )
            .expect_err("remote epsilon max must refuse on target")
            .to_string();
            assert!(error.contains("example-no-max-effort"), "{error}");

            fn epsilon_rules() -> Vec<TierRule> {
                crate::test_policy::example_tier_rules()
            }
        }
    }
}
