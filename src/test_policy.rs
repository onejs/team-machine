pub(crate) fn example_tier_rules() -> Vec<crate::policy::TierRule> {
    crate::policy::tier_rules_from_toml(include_str!("../tests/fixtures/example-policy.toml"))
        .expect("valid example policy")
}

/// the shipped `rules/tool-call.ts` guards as a policy
pub(crate) fn recommended_guardrails() -> crate::policy::Policy {
    crate::policy::Policy::from_guards(
        std::path::Path::new("tool-call.guards.json"),
        serde_json::from_str(include_str!("../config/rules/tool-call.guards.json")).unwrap(),
    )
    .expect("valid recommended guardrails")
}
