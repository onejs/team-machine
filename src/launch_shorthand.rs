//! Config-driven launch target and shorthand resolution for `tm run` and `tm r`.
//!
//! Resolves machine references, fused targets (e.g. `128cax`, `128-codex-astra-xhigh`,
//! `128cfh`, `128lg`), a machine named anywhere in the token (`opus-stowe-64-md`,
//! `copus64`), segmented forms (`128 claude-fable-high`, `cl-f-xhigh`),
//! compact forms (`cax`, `cfh`, `gh`), and trailing words as prompt.

use crate::config_engine::{EffectiveConfigSnapshot, OptionValue, RunnerOptionSchema};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetResolution {
    pub machine: Option<String>,
    pub runner: Option<String>,
    pub group: Option<String>,
    pub options: BTreeMap<String, OptionValue>,
    pub prompt: Option<String>,
    pub slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineEntry {
    pub id: String,
    pub label: String,
    pub hostname: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRunnerSpec {
    pub runner: Option<String>,
    pub group: Option<String>,
    pub options: BTreeMap<String, OptionValue>,
}

/// Load the local and configured machine catalog from disk and snapshot.
pub fn load_machine_catalog(snapshot: Option<&EffectiveConfigSnapshot>) -> Vec<MachineEntry> {
    let mut machines: Vec<MachineEntry> = Vec::new();

    // 1. Local machine identity
    if let Ok(m) = crate::machine::Machine::load_or_init() {
        machines.push(MachineEntry {
            id: m.id().to_string(),
            label: m.label().to_string(),
            hostname: m.hostname.clone(),
        });
    }

    // 2. Peer labels from engine config and runtime learned fleet labels
    if let Some(engine) = snapshot.and_then(|s| s.engine.as_ref()) {
        for (id, label) in &engine.value.network.peer_labels {
            if !machines.iter().any(|m| &m.id == id) {
                machines.push(MachineEntry {
                    id: id.clone(),
                    label: label.clone(),
                    hostname: String::new(),
                });
            }
        }
    }
    for (id, label) in crate::fleet::learned_member_labels() {
        if !machines.iter().any(|m| m.id == id) {
            machines.push(MachineEntry {
                id,
                label,
                hostname: String::new(),
            });
        }
    }

    // 3. Peer records on disk (~/.team-machine/peers/*.json)
    for peer in crate::federation::PeerRecord::load_all().unwrap_or_default() {
        if let Some(existing) = machines.iter_mut().find(|m| m.id == peer.machine_id) {
            if existing.label.is_empty() {
                existing.label = peer.label;
            }
        } else {
            machines.push(MachineEntry {
                id: peer.machine_id,
                label: peer.label,
                hostname: String::new(),
            });
        }
    }

    // 4. Fallback to running daemon if only local machine is known
    if machines.len() <= 1
        && let Ok(client) = crate::commands::federated::DaemonClient::load_fleet()
        && let Ok(fleet) = crate::commands::list::known_machines(&client)
    {
        for m in fleet {
            if let Some(existing) = machines.iter_mut().find(|e| e.id == m.machine_id) {
                if existing.label.is_empty() {
                    existing.label = m.label;
                }
            } else {
                machines.push(MachineEntry {
                    id: m.machine_id,
                    label: m.label,
                    hostname: String::new(),
                });
            }
        }
    }

    machines
}

/// Match a machine query (e.g. `128`, `primary-128`, `p1`, `32`, `alpha-32`, `mc-...`)
/// against the machine catalog.
pub fn match_machine<'a>(
    query: &str,
    machines: &'a [MachineEntry],
    local_id: Option<&str>,
) -> Result<Option<&'a MachineEntry>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let ql = q.to_ascii_lowercase();

    // 1. Direct match on machine ID
    if let Some(m) = machines.iter().find(|m| m.id.eq_ignore_ascii_case(q)) {
        return Ok(Some(m));
    }

    // 2. Direct match on label
    if let Some(m) = machines
        .iter()
        .find(|m| m.label.eq_ignore_ascii_case(query))
    {
        return Ok(Some(m));
    }

    // 3. Direct match on hostname
    if let Some(m) = machines
        .iter()
        .find(|m| !m.hostname.is_empty() && m.hostname.eq_ignore_ascii_case(query))
    {
        return Ok(Some(m));
    }

    // 4. Local alias
    if matches!(ql.as_str(), "self" | "local" | "me")
        && let Some(loc) = machines.iter().find(|m| Some(m.id.as_str()) == local_id)
    {
        return Ok(Some(loc));
    }

    // 5. Numeric shorthand (e.g. "128", "64", "32", "24", "16")
    if ql.chars().all(|c| c.is_ascii_digit()) {
        let mut matches: Vec<&MachineEntry> = Vec::new();
        for m in machines {
            let label = m.label.to_ascii_lowercase();
            if label == ql
                || label.ends_with(&format!("-{ql}"))
                || label.split('-').any(|part| part == ql)
            {
                matches.push(m);
            }
        }
        match matches.as_slice() {
            [single] => return Ok(Some(single)),
            [_, ..] => {
                let names = matches
                    .iter()
                    .map(|m| m.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!("ambiguous machine shorthand `{query}` matches multiple machines: {names}");
            }
            [] => {}
        }
    }

    // 6. Letter + digits prefix shorthand (e.g. "p128", "p1", "p64", "compute64", "c64", "a32", "a24", "m16")
    let letters: String = ql.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = ql
        .chars()
        .skip(letters.len())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if !letters.is_empty() && !digits.is_empty() && letters.len() + digits.len() == ql.len() {
        let mut matches: Vec<&MachineEntry> = Vec::new();
        for m in machines {
            let label = m.label.to_ascii_lowercase();
            let parts: Vec<&str> = label.split('-').collect();
            if parts.len() == 2 {
                let name_part = parts[0];
                let num_part = parts[1];
                if name_part.starts_with(&letters) && num_part.starts_with(&digits) {
                    matches.push(m);
                }
            } else if label.starts_with(&letters) && label.contains(&digits) {
                matches.push(m);
            }
        }
        match matches.as_slice() {
            [single] => return Ok(Some(single)),
            [_, ..] => {
                let names = matches
                    .iter()
                    .map(|m| m.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!("ambiguous machine shorthand `{query}` matches multiple machines: {names}");
            }
            [] => {}
        }
    }

    // 7. Substring contains (at least 3 chars)
    if ql.len() >= 3 {
        let mut matches: Vec<&MachineEntry> = Vec::new();
        for m in machines {
            let label = m.label.to_ascii_lowercase();
            if label.contains(&ql) {
                matches.push(m);
            }
        }
        match matches.as_slice() {
            [single] => return Ok(Some(single)),
            [_, ..] => {
                let names = matches
                    .iter()
                    .map(|m| m.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!("ambiguous machine shorthand `{query}` matches multiple machines: {names}");
            }
            [] => {}
        }
    }

    Ok(None)
}

/// Split a fused token like `128cax`, `128-codex-astra-xhigh`, `128cfh`, `p1cfh`, `128lg`
/// into `(machine, runner_part)`.
pub fn split_fused_machine_and_runner<'a>(
    token: &'a str,
    machines: &'a [MachineEntry],
    local_id: Option<&str>,
) -> Result<Option<(&'a MachineEntry, &'a str)>> {
    // 1. Hyphen-separated splits:
    // e.g. "128-codex-astra-xhigh", "128-cfh", "primary-128-cfh"
    if token.contains('-') {
        for (idx, _) in token.match_indices('-') {
            let prefix = &token[..idx];
            let suffix = &token[idx + 1..];
            if prefix.is_empty() || suffix.is_empty() {
                continue;
            }
            if let Ok(Some(machine)) = match_machine(prefix, machines, local_id) {
                return Ok(Some((machine, suffix)));
            }
        }
    }

    // 2. Leading digits:
    // e.g. "128cax", "128cfh", "128lg"
    let digit_count = token.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_count > 0 && digit_count < token.len() {
        let prefix = &token[..digit_count];
        let suffix = &token[digit_count..];
        if let Ok(Some(machine)) = match_machine(prefix, machines, local_id) {
            return Ok(Some((machine, suffix)));
        }
    }

    // 3. Leading letters+digits prefix:
    // e.g. "p1cfh", "p128cfh", "a32cfh"
    let letter_count = token
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .count();
    if letter_count > 0 && letter_count < token.len() {
        let after_letters = &token[letter_count..];
        let digit_count = after_letters
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digit_count > 0 && letter_count + digit_count < token.len() {
            let prefix = &token[..letter_count + digit_count];
            let suffix = &token[letter_count + digit_count..];
            if let Ok(Some(machine)) = match_machine(prefix, machines, local_id) {
                return Ok(Some((machine, suffix)));
            }
        }
    }

    Ok(None)
}

/// Canonical harness runners, launchable even with no configured runner entry.
pub const CANONICAL_HARNESS_RUNNERS: &[&str] = &[
    "claude", "codex", "grok", "agy", "muse", "opencode", "pi", "shell", "fx",
];

/// Returns true if `name` matches a known canonical harness runner.
pub fn is_canonical_harness_runner(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    CANONICAL_HARNESS_RUNNERS
        .iter()
        .any(|harness| *harness == lower)
}

#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(try_from = "String", into = "String")]
pub struct LaunchSelector(String);

impl std::str::FromStr for LaunchSelector {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim();
        let operand = ["group:", "profile:", "model:"]
            .into_iter()
            .find_map(|prefix| value.strip_prefix(prefix))
            .unwrap_or(value);
        anyhow::ensure!(
            !operand.is_empty()
                && !value.contains(',')
                && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
            "invalid launch selector `{value}`: use a group, model and effort, or profile id"
        );
        Ok(Self(value.to_string()))
    }
}

impl TryFrom<String> for LaunchSelector {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl From<LaunchSelector> for String {
    fn from(value: LaunchSelector) -> Self {
        value.0
    }
}

impl std::fmt::Display for LaunchSelector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) enum LaunchChoice<'a> {
    Group(&'a str),
    Agent(&'a str),
    Runner(&'a str),
}

impl LaunchSelector {
    pub(crate) fn resolve<'a>(
        &'a self,
        snapshot: &EffectiveConfigSnapshot,
    ) -> Result<LaunchChoice<'a>> {
        self.resolve_with(
            |runner| resolve_runner_spec(runner, snapshot),
            |agent| snapshot.resolve_agent(agent).is_some(),
        )
    }

    pub(crate) fn resolve_with(
        &self,
        resolve_runner: impl Fn(&str) -> Result<ParsedRunnerSpec>,
        has_agent: impl Fn(&str) -> bool,
    ) -> Result<LaunchChoice<'_>> {
        let value = self.0.as_str();
        if let Some(group) = value.strip_prefix("group:") {
            return Ok(LaunchChoice::Group(group));
        }
        if let Some(agent) = value.strip_prefix("profile:") {
            return Ok(LaunchChoice::Agent(agent));
        }
        let runner = value.strip_prefix("model:").unwrap_or(value);
        match resolve_runner(runner) {
            Ok(spec) if spec.runner.is_some() => Ok(LaunchChoice::Runner(runner)),
            Ok(_) if runner == value => Ok(LaunchChoice::Group(value)),
            _ if runner == value
                && (value.starts_with("global:")
                    || value.starts_with("project:")
                    || has_agent(value)) =>
            {
                Ok(LaunchChoice::Agent(value))
            }
            _ => bail!("unknown launch selector `{value}`"),
        }
    }
}

