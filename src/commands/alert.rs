use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::federated::DaemonClient;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertTier {
    Subtle,
    Strong,
}

/// How bad the thing is, and therefore who acts. Deliberately a different axis
/// from [`AlertTier`], which only picks a rendering channel: an alert can be
/// loud and unimportant (a build finished) or quiet and serious (a lane that is
/// known to be chatty). Policy matches on this; the app still renders on tier.
///
/// Ordered, because the interesting questions are thresholds: what forwards to
/// the coordinator, what a batch collects, what dispatches immediately.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    /// A thing happened and it is fine. Recorded, never acted on.
    Info,
    /// Something is wrong and an agent should look. Collected into a batch.
    Warn,
    /// Production is down or the owner must act now. Handed off immediately.
    Critical,
}

/// falls back to legacy tier name for pre-severity stored items
pub fn stored_severity_name(raw: Option<&str>) -> Option<&str> {
    match raw {
        Some("strong") => Some("warn"),
        Some("subtle") => Some("info"),
        other => other,
    }
}

impl AlertSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            AlertSeverity::Info => "info",
            AlertSeverity::Warn => "warn",
            AlertSeverity::Critical => "critical",
        }
    }

    /// default severity inferred from loudness tier when caller omitted severity
    pub fn derived_from_tier(tier: AlertTier) -> Self {
        match tier {
            AlertTier::Strong => AlertSeverity::Warn,
            AlertTier::Subtle => AlertSeverity::Info,
        }
    }

    /// strict parse so unknown config rules fail instead of silently becoming `info`
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "info" => Ok(AlertSeverity::Info),
            "warn" => Ok(AlertSeverity::Warn),
            "critical" => Ok(AlertSeverity::Critical),
            other => anyhow::bail!("unknown alert severity `{other}` (info, warn, critical)"),
        }
    }

    pub fn default_tier(self) -> AlertTier {
        match self {
            AlertSeverity::Info => AlertTier::Subtle,
            AlertSeverity::Warn | AlertSeverity::Critical => AlertTier::Strong,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRequest {
    /// require a durable coordinator receipt, including for info alerts
    #[serde(default)]
    pub require_coordinator: bool,
    pub title: String,
    pub message: String,
    pub tier: AlertTier,
    /// `TM_SESSION` id for notification deep-linking (`None` outside a wrapped session)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// origin-resolved session label preserved across federation
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    /// origin machine label preserved when rendered on the coordinator
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// `scope::resolve` lane name used for owner routing, stamped at origin
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<AlertSeverity>,
    /// external reference (e.g. CI run URL); excluded from `content_digest`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

impl AlertRequest {
    pub fn severity(&self) -> AlertSeverity {
        self.severity
            .unwrap_or_else(|| AlertSeverity::derived_from_tier(self.tier))
    }

    /// true for warn+ alerts that should be batched or escalated; info is recorded only
    pub fn wants_triage(&self) -> bool {
        self.severity() >= AlertSeverity::Warn
    }

    /// dedupe digest over message and origin, excluding tier and reference
    pub(crate) fn content_digest(&self) -> String {
        let mut hasher = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        for part in [
            self.title.trim(),
            self.message.trim(),
            self.session_id.as_deref().unwrap_or_default(),
            self.machine.as_deref().unwrap_or_default(),
        ] {
            hasher.update(part.as_bytes());
            hasher.update(&[0u8]);
        }
        crate::crypto::hex(hasher.finish().as_ref())
    }

    /// formatted session and machine origin, or None when anonymous
    pub(crate) fn origin(&self) -> Option<String> {
        let session = match (self.session_label.as_deref(), self.session_id.as_deref()) {
            (Some(label), Some(id)) if label != id => Some(format!("{label} ({id})")),
            (Some(label), _) => Some(label.to_string()),
            (None, Some(id)) => Some(id.to_string()),
            (None, None) => None,
        };
        match (session, self.machine.as_deref()) {
            (Some(session), Some(machine)) => Some(format!("{session} on {machine}")),
            (Some(session), None) => Some(session),
            (None, Some(machine)) => Some(machine.to_string()),
            (None, None) => None,
        }
    }
}

/// populates unset origin fields from this machine's session and scope state
pub(crate) fn stamp_origin(request: &mut AlertRequest) {
    if request.session_id.is_none() {
        request.session_id = crate::authorization::current_session();
    }
    if request.session_label.is_none() {
        request.session_label = request
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .and_then(|id| crate::session::load_record(id).ok())
            .and_then(|mut record| {
                crate::session::enrich_derived_from_events(&mut record);
                record.title.or(record.slug)
            });
    }
    if request.machine.is_none() {
        request.machine = crate::machine::Machine::load_or_init()
            .map(|machine| machine.current_label())
            .ok();
    }
    if request.project.is_none() {
        request.project = request
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .and_then(|id| crate::session::load_record(id).ok())
            .map(|record| crate::scope::resolve(crate::session::config_resolution_cwd(&record)))
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|cwd| crate::scope::resolve(&cwd))
            })
            .filter(|scope| !scope.is_empty());
    }
}

