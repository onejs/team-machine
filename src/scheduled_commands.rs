use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tm_policy::hooks::{Hook, HookEvent, HookOperation, HookOptions, ScheduleMessenger};

use crate::hooks::{HookEnvelope, events, runner};
use crate::scripts::standing;

const POLL_SECS: u64 = 60;
const TAIL_LINES: usize = 40;
const FAILURE_SIGNATURE_LINES: usize = 3;
const MAIL_FROM: &str = "scheduled-command";
pub(crate) const COMMAND_ID_ENV: &str = "TM_SCHEDULED_COMMAND_ID";
pub(crate) const MESSENGER_GRANT_ENV: &str = "TM_SCHEDULE_MESSENGER_GRANT";
pub(crate) const MESSENGER_GRANT_HEADER: &str = "x-team-machine-schedule-messenger";

#[derive(Clone)]
pub(crate) struct MessengerGrant {
    pub schedule: String,
    machine: String,
    target: ScheduleMessenger,
}

impl MessengerGrant {
    pub(crate) fn permits(&self, machine: &str, account: &str, channel: &str) -> bool {
        self.machine == machine
            && self.target.account == account
            && self
                .target
                .channels
                .iter()
                .any(|allowed| allowed == channel)
    }
}

static MESSENGER_GRANTS: LazyLock<Mutex<HashMap<String, MessengerGrant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) struct ActiveMessengerGrant(String);

impl ActiveMessengerGrant {
    pub(crate) fn token(&self) -> &str {
        &self.0
    }
}

impl Drop for ActiveMessengerGrant {
    fn drop(&mut self) {
        MESSENGER_GRANTS.lock().unwrap().remove(&self.0);
    }
}

pub(crate) fn messenger_execution_grant(
    schedule: &str,
    machine: &str,
    target: ScheduleMessenger,
) -> ActiveMessengerGrant {
    let token = crate::federation::random_hex(32);
    MESSENGER_GRANTS.lock().unwrap().insert(
        token.clone(),
        MessengerGrant {
            schedule: schedule.to_owned(),
            machine: machine.to_owned(),
            target,
        },
    );
    ActiveMessengerGrant(token)
}

pub(crate) fn messenger_grant(token: &str) -> Option<MessengerGrant> {
    MESSENGER_GRANTS.lock().unwrap().get(token).cloned()
}

pub(crate) struct ScheduleEntry {
    pub hook: Hook,
    pub base: PathBuf,
    pub(crate) key: String,
    global: bool,
}

impl ScheduleEntry {
    pub(crate) fn options(&self) -> &HookOptions {
        runner::options(&self.hook).expect("schedule entries have an executable operation")
    }
}

pub(crate) fn load_schedule(home: &Path) -> Result<Vec<ScheduleEntry>> {
    load_entries(home, false)
}

