use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
#[cfg(test)]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::config_engine::AccountUsageBiasSettings;

mod agy_probe;

pub(crate) trait AccountConfiguration {
    fn routing_reserve_percent(&self) -> f64;
    fn usage_refresh_ms(&self) -> Option<u64> {
        None
    }
    fn usage_freshness_ms(&self) -> Option<u64> {
        self.usage_refresh_ms()
    }
    fn usage_bias(&self) -> Option<&AccountUsageBiasSettings> {
        None
    }
    fn configured_models(&self, _provider: &AccountProvider) -> Option<Vec<Option<String>>> {
        None
    }
    fn usage_credits_enabled(&self, _provider: &AccountProvider) -> bool {
        false
    }
    /// Every provider with an `accounts.providers` entry, in config order.
    fn configured_provider_names(&self) -> Vec<String>;
    fn configured_account_names(&self, provider: &AccountProvider) -> Vec<String>;
    fn account_home(&self, provider: &AccountProvider, account: &str) -> Result<String>;
    fn active_account_name(&self, provider: &AccountProvider) -> Result<Option<String>>;
    fn default_routing_strategy(&self) -> Option<AccountRoutingStrategy> {
        None
    }
    /// Whether a real launch may probe a pool whose cached readings are stale
    /// before falling back to the least-exhausted account. Probing spends
    /// provider turns (muse spends one per account), so only production
    /// launches opt in; dry runs, manual bindings, and tests never probe.
    fn refresh_stale_pool_on_launch(&self) -> bool {
        false
    }
}

impl AccountConfiguration for crate::config_engine::EffectiveConfigSnapshot {
    fn configured_models(&self, provider: &AccountProvider) -> Option<Vec<Option<String>>> {
        use crate::config_engine::{OptionValue, RunnerOptionKind};

        let mut models = Vec::new();
        for runner in self.runners.values().map(|runner| &runner.value) {
            let account_provider = runner
                .provider
                .as_deref()
                .and_then(|name| self.providers.get(name))
                .and_then(|route| route.value.account_provider.as_deref())
                .or(runner.account_provider.as_deref());
            if account_provider != Some(provider.as_str())
                && !runner
                    .harnesses
                    .values()
                    .any(|harness| harness.account_provider.as_deref() == Some(provider.as_str()))
            {
                continue;
            }
            match runner.options.get("model") {
                Some(schema) if schema.kind == RunnerOptionKind::Enum => {
                    for choice in &schema.values {
                        let OptionValue::String(model) = &choice.value else {
                            return None;
                        };
                        models.push(Some(model.clone()));
                    }
                    if schema.values.is_empty() {
                        return None;
                    }
                }
                Some(_) => return None,
                None => match runner.defaults.get("model") {
                    Some(OptionValue::String(model)) => models.push(Some(model.clone())),
                    Some(_) => return None,
                    None => models.push(None),
                },
            }
        }
        (!models.is_empty()).then_some(models)
    }

    fn routing_reserve_percent(&self) -> f64 {
        self.engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.reserve_percent)
            .map(f64::from)
            .unwrap_or(0.0)
    }

    fn usage_refresh_ms(&self) -> Option<u64> {
        self.engine
            .as_ref()?
            .value
            .accounts
            .usage_refresh_minutes
            .map(|minutes| minutes * 60_000)
    }

    fn usage_freshness_ms(&self) -> Option<u64> {
        let accounts = &self.engine.as_ref()?.value.accounts;
        Some(
            self.usage_refresh_ms()?
                .saturating_add(accounts.usage_freshness_grace_ms.unwrap_or(0)),
        )
    }

    fn usage_bias(&self) -> Option<&AccountUsageBiasSettings> {
        self.engine.as_ref()?.value.accounts.usage_bias.as_ref()
    }

    fn usage_credits_enabled(&self, provider: &AccountProvider) -> bool {
        self.engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.providers.get(provider.as_str()))
            .and_then(|settings| settings.usage_credits_enabled)
            .unwrap_or(false)
    }

    fn configured_provider_names(&self) -> Vec<String> {
        self.engine
            .as_ref()
            .map(|engine| engine.value.accounts.providers.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn configured_account_names(&self, provider: &AccountProvider) -> Vec<String> {
        self.engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.providers.get(provider.as_str()))
            .map(|settings| {
                let policy = self.local_machine_policy();
                settings
                    .accounts
                    .keys()
                    .filter(|name| {
                        policy.as_ref().is_none_or(|policy| {
                            policy.allows_account(Some(provider.as_str()), Some(name.as_str()))
                        })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn account_home(&self, provider: &AccountProvider, account: &str) -> Result<String> {
        if let Some(reason) = self.machine_account_refusal(Some(provider.as_str()), Some(account)) {
            bail!("{reason}");
        }
        let settings = self
            .engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.providers.get(provider.as_str()))
            .with_context(|| {
                format!("account provider `{}` is not configured", provider.as_str())
            })?;
        let raw = settings
            .accounts
            .get(account)
            .with_context(|| {
                format!(
                    "{} account `{account}` is not configured",
                    provider.as_str()
                )
            })?
            .home
            .to_string_lossy()
            .to_string();
        provider.resolve_home(&expand_configured_account_home(&raw)?)
    }

    fn active_account_name(&self, provider: &AccountProvider) -> Result<Option<String>> {
        let Some(settings) = self
            .engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.providers.get(provider.as_str()))
        else {
            return Ok(None);
        };
        if settings.accounts.is_empty() {
            return Ok(None);
        }
        let account_env = provider.account_env_key();
        let provider_env = provider.active_account_env_key();
        if let Some(path) = settings.active_account_file.as_ref() {
            let path = PathBuf::from(crate::paths::expand_home(&path.to_string_lossy()));
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    if let Some(account) = raw
                        .lines()
                        .next()
                        .map(str::trim)
                        .filter(|value| settings.accounts.contains_key(*value))
                    {
                        return Ok(Some(account.to_string()));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "read {} active account file {}",
                            provider.as_str(),
                            path.display()
                        )
                    });
                }
            }
        }
        if let Some(account) = std::env::var(&account_env)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            return Ok(Some(account));
        }
        if let Some(account) = std::env::var(&provider_env)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            return Ok(Some(account));
        }
        if settings.default_account.is_some() {
            return Ok(settings.default_account.clone());
        }
        // a provider with one account has no ambiguity to resolve, so that
        // account is the default without a pointer naming it.
        Ok(
            match settings.accounts.keys().collect::<Vec<_>>().as_slice() {
                [only] => Some((*only).clone()),
                _ => None,
            },
        )
    }

    fn default_routing_strategy(&self) -> Option<AccountRoutingStrategy> {
        self.engine
            .as_ref()
            .and_then(|engine| engine.value.accounts.default_strategy)
    }

    fn refresh_stale_pool_on_launch(&self) -> bool {
        true
    }
}

pub(crate) const LAUNCH_ACCOUNT_ENV: &str = "TM_LAUNCH_ACCOUNT_JSON";
/// The source of a status row the account harness's local sign-in check wrote.
pub(crate) const LOCAL_SIGN_IN_SOURCE: &str = "harness_sign_in";
const LEAST_EXHAUSTED_FALLBACK_REASON: &str = "all accounts exhausted; least-exhausted";

/// An account provider, named the way the engine config names it.
///
/// The name is data. `accounts.providers` decides which providers have accounts
/// on this machine, and a runner or provider route points at one of them by
/// name. What stays compiled is the adapter half, in [`AccountAdapter`]: the
/// harnesses whose account homes, credential files, and usage panels Team
/// Machine knows how to read. A provider the config names with no adapter still
/// has accounts, routing, pauses, and a status row; only its usage probe and
/// its credential-vault snapshot are unavailable.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(transparent)]
pub struct AccountProvider(String);

/// The compiled shape behind an [`AccountProvider`] name.
///
/// A known adapter's home is resolved through that harness's own rules and it
/// can be probed for usage. [`AccountAdapter::Unsupported`] is a provider the
/// config names that no compiled adapter knows: its home is the configured path
/// with `~` expanded, and it reports status without a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountAdapter {
    Agy,
    Claude,
    Codex,
    Grok,
    Muse,
    Opencode,
    Unsupported,
}

impl AccountProvider {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            bail!("account provider name must not be empty");
        }
        if !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            bail!("account provider `{raw}` must contain only letters, numbers, `_`, or `-`");
        }
        Ok(Self(name))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Name a provider directly, for code that is already about one harness:
    /// claude's keychain items, codex's service tier. Anything that came from a
    /// person or a config file goes through [`AccountProvider::parse`], which
    /// rejects a name that could not be a config key.
    pub(crate) fn named(name: &str) -> Self {
        Self(name.to_string())
    }

    pub(crate) fn adapter(&self) -> AccountAdapter {
        match self.0.as_str() {
            "agy" => AccountAdapter::Agy,
            "claude" => AccountAdapter::Claude,
            "codex" => AccountAdapter::Codex,
            "grok" => AccountAdapter::Grok,
            "muse" => AccountAdapter::Muse,
            "opencode" => AccountAdapter::Opencode,
            _ => AccountAdapter::Unsupported,
        }
    }

    /// Whether the daemon's timed health refresh runs this provider's probe.
    /// A provider the config names that no adapter knows still routes, pauses,
    /// and reports; nothing polls it. Muse's probe spends one minimal
    /// subscription turn per account, so only an explicit `tm account refresh`
    /// runs it; polling it on a timer would spend the window it exists to
    /// measure.
    pub(crate) fn probe_on_timer(&self) -> bool {
        matches!(
            self.adapter(),
            AccountAdapter::Agy
                | AccountAdapter::Claude
                | AccountAdapter::Codex
                | AccountAdapter::Grok
        )
    }

    /// whether this provider's limits are set per model. Antigravity's are: a
    /// model that hits its weekly limit leaves the login's other models
    /// working. Every other provider's limit covers the whole account.
    pub(crate) fn quota_is_per_model(&self) -> bool {
        self.adapter() == AccountAdapter::Agy
    }

    /// The provider name as an environment-variable stem, so a provider the
    /// config adds tomorrow gets `TM_<NAME>_ACCOUNT` and `<NAME>_HOME` without
    /// a code change. That is the shape `grok` already uses.
    fn env_stem(&self) -> String {
        self.0.to_ascii_uppercase().replace('-', "_")
    }

    /// Team Machine's own selector for this provider, set on every launch.
    fn account_env_key(&self) -> String {
        match self.adapter() {
            AccountAdapter::Claude => "TM_CLAUDE_ACCOUNT".to_string(),
            AccountAdapter::Codex => "TM_CODEX_ACCOUNT".to_string(),
            AccountAdapter::Agy
            | AccountAdapter::Grok
            | AccountAdapter::Muse
            | AccountAdapter::Opencode
            | AccountAdapter::Unsupported => format!("TM_{}_ACCOUNT", self.env_stem()),
        }
    }

    /// The provider-native active-account variable read back on launch.
    fn active_account_env_key(&self) -> String {
        format!("{}_ACTIVE_ACCOUNT", self.env_stem())
    }

    /// The variable that pins an account's home for a direct launch.
    pub(crate) fn direct_path_env(&self) -> String {
        match self.adapter() {
            AccountAdapter::Claude => "TM_CLAUDE_CONFIG".to_string(),
            AccountAdapter::Codex => "TM_CODEX_HOME".to_string(),
            AccountAdapter::Agy
            | AccountAdapter::Grok
            | AccountAdapter::Muse
            | AccountAdapter::Opencode
            | AccountAdapter::Unsupported => {
                format!("TM_{}_HOME", self.env_stem())
            }
        }
    }

    /// The variable that carries an account's home. For harnesses with a
    /// native home variable this is that variable. Muse Code has none: it
    /// derives its config and data roots from `XDG_CONFIG_HOME` and
    /// `XDG_DATA_HOME`, so an account's home is a profile directory Team
    /// Machine owns (`config/` and `data/` inside it) and `TM_MUSE_HOME` is
    /// the only variable that names it end to end.
    pub(crate) fn home_env(&self) -> String {
        match self.adapter() {
            AccountAdapter::Claude => "CLAUDE_CONFIG_DIR".to_string(),
            AccountAdapter::Codex => "CODEX_HOME".to_string(),
            AccountAdapter::Muse => "TM_MUSE_HOME".to_string(),
            AccountAdapter::Agy
            | AccountAdapter::Grok
            | AccountAdapter::Opencode
            | AccountAdapter::Unsupported => format!("{}_HOME", self.env_stem()),
        }
    }

    /// Resolve a configured account home the way this provider's harness
    /// expects it.
    pub(crate) fn resolve_home(&self, raw: &str) -> Result<String> {
        match self.adapter() {
            AccountAdapter::Claude => crate::config::resolve_claude_config_dir_path(raw),
            AccountAdapter::Codex => crate::config::resolve_codex_home_path(raw),
            AccountAdapter::Agy
            | AccountAdapter::Grok
            | AccountAdapter::Muse
            | AccountAdapter::Opencode
            | AccountAdapter::Unsupported => Ok(PathBuf::from(crate::paths::expand_home(raw))
                .to_string_lossy()
                .to_string()),
        }
    }
}

/// The environment that points Muse Code at one account profile.
///
/// The CLI reads `$XDG_CONFIG_HOME/muse` for settings and credentials and
/// `$XDG_DATA_HOME/muse` for sessions, and stores exactly one account per
/// pair. `MUSE_HOME` is what Team Machine's session-log decoder tails;
/// `MUSE_AUTH_PATH` is what the launcher reads to download the binary, since
/// it cannot see `TBH_CREDENTIAL_BACKEND`.
///
/// `TBH_CREDENTIAL_BACKEND=file` is not optional. The macOS keychain holds one
/// credential per user, and a profile run with the default backend reads its
/// `auth.json` token only to MIGRATE it into that shared item, silently making
/// every profile the same account. Measured: an auth.json with
/// `storage: file` and a live token still migrated on a run without the
/// variable. With it, the token stays in the profile and the keychain is
/// untouched.
pub(crate) fn muse_profile_env(home: &str) -> BTreeMap<String, String> {
    let root = Path::new(home);
    let config = root.join("config");
    let data = root.join("data");
    let mut env = BTreeMap::from([
        (
            "XDG_CONFIG_HOME".to_string(),
            config.to_string_lossy().to_string(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            data.to_string_lossy().to_string(),
        ),
        (
            "MUSE_HOME".to_string(),
            data.join("muse").to_string_lossy().to_string(),
        ),
        (
            "MUSE_AUTH_PATH".to_string(),
            config.join("muse/auth.json").to_string_lossy().to_string(),
        ),
        ("TBH_CREDENTIAL_BACKEND".to_string(), "file".to_string()),
    ]);
    // preserve the caller's toolchain roots before account isolation changes xdg.
    for (mise_key, xdg_key, default_root) in [
        ("MISE_CONFIG_DIR", "XDG_CONFIG_HOME", ".config"),
        ("MISE_DATA_DIR", "XDG_DATA_HOME", ".local/share"),
    ] {
        let nonempty_var = |key| std::env::var_os(key).filter(|value| !value.is_empty());
        let original_root = nonempty_var(mise_key).map(PathBuf::from).or_else(|| {
            nonempty_var(xdg_key)
                .map(PathBuf::from)
                .or_else(|| {
                    nonempty_var("HOME")
                        .map(PathBuf::from)
                        .or_else(|| crate::paths::login_home_dir().ok())
                        .map(|home| home.join(default_root))
                })
                .map(|root| root.join("mise"))
        });
        if let Some(root) = original_root {
            env.insert(mise_key.to_string(), root.to_string_lossy().to_string());
        }
    }
    env
}

/// Insert an account's static home environment without invoking harness scripts.
fn insert_home_env_base(
    provider: &AccountProvider,
    home: &str,
    env: &mut BTreeMap<String, String>,
) {
    env.insert(provider.home_env(), home.to_string());
    if provider.adapter() == AccountAdapter::Muse {
        env.extend(muse_profile_env(home));
    }
    if provider.adapter() == AccountAdapter::Codex {
        crate::codex_refresh::insert_env(home, env);
    }
}

/// Insert an account's home and derived harness environment (via its harness
/// script in readonly mode when one is defined).
fn insert_home_env(provider: &AccountProvider, home: &str, env: &mut BTreeMap<String, String>) {
    insert_home_env_base(provider, home, env);
    if crate::scripts::has_account_harness(provider.as_str())
        && let Ok(Some(prepared)) = crate::scripts::harness_prepare_home(
            provider.as_str(),
            Some(Path::new(home)),
            None,
            crate::scripts::HarnessPreparePurpose::Env,
            true,
        )
    {
        for key in &prepared.env_remove {
            env.remove(key);
        }
        env.extend(prepared.env);
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    Default,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AccountRoutingStrategy {
    #[default]
    Fixed,
    PreferredThenFallback,
    RoundRobin,
    LeastUsed,
    Manual,
}

impl AccountRoutingStrategy {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "fixed" => Ok(Self::Fixed),
            "preferred_then_fallback" | "fallback" => Ok(Self::PreferredThenFallback),
            "round_robin" => Ok(Self::RoundRobin),
            "least_used" => Ok(Self::LeastUsed),
            "manual" => Ok(Self::Manual),
            other => bail!(
                "unknown account strategy `{other}`; expected fixed, preferred_then_fallback, round_robin, least_used, or manual"
            ),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AccountRoutingStrategy::Fixed => "fixed",
            AccountRoutingStrategy::PreferredThenFallback => "preferred_then_fallback",
            AccountRoutingStrategy::RoundRobin => "round_robin",
            AccountRoutingStrategy::LeastUsed => "least_used",
            AccountRoutingStrategy::Manual => "manual",
        }
    }

    /// Whether this strategy picks by health rather than by operator pin.
    /// Automatic routing never hands back a signed-out or paused account: a
    /// pin the operator chose may still launch (see
    /// [`ensure_explicit_account_usable`]), but rotation must refuse instead
    /// of booting a session that greets with "Not logged in".
    pub(crate) fn is_automatic(self) -> bool {
        matches!(
            self,
            AccountRoutingStrategy::PreferredThenFallback
                | AccountRoutingStrategy::RoundRobin
                | AccountRoutingStrategy::LeastUsed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccountPolicy {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
    #[serde(default, skip_serializing_if = "is_fixed_strategy")]
    pub strategy: AccountRoutingStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pool: Vec<String>,
}

impl Default for AccountPolicy {
    fn default() -> Self {
        Self {
            account: String::new(),
            strategy: AccountRoutingStrategy::Fixed,
            pool: Vec::new(),
        }
    }
}

fn is_fixed_strategy(strategy: &AccountRoutingStrategy) -> bool {
    *strategy == AccountRoutingStrategy::Fixed
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Active,
    /// available on approved usage credits after an included window is spent.
    Credits,
    /// Usable, but under [`ROUTING_MIN_AVAILABLE_PERCENT`] — routing keeps a
    /// reserve and prefers a healthier account, yet this one still works. Kept
    /// distinct from `RateLimited`/`QuotaExceeded`, which mean the provider
    /// actually turned us away: reporting a 9%-remaining account as "exceeded"
    /// reads as "unusable" and is simply false.
    Low,
    RateLimited,
    QuotaExceeded,
    Paused,
    /// No usable credentials for this account **on this machine**. The account
    /// itself may be perfectly healthy and signed in elsewhere — this is a
    /// local-auth fact, not a statement about the account.
    ///
    /// `alias` reads state.json files written before the rename. Health is a
    /// refreshed cache, so this only has to bridge the window between a binary
    /// upgrade and the next probe — without it every account reads `unknown`
    /// and loses its percentages until something forces a refresh.
    #[serde(alias = "deactivated")]
    SignedOut,
    #[default]
    Unknown,
}

impl AccountStatus {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "active" => Ok(Self::Active),
            "credits" => Ok(Self::Credits),
            "low" => Ok(Self::Low),
            "rate_limited" => Ok(Self::RateLimited),
            "quota_exceeded" => Ok(Self::QuotaExceeded),
            "paused" => Ok(Self::Paused),
            "signed_out" | "deactivated" => Ok(Self::SignedOut),
            "unknown" => Ok(Self::Unknown),
            other => bail!(
                "unknown account status `{other}`; expected active, credits, low, rate_limited, quota_exceeded, paused, signed_out, or unknown"
            ),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AccountStatus::Active => "active",
            AccountStatus::Credits => "credits",
            AccountStatus::Low => "low",
            AccountStatus::RateLimited => "rate_limited",
            AccountStatus::QuotaExceeded => "quota_exceeded",
            AccountStatus::Paused => "paused",
            AccountStatus::SignedOut => "signed_out",
            AccountStatus::Unknown => "unknown",
        }
    }

    /// Human-facing explanation, so callers never have to interpret the enum
    /// themselves and drift from what it actually means.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            AccountStatus::Active => "healthy",
            AccountStatus::Credits => "available on usage credits",
            AccountStatus::Low => "usable but low",
            AccountStatus::RateLimited => "rate limited",
            AccountStatus::QuotaExceeded => "out of quota",
            AccountStatus::Paused => "paused",
            AccountStatus::SignedOut => "not signed in on this machine",
            AccountStatus::Unknown => "unknown",
        }
    }

    fn is_active(self) -> bool {
        matches!(self, Self::Active | Self::Credits)
    }

    /// The provider will not serve this account right now. `Low` is
    /// deliberately absent: it still works, it just isn't the first pick.
    pub(crate) fn is_unusable(self) -> bool {
        matches!(
            self,
            Self::RateLimited | Self::QuotaExceeded | Self::Paused | Self::SignedOut
        )
    }
}