/// Resolve a runner spec (e.g. `cax`, `cfh`, `codex-astra-xhigh`, `claude-fable-high`, `sol`, `opus`, `sol:medium`, `lg`)
/// into a runner or group and options.
pub fn resolve_runner_spec(
    spec: &str,
    snapshot: &EffectiveConfigSnapshot,
) -> Result<ParsedRunnerSpec> {
    resolve_runner_spec_lookup(
        spec,
        |r| snapshot.runners.contains_key(r),
        |g| {
            snapshot
                .engine
                .as_ref()
                .is_some_and(|e| e.value.runner_groups.contains_key(g))
        },
        &ModelCatalog::from_snapshot(snapshot),
    )
}

pub fn resolve_runner_spec_lookup(
    spec: &str,
    has_runner: impl Fn(&str) -> bool,
    has_group: impl Fn(&str) -> bool,
    catalog: &ModelCatalog,
) -> Result<ParsedRunnerSpec> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        bail!("runner spec cannot be empty");
    }

    // Priority 1: Exact runner or canonical harness
    if is_canonical_harness_runner(trimmed) || has_runner(trimmed) {
        return Ok(ParsedRunnerSpec {
            runner: Some(trimmed.to_string()),
            group: None,
            options: BTreeMap::new(),
        });
    }

    // Priority 2: Exact group
    if has_group(trimmed) {
        return Ok(ParsedRunnerSpec {
            runner: None,
            group: Some(trimmed.to_string()),
            options: BTreeMap::new(),
        });
    }

    let lower = trimmed.to_ascii_lowercase();

    // Priority 3: the exact full model id a configured runner lists
    // (`muse-wonder-full-1.0`, a provider path): `model:<name>` and a bare
    // full id both land here, on the one runner that lists it.
    let mut exact = Vec::new();
    for runner in catalog.runners.keys() {
        for choice in catalog.models(runner) {
            if choice.value.eq_ignore_ascii_case(trimmed) {
                exact.push(ResolvedCombo {
                    runner: runner.clone(),
                    model: Some(choice.value.clone()),
                    model_short: Some(choice.short().to_string()),
                    effort: None,
                });
            }
        }
    }
    let mut exact = deduplicate_combos(exact);
    prefer_canonical_runner(&mut exact);
    if let [single] = exact.as_slice() {
        return Ok(combo_to_parsed_spec(single));
    }
    if !exact.is_empty() {
        let runners: Vec<&str> = exact.iter().map(|combo| combo.runner.as_str()).collect();
        bail!(
            "model `{trimmed}` is listed by more than one runner ({}); name the runner",
            runners.join(", ")
        );
    }

    // An explicit runner can qualify a full model id, including provider paths.
    for (index, delimiter) in lower.match_indices(['-', ':', '/']) {
        let (prefix, model) = (&lower[..index], &lower[index + delimiter.len()..]);
        let runners = catalog.runner_codes(prefix);
        let matches = runners
            .into_iter()
            .flat_map(|runner| {
                catalog
                    .models(runner)
                    .iter()
                    .filter(move |choice| {
                        choice.value.eq_ignore_ascii_case(model)
                            || choice.provider_tail().eq_ignore_ascii_case(model)
                    })
                    .map(move |choice| ResolvedCombo {
                        runner: runner.to_string(),
                        model: Some(choice.value.clone()),
                        model_short: Some(choice.short().to_string()),
                        effort: None,
                    })
            })
            .collect::<Vec<_>>();
        if let [single] = matches.as_slice() {
            return Ok(combo_to_parsed_spec(single));
        }
    }

    // Priority 4: Bare model name (length > 1, e.g. "sol", "opus", "sonnet", "astra", "luna", "flash")
    if !trimmed.contains('-')
        && !trimmed.contains(':')
        && !trimmed.contains('/')
        && trimmed.len() > 1
    {
        let matches = deduplicate_combos(inferred_model_combos(catalog, &lower, None, false));
        if let [single] = matches.as_slice() {
            return Ok(combo_to_parsed_spec(single));
        }
    }

    // Priority 5: Delimited shorthand (contains '-', ':', or '/')
    if trimmed.contains('-') || trimmed.contains(':') || trimmed.contains('/') {
        resolve_segmented_shorthand_lookup(trimmed, catalog)
    } else {
        resolve_compact_shorthand_lookup(trimmed, catalog)
    }
}