/// resolved recipient and routing reason
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AlertRoute {
    /// session ref to deliver the alert to
    pub session_id: String,
    /// policy or ownership decision that selected the recipient
    pub reason: String,
}

/// triage disposition reported by the daemon, separate from app listener render state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlertHandling {
    /// stored in inbox without scheduling an agent hand-off
    Recorded,
    /// async hand-off started; final arrival is written to inbox `escalated_ok`
    Dispatching,
    /// deduplicated against an identical alert inside the window
    SuppressedDuplicate,
    /// stored in inbox, but spawn budget suppressed launching a worker
    SuppressedRateCap,
}

impl AlertHandling {
    pub fn as_str(self) -> &'static str {
        match self {
            AlertHandling::Recorded => "recorded",
            AlertHandling::Dispatching => "dispatching",
            AlertHandling::SuppressedDuplicate => "suppressed_duplicate",
            AlertHandling::SuppressedRateCap => "suppressed_rate_cap",
        }
    }

    /// true when `--require handled` considers this alert owned
    pub fn has_an_owner(self) -> bool {
        matches!(
            self,
            AlertHandling::Dispatching | AlertHandling::SuppressedDuplicate
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertResponse {
    /// true when the coordinator durably accepted this alert, independent of app listeners
    #[serde(default)]
    pub coordinator_accepted: bool,
    pub delivered: bool,
    pub listeners: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// local callers must also stay quiet when the daemon suppressed this alert
    #[serde(default)]
    pub suppressed: bool,
    /// inbox policy silenced pings; local callers must also suppress sound/notifications
    #[serde(default)]
    pub silent: bool,
    /// triage disposition; omitted by older daemons without batching/spawn
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handling: Option<AlertHandling>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

pub struct AlertOutcome {
    pub coordinator_accepted: bool,
    pub listeners: usize,
    pub notified: bool,
    pub sound: bool,
    pub error: Option<String>,
    pub suppressed: bool,
    /// None when daemon was unreachable (distinct from Recorded)
    pub handling: Option<AlertHandling>,
    pub item_id: Option<String>,
}

static ALERT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn pending_dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("alerts/pending"))
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MachineAlertPolicy {
    #[serde(default)]
    routes: Vec<MachineAlertRule>,
    #[serde(default)]
    idle_excluded_machines: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct MachineAlertRule {
    pattern: String,
    session: String,
}

impl MachineAlertPolicy {
    pub(crate) fn recipient(&self, request: &AlertRequest) -> Result<AlertRoute> {
        self.recipient_for(&request.title, &request.message)
    }

    pub(crate) fn recipient_for(&self, title: &str, message: &str) -> Result<AlertRoute> {
        let text = format!("{title}\n{message}");
        for rule in &self.routes {
            let pattern =
                regex::Regex::new(&rule.pattern).context("invalid machine alert pattern")?;
            if pattern.is_match(&text) {
                anyhow::ensure!(
                    !rule.session.trim().is_empty(),
                    "empty machine alert recipient"
                );
                return Ok(AlertRoute {
                    session_id: rule.session.clone(),
                    reason: "machine_alert_policy".into(),
                });
            }
        }
        anyhow::bail!("no configured machine alert recipient")
    }

    pub(crate) fn excludes_idle(&self, id: &str, label: &str) -> bool {
        self.idle_excluded_machines
            .iter()
            .any(|name| name.eq_ignore_ascii_case(id) || name.eq_ignore_ascii_case(label))
    }
}

pub(crate) fn machine_alert_policy() -> Result<MachineAlertPolicy> {
    // synced config from context repo
    let path = crate::paths::config_file("machine-alerts.yaml")?;
    serde_yaml::from_slice(&fs::read(&path).with_context(|| format!("read {}", path.display()))?)
        .context("decode machine alert policy")
}

#[cfg(test)]
pub(crate) const TEST_MACHINE_ALERTS: &str = r#"{"routes": [
    {"pattern": "(?i)^git (packs over trigger|loose objects over alert level|maintenance missed runs) in ", "session": "fleet-sync"},
    {"pattern": "(?i)\\bdisk\\b", "session": "disk"},
    {"pattern": "(?s).*", "session": "load-monitor"}]}"#;

#[cfg(test)]
pub(crate) fn install_test_machine_alerts() {
    let path = crate::paths::config_file("machine-alerts.yaml").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, TEST_MACHINE_ALERTS).unwrap();
}