pub(crate) fn ensure_explicit_account_usable(
    metadata: &LaunchAccountMetadata,
    allow_signed_out_login: bool,
    allow_paused: bool,
) -> Result<()> {
    // a direct `tm run grok` or respawn bypasses group admission, so fail fast when
    // the target home has no grok login instead of dying at ACP initialize
    // with `did not advertise cached_token authentication`. a promptless
    // bare-runner session stays a login path and may proceed to sign in.
    if metadata.provider == "grok"
        && !allow_signed_out_login
        && !allow_paused
        && let Some(home) = metadata.home.as_deref()
        && let Some(reason) = harness_sign_in_refusal("grok", Some(Path::new(home)))
    {
        bail!("{reason}");
    }
    if metadata.requested != "explicit" {
        return Ok(());
    }
    if !metadata.status_at_start.is_unusable() {
        return Ok(());
    }
    if allow_paused {
        return Ok(());
    }
    // A promptless bare-runner session is how an operator reaches the
    // provider's interactive login. Automated launches still fail closed.
    if allow_signed_out_login && metadata.status_at_start == AccountStatus::SignedOut {
        return Ok(());
    }
    let account = metadata.name.as_deref().unwrap_or("unknown");
    bail!(
        "refusing explicit {} account `{account}` because it is {}; choose a healthy account or refresh its status before retrying",
        metadata.provider,
        metadata.status_at_start.describe()
    );
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccountIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

impl AccountIdentity {
    pub(crate) fn dedupe_key(&self) -> Option<String> {
        self.account_id
            .as_deref()
            .map(|id| format!("id:{id}"))
            .or_else(|| {
                self.email
                    .as_deref()
                    .map(|email| format!("email:{}", email.to_ascii_lowercase()))
            })
            .or_else(|| {
                self.subject
                    .as_deref()
                    .map(|subject| format!("sub:{subject}"))
            })
    }

    pub(crate) fn display(&self) -> String {
        match (self.email.as_deref(), self.account_id.as_deref()) {
            (Some(email), Some(account_id)) => format!("{email} ({account_id})"),
            (Some(email), None) => email.to_string(),
            (None, Some(account_id)) => account_id.to_string(),
            (None, None) => self
                .subject
                .clone()
                .unwrap_or_else(|| "unknown identity".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccountStatusSnapshot {
    pub provider: String,
    pub account: String,
    #[serde(default)]
    pub status: AccountStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<AccountIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_primary_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_secondary_percent: Option<f64>,
    /// Per-model weekly windows, keyed by the label the provider uses for them
    /// (Claude's `/usage` panel prints one row per capped model). The account's
    /// headline percentages say nothing about these, so an account with plenty
    /// of general headroom can still refuse one model. Empty when the provider
    /// reports no per-model window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub available_model_week_percent: BTreeMap<String, f64>,
    /// Codex usage-credit balance when the provider reports one. Codex keeps
    /// serving requests from credits after the included window reaches 0%, so
    /// a used-up window with a balance is billing credits, not stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_balance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_usage_resets: Option<u64>,
    /// explicit codex permission to use included quota, with nonempty windows
    /// and no independent limit. percentages alone cannot answer a refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_usage_allowed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_reset_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_reset_at_ms: Option<u64>,
    /// length of the weekly window, which model selection needs to turn a used
    /// fraction into a burn rate. Absent on readings stored before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_window_ms: Option<u64>,
    // routing's selected relief timestamp is separate from each observed window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl AccountStatusSnapshot {
    fn unknown(provider: &AccountProvider, account: &str) -> Self {
        Self {
            provider: provider.as_str().to_string(),
            account: account.to_string(),
            status: AccountStatus::Unknown,
            identity: None,
            available_primary_percent: None,
            available_secondary_percent: None,
            available_model_week_percent: BTreeMap::new(),
            credits_balance: None,
            available_usage_resets: None,
            subscription_usage_allowed: None,
            primary_reset_at_ms: None,
            secondary_reset_at_ms: None,
            secondary_window_ms: None,
            reset_at_ms: None,
            last_checked_ms: None,
            last_success_ms: None,
            last_error: None,
            source: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccountModelQuotaRefusal {
    /// null identifies the provider's default model.
    pub model: Option<String>,
    pub observed_at_ms: u64,
    pub reset_at_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccountStatusView {
    #[serde(flatten)]
    pub snapshot: AccountStatusSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary_used_percent: Option<f64>,
    pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_quota_refusals: Vec<AccountModelQuotaRefusal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_agents: Vec<String>,
}

impl From<AccountStatusSnapshot> for AccountStatusView {
    fn from(snapshot: AccountStatusSnapshot) -> Self {
        let signed_in = snapshot_signed_in(&snapshot);
        Self {
            primary_used_percent: snapshot.available_primary_percent.map(|left| 100.0 - left),
            secondary_used_percent: snapshot
                .available_secondary_percent
                .map(|left| 100.0 - left),
            signed_in,
            model_quota_refusals: Vec::new(),
            disabled_agents: Vec::new(),
            snapshot,
        }
    }
}

pub(crate) fn account_status_views(
    snapshots: Vec<AccountStatusSnapshot>,
) -> Result<Vec<AccountStatusView>> {
    let state = AccountState::load()?;
    let now = crate::events::now_ms();
    snapshots
        .into_iter()
        .map(|snapshot| {
            let provider = AccountProvider::parse(&snapshot.provider)?;
            let mut view = AccountStatusView::from(snapshot);
            let base = status_key(&provider, &view.snapshot.account);
            if let Some(decision) = state.pause_decisions.get(&base) {
                view.disabled_agents = decision.disabled_agents.clone();
            }
            if provider.quota_is_per_model() {
                let prefix = format!("{base}:");
                view.model_quota_refusals = state
                    .quota_refusals
                    .iter()
                    .filter(|(key, refusal)| {
                        (*key == &base || key.starts_with(&prefix))
                            && is_quota_refused_at(
                                &state,
                                &provider,
                                &view.snapshot.account,
                                refusal.model.as_deref(),
                                now,
                            )
                    })
                    .map(|(_, refusal)| AccountModelQuotaRefusal {
                        model: refusal.model.clone(),
                        observed_at_ms: refusal.observed_at_ms,
                        reset_at_ms: refusal.reset_at_ms,
                    })
                    .collect();
            }
            Ok(view)
        })
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AccountState {
    #[serde(default)]
    statuses: BTreeMap<String, AccountStatusSnapshot>,
    // provider health underneath paused rows, independent of routing policy.
    // the row itself stays paused, including when another writer saves it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    paused_accounts: BTreeMap<String, AccountStatus>,
    // the newest operator pause or unpause per account, so a machine that
    // missed the live broadcast converges on the fleet's decision.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pause_decisions: BTreeMap<String, PauseDecision>,
    #[serde(default)]
    round_robin: BTreeMap<String, usize>,
    // committed picks per route key; indexes the usage-weighted cycle.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    round_robin_turns: BTreeMap<String, u64>,
    /// Accounts whose own session was just refused for quota, keyed like
    /// `statuses`. Deliberately NOT a status snapshot: a refusal observed by
    /// one session is evidence about one request, and 9672c83d4 established
    /// that only a probe or an operator may state an account's stored health.
    /// Routing reads a live one as exhausted until its reset, which is a view
    /// over this map, never a measurement.
    #[serde(default)]
    quota_refusals: BTreeMap<String, QuotaRefusal>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    account_quota_clears: BTreeMap<String, AccountQuotaClears>,
    #[serde(skip)]
    refusal_ttls: std::sync::OnceLock<(u64, u64)>,
    /// when a call on a paid API runner last succeeded and lifted its balance
    /// hold. Kept after the hold is gone so a hold another machine shares late
    /// is judged against it: only a refusal observed after the clear stands.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    runner_cleared_at_ms: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AccountQuotaClears {
    #[serde(default)]
    account: u64,
    #[serde(default)]
    agy_gemini: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, u64>,
}

impl AccountQuotaClears {
    fn cleared_at(&self, model: Option<&str>) -> u64 {
        match model {
            None => self.account.max(self.agy_gemini),
            Some(model) => {
                let exact = self.models.get(model).copied().unwrap_or_default();
                if model.starts_with("gemini-") {
                    exact.max(self.agy_gemini)
                } else {
                    exact
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QuotaRefusal {
    /// a structured provider quota error, rather than terminal text.
    #[serde(default)]
    pub(crate) provider_event: bool,
    pub(crate) observed_at_ms: u64,
    pub(crate) message: String,
    /// the provider's reset, when known. without one, routing has a bounded
    /// hold; explicit installed-credential refresh may clear an older refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reset_at_ms: Option<u64>,
    /// the model this refusal covers, for a provider whose limits are per model
    /// (agy). `None` is the default model, which is what a launch without
    /// `--model` runs, and every refusal of a provider whose limit covers the
    /// whole account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LaunchAccountMetadata {
    pub provider: String,
    pub requested: String,
    pub strategy: AccountRoutingStrategy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pool: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub status_at_start: AccountStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl LaunchAccountMetadata {
    pub(crate) fn account_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountExclusion {
    pub provider: String,
    pub account: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaunchAccountRequest {
    pub selector: Option<String>,
    pub strategy: Option<AccountRoutingStrategy>,
    pub pool: Vec<String>,
    /// Home of an unnamed account a resume must keep. An agent pool must not
    /// route that launch onto a different account.
    pub pinned_home: Option<String>,
    /// a refusal reroute excludes this login only within its provider.
    pub excluded_account: Option<AccountExclusion>,
    /// the model the launch runs, read from its final command by the launch
    /// plan. Only a per-model provider's refusals read it, and `None` is the
    /// default model, so a bare launch leaves it unset.
    pub model: Option<String>,
    /// the agent id launching this session (e.g. `worker`, `lead`), so
    /// automatic routing skips accounts disabled for that agent.
    pub agent: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedLaunchAccount {
    pub env: BTreeMap<String, String>,
    pub metadata: LaunchAccountMetadata,
}

pub(crate) fn metadata_from_env() -> Option<LaunchAccountMetadata> {
    std::env::var(LAUNCH_ACCOUNT_ENV)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

pub(crate) fn metadata_env(metadata: &LaunchAccountMetadata) -> Result<(String, String)> {
    Ok((
        LAUNCH_ACCOUNT_ENV.to_string(),
        serde_json::to_string(metadata).context("serialize launch account metadata")?,
    ))
}

pub(crate) fn resolve_launch_account<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    cwd: Option<&Path>,
    existing_env: &BTreeMap<String, String>,
    request: &LaunchAccountRequest,
    commit_round_robin: bool,
    allow_paused: bool,
) -> Result<Option<ResolvedLaunchAccount>> {
    resolve_launch_account_with_prepare(
        cfg,
        provider,
        cwd,
        existing_env,
        request,
        commit_round_robin,
        allow_paused,
        true,
        &Default::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_launch_account_with_prepare<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    cwd: Option<&Path>,
    existing_env: &BTreeMap<String, String>,
    request: &LaunchAccountRequest,
    commit_round_robin: bool,
    allow_paused: bool,
    prepare_home: bool,
    decisions: &crate::launch_policy::RunnerAccountDecisions,
) -> Result<Option<ResolvedLaunchAccount>> {
    if let Some(selector) = request.selector.as_deref().map(str::trim)
        && selector.is_empty()
    {
        bail!("account selector must not be empty");
    }

    // a resume that already has a home and no account name keeps that home.
    // routing again would name a different account while the rollout stays put.
    if let Some(home) = request
        .pinned_home
        .as_deref()
        .map(str::trim)
        .filter(|home| !home.is_empty())
    {
        let home = provider.resolve_home(home)?;
        let mut resolved = pinned_env_account(provider, home, "env", prepare_home);
        resolved.metadata.project_id = cwd.map(|cwd| {
            crate::projects::ProjectRecord::derive(
                cwd,
                crate::machine::this_machine_id().as_deref(),
            )
            .project_id
        });
        return Ok(Some(resolved));
    }

    if let Some(named) = request
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|selector| !matches!(*selector, "active" | "project"))
    {
        let mut policy = AccountPolicy {
            account: named.to_string(),
            strategy: request.strategy.unwrap_or(AccountRoutingStrategy::Fixed),
            pool: request.pool.clone(),
        };
        if policy.pool.is_empty() {
            policy.pool.push(named.to_string());
        }
        return resolve_policy(
            cfg,
            provider,
            cwd,
            existing_env,
            "explicit",
            policy,
            commit_round_robin,
            allow_paused,
            prepare_home,
            request.model.as_deref(),
            request.agent.as_deref(),
            request.excluded_account.as_ref(),
            decisions,
        )
        .map(Some);
    }

    if request.selector.is_none()
        && !request
            .strategy
            .is_some_and(AccountRoutingStrategy::is_automatic)
        && !request
            .excluded_account
            .as_ref()
            .is_some_and(|excluded| excluded.provider == provider.as_str())
        && let Some(direct) = direct_env_account(
            cfg,
            provider,
            allow_paused,
            prepare_home,
            request.agent.as_deref(),
        )?
        && decisions.reason(direct.metadata.name.as_deref()).is_none()
    {
        return Ok(Some(direct));
    }

    // One canonical switch: the active pointer `tm account use` writes. A
    // per-project policy used to override it here, so `use` silently did
    // nothing in pinned projects while `show` claimed the switch had landed
    // (and daemon spawns kept the pin). That second knob is gone: every
    // selector-less launch routes from the active pointer by health and usage.
    let explicit_active = request.selector.as_deref().map(str::trim) == Some("active");
    let Some(active) = active_account_name(cfg, provider)? else {
        if explicit_active {
            bail!("{} has no active/default account", provider.as_str());
        }
        if let Some(pinned_home) = existing_env
            .get(&provider.home_env())
            .filter(|value| !value.trim().is_empty())
        {
            return Ok(Some(pinned_env_account(
                provider,
                pinned_home.clone(),
                "launch_env",
                prepare_home,
            )));
        }
        return Ok(None);
    };
    // the saved pointer only leads the pool; routing picks by health and usage.
    let strategy = request.strategy.unwrap_or(
        cfg.default_routing_strategy()
            .unwrap_or(AccountRoutingStrategy::RoundRobin),
    );
    let mut pool = request.pool.clone();
    if pool.is_empty() {
        pool = configured_account_names(cfg, provider);
    }
    let policy = AccountPolicy {
        account: active,
        strategy,
        pool,
    };
    resolve_policy(
        cfg,
        provider,
        cwd,
        existing_env,
        "active",
        policy,
        commit_round_robin,
        allow_paused,
        prepare_home,
        request.model.as_deref(),
        request.agent.as_deref(),
        request.excluded_account.as_ref(),
        decisions,
    )
    .map(Some)
}

fn direct_env_account<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    allow_paused: bool,
    prepare_home: bool,
    agent: Option<&str>,
) -> Result<Option<ResolvedLaunchAccount>> {
    let Some(home) = direct_account_home(provider)? else {
        return Ok(None);
    };
    // inherited homes fall through when paused or disabled for this agent so
    // child/automatic launches route around operator exclusions; a person launch
    // keeps its own home.
    if !allow_paused {
        let state = AccountState::load()?;
        for account in configured_account_names(cfg, provider) {
            if is_operator_excluded(&state, provider, &account, agent)
                && cfg
                    .account_home(provider, &account)
                    .is_ok_and(|configured| configured == home)
            {
                return Ok(None);
            }
        }
    }
    let mut env = BTreeMap::new();
    if prepare_home {
        insert_home_env(provider, &home, &mut env);
    } else {
        insert_home_env_base(provider, &home, &mut env);
    }
    let metadata = LaunchAccountMetadata {
        provider: provider.as_str().to_string(),
        requested: "env".to_string(),
        strategy: AccountRoutingStrategy::Fixed,
        pool: Vec::new(),
        name: None,
        service_tier: codex_service_tier_from_home(provider, Some(&home)),
        home: Some(home),
        fallback_reason: None,
        status_at_start: AccountStatus::Unknown,
        project_id: None,
    };
    Ok(Some(ResolvedLaunchAccount { env, metadata }))
}

pub(crate) fn direct_account_home(provider: &AccountProvider) -> Result<Option<String>> {
    let Some(raw) = std::env::var(provider.direct_path_env())
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        return Ok(None);
    };
    provider.resolve_home(&raw).map(Some)
}

pub(crate) fn active_account_home<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
) -> Result<Option<String>> {
    if let Some(home) = direct_account_home(provider)? {
        return Ok(Some(home));
    }
    let Some(account) = cfg.active_account_name(provider)? else {
        return Ok(None);
    };
    cfg.account_home(provider, &account).map(Some)
}

#[allow(clippy::too_many_arguments)]
fn resolve_policy<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    cwd: Option<&Path>,
    existing_env: &BTreeMap<String, String>,
    requested: &str,
    mut policy: AccountPolicy,
    commit_round_robin: bool,
    allow_paused: bool,
    prepare_home: bool,
    model: Option<&str>,
    agent: Option<&str>,
    excluded_account: Option<&AccountExclusion>,
    decisions: &crate::launch_policy::RunnerAccountDecisions,
) -> Result<ResolvedLaunchAccount> {
    let mut pool = normalized_pool(&policy);
    if let Some(excluded) =
        excluded_account.filter(|excluded| excluded.provider == provider.as_str())
    {
        // filter after normalization, which adds the active preference to the
        // pool, and before selection so a healthy alternate is considered.
        let identity = account_identity(cfg, provider, &excluded.account)
            .ok()
            .flatten()
            .and_then(|identity| identity.dedupe_key());
        let is_excluded = |account: &str| {
            account == excluded.account
                || identity.as_ref().is_some_and(|identity| {
                    account_identity(cfg, provider, account)
                        .ok()
                        .flatten()
                        .and_then(|candidate| candidate.dedupe_key())
                        .as_ref()
                        == Some(identity)
                })
        };
        if matches!(
            policy.strategy,
            AccountRoutingStrategy::Fixed | AccountRoutingStrategy::Manual
        ) && is_excluded(policy.account.trim())
        {
            bail!(
                "the fixed account `{}` is the refused account",
                policy.account
            );
        }
        pool.retain(|account| !is_excluded(account));
        if pool.is_empty() {
            bail!(
                "no other eligible account after excluding refused account `{}`",
                excluded.account
            );
        }
    }
    if matches!(
        policy.strategy,
        AccountRoutingStrategy::Fixed | AccountRoutingStrategy::Manual
    ) && let Some(reason) = decisions.reason(Some(policy.account.trim()))
    {
        bail!("{reason}");
    }
    let mut refusal = None;
    pool.retain(|account| match decisions.reason(Some(account)) {
        Some(reason) => {
            refusal = Some(reason);
            false
        }
        None => true,
    });
    if pool.is_empty()
        && let Some(reason) = refusal
    {
        bail!("{reason}");
    }
    if pool.is_empty()
        && let Some(pinned_home) = existing_env
            .get(&provider.home_env())
            .filter(|value| !value.trim().is_empty())
    {
        return Ok(pinned_env_account(
            provider,
            pinned_home.clone(),
            "launch_env",
            prepare_home,
        ));
    }
    if pool.is_empty() {
        bail!(
            "{} account policy `{requested}` has no account or pool",
            provider.as_str()
        );
    }
    // Drop pool members whose home can't be resolved on THIS machine (e.g. a
    // fallback account whose config dir isn't present here). A broken fallback
    // must never block launching a healthy preferred account; it just can't be
    // selected. Keep the first error so an entirely-unresolvable pool still
    // reports something actionable instead of a bare "no account" message.
    let mut first_pool_error = None;
    pool.retain(|account| match cfg.account_home(provider, account) {
        Ok(_) => true,
        Err(err) => {
            if first_pool_error.is_none() {
                first_pool_error =
                    Some(err.context(format!("resolve {} account `{account}`", provider.as_str())));
            }
            false
        }
    });
    if pool.is_empty() {
        return Err(first_pool_error.unwrap_or_else(|| {
            anyhow::anyhow!(
                "{} account policy `{requested}` has no resolvable account",
                provider.as_str()
            )
        }));
    }
    let mut state = AccountState::load()?;
    // If the preferred account itself was unresolvable and got dropped, retarget
    // the sticky preference at the first resolvable pool member so downstream
    // selection can't hand back an account we can't launch.
    if !pool.iter().any(|account| account == policy.account.trim())
        && let Some(first) = pool
            .iter()
            .find(|account| !is_operator_excluded(&state, provider, account, agent))
            .or_else(|| pool.first())
            .cloned()
    {
        policy.account = first;
    }
    pool = dedupe_pool_by_identity(cfg, provider, &pool);
    let reserve = cfg.routing_reserve_percent();
    let allow_credits = cfg.usage_credits_enabled(provider);
    // A muse launch about to fall back to the least-exhausted account on stale
    // readings re-probes the stale members first: picking the least-bad account
    // from days-old data boots sessions onto spent accounts. Only real automatic
    // muse launches probe — dry runs and manual bindings never spend turns —
    // and only when no member has routing capacity on the cached data. Only
    // members with no fresh hold are probed: pauses, local sign-outs, live
    // refusals, and exhaustion until a reset still ahead never spend a turn.
    // A failed refresh keeps the cached rows, so the launch proceeds as
    // before. A failed state reload after a successful refresh fails the
    // launch closed: a pause or refusal may have landed while the probes
    // ran, and the pre-probe snapshot cannot prove it did not.
    if commit_round_robin
        && !allow_paused
        && provider.adapter() == AccountAdapter::Muse
        && cfg.refresh_stale_pool_on_launch()
        && let Some(freshness_ms) = cfg.usage_freshness_ms()
        && best_available(&state, provider, &pool, reserve, allow_credits, model).is_none()
    {
        let stale: Vec<String> = pool
            .iter()
            .filter(|account| {
                pool_reading_is_stale(&state, provider, account, model, freshness_ms)
                    && !signed_out_here(cfg, provider, account)
            })
            .cloned()
            .collect();
        if !stale.is_empty()
            && let Ok(statuses) = refresh_account_list(cfg, provider, stale, true)
        {
            crate::commands::account::share_measurements_background(statuses);
            state =
                AccountState::load().context("reload account state after stale-pool refresh")?;
        }
    }
    // A quota refusal, or a probe that read the account out until a reset
    // still ahead, deprioritizes; it must never be able to make a launch
    // impossible, which is also why it is not a status. Prefer members that
    // are neither refused, paused, nor signed out — but when every member is
    // refused or worse, refused accounts stay as last resort: a stale refusal
    // must not force a launch onto a signed-out account, nor refuse a launch
    // a merely-refused account could serve. Paused members stay dropped (an
    // operator exclusion), so an all-paused pool still fails closed below.
    {
        let fresh: Vec<String> = pool
            .iter()
            .filter(|account| {
                let refused = is_quota_refused(&state, provider, account, model);
                let status = routing_status_for_snapshot(
                    &status_for(&state, provider, account),
                    reserve,
                    refused,
                    allow_credits,
                );
                // only authoritative limit evidence contributes a reset.
                // codex subscription usage does not prove a request refusal.
                !refused
                    && exhausted_until(&state, provider, account, model).is_none()
                    && !is_operator_excluded(&state, provider, account, agent)
                    && status != AccountStatus::SignedOut
                    && !status.is_unusable()
                    && !signed_out_here(cfg, provider, account)
            })
            .cloned()
            .collect();
        if !fresh.is_empty() {
            pool = fresh;
        } else {
            let last_resort: Vec<String> = pool
                .iter()
                .filter(|account| !is_operator_excluded(&state, provider, account, agent))
                .cloned()
                .collect();
            // a refusal is only possibly stale when nothing says when it
            // ends. every member out until a reset still ahead is proven
            // exhausted, and a launch there only sits limit-wedged (a6764:
            // r49020 booted on codex accounts at 0% until a reset 3d20h out).
            let exhausted: Vec<&String> = last_resort
                .iter()
                .filter(|account| exhausted_until(&state, provider, account, model).is_some())
                .collect();
            let signed_out = |account: &String| {
                signed_out_here(cfg, provider, account)
                    || routing_status_for_snapshot(
                        &status_for(&state, provider, account),
                        reserve,
                        is_quota_refused(&state, provider, account, model),
                        allow_credits,
                    ) == AccountStatus::SignedOut
            };
            if policy.strategy.is_automatic()
                && !allow_paused
                && !exhausted.is_empty()
                && last_resort.iter().all(|account| {
                    exhausted_until(&state, provider, account, model).is_some()
                        || signed_out(account)
                })
            {
                let members = exhausted
                    .iter()
                    .map(|account| {
                        let until = exhausted_until(&state, provider, account, model).unwrap_or(0);
                        format!(
                            "{account} until {}",
                            crate::timeutil::format_timestamp_utc(until)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "every {} account in `{requested}` is out of quota until a known reset ({members}); choose another runner or group",
                    provider.as_str()
                );
            }
            if last_resort.iter().any(|account| !signed_out(account)) {
                pool = last_resort;
            } else if allow_paused && pool.iter().any(|account| !signed_out(account)) {
                // a person prefers a paused signed-in account to a signed-out one
                pool.retain(|account| !signed_out(account));
            } else if allow_paused && !last_resort.is_empty() {
                pool = last_resort;
            }
        }
    }
    if !pool.iter().any(|account| account == policy.account.trim())
        && let Some(first) = pool
            .iter()
            .find(|account| !is_operator_excluded(&state, provider, account, agent))
            .or_else(|| pool.first())
            .cloned()
    {
        policy.account = first;
    }
    // cursor rotation is a cross-process read/modify/write of state.json —
    // it must run under the state lock or concurrent launches lose rotation
    // updates and can overwrite a concurrent refresh's health data with a
    // stale snapshot. unreadable state must fail closed because it holds pauses.
    let usage = RoutingUsage {
        freshness_ms: cfg.usage_freshness_ms().unwrap_or(0),
        bias: cfg.usage_bias(),
        scores: Some(&decisions.scores).filter(|scores| !scores.is_empty()),
    };
    let choice = if commit_round_robin && policy.strategy == AccountRoutingStrategy::RoundRobin {
        AccountState::locked_update(|state| {
            choose_account(
                state,
                provider,
                requested,
                &policy,
                &pool,
                true,
                reserve,
                allow_credits,
                model,
                usage,
            )
        })?
    } else {
        let mut state = AccountState::load()?;
        choose_account(
            &mut state,
            provider,
            requested,
            &policy,
            &pool,
            false,
            reserve,
            allow_credits,
            model,
            usage,
        )
    };
    // automatic routing never hands back a signed-out or paused account.
    // agent launches (`tm run`, daemon, sidecar) fail closed, naming the pool
    // and every member's status, instead of booting a session that greets
    // with "not logged in". fixed/manual pins still return the operator's
    // choice, and the manual `tm account env` binding still emits a paused
    // choice so an owner at a terminal is never locked out of their own
    // account.
    if policy.strategy.is_automatic() && !allow_paused {
        let disabled_for_agent =
            account_disabled_for_agent(&state, provider, &choice.account, agent);
        if matches!(
            choice.status,
            AccountStatus::Paused | AccountStatus::SignedOut
        ) || disabled_for_agent
        {
            if disabled_for_agent && choice.status != AccountStatus::Paused {
                let agent_label = agent.unwrap_or("agent");
                let detail = pool_status_detail(provider, &pool, reserve, allow_credits, model);
                bail!(
                    "{} account `{}` is disabled for agent `{agent_label}` and no other eligible account can replace it ({} pool for `{requested}`: {detail})",
                    provider.as_str(),
                    choice.account,
                    policy.strategy.as_str(),
                );
            }
            bail!(
                "{}",
                automatic_routing_refusal(
                    provider,
                    requested,
                    &policy,
                    &choice,
                    &pool,
                    reserve,
                    allow_credits,
                    model,
                )
            );
        }
    }
    let env = if prepare_home {
        account_env(cfg, provider, &choice.account)?
    } else {
        account_env_base(cfg, provider, &choice.account)?
    };
    let home = env.get(&provider.home_env()).cloned();
    let service_tier = codex_service_tier_from_home(provider, home.as_deref());
    let project_id = cwd.map(|cwd| {
        crate::projects::ProjectRecord::derive(cwd, crate::machine::this_machine_id().as_deref())
            .project_id
    });
    let metadata = LaunchAccountMetadata {
        provider: provider.as_str().to_string(),
        requested: requested.to_string(),
        strategy: policy.strategy,
        pool: std::mem::take(&mut pool),
        name: Some(choice.account),
        home,
        service_tier,
        fallback_reason: choice.fallback_reason,
        status_at_start: choice.status,
        project_id,
    };
    Ok(ResolvedLaunchAccount { env, metadata })
}

/// Refusal text when automatic routing has no signed-in, unpaused account to
/// hand back. Names the pool and every member's routing status so the operator
/// sees why without re-running `tm account status`.
#[allow(clippy::too_many_arguments)]
fn automatic_routing_refusal(
    provider: &AccountProvider,
    requested: &str,
    policy: &AccountPolicy,
    choice: &AccountChoice,
    pool: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
) -> String {
    let detail = pool_status_detail(provider, pool, reserve, allow_credits, model);
    if choice.status == AccountStatus::Paused {
        return format!(
            "{} account `{}` is paused and no unpaused account can replace it ({} pool for `{}`: {}); unpause one with `tm account unpause {} <account>`",
            provider.as_str(),
            choice.account,
            policy.strategy.as_str(),
            requested,
            detail,
            provider.as_str()
        );
    }
    format!(
        "{} routing ({}) refused `{}`: no pool account is signed in (pool: {}); sign an account back in or pick another pool member",
        provider.as_str(),
        policy.strategy.as_str(),
        requested,
        detail
    )
}

/// Whether `message` is the refusal automatic routing returns when its own
/// pool cannot launch. Placement reads this off a catalog built with the
/// default account request, so an explicit selector can be told apart from
/// an executable or machine-policy block that uses different text.
pub(crate) fn is_automatic_routing_refusal(message: &str) -> bool {
    let line = message.lines().next().unwrap_or(message);
    line.contains("no unpaused account can replace it")
        || line.contains("no pool account is signed in")
        || line.contains("is out of quota until a known reset")
        || line.contains("has no active/default account")
        || line.contains("has no account or pool")
        || line.contains("has no resolvable account")
}

/// One `name(status)` cell per pool member, from the same routing statuses
/// selection used, so the refusal names exactly what was skipped.
fn pool_status_detail(
    provider: &AccountProvider,
    pool: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
) -> String {
    let state = AccountState::load().unwrap_or_default();
    pool.iter()
        .map(|account| {
            let status = routing_status_for_snapshot(
                &status_for(&state, provider, account),
                reserve,
                is_quota_refused(&state, provider, account, model),
                allow_credits,
            );
            format!("{account} ({})", status.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn normalized_pool(policy: &AccountPolicy) -> Vec<String> {
    let mut out = Vec::new();
    if !policy.account.trim().is_empty() {
        out.push(policy.account.trim().to_string());
    }
    for account in &policy.pool {
        let account = account.trim();
        if !account.is_empty() && !out.iter().any(|existing| existing == account) {
            out.push(account.to_string());
        }
    }
    out
}

struct AccountChoice {
    account: String,
    status: AccountStatus,
    fallback_reason: Option<String>,
}

#[derive(Clone, Copy)]
struct RoutingUsage<'a> {
    freshness_ms: u64,
    bias: Option<&'a AccountUsageBiasSettings>,
    scores: Option<&'a BTreeMap<String, f64>>,
}

#[allow(clippy::too_many_arguments)]
fn choose_account(
    state: &mut AccountState,
    provider: &AccountProvider,
    requested: &str,
    policy: &AccountPolicy,
    pool: &[String],
    commit_round_robin: bool,
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
    usage: RoutingUsage<'_>,
) -> AccountChoice {
    let selected = if policy.account.trim().is_empty() {
        pool.first().cloned().unwrap_or_default()
    } else {
        policy.account.trim().to_string()
    };
    match policy.strategy {
        AccountRoutingStrategy::Fixed | AccountRoutingStrategy::Manual => {
            let status = routing_status_for_snapshot(
                &status_for(state, provider, &selected),
                reserve,
                is_quota_refused(state, provider, &selected, model),
                allow_credits,
            );
            AccountChoice {
                account: selected,
                status,
                fallback_reason: None,
            }
        }
        AccountRoutingStrategy::PreferredThenFallback => {
            let selected_snapshot = status_for(state, provider, &selected);
            let selected_refused = is_quota_refused(state, provider, &selected, model);
            let selected_status = routing_status_for_snapshot(
                &selected_snapshot,
                reserve,
                selected_refused,
                allow_credits,
            );
            if selected_status.is_active()
                && account_has_routing_capacity(
                    &selected_snapshot,
                    reserve,
                    selected_refused,
                    allow_credits,
                )
            {
                return AccountChoice {
                    account: selected,
                    status: selected_status,
                    fallback_reason: None,
                };
            }
            let (account, status, fallback_reason) = if let Some((account, status)) =
                best_available(state, provider, pool, reserve, allow_credits, model)
            {
                let fallback_reason = (account != selected).then(|| {
                    account_unavailable_reason(
                        &selected,
                        &selected_snapshot,
                        reserve,
                        selected_refused,
                        allow_credits,
                    )
                });
                (account, status, fallback_reason)
            } else if let Some((account, status)) =
                least_exhausted(state, provider, pool, reserve, allow_credits, model)
            {
                (
                    account,
                    status,
                    Some(LEAST_EXHAUSTED_FALLBACK_REASON.to_string()),
                )
            } else {
                (selected, selected_status, None)
            };
            AccountChoice {
                account,
                status,
                fallback_reason,
            }
        }
        AccountRoutingStrategy::RoundRobin => {
            let key = route_key(provider, requested, pool);
            let start = *state.round_robin.get(&key).unwrap_or(&0);
            let turn = *state.round_robin_turns.get(&key).unwrap_or(&0);
            let ordered = rotate(pool, start);
            let (account, status, fallback_reason) = if let Some((account, status)) =
                usage_weighted_pick(
                    state,
                    provider,
                    pool,
                    reserve,
                    allow_credits,
                    model,
                    crate::events::now_ms(),
                    turn,
                    usage,
                )
                .or_else(|| {
                    best_available(state, provider, &ordered, reserve, allow_credits, model)
                }) {
                let fallback_reason = (account != selected).then(|| "round_robin".to_string());
                (account, status, fallback_reason)
            } else if let Some((account, status)) =
                least_exhausted(state, provider, &ordered, reserve, allow_credits, model)
            {
                (
                    account,
                    status,
                    Some(LEAST_EXHAUSTED_FALLBACK_REASON.to_string()),
                )
            } else {
                let selected_snapshot = status_for(state, provider, &selected);
                let status = routing_status_for_snapshot(
                    &selected_snapshot,
                    reserve,
                    is_quota_refused(state, provider, &selected, model),
                    allow_credits,
                );
                (selected, status, None)
            };
            if commit_round_robin
                && let Some(index) = pool.iter().position(|candidate| candidate == &account)
            {
                state.round_robin.insert(key.clone(), index + 1);
                state.round_robin_turns.insert(key, turn.wrapping_add(1));
            }
            AccountChoice {
                account,
                status,
                fallback_reason,
            }
        }
        AccountRoutingStrategy::LeastUsed => {
            let (account, status) =
                least_used(state, provider, pool, reserve, allow_credits, model, usage)
                    .unwrap_or_else(|| {
                        let selected_snapshot = status_for(state, provider, &selected);
                        let status = routing_status_for_snapshot(
                            &selected_snapshot,
                            reserve,
                            is_quota_refused(state, provider, &selected, model),
                            allow_credits,
                        );
                        (selected.clone(), status)
                    });
            AccountChoice {
                fallback_reason: (account != selected).then(|| "least_used".to_string()),
                account,
                status,
            }
        }
    }
}

fn rotate(pool: &[String], start: usize) -> Vec<String> {
    if pool.is_empty() {
        return Vec::new();
    }
    (0..pool.len())
        .map(|offset| pool[(start + offset) % pool.len()].clone())
        .collect()
}

fn best_available(
    state: &AccountState,
    provider: &AccountProvider,
    pool: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
) -> Option<(String, AccountStatus)> {
    pool.iter()
        .find_map(|account| {
            let snapshot = status_for(state, provider, account);
            let refused = is_quota_refused(state, provider, account, model);
            let status = routing_status_for_snapshot(&snapshot, reserve, refused, allow_credits);
            (status.is_active()
                && account_has_routing_capacity(&snapshot, reserve, refused, allow_credits))
            .then(|| (account.clone(), status))
        })
        .or_else(|| {
            pool.iter().find_map(|account| {
                let snapshot = status_for(state, provider, account);
                let refused = is_quota_refused(state, provider, account, model);
                let status =
                    routing_status_for_snapshot(&snapshot, reserve, refused, allow_credits);
                (status == AccountStatus::Unknown
                    && account_has_routing_capacity(&snapshot, reserve, refused, allow_credits))
                .then(|| (account.clone(), status))
            })
        })
}

const WEEK_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// One window's remaining percent, or None when it cannot steer routing: the
/// reading is stale, or the window reset after it was taken. A post-reset
/// reading says nothing about the new window, so it counts as unknown (neither
/// full nor empty) until a probe reads it again.
fn fresh_window(
    snapshot: &AccountStatusSnapshot,
    available: Option<f64>,
    reset_at_ms: Option<u64>,
    reading_window: &std::ops::RangeInclusive<u64>,
) -> Option<f64> {
    let measured = snapshot.last_success_ms?;
    if !reading_window.contains(&measured) {
        return None;
    }
    if reset_at_ms.is_some_and(|reset| reset <= *reading_window.end()) {
        return None;
    }
    available.filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
}

struct UsageCandidate {
    account: String,
    status: AccountStatus,
    weekly: Option<f64>,
    primary: Option<f64>,
}

/// Accounts with routing capacity and their fresh weekly (boosted as its reset
/// nears, since unspent quota is lost) and 5h remainders.
fn usage_candidates(
    state: &AccountState,
    provider: &AccountProvider,
    ordered: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
    reading_window: &std::ops::RangeInclusive<u64>,
) -> Vec<UsageCandidate> {
    ordered
        .iter()
        .filter_map(|account| {
            let snapshot = status_for(state, provider, account);
            let refused = is_quota_refused(state, provider, account, model);
            let status = routing_status_for_snapshot(&snapshot, reserve, refused, allow_credits);
            if !account_has_routing_capacity(&snapshot, reserve, refused, allow_credits) {
                return None;
            }
            let weekly = fresh_window(
                &snapshot,
                snapshot.available_secondary_percent,
                snapshot.secondary_reset_at_ms,
                reading_window,
            )
            .map(|remaining| match snapshot.secondary_reset_at_ms {
                Some(reset) => {
                    let left = ((reset - reading_window.end()) as f64 / WEEK_MS).clamp(0.0, 1.0);
                    remaining * (1.0 + 0.30 * (1.0 - left))
                }
                None => remaining,
            });
            let primary = fresh_window(
                &snapshot,
                snapshot.available_primary_percent,
                snapshot.primary_reset_at_ms,
                reading_window,
            );
            Some(UsageCandidate {
                account: account.clone(),
                status,
                weekly,
                primary,
            })
        })
        .collect()
}

/// How far a provider's pool is ahead of its own pace, for model selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PoolPace {
    /// no fresh weekly reading, no account, or credits are routed: the pool
    /// draws as fully available until a refusal says otherwise.
    Unmeasured,
    /// every account in the pool is paused or signed out.
    Paused,
    Measured {
        /// 1 when the pool will outlast its next return of capacity, falling
        /// toward 0 as it runs dry sooner.
        headroom: f64,
        /// F: when capacity returns, over when the pool runs dry at its burn.
        ratio: f64,
        /// H: milliseconds until capacity returns.
        horizon_ms: u64,
    },
}

impl PoolPace {
    pub(crate) fn headroom(self) -> f64 {
        match self {
            Self::Unmeasured => 1.0,
            Self::Paused => 0.0,
            Self::Measured { headroom, .. } => headroom,
        }
    }
}

/// `pool_headroom` against the stored account state at the current time.
pub(crate) fn pool_pace_now<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
) -> PoolPace {
    let state = AccountState::load().unwrap_or_default();
    pool_headroom(cfg, provider, &state, crate::events::now_ms())
}

/// The weekly pace of `provider`'s pool: the accounts this machine may route
/// to, read from `accounts/state.json` with no network call. Only fresh weekly
/// readings count: newer than 1/48 of the window and not past their own reset.
fn pool_headroom<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    state: &AccountState,
    now: u64,
) -> PoolPace {
    let pool = dedupe_pool_by_identity(cfg, provider, &configured_account_names(cfg, provider));
    let reserve = cfg.routing_reserve_percent();
    let allow_credits = cfg.usage_credits_enabled(provider);
    let mut unpaused = Vec::new();
    let mut any_serving = false;
    for account in &pool {
        let snapshot = status_for(state, provider, account);
        let refused = is_quota_refused(state, provider, account, None);
        let routing = routing_status_for_snapshot(&snapshot, reserve, refused, allow_credits);
        any_serving |= !routing.is_unusable();
        match routing {
            AccountStatus::Credits => return PoolPace::Unmeasured,
            AccountStatus::Paused | AccountStatus::SignedOut => {}
            _ => unpaused.push((account, snapshot)),
        }
    }
    if pool.is_empty() {
        return PoolPace::Unmeasured;
    }
    if unpaused.is_empty() {
        return PoolPace::Paused;
    }
    let mut burn = 0.0;
    let mut remaining = 0.0;
    let mut readings = 0;
    let mut earliest_reset: Option<u64> = None;
    let mut earliest_spent_reset: Option<u64> = None;
    for (account, snapshot) in &unpaused {
        let spent_until = exhausted_until(state, provider, account, None);
        earliest_spent_reset = earliest_spent_reset.into_iter().chain(spent_until).min();
        let (Some(window), Some(reset), Some(measured), Some(left)) = (
            snapshot.secondary_window_ms.filter(|window| *window > 0),
            snapshot.secondary_reset_at_ms,
            snapshot.last_success_ms,
            snapshot.available_secondary_percent,
        ) else {
            continue;
        };
        let fresh = measured <= now
            && now - measured <= window / 48
            && reset > now
            && (0.0..=100.0).contains(&left);
        if !fresh {
            continue;
        }
        let window = window as f64;
        let used = 1.0 - left / 100.0;
        let elapsed = (window - (reset - now) as f64).max(0.1 * window);
        burn += used / elapsed;
        remaining += 1.0 - used;
        readings += 1;
        earliest_reset = earliest_reset.into_iter().chain([reset]).min();
        if left <= 0.0 {
            earliest_spent_reset = earliest_spent_reset.into_iter().chain([reset]).min();
        }
    }
    let Some(horizon) = earliest_spent_reset
        .or(earliest_reset)
        .filter(|reset| *reset > now && readings > 0)
        .map(|reset| reset - now)
    else {
        // a pool whose every account is out of quota or rate limited, with no
        // weekly reading to say when it returns, has no headroom: counting it
        // as unmeasured sent launches to a spent provider.
        return if any_serving {
            PoolPace::Unmeasured
        } else {
            PoolPace::Paused
        };
    };
    if remaining <= 0.0 {
        return PoolPace::Measured {
            headroom: 0.0,
            ratio: f64::INFINITY,
            horizon_ms: horizon,
        };
    }
    let ratio = burn * horizon as f64 / remaining;
    PoolPace::Measured {
        headroom: (1.0 / ratio).min(1.0),
        ratio,
        horizon_ms: horizon,
    }
}

/// The one usage score both strategies share: the weekly remainder lightly
/// blended with the 5h remainder, scaled down once the 5h window is under the
/// short-window threshold. Returns (score, throttled) per candidate; unknown
/// readings take the pool mean so they stay neutral. None when no candidate
/// has a fresh weekly reading, leaving the strategy's plain order in charge.
fn usage_scores(
    candidates: &[UsageCandidate],
    reserve: f64,
    bias: &AccountUsageBiasSettings,
) -> Option<Vec<(f64, bool)>> {
    let mean = |values: Vec<f64>| {
        (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
    };
    let weekly_neutral = mean(candidates.iter().filter_map(|c| c.weekly).collect())?;
    let short_full = bias.short_full_percent;
    let primary_neutral =
        mean(candidates.iter().filter_map(|c| c.primary).collect()).unwrap_or(short_full);
    let reserve = reserve.clamp(0.0, short_full - 1.0);
    let weekly_weight = bias.weekly_weight_percent / 100.0;
    Some(
        candidates
            .iter()
            .map(|c| {
                let primary = c.primary.unwrap_or(primary_neutral);
                let health = ((primary - reserve) / (short_full - reserve)).clamp(0.0, 1.0);
                let weekly = c.weekly.unwrap_or(weekly_neutral);
                (
                    health * (weekly_weight * weekly + (1.0 - weekly_weight) * primary),
                    health < 1.0,
                )
            })
            .collect(),
    )
}

/// Round-robin with a modest catch-up for accounts with more weekly headroom.
/// Eligible accounts cycle in pool order (a stable order, so the turn counter
/// means the same account each call) but the lesser-used ones get up to
/// the configured maximum picks per cycle. An account under the short-window
/// threshold is never favored. Returns None when nothing skews, leaving plain
/// rotation in charge. Live sessions are untouched: this only chooses where a
/// new launch goes.
#[allow(clippy::too_many_arguments)]
fn usage_weighted_pick(
    state: &AccountState,
    provider: &AccountProvider,
    ordered: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
    now: u64,
    turn: u64,
    usage: RoutingUsage<'_>,
) -> Option<(String, AccountStatus)> {
    if usage.bias.is_none() && usage.scores.is_none() {
        return None;
    }
    let candidates: Vec<UsageCandidate> = usage_candidates(
        state,
        provider,
        ordered,
        reserve,
        allow_credits,
        model,
        &(now.saturating_sub(usage.freshness_ms)..=now),
    )
    .into_iter()
    .filter(|c| c.status.is_active())
    .collect();
    if candidates.len() < 2 {
        return None;
    }
    let max_weight = usage
        .bias
        .map_or(u8::MAX, |bias| bias.max_round_robin_weight.get());
    let weights: Vec<u8> = if let Some(scores) = usage.scores.map(|scores| {
        candidates
            .iter()
            .map(|candidate| scores.get(&candidate.account).copied())
            .collect::<Vec<_>>()
    }) && let highest =
        scores.iter().flatten().copied().fold(0.0, f64::max)
        && highest > 0.0
    {
        scores
            .into_iter()
            .map(|score| {
                score.map_or(1, |score| {
                    (score / highest * f64::from(max_weight)).round() as u8
                })
            })
            .collect()
    } else {
        let scores = usage_scores(&candidates, reserve, usage.bias?)?;
        let floor = scores
            .iter()
            .filter(|(score, throttled)| !throttled && *score > 0.0)
            .map(|(score, _)| *score)
            .fold(f64::INFINITY, f64::min);
        if !floor.is_finite() {
            return None;
        }
        scores
            .into_iter()
            .map(|(score, throttled)| {
                if throttled {
                    1
                } else {
                    ((score / floor).round() as u8).clamp(1, max_weight)
                }
            })
            .collect()
    };
    if weights.iter().all(|weight| *weight == 1) {
        return None;
    }
    // interleave so a heavier account's extra picks are spread across the cycle.
    let mut cycle = Vec::new();
    for round in 1..=max_weight {
        for (index, weight) in weights.iter().enumerate() {
            if *weight >= round {
                cycle.push(index);
            }
        }
    }
    let picked = &candidates[cycle[(turn % cycle.len() as u64) as usize]];
    Some((picked.account.clone(), picked.status))
}

fn least_exhausted(
    state: &AccountState,
    provider: &AccountProvider,
    pool: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
) -> Option<(String, AccountStatus)> {
    let mut best: Option<(String, AccountStatus, u8, f64, f64)> = None;
    for account in pool {
        let snapshot = status_for(state, provider, account);
        let status = routing_status_for_snapshot(
            &snapshot,
            reserve,
            is_quota_refused(state, provider, account, model),
            allow_credits,
        );
        if matches!(status, AccountStatus::Paused | AccountStatus::SignedOut) {
            continue;
        }
        // Rank measured health before raw percentages. This keeps a measured
        // usable account ahead of uncertainty, and uncertainty ahead of a
        // measured refusal.
        let preference = routing_preference(status);
        let secondary = snapshot.available_secondary_percent.unwrap_or(-1.0);
        let primary = snapshot.available_primary_percent.unwrap_or(-1.0);
        if best
            .as_ref()
            .is_none_or(|(_, _, best_preference, best_secondary, best_primary)| {
                preference
                    .cmp(best_preference)
                    .then_with(|| secondary.total_cmp(best_secondary))
                    .then_with(|| primary.total_cmp(best_primary))
                    .is_gt()
            })
        {
            best = Some((account.clone(), status, preference, secondary, primary));
        }
    }
    best.map(|(account, status, ..)| (account, status))
}

fn least_used(
    state: &AccountState,
    provider: &AccountProvider,
    pool: &[String],
    reserve: f64,
    allow_credits: bool,
    model: Option<&str>,
    usage: RoutingUsage<'_>,
) -> Option<(String, AccountStatus)> {
    let now = crate::events::now_ms();
    let candidates = usage_candidates(
        state,
        provider,
        pool,
        reserve,
        allow_credits,
        model,
        &(now.saturating_sub(usage.freshness_ms)..=now),
    );
    // without a fresh weekly reading anywhere, the 5h remainder alone decides.
    let scores = usage
        .bias
        .and_then(|bias| usage_scores(&candidates, reserve, bias));
    candidates
        .iter()
        .enumerate()
        .max_by(|(ai, a), (bi, b)| {
            let score = |i: usize| scores.as_ref().map_or(0.0, |scores| scores[i].0);
            let preference = |c: &UsageCandidate| {
                usage
                    .scores
                    .and_then(|scores| scores.get(&c.account))
                    .copied()
                    .unwrap_or_default()
            };
            routing_preference(a.status)
                .cmp(&routing_preference(b.status))
                .then_with(|| preference(a).total_cmp(&preference(b)))
                .then_with(|| score(*ai).total_cmp(&score(*bi)))
                .then_with(|| {
                    a.primary
                        .unwrap_or(-1.0)
                        .total_cmp(&b.primary.unwrap_or(-1.0))
                })
        })
        .map(|(_, c)| (c.account.clone(), c.status))
}

fn routing_preference(status: AccountStatus) -> u8 {
    match status {
        AccountStatus::Active | AccountStatus::Credits => 3,
        AccountStatus::Low => 2,
        AccountStatus::Unknown => 1,
        AccountStatus::RateLimited
        | AccountStatus::QuotaExceeded
        | AccountStatus::Paused
        | AccountStatus::SignedOut => 0,
    }
}

fn account_has_routing_capacity(
    snapshot: &AccountStatusSnapshot,
    reserve: f64,
    quota_refused: bool,
    allow_credits: bool,
) -> bool {
    let status = routing_status_for_snapshot(snapshot, reserve, quota_refused, allow_credits);
    !status.is_unusable() && status != AccountStatus::Low
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountStatusEvidence {
    /// An explicit operator choice. Routing may enforce it until unpaused.
    Manual,
    /// A provider probe returned a successful auth or quota reading.
    Measured,
    /// A provider probe ran but did not return a usable reading.
    ProbeFailure,
    /// A local credential check answered: the profile's own `auth.json` was
    /// read and its storage field is the fact. It can prove the profile holds
    /// no usable file credential (a keychain migration), but no provider was
    /// asked, so it may state sign-in while never expiring a quota refusal.
    LocalCredential,
    /// Text was recognized in a session PTY. It is diagnostic, not a probe.
    SessionOutput,
    /// An operator installed a long-lived credential at a time when no probe
    /// could read it, so the row is provenance without a measurement. Only
    /// stored rows from before the status line probe carry this; refresh
    /// overwrites them with a measurement on its next tick.
    InstalledCredential,
    /// Legacy or malformed state whose provenance cannot be established.
    Unknown,
}

/// Define the trust contract for every persisted source in one place.
///
/// `manual` is an explicit routing instruction. `claude_auth_status`,
/// `claude_statusline`, `codex_app_server`, and `muse_subscription` are
/// measured only when they carry `last_success_ms`; without it they are
/// failed probes. `claude_usage_ax` is the retired /usage screen scraper's
/// source, still honored so stored rows keep their measurement until the next
/// refresh overwrites them. `muse_profile` is a local credential check: a
/// successful read of the profile's own file, which can state that no usable
/// file credential exists but never speaks for the provider. `refresh` is the
/// outer probe failure path. `session_output` is scraped terminal text and can
/// never establish account health. `claude_oauth_token` is a legacy
/// unmeasured installed credential: routable on provenance, but never a
/// measurement. Missing or unrecognized sources are also untrusted.
fn status_evidence(snapshot: &AccountStatusSnapshot) -> AccountStatusEvidence {
    match snapshot.source.as_deref() {
        Some("manual") => AccountStatusEvidence::Manual,
        Some("agy_auth_file" | "agy_credential" | LOCAL_SIGN_IN_SOURCE)
            if snapshot.last_success_ms.is_some() =>
        {
            AccountStatusEvidence::LocalCredential
        }
        Some(
            "claude_auth_status" | "claude_statusline" | "claude_usage_ax" | "codex_app_server"
            | "codex_refresh" | "muse_subscription" | "agy_usage" | "grok_billing",
        ) if snapshot.last_success_ms.is_some() => AccountStatusEvidence::Measured,
        Some(
            "refresh" | "claude_auth_status" | "claude_statusline" | "claude_usage_ax"
            | "codex_app_server" | "codex_refresh" | "muse_subscription" | LOCAL_SIGN_IN_SOURCE
            | "agy_auth_file" | "agy_usage" | "grok_billing",
        ) => AccountStatusEvidence::ProbeFailure,
        Some("session_output") => AccountStatusEvidence::SessionOutput,
        Some("claude_oauth_token") => AccountStatusEvidence::InstalledCredential,
        _ => AccountStatusEvidence::Unknown,
    }
}

/// What the stored evidence says about sign-in specifically, for display.
/// `None` means nothing measured it, which is deliberately distinct from a
/// measured "no" — the difference is exactly what made a stale cached
/// `signed_out` read as a real logout while the account was in fact live.
pub(crate) fn snapshot_signed_in(snapshot: &AccountStatusSnapshot) -> Option<bool> {
    // a pause hides provider health in this view; it cannot establish sign-in.
    if snapshot.status == AccountStatus::Paused {
        return None;
    }
    match status_evidence(snapshot) {
        AccountStatusEvidence::Measured | AccountStatusEvidence::LocalCredential => {
            Some(snapshot.status != AccountStatus::SignedOut)
        }
        // an operator marking an account signed out says so; a pause or an
        // unpause says nothing about sign-in (compute-64 oss read LOGIN yes while
        // its config dir did not exist).
        AccountStatusEvidence::Manual if snapshot.status == AccountStatus::SignedOut => Some(false),
        _ => None,
    }
}

/// Whether something actually asked the provider about this account.
///
/// Deliberately narrower than [`status_is_authoritative`], which also trusts a
/// legacy installed credential's provenance. Nothing measured that token, and
/// two callers need that distinction: the sign-in display must not claim a
/// sign-in nobody verified, and a quota refusal a real session observed must
/// not be expired by a row that gets a fresh `last_success_ms` every tick
/// without the provider having been asked.
fn status_is_measured(snapshot: &AccountStatusSnapshot) -> bool {
    matches!(
        status_evidence(snapshot),
        AccountStatusEvidence::Manual | AccountStatusEvidence::Measured
    )
}

/// Whether this row's provenance may drive routing. A legacy installed
/// credential qualifies without ever having been measured: not probing it was
/// a choice we made, so demoting it would punish the account for our old
/// policy. A local credential check qualifies the same way: the profile's own
/// file is this machine's credential store, and its keychain mark proves the
/// profile holds no usable file credential. Demoting that to Unknown would
/// leave the row routable and print LOGIN `yes` for a profile that is not the
/// account it is named for.
fn status_is_authoritative(snapshot: &AccountStatusSnapshot) -> bool {
    matches!(
        status_evidence(snapshot),
        AccountStatusEvidence::Manual
            | AccountStatusEvidence::Measured
            | AccountStatusEvidence::InstalledCredential
            | AccountStatusEvidence::LocalCredential
    )
}

fn has_approved_usage_credits(snapshot: &AccountStatusSnapshot, enabled: bool) -> bool {
    enabled
        && status_evidence(snapshot) == AccountStatusEvidence::Measured
        && snapshot
            .credits_balance
            .is_some_and(|balance| balance.is_finite() && balance > 0.0)
        && [
            snapshot.available_primary_percent,
            snapshot.available_secondary_percent,
        ]
        .into_iter()
        .flatten()
        .any(|left| left == 0.0)
}

/// Whether this account's cached reading is too old to choose the
/// least-exhausted fallback from. A reading older than the health timer would
/// ever leave behind, or older than the reset it names, must be re-probed
/// first. Pauses, sign-outs, live session refusals, and exhaustion until a
/// reset still ahead are fresh evidence, not stale readings, so they never
/// trigger a probe.
fn pool_reading_is_stale(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    model: Option<&str>,
    freshness_ms: u64,
) -> bool {
    let snapshot = status_for(state, provider, account);
    if matches!(
        snapshot.status,
        AccountStatus::Paused | AccountStatus::SignedOut
    ) {
        return false;
    }
    if is_quota_refused(state, provider, account, model) {
        return false;
    }
    if exhausted_until(state, provider, account, model).is_some() {
        return false;
    }
    match snapshot.last_success_ms {
        None => true,
        Some(measured) => {
            let now = crate::events::now_ms();
            measured > now
                || now - measured > freshness_ms
                || reading_superseded_by_reset(&snapshot)
        }
    }
}

/// Whether the measurement predates the reset it names and that reset has
/// since passed: the reading describes a window that turned over, so a limit
/// it reports no longer proves the account is limited now.
fn reading_superseded_by_reset(snapshot: &AccountStatusSnapshot) -> bool {
    let now = crate::events::now_ms();
    match (snapshot.last_success_ms, snapshot.reset_at_ms) {
        (Some(measured), Some(reset)) => measured < reset && reset <= now,
        _ => false,
    }
}

fn routing_status_for_snapshot(
    snapshot: &AccountStatusSnapshot,
    reserve: f64,
    quota_refused: bool,
    allow_credits: bool,
) -> AccountStatus {
    if snapshot.status == AccountStatus::Paused {
        return AccountStatus::Paused;
    }
    // Any health claim is routable only when an operator set it, a successful
    // provider probe measured it, or a legacy installed credential row predates
    // the probe that measures it now. Scraped banners, probe errors, and
    // unknown provenance mean Unknown. Unknown remains an optimistic fallback
    // behind measured Active accounts, so inability to measure cannot
    // masquerade as inability to serve.
    if snapshot.status != AccountStatus::Unknown && !status_is_authoritative(snapshot) {
        // Unmeasured health demotes to Unknown — unless a session just saw
        // the provider refuse the account, which is positive evidence either
        // way.
        return if quota_refused {
            AccountStatus::QuotaExceeded
        } else {
            AccountStatus::Unknown
        };
    }
    // A limit reading older than the reset it names is void: the window it
    // measured turned over, so the exhaustion proves nothing now. A live
    // session refusal still wins — it is newer evidence than the reading.
    // Low is deliberately not voided: a stale low reading keeps the launch on
    // the refresh-before-fallback path, which re-probes instead of launching
    // optimistically into a possibly spent account.
    if matches!(
        snapshot.status,
        AccountStatus::QuotaExceeded | AccountStatus::RateLimited
    ) && reading_superseded_by_reset(snapshot)
    {
        return if quota_refused {
            AccountStatus::QuotaExceeded
        } else {
            AccountStatus::Unknown
        };
    }
    if snapshot.status.is_unusable() {
        return snapshot.status;
    }
    // A live session-observed refusal overrides any usable or unknown view
    // until its reset. It never overrides an operator pause, a measured auth
    // failure, or a measured limit (returned above), and it is a view only:
    // the stored status is untouched.
    if quota_refused {
        return AccountStatus::QuotaExceeded;
    }
    if has_approved_usage_credits(snapshot, allow_credits) {
        return AccountStatus::Credits;
    }
    // at or below our reserve on either usable window: deprioritized, not refused.
    if snapshot
        .available_secondary_percent
        .is_some_and(|available| available <= reserve)
        || snapshot
            .available_primary_percent
            .is_some_and(|available| available <= reserve)
    {
        return AccountStatus::Low;
    }
    if matches!(snapshot.status, AccountStatus::Low | AccountStatus::Credits) {
        // `Low` is derived here and nowhere else, so a stored `Low` only ever
        // means "the provider was serving this account when we probed it".
        // Above the reserve that is exactly Active — without this, a row
        // written under a higher reserve would pin the account as Low until
        // something happened to re-probe it.
        return AccountStatus::Active;
    }
    snapshot.status
}

fn account_unavailable_reason(
    account: &str,
    snapshot: &AccountStatusSnapshot,
    reserve: f64,
    quota_refused: bool,
    allow_credits: bool,
) -> String {
    let status = routing_status_for_snapshot(snapshot, reserve, quota_refused, allow_credits);
    // A pause is the one unusable status the operator can clear on the spot: it
    // is their own earlier choice, not a provider limit they have to wait out.
    // Saying only "was paused" sent them looking for the command, so name it.
    if status == AccountStatus::Paused {
        return format!(
            "{account} was paused — clear it with `tm account unpause {} {account}`, or `tm account unpause --all` for every paused account",
            snapshot.provider.as_str()
        );
    }
    if status.is_unusable() {
        return format!("{account} was {}", status.as_str());
    }
    if !status_is_authoritative(snapshot) {
        return format!("{account} health was unknown");
    }
    if let Some(available) = snapshot.available_primary_percent
        && available <= reserve
    {
        return format!("{account} had {available:.0}% primary window remaining");
    }
    if let Some(available) = snapshot.available_secondary_percent
        && available <= reserve
    {
        return format!("{account} had {available:.0}% secondary window remaining");
    }
    format!("{account} was unavailable")
}

fn status_for(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
) -> AccountStatusSnapshot {
    state
        .statuses
        .get(&status_key(provider, account))
        .cloned()
        .unwrap_or_else(|| AccountStatusSnapshot::unknown(provider, account))
}

pub(crate) fn cached_statuses_for_providers<C: AccountConfiguration + ?Sized>(
    cfg: &C,
) -> BTreeMap<String, Vec<AccountStatusSnapshot>> {
    let state = AccountState::load().unwrap_or_default();
    let mut out = BTreeMap::new();
    for provider_name in cfg.configured_provider_names() {
        let Ok(provider) = AccountProvider::parse(&provider_name) else {
            continue;
        };
        out.insert(
            provider_name,
            cached_provider_statuses(cfg, &provider, &state),
        );
    }
    out
}

pub(crate) fn cached_statuses_for_provider<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
) -> Vec<AccountStatusSnapshot> {
    cached_provider_statuses(cfg, provider, &AccountState::load().unwrap_or_default())
}

fn cached_provider_statuses<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    state: &AccountState,
) -> Vec<AccountStatusSnapshot> {
    let models = cfg.configured_models(provider);
    configured_account_names(cfg, provider)
        .into_iter()
        .map(|name| {
            account_refusal_view(
                status_for(state, provider, &name),
                state,
                provider,
                models.as_deref(),
            )
        })
        .collect()
}

fn route_key(provider: &AccountProvider, requested: &str, pool: &[String]) -> String {
    format!("{}:{requested}:{}", provider.as_str(), pool.join(","))
}

fn status_key(provider: &AccountProvider, account: &str) -> String {
    format!("{}:{account}", provider.as_str())
}

/// the model a refusal is scoped to. Only a provider whose limits are per model
/// keeps one; for every other provider the model is dropped, so its refusals
/// stay account-wide.
fn refusal_model<'a>(provider: &AccountProvider, model: Option<&'a str>) -> Option<&'a str> {
    model.filter(|_| provider.quota_is_per_model())
}

/// where a login's refusal is kept. A refusal scoped to a model lives apart
/// from the login's own, so one model's limit never refuses another model.
fn refusal_key(provider: &AccountProvider, account: &str, model: Option<&str>) -> String {
    match refusal_model(provider, model) {
        Some(model) => format!("{}:{model}", status_key(provider, account)),
        None => status_key(provider, account),
    }
}

/// the account's status row is keyed by the login, not the model. a named
/// model's quota reads only its own refusal, never the row's quota status; the
/// row still decides account-level state, such as an operator pause or a
/// sign-in.
fn status_row_covers(provider: &AccountProvider, model: Option<&str>) -> bool {
    refusal_model(provider, model).is_none()
}

/// ` for model `x`` when a refusal is scoped to one model, empty otherwise, so a
/// message names the model that was refused.
fn refusal_scope(provider: &AccountProvider, model: Option<&str>) -> String {
    refusal_model(provider, model)
        .map(|model| format!(" for model `{model}`"))
        .unwrap_or_default()
}

fn state_path() -> Result<std::path::PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("accounts")
        .join("state.json"))
}

impl AccountState {
    fn merge_account_quota_clears(&mut self, key: String, incoming: AccountQuotaClears) -> bool {
        let ours = self.account_quota_clears.entry(key.clone()).or_default();
        let before = ours.clone();
        ours.account = ours.account.max(incoming.account);
        ours.agy_gemini = ours.agy_gemini.max(incoming.agy_gemini);
        for (model, at) in incoming.models {
            let current = ours.models.entry(model).or_default();
            *current = (*current).max(at);
        }
        if *ours == before {
            return false;
        }
        if self
            .quota_refusals
            .get(&key)
            .is_some_and(|refusal| refusal.observed_at_ms <= ours.cleared_at(None))
        {
            self.quota_refusals.remove(&key);
        }
        let prefix = format!("{key}:");
        self.quota_refusals.retain(|refusal_key, refusal| {
            refusal.model.as_deref().is_none_or(|model| {
                refusal_key.strip_prefix(&prefix) != Some(model)
                    || refusal.observed_at_ms > ours.cleared_at(Some(model))
            })
        });
        true
    }

    fn load() -> Result<Self> {
        let path = state_path()?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let mut state: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", path.display()))?;
                // older pauses erased the measurement and stamped manual
                // freshness. retain the pause without treating it as a probe.
                for (key, snapshot) in &mut state.statuses {
                    if snapshot.status == AccountStatus::Paused
                        && snapshot.source.as_deref() == Some("manual")
                    {
                        state
                            .paused_accounts
                            .entry(key.clone())
                            .or_insert(AccountStatus::Unknown);
                        snapshot.last_success_ms = None;
                        if snapshot.last_error.is_none() {
                            snapshot.last_checked_ms = None;
                        }
                    }
                }
                // old codex probes classified subscription usage as a request
                // refusal. credits can still serve requests at 0%, so discard
                // that classification while retaining usage and actual refusals.
                for snapshot in state.statuses.values_mut() {
                    if snapshot.source.as_deref() == Some("codex_app_server")
                        && matches!(
                            snapshot.status,
                            AccountStatus::QuotaExceeded | AccountStatus::RateLimited
                        )
                    {
                        snapshot.status = AccountStatus::Active;
                    }
                }
                Ok(state)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
        }
    }

    /// Run `f` against the on-disk state under an exclusive cross-process
    /// lock, then persist atomically. Every WRITER goes through here —
    /// unlocked load/modify/save loses concurrent updates (a launch's
    /// rotation commit racing the daemon's health refresh clobbered
    /// whichever saved first) and torn writes leave unparseable JSON that
    /// `load().unwrap_or_default()` then misreads as "no accounts probed".
    /// Long-running probes must run OUTSIDE `f`; the lock is for the fast
    /// merge only.
    fn locked_update<T>(f: impl FnOnce(&mut AccountState) -> T) -> Result<T> {
        let path = state_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let lock_path = path.with_extension("lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("open {}", lock_path.display()))?;
        lock_exclusive(&lock)?;
        // preserve operator pauses by refusing unreadable state.
        let mut state = Self::load()?;
        let prior_limits = crate::hooks::dispatch_available().then(|| {
            state
                .statuses
                .iter()
                .filter_map(|(key, row)| {
                    matches!(
                        row.status,
                        AccountStatus::RateLimited | AccountStatus::QuotaExceeded
                    )
                    .then_some(key.clone())
                })
                .collect::<std::collections::HashSet<_>>()
        });
        let out = f(&mut state);
        state.save()?;
        if let Some(prior) = prior_limits {
            for (key, row) in &state.statuses {
                if !matches!(
                    row.status,
                    AccountStatus::RateLimited | AccountStatus::QuotaExceeded
                ) || prior.contains(key)
                {
                    continue;
                }
                crate::hooks::publish(crate::hooks::FleetEvent::Limit {
                    observed_at: row.last_checked_ms.unwrap_or_else(crate::events::now_ms),
                    limit: crate::hooks::events::AccountLimited {
                        provider: row.provider.clone(),
                        account: row.account.clone(),
                        status: row.status,
                        reset_at_ms: row.reset_at_ms,
                    },
                });
            }
        }
        Ok(out)
        // lock releases when `lock` drops.
    }

    /// Atomic replace: serialize to an attempt-unique temp file and rename
    /// into place, so readers never observe a torn state.json.
    fn save(&self) -> Result<()> {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = state_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let bytes = serde_json::to_vec_pretty(self).context("serialize account state")?;
        let temp = path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&temp, bytes).with_context(|| format!("write {}", temp.display()))?;
        std::fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))
    }
}

#[cfg(unix)]
pub(crate) fn lock_exclusive(file: &std::fs::File) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("flock state lock");
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn lock_exclusive(_file: &std::fs::File) -> Result<()> {
    Ok(())
}

/// Whether the account has no login on this machine right now. The stored
/// status only learns this on a refresh, which can be days old, so rotation
/// would otherwise land on a profile that never logged in here.
fn signed_out_here<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> bool {
    signed_out_snapshot_here(cfg, provider, account).is_some()
}

fn signed_out_snapshot_here<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Option<AccountStatusSnapshot> {
    let home = cfg.account_home(provider, account).ok()?;
    signed_out_snapshot(provider, account, Path::new(&home))
}

/// The account harness's local sign-in answer for `home`, as a status row:
/// it can state that no usable login exists here but never speaks for the provider.
fn signed_out_snapshot(
    provider: &AccountProvider,
    account: &str,
    home: &Path,
) -> Option<AccountStatusSnapshot> {
    let reason = harness_sign_in_refusal(provider.as_str(), Some(home))?;
    let now = crate::events::now_ms();
    Some(account_snapshot(
        provider,
        account,
        AccountStatus::SignedOut,
        AccountStatusDetails {
            last_checked_ms: Some(now),
            last_success_ms: Some(now),
            last_error: Some(reason),
            source: Some(LOCAL_SIGN_IN_SOURCE.to_string()),
            ..AccountStatusDetails::default()
        },
    ))
}

/// The child environment is the account the record names. A caller value for
/// the provider home must not leave the process in a different directory.
pub(crate) fn apply_account_identity_env(
    env: &mut BTreeMap<String, String>,
    account: &LaunchAccountMetadata,
) -> Result<()> {
    let provider = AccountProvider::parse(&account.provider)?;
    let Some(home) = account
        .home
        .as_deref()
        .map(str::trim)
        .filter(|home| !home.is_empty())
    else {
        return Ok(());
    };
    let home = provider.resolve_home(home)?;
    insert_home_env_base(&provider, &home, env);
    env.insert(provider.direct_path_env(), home);
    if let Some(name) = account.account_name() {
        env.insert(provider.account_env_key(), name.to_string());
        env.insert(provider.active_account_env_key(), name.to_string());
    } else {
        env.remove(&provider.account_env_key());
        env.remove(&provider.active_account_env_key());
    }
    Ok(())
}

pub(crate) fn account_env_base<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Result<BTreeMap<String, String>> {
    let account = account.trim();
    let home = cfg.account_home(provider, account)?;
    let mut env: BTreeMap<String, String> = [
        (provider.account_env_key(), account),
        (provider.direct_path_env(), home.as_str()),
        (provider.active_account_env_key(), account),
    ]
    .into_iter()
    .map(|(key, value)| (key, value.to_string()))
    .collect();
    insert_home_env_base(provider, &home, &mut env);
    Ok(env)
}

pub(crate) fn account_env<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Result<BTreeMap<String, String>> {
    let account = account.trim();
    let home = cfg.account_home(provider, account)?;
    Ok(account_env_for_home(provider, account, &home))
}

pub(crate) fn account_env_for_home(
    provider: &AccountProvider,
    account: &str,
    home: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    insert_home_env(provider, home, &mut env);
    env.insert(provider.account_env_key(), account.to_string());
    env.insert(provider.direct_path_env(), home.to_string());
    env.insert(provider.active_account_env_key(), account.to_string());
    env
}

pub(crate) fn expand_configured_account_home(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw == "~" || raw.starts_with("~/") || raw.contains("$HOME") {
        let login = crate::paths::login_home_dir()?;
        let rest = raw.strip_prefix('~').unwrap_or(raw);
        let home = login.to_string_lossy();
        return if rest == raw {
            Ok(raw.replace("$HOME", &home))
        } else {
            Ok(format!("{home}{rest}"))
        };
    }
    Ok(raw.to_string())
}

pub(crate) fn active_account_name<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
) -> Result<Option<String>> {
    cfg.active_account_name(provider)
}

/// Every provider the engine config gives accounts to, sorted.
pub(crate) fn configured_provider_names<C: AccountConfiguration + ?Sized>(cfg: &C) -> Vec<String> {
    let mut names = cfg.configured_provider_names();
    names.sort();
    names
}

/// The provider name as configuration spells it, or an error listing the ones
/// this machine has.
///
/// Provider names are data, so naming one is a question for the config rather
/// than a list compiled into the binary: a command that only knows how to work
/// with accounts cannot guess that `gemini` was meant to be `agy`.
pub(crate) fn configured_provider<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    raw: &str,
) -> Result<AccountProvider> {
    let provider = AccountProvider::parse(raw)?;
    let configured = configured_provider_names(cfg);
    if configured.iter().any(|name| name == provider.as_str()) {
        return Ok(provider);
    }
    if configured.is_empty() {
        bail!(
            "account provider `{}` is not configured; this machine configures no account providers",
            provider.as_str()
        );
    }
    bail!(
        "account provider `{}` is not configured; configured providers: {}",
        provider.as_str(),
        configured.join(", ")
    )
}

pub(crate) fn configured_account_names<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
) -> Vec<String> {
    let mut names = cfg.configured_account_names(provider);
    names.sort();
    names
}

/// The trimmed name of a configured account, or an error naming it.
///
/// "Is this account configured" is not the question "does its home exist here".
/// A config dir is machine-specific and can be absent while the account stays
/// configured (a login that was removed, an engine entry that only ever existed
/// on one box), and launching already treats that as "this account
/// cannot be selected" rather than a hard failure. Callers that only need the
/// name must not resolve the home: resolving it made a broken account
/// impossible to pause, which is exactly when an operator reaches for pause.
pub(crate) fn configured_account<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Result<String> {
    let account = account.trim();
    if account.is_empty() {
        bail!("account name must not be empty");
    }
    if !configured_account_names(cfg, provider)
        .iter()
        .any(|name| name == account)
    {
        bail!(
            "{} account `{account}` is not configured",
            provider.as_str()
        );
    }
    Ok(account.to_string())
}

/// whether `account` has measured subscription quota above `floor`, no older
/// than the probe cadence. unknown or stale quota, quota refusals, operator
/// pauses, sign-outs, or exhausted windows all count as no capacity.
#[allow(clippy::too_many_arguments)]
fn account_has_measured_capacity<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    model: Option<&str>,
    state: &AccountState,
    floor: f64,
    freshness_ms: u64,
    now_ms: u64,
) -> bool {
    // floor must be a valid, finite percentage within [0.0, 100.0]
    if !floor.is_finite() || !(0.0..=100.0).contains(&floor) {
        return false;
    }
    if cfg.account_home(provider, account).is_err() {
        return false;
    }
    if is_quota_refused(state, provider, account, model) {
        return false;
    }
    let snapshot = status_for(state, provider, account);
    if snapshot.status == AccountStatus::Unknown || snapshot.status.is_unusable() {
        return false;
    }
    // only successful provider measurements qualify; manual stamps,
    // installed credentials, probe failures, and session output are rejected
    if status_evidence(&snapshot) != AccountStatusEvidence::Measured {
        return false;
    }
    let Some(last_success_ms) = snapshot.last_success_ms else {
        return false;
    };
    // future timestamps are invalid evidence; stale timestamps exceed freshness.
    // a configured window below the probe cadence is raised to it: measured
    // quota is only ever as fresh as the last timed probe.
    let freshness_ms = freshness_ms.max(cfg.usage_freshness_ms().unwrap_or(0));
    if freshness_ms == 0 || last_success_ms > now_ms || now_ms - last_success_ms > freshness_ms {
        return false;
    }
    let on_credits = has_approved_usage_credits(&snapshot, cfg.usage_credits_enabled(provider));
    let Some(primary) = snapshot.available_primary_percent else {
        return false;
    };
    if !primary.is_finite()
        || !(0.0..=100.0).contains(&primary)
        || (!on_credits && primary <= floor)
    {
        return false;
    }
    // a measured secondary window must clear the floor. the codex app-server
    // reports a single window when the plan has one (primary-128's accounts carry
    // only a primary that resets in five days: the weekly budget), so an
    // active codex measurement passes without a secondary. a claude usage
    // panel always has a weekly row and muse always reports both, so a
    // missing secondary there is a partial read and refuses.
    match snapshot.available_secondary_percent {
        Some(secondary) => {
            if !secondary.is_finite()
                || !(0.0..=100.0).contains(&secondary)
                || (!on_credits && secondary <= floor)
            {
                return false;
            }
        }
        None => {
            if (!snapshot.status.is_active() && !on_credits)
                || snapshot.source.as_deref() != Some("codex_app_server")
            {
                return false;
            }
        }
    }
    // when an account has model-specific windows, an applicable budget for the
    // selected model is strictly required. if no model is selected (absent-selected)
    // or the selected model is not tracked in the account's measured windows
    // (unknown-model), the applicable budget is unknown.
    if !snapshot.available_model_week_percent.is_empty() {
        let Some(selected_model) = model else {
            return false;
        };
        let Some((_, remaining)) = snapshot
            .available_model_week_percent
            .iter()
            .find(|(label, _)| model_window_matches(label, selected_model))
        else {
            return false;
        };
        if !remaining.is_finite() || !(0.0..=100.0).contains(remaining) || *remaining <= floor {
            return false;
        }
    }
    true
}

/// whether any configured subscription pool has fresh measured routing capacity.
pub(crate) fn pools_have_routing_capacity<C: AccountConfiguration + ?Sized>(cfg: &C) -> bool {
    let Ok(state) = AccountState::load() else {
        return false;
    };
    let now_ms = crate::events::now_ms();
    configured_provider_names(cfg).iter().any(|name| {
        let Ok(provider) = AccountProvider::parse(name) else {
            return false;
        };
        configured_account_names(cfg, &provider)
            .iter()
            .any(|account| {
                let snapshot = status_for(&state, &provider, account);
                let models: Vec<_> = if snapshot.available_model_week_percent.is_empty() {
                    vec![None]
                } else {
                    snapshot
                        .available_model_week_percent
                        .keys()
                        .map(|m| Some(m.as_str()))
                        .collect()
                };
                models.into_iter().any(|model| {
                    account_has_measured_capacity(
                        cfg, &provider, account, model, &state, 0.0, 0, now_ms,
                    )
                })
            })
    })
}

pub(crate) fn account_identity<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Result<Option<AccountIdentity>> {
    let home = cfg.account_home(provider, account)?;
    Ok(account_identity_from_home(provider, &home))
}

pub(crate) fn launch_account_banner_label(metadata: &LaunchAccountMetadata) -> Option<String> {
    metadata
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn prewarm_harness_identities<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    accounts: &[String],
) {
    if !crate::scripts::has_account_harness(provider.as_str()) || accounts.len() <= 1 {
        return;
    }
    let homes: Vec<PathBuf> = accounts
        .iter()
        .filter_map(|account| cfg.account_home(provider, account).ok().map(PathBuf::from))
        .collect();
    let refs: Vec<&Path> = homes.iter().map(PathBuf::as_path).collect();
    let _ = crate::scripts::harness_signed_in_batch(provider.as_str(), &refs, None);
}

fn dedupe_pool_by_identity<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    pool: &[String],
) -> Vec<String> {
    prewarm_harness_identities(cfg, provider, pool);
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for account in pool {
        // Keep the first configured name for a real identity; duplicate rows may
        // have stale per-name health, but the underlying provider quota is shared.
        let key = account_identity(cfg, provider, account)
            .ok()
            .flatten()
            .and_then(|identity| identity.dedupe_key())
            .unwrap_or_else(|| format!("account:{account}"));
        if seen.insert(key) {
            out.push(account.clone());
        }
    }
    out
}

fn attach_snapshot_identity<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    mut snapshot: AccountStatusSnapshot,
) -> AccountStatusSnapshot {
    snapshot.identity = account_identity(cfg, provider, account).ok().flatten();
    snapshot
}

fn account_identity_from_home(provider: &AccountProvider, home: &str) -> Option<AccountIdentity> {
    if !crate::scripts::has_account_harness(provider.as_str()) {
        return None;
    }
    let status = crate::scripts::harness_signed_in(
        provider.as_str(),
        Some(Path::new(home)),
        None,
        false,
        None,
    )
    .ok()??;
    let identity = status.identity?;
    Some(AccountIdentity {
        email: identity.email,
        account_id: identity.account_id,
        subject: identity.subject,
    })
}

fn codex_service_tier_from_home(provider: &AccountProvider, home: Option<&str>) -> Option<String> {
    if provider.adapter() != AccountAdapter::Codex {
        return None;
    }
    let path = Path::new(home?).join("config.toml");
    // agent catalogs resolve every runner for every project, and a codex
    // config.toml carries a table per trusted project (32 KB on the hub), so
    // the parsed tier is kept per file version.
    type TierCache =
        std::sync::Mutex<std::collections::HashMap<PathBuf, ((u64, u128), Option<String>)>>;
    static CACHE: std::sync::OnceLock<TierCache> = std::sync::OnceLock::new();
    let fingerprint = crate::session::file_fingerprint(&path)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some((at, tier)) = cache.lock().ok()?.get(&path)
        && *at == fingerprint
    {
        return tier.clone();
    }
    let tier = fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
        .and_then(|value| {
            value
                .get("service_tier")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|tier| !tier.is_empty())
                .map(str::to_string)
        });
    cache.lock().ok()?.insert(path, (fingerprint, tier.clone()));
    tier
}

pub(crate) fn account_statuses<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: Option<&str>,
) -> Result<Vec<AccountStatusSnapshot>> {
    account_statuses_inner(cfg, provider, account, false)
}

pub(crate) fn continuation_account_status<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
) -> Result<AccountStatusSnapshot> {
    account_statuses_inner(cfg, provider, Some(account), true)?
        .into_iter()
        .next()
        .context("account status lookup returned no row")
}

fn account_statuses_inner<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: Option<&str>,
    continuation: bool,
) -> Result<Vec<AccountStatusSnapshot>> {
    let state = AccountState::load().unwrap_or_default();
    let names = match account {
        // reading a recorded status is not launching: a home that is missing
        // here must not hide the status the operator already set. see
        // `configured_account`.
        Some(account) => vec![configured_account(cfg, provider, account)?],
        None => configured_account_names(cfg, provider),
    };
    let reserve = cfg.routing_reserve_percent();
    let allow_credits = cfg.usage_credits_enabled(provider);
    let models = cfg.configured_models(provider);
    Ok(names
        .into_iter()
        .map(|name| {
            let live = (continuation || !provider.quota_is_per_model())
                && is_quota_refused(&state, provider, &name, None);
            // preserve operator pauses; cached usage cannot sign in a missing profile.
            let mut stored = status_for(&state, provider, &name);
            if continuation && stored.status == AccountStatus::Paused {
                stored.status = state
                    .paused_accounts
                    .get(&status_key(provider, &name))
                    .copied()
                    .unwrap_or(AccountStatus::Unknown);
            }
            let snapshot = if stored.status == AccountStatus::Paused {
                stored
            } else {
                signed_out_snapshot_here(cfg, provider, &name).unwrap_or(stored)
            };
            let mut snapshot = with_routing_status(snapshot, reserve, live, allow_credits);
            // A live refusal's reset is the capacity fact that matters: the
            // stored stamp is an older probe reading from before the provider
            // refused. An expired refusal contributes nothing.
            if live {
                let key = status_key(provider, &name);
                if let Some(reset_at_ms) =
                    state.quota_refusals.get(&key).and_then(|r| r.reset_at_ms)
                {
                    snapshot.reset_at_ms = Some(reset_at_ms);
                }
            }
            let snapshot = if continuation {
                snapshot
            } else {
                account_refusal_view(snapshot, &state, provider, models.as_deref())
            };
            attach_snapshot_identity(cfg, provider, &name, snapshot)
        })
        .collect())
}