/// Model names and shorthand derived from configured runner catalogs.
#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    runners: BTreeMap<String, Vec<CatalogModel>>,
}

#[derive(Debug, Clone)]
struct CatalogModel {
    /// the exact provider id the harness receives
    value: String,
    /// id segments this model owns (`haiku` in `claude-haiku-5-5`); the last
    /// one is the short name
    names: Vec<String>,
    /// one-letter compact code: the short name's initial, first come
    code: Option<String>,
}

impl CatalogModel {
    fn short(&self) -> &str {
        self.names.last().map(String::as_str).unwrap_or(&self.value)
    }

    fn is(&self, token: &str) -> bool {
        self.value.eq_ignore_ascii_case(token)
            || self.names.iter().any(|name| name == token)
            || self.code.as_deref() == Some(token)
    }

    fn is_fuzzy(&self, token: &str) -> bool {
        self.names.iter().any(|name| fuzzy_name(token, name))
    }

    /// the id after a provider prefix (`deepseek-v4.1-flash` in `opencode-go/deepseek-v4.1-flash`)
    fn provider_tail(&self) -> &str {
        self.value.rsplit('/').next().unwrap_or(&self.value)
    }
}

impl ModelCatalog {
    pub fn from_runner_options<'a>(
        runners: impl IntoIterator<Item = (&'a str, &'a BTreeMap<String, RunnerOptionSchema>)>,
    ) -> Self {
        let runners = runners
            .into_iter()
            .map(|(runner, options)| {
                let values: Vec<&str> = options
                    .get("model")
                    .into_iter()
                    .flat_map(|schema| &schema.values)
                    .filter_map(|choice| match &choice.value {
                        OptionValue::String(value) => Some(value.as_str()),
                        OptionValue::Boolean(_) => None,
                    })
                    .collect();
                (runner.to_string(), catalog_models(runner, &values))
            })
            .collect();
        Self { runners }
    }

    pub fn from_snapshot(snapshot: &EffectiveConfigSnapshot) -> Self {
        Self::from_runner_options(
            snapshot
                .runners
                .iter()
                .map(|(id, runner)| (id.as_str(), &runner.value.options)),
        )
    }

    fn models(&self, runner: &str) -> &[CatalogModel] {
        self.runners
            .get(runner)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn runner_codes(&self, token: &str) -> Vec<&str> {
        if let Some((runner, _)) = self.runners.get_key_value(token) {
            return vec![runner];
        }
        let aliases = legacy_harness_codes(token);
        if !aliases.is_empty() {
            return aliases
                .into_iter()
                .filter(|id| self.runners.contains_key(*id))
                .collect();
        }
        self.runners
            .keys()
            .filter(|id| token.len() >= 5 && fuzzy_name(token, id))
            .map(String::as_str)
            .collect()
    }
}

/// Names come from id segments. A segment every model of the harness shares
/// (`gpt`) names none of them; otherwise the first listed model carrying a
/// segment owns it, so listing a new `claude-haiku-6` above
/// `claude-haiku-5-5` moves `haiku` to it and listing it below leaves
/// `haiku` where it was.
fn catalog_models(harness: &str, values: &[&str]) -> Vec<CatalogModel> {
    let segments: Vec<Vec<String>> = values
        .iter()
        .map(|value| {
            let mut segments: Vec<String> = Vec::new();
            for segment in value.to_ascii_lowercase().split(['-', '.', '/', '_']) {
                if segment.len() >= 2
                    && segment != harness
                    && segment.chars().all(|c| c.is_ascii_alphabetic())
                    && !segments.iter().any(|seen| seen == segment)
                {
                    segments.push(segment.to_string());
                }
            }
            segments
        })
        .collect();
    let family = |segment: &str| {
        segments.len() > 1
            && segments
                .iter()
                .all(|other| other.iter().any(|seen| seen == segment))
    };
    let mut claimed: Vec<String> = Vec::new();
    let mut codes: Vec<char> = Vec::new();
    let mut models = Vec::new();
    for (value, segments) in values.iter().zip(&segments) {
        let mut names: Vec<String> = segments
            .iter()
            .filter(|segment| !family(segment) && !claimed.contains(segment))
            .cloned()
            .collect();
        // an id with no word segment (`grok-4.6`) is named by its version
        if names.is_empty() {
            let lower = value.to_ascii_lowercase();
            let version = lower
                .strip_prefix(&format!("{harness}-"))
                .unwrap_or(&lower)
                .to_string();
            if !claimed.contains(&version) {
                names.push(version);
            }
        }
        claimed.extend(names.iter().cloned());
        let code = names
            .last()
            .and_then(|name| name.chars().next())
            .filter(|initial| initial.is_ascii_alphabetic() && !codes.contains(initial));
        codes.extend(code);
        models.push(CatalogModel {
            value: value.to_string(),
            names,
            code: code.map(String::from),
        });
    }
    models
}