pub(crate) fn machine_agent_mail_body(request: &AlertRequest) -> String {
    let machine = request.machine.as_deref().unwrap_or("?");
    format!("[{} on {machine}] {}", request.title, request.message)
}

/// routes machine housekeeping via machine-alerts.yaml instead of project owners
pub(crate) fn mail_machine_agent(request: &AlertRequest, source: &str) -> Result<String> {
    mail_machine_agent_keyed(request, source, None)
}

pub(crate) fn mail_machine_agent_keyed(
    request: &AlertRequest,
    source: &str,
    client_message_id: Option<&str>,
) -> Result<String> {
    let route = machine_alert_policy()?.recipient(request)?;
    let recipient = super::handoff::resolve_recipient(&route.session_id)?;
    super::handoff::deliver_handoff_mail(
        &recipient,
        source,
        &machine_agent_mail_body(request),
        client_message_id,
    )?;
    Ok(recipient.id)
}

/// `tm app alert --agents`: mails recipients in `~/.team-machine/config/machine-alerts.yaml`
pub fn run_for_agents(mut request: AlertRequest, json: bool) -> Result<i32> {
    stamp_origin(&mut request);
    match mail_machine_agent(&request, "tm app alert --agents") {
        Ok(session_id) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "delivered": true, "recipient": session_id })
                );
            } else {
                println!("mailed {session_id}");
            }
            Ok(0)
        }
        Err(error) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "delivered": false, "error": error.to_string() })
                );
            } else {
                eprintln!("tm app alert --agents: {error:#}");
            }
            // record once without retrying so agents mail cannot double-deliver
            match record_agents_failure(&request, &format!("{error:#}")) {
                Ok(path) => {
                    crate::tm_eprintln!("recorded undelivered agents alert: {}", path.display())
                }
                Err(record_error) => crate::tm_eprintln!(
                    "could not record undelivered agents alert: {record_error:#}"
                ),
            }
            Ok(1)
        }
    }
}

pub(crate) fn queue_for_coordinator(request: &AlertRequest) -> Result<String> {
    let dir = pending_dir()?;
    queue_for_coordinator_in(&dir, request)
}

/// queued coordinator alert with durable attempt counter across reconnects
#[derive(Serialize, Deserialize)]
struct PendingEnvelope {
    #[serde(flatten)]
    request: AlertRequest,
    #[serde(default)]
    attempts: u32,
}

fn queue_for_coordinator_in(dir: &Path, request: &AlertRequest) -> Result<String> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let id = format!(
        "{}-{}-{}",
        crate::session::now_ms(),
        std::process::id(),
        ALERT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir.join(format!("{id}.json"));
    let staged = dir.join(format!(".{id}.tmp"));
    let bytes = serde_json::to_vec(&PendingEnvelope {
        request: request.clone(),
        attempts: 0,
    })?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&staged, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(id)
}