fn load_entries(home: &Path, standing: bool) -> Result<Vec<ScheduleEntry>> {
    let snapshot = crate::config_engine::runtime_global_snapshot()?;
    let mut entries: Vec<_> = snapshot
        .hooks
        .iter()
        .filter(|entry| {
            entry.value.event == HookEvent::Schedule
                || (standing && entry.value.event == HookEvent::Standing)
        })
        .map(|entry| ScheduleEntry {
            hook: entry.value.clone(),
            key: entry.id.clone(),
            base: home.to_path_buf(),
            global: true,
        })
        .collect();
    for project in crate::commands::plugin::plugin_projects()? {
        let base = PathBuf::from(project.git_root.unwrap_or(project.cwd));
        let snapshot = match crate::config_engine::runtime_snapshot(&base) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!("skip project schedules at {}: {error:#}", base.display());
                continue;
            }
        };
        entries.extend(
            snapshot
                .hooks
                .iter()
                .filter(|entry| {
                    entry.scope == crate::config_engine::ConfigScope::Project
                        && entry.value.event == HookEvent::Schedule
                })
                .map(|entry| ScheduleEntry {
                    hook: entry.value.clone(),
                    key: format!("{}:{}", project.project_id, entry.id),
                    base: base.clone(),
                    global: false,
                }),
        );
    }
    Ok(entries)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleDefinition {
    id: String,
    every_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cron: Option<String>,
    in_scope: bool,
    recipient: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ScheduleStatus {
    #[serde(flatten)]
    definition: ScheduleDefinition,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_runs: Option<String>,
    last_run_ms: Option<u64>,
    next_fire_ms: Option<u64>,
    /// this machine's latest runs, newest first
    #[serde(skip_serializing_if = "Vec::is_empty")]
    runs: Vec<ScheduleRun>,
}

const KEPT_RUNS: usize = 10;
const RUN_LINE_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ScheduleRun {
    started_ms: u64,
    took_ms: u64,
    ok: bool,
    /// the last line it printed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<String>,
}

fn runs_path(last_run: &Path, key: &str) -> PathBuf {
    last_run
        .with_file_name("runs")
        .join(crate::federation::sha256_hex(key.as_bytes()))
        .with_extension("json")
}

/// history only informs, so a file that cannot be read is an empty one.
fn read_runs(path: &Path) -> Vec<ScheduleRun> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// the caller holds the schedule's fire lock, so one run writes at a time.
fn record_run(path: &Path, started_ms: u64, result: &runner::Run) -> Result<()> {
    let ok = result.receipt.error.is_none();
    let last_line = |text: &str| {
        text.lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| {
                crate::mailbox::strip_terminal_controls(line)
                    .chars()
                    .take(RUN_LINE_CHARS)
                    .collect::<String>()
            })
    };
    let line = if ok {
        last_line(&result.stdout)
    } else {
        last_line(&result.stderr).or_else(|| last_line(&result.stdout))
    };
    let mut runs = read_runs(path);
    runs.insert(
        0,
        ScheduleRun {
            started_ms,
            took_ms: crate::events::now_ms().saturating_sub(started_ms),
            ok,
            line,
        },
    );
    runs.truncate(KEPT_RUNS);
    crate::paths::atomic_write_private(path, &serde_json::to_vec(&runs)?)
        .context("write schedule runs")
}

fn schedule_definition(entry: &ScheduleEntry, label: &str, machine_id: &str) -> ScheduleDefinition {
    let options = entry.options();
    ScheduleDefinition {
        id: entry.key.clone(),
        every_secs: options.every.map_or(0, |every| every.0.as_secs()),
        cron: options.cron.as_ref().map(|cron| cron.pattern.to_string()),
        in_scope: runner::machine_matches(options, machine_id, label),
        recipient: options.notify.clone().unwrap_or_default(),
    }
}

pub(crate) fn schedule_definitions(
    label: &str,
    machine_id: &str,
) -> Result<Option<Vec<ScheduleDefinition>>> {
    let home = crate::paths::login_home_dir()?;
    let entries = load_schedule(&home)?;
    if entries.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        entries
            .iter()
            .map(|entry| schedule_definition(entry, label, machine_id))
            .collect(),
    ))
}

pub(crate) fn schedule_status_for_entries(
    schedule: Vec<ScheduleEntry>,
    label: &str,
    machine_id: &str,
) -> Result<Vec<ScheduleStatus>> {
    let last_run = last_run_path()?;
    let store = LastRunStore::open(&last_run);
    let now = crate::events::now_ms();
    Ok(schedule
        .into_iter()
        .map(|entry| {
            let last = store.last(&entry.key);
            ScheduleStatus {
                definition: schedule_definition(&entry, label, machine_id),
                title: entry.options().title.clone(),
                description: entry.options().description.clone(),
                model_runs: entry.options().model_runs.clone(),
                runs: read_runs(&runs_path(&last_run, &entry.key)),
                last_run_ms: last,
                next_fire_ms: next_fire_ms(&entry, last, now),
            }
        })
        .collect())
}

fn tail_lines(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    lines[start..].join("\n")
}