fn parse_effort_code(code: &str) -> Option<&'static str> {
    let lower = code.to_ascii_lowercase();
    let exact = match lower.as_str() {
        "l" | "low" => Some("low"),
        "m" | "med" | "md" | "medium" => Some("medium"),
        "h" | "hi" | "high" => Some("high"),
        "x" | "xh" | "xhigh" | "extra-high" => Some("xhigh"),
        "max" | "mx" | "maximum" => Some("max"),
        "ultra" | "u" => Some("ultra"),
        _ => None,
    };
    if exact.is_some() || lower.len() < 3 {
        return exact;
    }
    let mut hit = None;
    for name in ["low", "medium", "high", "xhigh", "max", "ultra"] {
        if fuzzy_name(&lower, name) {
            if hit.is_some() {
                return None;
            }
            hit = match name {
                "low" => Some("low"),
                "medium" => Some("medium"),
                "high" => Some("high"),
                "xhigh" => Some("xhigh"),
                "max" => Some("max"),
                "ultra" => Some("ultra"),
                _ => None,
            };
        }
    }
    hit
}

fn legacy_harness_codes(code: &str) -> Vec<&'static str> {
    match code {
        "cl" => vec!["claude"],
        "cd" | "cx" | "co" => vec!["codex"],
        "c" => vec!["claude", "codex"],
        "gr" | "g" => vec!["grok"],
        "ag" | "gemini" | "a" => vec!["agy"],
        "oc" | "open" => vec!["opencode"],
        "sh" => vec!["shell"],
        "mu" | "m" => vec!["muse"],
        _ => vec![],
    }
}

/// One insertion, deletion, substitution, or adjacent transposition.
fn edit_within_one(left: &str, right: &str) -> bool {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > 1 {
        return false;
    }
    let mut i = 0;
    let mut j = 0;
    let mut edits = 0usize;
    while i < n && j < m {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        if n == m {
            if i + 1 < n && j + 1 < m && a[i] == b[j + 1] && a[i + 1] == b[j] {
                i += 2;
                j += 2;
            } else {
                i += 1;
                j += 1;
            }
        } else if n > m {
            i += 1;
        } else {
            j += 1;
        }
    }
    edits + n.saturating_sub(i) + m.saturating_sub(j) <= 1
}

fn fuzzy_name(token: &str, name: &str) -> bool {
    token.len() >= 4 && name.len() >= 4 && token != name && edit_within_one(token, name)
}

#[derive(Debug, Clone)]
struct ResolvedCombo {
    runner: String,
    model: Option<String>,
    model_short: Option<String>,
    /// `None` leaves the runner's configured default effort in place.
    effort: Option<&'static str>,
}

impl ResolvedCombo {
    fn describe(&self) -> String {
        format!(
            "{}-{}-{}",
            self.runner,
            self.model_short.as_deref().unwrap_or("default"),
            self.effort.unwrap_or("default")
        )
    }
}

/// Every catalog model of `harnesses` that `token` names, exactly or within one edit.
fn model_combos(
    catalog: &ModelCatalog,
    runners: &[&str],
    token: &str,
    effort: Option<&'static str>,
    fuzzy: bool,
) -> Vec<ResolvedCombo> {
    let mut matches = Vec::new();
    for runner in runners {
        for model in catalog.models(runner) {
            let hit = if fuzzy {
                model.is_fuzzy(token)
            } else {
                model.is(token)
            };
            if hit {
                matches.push(ResolvedCombo {
                    runner: runner.to_string(),
                    model: Some(model.value.clone()),
                    model_short: Some(model.short().to_string()),
                    effort,
                });
            }
        }
    }
    matches
}

fn inferred_model_combos(
    catalog: &ModelCatalog,
    token: &str,
    effort: Option<&'static str>,
    fuzzy: bool,
) -> Vec<ResolvedCombo> {
    let runners = catalog
        .runners
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let mut matches = model_combos(catalog, &runners, token, effort, fuzzy);
    matches.retain(|choice| {
        choice
            .model
            .as_ref()
            .is_some_and(|model| !model.contains('/'))
    });
    let owns_model = |choice: &ResolvedCombo| {
        choice.model.as_ref().is_some_and(|model| {
            model
                .split_once('-')
                .is_some_and(|(prefix, _)| prefix == choice.runner)
        })
    };
    if matches.iter().any(owns_model) {
        matches.retain(owns_model);
    }
    prefer_canonical_runner(&mut matches);
    matches
}

// when a canonical harness runner and an alternate runner
// expose the same models, bare model names resolve to the canonical default;
// callers still select the alternate runner explicitly.
fn prefer_canonical_runner(matches: &mut Vec<ResolvedCombo>) {
    if matches.len() > 1
        && matches
            .iter()
            .any(|choice| is_canonical_harness_runner(&choice.runner))
    {
        matches.retain(|choice| is_canonical_harness_runner(&choice.runner));
    }
}

fn harness_default_combo(runner: &str, effort: Option<&'static str>) -> ResolvedCombo {
    ResolvedCombo {
        runner: runner.to_string(),
        model: None,
        model_short: None,
        effort,
    }
}

/// Compact `[harness][model]` with the runner's default effort. `copus` is claude opus.
fn harness_model_combos(catalog: &ModelCatalog, spec: &str) -> Vec<ResolvedCombo> {
    let mut matches = Vec::new();
    for (harness_len, _) in spec.char_indices().skip(1) {
        let (h_code, m_code) = spec.split_at(harness_len);
        for harness in catalog.runner_codes(h_code) {
            matches.extend(model_combos(catalog, &[harness], m_code, None, false));
        }
    }
    matches
}

fn resolve_compact_shorthand_lookup(
    spec: &str,
    catalog: &ModelCatalog,
) -> Result<ParsedRunnerSpec> {
    let spec = spec.to_ascii_lowercase();

    let mut matches: Vec<ResolvedCombo> = Vec::new();

    // 1. [harness][model][effort], [harness][effort] or [model][effort]
    let effort_suffixes = ["max", "mx", "ultra", "l", "m", "h", "x", "u"];
    for effort_suffix in effort_suffixes {
        let Some(prefix) = spec.strip_suffix(effort_suffix) else {
            continue;
        };
        let Some(effort) = parse_effort_code(effort_suffix) else {
            continue;
        };
        for (harness_len, _) in prefix.char_indices().skip(1) {
            let (h_code, m_code) = prefix.split_at(harness_len);
            for harness in catalog.runner_codes(h_code) {
                matches.extend(model_combos(
                    catalog,
                    &[harness],
                    m_code,
                    Some(effort),
                    false,
                ));
            }
        }
        // "gh" -> grok high on its default model
        for harness in catalog.runner_codes(prefix) {
            matches.push(harness_default_combo(harness, Some(effort)));
        }
        // "fh" -> fable high, harness inferred from the model
        matches.extend(inferred_model_combos(catalog, prefix, Some(effort), false));
    }

    // 2. [harness][model] on the runner's default effort: "ca", "copus"
    matches.extend(harness_model_combos(catalog, &spec));

    let matches = deduplicate_combos(matches);

    match matches.as_slice() {
        [single] => Ok(combo_to_parsed_spec(single)),
        [] => bail!("unknown runner shorthand `{spec}`"),
        many => bail!(
            "ambiguous shorthand `{spec}`: could match {}",
            describe_combos(many)
        ),
    }
}