pub(crate) struct PendingAlert {
    pub id: String,
    pub request: AlertRequest,
    pub attempts: u32,
}

pub(crate) fn pending_for_coordinator() -> Result<Vec<PendingAlert>> {
    let dir = pending_dir()?;
    pending_for_coordinator_in(&dir)
}

fn pending_for_coordinator_in(dir: &Path) -> Result<Vec<PendingAlert>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    let mut paths = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .context("pending alert filename is not valid UTF-8")?
                .to_string();
            let envelope: PendingEnvelope = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("decode {}", path.display()))?;
            Ok(PendingAlert {
                id,
                request: envelope.request,
                attempts: envelope.attempts,
            })
        })
        .collect()
}

pub(crate) fn record_coordinator_attempt(id: &str) -> Result<u32> {
    record_coordinator_attempt_in(&pending_dir()?, id)
}

fn record_coordinator_attempt_in(dir: &Path, id: &str) -> Result<u32> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-') {
        anyhow::bail!("invalid pending alert id");
    }
    let path = dir.join(format!("{id}.json"));
    let mut envelope: PendingEnvelope = serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("decode {}", path.display()))?;
    envelope.attempts += 1;
    let staged = dir.join(format!(".{id}.attempt.tmp"));
    let bytes = serde_json::to_vec(&envelope)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&staged, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(envelope.attempts)
}

pub(crate) fn acknowledge_coordinator_delivery(id: &str) -> Result<()> {
    let pending = pending_dir()?;
    let delivered = crate::paths::state_dir()?.join("alerts/delivered");
    fs::create_dir_all(&delivered)?;
    let source = pending.join(format!("{id}.json"));
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-') {
        anyhow::bail!("invalid pending alert id");
    }
    fs::rename(&source, delivered.join(format!("{id}.json")))?;
    File::open(&delivered)?.sync_all()?;
    File::open(&pending)?.sync_all()?;
    Ok(())
}

fn acknowledge_coordinator_delivery_in(dir: &Path, id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-') {
        anyhow::bail!("invalid pending alert id");
    }
    let path = dir.join(format!("{id}.json"));
    fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(crate) const MAX_COORDINATOR_ATTEMPTS: u32 = 5;

/// moves an exhausted alert to a durable marker for inspection instead of deleting it
pub(crate) fn abandon_coordinator_delivery(id: &str, request: &AlertRequest) -> Result<PathBuf> {
    let state_dir = crate::paths::state_dir()?;
    abandon_coordinator_delivery_in(
        &pending_dir()?,
        &state_dir.join("alerts/undelivered"),
        id,
        request,
    )
}

fn abandon_coordinator_delivery_in(
    pending: &Path,
    undelivered: &Path,
    id: &str,
    request: &AlertRequest,
) -> Result<PathBuf> {
    fs::create_dir_all(undelivered).with_context(|| format!("create {}", undelivered.display()))?;
    let path = undelivered.join(format!("{id}.json"));
    let staged = undelivered.join(format!(".{id}.tmp"));
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "alertId": id,
        "attempts": MAX_COORDINATOR_ATTEMPTS,
        "abandonedAtMs": crate::session::now_ms(),
        "request": request,
    }))?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&staged, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(undelivered)?.sync_all()?;
    acknowledge_coordinator_delivery_in(pending, id)?;
    Ok(path)
}

/// writes an undelivered agents-only alert once; never retried or put in human inbox
pub(crate) fn record_agents_failure(request: &AlertRequest, error: &str) -> Result<PathBuf> {
    let state_dir = crate::paths::state_dir()?;
    record_agents_failure_in(&state_dir.join("alerts/undelivered"), request, error)
}

fn record_agents_failure_in(dir: &Path, request: &AlertRequest, error: &str) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let now_ms = crate::session::now_ms();
    let id = format!(
        "{}-{}-{}",
        now_ms,
        std::process::id(),
        ALERT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir.join(format!("{id}.json"));
    let staged = dir.join(format!(".{id}.tmp"));
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "alertId": id,
        "attempts": 1,
        "abandonedAtMs": now_ms,
        "source": "tm app alert --agents",
        "request": request,
        "error": error,
    }))?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&staged, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(path)
}