fn account_refusal_view(
    mut snapshot: AccountStatusSnapshot,
    state: &AccountState,
    provider: &AccountProvider,
    models: Option<&[Option<String>]>,
) -> AccountStatusSnapshot {
    if snapshot.status == AccountStatus::Paused || snapshot.status == AccountStatus::SignedOut {
        return snapshot;
    }
    let now = crate::events::now_ms();
    let account = &snapshot.account;
    let refusals = if provider.quota_is_per_model() {
        let Some(models) = models.filter(|models| !models.is_empty()) else {
            return snapshot;
        };
        models
            .iter()
            .map(|model| model.as_deref())
            .collect::<Vec<_>>()
    } else {
        vec![None]
    };
    if refusals
        .iter()
        .all(|model| is_quota_refused_at(state, provider, account, *model, now))
    {
        snapshot.status = AccountStatus::QuotaExceeded;
        snapshot.reset_at_ms = refusals
            .iter()
            .filter_map(|model| {
                state
                    .quota_refusals
                    .get(&refusal_key(provider, account, *model))
                    .and_then(|refusal| refusal.reset_at_ms)
            })
            .min();
    }
    snapshot
}

pub(crate) fn launch_account_reset_at_ms(
    metadata: &LaunchAccountMetadata,
    model: Option<&str>,
) -> Option<u64> {
    let provider = AccountProvider::parse(&metadata.provider).ok()?;
    let account = metadata.name.as_deref()?;
    let state = AccountState::load().ok()?;
    if is_quota_refused(&state, &provider, account, model)
        && let Some(reset_at_ms) = state
            .quota_refusals
            .get(&refusal_key(&provider, account, model))
            .and_then(|refusal| refusal.reset_at_ms)
    {
        return Some(reset_at_ms);
    }
    status_row_covers(&provider, model)
        .then(|| status_for(&state, &provider, account).reset_at_ms)
        .flatten()
}