fn describe_combos(combos: &[ResolvedCombo]) -> String {
    combos
        .iter()
        .map(ResolvedCombo::describe)
        .collect::<Vec<_>>()
        .join(" or ")
}

fn resolve_segmented_shorthand_lookup(
    spec: &str,
    catalog: &ModelCatalog,
) -> Result<ParsedRunnerSpec> {
    let lower = spec.to_ascii_lowercase();
    let delimiters = ['-', ':', '/'];
    let runner_prefix = lower
        .rmatch_indices(delimiters)
        .find(|(index, _)| catalog.runners.contains_key(&lower[..*index]));
    let parts: Vec<&str> = match runner_prefix {
        Some((index, delimiter)) => std::iter::once(&lower[..index])
            .chain(lower[index + delimiter.len()..].split(delimiters))
            .collect(),
        None => lower.split(delimiters).collect(),
    };
    let matches = match parts.as_slice() {
        [h_code, m_code, e_code] => {
            let effort = parse_effort_code(e_code)
                .context(format!("unknown effort `{e_code}` in `{spec}`"))?;
            let harnesses = catalog.runner_codes(h_code);
            if harnesses.is_empty() {
                bail!("unknown harness `{h_code}` in `{spec}`");
            }
            let mut matches = model_combos(catalog, &harnesses, m_code, Some(effort), false);
            if matches.is_empty() {
                matches = model_combos(catalog, &harnesses, m_code, Some(effort), true);
            }
            let matches = deduplicate_combos(matches);
            if matches.is_empty() {
                bail!("unknown model `{m_code}` for harness `{h_code}` in `{spec}`");
            }
            matches
        }
        [p0, p1] => {
            let harnesses = catalog.runner_codes(p0);
            let effort = parse_effort_code(p1);
            // harness + model, or harness + effort
            let mut matches = model_combos(catalog, &harnesses, p1, None, false);
            if let Some(effort) = effort {
                for harness in &harnesses {
                    matches.push(harness_default_combo(harness, Some(effort)));
                }
                // model + effort, harness inferred from the model
                matches.extend(inferred_model_combos(catalog, p0, Some(effort), false));
                // `copus-md`: the first segment is itself harness+model
                if matches.is_empty() {
                    for mut combo in harness_model_combos(catalog, p0) {
                        combo.effort = Some(effort);
                        matches.push(combo);
                    }
                }
                if matches.is_empty() {
                    matches = inferred_model_combos(catalog, p0, Some(effort), true);
                }
            } else if matches.is_empty() {
                matches = model_combos(catalog, &harnesses, p1, None, true);
            }
            deduplicate_combos(matches)
        }
        _ => bail!("unsupported shorthand format `{spec}`"),
    };
    match matches.as_slice() {
        [single] => Ok(combo_to_parsed_spec(single)),
        [] => bail!("unknown runner shorthand `{spec}`"),
        many => bail!(
            "ambiguous shorthand `{spec}`: could match {}",
            describe_combos(many)
        ),
    }
}

/// Collapse repeats, and drop a harness-default combo when a named model of
/// the same harness and effort also matched.
fn deduplicate_combos(mut matches: Vec<ResolvedCombo>) -> Vec<ResolvedCombo> {
    matches.sort_by(|left, right| {
        (&left.runner, &left.model, left.effort).cmp(&(&right.runner, &right.model, right.effort))
    });
    matches.dedup_by(|left, right| {
        (&left.runner, &left.model, left.effort) == (&right.runner, &right.model, right.effort)
    });
    let named: Vec<_> = matches
        .iter()
        .filter(|c| c.model.is_some())
        .map(|c| (c.runner.clone(), c.effort))
        .collect();
    matches.retain(|c| c.model.is_some() || !named.contains(&(c.runner.clone(), c.effort)));
    matches
}

fn combo_to_parsed_spec(combo: &ResolvedCombo) -> ParsedRunnerSpec {
    let mut options = BTreeMap::new();
    if let Some(model) = &combo.model {
        options.insert("model".to_string(), OptionValue::String(model.clone()));
    }
    if let Some(effort) = combo.effort {
        options.insert(
            "effort".to_string(),
            OptionValue::String(effort.to_string()),
        );
    }
    ParsedRunnerSpec {
        runner: Some(combo.runner.clone()),
        group: None,
        options,
    }
}

struct EmbeddedHit<'a> {
    rank: u8,
    query_len: usize,
    machine: &'a MachineEntry,
    rest: String,
}

fn machine_query_rank(query: &str, machine: &MachineEntry) -> Option<u8> {
    let q = query.to_ascii_lowercase();
    let label = machine.label.to_ascii_lowercase();
    if machine.id.eq_ignore_ascii_case(query)
        || label == q
        || (!machine.hostname.is_empty() && machine.hostname.eq_ignore_ascii_case(query))
    {
        return Some(3);
    }
    let letters: String = q.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = q
        .chars()
        .skip(letters.len())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if !letters.is_empty() && !digits.is_empty() && letters.len() + digits.len() == q.len() {
        return Some(2);
    }
    if !q.is_empty() && q.chars().all(|c| c.is_ascii_digit()) {
        return Some(1);
    }
    // short substrings (`pro`) match too many labels to steal a runner word
    if q.len() >= 4 {
        return Some(0);
    }
    None
}