/// broadcasts to daemon before local sound/notification so daemon dedupe applies first
pub fn deliver(request: &mut AlertRequest, local: bool) -> AlertOutcome {
    stamp_origin(request);
    let broadcast = DaemonClient::load().and_then(|client| {
        client.post_json_with_timeout::<_, AlertResponse>(
            "/api/alerts",
            &*request,
            std::time::Duration::from_secs(15),
        )
    });

    // render when daemon is unreachable since dedupe state cannot be consulted
    if broadcast.as_ref().is_ok_and(|response| response.suppressed) {
        let response = broadcast.as_ref().ok();
        return AlertOutcome {
            coordinator_accepted: response.is_some_and(|response| response.coordinator_accepted),
            listeners: 0,
            notified: false,
            sound: false,
            error: None,
            suppressed: true,
            handling: response
                .and_then(|response| response.handling)
                .or(Some(AlertHandling::SuppressedDuplicate)),
            item_id: response.and_then(|response| response.item_id.clone()),
        };
    }

    let listeners = match &broadcast {
        Ok(response) if response.delivered => response.listeners,
        _ => 0,
    };
    let mut error = match &broadcast {
        Ok(response) => response.warning.clone(),
        Err(error) => Some(format!("{error:#}")),
    };

    let silent = broadcast.as_ref().is_ok_and(|response| response.silent);
    let (sound, mut notified) = if local && !silent {
        let local_delivery = deliver_on_this_machine(request);
        (local_delivery.sound, local_delivery.notification)
    } else {
        (false, false)
    };

    // persist locally by severity (not tier) so warn+ alerts forward to coordinator on reconnect
    if (request.wants_triage() || request.require_coordinator) && broadcast.is_err() {
        let queue_error = match crate::federation::Network::load() {
            Ok(Some(_)) => queue_for_coordinator(request).err(),
            Ok(None) => None,
            Err(error) => Some(error.context("load participant network for coordinator alert")),
        };
        if let Some(queue_error) = queue_error {
            let queue_error = format!("queue alert for coordinator: {queue_error:#}");
            error = Some(match error {
                Some(error) => format!("{error}; {queue_error}"),
                None => queue_error,
            });
        }
    }

    // escalate sound-only subtle alerts to a persistent notification when no app is listening
    if local && !silent && !notified && listeners == 0 && show_desktop_notification(request) {
        notified = true;
    }

    AlertOutcome {
        coordinator_accepted: broadcast
            .as_ref()
            .is_ok_and(|response| response.coordinator_accepted),
        listeners,
        notified,
        sound,
        error,
        suppressed: false,
        handling: match &broadcast {
            Ok(response) => response.handling.or(Some(AlertHandling::Recorded)),
            Err(_) => None,
        },
        item_id: broadcast
            .as_ref()
            .ok()
            .and_then(|response| response.item_id.clone()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalDelivery {
    pub sound: bool,
    pub notification: bool,
}

pub(crate) fn deliver_on_this_machine(request: &AlertRequest) -> LocalDelivery {
    let sound = play_sound(request.tier);
    let notification = if request.tier == AlertTier::Strong {
        show_desktop_notification(request)
    } else {
        false
    };
    LocalDelivery {
        sound,
        notification,
    }
}

pub fn run(
    mut request: AlertRequest,
    local: bool,
    json: bool,
    require_handled: bool,
) -> Result<i32> {
    let severity = request.severity();
    let require_coordinator = request.require_coordinator;
    let AlertOutcome {
        coordinator_accepted,
        listeners,
        notified,
        sound,
        error: broadcast_error,
        suppressed,
        handling,
        item_id,
    } = deliver(&mut request, local);

    let unhandled = require_handled && !handling.is_some_and(AlertHandling::has_an_owner);
    let unaccepted = require_coordinator && !coordinator_accepted;

    // suppression is successful only if the requested acceptance was confirmed.
    if suppressed {
        if json {
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({
                    "coordinator_accepted": coordinator_accepted,
                    "delivered": false,
                    "listeners": 0,
                    "local": local,
                    "notified": false,
                    "sound": false,
                    "warning": null,
                    "suppressed": true,
                    "severity": severity.as_str(),
                    "handling": handling.map(AlertHandling::as_str),
                    "item_id": item_id,
                }))?
            );
        } else {
            crate::tm_println!(
                "identical alert already delivered recently; suppressed this repeat"
            );
        }
        return Ok(i32::from(unaccepted));
    }

    // --require handled replaces the no-listener failure for headless callers (`--no-local`)
    let reached_nobody = !coordinator_accepted && listeners == 0 && !local && !require_handled;

    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "coordinator_accepted": coordinator_accepted,
                "delivered": listeners > 0,
                "listeners": listeners,
                "local": local,
                "notified": notified,
                "sound": sound,
                "warning": broadcast_error,
                "suppressed": false,
                "severity": severity.as_str(),
                "handling": handling.map(AlertHandling::as_str),
                "item_id": item_id,
            }))?
        );
    } else if coordinator_accepted {
        crate::tm_println!("coordinator accepted this alert");
    } else if listeners > 0 {
        crate::tm_println!(
            "{} alert sent to {} connected app{}",
            tier_name(request.tier),
            listeners,
            if listeners == 1 { "" } else { "s" }
        );
    } else if let Some(error) = &broadcast_error {
        crate::tm_eprintln!("no app received this alert: {error}");
    } else {
        crate::tm_eprintln!("no app received this alert: 0 connected apps");
    }

    if unaccepted {
        crate::tm_eprintln!("coordinator did not accept the alert (--require accepted)");
        return Ok(1);
    }
    if reached_nobody {
        crate::tm_eprintln!("alert reached nobody (--no-local with no connected app)");
        return Ok(1);
    }
    if listeners == 0 && local && !json {
        let channel_desc = match (notified, sound) {
            (true, true) => "notification and sound",
            (true, false) => "notification",
            (false, true) => "sound",
            (false, false) => "channel",
        };
        crate::tm_eprintln!("fell back to a local {channel_desc} on this machine");
    }
    if unhandled {
        if !json {
            crate::tm_eprintln!(
                "nothing is scheduled to act on this alert ({})",
                match handling {
                    Some(handling) => handling.as_str(),
                    None => "the daemon did not answer",
                }
            );
        }
        return Ok(1);
    }
    Ok(0)
}