fn failure_signature(result: &runner::Run, reason: &str) -> Result<String> {
    let mut first_lines = Vec::new();
    let lines = || {
        result
            .stderr
            .lines()
            .chain(result.stdout.lines())
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(crate::mailbox::strip_terminal_controls)
    };
    first_lines.extend(
        lines()
            .filter(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("error:") || lower.contains("fatal:") || lower.starts_with("error ")
            })
            .take(FAILURE_SIGNATURE_LINES),
    );
    if first_lines.is_empty() {
        first_lines.extend(lines().take(FAILURE_SIGNATURE_LINES));
    }
    // ids, times and counts change on every run of the same failure
    for line in &mut first_lines {
        *line = line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.bytes().any(|byte| byte.is_ascii_digit()))
            .collect::<Vec<_>>()
            .join(" ")
            .into();
    }
    Ok(crate::federation::sha256_hex(&serde_json::to_vec(&(
        reason,
        first_lines,
    ))?))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LastRunFile {
    #[serde(default)]
    runs: HashMap<String, u64>,
}

pub(crate) fn last_run_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("scheduled-commands")
        .join("last-run.json"))
}

/// a schedule still running on this machine. a command inside a schedule sees none, so it never waits on itself.
pub(crate) fn running_schedule() -> Option<String> {
    if std::env::var_os(COMMAND_ID_ENV).is_some() {
        return None;
    }
    LastRunStore::open(&last_run_path().ok()?)
        .running()
        .map(str::to_owned)
}

pub(crate) struct LastRunStore {
    path: PathBuf,
    runs: HashMap<String, u64>,
}

impl LastRunStore {
    /// an unreadable stamp file reads as never-ran, so corrupt state delays one cadence instead of stopping the schedule.
    pub(crate) fn open(path: &Path) -> Self {
        let runs = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LastRunFile>(&bytes).ok())
            .map(|file| file.runs)
            .unwrap_or_default();
        Self {
            path: path.to_path_buf(),
            runs,
        }
    }

    fn failure_path(&self, key: &str) -> PathBuf {
        self.path
            .with_file_name("failures")
            .join(crate::federation::sha256_hex(key.as_bytes()))
    }

    /// a schedule whose run has not ended. its window covers only its launch, but it holds its fire lock throughout.
    fn running(&self) -> Option<&str> {
        self.runs.keys().map(String::as_str).find(|key| {
            let lock = self.failure_path(key).with_extension("lock");
            lock.exists() && matches!(crate::session_id::FileLock::try_acquire(&lock), Ok(None))
        })
    }

    pub(crate) fn last(&self, id: &str) -> Option<u64> {
        self.runs.get(id).copied()
    }

    pub(crate) fn record(&mut self, id: &str, now_ms: u64) -> Result<()> {
        // the lock spans re-read, merge and replace so a stale open keeps a concurrent entry's stamp;
        // never held across the command the fire runs.
        let _guard = crate::session_id::FileLock::acquire(&self.path.with_extension("lock"))
            .with_context(|| format!("locking {}", self.path.display()))?;
        let mut fresh = Self::open(&self.path);
        fresh.runs.insert(id.to_string(), now_ms);
        let bytes = serde_json::to_vec_pretty(&LastRunFile {
            runs: fresh.runs.clone(),
        })
        .context("serialize scheduled-commands last-run")?;
        crate::paths::atomic_write_private(&self.path, &bytes)
            .context("write scheduled-commands last-run")?;
        self.runs = fresh.runs;
        Ok(())
    }
}

fn due(entry: &ScheduleEntry, last_ms: Option<u64>, now_ms: u64) -> bool {
    next_fire_ms(entry, last_ms, now_ms).is_some_and(|next| next <= now_ms)
}

pub(crate) fn next_fire_ms(
    entry: &ScheduleEntry,
    last_ms: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let options = entry.options();
    if let Some(every) = options.every {
        return Some(last_ms.map_or(now_ms, |last| {
            last.saturating_add(every.0.as_millis() as u64)
        }));
    }
    let cron = options.cron.as_ref()?;
    if !cron.has_possible_date() {
        return None;
    }
    // a new cron entry can run in its current minute; an existing one catches up once after a delayed slot.
    use chrono::{Datelike, Timelike};
    let after = last_ms.unwrap_or(now_ms);
    let mut candidate = after - after % 60_000;
    if last_ms.is_some() {
        candidate = candidate.checked_add(60_000)?;
    }
    let end = candidate.checked_add(8 * 366 * 24 * 60 * 60_000)?;
    while candidate < end {
        let local = chrono::DateTime::from_timestamp_millis(candidate.try_into().ok()?)?
            .with_timezone(&chrono::Local);
        let weekday = local.weekday().num_days_from_sunday();
        if cron.matches(
            local.minute(),
            local.hour(),
            local.day(),
            local.month(),
            weekday,
        ) {
            return Some(candidate);
        }
        let minutes = if cron.matches_hour(local.hour(), local.day(), local.month(), weekday) {
            1
        } else {
            60 - local.minute()
        };
        candidate = candidate.checked_add(u64::from(minutes) * 60_000)?;
    }
    None
}