pub(crate) fn launch_account_provider_limit(
    metadata: &LaunchAccountMetadata,
    model: Option<&str>,
) -> Option<(String, Option<u64>, u64)> {
    let provider = AccountProvider::parse(&metadata.provider).ok()?;
    let account = metadata.name.as_deref()?;
    let state = AccountState::load().ok()?;
    if is_quota_refused(&state, &provider, account, model)
        && let Some(refusal) = state
            .quota_refusals
            .get(&refusal_key(&provider, account, model))
    {
        return Some((
            format!(
                "{} account `{account}`{} is {}",
                provider.as_str(),
                refusal_scope(&provider, model),
                AccountStatus::QuotaExceeded.describe()
            ),
            refusal.reset_at_ms,
            refusal.observed_at_ms,
        ));
    }
    if !status_row_covers(&provider, model) {
        return None;
    }
    let snapshot = status_for(&state, &provider, account);
    if !matches!(
        snapshot.status,
        AccountStatus::RateLimited | AccountStatus::QuotaExceeded
    ) || !status_is_authoritative(&snapshot)
        || snapshot
            .reset_at_ms
            .is_some_and(|reset| reset <= crate::events::now_ms())
    {
        return None;
    }
    Some((
        format!(
            "{} account `{account}` is {}",
            provider.as_str(),
            snapshot.status.describe()
        ),
        snapshot.reset_at_ms,
        snapshot.last_checked_ms.unwrap_or(0),
    ))
}

pub(crate) fn launch_account_status(metadata: &LaunchAccountMetadata) -> Option<AccountStatus> {
    let provider = AccountProvider::parse(&metadata.provider).ok()?;
    let account = metadata.name.as_deref()?;
    AccountState::load()
        .ok()
        .map(|state| status_for(&state, &provider, account).status)
}

/// early quota recovery needs a newer usable measurement, not just an absent
/// refusal. a refresh can clear that refusal while still measuring exhaustion,
/// and a routing pause hides that health underneath the paused row.
pub(crate) fn launch_account_quota_recovered(
    metadata: &LaunchAccountMetadata,
    model: Option<&str>,
    refused_at_ms: u64,
) -> bool {
    let Ok(provider) = AccountProvider::parse(&metadata.provider) else {
        return false;
    };
    let Some(account) = metadata.name.as_deref() else {
        return false;
    };
    let Ok(state) = AccountState::load() else {
        return false;
    };
    if !status_row_covers(&provider, model) || is_quota_refused(&state, &provider, account, model) {
        return false;
    }
    let mut snapshot = status_for(&state, &provider, account);
    if snapshot.status == AccountStatus::Paused {
        snapshot.status = state
            .paused_accounts
            .get(&status_key(&provider, account))
            .copied()
            .unwrap_or(AccountStatus::Unknown);
    }
    matches!(
        snapshot.status,
        AccountStatus::Active | AccountStatus::Low | AccountStatus::Credits
    ) && status_is_measured(&snapshot)
        && snapshot
            .last_success_ms
            .is_some_and(|at| at > refused_at_ms)
        && (snapshot.source.as_deref() != Some("codex_app_server")
            || snapshot.subscription_usage_allowed == Some(true))
}

/// Stamp the reserve-derived status onto a snapshot before anything outside
/// this module sees it, so `account status`, the GUI, and the launch warning
/// all report exactly what routing decided rather than the cached provider
/// fact. One derivation, one reserve, no way for the two to drift. A live
/// session-observed refusal reads as exhausted here; the stored measurement
/// underneath is untouched.
fn with_routing_status(
    mut snapshot: AccountStatusSnapshot,
    reserve: f64,
    quota_refused: bool,
    allow_credits: bool,
) -> AccountStatusSnapshot {
    snapshot.status = routing_status_for_snapshot(&snapshot, reserve, quota_refused, allow_credits);
    snapshot
}

pub(crate) fn set_account_status<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    status: AccountStatus,
    source: &str,
) -> Result<AccountStatusSnapshot> {
    // only the name is needed from the config; see `configured_account` for why
    // resolving the home here would make a broken account unpausable.
    if source == "manual" && matches!(status, AccountStatus::Paused | AccountStatus::Unknown) {
        return change_account_pause(
            cfg,
            provider,
            account,
            status == AccountStatus::Paused,
            None,
            true,
        )
        .map(|(_, snapshot)| snapshot);
    }
    let account = configured_account(cfg, provider, account)?;
    let now = crate::events::now_ms();
    let snapshot = account_snapshot(
        provider,
        &account,
        status,
        AccountStatusDetails {
            available_primary_percent: None,
            available_secondary_percent: None,
            available_model_week_percent: BTreeMap::new(),
            credits_balance: None,
            available_usage_resets: None,
            primary_reset_at_ms: None,
            secondary_reset_at_ms: None,
            secondary_window_ms: None,
            reset_at_ms: None,
            last_checked_ms: Some(now),
            last_success_ms: Some(now),
            last_error: None,
            source: Some(source.to_string()),
            subscription_usage_allowed: None,
        },
    );
    let stored = AccountState::locked_update(|state| {
        write_status_snapshot(state, provider, &account, snapshot.clone())
    })?;
    Ok(attach_snapshot_identity(cfg, provider, &account, stored))
}

/// Reset a stale sign-out row after `credentials restore` replaces the
/// account's files. The stored health describes the previous credential: a
/// stale `signed_out` would keep routing, published catalogs, and the
/// coordinator refusing launches until a manual refresh or the 30-minute
/// tick, which is what stranded a returning machine that had just restored
/// valid credentials. Reset to Unknown — routable-optimistic, the same state
/// an unpause lands in — so the restored login serves immediately; the next
/// probe measures true health. Only a probe-measured sign-out resets: an
/// operator pause or an operator's own signed-out mark is a routing
/// instruction, not stale health, and healthy, limited, and already-unknown
/// rows describe the same login the restore refreshed. Returns whether a row
/// was reset.
pub(crate) fn invalidate_restored_account_status(
    provider: &AccountProvider,
    account: &str,
) -> Result<bool> {
    let now = crate::events::now_ms();
    AccountState::locked_update(|state| {
        let key = status_key(provider, account);
        let Some(existing) = state.statuses.get(&key) else {
            return false;
        };
        if existing.status != AccountStatus::SignedOut
            || existing.source.as_deref() == Some("manual")
        {
            return false;
        }
        let mut reset = existing.clone();
        reset.status = AccountStatus::Unknown;
        reset.available_primary_percent = None;
        reset.available_secondary_percent = None;
        reset.available_model_week_percent = BTreeMap::new();
        reset.credits_balance = None;
        reset.available_usage_resets = None;
        reset.subscription_usage_allowed = None;
        reset.primary_reset_at_ms = None;
        reset.secondary_reset_at_ms = None;
        reset.reset_at_ms = None;
        reset.last_checked_ms = Some(now);
        reset.last_success_ms = Some(now);
        reset.last_error = None;
        reset.source = Some("manual".to_string());
        state.statuses.insert(key, reset);
        true
    })
}

#[cfg(test)]
pub(crate) fn record_test_account_status(
    provider: &AccountProvider,
    account: &str,
    status: AccountStatus,
    available_primary_percent: Option<f64>,
    available_secondary_percent: Option<f64>,
    last_success_ms: Option<u64>,
    source: &str,
) -> Result<()> {
    let now = crate::events::now_ms();
    let snapshot = account_snapshot(
        provider,
        account,
        status,
        AccountStatusDetails {
            available_primary_percent,
            available_secondary_percent,
            last_checked_ms: Some(now),
            last_success_ms,
            source: Some(source.to_string()),
            ..AccountStatusDetails::default()
        },
    );
    AccountState::locked_update(|state| write_status_snapshot(state, provider, account, snapshot))?;
    Ok(())
}

pub(crate) fn record_launch_account_status(
    metadata: &LaunchAccountMetadata,
    status: AccountStatus,
    source: &str,
    last_error: Option<String>,
) -> Result<Option<AccountStatusSnapshot>> {
    let Some(account) = metadata.account_name() else {
        return Ok(None);
    };
    let provider = AccountProvider::parse(&metadata.provider)?;
    let now = crate::events::now_ms();
    // session output records an observation without advancing the last successful measurement.
    let snapshot = account_snapshot(
        &provider,
        account,
        status,
        AccountStatusDetails {
            last_checked_ms: Some(now),
            last_error,
            source: Some(source.to_string()),
            ..AccountStatusDetails::default()
        },
    );
    let stored = AccountState::locked_update(|state| {
        write_status_snapshot(state, &provider, account, snapshot)
    })?;
    Ok(Some(stored))
}

/// Record what a launch's output said about its account. A sign-out is also
/// confirmed by a probe off-thread, so the launch that read it need not wait.
pub(crate) fn record_launch_output_health(
    metadata: &LaunchAccountMetadata,
    status: AccountStatus,
    reason: String,
) {
    if let Err(error) =
        record_launch_account_status(metadata, status, "session_output", Some(reason))
    {
        crate::vnote!(
            "{} failed to record launch account status for {}: {error:#}",
            crate::diag::MESSAGE_PREFIX,
            metadata.provider
        );
    }
    if status == AccountStatus::SignedOut {
        let metadata = metadata.clone();
        std::thread::spawn(move || {
            if let Err(error) = confirm_launch_sign_out(&metadata) {
                crate::vnote!(
                    "{} failed to confirm sign-out for {}: {error:#}",
                    crate::diag::MESSAGE_PREFIX,
                    metadata.provider
                );
            }
        });
    }
}

/// A session read an auth banner for its launch account. A scraped banner never
/// routes (prose can quote one), so the account is probed here at once: the
/// probe's answer is measured, and placement then stops sending this machine
/// launches for that runner. Providers without a timed probe keep the banner
/// as their only signal.
pub(crate) fn confirm_launch_sign_out(metadata: &LaunchAccountMetadata) -> Result<()> {
    let provider = AccountProvider::parse(&metadata.provider)?;
    let Some(account) = metadata.account_name() else {
        return Ok(());
    };
    if !provider.probe_on_timer() {
        return Ok(());
    }
    let cfg = crate::config_engine::runtime_global_snapshot()?;
    refresh_account_statuses(cfg.as_ref(), &provider, Some(account), false)?;
    Ok(())
}

/// `explicit` is true for an operator-run refresh (`tm account refresh`,
/// `tm account status --refresh`, the daemon's refresh endpoint) and false
/// for the timed health loop. Only an explicit refresh may spend a
/// subscription turn: agy's per-model quota revalidation runs a minimal
/// `agy --print` turn per unexpired model refusal, so the timer must never
/// trigger it.
pub(crate) fn refresh_account_statuses<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    account: Option<&str>,
    explicit: bool,
) -> Result<Vec<AccountStatusSnapshot>> {
    let names = match account {
        // a probe against a home that is missing is a per-account failure, like
        // any other probe failure, not a hard error that hides the account's
        // recorded status. see `configured_account`.
        Some(account) => vec![configured_account(cfg, provider, account)?],
        None => configured_account_names(cfg, provider),
    };
    refresh_account_list(cfg, provider, names, explicit)
}

/// `only_signed_out` limits the pass to rows this machine reads as signed out:
/// a machine that is not the probe owner still needs its own sign-in measured,
/// because sign-in is per machine and the owner's readings never say it.
pub(crate) fn refresh_due_accounts<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    only_signed_out: bool,
) -> Result<Vec<AccountStatusSnapshot>> {
    let Some(refresh_ms) = cfg.usage_refresh_ms() else {
        return Ok(Vec::new());
    };
    let state = AccountState::load()?;
    let now = crate::events::now_ms();
    let names: Vec<_> = configured_account_names(cfg, provider)
        .into_iter()
        .filter(|name| {
            let row = state.statuses.get(&status_key(provider, name));
            // a fleet chain signs in or out everywhere at once; the owner's
            // reading is this machine's too, so a peer probe only touches the account.
            (!only_signed_out
                || (row.is_some_and(|row| row.status == AccountStatus::SignedOut)
                    && !crate::codex_refresh::fleet_chain(provider, name)))
                && row
                    .and_then(|snapshot| snapshot.last_checked_ms)
                    .is_none_or(|checked| now.saturating_sub(checked) >= refresh_ms)
        })
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    refresh_account_list(cfg, provider, names, false)
}

/// Probe exactly `names` and merge the results. The launch-time pre-fallback
/// refresh names its pool so it never spends turns on accounts outside it.
fn refresh_account_list<C: AccountConfiguration + ?Sized + Sync>(
    cfg: &C,
    provider: &AccountProvider,
    names: Vec<String>,
    explicit: bool,
) -> Result<Vec<AccountStatusSnapshot>> {
    // probe every account FIRST (a claude status line probe takes ~15s and
    // budgets 90s), then merge the results under the state lock in one fast
    // pass — holding the lock across probes would block every concurrent
    // launch, and the old load-early/save-late window let the merge clobber
    // anything written (rotation commits, rate-limit flips) while the probes
    // ran.
    //
    // The probes are independent child processes against separate account
    // homes, so they run concurrently: sequentially, refreshing six accounts
    // cost the sum of six slow claude sessions and nobody waited for it.
    let probed: Vec<(String, Result<AccountStatusSnapshot>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .into_iter()
            .map(|name| {
                scope.spawn(move || {
                    let result = refresh_one_account(cfg, provider, &name, explicit);
                    (name, result)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| match handle.join() {
                Ok(probed) => probed,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    let (stored, account_clears) = AccountState::locked_update(|state| {
        let mut account_clears = BTreeMap::new();
        let stored: Vec<_> = probed
            .into_iter()
            .map(|(name, result)| {
                let snapshot = match result {
                    Ok(snapshot) => snapshot,
                    Err(error) => refresh_failure_snapshot(provider, &name, error),
                };
                let key = status_key(provider, &name);
                let before = state.account_quota_clears.get(&key).cloned();
                write_status_snapshot(state, provider, &name, snapshot);
                if let Some(clears) = state.account_quota_clears.get(&key)
                    && Some(clears) != before.as_ref()
                {
                    account_clears.insert(key, clears.clone());
                }
                let stored = status_for(state, provider, &name);
                (name, stored)
            })
            .collect();
        (stored, account_clears)
    })?;
    if !account_clears.is_empty() {
        crate::commands::account::share_quota_state(QuotaState {
            account_clears,
            ..QuotaState::default()
        });
    }
    let reserve = cfg.routing_reserve_percent();
    let allow_credits = cfg.usage_credits_enabled(provider);
    let view = AccountState::load().unwrap_or_default();
    Ok(stored
        .into_iter()
        .map(|(name, snapshot)| {
            let refused = is_quota_refused(&view, provider, &name, None);
            attach_snapshot_identity(
                cfg,
                provider,
                &name,
                with_routing_status(snapshot, reserve, refused, allow_credits),
            )
        })
        .collect())
}

#[derive(Default)]
struct AccountStatusDetails {
    available_primary_percent: Option<f64>,
    available_secondary_percent: Option<f64>,
    available_model_week_percent: BTreeMap<String, f64>,
    credits_balance: Option<f64>,
    available_usage_resets: Option<u64>,
    subscription_usage_allowed: Option<bool>,
    primary_reset_at_ms: Option<u64>,
    secondary_reset_at_ms: Option<u64>,
    secondary_window_ms: Option<u64>,
    reset_at_ms: Option<u64>,
    last_checked_ms: Option<u64>,
    last_success_ms: Option<u64>,
    last_error: Option<String>,
    source: Option<String>,
}

fn account_snapshot(
    provider: &AccountProvider,
    account: &str,
    status: AccountStatus,
    details: AccountStatusDetails,
) -> AccountStatusSnapshot {
    AccountStatusSnapshot {
        provider: provider.as_str().to_string(),
        account: account.to_string(),
        status,
        identity: None,
        available_primary_percent: details.available_primary_percent,
        available_secondary_percent: details.available_secondary_percent,
        available_model_week_percent: details.available_model_week_percent,
        credits_balance: details.credits_balance,
        available_usage_resets: details.available_usage_resets,
        subscription_usage_allowed: details.subscription_usage_allowed,
        primary_reset_at_ms: details.primary_reset_at_ms,
        secondary_reset_at_ms: details.secondary_reset_at_ms,
        secondary_window_ms: details.secondary_window_ms,
        reset_at_ms: details.reset_at_ms,
        last_checked_ms: details.last_checked_ms,
        last_success_ms: details.last_success_ms,
        last_error: sanitize_status_error(details.last_error),
        source: details.source,
    }
}

/// account errors surface provider and child-process text, which can carry
/// terminal escapes and control bytes; `tm account status` prints them raw,
/// so a dirty error writes garbage (or cursor motion) to the terminal. every
/// snapshot funnels through `account_snapshot`, so scrub once here and the
/// stored rows stay clean text. newlines survive: a multi-line probe error is
/// layout, not garbage.
fn sanitize_status_error(raw: Option<String>) -> Option<String> {
    raw.map(|raw| {
        let clean = crate::ansi::strip(&raw)
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
            .collect::<String>();
        screen_reason(clean.trim())
    })
    .filter(|clean| !clean.is_empty())
}

/// The longest reason a status row or refusal keeps.
const SCREEN_REASON_CHARS: usize = 400;

/// A reason scraped from a terminal can be a whole redrawn screen on one line:
/// box cells, spinner frames and other panes' text (an opencode screen once
/// carried another session's brief). Keep the cell that names the limit or
/// sign-in failure, bounded, so status shows the reason and nothing else.
fn screen_reason(text: &str) -> String {
    let names_reason = |cell: &str| {
        crate::harness_filter::is_usage_limit_banner(cell)
            || crate::harness_filter::is_hard_provider_limit(cell)
    };
    let cell = text
        .split(['┃', '│', '║'])
        .flat_map(|cell| cell.split("   "))
        .map(str::trim)
        .find(|cell| !cell.is_empty() && names_reason(cell))
        .unwrap_or(text);
    cell.chars().take(SCREEN_REASON_CHARS).collect()
}

fn write_status_snapshot(
    state: &mut AccountState,
    provider: &AccountProvider,
    account: &str,
    mut snapshot: AccountStatusSnapshot,
) -> AccountStatusSnapshot {
    let key = status_key(provider, account);
    // freshness guard: refresh probes run OUTSIDE the state lock, so their
    // snapshots can be stale by the time the merge acquires it — a session
    // flipping an account to rate_limited mid-refresh must not be clobbered
    // by the refresh's older "active" probe result. An existing row that was
    // checked more recently than the incoming snapshot wins outright.
    // (Writers that build their snapshot under the lock always carry the
    // newest timestamp, so this only bites genuinely stale merges.)
    if let Some(existing) = state.statuses.get(&key)
        && existing.last_checked_ms.unwrap_or(0) > snapshot.last_checked_ms.unwrap_or(0)
        && (status_is_authoritative(existing) || !status_is_authoritative(&snapshot))
    {
        return existing.clone();
    }
    // A scraped banner is never allowed to replace a measured provider fact.
    // The terminal already contains the diagnostic; persisting it is useful
    // only when no authoritative snapshot exists yet.
    if let Some(existing) = state.statuses.get(&key)
        && status_evidence(&snapshot) == AccountStatusEvidence::SessionOutput
        && status_is_authoritative(existing)
    {
        return existing.clone();
    }
    // on a probe failure, keep the last good reading so a timeout or a parse
    // miss cannot wipe measured percentages or resurrect an exhausted or
    // signed-out account as routable Unknown. the failure stamps its own check
    // time and error onto the kept row (the `!` in `tm account status`), never
    // its status. only a fresh auth result establishes sign-in, but a failed
    // probe is not one, so stale auth also stays until a probe measures it;
    // `credentials restore` resets that case explicitly. an existing Unknown
    // holds no reading worth keeping, so a new failure replaces it.
    if let Some(existing) = state.statuses.get_mut(&key)
        && snapshot.status == AccountStatus::Unknown
        && status_evidence(&snapshot) == AccountStatusEvidence::ProbeFailure
        && existing.status != AccountStatus::Unknown
        && status_is_authoritative(existing)
    {
        existing.last_checked_ms = snapshot.last_checked_ms;
        existing.last_error = snapshot.last_error;
        return existing.clone();
    }
    // codex percentages can describe credit usage. only explicit
    // included-usage permission answers a refusal.
    if status_evidence(&snapshot) == AccountStatusEvidence::Measured
        && matches!(
            snapshot.status,
            AccountStatus::Active | AccountStatus::Low | AccountStatus::Credits
        )
        && let Some(measured_at_ms) = snapshot.last_success_ms
        && (snapshot.source.as_deref() != Some("codex_app_server")
            || snapshot.subscription_usage_allowed == Some(true))
    {
        let clears = if snapshot.source.as_deref() == Some("agy_usage") {
            AccountQuotaClears {
                agy_gemini: measured_at_ms,
                ..AccountQuotaClears::default()
            }
        } else {
            AccountQuotaClears {
                account: measured_at_ms,
                ..AccountQuotaClears::default()
            }
        };
        state.merge_account_quota_clears(key.clone(), clears);
    } else if status_evidence(&snapshot) == AccountStatusEvidence::Manual
        && let Some(at) = snapshot.last_success_ms
        && state
            .quota_refusals
            .get(&key)
            .is_some_and(|refusal| refusal.observed_at_ms <= at)
    {
        state.quota_refusals.remove(&key);
    }
    // update the measurement under a pause without changing its routing
    // policy. failures returned above retain the previous health and reading.
    // the newest pause decision is the policy; a row paused before that
    // decision arrived (the account was not configured here yet) follows it.
    let paused = state.pause_decisions.get(&key).map_or_else(
        || {
            state
                .statuses
                .get(&key)
                .is_some_and(|existing| existing.status == AccountStatus::Paused)
        },
        |decision| decision.paused,
    );
    if paused {
        state.paused_accounts.insert(key.clone(), snapshot.status);
        snapshot.status = AccountStatus::Paused;
        if !status_is_authoritative(&snapshot) {
            snapshot.source = Some("manual".to_string());
        }
    } else {
        state.paused_accounts.remove(&key);
    }
    state.statuses.insert(key, snapshot.clone());
    snapshot
}

/// Record that this account's own session was refused for quota.
///
/// Deliberately not a status write. Routing reads a live refusal as exhausted
/// until its reset (or a successful probe, or a day without a reset), while
/// the stored measurement is untouched — which is what keeps a
/// session-observed refusal from becoming the durable exhausted status
/// 9672c83d4 forbids.
pub(crate) fn record_quota_refusal(
    metadata: &LaunchAccountMetadata,
    message: &str,
    provider_event: bool,
    model: Option<&str>,
) -> Result<()> {
    record_quota_refusal_with_reset(metadata, message, provider_event, model, None)
}

pub(crate) fn record_quota_refusal_with_reset(
    metadata: &LaunchAccountMetadata,
    message: &str,
    provider_event: bool,
    model: Option<&str>,
    fallback_reset_at_ms: Option<u64>,
) -> Result<()> {
    let Some(account) = metadata
        .name
        .as_deref()
        .map(str::trim)
        .filter(|account| !account.is_empty())
    else {
        return Ok(());
    };
    let provider = AccountProvider::parse(&metadata.provider)?;
    record_account_quota_refusal(
        &provider,
        account,
        message,
        provider_event,
        model,
        fallback_reset_at_ms,
    )
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn canonical_agent_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bare = trimmed.rsplit(':').next().unwrap_or(trimmed).trim();
    if bare.is_empty() {
        None
    } else {
        Some(bare.to_ascii_lowercase())
    }
}

pub(crate) fn normalize_disabled_agents<I, S>(agents: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut unique = std::collections::BTreeSet::new();
    for raw in agents {
        if let Some(id) = canonical_agent_id(raw.as_ref()) {
            unique.insert(id);
        }
    }
    unique.into_iter().collect()
}

fn account_disabled_for_agent(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    agent: Option<&str>,
) -> bool {
    let Some(agent_id) = agent.and_then(canonical_agent_id) else {
        return false;
    };
    let key = status_key(provider, account);
    state.pause_decisions.get(&key).is_some_and(|decision| {
        decision
            .disabled_agents
            .iter()
            .any(|disabled| disabled == &agent_id)
    })
}

fn is_operator_excluded(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    agent: Option<&str>,
) -> bool {
    status_for(state, provider, account).status == AccountStatus::Paused
        || account_disabled_for_agent(state, provider, account, agent)
}

/// One operator pause, unpause, or per-agent disable set as machines exchange
/// it. The newest pause decision and newest disabled-agents set win
/// independently per account, so a stale peer cannot re-pause after an unpause
/// and an older peer without `disabled_agents` cannot wipe agent disables.
/// `local` decisions (`--local`) bind this machine only: they win here against
/// older fleet decisions and are never handed to a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PauseDecision {
    pub(crate) provider: String,
    pub(crate) account: String,
    pub(crate) paused: bool,
    pub(crate) at_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) local: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) disabled_agents: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub(crate) disabled_agents_at_ms: u64,
}

pub(crate) fn change_account_pause<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    paused: bool,
    issued_at_ms: Option<u64>,
    local: bool,
) -> Result<(bool, AccountStatusSnapshot)> {
    let account = configured_account(cfg, provider, account)?;
    let (changed, snapshot) = AccountState::locked_update(|state| {
        let before = status_for(state, provider, &account).status == AccountStatus::Paused;
        let key = status_key(provider, &account);
        let latest = state.pause_decisions.get(&key);
        let at_ms = issued_at_ms.unwrap_or_else(|| {
            crate::events::now_ms()
                .max(latest.map_or(0, |decision| decision.at_ms.saturating_add(1)))
        });
        let (disabled_agents, disabled_agents_at_ms) = latest
            .map(|decision| {
                (
                    decision.disabled_agents.clone(),
                    decision.disabled_agents_at_ms,
                )
            })
            .unwrap_or_default();
        adopt_pause_decision(
            state,
            provider,
            PauseDecision {
                provider: provider.as_str().to_string(),
                account: account.clone(),
                paused,
                at_ms,
                local,
                disabled_agents,
                disabled_agents_at_ms,
            },
            true,
        );
        let snapshot = status_for(state, provider, &account);
        let changed = (snapshot.status == AccountStatus::Paused) != before;
        (
            changed,
            with_routing_status(
                snapshot,
                cfg.routing_reserve_percent(),
                is_quota_refused(state, provider, &account, None),
                cfg.usage_credits_enabled(provider),
            ),
        )
    })?;
    Ok((
        changed,
        attach_snapshot_identity(cfg, provider, &account, snapshot),
    ))
}

pub(crate) fn change_account_disabled_agents<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    disabled_agents: &[String],
    issued_at_ms: Option<u64>,
    local: bool,
) -> Result<(bool, AccountStatusSnapshot)> {
    let account = configured_account(cfg, provider, account)?;
    let normalized = normalize_disabled_agents(disabled_agents);
    let (changed, snapshot) = AccountState::locked_update(|state| {
        let key = status_key(provider, &account);
        let latest = state.pause_decisions.get(&key);
        let before = latest
            .map(|decision| decision.disabled_agents.clone())
            .unwrap_or_default();
        let (paused, at_ms) = latest
            .map(|decision| (decision.paused, decision.at_ms))
            .unwrap_or_else(|| {
                (
                    status_for(state, provider, &account).status == AccountStatus::Paused,
                    0,
                )
            });
        let disabled_agents_at_ms = issued_at_ms.unwrap_or_else(|| {
            crate::events::now_ms().max(latest.map_or(0, |decision| {
                decision.disabled_agents_at_ms.saturating_add(1)
            }))
        });
        adopt_pause_decision(
            state,
            provider,
            PauseDecision {
                provider: provider.as_str().to_string(),
                account: account.clone(),
                paused,
                at_ms,
                local,
                disabled_agents: normalized.clone(),
                disabled_agents_at_ms,
            },
            true,
        );
        let after = state
            .pause_decisions
            .get(&key)
            .map(|decision| decision.disabled_agents.as_slice())
            .unwrap_or(&[]);
        let changed = after != before.as_slice();
        let snapshot = status_for(state, provider, &account);
        (
            changed,
            with_routing_status(
                snapshot,
                cfg.routing_reserve_percent(),
                is_quota_refused(state, provider, &account, None),
                cfg.usage_credits_enabled(provider),
            ),
        )
    })?;
    Ok((
        changed,
        attach_snapshot_identity(cfg, provider, &account, snapshot),
    ))
}

fn adopt_pause_decision(
    state: &mut AccountState,
    provider: &AccountProvider,
    mut decision: PauseDecision,
    configured: bool,
) -> bool {
    decision.disabled_agents = normalize_disabled_agents(&decision.disabled_agents);
    let key = status_key(provider, &decision.account);
    let merged = match state.pause_decisions.get(&key) {
        Some(previous) => {
            let take_pause = (decision.at_ms, decision.paused, decision.local)
                >= (previous.at_ms, previous.paused, previous.local);
            let take_agents = decision.disabled_agents_at_ms > 0
                && (decision.disabled_agents_at_ms, &decision.disabled_agents)
                    >= (previous.disabled_agents_at_ms, &previous.disabled_agents);
            if !take_pause && !take_agents {
                return false;
            }
            PauseDecision {
                provider: decision.provider,
                account: decision.account,
                paused: if take_pause {
                    decision.paused
                } else {
                    previous.paused
                },
                at_ms: if take_pause {
                    decision.at_ms
                } else {
                    previous.at_ms
                },
                local: if take_pause {
                    decision.local
                } else {
                    previous.local
                },
                disabled_agents: if take_agents {
                    decision.disabled_agents
                } else {
                    previous.disabled_agents.clone()
                },
                disabled_agents_at_ms: if take_agents {
                    decision.disabled_agents_at_ms
                } else {
                    previous.disabled_agents_at_ms
                },
            }
        }
        None => decision,
    };
    let mut changed = state.pause_decisions.get(&key) != Some(&merged);
    // a row can exist for an account configured here later or earlier than
    // the decision; only a configured account gets a new row.
    if (configured || state.statuses.contains_key(&key)) && merged.at_ms > 0 {
        let snapshot = state
            .statuses
            .entry(key.clone())
            .or_insert_with(|| AccountStatusSnapshot::unknown(provider, &merged.account));
        if merged.paused && snapshot.status != AccountStatus::Paused {
            changed = true;
            state.paused_accounts.insert(key.clone(), snapshot.status);
            snapshot.status = AccountStatus::Paused;
            if !status_is_authoritative(snapshot) {
                snapshot.source = Some("manual".to_string());
            }
        } else if !merged.paused && snapshot.status == AccountStatus::Paused {
            changed = true;
            snapshot.status = state
                .paused_accounts
                .remove(&key)
                .unwrap_or(AccountStatus::Unknown);
        }
    }
    state.pause_decisions.insert(key, merged);
    changed
}

/// This machine's fleet pause decisions, for a peer to merge.
pub(crate) fn pause_decision_table() -> Result<Vec<PauseDecision>> {
    Ok(AccountState::load()?
        .pause_decisions
        .into_values()
        .filter(|decision| !decision.local)
        .collect())
}

/// Adopt every newer fleet decision and apply it to the accounts this machine
/// configures. Returns whether anything changed here.
pub(crate) fn merge_pause_decisions<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    incoming: Vec<PauseDecision>,
) -> Result<bool> {
    AccountState::locked_update(|state| {
        let mut changed = false;
        for theirs in incoming {
            if theirs.local {
                continue;
            }
            let Ok(provider) = AccountProvider::parse(&theirs.provider) else {
                continue;
            };
            // keep decisions for unconfigured accounts so they still reach peers.
            let configured = configured_account(cfg, &provider, &theirs.account).is_ok();
            changed |= adopt_pause_decision(state, &provider, theirs, configured);
        }
        changed
    })
}

/// A paid API runner has no account pool, so its refusals key on the runner
/// under this provider name. An empty balance holds the runner out of groups
/// until a call on it succeeds or the unknown-reset hold lapses.
const RUNNER_REFUSAL_PROVIDER: &str = "runner";

/// One runner's balance hold as machines exchange it: the newest refusal and
/// the newest success that lifted a hold. The refusal stands only when it was
/// observed after the clear, so merging in any order, any number of times,
/// converges on the same answer on every machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunnerBalance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<QuotaRefusal>,
    #[serde(default)]
    pub(crate) cleared_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct QuotaState {
    pub(crate) runners: BTreeMap<String, RunnerBalance>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    account_clears: BTreeMap<String, AccountQuotaClears>,
}

pub(crate) fn record_runner_quota_refusal(runner_id: &str, message: &str) -> Result<()> {
    let provider = AccountProvider::named(RUNNER_REFUSAL_PROVIDER);
    let now = crate::events::now_ms();
    let message = screen_reason(message.trim()).chars().take(200).collect();
    AccountState::locked_update(|state| {
        let observed_at_ms = now.max(
            state
                .runner_cleared_at_ms
                .get(runner_id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1),
        );
        state.quota_refusals.insert(
            refusal_key(&provider, runner_id, None),
            QuotaRefusal {
                provider_event: true,
                observed_at_ms,
                message,
                reset_at_ms: None,
                model: None,
            },
        );
    })?;
    // every refusal shares, not only the first: a peer that missed one
    // is told again by the next session that dies on the same empty balance.
    crate::commands::account::share_quota_state(quota_state_table()?);
    Ok(())
}

pub(crate) fn clear_runner_quota_refusal(runner_id: &str) -> Result<()> {
    let provider = AccountProvider::named(RUNNER_REFUSAL_PROVIDER);
    let now = crate::events::now_ms();
    AccountState::locked_update(|state| {
        let removed_at_ms = state
            .quota_refusals
            .remove(&refusal_key(&provider, runner_id, None))
            .map_or(0, |refusal| refusal.observed_at_ms);
        let prev_cleared_at_ms = state
            .runner_cleared_at_ms
            .get(runner_id)
            .copied()
            .unwrap_or(0);
        state.runner_cleared_at_ms.insert(
            runner_id.to_string(),
            now.max(removed_at_ms).max(prev_cleared_at_ms),
        );
    })?;
    crate::commands::account::share_quota_state(quota_state_table()?);
    Ok(())
}

pub(crate) fn quota_state_table() -> Result<QuotaState> {
    let state = AccountState::load()?;
    let prefix = format!("{RUNNER_REFUSAL_PROVIDER}:");
    let mut table: BTreeMap<String, RunnerBalance> = BTreeMap::new();
    for (key, refusal) in &state.quota_refusals {
        if let Some(runner) = key.strip_prefix(&prefix) {
            table.entry(runner.to_string()).or_default().refusal = Some(refusal.clone());
        }
    }
    for (runner, cleared_at_ms) in &state.runner_cleared_at_ms {
        table.entry(runner.clone()).or_default().cleared_at_ms = *cleared_at_ms;
    }
    Ok(QuotaState {
        runners: table,
        account_clears: state.account_quota_clears,
    })
}

