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

/// The severity name to read a STORED item by.
///
/// Items written before severities existed carry the TIER name, and an
/// unescalated one would match no rule and become silently unbatched, which is
/// a one-time repeat of the exact bug this feature exists to fix.
///
/// Deliberately the opposite of what config does with the same two names. A
/// config rule is text a human wrote and can fix once, so rejecting it names
/// the replacement and is a service. A stored item is data nobody can go back
/// and rewrite, so refusing to read it just loses the alert.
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

    /// What a caller that named no severity meant, read from the loudness it
    /// did name. `--strong` has been what real failures use, so it maps to the
    /// level that gets triaged; a bare alert is the chatter level.
    ///
    /// This is what makes every existing caller keep working, in both
    /// directions across a version skew: an old CLI posts no severity and the
    /// daemon derives one, a new CLI posts one and an old daemon ignores it.
    pub fn derived_from_tier(tier: AlertTier) -> Self {
        match tier {
            AlertTier::Strong => AlertSeverity::Warn,
            AlertTier::Subtle => AlertSeverity::Info,
        }
    }

    /// Strict parse. Anything unrecognised is an error rather than a silent
    /// fall back to a default, because a typo in a config rule that quietly
    /// becomes `info` is how a lane stops triaging without anyone noticing.
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "info" => Ok(AlertSeverity::Info),
            "warn" => Ok(AlertSeverity::Warn),
            "critical" => Ok(AlertSeverity::Critical),
            other => anyhow::bail!("unknown alert severity `{other}` (info, warn, critical)"),
        }
    }

    /// The loudness a severity implies when the caller did not name one.
    pub fn default_tier(self) -> AlertTier {
        match self {
            AlertSeverity::Info => AlertTier::Subtle,
            AlertSeverity::Warn | AlertSeverity::Critical => AlertTier::Strong,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRequest {
    /// require a durable coordinator receipt, including for informational alerts.
    #[serde(default)]
    pub require_coordinator: bool,
    pub title: String,
    pub message: String,
    pub tier: AlertTier,
    /// The session that raised the alert, captured from `TM_SESSION`.
    /// Lets the app tell WHICH session sent it and deep-link the notification
    /// tap straight into that session's chat. `None` when raised outside a
    /// wrapped session (a bare shell).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Human-friendly name for that session (derived title or slug), resolved
    /// where the session record actually lives. A federated alert carries it
    /// across, so the coordinator can name the origin without a second lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    /// Label of the machine the alert was raised on. Stamped at the origin, so
    /// a coordinator rendering a participant's alert still says alpha-24 rather
    /// than its own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The lane this alert belongs to, as a scope name (`team-machine`, `soot`).
    /// This is what the alert is ADDRESSED by: the daemon resolves the live
    /// manager of this lane and delivers there, instead of every alert landing
    /// on the coordinator regardless of who owns the work. Stamped at the
    /// origin like the other attribution, because the raising session's record
    /// and the supervised service's checkout both live on that machine.
    ///
    /// Deliberately the same `scope::resolve` name a session record stores, so
    /// the addressing key and the routing key are one value rather than two
    /// that can disagree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// How bad this is, and therefore who acts. Absent means the caller named
    /// no severity, and [`AlertRequest::severity`] derives one from the tier,
    /// which is what keeps every pre-severity caller working unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<AlertSeverity>,
    /// Where to read more: a CI run URL, a standing incident issue. Carried so
    /// whoever triages this lands on the existing record instead of rebuilding
    /// it. Excluded from the content digest, because two failures of the same
    /// thing from different runs are the same alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

impl AlertRequest {
    /// The severity the caller stated, or the one their tier implies.
    pub fn severity(&self) -> AlertSeverity {
        self.severity
            .unwrap_or_else(|| AlertSeverity::derived_from_tier(self.tier))
    }

    /// Whether this is worth an agent's time at all. The threshold for
    /// forwarding to the coordinator, for entering a batch, and for counting
    /// toward a storm. `info` is recorded and nothing else.
    pub fn wants_triage(&self) -> bool {
        self.severity() >= AlertSeverity::Warn
    }

    /// What makes two alerts "the same alert" for dedupe: identical text from
    /// an identical origin. Deliberately excludes tier, so a repeat cannot
    /// escape suppression by changing loudness, and is computed before the
    /// suppressed-count suffix is added to a display copy.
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

    /// "cloud-pull-fix (p12113) on alpha-24" — whatever of the origin is known.
    /// `None` only when nothing at all identifies the sender.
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

/// Fill in who is raising this alert, at the point where that is knowable: the
/// session record and the machine identity live on the origin machine, not on
/// whichever machine ends up rendering the notification. Only fills empty
/// fields, so an explicit caller value and an already-stamped federated alert
/// both survive untouched.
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
        // A session alert belongs to the lane that session is working in. A
        // bare-shell alert belongs to the lane its cwd is in. Both read the
        // scope the same way a session record does, so an alert and the
        // manager who owns it agree on the name without a translation step.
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

/// Where an alert is addressed, and why it resolved there. The reason is
/// carried rather than recomputed so the daemon's log line and the supervisor's
/// both state the same routing decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AlertRoute {
    /// Session ref to deliver the alert to.
    pub session_id: String,
    /// machine policy or project ownership decision used to select the recipient.
    pub reason: String,
}

/// What became of this alert, as opposed to whether a screen lit up.
///
/// `delivered` and `listeners` answer "did a connected app render this", which
/// is a real question and the wrong one for a caller deciding whether the alert
/// has an owner. A production probe on a self-hosted runner at 04:00 gets
/// `delivered: false, listeners: 0` when everything is working exactly as
/// designed; what it needs to know is whether anything will look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlertHandling {
    /// In the inbox, and nothing is scheduled to act on it. The honest answer
    /// for an `info`, and the one a caller with a durable fallback of its own
    /// (a standing incident issue) should notice.
    Recorded,
    /// A hand-off to an agent was started for it, and had not finished when
    /// this was reported.
    ///
    /// The intent, deliberately, not the outcome. The hand-off runs after the
    /// response so an alert POST does not block on a send to a live session,
    /// and the callers here are CI scripts and watchers for which added
    /// latency is worse than a weaker word. Whether it ARRIVED lives on the
    /// inbox item as `escalated_ok`; anything that needs the outcome reads
    /// that, and nothing should infer it from this word.
    Dispatching,
    /// Identical content already reached the owner inside the dedupe window.
    SuppressedDuplicate,
    /// Recorded, but a spawn budget was already spent, so no worker was
    /// started. The record is never what a cap suppresses.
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

    /// Whether anything is scheduled to look at this. `--require handled` is
    /// what turns this into an exit code for callers that want one.
    pub fn has_an_owner(self) -> bool {
        matches!(
            self,
            AlertHandling::Dispatching | AlertHandling::SuppressedDuplicate
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertResponse {
    /// the coordinator durably accepted this alert, independent of app listeners.
    #[serde(default)]
    pub coordinator_accepted: bool,
    pub delivered: bool,
    pub listeners: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The daemon recognised this as an identical repeat inside the dedupe
    /// window and rendered nothing. The caller must not sound or notify
    /// locally either, or suppression would only move the noise one hop.
    #[serde(default)]
    pub suppressed: bool,
    /// The reader's inbox policy says this one does not ping: it is in the
    /// inbox and that is all it asked for. The caller must not sound or show a
    /// desktop notification either, or "silent" would only mean "silent on
    /// whichever machine happens not to be running the command".
    #[serde(default)]
    pub silent: bool,
    /// What became of the alert beyond whether an app rendered it. Absent from
    /// an older daemon's reply, which reads as `recorded`: that daemon has no
    /// batching and no spawn, so nothing was scheduled to act.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handling: Option<AlertHandling>,
    /// The inbox item this became, so a caller can quote it in its own durable
    /// record and a later reader can find the same row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

/// What actually happened when an alert was delivered (before any CLI
/// printing): how many connected apps took the broadcast, whether a local
/// system notification was posted, and any daemon-broadcast error.
pub struct AlertOutcome {
    pub coordinator_accepted: bool,
    pub listeners: usize,
    pub notified: bool,
    pub sound: bool,
    pub error: Option<String>,
    /// An identical alert was already delivered inside the dedupe window, so
    /// nothing was sounded, shown, or broadcast.
    pub suppressed: bool,
    /// What the daemon says will happen to this alert. `None` means nobody
    /// said: the daemon was unreachable, so the alert is not even recorded.
    /// That is strictly worse than `Recorded` and must not read as handled.
    pub handling: Option<AlertHandling>,
    /// The inbox item id, when the daemon reported one.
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
    // synced config: the context repository delivers the fleet's routes.
    let path = crate::paths::config_file("machine-alerts.yaml")?;
    serde_yaml::from_slice(&fs::read(&path).with_context(|| format!("read {}", path.display()))?)
        .context("decode machine alert policy")
}

/// the fleet's routes as a fixture; tests no longer read a checkout file.
#[cfg(test)]
pub(crate) const TEST_MACHINE_ALERTS: &str = r#"{"routes": [
    {"pattern": "(?i)^git (packs over trigger|loose objects over alert level|maintenance missed runs) in ", "session": "fleet-sync"},
    {"pattern": "(?i)\\bdisk\\b", "session": "disk"},
    {"pattern": "(?s).*", "session": "load-monitor"}]}"#;

/// installs the fixture routes in the current (temporary) state dir.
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

// machine housekeeping has its own configured owners; project routing can
// select unrelated workers or the coordinator and must never address it.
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

/// `tm app alert --agents`: machine housekeeping (disk, load, a stalled job) for the
/// agents that run the machine. recipients come from ~/.team-machine/config/machine-alerts.yaml,
/// through the same durable mailbox the daemon's own housekeeping uses.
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
            // a failed agents alert used to live only in the caller's captured
            // output, so a lost CI log left no invocation and no error behind.
            // record it beside the coordinator path's own undelivered markers.
            // recorded, never retried: replaying agents mail would double-deliver.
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

/// A queued alert as it sits on disk: the request plus how many times this
/// machine has tried to get it confirmed. The attempt count is durable rather
/// than in-memory because a federation reconnect builds fresh per-connection
/// state, and a counter that resets on reconnect bounds nothing — a flapping
/// link would retry forever, which is the behaviour being removed.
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
    /// Confirmed-delivery attempts already spent on this alert.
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

/// Record one more confirmed-delivery attempt against a queued alert and return
/// the new total. Durable, so the bound survives reconnects and daemon restarts.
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

/// How many times a participant will try to get one alert confirmed by the
/// coordinator before it gives up. An alert nobody can confirm is a broken
/// route, and re-sending it forever spends a coordinator turn per attempt
/// while telling the reader nothing new.
pub(crate) const MAX_COORDINATOR_ATTEMPTS: u32 = 5;

/// Stop trying to hand this alert to the coordinator. The content is kept in a
/// durable marker rather than deleted, so an alert that never reached anyone is
/// still inspectable afterwards, and the local machine says so once.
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

/// Durable record of an agents-only alert that never reached its lane owner.
///
/// `tm app alert --agents` mails through the local daemon, so a down daemon or an
/// unreachable owner fails the whole invocation. That failure used to live
/// only in the caller's captured output: on a CI runner whose log is discarded
/// or lost, the exit code, the signal, and stdout all vanish, and the next
/// investigator gets no invocation and no error. Recording the stamped request
/// and the error beside the coordinator path's own undelivered markers keeps
/// one directory where an alert that reached nobody stays inspectable.
/// Recorded, never retried: replaying agents mail would double-deliver, and
/// agents-only content must never fall back into the human inbox path.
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

/// Perform the alert side effects — local sound, daemon broadcast to connected
/// apps, and (for strong alerts or when no app is listening) a system
/// notification — WITHOUT any CLI printing. Shared by the `alert` command and
/// by in-process callers such as the session state ticker (a codex model
/// downgrade that slipped past prevention). The origin is stamped here, so no
/// caller has to remember to identify itself.
///
/// The daemon owns dedupe, so the broadcast goes first and the local sound and
/// notification follow its verdict. Doing the local half first would sound the
/// chime for every repeat and leave suppression covering only the app.
pub fn deliver(request: &mut AlertRequest, local: bool) -> AlertOutcome {
    stamp_origin(request);
    let broadcast = DaemonClient::load().and_then(|client| {
        client.post_json_with_timeout::<_, AlertResponse>(
            "/api/alerts",
            &*request,
            std::time::Duration::from_secs(15),
        )
    });

    // A duplicate is only known to be one when the daemon said so. An
    // unreachable daemon has no dedupe state to consult, and dropping the alert
    // on a guess is the failure that loses a real incident, so it renders.
    if broadcast.as_ref().is_ok_and(|response| response.suppressed) {
        let response = broadcast.as_ref().ok();
        return AlertOutcome {
            coordinator_accepted: response.is_some_and(|response| response.coordinator_accepted),
            listeners: 0,
            notified: false,
            sound: false,
            error: None,
            suppressed: true,
            // An older daemon reports the suppression without naming it.
            handling: response
                .and_then(|response| response.handling)
                .or(Some(AlertHandling::SuppressedDuplicate)),
            item_id: response.and_then(|response| response.item_id.clone()),
        };
    }

    // An unreachable daemon and a reachable one with no subscribers are the same
    // outcome for the human: no app showed the alert. Collapse both to zero so
    // the escalation and the exit code below read one number.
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

    // a participant daemon normally persists the alert in its HTTP handler.
    // if the daemon is unavailable, persist it here instead so the next
    // federation connection still carries the escalation to the coordinator.
    //
    // Keyed on SEVERITY, not tier. Severity decides who acts, so it decides
    // what has to reach the machine where acting happens. Keying this on
    // loudness meant `--severity warn --subtle` was collected into a batch on
    // the participant and never reached the coordinator that runs batches.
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

    // The whole point of an alert is that the owner learns about it. A subtle
    // alert is sound-only, so with no app listening it is a chime that vanishes
    // if the owner is away, so escalate to a notification, which persists in
    // Notification Center until read.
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
        // An older daemon has no batching and no spawn path, so a reply that
        // omits the field means nothing is scheduled to act on this. That is
        // exactly `Recorded`, and saying so is honest rather than optimistic.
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

/// deliver the sound and any persistent notification on this machine without
/// posting back through the local daemon.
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

    // `handling` answers "will anything look at this", which is a different
    // question from "did a screen light up" and the one a CI job is really
    // asking. Only `--require handled` turns it into an exit code; the default
    // exit code is unchanged, because flipping it would turn green jobs red
    // across every repository that already calls `tm app alert`.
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

    // Non-zero only when we *know* nobody could have received it: no app took the
    // broadcast and no local fallback ran. A played sound or posted notification
    // may still be missed, but the CLI cannot know that, so it does not claim to.
    //
    // `--require handled` replaces that test rather than adding to it. A CI
    // runner passes `--no-local`, so an alert that IS owned (batched, or handed
    // to a running agent) would still exit non-zero on "no app was listening" —
    // which is the exact reasoning that let a real outage read as a failed
    // alert. A caller that asked about ownership gets its answer, not this one.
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
    // `local` was implied here until `--require handled` let a `--no-local`
    // call reach this line, where claiming a local fallback would be false.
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

/// The origin rides in the notification's own subtitle slot rather than being
/// glued into the body, so the sender stays readable when the body is a
/// truncated stack trace.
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

            // a fresh queue starts with no budget spent
            assert_eq!(pending_for_coordinator_in(&pending).unwrap()[0].attempts, 0);

            // every attempt is readable by the NEXT reader, which is what a
            // federation reconnect is: brand-new in-memory state over the same
            // queue. An in-memory counter would report 0 here every time and the
            // retry would never terminate.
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

            // and the alert survives intact across all of it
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

            // the queue stops retrying...
            assert!(pending_for_coordinator_in(&pending).unwrap().is_empty());
            // ...but an alert that reached nobody is still readable afterwards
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