pub(crate) struct FireReport {
    pub mailed: bool,
    pub detail: String,
}

pub(crate) fn run_messenger_schedule(id: &str, machine_id: &str, label: &str) -> Result<String> {
    let home = crate::paths::login_home_dir()?;
    let entries = load_schedule(&home)?;
    let entry = entries
        .iter()
        .find(|entry| entry.global && entry.key == id && entry.options().messenger.is_some())
        .context("no global schedule with a messenger grant by that id")?;
    let mut store = LastRunStore::open(&last_run_path()?);
    Ok(fire_entry(entry, label, machine_id, &mut store, None)?.detail)
}

pub(crate) fn fire_entry(
    entry: &ScheduleEntry,
    machine_label: &str,
    machine_id: &str,
    store: &mut LastRunStore,
    tick_ms: Option<u64>,
) -> Result<FireReport> {
    let id = &entry.hook.id;
    let options = entry.options();
    let mut hook = entry.hook.clone();
    if let HookOperation::Run { options, .. } | HookOperation::Module { options, .. } =
        &mut hook.operation
        && crate::windows::configured_local_policy()?.measures_only()
    {
        options.background = true;
    }
    let grant = if let Some(target) = &options.messenger {
        ensure!(
            entry.global && runner::machine_matches(options, machine_id, machine_label),
            "messenger grants require a global schedule in scope on this machine"
        );
        crate::commands::messenger::validate_account_id(&target.account)?;
        for channel in &target.channels {
            crate::commands::messenger::validate_slack_channel(channel, "schedule channel")?;
        }
        let HookOperation::Run { options, .. } = &mut hook.operation else {
            anyhow::bail!("messenger grants require a scheduled command");
        };
        let grant = messenger_execution_grant(&entry.key, machine_id, target.clone());
        options
            .env
            .insert(MESSENGER_GRANT_ENV.into(), grant.token().to_owned());
        Some(grant)
    } else {
        None
    };
    let failure_path = store.failure_path(&entry.key);
    let Some(_fire_lock) =
        crate::session_id::FileLock::try_acquire(&failure_path.with_extension("lock"))?
    else {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{}` is already running", id),
        });
    };
    *store = LastRunStore::open(&store.path);
    if let Some(tick) = tick_ms
        && !due(entry, store.last(&entry.key), tick)
    {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{id}` is not due"),
        });
    }
    let Some(window) =
        crate::windows::BackgroundWindow::try_acquire_scheduled("scheduled command")?
    else {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{}` deferred for quiet window", id),
        });
    };
    let started_ms = crate::events::now_ms();
    let event = HookEnvelope::new(
        HookEvent::Schedule,
        started_ms,
        None,
        events::Schedule {
            machine: machine_id.into(),
        },
    )?;
    // worker startup can put a one-minute interval just beyond the next minute's tick.
    let stamp = tick_ms
        .filter(|_| options.every.is_some())
        .unwrap_or(started_ms);
    store.record(&entry.key, stamp)?;
    let result = runner::execute(&hook, event, &entry.base, Some(window), false);
    drop(grant);
    // exit 75 yielded to other work, so it is not a run anyone would look for
    if result.receipt.exit != Some(75)
        && let Err(error) = record_run(&runs_path(&store.path, &entry.key), started_ms, &result)
    {
        eprintln!("`{id}`: {error:#}");
    }
    let observed_path = failure_path.with_extension("observed");
    let mailed_path = failure_path.with_extension("mailed");
    let reason = if result.receipt.exit == Some(75) {
        None
    } else {
        result.receipt.error.as_deref()
    };
    let Some(reason) = reason else {
        clear_failure_stamp(&observed_path)?;
        if result.receipt.exit == Some(0) {
            clear_failure_stamp(&mailed_path)?;
            if let Some(recipient) = options.notify.as_deref().filter(|_| options.notify_success) {
                send_notice(id, machine_label, recipient, started_ms, "succeeded")?;
                return Ok(FireReport {
                    mailed: true,
                    detail: format!("`{id}` succeeded and mailed `{recipient}`"),
                });
            }
        }
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{id}` ran silent"),
        });
    };
    let Some(recipient) = options.notify.as_deref() else {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{id}` failed: {reason}"),
        });
    };
    let last_failure = match std::fs::read_to_string(&mailed_path) {
        Ok(signature) => signature,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", mailed_path.display())),
    };
    let signature = failure_signature(&result, reason)?;
    let mut body = reason.to_owned();
    if !result.stdout.is_empty() || !result.stderr.is_empty() {
        // keep one complete failure per entry: a warning-heavy tail is not enough to diagnose the command.
        let log_path = failure_path.with_extension("log");
        let diagnostics = format!(
            "[scheduled command {} on {machine_label}, started {started_ms}]\n\nstdout:\n{}\n\nstderr:\n{}",
            id, result.stdout, result.stderr
        );
        let receipt = match crate::paths::atomic_write_private(&log_path, diagnostics.as_bytes()) {
            Ok(()) => format!(
                "Full failure output on {machine_label}: {}",
                log_path.display()
            ),
            Err(error) => format!("Could not retain full failure output: {error:#}"),
        };
        for (name, output) in [("stdout", &result.stdout), ("stderr", &result.stderr)] {
            let tail = tail_lines(output);
            if !tail.trim().is_empty() {
                body.push_str(&format!("\n\n{name}:\n{tail}"));
            }
        }
        body.insert_str(0, &format!("{receipt}\n\n"));
    }
    let previous = match std::fs::read_to_string(&observed_path) {
        Ok(signature) => signature,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", observed_path.display()));
        }
    };
    if previous != signature {
        crate::paths::atomic_write_private(&observed_path, signature.as_bytes())?;
    }
    if signature == last_failure {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{}` repeated its last mailed failure", id),
        });
    }
    if previous != signature {
        return Ok(FireReport {
            mailed: false,
            detail: format!("`{}` is awaiting a repeat of its failure", id),
        });
    }
    send_notice(id, machine_label, recipient, started_ms, &body)?;
    crate::paths::atomic_write_private(&mailed_path, signature.as_bytes())?;
    Ok(FireReport {
        mailed: true,
        detail: format!("`{id}` mailed to `{recipient}`"),
    })
}