/// Merge balance holds another machine holds. Returns whether this machine's
/// view changed, which tells the caller its own peers may not have it yet.
pub(crate) fn merge_quota_state(incoming: QuotaState) -> Result<bool> {
    let provider = AccountProvider::named(RUNNER_REFUSAL_PROVIDER);
    AccountState::locked_update(|state| {
        let mut changed = false;
        for (key, clears) in incoming.account_clears {
            changed |= state.merge_account_quota_clears(key, clears);
        }
        for (runner, theirs) in incoming.runners {
            let key = refusal_key(&provider, &runner, None);
            let cleared = state
                .runner_cleared_at_ms
                .get(&runner)
                .copied()
                .unwrap_or(0)
                .max(theirs.cleared_at_ms);
            if cleared
                > state
                    .runner_cleared_at_ms
                    .get(&runner)
                    .copied()
                    .unwrap_or(0)
            {
                state.runner_cleared_at_ms.insert(runner.clone(), cleared);
                changed = true;
            }
            if let Some(refusal) = theirs.refusal
                && refusal.observed_at_ms > cleared
                && quota_refusal_has_evidence(&provider, &refusal)
                && state
                    .quota_refusals
                    .get(&key)
                    .is_none_or(|ours| ours.observed_at_ms < refusal.observed_at_ms)
            {
                state.quota_refusals.insert(key.clone(), refusal);
                changed = true;
            }
            if state
                .quota_refusals
                .get(&key)
                .is_some_and(|ours| ours.observed_at_ms <= cleared)
            {
                state.quota_refusals.remove(&key);
                changed = true;
            }
        }
        changed
    })
}

/// The refusal message while a runner's balance hold is in force.
pub(crate) fn runner_quota_refusal(runner_id: &str) -> Option<String> {
    let provider = AccountProvider::named(RUNNER_REFUSAL_PROVIDER);
    let state = AccountState::load().ok()?;
    is_quota_refused(&state, &provider, runner_id, None).then(|| {
        state
            .quota_refusals
            .get(&refusal_key(&provider, runner_id, None))
            .map(|refusal| refusal.message.clone())
            .unwrap_or_default()
    })
}

/// [`record_quota_refusal`] for a caller that names the account directly.
fn record_account_quota_refusal(
    provider: &AccountProvider,
    account: &str,
    message: &str,
    provider_event: bool,
    model: Option<&str>,
    fallback_reset_at_ms: Option<u64>,
) -> Result<()> {
    // codex and claude emit coded provider refusals. scraped assistant prose or
    // terminal echoes that merely mention a limit cannot establish quota.
    if matches!(provider.as_str(), "codex" | "claude") && !provider_event {
        return Ok(());
    }
    let observed_at_ms = crate::events::now_ms();
    let message = message.trim();
    // claude's banner says "resets 3pm" in its own shapes; muse says "resets
    // at 2026-09-21T00:00:00Z". an unknown reset has a bounded hold; legacy
    // unmeasured installed-credential rows keep a short retry window because
    // no probe has measured them yet.
    let reset_at_ms = parse_claude_reset_line(message, observed_at_ms)
        .or_else(|| parse_quota_reset_at(message, observed_at_ms))
        .or(fallback_reset_at_ms);
    let refusal = QuotaRefusal {
        provider_event,
        observed_at_ms,
        message: screen_reason(message).chars().take(200).collect(),
        reset_at_ms,
        model: refusal_model(provider, model).map(str::to_string),
    };
    if let Some(fresh) = store_quota_refusal(provider, account, refusal.clone())? {
        if fresh {
            crate::hooks::publish(crate::hooks::FleetEvent::Limit {
                observed_at: observed_at_ms,
                limit: crate::hooks::events::AccountLimited {
                    provider: provider.as_str().to_owned(),
                    account: account.to_owned(),
                    status: AccountStatus::QuotaExceeded,
                    reset_at_ms,
                },
            });
        }
        crate::commands::account::share_quota_refusal(provider.as_str(), account, refusal);
    }
    Ok(())
}

/// Store a newer refusal, returning whether it started a hold.
pub(crate) fn store_quota_refusal(
    provider: &AccountProvider,
    account: &str,
    refusal: QuotaRefusal,
) -> Result<Option<bool>> {
    if !quota_refusal_has_evidence(provider, &refusal) {
        return Ok(None);
    }
    AccountState::locked_update(|state| {
        let model = refusal_model(provider, refusal.model.as_deref());
        let key = refusal_key(provider, account, model);
        let cleared_at = state
            .account_quota_clears
            .get(&status_key(provider, account))
            .map_or(0, |clears| clears.cleared_at(model));
        if refusal.observed_at_ms <= cleared_at
            || state
                .quota_refusals
                .get(&key)
                .is_some_and(|ours| ours.observed_at_ms >= refusal.observed_at_ms)
        {
            return None;
        }
        let fresh = !is_quota_refused(state, provider, account, refusal.model.as_deref());
        state.quota_refusals.insert(key, refusal);
        Some(fresh)
    })
}

/// This machine's provider measurement for one account when its last check
/// succeeded, to hand to peers after a refresh. Quota belongs to the provider
/// account, not the machine, so the reading holds everywhere; a pause is this
/// machine's routing policy, so the shared row carries the health under it.
pub(crate) fn shareable_measurement(
    provider: &AccountProvider,
    account: &str,
) -> Option<AccountStatusSnapshot> {
    let state = AccountState::load().ok()?;
    let key = status_key(provider, account);
    let mut snapshot = state.statuses.get(&key)?.clone();
    if snapshot.status == AccountStatus::Paused {
        snapshot.status = *state.paused_accounts.get(&key)?;
    }
    (status_evidence(&snapshot) == AccountStatusEvidence::Measured
        && snapshot.last_success_ms.is_some()
        && snapshot.last_success_ms == snapshot.last_checked_ms)
        .then_some(snapshot)
}

/// Store a measurement another machine's refresh took, as if this machine had
/// probed: a newer local row wins, a pause stays, and a measured reading drops
/// the stale quota refusal it answers. Sign-in is per machine, so a row that
/// says this machine's profile is signed out is left for a local probe.
/// Returns whether the measurement was stored.
pub(crate) fn adopt_shared_measurement(
    provider: &AccountProvider,
    account: &str,
    mut snapshot: AccountStatusSnapshot,
) -> Result<bool> {
    if snapshot.provider != provider.as_str() || snapshot.account != account {
        bail!(
            "measurement for {} {} was sent as {} {account}",
            snapshot.provider,
            snapshot.account,
            provider.as_str()
        );
    }
    // a vault-synced codex login is one credential on every machine, so its
    // sign-in is fleet state rather than per machine.
    let shared_login = crate::codex_refresh::fleet_chain(provider, account);
    if status_evidence(&snapshot) != AccountStatusEvidence::Measured
        || (snapshot.status == AccountStatus::SignedOut && !shared_login)
    {
        return Ok(false);
    }
    // identity is attached for display on read; the stored row never keeps it.
    snapshot.identity = None;
    let checked = snapshot.last_checked_ms;
    AccountState::locked_update(|state| {
        if !shared_login
            && state
                .statuses
                .get(&status_key(provider, account))
                .is_some_and(|existing| existing.status == AccountStatus::SignedOut)
        {
            return false;
        }
        write_status_snapshot(state, provider, account, snapshot).last_checked_ms == checked
    })
}

/// The `resets at <stamp>` the Meta API puts in a subscription quota banner,
/// e.g. `... Your usage window resets at 2026-09-21T00:00:00Z.` A bare date
/// means midnight UTC, matching the full stamps it sends otherwise.
/// The reset a quota banner names: an absolute stamp (`resets at
/// 2026-09-21T00:00:00Z`, or a bare date) or, as agy prints it, a countdown
/// from when the banner was seen (`Resets in 36m53s`).
pub(crate) fn parse_quota_reset_at(message: &str, observed_at_ms: u64) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    if let Some(start) = lower.find("resets in ") {
        let token = lower[start + "resets in ".len()..]
            .split_whitespace()
            .next()?
            .trim_end_matches(['.', ',', ';', ')']);
        return countdown_ms(token).map(|ms| observed_at_ms + ms);
    }
    let start = lower.find("resets at ")? + "resets at ".len();
    let token = message
        .get(start..)?
        .split_whitespace()
        .next()?
        .trim_end_matches(['.', ',', ';', ')']);
    if let Ok(reset) = chrono::DateTime::parse_from_rfc3339(token) {
        return u64::try_from(reset.timestamp_millis()).ok();
    }
    let date = chrono::NaiveDate::parse_from_str(token, "%Y-%m-%d").ok()?;
    let reset = date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
    u64::try_from(reset).ok()
}

/// `1h58m25s`, `36m53s`, `45s`: every part a number and a unit, in order.
fn countdown_ms(token: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut digits = String::new();
    let mut parts = 0;
    for ch in token.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        let unit = match ch {
            'd' => 86_400_000,
            'h' => 3_600_000,
            'm' => 60_000,
            's' => 1_000,
            _ => return None,
        };
        total += digits.parse::<u64>().ok()? * unit;
        digits.clear();
        parts += 1;
    }
    (digits.is_empty() && parts > 0).then_some(total)
}

/// A request refusal or an authoritative provider limit with a future reset.
/// Codex usage probes do not establish limits. Without a reset time the
/// refusal may be stale, so it answers `None`.
fn exhausted_until(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    model: Option<&str>,
) -> Option<u64> {
    let now_ms = crate::events::now_ms();
    let refused = state
        .quota_refusals
        .get(&refusal_key(provider, account, model))
        .filter(|refusal| quota_refusal_has_evidence(provider, refusal))
        .and_then(|refusal| refusal.reset_at_ms);
    let probed = {
        let snapshot = status_for(state, provider, account);
        (status_row_covers(provider, model)
            && status_is_authoritative(&snapshot)
            && matches!(
                snapshot.status,
                AccountStatus::QuotaExceeded | AccountStatus::RateLimited
            ))
        .then_some(snapshot.reset_at_ms)
        .flatten()
    };
    refused
        .into_iter()
        .chain(probed)
        .filter(|reset_at_ms| *reset_at_ms > now_ms)
        .max()
}

/// The configured active login, when the launch has no explicit account route.
pub(crate) fn unrouted_login<C: AccountConfiguration + ?Sized>(
    cfg: Option<&C>,
    adapter: &str,
) -> Option<(AccountProvider, String)> {
    let provider = AccountProvider::parse(adapter).ok()?;
    let name = active_account_name(cfg?, &provider).ok().flatten()?;
    Some((provider, name))
}

/// Why a launch on an unrouted login would be refused now: the login is out
/// of quota until a known reset. Without a reset the refusal may be stale, so
/// it does not block, the same rule automatic pool routing applies.
pub(crate) fn unrouted_login_refusal<C: AccountConfiguration + ?Sized>(
    cfg: Option<&C>,
    adapter: &str,
    model: Option<&str>,
) -> Option<String> {
    let (provider, name) = unrouted_login(cfg, adapter)?;
    let state = AccountState::load().ok()?;
    let until = exhausted_until(&state, &provider, &name, model)?;
    Some(format!(
        "{} login `{name}`{} is out of quota until {}; choose another runner or group",
        provider.as_str(),
        refusal_scope(&provider, model),
        crate::timeutil::format_timestamp_utc(until)
    ))
}

fn quota_refusal_has_evidence(provider: &AccountProvider, refusal: &QuotaRefusal) -> bool {
    // retain legacy codex refusals with a provider banner, while keeping
    // untyped terminal noise out of routing. claude refusals need a provider
    // event: a stored scrape of agent prose ("quota exceeded") was holding a
    // healthy account. other harnesses keep their limits.
    match provider.as_str() {
        "codex" => {
            refusal.provider_event
                || crate::harness_filter::is_hard_provider_limit(&refusal.message)
        }
        "claude" => refusal.provider_event,
        _ => true,
    }
}

fn is_quota_refused(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    model: Option<&str>,
) -> bool {
    is_quota_refused_at(state, provider, account, model, crate::events::now_ms())
}

fn is_quota_refused_at(
    state: &AccountState,
    provider: &AccountProvider,
    account: &str,
    model: Option<&str>,
    now_ms: u64,
) -> bool {
    let Some(refusal) = state
        .quota_refusals
        .get(&refusal_key(provider, account, model))
        .filter(|refusal| quota_refusal_has_evidence(provider, refusal))
    else {
        return false;
    };
    if let Some(reset_at_ms) = refusal.reset_at_ms {
        return reset_at_ms > now_ms;
    }
    let &(quota, installed) = state.refusal_ttls.get_or_init(|| {
        crate::config_engine::runtime_global_snapshot()
            .ok()
            .and_then(|snapshot| {
                let settings = &snapshot.engine.as_ref()?.value.accounts;
                Some((
                    settings.quota_refusal_ttl_ms.unwrap_or(0),
                    settings.installed_credential_refusal_ttl_ms.unwrap_or(0),
                ))
            })
            .unwrap_or_default()
    });
    let installed_credential = state
        .statuses
        .get(&status_key(provider, account))
        .is_some_and(|snapshot| {
            status_evidence(snapshot) == AccountStatusEvidence::InstalledCredential
        });
    now_ms.saturating_sub(refusal.observed_at_ms)
        < if installed_credential {
            installed
        } else {
            quota
        }
}

/// A profile whose credential a keychain migration took over is reported
/// without probing: it would answer as whatever account the shared keychain
/// item holds, not as the account it is named for. The probe itself spends
/// one minimal turn in harness/muse.ts.
fn refresh_muse_account(
    account: &str,
    env: BTreeMap<String, String>,
    explicit: bool,
) -> Result<AccountStatusSnapshot> {
    let provider = AccountProvider::named("muse");
    let home = env
        .get(&provider.home_env())
        .context("muse account probe has no profile home")?;
    if let Some(snapshot) = signed_out_snapshot(&provider, account, Path::new(home)) {
        return Ok(snapshot);
    }
    refresh_by_harness(
        &AccountProvider::named("muse"),
        "muse",
        account,
        env,
        explicit,
    )
}

fn refresh_one_account<C: AccountConfiguration + ?Sized>(
    cfg: &C,
    provider: &AccountProvider,
    account: &str,
    explicit: bool,
) -> Result<AccountStatusSnapshot> {
    let env = account_env(cfg, provider, account)?;
    match provider.adapter() {
        AccountAdapter::Agy => refresh_agy_account(account, env, explicit),
        AccountAdapter::Claude => refresh_claude_account(account, env),
        AccountAdapter::Codex => refresh_codex_account(account, env),
        AccountAdapter::Grok => refresh_by_harness(provider, "grok", account, env, explicit),
        AccountAdapter::Muse => refresh_muse_account(account, env, explicit),
        AccountAdapter::Opencode | AccountAdapter::Unsupported => bail!(
            "account provider `{}` has no usage probe; its status stays whatever a launch reported",
            provider.as_str()
        ),
    }
}

/// The timed refresh checks local sign-in and reads the CLI's `/usage`
/// without spending a turn. An explicit refresh also revalidates each live
/// model refusal with one bounded turn on that model.
fn refresh_agy_account(
    account: &str,
    mut env: BTreeMap<String, String>,
    explicit: bool,
) -> Result<AccountStatusSnapshot> {
    let home = env
        .get("AGY_HOME")
        .context("Agy account probe has no AGY_HOME")?
        .clone();
    let now = crate::events::now_ms();
    if let Some(prepared) = crate::scripts::harness_prepare_home(
        "agy",
        Some(Path::new(&home)),
        None,
        crate::scripts::HarnessPreparePurpose::Refresh,
        false,
    )? {
        for key in &prepared.env_remove {
            env.remove(key);
        }
        env.extend(prepared.env);
        if let Some(reason) = prepared.blocker {
            return Ok(account_snapshot(
                &AccountProvider::named("agy"),
                account,
                AccountStatus::SignedOut,
                AccountStatusDetails {
                    last_checked_ms: Some(now),
                    last_success_ms: Some(now),
                    last_error: Some(reason),
                    source: Some("agy_credential".to_string()),
                    ..AccountStatusDetails::default()
                },
            ));
        }
    }
    if explicit {
        revalidate_agy_model_quotas(account, &env)?;
    }
    refresh_by_harness(
        &AccountProvider::named("agy"),
        "agy",
        account,
        env,
        explicit,
    )
}

/// Revalidate every unexpired refusal on this login with one bounded
/// minimal turn on its own model, the default model included. A turn the
/// provider serves clears that model's refusal; a provider refusal
/// re-records it with the reset the provider names now. Anything else is a
/// probe failure: the old refusal stands and the refresh reports the error
/// the way a failed muse probe does.
fn revalidate_agy_model_quotas(account: &str, env: &BTreeMap<String, String>) -> Result<()> {
    let provider = AccountProvider::named("agy");
    let now = crate::events::now_ms();
    let state = AccountState::load().unwrap_or_default();
    let base = status_key(&provider, account);
    let prefix = format!("{base}:");
    let mut models: Vec<Option<String>> = state
        .quota_refusals
        .iter()
        .filter(|(key, _)| *key == &base || key.starts_with(&prefix))
        .filter(|(_, refusal)| {
            is_quota_refused_at(&state, &provider, account, refusal.model.as_deref(), now)
        })
        .map(|(_, refusal)| refusal.model.clone())
        .collect();
    models.sort();
    models.dedup();
    for model in models {
        let started_at = crate::events::now_ms();
        match agy_probe::probe_model_turn(env, model.as_deref(), Duration::from_secs(180))? {
            agy_probe::AgyProbeOutcome::Available => {
                // a session refused mid-probe is newer evidence than this
                // turn, so clear only through the refusal the probe answered.
                let key = status_key(&provider, account);
                let mut clears = AccountQuotaClears::default();
                match model {
                    Some(model) => {
                        clears.models.insert(model, started_at);
                    }
                    None => clears.account = started_at,
                }
                if AccountState::locked_update(|state| {
                    state.merge_account_quota_clears(key.clone(), clears.clone())
                })? {
                    crate::commands::account::share_quota_state(QuotaState {
                        account_clears: BTreeMap::from([(key, clears)]),
                        ..QuotaState::default()
                    });
                }
            }
            agy_probe::AgyProbeOutcome::Refused { message } => {
                record_account_quota_refusal(
                    &provider,
                    account,
                    &message,
                    true,
                    model.as_deref(),
                    None,
                )?;
            }
        }
    }
    Ok(())
}

/// Why the account harness says `home` cannot launch, or `None` when it is
/// signed in or cannot tell.
pub(crate) fn harness_sign_in_refusal(harness: &str, home: Option<&Path>) -> Option<String> {
    match crate::scripts::harness_signed_in(harness, home, None, false, None) {
        Ok(Some(status)) if status.signed_in == Some(false) => {
            Some(status.reason.unwrap_or_else(|| match home {
                Some(home) => format!("{harness} is not signed in at {}", home.display()),
                None => format!("{harness} is not signed in"),
            }))
        }
        Ok(_) => None,
        Err(error) => Some(format!("{harness} sign-in check failed: {error:#}")),
    }
}

/// One usage probe through the provider's harness script.
fn refresh_by_harness(
    provider: &AccountProvider,
    harness: &str,
    account: &str,
    env: BTreeMap<String, String>,
    explicit: bool,
) -> Result<AccountStatusSnapshot> {
    // a request refused while this read is in flight is newer evidence.
    let now = crate::events::now_ms();
    let usage = crate::scripts::harness_usage(harness, account, &env, explicit)?
        .with_context(|| format!("{harness} has no account harness"))?;
    // an unknown status is a probe that got no answer, not a measurement.
    let answered = (usage.status != AccountStatus::Unknown).then_some(now);
    Ok(account_snapshot(
        provider,
        account,
        usage.status,
        AccountStatusDetails {
            available_primary_percent: usage.available_primary_percent,
            available_secondary_percent: usage.available_secondary_percent,
            available_model_week_percent: usage.available_model_week_percent,
            credits_balance: usage.credits_balance,
            available_usage_resets: usage.available_usage_resets,
            subscription_usage_allowed: usage.subscription_usage_allowed,
            primary_reset_at_ms: usage.primary_reset_at_ms,
            secondary_reset_at_ms: usage.secondary_reset_at_ms,
            secondary_window_ms: usage.secondary_window_ms,
            reset_at_ms: usage.reset_at_ms,
            last_checked_ms: Some(now),
            last_success_ms: answered,
            last_error: usage.last_error.as_deref().map(condense_probe_error),
            source: Some(usage.source),
        },
    ))
}

fn refresh_failure_snapshot(
    provider: &AccountProvider,
    account: &str,
    error: anyhow::Error,
) -> AccountStatusSnapshot {
    let now = crate::events::now_ms();
    account_snapshot(
        provider,
        account,
        AccountStatus::Unknown,
        AccountStatusDetails {
            last_checked_ms: Some(now),
            last_error: Some(format!("{error:#}")),
            source: Some("refresh".to_string()),
            ..AccountStatusDetails::default()
        },
    )
}

fn refresh_claude_account(
    account: &str,
    env: BTreeMap<String, String>,
) -> Result<AccountStatusSnapshot> {
    refresh_by_harness(
        &AccountProvider::named("claude"),
        "claude",
        account,
        env,
        false,
    )
}

pub(crate) fn refresh_codex_account(
    account: &str,
    env: BTreeMap<String, String>,
) -> Result<AccountStatusSnapshot> {
    let provider = AccountProvider::named("codex");
    let snapshot = refresh_by_harness(&provider, "codex", account, env.clone(), false)?;
    // a revoked token restores the account's vaulted credential once, then rereads.
    if snapshot
        .last_error
        .as_deref()
        .is_some_and(|error| error.contains("token_revoked"))
        && let Some(home) = env.get("CODEX_HOME")
        && crate::account_credentials::restore_revoked_codex_account(account, Path::new(home))?
    {
        return refresh_by_harness(&provider, "codex", account, env, false);
    }
    Ok(snapshot)
}

/// The refresh broker's provider refused the fleet chain: every machine holding
/// it is signed out, so record and share that at once instead of leaving the
/// cached `active` routing launches until each machine's next probe.
pub(crate) fn record_codex_chain_revoked(account: &str, provider_reply: &str) {
    let provider = AccountProvider::named("codex");
    let now = crate::events::now_ms();
    let snapshot = account_snapshot(
        &provider,
        account,
        AccountStatus::SignedOut,
        AccountStatusDetails {
            last_checked_ms: Some(now),
            last_success_ms: Some(now),
            last_error: Some(format!(
                "refresh token refused: {}",
                condense_probe_error(provider_reply)
            )),
            source: Some("codex_refresh".to_string()),
            ..AccountStatusDetails::default()
        },
    );
    let stored = AccountState::locked_update(|state| {
        write_status_snapshot(state, &provider, account, snapshot)
    });
    match stored {
        Ok(stored) => crate::commands::account::share_measurements_background(vec![stored]),
        Err(error) => tracing::warn!("record revoked codex chain {account}: {error:#}"),
    }
}

pub(crate) fn parse_claude_reset_line(line: &str, now_ms: u64) -> Option<u64> {
    use chrono::{Datelike, Duration, Local, TimeZone};

    let lower_line = line.to_ascii_lowercase();
    let reset_start = lower_line
        .find("resets ")
        .map(|idx| idx + "resets ".len())
        .or_else(|| {
            lower_line
                .find("automatically at ")
                .map(|idx| idx + "automatically at ".len())
        })?;
    let reset = line.get(reset_start..)?;

    let (date_time, zone) = if let Some((dt, rest)) = reset.split_once(" (") {
        let (z, _) = rest.split_once(')').unwrap_or((rest, ""));
        (dt.trim(), Some(z.trim()))
    } else {
        let dt = reset.split_once(" · ").map(|(d, _)| d).unwrap_or(reset);
        (dt.trim(), None)
    };

    if let Some(zone) = zone
        && let Ok(local_tz) = iana_time_zone::get_timezone()
        && zone != local_tz
    {
        return None;
    }

    if let Some((date, clock)) = date_time.split_once(" at ") {
        let mut date_parts = date.split_whitespace();
        let month = match date_parts.next()? {
            "Jan" => 1,
            "Feb" => 2,
            "Mar" => 3,
            "Apr" => 4,
            "May" => 5,
            "Jun" => 6,
            "Jul" => 7,
            "Aug" => 8,
            "Sep" => 9,
            "Oct" => 10,
            "Nov" => 11,
            "Dec" => 12,
            _ => return None,
        };
        let day: u32 = date_parts.next()?.parse().ok()?;
        let (hour, minute) = parse_clock_time(clock)?;
        let current_year = Local.timestamp_millis_opt(now_ms as i64).single()?.year();
        for year in [current_year, current_year + 1] {
            let candidate = Local
                .with_ymd_and_hms(year, month, day, hour, minute, 0)
                .earliest()?
                .timestamp_millis() as u64;
            if candidate >= now_ms.saturating_sub(60_000) {
                return Some(candidate);
            }
        }
    } else {
        let (hour, minute) = parse_clock_time(date_time)?;
        let now_local = Local.timestamp_millis_opt(now_ms as i64).single()?;
        let today = now_local.date_naive();
        if let Some(candidate) = Local
            .with_ymd_and_hms(today.year(), today.month(), today.day(), hour, minute, 0)
            .earliest()
            .map(|dt| dt.timestamp_millis() as u64)
            && candidate >= now_ms.saturating_sub(60_000)
        {
            return Some(candidate);
        }
        let tomorrow = today + Duration::days(1);
        if let Some(candidate) = Local
            .with_ymd_and_hms(
                tomorrow.year(),
                tomorrow.month(),
                tomorrow.day(),
                hour,
                minute,
                0,
            )
            .earliest()
            .map(|dt| dt.timestamp_millis() as u64)
            && candidate >= now_ms.saturating_sub(60_000)
        {
            return Some(candidate);
        }
    }
    None
}

fn parse_clock_time(clock: &str) -> Option<(u32, u32)> {
    let lower_clock = clock.trim().to_ascii_lowercase();
    let (hour_minute, pm) = if let Some(value) = lower_clock.strip_suffix("am") {
        (value, Some(false))
    } else if let Some(value) = lower_clock.strip_suffix("pm") {
        (value, Some(true))
    } else {
        (lower_clock.as_str(), None)
    };
    let (hour, minute) = hour_minute
        .split_once(':')
        .map(|(h, m)| (h.parse::<u32>().ok(), m.parse::<u32>().ok()))
        .unwrap_or_else(|| (hour_minute.parse::<u32>().ok(), Some(0)));
    let mut hour = hour?;
    let minute = minute?;
    if let Some(pm) = pm {
        if !(1..=12).contains(&hour) || minute > 59 {
            return None;
        }
        hour %= 12;
        if pm {
            hour += 12;
        }
    } else if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

/// Whether a provider's per-model window label (`Fable`) covers `model`. A
/// launch names the exact catalog id (`claude-fable-5-1`) or a bare alias
/// (`fable`): the label matches when the model's word segments are the label,
/// optionally after the provider's own name. Version digits are ignored, and
/// another word (`fable-next`) is another model.
fn model_window_matches(label: &str, model: &str) -> bool {
    // a window label names the model's family word: `Fable` is the last word
    // of `claude-fable-5-1`, never of `fable-next`.
    label.eq_ignore_ascii_case(model)
        || model
            .split(['-', '.', '/', '_'])
            .rfind(|segment| segment.chars().any(|c| c.is_ascii_alphabetic()))
            .is_some_and(|word| word.eq_ignore_ascii_case(label))
}

/// Remaining percent of the account's weekly window for one model, or `None`
/// when nothing was read: no state, no probe of this account, or no per-model
/// window for `model`. The provider prints the label with its own casing
/// (`Fable`) while a command names the model as the harness takes it
/// (`--model fable`), so the join is case-insensitive. Absence must never be
/// read as exhaustion; only a value actually present says a model is spent.
pub(crate) fn model_week_remaining(
    provider: &AccountProvider,
    account: &str,
    model: &str,
) -> Option<f64> {
    let snapshot = AccountState::load()
        .ok()
        .map(|state| status_for(&state, provider, account))?;
    snapshot
        .available_model_week_percent
        .iter()
        .find(|(label, _)| model_window_matches(label, model))
        .map(|(_, remaining)| *remaining)
}

pub(crate) fn real_cli_command(cli: &str) -> Command {
    let clean_path = crate::headless_cli::path_without_wrappers();
    let (program, path) =
        crate::headless_cli::resolve_real_cli_with_login_path(cli, clean_path.as_deref());
    let mut command = Command::new(program);
    command.env(crate::headless_cli::NO_WRAP_ENV, "1");
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command
}

pub(crate) fn disable_cli_autoupdate(command: &mut Command, harness: crate::harness::Harness) {
    command.envs(harness.autoupdate_opt_out().iter().copied());
}

/// Run `command` with its whole exchange bounded by `timeout`, descendants
/// and pipe reads included; the child is always reaped before returning.
pub(crate) fn run_bounded_probe(
    mut command: Command,
    timeout: Duration,
    what: &str,
) -> Result<(std::process::ExitStatus, String, String)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // the child leads its own group under the shared kill deadline: at the
    // deadline the whole group dies, which also closes any pipe a descendant
    // inherited, so the reader joins below cannot outlive the timeout.
    let (mut child, deadline) =
        crate::session_resources::spawn_with_kill_deadline(&mut command, timeout)
            .with_context(|| format!("spawn {what}"))?;
    // reader threads so a chatty child cannot wedge the wait on a full pipe.
    let stdout = child.stdout.take().context("probe stdout")?;
    let stderr = child.stderr.take().context("probe stderr")?;
    let out_reader = thread::Builder::new()
        .name("probe-stdout".to_string())
        .spawn(move || read_probe_output(stdout))
        .context("spawn probe stdout reader")?;
    let err_reader = thread::Builder::new()
        .name("probe-stderr".to_string())
        .spawn(move || read_probe_output(stderr))
        .context("spawn probe stderr reader")?;
    let stdout = out_reader
        .join()
        .map_err(|_| anyhow::anyhow!("probe stdout reader failed"));
    let stderr = err_reader
        .join()
        .map_err(|_| anyhow::anyhow!("probe stderr reader failed"));
    let status = child.wait().with_context(|| format!("wait for {what}"));
    if deadline.disarm() {
        bail!("{what} timed out");
    }
    // output lost in either direction is inconclusive: a dropped banner
    // must never read as available.
    Ok((status?, stdout??, stderr??))
}

/// A probe answers in bytes; anything past the cap is a misbehaving cli
/// whose banner may sit in the part we dropped, so it is inconclusive.
const PROBE_OUTPUT_CAP: u64 = 64 * 1024;