/// Machine name, number, or letter-number shorthand sitting in the middle or
/// at the end of one launch token. `opus-stowe-64-md` is opus at medium on
/// stowe-64. A trailing number (`copus64`) is the same shape without hyphens.
fn peel_embedded_machine<'a>(
    token: &str,
    machines: &'a [MachineEntry],
    local_id: Option<&str>,
    snapshot: &EffectiveConfigSnapshot,
) -> Result<Option<(&'a MachineEntry, String)>> {
    let mut hits: Vec<EmbeddedHit<'a>> = Vec::new();
    let mut ambiguous: Vec<(String, anyhow::Error)> = Vec::new();

    let consider = |query: &str,
                    rest: String,
                    hits: &mut Vec<EmbeddedHit<'a>>,
                    ambiguous: &mut Vec<(String, anyhow::Error)>| {
        if query.is_empty() || rest.is_empty() {
            return;
        }
        match match_machine(query, machines, local_id) {
            Ok(Some(machine)) => {
                if let Some(rank) = machine_query_rank(query, machine) {
                    hits.push(EmbeddedHit {
                        rank,
                        query_len: query.len(),
                        machine,
                        rest,
                    });
                }
            }
            Err(error) => ambiguous.push((rest, error)),
            Ok(None) => {}
        }
    };

    if token.contains('-') {
        let parts: Vec<&str> = token.split('-').collect();
        for start in 0..parts.len() {
            // end is exclusive, and `..= len` includes a span that stops on the
            // last part. The whole-token span has an empty remainder and is skipped.
            for end in (start + 1)..=parts.len() {
                let query = parts[start..end].join("-");
                let mut rest_parts = Vec::new();
                rest_parts.extend_from_slice(&parts[..start]);
                rest_parts.extend_from_slice(&parts[end..]);
                consider(&query, rest_parts.join("-"), &mut hits, &mut ambiguous);
            }
        }
    } else {
        let digits = token
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits > 0 && digits < token.len() {
            let split_at = token.len() - digits;
            consider(
                &token[split_at..],
                token[..split_at].to_string(),
                &mut hits,
                &mut ambiguous,
            );
        }
    }

    hits.sort_by_key(|a| std::cmp::Reverse((a.rank, a.query_len)));
    let mut viable = Vec::new();
    for hit in hits {
        if resolve_runner_spec(&hit.rest, snapshot).is_ok() {
            viable.push(hit);
        }
    }
    if let Some(best) = viable.first() {
        let tied = viable.iter().any(|hit| {
            hit.rank == best.rank
                && hit.query_len == best.query_len
                && hit.machine.id != best.machine.id
        });
        if tied {
            let names = viable
                .iter()
                .filter(|hit| hit.rank == best.rank && hit.query_len == best.query_len)
                .map(|hit| hit.machine.label.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("ambiguous machine shorthand `{token}` matches multiple machines: {names}");
        }
        return Ok(Some((best.machine, best.rest.clone())));
    }
    for (rest, error) in ambiguous {
        if resolve_runner_spec(&rest, snapshot).is_ok() {
            return Err(error.context(format!("`{rest}` is the runner in `{token}`")));
        }
    }
    Ok(None)
}

/// Main entrypoint: resolves positional launch tokens (from `args.target`) into
/// machine, runner, group, options, prompt, and auto-slug.
pub fn resolve_launch_target(
    tokens: &[String],
    explicit_machine: Option<&str>,
    explicit_selector: bool,
    explicit_prompt: Option<&str>,
    explicit_slug: Option<&str>,
    snapshot: &EffectiveConfigSnapshot,
) -> Result<TargetResolution> {
    // explicit flags with no positional shorthand need no fleet catalog.
    let machines = if tokens.is_empty() {
        Vec::new()
    } else {
        load_machine_catalog(Some(snapshot))
    };
    let local_id = crate::machine::Machine::load_or_init()
        .ok()
        .map(|m| m.id().to_string());
    let local_label = crate::machine::Machine::load_or_init()
        .ok()
        .map(|m| m.label().to_string());

    let mut resolved_machine: Option<String> = None;
    let mut runner_spec: Option<String> = None;
    let mut prompt_tokens: &[String] = &[];

    // Case 1: Runner or group was already explicitly provided via flags (--runner / --group)
    if explicit_selector {
        if explicit_machine.is_none() && !tokens.is_empty() {
            // First token could be machine positional
            if let Ok(Some(m)) = match_machine(&tokens[0], &machines, local_id.as_deref()) {
                resolved_machine = Some(m.label.clone());
                prompt_tokens = &tokens[1..];
            } else {
                prompt_tokens = tokens;
            }
        } else {
            prompt_tokens = tokens;
        }
    } else if !tokens.is_empty() {
        let token0 = &tokens[0];

        // Case 2A: Is token0 an exact runner, canonical harness, or group?
        if is_canonical_harness_runner(token0)
            || snapshot.runners.contains_key(token0)
            || snapshot
                .engine
                .as_ref()
                .is_some_and(|e| e.value.runner_groups.contains_key(token0))
        {
            runner_spec = Some(token0.clone());
            prompt_tokens = &tokens[1..];
        }
        // Case 2B: Does token0 match a standalone machine?
        else if let Ok(Some(m)) = match_machine(token0, &machines, local_id.as_deref()) {
            resolved_machine = Some(m.label.clone());
            if tokens.len() >= 2 {
                runner_spec = Some(tokens[1].clone());
                prompt_tokens = &tokens[2..];
            } else {
                bail!("machine `{}` specified without a runner or group", m.label);
            }
        }
        // Case 2C: machine anywhere in the token (`opus-stowe-64-md`, `copus64`),
        // then the older leading-only fuse (`128cax`, `p1cfh`).
        else if let Some((m, rest)) =
            peel_embedded_machine(token0, &machines, local_id.as_deref(), snapshot)?
        {
            resolved_machine = Some(m.label.clone());
            runner_spec = Some(rest);
            prompt_tokens = &tokens[1..];
        } else if let Ok(Some((m, rest))) =
            split_fused_machine_and_runner(token0, &machines, local_id.as_deref())
        {
            resolved_machine = Some(m.label.clone());
            runner_spec = Some(rest.to_string());
            prompt_tokens = &tokens[1..];
        }
        // Case 2D: token0 is a runner spec for the local machine
        else {
            runner_spec = Some(token0.clone());
            prompt_tokens = &tokens[1..];
        }
    }

    // If machine resolved matches the local machine, clear it so local launch is used
    let is_local = if let Some(m_label) = &resolved_machine {
        let matches_local_label = local_label
            .as_ref()
            .is_some_and(|l| m_label.eq_ignore_ascii_case(l));
        let matches_local_id = local_id
            .as_ref()
            .is_some_and(|id| m_label.eq_ignore_ascii_case(id));
        matches_local_label || matches_local_id
    } else {
        false
    };
    if is_local {
        resolved_machine = None;
    }

    // Resolve runner spec if present
    let (runner, group, options) = if let Some(spec) = &runner_spec {
        let parsed = resolve_runner_spec(spec, snapshot).map_err(|error| {
            // `sh` is the compact sonnet/high spec, so only the names that
            // are not a spec need pointing at the shell launchers
            if matches!(spec.as_str(), "bash" | "zsh" | "fish") {
                anyhow!(
                    "`{spec}` is a shell, not a runner; use `tm run {spec}` or `tm run shell`, or `tm run -- {spec}` for an explicit command"
                )
            } else {
                error
            }
        })?;
        (parsed.runner, parsed.group, parsed.options)
    } else {
        (None, None, BTreeMap::new())
    };

    // Trailing words as prompt
    let prompt = if explicit_prompt.is_none() && !prompt_tokens.is_empty() {
        Some(prompt_tokens.join(" "))
    } else {
        None
    };

    // Auto-slug derived from prompt if slug was not specified
    let slug = if explicit_slug.is_none() {
        if let Some(p) = prompt.as_deref().or(explicit_prompt) {
            crate::title::session_slug_from_prompt_title(p)
                .or_else(|| crate::title::slugify_explicit(p))
        } else {
            None
        }
    } else {
        None
    };

    Ok(TargetResolution {
        machine: resolved_machine,
        runner,
        group,
        options,
        prompt,
        slug,
    })
}

/// Human-readable error for an unknown `--profile` reference, with a hint for the
/// two mix-ups behind every report so far: a runner target passed as `--profile`
/// (`--profile claude-fable`), and a model mistaken for a profile (`--profile fable`).
pub fn describe_unknown_agent(snapshot: &EffectiveConfigSnapshot, reference: &str) -> String {
    let base = format!("unknown profile `{reference}`");
    let pointer = "run bare `tm run` to see models, groups, and profiles";
    if let Some((runner, _)) = find_model_runner(snapshot, reference) {
        return format!(
            "{base}; `{reference}` is a {runner} model: `tm run {runner} -m {reference}` ({pointer})"
        );
    }
    if resolve_runner_spec(reference, snapshot).is_ok() {
        return format!(
            "{base}; did you mean `tm run {reference}`? models and groups take no --profile flag ({pointer})"
        );
    }
    format!("{base} ({pointer})")
}

/// First runner (in catalog order) whose `model` option accepts `name`, using
/// the same three matches `-m` accepts: exact value, label, value suffix.
fn find_model_runner(snapshot: &EffectiveConfigSnapshot, name: &str) -> Option<(String, String)> {
    let want = name.to_ascii_lowercase();
    for runner in snapshot.runners.values() {
        let Some(schema) = runner.value.options.get("model") else {
            continue;
        };
        for choice in &schema.values {
            let OptionValue::String(canonical) = &choice.value else {
                continue;
            };
            let matches = canonical == name || choice.label.eq_ignore_ascii_case(name) || {
                let vl = canonical.to_ascii_lowercase();
                vl.ends_with(&format!("-{want}")) || vl.ends_with(&format!(".{want}"))
            };
            if matches {
                return Some((runner.id.clone(), canonical.clone()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_machines() -> Vec<MachineEntry> {
        vec![
            MachineEntry {
                id: "mc-demo00000003".to_string(),
                label: "alpha-32".to_string(),
                hostname: "host-alpha-32.example.invalid".to_string(),
            },
            MachineEntry {
                id: "mc-demo00000004".to_string(),
                label: "alpha-24".to_string(),
                hostname: "host-alpha-24.example.invalid".to_string(),
            },
            MachineEntry {
                id: "mc-demo00000008".to_string(),
                label: "primary-128".to_string(),
                hostname: "host-primary-128.example.invalid".to_string(),
            },
            MachineEntry {
                id: "mc-demo00000001".to_string(),
                label: "primary-64".to_string(),
                hostname: "host-primary-64.example.invalid".to_string(),
            },
            MachineEntry {
                id: "mc-demo00000007".to_string(),
                label: "compute-64".to_string(),
                hostname: "host-compute-64.example.invalid".to_string(),
            },
            MachineEntry {
                id: "mc-demo00000002".to_string(),
                label: "meadow-16".to_string(),
                hostname: "host-meadow-16.example.invalid".to_string(),
            },
        ]
    }

    fn test_snapshot(files: &[(&str, &str)]) -> std::sync::Arc<EffectiveConfigSnapshot> {
        let root = tempfile::tempdir().expect("config root");
        for (relative, body) in files {
            let path = root.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let report = crate::config_engine::load_from_roots(root.path(), None);
        assert!(
            report.errors.is_empty(),
            "config errors: {:?}",
            report.errors
        );
        report.snapshot.expect("valid snapshot")
    }

    #[test]
    fn launch_shorthand_parses_runner_and_machine_components() {
        {
            let machines = test_machines();
            let local_id = Some("mc-demo00000003");

            assert_eq!(
                match_machine("128", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "primary-128"
            );
            assert_eq!(
                match_machine("primary-128", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "primary-128"
            );
            assert_eq!(
                match_machine("p128", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "primary-128"
            );
            assert_eq!(
                match_machine("p1", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "primary-128"
            );
            assert_eq!(
                match_machine("32", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "alpha-32"
            );
            assert_eq!(
                match_machine("a32", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "alpha-32"
            );
            assert_eq!(
                match_machine("self", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "alpha-32"
            );
            assert_eq!(
                match_machine("c64", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "compute-64"
            );
            assert_eq!(
                match_machine("compute64", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "compute-64"
            );
            assert_eq!(
                match_machine("p64", &machines, local_id)
                    .unwrap()
                    .unwrap()
                    .label,
                "primary-64"
            );
            // "64" alone is ambiguous
            assert!(match_machine("64", &machines, local_id).is_err());
        }

        {
            let machines = test_machines();
            let local_id = Some("mc-demo00000003");

            let (m, rest) = split_fused_machine_and_runner("128cax", &machines, local_id)
                .unwrap()
                .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "cax");

            let (m, rest) =
                split_fused_machine_and_runner("128-codex-astra-xhigh", &machines, local_id)
                    .unwrap()
                    .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "codex-astra-xhigh");

            let (m, rest) = split_fused_machine_and_runner("128cfh", &machines, local_id)
                .unwrap()
                .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "cfh");

            let (m, rest) = split_fused_machine_and_runner("p1cfh", &machines, local_id)
                .unwrap()
                .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "cfh");

            let (m, rest) = split_fused_machine_and_runner("128lg", &machines, local_id)
                .unwrap()
                .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "lg");

            let (m, rest) = split_fused_machine_and_runner("128-lg", &machines, local_id)
                .unwrap()
                .unwrap();
            assert_eq!(m.label, "primary-128");
            assert_eq!(rest, "lg");
        }

        {
            let snap = catalog_snapshot();
            // bare full id, and the same id through the `model:` selector
            let parsed = resolve_runner_spec("muse-spark-1.3", &snap).unwrap();
            assert_spec(&parsed, "muse", Some("muse-spark-1.3"), None);
            let selector: LaunchSelector = "model:muse-spark-1.3".parse().unwrap();
            assert!(matches!(
                selector.resolve(&snap).unwrap(),
                LaunchChoice::Runner("muse-spark-1.3")
            ));
            // a provider path is a full model id too
            let parsed = resolve_runner_spec("opencode-go/deepseek-v4.1-flash", &snap).unwrap();
            assert_spec(
                &parsed,
                "opencode",
                Some("opencode-go/deepseek-v4.1-flash"),
                None,
            );
            // a model no runner lists stays unknown
            let selector: LaunchSelector = "model:no-such-model-9.9".parse().unwrap();
            assert!(selector.resolve(&snap).is_err());
        }

        {
            let mut machines = test_machines();
            machines.push(MachineEntry {
                id: "mc-stowe".to_string(),
                label: "stowe-64".to_string(),
                hostname: "host-stowe-64.example.invalid".to_string(),
            });
            let local_id = Some("mc-demo00000003");
            let snap = catalog_snapshot();
            let peel = |spec: &str| peel_embedded_machine(spec, &machines, local_id, &snap);

            let (machine, rest) = peel("opus-stowe-64-md").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "opus-md");
            let parsed = resolve_runner_spec(&rest, &snap).unwrap();
            assert_spec(&parsed, "claude", Some("claude-opus-5-5"), Some("medium"));

            let (machine, rest) = peel("copus-stowe-64-m").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "copus-m");
            let parsed = resolve_runner_spec(&rest, &snap).unwrap();
            assert_spec(&parsed, "claude", Some("claude-opus-5-5"), Some("medium"));

            let (machine, rest) = peel("copus-stowe-64-md").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "copus-md");

            let (machine, rest) = peel("copus-stowe").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "copus");

            let (machine, rest) = peel("stowe-64-opus-md").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "opus-md");

            let (machine, rest) = peel("opus-s64-md").unwrap().unwrap();
            assert_eq!(machine.label, "stowe-64");
            assert_eq!(rest, "opus-md");

            let (machine, rest) = peel("copus32").unwrap().unwrap();
            assert_eq!(machine.label, "alpha-32");
            assert_eq!(rest, "copus");

            let ambiguous = peel("copus64").unwrap_err();
            let text = format!("{ambiguous:#}");
            assert!(text.contains("64"), "{text}");
            assert!(text.contains("primary-64"), "{text}");

            let ambiguous = peel("cos64").unwrap_err();
            let text = format!("{ambiguous:#}");
            assert!(text.contains("64"), "{text}");
            assert!(text.contains("cos"), "{text}");

            assert!(peel("claude-sonnet-medium").unwrap().is_none());
            assert!(peel("128cax").unwrap().is_none());

            let parsed = resolve_runner_spec("cos", &snap).unwrap();
            assert_spec(&parsed, "codex", Some("gpt-6.2-sol"), None);

            let parsed = resolve_runner_spec("copus", &snap).unwrap();
            assert_spec(&parsed, "claude", Some("claude-opus-5-5"), None);

            let parsed = resolve_runner_spec("opuss-high", &snap).unwrap();
            assert_spec(&parsed, "claude", Some("claude-opus-5-5"), Some("high"));

            let parsed = resolve_runner_spec("claude-sonnet-medium", &snap).unwrap();
            assert_spec(&parsed, "claude", Some("claude-sonnet-5-5"), Some("medium"));
        }

        {
            let snapshot = test_snapshot(&[(
                "runners/local-lab.yaml",
                &runner_with_models("codex", &["example/quartz-2", "lab-silt-1"]),
            )]);
            for spec in ["local-lab:example/quartz-2", "local-lab-quartz-2"] {
                let parsed = resolve_runner_spec(spec, &snapshot).unwrap();
                assert_spec(&parsed, "local-lab", Some("example/quartz-2"), None);
            }
            for spec in ["silt:high", "local-lab:silt:high"] {
                let parsed = resolve_runner_spec(spec, &snapshot).unwrap();
                assert_spec(&parsed, "local-lab", Some("lab-silt-1"), Some("high"));
            }
            assert!(resolve_runner_spec("opencode-unknown", &snapshot).is_err());
        }

        {
            let snapshot = test_snapshot(&[
                (
                    "runners/agy.yaml",
                    &runner_with_models("agy", &["gemini-4-neon", "gemini-4-hydrogen"]),
                ),
                (
                    "runners/agy-lab.yaml",
                    &runner_with_models("agy", &["gemini-4-neon", "gemini-4-hydrogen"]),
                ),
            ]);
            for (spec, runner, model) in [
                ("neon", "agy", Some("gemini-4-neon")),
                ("hydrogen", "agy", Some("gemini-4-hydrogen")),
                ("gemini-4-neon", "agy", Some("gemini-4-neon")),
                ("agy-lab:gemini-4-neon", "agy-lab", Some("gemini-4-neon")),
                ("agy-lab", "agy-lab", None),
            ] {
                let parsed = resolve_runner_spec(spec, &snapshot).unwrap();
                assert_spec(&parsed, runner, model, None);
            }
        }
    }

    fn runner_with_models(adapter: &str, models: &[&str]) -> String {
        let mut body = format!(
            "schema: 1\nadapter: {adapter}\ncommand: [{adapter}]\nmode: control\ncapture_provider_raw: true\noptions:\n  model:\n    type: enum\n    label: Model\n    values:\n"
        );
        for model in models {
            body.push_str(&format!("      - value: {model}\n        label: {model}\n"));
        }
        body.push_str(&format!("presentation:\n  label: {adapter}\n"));
        body
    }

    /// the harness runner files as the context repository ships them
    fn catalog_snapshot() -> std::sync::Arc<EffectiveConfigSnapshot> {
        test_snapshot(&[
            (
                "runners/claude.yaml",
                &runner_with_models(
                    "claude",
                    &[
                        "claude-opus-5-5",
                        "claude-sonnet-5-5",
                        "claude-haiku-5-5",
                        "claude-fable-5-1",
                    ],
                ),
            ),
            (
                "runners/codex.yaml",
                &runner_with_models("codex", &["gpt-6-astra", "gpt-6.1-sol", "gpt-6-luna"]),
            ),
            (
                "runners/muse.yaml",
                &runner_with_models("muse", &["muse-spark-1.3-contributor", "muse-spark-1.3"]),
            ),
            (
                "runners/agy.yaml",
                &runner_with_models("agy", &["gemini-3.8-flash", "claude-opus-4-6-thinking"]),
            ),
            (
                "runners/grok.yaml",
                &runner_with_models("grok", &["grok-4.7", "grok-4.6"]),
            ),
            (
                "runners/opencode.yaml",
                &runner_with_models(
                    "opencode",
                    &[
                        "opencode-go/deepseek-v4.1-flash",
                        "opencode-go/glm-5.3-flash",
                    ],
                ),
            ),
        ])
    }

    fn assert_spec(
        parsed: &ParsedRunnerSpec,
        runner: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        let string = |value: &str| OptionValue::String(value.to_string());
        assert_eq!(parsed.runner.as_deref(), Some(runner), "{parsed:?}");
        assert_eq!(
            parsed.options.get("model"),
            model.map(string).as_ref(),
            "{parsed:?}"
        );
        assert_eq!(
            parsed.options.get("effort"),
            effort.map(string).as_ref(),
            "{parsed:?}"
        );
    }
}