fn tier_name(tier: AlertTier) -> &'static str {
    match tier {
        AlertTier::Subtle => "subtle",
        AlertTier::Strong => "strong",
    }
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn play_sound(tier: AlertTier) -> bool {
    if command_succeeds("hey-listen", &["sound", "in"]) {
        return true;
    }

    #[cfg(target_os = "macos")]
    {
        let sound = match tier {
            AlertTier::Subtle => "/System/Library/Sounds/Tink.aiff",
            AlertTier::Strong => "/System/Library/Sounds/Glass.aiff",
        };
        if command_succeeds("afplay", &[sound]) {
            return true;
        }
    }

    #[cfg(not(target_os = "macos"))]
    let _ = tier;

    #[cfg(target_os = "linux")]
    if command_succeeds("canberra-gtk-play", &["-i", "message-new-instant"]) {
        return true;
    }

    eprint!("\x07");
    true
}

/// puts origin in the subtitle slot so truncated bodies keep sender context
fn show_desktop_notification(request: &AlertRequest) -> bool {
    let origin = request.origin();

    #[cfg(target_os = "macos")]
    {
        let subtitle = origin
            .as_deref()
            .map(|origin| format!(" subtitle \"{}\"", escape_applescript(origin)))
            .unwrap_or_default();
        let script = format!(
            "display notification \"{}\" with title \"{}\"{subtitle}",
            escape_applescript(&request.message),
            escape_applescript(&request.title)
        );
        command_succeeds("osascript", &["-e", &script])
    }

    #[cfg(target_os = "linux")]
    {
        let body = match origin.as_deref() {
            Some(origin) => format!("{}\n{origin}", request.message),
            None => request.message.clone(),
        };
        command_succeeds("notify-send", &[&request.title, &body])
    }

    #[cfg(target_os = "windows")]
    {
        let _ = origin;
        false
    }
}