fn read_probe_output(reader: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(PROBE_OUTPUT_CAP + 1)
        .read_to_end(&mut bytes)
        .context("read probe output")?;
    if bytes.len() as u64 > PROBE_OUTPUT_CAP {
        bail!("probe output exceeded {PROBE_OUTPUT_CAP} bytes");
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn apply_probe_env(command: &mut Command, env: BTreeMap<String, String>) {
    for (key, value) in env {
        command.env(key, value);
    }
    let harness = crate::harness::Harness::detect(&[command.get_program()]);
    disable_cli_autoupdate(command, harness);
}

/// Squash a provider probe error to one bounded line.
///
/// The raw text is prose with a pretty-printed JSON body glued on: a URL,
/// response headers, then a multi-line body. Printed verbatim in an account
/// row it buries every other account under a dozen lines. The fields that
/// actually name the failure are the HTTP status and the provider's own error
/// code and message, so keep those and drop the rest. Text with no parseable
/// JSON body is already the message and only needs its newlines collapsed.
pub(crate) fn condense_probe_error(raw: &str) -> String {
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let body = raw
        .find('{')
        .zip(raw.rfind('}'))
        .filter(|(start, end)| start < end)
        .and_then(|(start, end)| serde_json::from_str::<Json>(&raw[start..=end]).ok());
    let Some(body) = body else {
        return one_line(raw);
    };
    let status = body.get("status").and_then(Json::as_u64);
    let code = body.pointer("/error/code").and_then(Json::as_str);
    let message = body.pointer("/error/message").and_then(Json::as_str);
    if status.is_none() && code.is_none() && message.is_none() {
        return one_line(raw);
    }
    let mut out = String::new();
    if let Some(status) = status {
        out.push_str(&status.to_string());
    }
    if let Some(code) = code {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("({code})"));
    }
    if let Some(message) = message {
        if !out.is_empty() {
            out.push_str(" - ");
        }
        out.push_str(&one_line(message));
    }
    // a provider is free to return a paragraph; an account row is one line.
    if out.chars().count() > 160 {
        out = out.chars().take(157).collect::<String>() + "...";
    }
    out
}

fn pinned_env_account(
    provider: &AccountProvider,
    home: String,
    requested: &str,
    prepare_home: bool,
) -> ResolvedLaunchAccount {
    let mut env = BTreeMap::new();
    if prepare_home {
        insert_home_env(provider, &home, &mut env);
    } else {
        insert_home_env_base(provider, &home, &mut env);
    }
    ResolvedLaunchAccount {
        env,
        metadata: LaunchAccountMetadata {
            provider: provider.as_str().to_string(),
            requested: requested.to_string(),
            strategy: AccountRoutingStrategy::Fixed,
            pool: Vec::new(),
            name: None,
            service_tier: codex_service_tier_from_home(provider, Some(&home)),
            home: Some(home),
            fallback_reason: None,
            status_at_start: AccountStatus::Unknown,
            project_id: None,
        },
    }
}

#[cfg(test)]
mod tests {
    const TEST_ACCOUNT_HEALTH_REFRESH_MS: u64 = 1_800_000;
    const TEST_QUOTA_FRESHNESS_MS: u64 = 2_100_000;
    const TEST_USAGE_BIAS: AccountUsageBiasSettings = AccountUsageBiasSettings {
        short_full_percent: 40.0,
        max_round_robin_weight: std::num::NonZeroU8::new(3).unwrap(),
        weekly_weight_percent: 85.0,
    };
    const TEST_ROUTING_USAGE: RoutingUsage<'static> = RoutingUsage {
        freshness_ms: TEST_QUOTA_FRESHNESS_MS,
        bias: Some(&TEST_USAGE_BIAS),
        scores: None,
    };
    use super::*;

    const TEST_ROUTING_RESERVE_PERCENT: f64 = 10.0;

    #[derive(Default)]
    struct TestAccountConfig {
        codex_homes: BTreeMap<String, String>,
        active_account_file: Option<PathBuf>,
        default_account: Option<String>,
        usage_credits_enabled: Option<bool>,
    }

    impl AccountConfiguration for TestAccountConfig {
        fn usage_bias(&self) -> Option<&AccountUsageBiasSettings> {
            Some(&TEST_USAGE_BIAS)
        }

        fn usage_refresh_ms(&self) -> Option<u64> {
            Some(TEST_ACCOUNT_HEALTH_REFRESH_MS)
        }

        fn usage_freshness_ms(&self) -> Option<u64> {
            Some(TEST_QUOTA_FRESHNESS_MS)
        }

        fn routing_reserve_percent(&self) -> f64 {
            TEST_ROUTING_RESERVE_PERCENT
        }

        fn usage_credits_enabled(&self, provider: &AccountProvider) -> bool {
            self.usage_credits_enabled
                .unwrap_or(provider.adapter() == AccountAdapter::Codex)
        }

        fn configured_provider_names(&self) -> Vec<String> {
            if self.codex_homes.is_empty() {
                Vec::new()
            } else {
                vec!["codex".to_string()]
            }
        }

        fn configured_account_names(&self, provider: &AccountProvider) -> Vec<String> {
            if provider.adapter() != AccountAdapter::Codex {
                return Vec::new();
            }
            self.codex_homes.keys().cloned().collect()
        }

        fn account_home(&self, provider: &AccountProvider, account: &str) -> Result<String> {
            if provider.adapter() != AccountAdapter::Codex {
                bail!("test account configuration defines only codex accounts");
            }
            let raw = self
                .codex_homes
                .get(account)
                .cloned()
                .with_context(|| format!("codex account `{account}` is not configured"))?;
            crate::config::resolve_codex_home_path(&raw)
        }

        fn active_account_name(&self, provider: &AccountProvider) -> Result<Option<String>> {
            if provider.adapter() != AccountAdapter::Codex || self.codex_homes.is_empty() {
                return Ok(None);
            }
            if let Some(value) = std::env::var("TM_CODEX_ACCOUNT")
                .ok()
                .or_else(|| std::env::var("CODEX_ACTIVE_ACCOUNT").ok())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
            {
                return Ok(Some(value));
            }
            if let Some(path) = &self.active_account_file
                && let Ok(value) = fs::read_to_string(path)
                && let Some(account) = value
                    .lines()
                    .next()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            {
                return Ok(Some(account.to_string()));
            }
            Ok(self.default_account.clone())
        }
    }

    fn write_codex_home(dir: &Path, email: &str, account_id: &str, service_tier: Option<&str>) {
        std::fs::create_dir_all(dir).expect("codex home");
        if let Some(service_tier) = service_tier {
            std::fs::write(
                dir.join("config.toml"),
                format!("model = \"gpt-5.5\"\nservice_tier = \"{service_tier}\"\n"),
            )
            .expect("config");
        }
        let payload = serde_json::json!({
            "email": email,
            "sub": format!("auth0|{account_id}"),
            "https://api.openai.com/auth": {
                "chatgpt_account_id": account_id
            }
        });
        let token = format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
        );
        std::fs::write(
            dir.join("auth.json"),
            serde_json::json!({
                "tokens": {
                    "id_token": token,
                    "account_id": account_id
                }
            })
            .to_string(),
        )
        .expect("auth");
    }

    #[test]
    fn automated_accounts_require_proven_eligible_health() {
        {
            let tmp = tempfile::tempdir().unwrap();
            let mut guard = crate::test_env::EnvGuard::new();
            guard.set_var("TM_HOME", tmp.path().join("state"));
            for key in [
                "CODEX_HOME",
                "TM_CODEX_HOME",
                "TM_CODEX_ACCOUNT",
                "CODEX_ACTIVE_ACCOUNT",
            ] {
                guard.remove_var(key);
            }
            let work = tmp.path().join("work");
            let alias = tmp.path().join("alias");
            let spare = tmp.path().join("spare");
            write_codex_home(&work, "work@fixture.invalid", "work-id", None);
            write_codex_home(&alias, "work@fixture.invalid", "work-id", None);
            write_codex_home(&spare, "spare@fixture.invalid", "spare-id", None);
            let mut cfg = codex_cfg(&[("work", &work), ("alias", &alias), ("spare", &spare)]);
            cfg.default_account = Some("work".into());
            cfg.usage_credits_enabled = Some(false);
            let provider = AccountProvider::named("codex");
            let mut state = AccountState::default();
            for name in ["work", "alias", "spare"] {
                state.statuses.insert(
                    status_key(&provider, name),
                    AccountStatusSnapshot {
                        subscription_usage_allowed: Some(true),
                        ..status_with_usage(name, AccountStatus::Active, Some(80.0), None)
                    },
                );
            }
            state.save().unwrap();
            let saved_state = fs::read(state_path().unwrap()).unwrap();
            let mut request = LaunchAccountRequest {
                selector: Some("active".into()),
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                pool: vec!["work".into(), "alias".into(), "spare".into()],
                ..Default::default()
            };
            let resolve = |request: &LaunchAccountRequest| {
                resolve_launch_account(
                    &cfg,
                    &provider,
                    None,
                    &BTreeMap::new(),
                    request,
                    false,
                    false,
                )
                .map(Option::unwrap)
            };
            assert_eq!(
                resolve(&request).unwrap().metadata.name.as_deref(),
                Some("work")
            );
            request.excluded_account = Some(AccountExclusion {
                provider: "codex".into(),
                account: "work".into(),
            });
            let alternate = resolve(&request).unwrap();
            assert_eq!(alternate.metadata.name.as_deref(), Some("spare"));
            assert_eq!(alternate.metadata.pool, vec!["spare"]);
            // a different provider's same account name is not this refused login.
            request.excluded_account.as_mut().unwrap().provider = "claude".into();
            assert_eq!(
                resolve(&request).unwrap().metadata.name.as_deref(),
                Some("work")
            );
            request.excluded_account.as_mut().unwrap().provider = "codex".into();
            request.selector = Some("work".into());
            request.strategy = Some(AccountRoutingStrategy::Fixed);
            assert!(
                resolve(&request)
                    .unwrap_err()
                    .to_string()
                    .contains("fixed account")
            );
            request.excluded_account = None;
            assert_eq!(
                resolve(&request).unwrap().metadata.name.as_deref(),
                Some("work")
            );
            request.excluded_account = Some(AccountExclusion {
                provider: "codex".into(),
                account: "work".into(),
            });
            request.strategy = Some(AccountRoutingStrategy::RoundRobin);
            request.pool = vec!["alias".into()];
            assert!(
                resolve(&request)
                    .unwrap_err()
                    .to_string()
                    .contains("no other eligible account")
            );
            request.pool = vec!["work".into(), "spare".into()];
            state.statuses.get_mut("codex:spare").unwrap().status = AccountStatus::Paused;
            state.save().unwrap();
            assert!(
                resolve(&request)
                    .unwrap_err()
                    .to_string()
                    .contains("paused")
            );
            state.statuses.get_mut("codex:spare").unwrap().status = AccountStatus::Active;
            state.save().unwrap();
            assert_eq!(saved_state, fs::read(state_path().unwrap()).unwrap());
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let personal = tmp.path().join("personal");
            let oss = tmp.path().join("oss");
            let work = tmp.path().join("work");
            write_codex_home(&personal, "personal@example.com", "acct-personal", None);
            write_codex_home(&oss, "oss@example.com", "acct-oss", None);
            write_codex_home(&work, "work@example.com", "acct-work", None);
            let active_file = tmp.path().join("codex-active-account");
            std::fs::write(&active_file, "personal\n").unwrap();

            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            _guard.remove_var("TM_CODEX_ACCOUNT");
            _guard.remove_var("CODEX_ACTIVE_ACCOUNT");
            _guard.remove_var("TM_CODEX_HOME");
            configure_test_quota_refusal_ttl();

            let mut cfg = codex_cfg(&[("oss", &oss), ("personal", &personal), ("work", &work)]);
            cfg.active_account_file = Some(active_file.clone());

            let mut seed = AccountState::default();
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                status("personal", AccountStatus::Active),
            );
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "oss"),
                status("oss", AccountStatus::Paused),
            );
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "work"),
                status("work", AccountStatus::Paused),
            );
            seed.quota_refusals.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: crate::session::now_ms(),
                    message: "spend limit reached".into(),
                    reset_at_ms: None,
                },
            );
            seed.save().unwrap();

            // Automatic launch request (no explicit selector).
            let request = LaunchAccountRequest::default();

            let resolved = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect("must resolve personal instead of failing on paused accounts")
            .expect("account resolved");

            assert_eq!(
                resolved.metadata.name.as_deref(),
                Some("personal"),
                "a quota refusal must not substitute paused accounts when personal is the only active account"
            );

            // Negative control: when personal is also paused, resolution must fail with a paused error.
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                status("personal", AccountStatus::Paused),
            );
            seed.save().unwrap();

            let error = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect_err("when all accounts are paused, resolution must fail");
            assert!(
                format!("{error:#}").contains("paused"),
                "negative control must fail because account is paused: {error:#}"
            );

            // manual binding (`tm account env`) still emits the paused active
            // account so an owner at a terminal is never locked out.
            let manual = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                true,
            )
            .expect("manual binding must emit even when all accounts are paused")
            .expect("account resolved");
            assert_eq!(manual.metadata.name.as_deref(), Some("personal"));
            assert_eq!(manual.metadata.status_at_start, AccountStatus::Paused);
        }
    }

    fn codex_cfg(accounts: &[(&str, &Path)]) -> TestAccountConfig {
        let mut cfg = TestAccountConfig::default();
        for (account, home) in accounts {
            cfg.codex_homes
                .insert((*account).to_string(), home.to_string_lossy().into_owned());
        }
        cfg
    }

    fn status(account: &str, status: AccountStatus) -> AccountStatusSnapshot {
        AccountStatusSnapshot {
            status,
            last_success_ms: Some(1_000),
            source: Some("codex_app_server".to_string()),
            ..AccountStatusSnapshot::unknown(&AccountProvider::named("codex"), account)
        }
    }

    fn status_with_usage(
        account: &str,
        account_status: AccountStatus,
        primary_available: Option<f64>,
        secondary_available: Option<f64>,
    ) -> AccountStatusSnapshot {
        AccountStatusSnapshot {
            available_primary_percent: primary_available,
            available_secondary_percent: secondary_available,
            ..status(account, account_status)
        }
    }

    fn status_from_source(
        account: &str,
        account_status: AccountStatus,
        source: &str,
    ) -> AccountStatusSnapshot {
        AccountStatusSnapshot {
            source: Some(source.to_string()),
            last_checked_ms: Some(1_000),
            last_success_ms: Some(1_000),
            ..status(account, account_status)
        }
    }

    #[test]
    fn paused_refresh_measures_and_keeps_usage_without_routing() {
        use std::os::unix::fs::PermissionsExt;

        let (mut guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
        let home = tmp.path().join("work");
        write_codex_home(&home, "work@example.com", "acct-work", None);
        let bin = tmp.path().join("provider-bin");
        fs::create_dir(&bin).unwrap();
        let script = bin.join("codex");
        fs::write(&script, r#"#!/bin/sh
printf 'probe\n' >> "$CODEX_HOME/probes"
if [ -f "$CODEX_HOME/fail" ]; then exit 1; fi
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"account/read"'*) printf '%s\n' '{"id":2,"result":{"account":{"type":"chatgpt","email":"work@example.com"}}}' ;;
    *'"method":"account/rateLimits/read"'*) printf '%s\n' '{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":27,"resetsAt":2000000000},"secondary":{"usedPercent":42,"resetsAt":2000100000}}}}' ;;
  esac
done
"#).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap();
        guard.set_var("PATH", format!("{}:{path}", bin.display()));
        assert_eq!(real_cli_command("codex").get_program(), script.as_os_str());
        let provider = AccountProvider::named("codex");
        let cfg = codex_cfg(&[("work", &home)]);
        let first = refresh_account_statuses(&cfg, &provider, Some("work"), true)
            .unwrap()
            .remove(0);
        assert_eq!(first.available_primary_percent, Some(73.0), "{first:?}");
        let paused =
            set_account_status(&cfg, &provider, "work", AccountStatus::Paused, "manual").unwrap();
        assert_eq!(paused.status, AccountStatus::Paused);
        assert_eq!(
            paused.available_primary_percent,
            first.available_primary_percent
        );
        assert_eq!(paused.last_success_ms, first.last_success_ms);
        assert_eq!(paused.last_checked_ms, first.last_checked_ms);

        let measured = refresh_account_statuses(&cfg, &provider, None, true)
            .unwrap()
            .remove(0);
        assert_eq!(
            fs::read_to_string(home.join("probes"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert_eq!(measured.status, AccountStatus::Paused);
        assert_eq!(measured.source.as_deref(), Some("codex_app_server"));
        assert_eq!(measured.available_primary_percent, Some(73.0));
        assert_eq!(measured.available_secondary_percent, Some(58.0));
        assert_eq!(measured.primary_reset_at_ms, Some(2_000_000_000_000));
        assert_eq!(measured.secondary_reset_at_ms, Some(2_000_100_000_000));
        assert!(measured.last_success_ms >= first.last_success_ms);
        assert!(!account_has_routing_capacity(&measured, 0.0, false, false));

        fs::write(home.join("fail"), "").unwrap();
        let failed = refresh_account_statuses(&cfg, &provider, Some("work"), true)
            .unwrap()
            .remove(0);
        assert_eq!(
            fs::read_to_string(home.join("probes"))
                .unwrap()
                .lines()
                .count(),
            3
        );
        assert_eq!(failed.status, AccountStatus::Paused);
        assert_eq!(
            failed.available_primary_percent,
            measured.available_primary_percent
        );
        assert_eq!(
            failed.available_secondary_percent,
            measured.available_secondary_percent
        );
        assert_eq!(failed.primary_reset_at_ms, measured.primary_reset_at_ms);
        assert_eq!(failed.secondary_reset_at_ms, measured.secondary_reset_at_ms);
        assert_eq!(failed.last_success_ms, measured.last_success_ms);
        assert!(failed.last_checked_ms > failed.last_success_ms);
        assert!(failed.last_error.is_some());
        assert!(!account_has_routing_capacity(&failed, 0.0, false, false));
        let read = account_statuses(&cfg, &provider, Some("work"))
            .unwrap()
            .remove(0);
        assert_eq!(read, failed);

        let unpaused =
            set_account_status(&cfg, &provider, "work", AccountStatus::Unknown, "manual").unwrap();
        assert_eq!(unpaused.status, AccountStatus::Active);
        assert_eq!(unpaused.last_success_ms, measured.last_success_ms);
        assert_eq!(
            unpaused.available_primary_percent,
            measured.available_primary_percent
        );
        assert!(account_has_routing_capacity(&unpaused, 0.0, false, false));
        fs::remove_file(home.join("fail")).unwrap();
        assert_eq!(
            refresh_account_statuses(&cfg, &provider, Some("work"), true).unwrap()[0].status,
            AccountStatus::Active
        );
        assert!(
            refresh_due_accounts(&cfg, &provider, false)
                .unwrap()
                .is_empty()
        );
        AccountState::locked_update(|state| {
            state
                .statuses
                .get_mut(&status_key(&provider, "work"))
                .unwrap()
                .last_checked_ms = Some(crate::events::now_ms() - TEST_ACCOUNT_HEALTH_REFRESH_MS);
        })
        .unwrap();
        assert_eq!(
            refresh_due_accounts(&cfg, &provider, false).unwrap().len(),
            1
        );
        assert!(
            refresh_due_accounts(&cfg, &provider, false)
                .unwrap()
                .is_empty()
        );
        fs::write(home.join("fail"), "").unwrap();
        AccountState::locked_update(|state| {
            state
                .statuses
                .get_mut(&status_key(&provider, "work"))
                .unwrap()
                .last_checked_ms = Some(crate::events::now_ms() - TEST_ACCOUNT_HEALTH_REFRESH_MS);
        })
        .unwrap();
        let failure = refresh_due_accounts(&cfg, &provider, false)
            .unwrap()
            .remove(0);
        assert_eq!(failure.available_primary_percent, Some(73.0));
        assert!(failure.last_error.is_some());
        assert!(
            refresh_due_accounts(&cfg, &provider, false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fs::read_to_string(home.join("probes"))
                .unwrap()
                .lines()
                .count(),
            6
        );
    }

    #[test]
    fn refresh_uses_measured_provider_evidence_and_keeps_operator_holds() {
        {
            let (_guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let provider = AccountProvider::named("codex");
            let home = tmp.path().join("work");
            write_codex_home(&home, "work@example.com", "acct-work", None);
            let cfg = codex_cfg(&[("work", &home)]);
            let key = status_key(&provider, "work");
            let mut state = AccountState::default();
            let mut old = AccountStatusSnapshot::unknown(&provider, "work");
            old.status = AccountStatus::Paused;
            old.source = Some("manual".to_string());
            old.last_success_ms = Some(9_000);
            old.last_checked_ms = Some(9_000);
            state.statuses.insert(key.clone(), old);
            state.save().unwrap();
            let mut state = AccountState::load().unwrap();
            let legacy = status_for(&state, &provider, "work");
            assert_eq!(legacy.status, AccountStatus::Paused);
            assert_eq!(legacy.last_success_ms, None);
            assert_eq!(legacy.last_checked_ms, None);
            assert!(!account_has_routing_capacity(&legacy, 0.0, false, false));

            let mut reading = AccountStatusSnapshot::unknown(&provider, "work");
            reading.status = AccountStatus::Active;
            reading.source = Some("codex_app_server".to_string());
            reading.last_success_ms = Some(1_000);
            reading.last_checked_ms = Some(1_000);
            reading.available_primary_percent = Some(80.0);
            write_status_snapshot(&mut state, &provider, "work", reading.clone());
            state.save().unwrap();
            let paused = account_statuses(&cfg, &provider, Some("work"))
                .unwrap()
                .remove(0);
            assert_eq!(paused.status, AccountStatus::Paused);
            assert_eq!(paused.available_primary_percent, Some(80.0));
            assert_eq!(paused.last_success_ms, Some(1_000));

            // another writer may know only the existing status rows. losing
            // auxiliary health metadata must never make a pause routable.
            let mut older_writer = serde_json::to_value(AccountState::load().unwrap()).unwrap();
            older_writer
                .as_object_mut()
                .unwrap()
                .remove("paused_accounts");
            fs::write(
                state_path().unwrap(),
                serde_json::to_vec(&older_writer).unwrap(),
            )
            .unwrap();
            let paused = account_statuses(&cfg, &provider, Some("work"))
                .unwrap()
                .remove(0);
            assert_eq!(paused.status, AccountStatus::Paused);
            assert!(!account_has_routing_capacity(&paused, 0.0, false, false));

            // an in-flight refresh started before this policy change. the latest
            // pause wins without rejecting an otherwise newer provider reading.
            set_account_status(&cfg, &provider, "work", AccountStatus::Unknown, "manual").unwrap();
            reading.status = AccountStatus::SignedOut;
            reading.last_success_ms = Some(2_000);
            reading.last_checked_ms = Some(2_000);
            set_account_status(&cfg, &provider, "work", AccountStatus::Paused, "manual").unwrap();
            AccountState::locked_update(|state| {
                write_status_snapshot(state, &provider, "work", reading);
            })
            .unwrap();
            let paused = account_statuses(&cfg, &provider, Some("work"))
                .unwrap()
                .remove(0);
            assert_eq!(paused.status, AccountStatus::Paused);
            assert_ne!(snapshot_signed_in(&paused), Some(true));
            assert_eq!(paused.last_success_ms, Some(2_000));
            let unpaused =
                set_account_status(&cfg, &provider, "work", AccountStatus::Unknown, "manual")
                    .unwrap();
            assert_eq!(unpaused.status, AccountStatus::SignedOut);
            assert_eq!(snapshot_signed_in(&unpaused), Some(false));
            assert!(!account_has_routing_capacity(&unpaused, 0.0, false, false));
        }

        {
            let (_guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            // the home is configured but was never created here, which is what a
            // removed login or a single-machine engine entry looks like.
            let missing = tmp.path().join("claude-work");
            fs::write(
                tmp.path().join("engine.yaml"),
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1,
                    "accounts": {"providers": {"claude": {
                        "accounts": {"work": {"home": missing}}
                    }}}
                }))
                .unwrap(),
            )
            .unwrap();
            let cfg = crate::config_engine::load_from_roots(tmp.path(), None)
                .snapshot
                .unwrap();
            assert!(
                account_env(cfg.as_ref(), &AccountProvider::named("claude"), "work").is_err(),
                "the fixture has to keep a home that is really missing, or this proves nothing"
            );

            let paused = set_account_status(
                cfg.as_ref(),
                &AccountProvider::named("claude"),
                "work",
                AccountStatus::Paused,
                "manual",
            )
            .expect("a missing config dir must not block a pause");
            assert_eq!(paused.status, AccountStatus::Paused);
            let read_back = account_statuses(
                cfg.as_ref(),
                &AccountProvider::named("claude"),
                Some("work"),
            )
            .expect("the recorded status has to be readable without the home");
            assert_eq!(read_back.len(), 1);
            assert_eq!(read_back[0].status, AccountStatus::Paused);
            assert!(
                set_account_status(
                    cfg.as_ref(),
                    &AccountProvider::named("claude"),
                    "gone",
                    AccountStatus::Paused,
                    "manual"
                )
                .is_err(),
                "an account the config does not list is still refused"
            );
        }

        {
            // t-mv7bic01-7e10: a failed probe is not a fresh auth result, so it
            // keeps the measured sign-out instead of resurrecting the account as
            // routable Unknown. a stale sign-out after a credential restore resets
            // explicitly via `invalidate_restored_account_status` (397fbd931).
            let mut state = AccountState::default();
            state.statuses.insert(
                status_key(&AccountProvider::named("claude"), "work"),
                status_from_source("work", AccountStatus::SignedOut, "claude_auth_status"),
            );

            let failure = refresh_failure_snapshot(
                &AccountProvider::named("claude"),
                "work",
                anyhow::anyhow!("parse Claude auth status: unrecognized output"),
            );
            let stored = write_status_snapshot(
                &mut state,
                &AccountProvider::named("claude"),
                "work",
                failure,
            );

            assert_eq!(stored.status, AccountStatus::SignedOut);
            assert_eq!(stored.source.as_deref(), Some("claude_auth_status"));
            assert!(!account_has_routing_capacity(
                &stored,
                TEST_ROUTING_RESERVE_PERCENT,
                false,
                true
            ));
        }

        {
            // t-mv7bic01-7e10: a failed Claude status line probe wiped
            // oss/personal/work to Unknown, losing the last good 5h/week numbers
            // routing reads. the failure stamps its check and error onto the kept
            // row, never its status.
            let provider = AccountProvider::named("claude");
            let key = status_key(&provider, "personal");
            let mut state = AccountState::default();
            let mut existing =
                status_from_source("personal", AccountStatus::Active, "claude_statusline");
            existing.provider = "claude".to_string();
            existing.available_primary_percent = Some(64.0);
            existing.available_secondary_percent = Some(74.0);
            existing.primary_reset_at_ms = Some(1_791_421_200_000);
            existing.secondary_reset_at_ms = Some(1_791_846_000_000);
            existing.reset_at_ms = Some(1_791_846_000_000);
            state.statuses.insert(key.clone(), existing);
            let failure = account_snapshot(
                &provider,
                "personal",
                AccountStatus::Unknown,
                AccountStatusDetails {
                    last_checked_ms: Some(2_000),
                    last_error: Some(
                        "run claude status line usage probe: no usable rate_limits".to_string(),
                    ),
                    source: Some("claude_statusline".to_string()),
                    ..AccountStatusDetails::default()
                },
            );
            let stored = write_status_snapshot(&mut state, &provider, "personal", failure);
            assert_eq!(stored.status, AccountStatus::Active);
            assert_eq!(stored.available_primary_percent, Some(64.0));
            assert_eq!(stored.available_secondary_percent, Some(74.0));
            assert_eq!(stored.primary_reset_at_ms, Some(1_791_421_200_000));
            assert_eq!(stored.secondary_reset_at_ms, Some(1_791_846_000_000));
            assert_eq!(stored.reset_at_ms, Some(1_791_846_000_000));
            assert_eq!(stored.source.as_deref(), Some("claude_statusline"));
            assert_eq!(stored.last_success_ms, Some(1_000));
            assert_eq!(stored.last_checked_ms, Some(2_000));
            assert_eq!(
                routing_status_for_snapshot(&stored, TEST_ROUTING_RESERVE_PERCENT, false, true),
                AccountStatus::Active
            );
        }

        {
            let (_guard, temp) = crate::test_env::EnvGuard::temp_state_home();
            let home = temp.path().join("work");
            write_codex_home(&home, "work@example.com", "acct-work", None);
            let cfg = codex_cfg(&[("work", &home)]);
            let provider = AccountProvider::named("codex");
            let now = crate::events::now_ms();
            // (primary, secondary, ordinary usage allowed) as the probe stores them.
            let eligible = (100.0, None, Some(true));
            for ((primary, secondary, allowed), refused_after_read, paused, expected) in [
                (eligible, false, false, AccountStatus::Active),
                (eligible, true, false, AccountStatus::QuotaExceeded),
                (eligible, false, true, AccountStatus::Paused),
                (
                    (100.0, None, None),
                    false,
                    false,
                    AccountStatus::QuotaExceeded,
                ),
                (
                    (100.0, None, Some(false)),
                    false,
                    false,
                    AccountStatus::QuotaExceeded,
                ),
                (
                    (0.0, None, Some(false)),
                    false,
                    false,
                    AccountStatus::QuotaExceeded,
                ),
                (
                    (100.0, Some(0.0), Some(false)),
                    false,
                    false,
                    AccountStatus::QuotaExceeded,
                ),
            ] {
                let pointer = format!("{primary}/{secondary:?}/{allowed:?}");
                let mut state = AccountState::default();
                if paused {
                    state.statuses.insert(
                        status_key(&provider, "work"),
                        status("work", AccountStatus::Paused),
                    );
                }
                state.quota_refusals.insert(
                    status_key(&provider, "work"),
                    QuotaRefusal {
                        provider_event: true,
                        observed_at_ms: if refused_after_read { now + 1 } else { now - 1 },
                        message: "You've hit your usage limit".into(),
                        reset_at_ms: Some(now + 3_600_000),
                        model: None,
                    },
                );
                state.save().unwrap();
                // the peer shares the same serialized measurement that local refresh stores.
                let snapshot = codex_measured("work", primary, secondary, allowed, now);
                let shared =
                    serde_json::from_str(&serde_json::to_string(&snapshot).unwrap()).unwrap();
                assert!(adopt_shared_measurement(&provider, "work", shared).unwrap());
                let rows = account_statuses(&cfg, &provider, Some("work")).unwrap();
                assert_eq!(
                    rows[0].status, expected,
                    "{pointer}, newer={refused_after_read}, paused={paused}"
                );
                let resolved = resolve_launch_account(
                    &cfg,
                    &provider,
                    None,
                    &BTreeMap::new(),
                    &LaunchAccountRequest {
                        selector: Some("work".into()),
                        ..Default::default()
                    },
                    false,
                    false,
                )
                .unwrap()
                .unwrap();
                assert_eq!(resolved.metadata.status_at_start, expected);
                assert_eq!(
                    ensure_explicit_account_usable(&resolved.metadata, false, false).is_ok(),
                    matches!(expected, AccountStatus::Active),
                    "{pointer}, newer={refused_after_read}, paused={paused}"
                );
                if paused {
                    let automatic = LaunchAccountRequest {
                        selector: Some("work".into()),
                        strategy: Some(AccountRoutingStrategy::RoundRobin),
                        ..Default::default()
                    };
                    let error = resolve_launch_account(
                        &cfg,
                        &provider,
                        None,
                        &BTreeMap::new(),
                        &automatic,
                        false,
                        false,
                    )
                    .unwrap_err();
                    assert!(error.to_string().contains("paused"));
                }
            }
        }

        {
            let dir = tempfile::tempdir().unwrap();
            let mut guard = crate::test_env::EnvGuard::new();
            guard.set_var("TM_HOME", dir.path());
            let provider = AccountProvider::named("muse");
            let now = crate::events::now_ms();
            let measured = |checked: u64, available: f64| AccountStatusSnapshot {
                available_primary_percent: Some(available),
                last_checked_ms: Some(checked),
                last_success_ms: Some(checked),
                source: Some("muse_subscription".into()),
                identity: Some(AccountIdentity {
                    email: Some("a@example.com".into()),
                    account_id: None,
                    subject: None,
                }),
                provider: "muse".into(),
                ..status("personal", AccountStatus::Active)
            };
            // the peer's view: an old quota refusal and an old reading, as a
            // machine that never re-probes muse keeps them.
            let mut state = AccountState::default();
            state.statuses.insert(
                status_key(&provider, "personal"),
                measured(now - 86_400_000, 5.0),
            );
            state.quota_refusals.insert(
                status_key(&provider, "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now - 86_400_000,
                    message: "Subscription quota exhausted".into(),
                    reset_at_ms: Some(now + 3 * 86_400_000),
                },
            );
            state.save().unwrap();
            assert!(is_quota_refused(
                &AccountState::load().unwrap(),
                &provider,
                "personal",
                None
            ));

            // another machine's refresh: the refusal goes and the reading lands,
            // without the display identity.
            assert!(adopt_shared_measurement(&provider, "personal", measured(now, 100.0)).unwrap());
            let view = AccountState::load().unwrap();
            assert!(!is_quota_refused(&view, &provider, "personal", None));
            let stored = status_for(&view, &provider, "personal");
            assert_eq!(stored.available_primary_percent, Some(100.0));
            assert_eq!(stored.identity, None);

            // a delayed peer reading can update the measurement, but a newer
            // provider refusal remains until a successful reading answers it.
            store_quota_refusal(
                &provider,
                "personal",
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now + 2,
                    message: "Subscription quota exhausted".into(),
                    reset_at_ms: Some(now + 3 * 86_400_000),
                },
            )
            .unwrap();
            assert!(
                adopt_shared_measurement(&provider, "personal", measured(now + 1, 100.0)).unwrap()
            );
            let delayed = AccountState::load().unwrap();
            assert_eq!(
                status_for(&delayed, &provider, "personal").last_success_ms,
                Some(now + 1)
            );
            assert!(is_quota_refused(&delayed, &provider, "personal", None));
            assert!(
                adopt_shared_measurement(&provider, "personal", measured(now + 2, 100.0)).unwrap()
            );
            assert!(!is_quota_refused(
                &AccountState::load().unwrap(),
                &provider,
                "personal",
                None
            ));

            // an older measurement never replaces a newer local one.
            assert!(
                !adopt_shared_measurement(&provider, "personal", measured(now - 1, 1.0)).unwrap()
            );
            assert_eq!(
                status_for(&AccountState::load().unwrap(), &provider, "personal")
                    .available_primary_percent,
                Some(100.0)
            );

            // a failed probe or a scraped banner is not a measurement.
            let mut failed = measured(now + 1, 50.0);
            failed.last_success_ms = None;
            assert!(!adopt_shared_measurement(&provider, "personal", failed).unwrap());

            // sign-in is per machine: a profile signed out here stays signed out.
            AccountState::locked_update(|state| {
                state.statuses.insert(
                    status_key(&provider, "personal"),
                    AccountStatusSnapshot {
                        last_checked_ms: Some(now + 2),
                        last_success_ms: Some(now + 2),
                        source: Some("muse_profile".into()),
                        provider: "muse".into(),
                        ..status("personal", AccountStatus::SignedOut)
                    },
                );
            })
            .unwrap();
            assert!(
                !adopt_shared_measurement(&provider, "personal", measured(now + 3, 90.0)).unwrap()
            );
            assert_eq!(
                status_for(&AccountState::load().unwrap(), &provider, "personal").status,
                AccountStatus::SignedOut
            );

            // a pause here survives; the reading lands underneath it.
            AccountState::locked_update(|state| {
                state.statuses.insert(
                    status_key(&provider, "personal"),
                    AccountStatusSnapshot {
                        last_checked_ms: Some(now + 4),
                        source: Some("manual".into()),
                        provider: "muse".into(),
                        ..status("personal", AccountStatus::Paused)
                    },
                );
            })
            .unwrap();
            assert!(
                adopt_shared_measurement(&provider, "personal", measured(now + 5, 80.0)).unwrap()
            );
            let paused = status_for(&AccountState::load().unwrap(), &provider, "personal");
            assert_eq!(paused.status, AccountStatus::Paused);
            assert_eq!(paused.available_primary_percent, Some(80.0));
        }
    }

    #[test]
    fn account_provider_bindings_keep_distinct_logins() {
        {
            let (_guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let home = tmp.path().join("gemini-home");
            fs::create_dir_all(&home).unwrap();
            // a provider name no adapter knows: the config names it, so it has
            // accounts here even though nothing in this build can probe or
            // snapshot it.
            fs::write(
                tmp.path().join("engine.yaml"),
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1,
                    "accounts": {"providers": {"gemini": {
                        "default_account": "personal",
                        "accounts": {"personal": {"home": home}}
                    }}}
                }))
                .unwrap(),
            )
            .unwrap();
            let cfg = crate::config_engine::load_from_roots(tmp.path(), None)
                .snapshot
                .unwrap();
            let provider = AccountProvider::parse("gemini").unwrap();
            assert!(!provider.probe_on_timer());
            // `tm account status|pause --all` walks this list, so a provider the
            // config adds has to appear in it without a code change.
            assert_eq!(
                configured_provider_names(cfg.as_ref()),
                vec!["gemini".to_string()]
            );
            // the launch environment follows the provider's own name, the shape
            // `grok` already used.
            let env = account_env(cfg.as_ref(), &provider, "personal").unwrap();
            assert_eq!(
                env.get("GEMINI_HOME"),
                Some(&home.to_string_lossy().to_string())
            );
            assert_eq!(env.get("TM_GEMINI_ACCOUNT"), Some(&"personal".to_string()));

            set_account_status(
                cfg.as_ref(),
                &provider,
                "personal",
                AccountStatus::Paused,
                "manual",
            )
            .expect("a provider with no adapter still pauses");
            let read_back = account_statuses(cfg.as_ref(), &provider, Some("personal")).unwrap();
            assert_eq!(read_back.len(), 1);
            assert_eq!(read_back[0].status, AccountStatus::Paused);
        }

        // Muse Code has no native home variable: one account is one
        // `XDG_CONFIG_HOME`/`XDG_DATA_HOME` pair, and the launch env has to carry
        // all four derived paths so the CLI, the launcher, and Team Machine's
        // session-log decoder agree on a profile.
        {
            let provider = AccountProvider::parse("muse").unwrap();
            // the probe exists but spends a subscription turn, so it runs on an
            // explicit refresh and never on the health timer.
            assert!(!provider.probe_on_timer());

            let tmp = tempfile::tempdir().expect("tempdir");
            let home = tmp.path().join(".muse/work");
            let mut homes = BTreeMap::new();
            homes.insert("work".to_string(), home.to_string_lossy().to_string());
            let cfg = MuseConfig {
                homes,
                refresh_stale_pool: false,
            };

            let env = account_env(&cfg, &provider, "work").unwrap();
            assert_eq!(env.get("TM_MUSE_ACCOUNT").map(String::as_str), Some("work"));
            assert_eq!(
                env.get("TM_MUSE_HOME").map(String::as_str),
                Some(home.to_string_lossy().as_ref())
            );
            assert_eq!(
                env.get("MUSE_ACTIVE_ACCOUNT").map(String::as_str),
                Some("work")
            );
            let config_root = home.join("config").to_string_lossy().to_string();
            let data_root = home.join("data").to_string_lossy().to_string();
            assert_eq!(
                env.get("XDG_CONFIG_HOME").map(String::as_str),
                Some(config_root.as_str())
            );
            assert_eq!(
                env.get("XDG_DATA_HOME").map(String::as_str),
                Some(data_root.as_str())
            );
            assert_eq!(
                env.get("MUSE_HOME").map(String::as_str),
                Some(home.join("data/muse").to_string_lossy().as_ref())
            );
            assert_eq!(
                env.get("MUSE_AUTH_PATH").map(String::as_str),
                Some(
                    home.join("config/muse/auth.json")
                        .to_string_lossy()
                        .as_ref()
                )
            );
            // without this the CLI migrates the profile token into the shared
            // macOS keychain and every profile becomes the same account
            assert_eq!(
                env.get("TBH_CREDENTIAL_BACKEND").map(String::as_str),
                Some("file")
            );
        }

        {
            let mut measured =
                status_with_usage("test", AccountStatus::Active, Some(20.0), Some(90.0));
            measured.primary_reset_at_ms = Some(1_791_421_200_000);
            let view = AccountStatusView::from(measured);
            let json = serde_json::to_value(view).expect("serialize view");
            assert_eq!(json["primary_reset_at_ms"], 1_791_421_200_000_u64);
            assert_eq!(json["secondary_used_percent"], 10.0);
            assert!(json.get("secondary_reset_at_ms").is_none());
            let cached: AccountStatusSnapshot = serde_json::from_value(serde_json::json!({
                "provider": "claude", "account": "test", "reset_at_ms": 1_791_421_200_000_u64,
                "available_primary_percent": 20.0, "available_secondary_percent": 90.0
            }))
            .expect("old cache");
            assert_eq!(cached.primary_reset_at_ms, None);
            assert_eq!(cached.secondary_reset_at_ms, None);
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let tm_home = tmp.path().join("tmhome");
            std::fs::create_dir_all(tm_home.join("accounts")).unwrap();
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &tm_home);
            _guard.remove_var("TM_MUSE_ACCOUNT");
            _guard.remove_var("TM_MUSE_HOME");
            let mut homes = BTreeMap::new();
            for name in ["personal", "work"] {
                let home = tmp.path().join(format!(".muse/{name}"));
                std::fs::create_dir_all(home.join("config/muse")).unwrap();
                homes.insert(name.to_string(), home.to_string_lossy().to_string());
            }
            // only work logged in on this machine
            std::fs::write(
                tmp.path().join(".muse/work/config/muse/auth.json"),
                r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
            )
            .unwrap();
            let cfg = MuseConfig {
                homes,
                refresh_stale_pool: false,
            };
            let request = LaunchAccountRequest {
                selector: Some("personal".into()),
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                pool: vec!["personal".into(), "work".into()],
                ..Default::default()
            };
            for _ in 0..4 {
                let resolved = resolve_launch_account(
                    &cfg,
                    &AccountProvider::named("muse"),
                    None,
                    &BTreeMap::new(),
                    &request,
                    true,
                    false,
                )
                .expect("resolve")
                .expect("account resolved");
                assert_eq!(resolved.metadata.name.as_deref(), Some("work"));
            }
        }
    }

    fn configure_test_quota_refusal_ttl() {
        let config = crate::paths::config_dir().unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("engine.yaml"),
            "schema: 1\naccounts: {quota_refusal_ttl_ms: 60000}\n",
        )
        .unwrap();
    }

    #[test]
    fn explicit_fixed_account_stays_named_when_the_default_pool_is_paused() {
        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let personal = tmp.path().join("personal");
            let work = tmp.path().join("work");
            std::fs::create_dir_all(&personal).unwrap();
            std::fs::create_dir_all(&work).unwrap();

            let mut env = crate::test_env::EnvGuard::new();
            env.set_var("TM_HOME", &team_machine_home);
            for key in [
                "TM_CODEX_ACCOUNT",
                "TM_CODEX_HOME",
                "CODEX_HOME",
                "CODEX_ACTIVE_ACCOUNT",
            ] {
                env.remove_var(key);
            }

            let mut cfg = codex_cfg(&[("personal", personal.as_path()), ("work", work.as_path())]);
            cfg.default_account = Some("personal".to_string());
            let provider = AccountProvider::named("codex");

            let mut seed = AccountState::default();
            seed.statuses.insert(
                status_key(&provider, "personal"),
                status("personal", AccountStatus::Paused),
            );
            seed.statuses.insert(
                status_key(&provider, "work"),
                status("work", AccountStatus::Paused),
            );
            seed.save().unwrap();

            let default_request = LaunchAccountRequest::default();
            let error = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &default_request,
                false,
                false,
            )
            .expect_err("an all-paused default pool must still refuse");
            let default_refusal = format!("{error:#}");
            assert!(
                default_refusal.contains("personal")
                    && default_refusal.contains("round_robin")
                    && default_refusal.contains("`active`"),
                "{default_refusal}"
            );
            assert!(is_automatic_routing_refusal(&default_refusal));

            seed.statuses.insert(
                status_key(&provider, "work"),
                status("work", AccountStatus::Active),
            );
            seed.save().unwrap();
            let explicit = LaunchAccountRequest {
                selector: Some("work".to_string()),
                strategy: Some(AccountRoutingStrategy::Fixed),
                pool: vec!["work".to_string()],
                ..Default::default()
            };
            let resolved = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &explicit,
                false,
                false,
            )
            .expect("explicit work/fixed must resolve while personal stays paused")
            .expect("account");
            assert_eq!(resolved.metadata.requested, "explicit");
            assert_eq!(resolved.metadata.strategy, AccountRoutingStrategy::Fixed);
            assert_eq!(resolved.metadata.pool, vec!["work".to_string()]);
            assert_eq!(resolved.metadata.name.as_deref(), Some("work"));
            assert_eq!(resolved.metadata.status_at_start, AccountStatus::Active);
            let personal_status = status_for(&AccountState::load().unwrap(), &provider, "personal");
            assert_eq!(personal_status.status, AccountStatus::Paused);

            seed.statuses.insert(
                status_key(&provider, "work"),
                status("work", AccountStatus::Paused),
            );
            seed.statuses.insert(
                status_key(&provider, "personal"),
                status("personal", AccountStatus::Active),
            );
            seed.save().unwrap();
            let pinned = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &explicit,
                false,
                false,
            )
            .expect("a paused explicit pin stays on that account")
            .expect("account");
            assert_eq!(pinned.metadata.name.as_deref(), Some("work"));
            assert_eq!(pinned.metadata.status_at_start, AccountStatus::Paused);
            assert_ne!(pinned.metadata.name.as_deref(), Some("personal"));
            ensure_explicit_account_usable(&pinned.metadata, false, false)
                .expect_err("an agent launch of a paused pin is refused");
            ensure_explicit_account_usable(&pinned.metadata, false, true)
                .expect("a person pin of a paused account still launches");
            assert_eq!(
                status_for(&AccountState::load().unwrap(), &provider, "work").status,
                AccountStatus::Paused,
                "resolving the pin must leave the pause in place"
            );

            seed.statuses.insert(
                status_key(&provider, "work"),
                status("work", AccountStatus::SignedOut),
            );
            seed.save().unwrap();
            let signed_out = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &explicit,
                false,
                false,
            )
            .expect("fixed routing returns the signed-out pin")
            .expect("account");
            assert_eq!(signed_out.metadata.name.as_deref(), Some("work"));
            let refused = ensure_explicit_account_usable(&signed_out.metadata, false, false)
                .expect_err("a signed-out explicit account is refused");
            let refused = format!("{refused:#}");
            assert!(
                refused.contains("work") && !refused.contains("personal"),
                "{refused}"
            );
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let oss = tmp.path().join("oss");
            let work = tmp.path().join("work");
            write_codex_home(&oss, "oss@example.com", "acct-oss", None);
            write_codex_home(&work, "work@example.com", "acct-work", None);
            let active_file = tmp.path().join("codex-active-account");
            std::fs::write(&active_file, "oss\n").unwrap();

            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            _guard.remove_var("TM_CODEX_ACCOUNT");
            _guard.remove_var("CODEX_ACTIVE_ACCOUNT");
            _guard.remove_var("TM_CODEX_HOME");

            let mut cfg = codex_cfg(&[("oss", &oss), ("work", &work)]);
            cfg.active_account_file = Some(active_file.clone());

            let mut seed = AccountState::default();
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "oss"),
                status("oss", AccountStatus::SignedOut),
            );
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "work"),
                status("work", AccountStatus::Active),
            );
            seed.save().unwrap();

            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                ..Default::default()
            };
            let resolved = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect("rotation must skip the signed-out account")
            .expect("account resolved");
            assert_eq!(resolved.metadata.name.as_deref(), Some("work"));

            // negative control: when every pool member is signed out, automatic
            // routing refuses and names the pool instead of booting a dead
            // session on the preferred account.
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "work"),
                status("work", AccountStatus::SignedOut),
            );
            seed.save().unwrap();
            let error = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect_err("rotation over an all-signed-out pool must fail");
            let text = format!("{error:#}");
            assert!(
                text.contains("oss") && text.contains("work") && text.contains("signed_out"),
                "refusal names the pool and its statuses: {text}"
            );
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let oss = tmp.path().join("oss");
            let personal = tmp.path().join("personal");
            write_codex_home(&oss, "oss@example.com", "acct-oss", None);
            write_codex_home(&personal, "personal@example.com", "acct-personal", None);
            let active_file = tmp.path().join("codex-active-account");
            std::fs::write(&active_file, "oss\n").unwrap();

            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            _guard.remove_var("TM_CODEX_ACCOUNT");
            _guard.remove_var("CODEX_ACTIVE_ACCOUNT");
            _guard.remove_var("TM_CODEX_HOME");
            configure_test_quota_refusal_ttl();

            let mut cfg = codex_cfg(&[("oss", &oss), ("personal", &personal)]);
            cfg.active_account_file = Some(active_file.clone());

            let mut seed = AccountState::default();
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "oss"),
                status("oss", AccountStatus::SignedOut),
            );
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                status("personal", AccountStatus::Active),
            );
            seed.quota_refusals.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: crate::session::now_ms(),
                    message: "spend limit reached".into(),
                    reset_at_ms: None,
                },
            );
            seed.save().unwrap();

            // the preferred account is signed out and the only alternative carries
            // a (possibly stale) refusal: rotation must serve the refused account
            // rather than refuse the launch or boot onto the signed-out one.
            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                ..Default::default()
            };
            let resolved = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect("a refused account must serve as last resort")
            .expect("account resolved");
            assert_eq!(resolved.metadata.name.as_deref(), Some("personal"));
            assert_eq!(
                resolved.metadata.status_at_start,
                AccountStatus::QuotaExceeded
            );
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let oss = tmp.path().join("oss");
            let personal = tmp.path().join("personal");
            write_codex_home(&oss, "oss@example.com", "acct-oss", None);
            write_codex_home(&personal, "personal@example.com", "acct-personal", None);
            let active_file = tmp.path().join("codex-active-account");
            std::fs::write(&active_file, "oss\n").unwrap();

            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            _guard.remove_var("TM_CODEX_ACCOUNT");
            _guard.remove_var("CODEX_ACTIVE_ACCOUNT");
            _guard.remove_var("TM_CODEX_HOME");

            let mut cfg = codex_cfg(&[("oss", &oss), ("personal", &personal)]);
            cfg.active_account_file = Some(active_file.clone());

            let mut seed = AccountState::default();
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "oss"),
                status("oss", AccountStatus::SignedOut),
            );
            seed.statuses.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                status("personal", AccountStatus::Active),
            );
            seed.quota_refusals.insert(
                status_key(&AccountProvider::named("codex"), "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: crate::session::now_ms(),
                    message: "spend limit reached".into(),
                    reset_at_ms: Some(crate::session::now_ms() + 3_600_000),
                },
            );
            seed.save().unwrap();

            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                ..Default::default()
            };
            let error = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect_err("a pool exhausted until a known reset refuses");
            let text = format!("{error:#}");
            assert!(text.contains("out of quota until a known reset"), "{text}");
            assert!(text.contains("personal until"), "{text}");
        }

        {
            let scraped_banner = AccountStatusSnapshot {
                last_error: Some("You've hit your usage limit".to_string()),
                ..status_from_source("work", AccountStatus::QuotaExceeded, "session_output")
            };
            let probe_timeout = refresh_failure_snapshot(
                &AccountProvider::named("codex"),
                "personal",
                anyhow::anyhow!("timed out waiting on channel"),
            );
            let measured_exhaustion =
                status_from_source("tamagui", AccountStatus::QuotaExceeded, "codex_app_server");

            for unmeasured in [&scraped_banner, &probe_timeout] {
                assert_eq!(
                    routing_status_for_snapshot(
                        unmeasured,
                        TEST_ROUTING_RESERVE_PERCENT,
                        false,
                        true
                    ),
                    AccountStatus::Unknown
                );
                assert!(account_has_routing_capacity(
                    unmeasured,
                    TEST_ROUTING_RESERVE_PERCENT,
                    false,
                    true
                ));
            }

            assert_eq!(
                routing_status_for_snapshot(
                    &measured_exhaustion,
                    TEST_ROUTING_RESERVE_PERCENT,
                    false,
                    true
                ),
                AccountStatus::QuotaExceeded
            );
            assert!(!account_has_routing_capacity(
                &measured_exhaustion,
                TEST_ROUTING_RESERVE_PERCENT,
                false,
                true
            ));
        }
    }

    #[test]
    fn credit_reconciliation_preserves_spending_approval_and_real_refusals() {
        // agy limits are per model: one model's weekly banner refuses only
        // launches of that model, and each model keeps its own refusal until its
        // reset. The bare run is the default model, so its banner is kept apart
        // from a named model's.
        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            let none: Option<&TestAccountConfig> = None;
            assert!(unrouted_login(none, "agy").is_none());
            let config = team_machine_home.join("config");
            fs::create_dir_all(&config).unwrap();
            fs::write(
            config.join("engine.yaml"),
            "schema: 1\naccounts:\n  providers:\n    agy:\n      default_account: team-login\n      accounts:\n        team-login: {home: /tmp/team-login}\n",
        ).unwrap();
            let snapshot = crate::config_engine::runtime_global_snapshot().unwrap();
            let cfg = Some(snapshot.as_ref());
            let (provider, name) = unrouted_login(cfg, "agy").expect("configured login");
            assert_eq!(name, "team-login");
            let now = crate::session::now_ms();
            let flash = "gemini-3.8-flash";
            let flash_high = "gemini-3.8-flash-high";
            let metadata = LaunchAccountMetadata {
                provider: "agy".into(),
                requested: "active".into(),
                strategy: AccountRoutingStrategy::RoundRobin,
                pool: Vec::new(),
                name: Some(name.clone()),
                home: None,
                service_tier: None,
                fallback_reason: None,
                status_at_start: AccountStatus::Active,
                project_id: None,
            };

            let flash_observed = now - 7_200_000;
            store_quota_refusal(
                &provider,
                &name,
                QuotaRefusal {
                    model: Some(flash.into()),
                    provider_event: true,
                    observed_at_ms: flash_observed,
                    message: "Individual quota reached. Resets in 2h36m53s.".into(),
                    reset_at_ms: parse_quota_reset_at("Resets in 2h36m53s.", flash_observed),
                },
            )
            .unwrap();
            let reason = unrouted_login_refusal(cfg, "agy", Some(flash)).expect("flash is refused");
            assert!(reason.contains("for model `gemini-3.8-flash`"), "{reason}");
            assert!(launch_account_provider_limit(&metadata, Some(flash)).is_some());
            assert_eq!(unrouted_login_refusal(cfg, "agy", Some(flash_high)), None);
            assert_eq!(
                launch_account_provider_limit(&metadata, Some(flash_high)),
                None
            );
            assert_eq!(unrouted_login_refusal(cfg, "agy", None), None);

            // the default model's banner is stored beside the flash refusal, so
            // neither overwrites the other.
            store_quota_refusal(
                &provider,
                &name,
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "Individual quota reached. Resets in 2h.".into(),
                    reset_at_ms: parse_quota_reset_at("Resets in 2h.", now),
                },
            )
            .unwrap();
            assert!(unrouted_login_refusal(cfg, "agy", Some(flash)).is_some());
            assert!(unrouted_login_refusal(cfg, "agy", None).is_some());
            assert_eq!(unrouted_login_refusal(cfg, "agy", Some(flash_high)), None);

            store_quota_refusal(
                &provider,
                &name,
                QuotaRefusal {
                    model: Some(flash.into()),
                    provider_event: true,
                    observed_at_ms: now - 3_600_000,
                    message: "Individual quota reached. Resets in 1m.".into(),
                    reset_at_ms: Some(now - 3_540_000),
                },
            )
            .unwrap();
            assert_eq!(
                unrouted_login_refusal(cfg, "agy", Some(flash)),
                None,
                "a passed reset frees the model"
            );
            assert!(unrouted_login_refusal(cfg, "agy", None).is_some());
        }

        // claude's limit covers the whole account, so a refusal recorded from a
        // launch that names a model still refuses every model on that login.
        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            let metadata = LaunchAccountMetadata {
                provider: "claude".into(),
                requested: "active".into(),
                strategy: AccountRoutingStrategy::RoundRobin,
                pool: Vec::new(),
                name: Some("personal".into()),
                home: None,
                service_tier: None,
                fallback_reason: None,
                status_at_start: AccountStatus::Active,
                project_id: None,
            };

            record_quota_refusal(
                &metadata,
                "Your usage limit reached. Resets in 5m.",
                true,
                Some("opus"),
            )
            .unwrap();
            let state = AccountState::load().unwrap();
            let claude = AccountProvider::named("claude");
            assert!(is_quota_refused(&state, &claude, "personal", Some("opus")));
            assert!(is_quota_refused(
                &state,
                &claude,
                "personal",
                Some("sonnet")
            ));
            assert!(is_quota_refused(&state, &claude, "personal", None));
        }

        {
            let tmp = tempfile::tempdir().expect("tempdir");
            let team_machine_home = tmp.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let tamagui = tmp.path().join("tamagui");
            let work = tmp.path().join("work");
            write_codex_home(&tamagui, "t@example.com", "acct-tamagui", None);
            write_codex_home(&work, "w@example.com", "acct-work", None);
            let active_file = tmp.path().join("codex-active-account");
            std::fs::write(&active_file, "tamagui\n").unwrap();

            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            _guard.remove_var("TM_CODEX_ACCOUNT");
            _guard.remove_var("CODEX_ACTIVE_ACCOUNT");
            _guard.remove_var("TM_CODEX_HOME");

            let mut cfg = codex_cfg(&[("tamagui", &tamagui), ("work", &work)]);
            cfg.active_account_file = Some(active_file.clone());

            // primary-64's state: both probed at 0% until a reset days out, and no
            // launch has recorded a refusal for either.
            let reset = crate::session::now_ms() + 3 * 24 * 3_600_000;
            let mut seed = AccountState::default();
            for name in ["tamagui", "work"] {
                let mut probed = status(name, AccountStatus::QuotaExceeded);
                probed.reset_at_ms = Some(reset);
                probed.available_primary_percent = Some(0.0);
                seed.statuses
                    .insert(status_key(&AccountProvider::named("codex"), name), probed);
            }
            seed.save().unwrap();

            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                ..Default::default()
            };
            let resolved = resolve_launch_account(
                &cfg,
                &AccountProvider::named("codex"),
                None,
                &BTreeMap::new(),
                &request,
                false,
                false,
            )
            .expect("subscription usage does not prove a request was refused")
            .expect("configured Codex accounts resolve to a launch account");
            assert_eq!(resolved.metadata.status_at_start, AccountStatus::Low);
            assert!(launch_account_provider_limit(&resolved.metadata, None).is_none());
        }

        {
            let mut snapshot =
                status_from_source("personal", AccountStatus::Active, "codex_app_server");
            snapshot.available_primary_percent = Some(0.0);
            for balance in [
                None,
                Some(0.0),
                Some(-1.0),
                Some(f64::NAN),
                Some(f64::INFINITY),
            ] {
                snapshot.credits_balance = balance;
                assert_eq!(
                    routing_status_for_snapshot(&snapshot, 10.0, false, true),
                    AccountStatus::Low
                );
            }
            snapshot.credits_balance = Some(100.0);
            assert_eq!(
                routing_status_for_snapshot(&snapshot, 10.0, false, true),
                AccountStatus::Credits
            );
            assert!(account_has_routing_capacity(&snapshot, 10.0, false, true));
            assert!(!account_has_routing_capacity(&snapshot, 10.0, false, false));
            for held in [
                AccountStatus::Paused,
                AccountStatus::SignedOut,
                AccountStatus::RateLimited,
                AccountStatus::QuotaExceeded,
            ] {
                snapshot.status = held;
                assert_eq!(
                    routing_status_for_snapshot(&snapshot, 10.0, false, true),
                    held
                );
            }
            snapshot.status = AccountStatus::Active;
            assert_eq!(
                routing_status_for_snapshot(&snapshot, 10.0, true, true),
                AccountStatus::QuotaExceeded
            );
            snapshot.source = Some("session_output".into());
            assert_eq!(
                routing_status_for_snapshot(&snapshot, 10.0, false, true),
                AccountStatus::Unknown
            );
            snapshot.source = Some("codex_app_server".into());
            snapshot.available_primary_percent = Some(5.0);
            assert_eq!(
                routing_status_for_snapshot(&snapshot, 10.0, false, true),
                AccountStatus::Low
            );
            snapshot.available_primary_percent = Some(50.0);
            assert_eq!(
                routing_status_for_snapshot(&snapshot, 10.0, false, true),
                AccountStatus::Active
            );
        }

        {
            let (_guard, temp) = crate::test_env::EnvGuard::temp_state_home();
            let mut engine = crate::config_engine::EngineFile::default();
            for provider in ["codex", "claude"] {
                engine.accounts.providers.insert(
                    provider.into(),
                    crate::config_engine::ProviderAccountsSettings::default(),
                );
            }
            let path = temp.path().join("engine.yaml");
            fs::write(&path, serde_yaml::to_string(&engine).unwrap()).unwrap();
            let cfg = crate::config_engine::load_from_roots(temp.path(), None)
                .snapshot
                .unwrap();
            assert!(!cfg.usage_credits_enabled(&AccountProvider::named("codex")));
            assert!(!cfg.usage_credits_enabled(&AccountProvider::named("claude")));
            engine
                .accounts
                .providers
                .get_mut("codex")
                .unwrap()
                .usage_credits_enabled = Some(true);
            fs::write(&path, serde_yaml::to_string(&engine).unwrap()).unwrap();
            let cfg = crate::config_engine::load_from_roots(temp.path(), None)
                .snapshot
                .unwrap();
            assert_eq!(
                cfg.engine.as_ref().unwrap().value.accounts.providers["codex"]
                    .usage_credits_enabled,
                Some(true)
            );
            assert!(cfg.usage_credits_enabled(&AccountProvider::named("codex")));
        }

        {
            let provider = AccountProvider::named("codex");
            let now = crate::events::now_ms();
            let mut snapshot = codex_measured("personal", 0.0, None, None, now);
            snapshot.credits_balance = Some(100.0);
            snapshot.available_usage_resets = Some(0);
            let mut state = AccountState::default();
            state.quota_refusals.insert(
                status_key(&provider, "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "You've hit your usage limit".into(),
                    reset_at_ms: Some(now + 3_600_000),
                },
            );
            let stored = write_status_snapshot(&mut state, &provider, "personal", snapshot);
            assert!(is_quota_refused(&state, &provider, "personal", None));
            assert_eq!(
                with_routing_status(stored, 1.0, true, true).status,
                AccountStatus::QuotaExceeded
            );
        }

        {
            // the captured exhausted reading plus the last integer reading before
            // exhaustion. 99% used leaves exactly the configured 1% reserve.
            for used in [99.0, 100.0] {
                for strategy in [
                    AccountRoutingStrategy::RoundRobin,
                    AccountRoutingStrategy::PreferredThenFallback,
                    AccountRoutingStrategy::LeastUsed,
                ] {
                    let mut state = AccountState::default();
                    state.statuses.insert(
                        status_key(&AccountProvider::named("codex"), "work"),
                        codex_measured("work", 100.0 - used, None, None, 123),
                    );
                    state.statuses.insert(
                        status_key(&AccountProvider::named("codex"), "personal"),
                        codex_measured("personal", 89.0, None, None, 123),
                    );
                    let policy = AccountPolicy {
                        account: "work".into(),
                        strategy,
                        pool: vec!["work".into(), "personal".into()],
                    };
                    for _ in 0..3 {
                        let choice = choose_account(
                            &mut state,
                            &AccountProvider::named("codex"),
                            "active",
                            &policy,
                            &normalized_pool(&policy),
                            true,
                            1.0,
                            true,
                            None,
                            TEST_ROUTING_USAGE,
                        );
                        assert_eq!(choice.account, "personal", "{strategy:?}, {used}% used");
                    }
                }
            }
        }

        {
            let provider = AccountProvider::named("codex");
            let now = crate::events::now_ms();
            for (message, provider_event, expected) in [
                (
                    "especially given the working session you saw. tm account status --help",
                    false,
                    false,
                ),
                ("You've hit your usage limit. Try again later.", false, true),
                ("request refused", true, true),
            ] {
                let state: AccountState = serde_json::from_value(serde_json::json!({
                    "quota_refusals": {"codex:personal": {
                        "observed_at_ms": now, "message": message, "reset_at_ms": now + 60_000,
                        "provider_event": provider_event,
                    }}
                }))
                .unwrap();
                assert_eq!(
                    is_quota_refused(&state, &provider, "personal", None),
                    expected,
                    "{message}"
                );
            }
        }

        // A balance refusal a session saw after the billing reading is newer
        // evidence, so the reading must not clear it. Otherwise a delayed
        // refresh would re-serve the account right after a 402.
        {
            let dir = tempfile::tempdir().unwrap();
            let team_machine_home = dir.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            configure_test_quota_refusal_ttl();

            let provider = AccountProvider::named("grok");
            let now = crate::events::now_ms();
            let mut seed = AccountState::default();
            seed.quota_refusals.insert(
                status_key(&provider, "personal"),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "Grok Build usage balance exhausted".to_string(),
                    reset_at_ms: None,
                },
            );
            seed.save().unwrap();

            let snapshot = account_snapshot(
                &provider,
                "personal",
                AccountStatus::Active,
                AccountStatusDetails {
                    available_secondary_percent: Some(60.0),
                    last_checked_ms: Some(now - 1_000),
                    last_success_ms: Some(now - 1_000),
                    source: Some("grok_billing".to_string()),
                    ..AccountStatusDetails::default()
                },
            );
            let mut state = AccountState::load().unwrap();
            write_status_snapshot(&mut state, &provider, "personal", snapshot);
            assert!(
                is_quota_refused(&state, &provider, "personal", None),
                "an older billing reading must not clear a newer balance refusal"
            );
        }
    }

    #[test]
    fn parses_claude_session_reset_timestamp() {
        use chrono::{Datelike, Local, TimeZone};

        let zone = iana_time_zone::get_timezone().expect("local IANA timezone");
        let now = Local.with_ymd_and_hms(2026, 9, 14, 19, 29, 0).unwrap();
        let now_ms = now.timestamp_millis() as u64;

        // Form 1: "Resets 4:20pm (zone)"
        let reset_420 = parse_claude_reset_line(&format!("Resets 4:20pm ({zone})"), now_ms);
        // 4:20pm is earlier than 19:29, so it must roll over to tomorrow 4:20pm
        assert_eq!(
            reset_420,
            Some(
                Local
                    .with_ymd_and_hms(now.year(), 9, 15, 16, 20, 0)
                    .earliest()
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        // Form 2: "resets 8pm (zone)"
        let reset_8pm = parse_claude_reset_line(&format!("resets 8pm ({zone})"), now_ms);
        assert_eq!(
            reset_8pm,
            Some(
                Local
                    .with_ymd_and_hms(now.year(), 9, 14, 20, 0, 0)
                    .earliest()
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        // Form 3: screen line with the zone in parentheses:
        // "  ⎿  You've hit your session limit · resets 8pm (Pacific/Honolulu)"
        let captured = format!("  ⎿  You've hit your session limit · resets 8pm ({zone})");
        assert_eq!(
            parse_claude_reset_line(&captured, now_ms),
            Some(
                Local
                    .with_ymd_and_hms(now.year(), 9, 14, 20, 0, 0)
                    .earliest()
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        // Form 4: Screen status bar line:
        // "You've used 98% of your session limit · resets 8pm (zone) · /upgrade..."
        let banner = format!(
            "You've used 98% of your session limit · resets 8pm ({zone}) · /upgrade to keep using Claude Code"
        );
        assert_eq!(
            parse_claude_reset_line(&banner, now_ms),
            Some(
                Local
                    .with_ymd_and_hms(now.year(), 9, 14, 20, 0, 0)
                    .earliest()
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        // Form 5: Wrap-up footer line:
        // "⚠ Usage limit reached · wrapping up · limit resets 12:20am · clau.de/wrap-up"
        let wrap_up_banner =
            "⚠ Usage limit reached · wrapping up · limit resets 12:20am · clau.de/wrap-up";
        assert_eq!(
            parse_claude_reset_line(wrap_up_banner, now_ms),
            Some(
                Local
                    .with_ymd_and_hms(now.year(), 9, 15, 0, 20, 0)
                    .earliest()
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );
    }

    #[test]
    fn automatic_routing_prefers_measured_active_to_failed_probe() {
        {
            let mut base = AccountState::default();
            base.statuses.insert(
                status_key(&AccountProvider::named("claude"), "work"),
                AccountStatusSnapshot {
                    last_error: Some("parse Claude usage screen: autocomplete menu".to_string()),
                    last_success_ms: None,
                    source: Some("refresh".to_string()),
                    ..status("work", AccountStatus::Unknown)
                },
            );
            base.statuses.insert(
                status_key(&AccountProvider::named("claude"), "personal"),
                status_with_usage("personal", AccountStatus::Active, Some(80.0), Some(70.0)),
            );
            for strategy in [
                AccountRoutingStrategy::PreferredThenFallback,
                AccountRoutingStrategy::RoundRobin,
                AccountRoutingStrategy::LeastUsed,
            ] {
                let mut state = base.clone();
                let policy = AccountPolicy {
                    account: "work".to_string(),
                    strategy,
                    pool: vec!["work".to_string(), "personal".to_string()],
                };
                let choice = choose_account(
                    &mut state,
                    &AccountProvider::named("claude"),
                    "test",
                    &policy,
                    &normalized_pool(&policy),
                    true,
                    TEST_ROUTING_RESERVE_PERCENT,
                    true,
                    None,
                    TEST_ROUTING_USAGE,
                );
                assert_eq!(choice.account, "personal", "strategy {strategy:?}");
            }
        }

        // incident 2026-10-19: peers routed on a 54h-old muse reading whose
        // resets were due. a limit reading older than the reset it names
        // describes a window that has since reset, so its exhaustion proves
        // nothing and routing reads it as unknown.
        {
            let (_guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let home = tmp.path().join(".muse/work");
            fs::create_dir_all(home.join("config/muse")).unwrap();
            fs::write(
                home.join("config/muse/auth.json"),
                r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
            )
            .unwrap();
            let provider = AccountProvider::named("muse");
            let cfg = MuseConfig {
                homes: BTreeMap::from([("work".to_string(), home.to_string_lossy().to_string())]),
                refresh_stale_pool: false,
            };
            let now = crate::events::now_ms();
            let mut state = AccountState::default();
            // measured 54h ago, reset due 50h ago: the window turned over since.
            let mut stale = AccountStatusSnapshot::unknown(&provider, "work");
            stale.status = AccountStatus::QuotaExceeded;
            stale.source = Some("muse_subscription".to_string());
            stale.last_success_ms = Some(now - 54 * 3_600_000);
            stale.last_checked_ms = Some(now - 54 * 3_600_000);
            stale.available_primary_percent = Some(0.0);
            stale.available_secondary_percent = Some(42.0);
            stale.reset_at_ms = Some(now - 50 * 3_600_000);
            state.statuses.insert(status_key(&provider, "work"), stale);
            state.save().unwrap();

            let view = account_statuses(&cfg, &provider, Some("work"))
                .unwrap()
                .remove(0);
            assert_eq!(view.status, AccountStatus::Unknown, "{view:?}");

            // the same reading with its reset still ahead keeps refusing.
            let mut state = AccountState::load().unwrap();
            let row = state
                .statuses
                .get_mut(&status_key(&provider, "work"))
                .unwrap();
            row.reset_at_ms = Some(now + 3_600_000);
            state.save().unwrap();
            let view = account_statuses(&cfg, &provider, Some("work"))
                .unwrap()
                .remove(0);
            assert_eq!(view.status, AccountStatus::QuotaExceeded, "{view:?}");
        }

        // incident 2026-10-19: alpha-32 launched m45979 onto muse `work` from a
        // 54h-old low reading and the session wedged; a manual refresh showed
        // the account spent. a real launch must re-probe a stale pool before
        // taking the least-exhausted fallback, so it refuses cleanly on the
        // fresh limit instead of booting a wedged session.
        {
            let (mut guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let home = tmp.path().join(".muse/work");
            fs::create_dir_all(home.join("config/muse")).unwrap();
            fs::write(
                home.join("config/muse/auth.json"),
                r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
            )
            .unwrap();
            let now = crate::events::now_ms();
            let bin = tmp.path().join("provider-bin");
            fs::create_dir(&bin).unwrap();
            let script = bin.join("muse");
            write_muse_serve_mock(&script, now + 3_600_000, now + 7 * 86_400_000);
            let path = std::env::var("PATH").unwrap();
            guard.set_var("PATH", format!("{}:{path}", bin.display()));
            guard.remove_var("TM_MUSE_ACCOUNT");
            guard.remove_var("TM_MUSE_HOME");
            assert_eq!(real_cli_command("muse").get_program(), script.as_os_str());

            // the incident's cached row: low, 54h old, resets due.
            let provider = AccountProvider::named("muse");
            let mut state = AccountState::default();
            let mut stale = AccountStatusSnapshot::unknown(&provider, "work");
            stale.status = AccountStatus::Active;
            stale.source = Some("muse_subscription".to_string());
            stale.last_success_ms = Some(now - 54 * 3_600_000);
            stale.last_checked_ms = Some(now - 54 * 3_600_000);
            stale.available_primary_percent = Some(2.0);
            stale.available_secondary_percent = Some(42.0);
            stale.reset_at_ms = Some(now - 50 * 3_600_000);
            state.statuses.insert(status_key(&provider, "work"), stale);
            state.save().unwrap();

            let cfg = MuseConfig {
                homes: BTreeMap::from([("work".to_string(), home.to_string_lossy().to_string())]),
                refresh_stale_pool: true,
            };
            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                pool: vec!["work".to_string()],
                ..Default::default()
            };
            let error = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &request,
                true,
                false,
            )
            .err()
            .expect("a stale low pool must refresh and refuse on the fresh limit");
            assert!(
                error
                    .to_string()
                    .contains("out of quota until a known reset"),
                "{error:?}"
            );
            let probes = fs::read_to_string(home.join("config/muse/auth.json.probes")).unwrap();
            assert_eq!(probes.lines().count(), 1, "{probes:?}");
            let stored = AccountState::load().unwrap();
            let row = stored.statuses.get(&status_key(&provider, "work")).unwrap();
            assert_eq!(row.status, AccountStatus::QuotaExceeded, "{row:?}");
            assert_eq!(row.available_primary_percent, Some(0.0), "{row:?}");
        }

        // the pre-fallback probe spends a subscription turn, so fresh exhaustion
        // evidence refuses without one.
        {
            let (mut guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let home = tmp.path().join(".muse/work");
            fs::create_dir_all(home.join("config/muse")).unwrap();
            fs::write(
                home.join("config/muse/auth.json"),
                r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
            )
            .unwrap();
            let now = crate::events::now_ms();
            let bin = tmp.path().join("provider-bin");
            fs::create_dir(&bin).unwrap();
            let script = bin.join("muse");
            write_muse_serve_mock(&script, now + 3_600_000, now + 7 * 86_400_000);
            let path = std::env::var("PATH").unwrap();
            guard.set_var("PATH", format!("{}:{path}", bin.display()));
            guard.remove_var("TM_MUSE_ACCOUNT");
            guard.remove_var("TM_MUSE_HOME");

            let provider = AccountProvider::named("muse");
            let mut state = AccountState::default();
            let mut fresh = AccountStatusSnapshot::unknown(&provider, "work");
            fresh.status = AccountStatus::QuotaExceeded;
            fresh.source = Some("muse_subscription".to_string());
            fresh.last_success_ms = Some(now - 60_000);
            fresh.last_checked_ms = Some(now - 60_000);
            fresh.available_primary_percent = Some(0.0);
            fresh.available_secondary_percent = Some(42.0);
            fresh.reset_at_ms = Some(now + 3_600_000);
            state.statuses.insert(status_key(&provider, "work"), fresh);
            state.save().unwrap();

            let cfg = MuseConfig {
                homes: BTreeMap::from([("work".to_string(), home.to_string_lossy().to_string())]),
                refresh_stale_pool: true,
            };
            let request = LaunchAccountRequest {
                strategy: Some(AccountRoutingStrategy::RoundRobin),
                pool: vec!["work".to_string()],
                ..Default::default()
            };
            let error = resolve_launch_account(
                &cfg,
                &provider,
                None,
                &BTreeMap::new(),
                &request,
                true,
                false,
            )
            .err()
            .expect("a fresh limit must still refuse");
            assert!(
                error
                    .to_string()
                    .contains("out of quota until a known reset"),
                "{error:?}"
            );
            assert!(
                !home.join("config/muse/auth.json.probes").exists(),
                "fresh exhaustion evidence must not spend a probe"
            );
        }
    }

    /// A measured codex row as the app-server probe stores it.
    fn codex_measured(
        account: &str,
        primary: f64,
        secondary: Option<f64>,
        allowed: Option<bool>,
        at_ms: u64,
    ) -> AccountStatusSnapshot {
        account_snapshot(
            &AccountProvider::named("codex"),
            account,
            AccountStatus::Active,
            AccountStatusDetails {
                available_primary_percent: Some(primary),
                available_secondary_percent: secondary.or(Some(primary)),
                subscription_usage_allowed: allowed,
                secondary_window_ms: Some(WEEK_MS as u64),
                last_checked_ms: Some(at_ms),
                last_success_ms: Some(at_ms),
                source: Some("codex_app_server".to_string()),
                ..AccountStatusDetails::default()
            },
        )
    }

    struct MuseConfig {
        homes: BTreeMap<String, String>,
        refresh_stale_pool: bool,
    }
    impl AccountConfiguration for MuseConfig {
        fn usage_refresh_ms(&self) -> Option<u64> {
            Some(TEST_ACCOUNT_HEALTH_REFRESH_MS)
        }

        fn usage_freshness_ms(&self) -> Option<u64> {
            Some(TEST_QUOTA_FRESHNESS_MS)
        }

        fn routing_reserve_percent(&self) -> f64 {
            TEST_ROUTING_RESERVE_PERCENT
        }
        fn refresh_stale_pool_on_launch(&self) -> bool {
            self.refresh_stale_pool
        }
        fn configured_provider_names(&self) -> Vec<String> {
            vec!["muse".to_string()]
        }
        fn configured_account_names(&self, provider: &AccountProvider) -> Vec<String> {
            if provider.adapter() != AccountAdapter::Muse {
                return Vec::new();
            }
            self.homes.keys().cloned().collect()
        }
        fn account_home(&self, provider: &AccountProvider, account: &str) -> Result<String> {
            if provider.adapter() != AccountAdapter::Muse {
                bail!("test account configuration defines only muse accounts");
            }
            self.homes
                .get(account)
                .cloned()
                .with_context(|| format!("muse account `{account}` is not configured"))
        }
        fn active_account_name(&self, provider: &AccountProvider) -> Result<Option<String>> {
            if provider.adapter() != AccountAdapter::Muse {
                return Ok(None);
            }
            Ok(self.homes.keys().next().cloned())
        }
    }

    #[test]
    fn muse_profile_identity_tracks_only_its_own_credential() {
        let tmp = tempfile::tempdir().unwrap();
        let tm_home = tmp.path().join("tm");
        fs::create_dir_all(&tm_home).unwrap();
        let mut guard = crate::test_env::EnvGuard::new();
        guard.set_var("TM_HOME", &tm_home);
        let provider = AccountProvider::named("muse");
        let mut homes = BTreeMap::new();
        for (name, storage, email) in [
            ("personal", "file", "personal@example.com"),
            ("work", "keychain", "old-work@example.com"),
        ] {
            let home = tmp.path().join(name);
            fs::create_dir_all(home.join("config/muse")).unwrap();
            fs::write(
                home.join("config/muse/auth.json"),
                serde_json::json!({"providers": {"meta": {
                    "storage": storage, "user_email": email
                }}})
                .to_string(),
            )
            .unwrap();
            homes.insert(name.to_string(), home.to_string_lossy().into_owned());
        }
        let cfg = MuseConfig {
            homes,
            refresh_stale_pool: false,
        };
        let mut state = AccountState::default();
        let mut cached = status_from_source("work", AccountStatus::Active, "manual");
        cached.provider = "muse".to_string();
        state
            .statuses
            .insert(status_key(&provider, "work"), cached.clone());
        state.save().unwrap();
        let rows = account_statuses(&cfg, &provider, None).unwrap();
        assert_eq!(
            rows[0].identity.as_ref().unwrap().email.as_deref(),
            Some("personal@example.com")
        );
        assert!(
            rows[1].identity.is_none(),
            "keychain metadata cannot identify the credential a file-pinned profile uses"
        );
        assert_eq!(rows[1].status, AccountStatus::SignedOut);

        // a new file login restores this identity without changing the other profile.
        fs::write(
            tmp.path().join("work/config/muse/auth.json"),
            serde_json::json!({"providers": {"meta": {
                "user_email": "new-work@example.com", "api_key": "synthetic-work"
            }}})
            .to_string(),
        )
        .unwrap();
        let rows = account_statuses(&cfg, &provider, None).unwrap();
        assert_eq!(
            rows[1].identity.as_ref().unwrap().email.as_deref(),
            Some("new-work@example.com")
        );
        assert_eq!(
            rows[0].identity.as_ref().unwrap().email.as_deref(),
            Some("personal@example.com")
        );
        assert_eq!(rows[1].status, AccountStatus::Active);

        fs::remove_file(tmp.path().join("work/config/muse/auth.json")).unwrap();
        let row = account_statuses(&cfg, &provider, Some("work"))
            .unwrap()
            .remove(0);
        assert_eq!(row.status, AccountStatus::SignedOut);
        assert!(row.identity.is_none());

        cached.status = AccountStatus::Paused;
        state.statuses.insert(status_key(&provider, "work"), cached);
        state.save().unwrap();
        let row = account_statuses(&cfg, &provider, Some("work"))
            .unwrap()
            .remove(0);
        assert_eq!(row.status, AccountStatus::Paused);
    }

    /// A profile whose `auth.json` marks the keychain backend has lost its own
    /// credential (one keychain item is shared by every profile), so muse.ts
    /// reports it signed out with a re-login command that archives only this
    /// profile's reference before logging in; a file-backed profile is untouched.
    #[test]
    fn keychain_migrated_muse_profile_reports_and_relogs_in() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("work");
        let auth = home.join("config/muse/auth.json");
        fs::create_dir_all(auth.parent().unwrap()).unwrap();
        let original = serde_json::json!({"providers": {"meta": {
            "storage": "keychain", "user_email": "old@example.com"
        }}})
        .to_string();
        fs::write(&auth, &original).unwrap();
        let provider = AccountProvider::named("muse");
        let snapshot =
            signed_out_snapshot(&provider, "work", &home).expect("a keychain-marked profile");
        assert_eq!(snapshot.status, AccountStatus::SignedOut);
        assert_eq!(snapshot.source.as_deref(), Some(LOCAL_SIGN_IN_SOURCE));
        // LOGIN reads `no`: the profile file itself says the credential is not here.
        assert_eq!(snapshot_signed_in(&snapshot), Some(false));
        // a local check is not a provider measurement, so it must not expire a
        // recorded quota refusal, and it must survive the routing view.
        assert!(!status_is_measured(&snapshot));
        assert!(status_is_authoritative(&snapshot));
        let routed =
            with_routing_status(snapshot.clone(), TEST_ROUTING_RESERVE_PERCENT, false, true);
        assert_eq!(routed.status, AccountStatus::SignedOut);

        let bin = tmp.path().join("provider-bin");
        fs::create_dir(&bin).unwrap();
        for (name, script) in [
            (
                "tm",
                format!(
                    "#!/bin/sh\n[ \"$*\" = 'account env muse work' ] || exit 40\nprintf 'export MUSE_AUTH_PATH=\"%s\"\\n' '{}'\n",
                    auth.display()
                ),
            ),
            (
                "muse",
                "#!/bin/sh\n[ \"$1\" = login ] && [ \"$TM_NO_WRAP\" = 1 ] && \
                 [ ! -e \"$MUSE_AUTH_PATH\" ] || exit 41\n\
                 printf 'new synthetic login' > \"$MUSE_AUTH_PATH\"\n"
                    .to_string(),
            ),
        ] {
            let path = bin.join(name);
            fs::write(&path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let reason = snapshot.last_error.unwrap();
        let command = reason.split_once("Re-login with: ").unwrap().1;
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs::read_to_string(&auth).unwrap(), "new synthetic login");
        let backups: Vec<_> = fs::read_dir(auth.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("auth.json.keychain.")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);

        fs::write(
            &auth,
            r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
        )
        .unwrap();
        assert!(signed_out_snapshot(&provider, "work", &home).is_none());
    }

    #[test]
    fn quota_banners_parse_absolute_and_countdown_resets() {
        let banner = "API error 429 [request_id=x]: Subscription quota exhausted. \
                      Your usage window resets at 2026-09-21T00:00:00Z. (rate_limit_error)";
        let expected = chrono::DateTime::parse_from_rfc3339("2026-09-21T00:00:00Z")
            .expect("fixture timestamp")
            .timestamp_millis() as u64;
        assert_eq!(parse_quota_reset_at(banner, 0), Some(expected));
        assert_eq!(parse_quota_reset_at("no reset here", 0), None);
        assert_eq!(
            parse_quota_reset_at("usage window resets at not-a-timestamp", 0),
            None
        );

        let expected = chrono::DateTime::parse_from_rfc3339("2026-09-28T00:00:00Z")
            .expect("fixture timestamp")
            .timestamp_millis() as u64;
        assert_eq!(
            parse_quota_reset_at(
                "API error 429: Subscription quota exhausted. Your usage window resets at 2026-09-28.",
                0
            ),
            Some(expected)
        );

        let seen = 1_790_000_000_000;
        let banner = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h58m25s.";
        assert_eq!(
            parse_quota_reset_at(banner, seen),
            Some(seen + (3_600 + 58 * 60 + 25) * 1_000)
        );
        assert_eq!(
            parse_quota_reset_at("Individual quota reached. Resets in 36m53s", seen),
            Some(seen + (36 * 60 + 53) * 1_000)
        );
        assert_eq!(parse_quota_reset_at("Resets in soon", seen), None);
    }

    #[test]
    fn failed_limit_probe_cannot_block_a_muse_pool_or_wedge_its_session() {
        {
            let dir = tempfile::tempdir().unwrap();
            let tm_home = dir.path().join("tmhome");
            std::fs::create_dir_all(tm_home.join("accounts")).unwrap();
            let profile = dir.path().join("profile");
            std::fs::create_dir_all(profile.join("config/muse")).unwrap();
            std::fs::write(
                profile.join("config/muse/auth.json"),
                r#"{"providers":{"meta":{"storage":"file","user_email":"a@example.com"}}}"#,
            )
            .unwrap();
            let mut guard = crate::test_env::EnvGuard::new();
            guard.set_var("TM_HOME", &tm_home);
            // a pinned launch env would resolve before the pool below is consulted.
            guard.remove_var("TM_MUSE_ACCOUNT");
            guard.remove_var("TM_MUSE_HOME");
            let cfg = MuseConfig {
                homes: BTreeMap::from([(
                    "personal".into(),
                    profile.to_string_lossy().into_owned(),
                )]),
                refresh_stale_pool: false,
            };
            let provider = AccountProvider::named("muse");
            let now = crate::events::now_ms();
            let reset = now + 3_600_000;
            let mut state = AccountState::default();
            for source in ["refresh", "session_output", "muse_subscription", "unknown"] {
                state.statuses.insert(
                    status_key(&provider, "personal"),
                    AccountStatusSnapshot {
                        provider: "muse".into(),
                        reset_at_ms: Some(reset),
                        source: Some(source.into()),
                        last_checked_ms: Some(now),
                        last_success_ms: None,
                        last_error: Some("no provider reading".into()),
                        ..status("personal", AccountStatus::QuotaExceeded)
                    },
                );
                state.save().unwrap();
                let resolved = resolve_launch_account(
                    &cfg,
                    &provider,
                    None,
                    &BTreeMap::new(),
                    &LaunchAccountRequest::default(),
                    true,
                    false,
                )
                .expect("unmeasured limit must remain routable")
                .expect("configured account");
                assert_eq!(resolved.metadata.name.as_deref(), Some("personal"));
                assert_eq!(resolved.metadata.status_at_start, AccountStatus::Unknown);
                assert_eq!(
                    launch_account_provider_limit(&resolved.metadata, None),
                    None
                );
                assert_eq!(exhausted_until(&state, &provider, "personal", None), None);
            }
            let key = status_key(&provider, "personal");
            state.quota_refusals.insert(
                key.clone(),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "Subscription quota exhausted".into(),
                    reset_at_ms: Some(reset),
                },
            );
            state.save().unwrap();
            assert!(
                resolve_launch_account(
                    &cfg,
                    &provider,
                    None,
                    &BTreeMap::new(),
                    &LaunchAccountRequest::default(),
                    true,
                    false,
                )
                .is_err(),
                "an actual account refusal must still block the pool"
            );
            assert_eq!(
                exhausted_until(&state, &provider, "personal", None),
                Some(reset)
            );
            state.quota_refusals.clear();
            let snapshot = state.statuses.get_mut(&key).unwrap();
            snapshot.source = Some("muse_subscription".into());
            snapshot.last_success_ms = Some(now);
            state.save().unwrap();
            assert_eq!(
                exhausted_until(&state, &provider, "personal", None),
                Some(reset)
            );
        }

        {
            let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
            let config = crate::paths::config_dir().unwrap();
            fs::create_dir_all(&config).unwrap();
            let provider = AccountProvider::named("claude");
            let key = status_key(&provider, "fixture");
            let now = 100_000_000;
            let mut state = AccountState::default();
            state.statuses.insert(
                key.clone(),
                status_from_source("fixture", AccountStatus::Active, "claude_oauth_token"),
            );
            state.quota_refusals.insert(
                key.clone(),
                QuotaRefusal {
                    model: None,
                    provider_event: true,
                    observed_at_ms: now,
                    message: "quota refusal".into(),
                    reset_at_ms: None,
                },
            );
            assert!(!is_quota_refused_at(
                &state, &provider, "fixture", None, now
            ));
            state.quota_refusals.get_mut(&key).unwrap().reset_at_ms = Some(now + 60);
            assert!(is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 59
            ));
            assert!(!is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 60
            ));
            state.quota_refusals.get_mut(&key).unwrap().reset_at_ms = None;
            state.save().unwrap();
            fs::write(
            config.join("engine.yaml"),
            "schema: 1\naccounts: {quota_refusal_ttl_ms: 1500, installed_credential_refusal_ttl_ms: 300}\n",
        ).unwrap();
            crate::config_engine::refresh_runtime_global_snapshot().unwrap();
            let mut state = AccountState::load().unwrap();
            assert!(is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 299
            ));
            assert!(!is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 300
            ));
            // measured and missing provenance use the general timer.
            state.statuses.get_mut(&key).unwrap().source = Some("claude_usage_ax".into());
            assert!(is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 1499
            ));
            state.statuses.clear();
            assert!(!is_quota_refused_at(
                &state,
                &provider,
                "fixture",
                None,
                now + 1500
            ));
        }

        {
            let provider = AccountProvider::named("claude");
            let key = status_key(&provider, "fixture");
            // a failed probe proves nothing, so the refusal stands and the kept
            // Active row stays; a measured success disproves it and clears it.
            for (incoming_status, source, success, retained) in [
                (AccountStatus::Unknown, "refresh", false, true),
                (AccountStatus::Unknown, "claude_statusline", false, true),
                (AccountStatus::Active, "claude_statusline", true, false),
            ] {
                let mut state = AccountState::default();
                state.statuses.insert(
                    key.clone(),
                    status_from_source("fixture", AccountStatus::Active, "claude_statusline"),
                );
                state.quota_refusals.insert(
                    key.clone(),
                    QuotaRefusal {
                        model: None,
                        provider_event: true,
                        observed_at_ms: 999,
                        message: "quota refusal".into(),
                        reset_at_ms: None,
                    },
                );
                let mut snapshot = status_from_source("fixture", incoming_status, source);
                snapshot.last_checked_ms = Some(2_000);
                if success {
                    snapshot.last_success_ms = Some(2_000);
                } else {
                    snapshot.last_success_ms = None;
                    snapshot.last_error = Some("probe failed".into());
                }
                let stored = write_status_snapshot(&mut state, &provider, "fixture", snapshot);
                assert_eq!(
                    state.quota_refusals.contains_key(&key),
                    retained,
                    "status={incoming_status:?} source={source}"
                );
                // failures keep the prior Active row (t-mv7bic01-7e10); the success
                // writes its own Active measurement.
                assert_eq!(stored.status, AccountStatus::Active);
            }
        }

        {
            let provider = AccountProvider::named("claude");
            let key = status_key(&provider, "fixture");
            for source in ["claude_statusline", "claude_usage_ax", "manual"] {
                for limit in [AccountStatus::QuotaExceeded, AccountStatus::RateLimited] {
                    let mut state = AccountState::default();
                    let mut existing = status_from_source("fixture", limit, source);
                    existing.reset_at_ms = Some(u64::MAX);
                    state.statuses.insert(key.clone(), existing.clone());
                    let mut failed =
                        status_from_source("fixture", AccountStatus::Unknown, "claude_statusline");
                    failed.last_checked_ms = Some(2_000);
                    failed.last_success_ms = None;
                    failed.last_error = Some("probe failed".into());
                    let stored = write_status_snapshot(&mut state, &provider, "fixture", failed);
                    assert_eq!(stored.status, limit, "source={source} limit={limit:?}");
                    // the failure stamps the check, not the measurement.
                    assert_eq!(state.statuses[&key].status, limit);
                    assert_eq!(
                        state.statuses[&key].last_error.as_deref(),
                        Some("probe failed")
                    );
                }
            }
        }

        {
            for credential_present in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let team_machine_home = dir.path().join("abhome");
                std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
                let home = dir.path().join("agy-home");
                if credential_present {
                    write_agy_home(&home, false);
                } else {
                    std::fs::create_dir_all(&home).unwrap();
                }
                let mut _guard = crate::test_env::EnvGuard::new();
                _guard.set_var("TM_HOME", &team_machine_home);

                let snapshot =
                    refresh_agy_account("personal", agy_env(&home), true).expect("agy refresh");
                assert_eq!(snapshot.status, AccountStatus::SignedOut);
                assert_eq!(snapshot_signed_in(&snapshot), Some(false));
            }
        }

        // t-mvbroyw5: the provider lifted the model's quota, but the recorded
        // refusal still refuses every launch. An explicit refresh revalidates
        // the refused model with one minimal turn; the served turn clears it.
        {
            let dir = tempfile::tempdir().unwrap();
            let team_machine_home = dir.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let home = dir.path().join("agy-home");
            write_agy_home(&home, true);
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            install_fake_agy(&dir, &mut _guard, "printf 'ok\\n'\n");
            seed_agy_model_refusal("gemini-3.8-flash", 7 * 24 * 3_600_000);

            let provider = AccountProvider::named("agy");
            assert!(is_quota_refused(
                &AccountState::load().unwrap(),
                &provider,
                "personal",
                Some("gemini-3.8-flash"),
            ));
            refresh_agy_account("personal", agy_env(&home), true).expect("agy refresh");

            let state = AccountState::load().unwrap();
            assert!(
                !is_quota_refused(&state, &provider, "personal", Some("gemini-3.8-flash")),
                "a turn the provider served must clear that model's refusal"
            );
            let probed = std::fs::read_to_string(home.join("probe-args")).unwrap();
            assert_eq!(probed.lines().count(), 1, "one refusal costs one turn");
            assert!(
                probed.contains("--model gemini-3.8-flash"),
                "the probe runs on the refused model, not the default: {probed}"
            );
        }
    }

    fn write_agy_home(dir: &Path, onboarded: bool) {
        std::fs::create_dir_all(dir.join("cache")).expect("agy home");
        let token = format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(
                serde_json::json!({"email": "agy@example.com", "sub": "google-sub-1"})
                    .to_string()
                    .as_bytes()
            )
        );
        std::fs::write(
            dir.join("antigravity-oauth-token"),
            serde_json::json!({
                "token": {"access_token": "access", "refresh_token": "refresh"},
                "auth_method": "consumer",
                "id_token": token,
            })
            .to_string(),
        )
        .expect("agy token");
        std::fs::write(
            dir.join("cache/onboarding.json"),
            serde_json::json!({"onboardingComplete": onboarded}).to_string(),
        )
        .expect("agy onboarding");
        write_agy_usage(dir, 0.6, 0.5);
    }

    /// The `/usage` answer the fake cli prints: the Gemini group's 5-hour and
    /// weekly remaining fractions, shaped like the live answer.
    fn write_agy_usage(dir: &Path, five_hour: f64, weekly: f64) {
        std::fs::write(
            dir.join("usage.json"),
            serde_json::json!({"status": "SUCCESS", "num_turns": 0, "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini Models", "buckets": [
                    {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": weekly, "reset_time": "2026-11-07T02:55:35Z"},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": five_hour, "reset_time": "2026-11-01T01:39:27Z"},
                ]},
                {"name": "Claude and GPT models", "buckets": [
                    {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 1, "reset_time": "2026-11-07T23:29:44Z"},
                    {"id": "3p-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "2026-11-01T04:29:44Z"},
                ]},
            ]}}})
            .to_string(),
        )
        .expect("agy usage");
    }

    fn agy_env(home: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([("AGY_HOME".to_string(), home.to_string_lossy().into_owned())])
    }

    #[test]
    fn agy_refresh_reads_identity_and_active_or_spent_usage_without_a_turn() {
        for (weekly, expected) in [
            (50.0, AccountStatus::Active),
            (0.0, AccountStatus::QuotaExceeded),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let team_machine_home = dir.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let home = dir.path().join("agy-home");
            write_agy_home(&home, true);
            write_agy_usage(&home, 0.6, weekly / 100.0);
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            install_fake_agy(&dir, &mut _guard, "printf 'ok\\n'\n");

            let provider = AccountProvider::named("agy");
            let identity = account_identity_from_home(&provider, &home.to_string_lossy())
                .expect("agy identity");
            assert_eq!(identity.email.as_deref(), Some("agy@example.com"));
            assert_eq!(identity.subject.as_deref(), Some("google-sub-1"));
            let snapshot =
                refresh_agy_account("personal", agy_env(&home), weekly > 0.0).expect("agy refresh");
            assert_eq!(snapshot.status, expected);
            assert_eq!(snapshot.source.as_deref(), Some("agy_usage"));
            assert_eq!(snapshot_signed_in(&snapshot), Some(true));
            assert_eq!(snapshot.available_primary_percent, Some(60.0));
            assert_eq!(snapshot.available_secondary_percent, Some(weekly));
            let reset = crate::timeutil::parse_rfc3339_ms("2026-11-07T02:55:35Z");
            assert_eq!(snapshot.secondary_reset_at_ms, reset);
            if weekly == 0.0 {
                assert_eq!(snapshot.reset_at_ms, reset);
            }
            assert!(home.join("usage-args").exists(), "the refresh reads /usage");
            assert!(
                !home.join("probe-args").exists(),
                "a refresh with nothing to revalidate must not spend a turn"
            );
        }
    }

    /// A fake `agy` first on PATH, the way the codex refresh test fakes its
    /// cli. A `/usage` read appends its argv to `$AGY_HOME/usage-args` and
    /// prints `$AGY_HOME/usage.json`; every other invocation is a turn, which
    /// appends its argv to `$AGY_HOME/probe-args`, then runs `body`.
    fn install_fake_agy(
        dir: &tempfile::TempDir,
        guard: &mut crate::test_env::EnvGuard,
        body: &str,
    ) {
        use std::os::unix::fs::PermissionsExt;

        let bin = dir.path().join("provider-bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("agy");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$*\" = '--print /usage --output-format json' ]; then\n  printf '%s\\n' \"$*\" >> \"$AGY_HOME/usage-args\"\n  exec cat \"$AGY_HOME/usage.json\"\nfi\nprintf '%s\\n' \"$*\" >> \"$AGY_HOME/probe-args\"\n{body}"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap();
        guard.set_var("PATH", format!("{}:{path}", bin.display()));
        assert_eq!(real_cli_command("agy").get_program(), script.as_os_str());
    }

    fn seed_agy_model_refusal(model: &str, reset_in_ms: u64) {
        let provider = AccountProvider::named("agy");
        let now = crate::events::now_ms();
        store_quota_refusal(
            &provider,
            "personal",
            QuotaRefusal {
                model: Some(model.to_string()),
                provider_event: true,
                observed_at_ms: now,
                message: "Individual quota reached. Resets in 36m53s.".to_string(),
                reset_at_ms: Some(now + reset_in_ms),
            },
        )
        .unwrap();
    }

    #[test]
    fn agy_explicit_refresh_rerecords_a_live_provider_refusal() {
        // The revalidation answers honestly when the limit is still live: the
        // provider's refusal stays recorded, with the reset the provider names
        // now rather than the stale one.
        {
            let dir = tempfile::tempdir().unwrap();
            let team_machine_home = dir.path().join("abhome");
            std::fs::create_dir_all(team_machine_home.join("accounts")).unwrap();
            let home = dir.path().join("agy-home");
            write_agy_home(&home, true);
            let mut _guard = crate::test_env::EnvGuard::new();
            _guard.set_var("TM_HOME", &team_machine_home);
            install_fake_agy(
                &dir,
                &mut _guard,
                "printf 'Individual quota reached. Please upgrade your subscription. Resets in 2h0m0s.\\n' >&2\nexit 1\n",
            );
            seed_agy_model_refusal("gemini-3.8-flash", 7 * 24 * 3_600_000);

            refresh_agy_account("personal", agy_env(&home), true).expect("agy refresh");

            let provider = AccountProvider::named("agy");
            let state = AccountState::load().unwrap();
            assert!(
                is_quota_refused(&state, &provider, "personal", Some("gemini-3.8-flash")),
                "a live provider refusal must stay recorded"
            );
            let refusal = state
                .quota_refusals
                .get(&refusal_key(
                    &provider,
                    "personal",
                    Some("gemini-3.8-flash"),
                ))
                .expect("model refusal is stored");
            assert_eq!(
                refusal.reset_at_ms,
                Some(refusal.observed_at_ms + 2 * 3_600_000),
                "the re-recorded refusal carries the provider's reset: {refusal:?}"
            );
            assert!(
                refusal.message.contains("Individual quota reached"),
                "the re-recorded refusal keeps the provider's wording: {}",
                refusal.message
            );
        }

        {
            let (_guard, temp) = crate::test_env::EnvGuard::temp_state_home();
            let home = temp.path().join("oss");
            fs::create_dir(&home).unwrap();
            let provider = AccountProvider::named("codex");
            let cfg = codex_cfg(&[("oss", &home)]);
            let decision = |paused, at_ms, local| PauseDecision {
                provider: "codex".to_string(),
                account: "oss".to_string(),
                paused,
                at_ms,
                local,
                disabled_agents: Vec::new(),
                disabled_agents_at_ms: 0,
            };
            let status = || account_statuses(&cfg, &provider, Some("oss")).unwrap()[0].status;
            assert!(merge_pause_decisions(&cfg, vec![decision(true, 100, false)]).unwrap());
            assert_eq!(status(), AccountStatus::Paused);
            // a stale pause cannot undo a newer unpause, in any order
            assert!(merge_pause_decisions(&cfg, vec![decision(false, 200, false)]).unwrap());
            assert!(!merge_pause_decisions(&cfg, vec![decision(true, 150, false)]).unwrap());
            assert_ne!(status(), AccountStatus::Paused);

            assert!(merge_pause_decisions(&cfg, vec![decision(true, 300, false)]).unwrap());
            let (changed, snapshot) =
                change_account_pause(&cfg, &provider, "oss", false, Some(250), false).unwrap();
            assert!(!changed);
            assert_eq!(snapshot.status, AccountStatus::Paused);
            assert_eq!(status(), AccountStatus::Paused);
            assert_eq!(
                pause_decision_table().unwrap(),
                [decision(true, 300, false)]
            );

            let (changed, snapshot) =
                change_account_pause(&cfg, &provider, "oss", false, Some(350), false).unwrap();
            assert!(changed);
            assert_ne!(snapshot.status, AccountStatus::Paused);
            assert!(!merge_pause_decisions(&cfg, vec![decision(true, 300, false)]).unwrap());

            change_account_pause(&cfg, &provider, "oss", true, None, true).unwrap();
            assert_eq!(status(), AccountStatus::Paused);
            assert!(pause_decision_table().unwrap().is_empty());

            // an unpause that arrives while this machine does not configure the
            // account still clears the paused row it already holds.
            let unconfigured = TestAccountConfig::default();
            let later = crate::events::now_ms() + 1_000;
            assert!(
                merge_pause_decisions(&unconfigured, vec![decision(false, later, false)]).unwrap()
            );
            assert_ne!(status(), AccountStatus::Paused);
        }

        {
            let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
            configure_test_quota_refusal_ttl();
            let refusal = |observed_at_ms| QuotaRefusal {
                provider_event: true,
                observed_at_ms,
                message: "Insufficient Balance".to_string(),
                reset_at_ms: None,
                model: None,
            };
            let held = |observed_at_ms| QuotaState {
                runners: BTreeMap::from([(
                    "paid".to_string(),
                    RunnerBalance {
                        refusal: Some(refusal(observed_at_ms)),
                        cleared_at_ms: 0,
                    },
                )]),
                ..QuotaState::default()
            };
            let cleared = |cleared_at_ms| QuotaState {
                runners: BTreeMap::from([(
                    "paid".to_string(),
                    RunnerBalance {
                        refusal: None,
                        cleared_at_ms,
                    },
                )]),
                ..QuotaState::default()
            };
            let now = crate::events::now_ms();
            // a clear that arrives before the older hold it answers still wins
            assert!(merge_quota_state(cleared(now)).unwrap());
            assert!(!merge_quota_state(held(now - 1_000)).unwrap());
            assert_eq!(runner_quota_refusal("paid"), None);
            // a refusal observed after the clear stands
            assert!(merge_quota_state(held(now + 1_000)).unwrap());
            assert!(runner_quota_refusal("paid").is_some());
            // an older clear does not lift it, and a later success does
            assert!(!merge_quota_state(cleared(now)).unwrap());
            assert!(runner_quota_refusal("paid").is_some());
            assert!(merge_quota_state(cleared(now + 2_000)).unwrap());
            assert_eq!(runner_quota_refusal("paid"), None);
            // a local refusal recorded after a clear with a newer peer clock still
            // outranks that clear when shared, and a local clear lifts a hold from a
            // faster peer clock.
            record_runner_quota_refusal("paid", "Insufficient Balance").unwrap();
            merge_quota_state(quota_state_table().unwrap()).unwrap();
            assert!(runner_quota_refusal("paid").is_some());
            let peer_now = now + 5_000;
            merge_quota_state(held(peer_now)).unwrap();
            clear_runner_quota_refusal("paid").unwrap();
            assert!(!merge_quota_state(held(peer_now)).unwrap());
            assert_eq!(runner_quota_refusal("paid"), None);
        }
    }

    fn write_muse_serve_mock(path: &Path, window_reset_ms: u64, weekly_reset_ms: u64) {
        let script = r#"#!/bin/sh
printf 'probe\n' >> "$MUSE_AUTH_PATH.probes"
while IFS= read -r line; do
  case "$line" in
    *'"id":1'*) printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' ;;
    *'"id":2'*) printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"session":{"sessionId":"probe"}}}' ;;
    *'"id":3'*) printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"ok":true}}'
      printf '%s\n' '{"jsonrpc":"2.0","method":"usage/changed","params":{"window":{"usedPercent":100,"resetsAtMs":__WINDOW_RESET__},"weekly":{"usedPercent":10,"resetsAtMs":__WEEKLY_RESET__},"tier":"pro"}}' ;;
    *'"id":4'*) printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"usage":{"window":{"usedPercent":100,"resetsAtMs":__WINDOW_RESET__},"weekly":{"usedPercent":10,"resetsAtMs":__WEEKLY_RESET__}}}}' ;;
  esac