fn send_notice(
    id: &str,
    machine_label: &str,
    recipient: &str,
    started_ms: u64,
    body: &str,
) -> Result<()> {
    let session_id = crate::session::resolve_id(recipient)
        .with_context(|| format!("resolve scheduled hook recipient `{recipient}`"))?;
    let session_id = crate::succession::current(&session_id)?;
    let target = crate::commands::handoff::resolve_recipient(&session_id)?;
    crate::commands::handoff::deliver_notice(
        &target,
        MAIL_FROM,
        &format!("[scheduled hook {id} on {machine_label}] {body}"),
        Some(&format!("scheduled-command:{id}:{started_ms}")),
        crate::mailbox::NoticeDelivery::Routine,
    )?;
    Ok(())
}

fn clear_failure_stamp(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

pub(crate) async fn scheduled_commands_loop(
    isolated: bool,
    runtime: standing::Runtime,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    tracing::info!("scheduled-commands loop active");
    if isolated {
        tracing::info!("scheduled-commands idle: isolated daemons never run fleet schedules");
        return;
    }
    let machine = match crate::machine::Machine::load_or_init() {
        Ok(machine) => machine,
        Err(error) => {
            tracing::warn!("scheduled-commands disabled: machine identity unavailable: {error:#}");
            return;
        }
    };
    let label = machine.label().to_string();
    let id = machine.id().to_string();
    drop(machine);
    let home = match crate::paths::login_home_dir() {
        Ok(home) => home,
        Err(error) => {
            tracing::warn!("scheduled-commands disabled: cannot resolve home: {error:#}");
            return;
        }
    };
    let stamps = match last_run_path() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!("scheduled-commands disabled: no state dir: {error:#}");
            return;
        }
    };
    // the first tick runs at once so a fresh deploy fires what is already due.
    let mut tick_secs = 0;
    let mut config_warned = false;
    let running: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let runtime = Arc::new(runtime);
    let mut standing = standing::Running::default();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(tick_secs)) => {}
            _ = shutdown.changed() => return,
        }
        tick_secs = POLL_SECS;
        // re-read every tick: a context deploy changes the schedule with no daemon restart.
        let schedule = match load_entries(&home, true) {
            Ok(schedule) => {
                config_warned = false;
                schedule
            }
            Err(error) => {
                if !config_warned {
                    config_warned = true;
                    tracing::warn!("scheduled hooks idle: {error:#}");
                }
                continue;
            }
        };
        let (scripts, schedule): (Vec<_>, Vec<_>) = schedule
            .into_iter()
            .filter(|entry| runner::machine_matches(entry.options(), &id, &label))
            .partition(|entry| entry.hook.event == HookEvent::Standing);
        standing.reconcile(&scripts, &runtime);
        let store = LastRunStore::open(&stamps);
        let now_ms = crate::events::now_ms();
        for entry in schedule {
            {
                let mut lock = running.lock().unwrap();
                if lock.contains(&entry.key) {
                    continue;
                }
                lock.insert(entry.key.clone());
            }
            if !due(&entry, store.last(&entry.key), now_ms) {
                running.lock().unwrap().remove(&entry.key);
                continue;
            }
            let fire_label = label.clone();
            let fire_id = id.clone();
            let fire_stamps = stamps.clone();
            let fire_running = running.clone();
            tokio::task::spawn_blocking(move || {
                let mut store = LastRunStore::open(&fire_stamps);
                match fire_entry(&entry, &fire_label, &fire_id, &mut store, Some(now_ms)) {
                    Ok(report) => tracing::info!(
                        entry = %entry.key,
                        mailed = report.mailed,
                        detail = %report.detail,
                        "scheduled command fired"
                    ),
                    Err(error) => tracing::warn!(
                        entry = %entry.key,
                        "scheduled command fire failed: {error:#}"
                    ),
                }
                fire_running.lock().unwrap().remove(&entry.key);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_policy::hooks::{HookDuration, HookOperation};

    fn entry() -> ScheduleEntry {
        ScheduleEntry {
            hook: Hook {
                id: "fire-a".into(),
                event: HookEvent::Schedule,
                operation: HookOperation::Run {
                    run: vec!["true".into()],
                    options: HookOptions {
                        every: Some(HookDuration(Duration::from_secs(28_800))),
                        ..HookOptions::default()
                    },
                },
            },
            key: "fire-a".into(),
            global: true,
            base: PathBuf::from("/"),
        }
    }

    #[test]
    fn a_schedule_reads_as_running_until_its_fire_lock_is_released() {
        let home = tempfile::tempdir().unwrap();
        let mut store = LastRunStore::open(&home.path().join("last-run.json"));
        store.record("idle", 1).unwrap();
        store.record("busy", 1).unwrap();
        let lock = store.failure_path("busy").with_extension("lock");
        let held = crate::session_id::FileLock::try_acquire(&lock)
            .unwrap()
            .unwrap();
        assert_eq!(store.running(), Some("busy"));
        drop(held);
        assert_eq!(store.running(), None);
    }

    #[test]
    fn scheduler_preserves_run_stamps() {
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("last-run.json");
            let mut a = LastRunStore::open(&path);
            let mut b = LastRunStore::open(&path);
            a.record("fire-a", 1000).unwrap();
            b.record("fire-b", 2000).unwrap();
            let reopened = LastRunStore::open(&path);
            assert_eq!(reopened.last("fire-a"), Some(1000));
            assert_eq!(reopened.last("fire-b"), Some(2000));
            let entry = entry();
            assert_eq!(
                next_fire_ms(&entry, reopened.last("fire-a"), 2000),
                Some(28_801_000)
            );
        }
    }
}