#[cfg(target_os = "macos")]
fn escape_applescript(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn probe_alert() -> AlertRequest {
        AlertRequest {
            require_coordinator: false,
            title: "prod-minute-smoke failed".into(),
            message: "Production probe exited 1: /zero-http/pull returned 404".into(),
            tier: AlertTier::Strong,
            severity: None,
            reference: None,
            session_id: Some("p12113".into()),
            session_label: Some("cloud-pull-fix".into()),
            machine: Some("alpha-24".into()),
            project: Some("soot".into()),
        }
    }

    #[test]
    fn alert_delivery_preserves_durable_receipts_and_owner_routing() {
        {
            let state = tempfile::tempdir().unwrap();
            let pending = state.path().join("pending");
            queue_for_coordinator_in(&pending, &probe_alert()).unwrap();
            let id = pending_for_coordinator_in(&pending).unwrap()[0].id.clone();

            assert_eq!(pending_for_coordinator_in(&pending).unwrap()[0].attempts, 0);

            for expected in 1..=MAX_COORDINATOR_ATTEMPTS {
                assert_eq!(
                    record_coordinator_attempt_in(&pending, &id).unwrap(),
                    expected
                );
                assert_eq!(
                    pending_for_coordinator_in(&pending).unwrap()[0].attempts,
                    expected
                );
            }

            let exhausted = &pending_for_coordinator_in(&pending).unwrap()[0];
            assert_eq!(exhausted.attempts, MAX_COORDINATOR_ATTEMPTS);
            assert_eq!(exhausted.request, probe_alert());
            assert!(record_coordinator_attempt_in(&pending, "../escape").is_err());
        }

        {
            let state = tempfile::tempdir().unwrap();
            let pending = state.path().join("pending");
            let undelivered = state.path().join("undelivered");
            let request = probe_alert();

            queue_for_coordinator_in(&pending, &request).unwrap();
            let queued = pending_for_coordinator_in(&pending).unwrap();
            assert_eq!(queued.len(), 1);

            let marker =
                abandon_coordinator_delivery_in(&pending, &undelivered, &queued[0].id, &request)
                    .unwrap();

            assert!(pending_for_coordinator_in(&pending).unwrap().is_empty());
            let kept: serde_json::Value =
                serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(kept["attempts"], MAX_COORDINATOR_ATTEMPTS);
            assert_eq!(kept["request"]["machine"], "alpha-24");
            assert_eq!(
                fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        {
            let (_guard, _temp) = crate::test_env::EnvGuard::temp_state_home();
            install_test_machine_alerts();
            for id in ["disk", "load-monitor", "coordinator"] {
                let record: crate::session::SessionRecord =
                    serde_json::from_value(serde_json::json!({
                        "id": id, "pid": 0, "command": ["sh"], "cwd": "/tmp",
                        "scope": "machine-team", "started_at_ms": 1000,
                    }))
                    .unwrap();
                crate::session::write_record(&record).unwrap();
            }
            let mut request = probe_alert();
            request.title = "primary-128 disk pressure".into();
            request.message = "49.4GiB free".into();
            request.project = Some("team-machine".into());
            assert_eq!(run_for_agents(request.clone(), true).unwrap(), 0);
            request.title = "Idle fleet Mac: primary-64".into();
            request.message = "90% idle".into();
            assert_eq!(
                mail_machine_agent(&request, "load-governor").unwrap(),
                "load-monitor"
            );
            for (id, sender) in [
                ("disk", "tm app alert --agents"),
                ("load-monitor", "load-governor"),
            ] {
                let mail = crate::mailbox::read_all("machine-team", id).unwrap();
                assert_eq!(mail.len(), 1);
                assert_eq!(mail[0].from, sender);
            }
            assert!(
                crate::mailbox::read_all("machine-team", "coordinator")
                    .unwrap()
                    .is_empty()
            );
            assert!(crate::inbox::list().is_empty());
        }
    }
}