done
"#
        .replace("__WINDOW_RESET__", &window_reset_ms.to_string())
        .replace("__WEEKLY_RESET__", &weekly_reset_ms.to_string());
        fs::write(path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn disabled_agents_skip_automatic_routing_replicate_and_never_refuse_a_person() {
        let (_guard, temp) = crate::test_env::EnvGuard::temp_state_home();
        let work_home = temp.path().join("work");
        let spare_home = temp.path().join("spare");
        fs::create_dir(&work_home).unwrap();
        fs::create_dir(&spare_home).unwrap();
        let provider = AccountProvider::named("codex");
        let cfg = codex_cfg(&[("work", &work_home), ("spare", &spare_home)]);
        set_account_status(&cfg, &provider, "work", AccountStatus::Active, "probe").unwrap();
        set_account_status(&cfg, &provider, "spare", AccountStatus::Active, "probe").unwrap();

        let (changed, _) = change_account_disabled_agents(
            &cfg,
            &provider,
            "work",
            &["Worker".to_string(), "global:worker".to_string()],
            Some(500),
            false,
        )
        .unwrap();
        assert!(changed);

        // an older peer sending a global pause/unpause with disabled_agents_at_ms = 0
        // must not wipe per-agent disables.
        merge_pause_decisions(
            &cfg,
            vec![PauseDecision {
                provider: "codex".to_string(),
                account: "work".to_string(),
                paused: false,
                at_ms: 900,
                local: false,
                disabled_agents: Vec::new(),
                disabled_agents_at_ms: 0,
            }],
        )
        .unwrap();
        let views =
            account_status_views(account_statuses(&cfg, &provider, Some("work")).unwrap()).unwrap();
        assert_eq!(views[0].disabled_agents, vec!["worker".to_string()]);

        // automatic routing for worker skips `work` and chooses `spare`.
        let worker_req = LaunchAccountRequest {
            selector: Some("work".into()),
            strategy: Some(AccountRoutingStrategy::PreferredThenFallback),
            pool: vec!["work".into(), "spare".into()],
            agent: Some("global:worker".into()),
            ..Default::default()
        };
        let picked = resolve_launch_account(
            &cfg,
            &provider,
            None,
            &BTreeMap::new(),
            &worker_req,
            false,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(picked.metadata.name.as_deref(), Some("spare"));

        // automatic routing for lead still uses `work`.
        let lead_req = LaunchAccountRequest {
            agent: Some("lead".into()),
            ..worker_req.clone()
        };
        let picked_lead = resolve_launch_account(
            &cfg,
            &provider,
            None,
            &BTreeMap::new(),
            &lead_req,
            false,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(picked_lead.metadata.name.as_deref(), Some("work"));

        // disabling the entire pool for worker refuses automatic launches...
        change_account_disabled_agents(
            &cfg,
            &provider,
            "spare",
            &["worker".to_string()],
            Some(600),
            false,
        )
        .unwrap();
        let err = resolve_launch_account(
            &cfg,
            &provider,
            None,
            &BTreeMap::new(),
            &worker_req,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("disabled for agent"),
            "unexpected error: {err:#}"
        );

        // ...but a person launch (allow_paused = true) is never refused.
        let person = resolve_launch_account(
            &cfg,
            &provider,
            None,
            &BTreeMap::new(),
            &worker_req,
            false,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(person.metadata.name.is_some());
    }
}
