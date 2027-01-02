//! `tm window run|status`: resource windows granted from machine policy
//! (docs/placement.md, `crate::windows`).

use std::collections::HashMap;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// every diagnostic goes through the writer thread, never straight to a
/// terminal that may have stopped draining (`window_notes`).
macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::commands::window::notes::say(format!($($arg)*))
    };
}

#[path = "window_notes.rs"]
pub(crate) mod notes;

#[cfg(target_os = "macos")]
#[path = "window_cpu.rs"]
mod cpu;

#[path = "window_release.rs"]
mod phase_release;

#[path = "window_quiet.rs"]
mod quiet;

use crate::machine::MemoryPressureLevel;
use crate::pty::signal_process_group;
use crate::shell_argv::is_bare_shell;
use crate::windows::{self, Decision, WindowEntry, WindowKind};

fn macos_gui_requested(scopes: &[String]) -> bool {
    scopes
        .iter()
        .any(|scope| scope.split_once('=').map(|(name, _)| name).unwrap_or(scope) == "macos-gui")
}

// a scope lock only keeps other grants out. macos-gui also needs this process's
// aqua session: after a window server reset the dictionary is null and no
// display is active, and an admitted app never connects.
fn macos_gui_session() -> bool {
    #[cfg(target_os = "macos")]
    {
        aqua::session_present()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
mod aqua {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const std::ffi::c_void;
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }

    pub fn session_present() -> bool {
        unsafe {
            let session = CGSessionCopyCurrentDictionary();
            if session.is_null() {
                return false;
            }
            CFRelease(session);
            let mut count = 0u32;
            CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) == 0 && count > 0
        }
    }
}

pub(crate) fn configured_profile(name: &str) -> Result<crate::config_engine::WindowProfile> {
    crate::config_engine::runtime_global_engine()?
        .windows
        .profiles
        .get(name)
        .cloned()
        .with_context(|| format!("no windows.profiles.{name} in configuration"))
}

/// the configured mac-build dispatcher, if any. empty configuration routes
/// nothing: mac builds stay on this machine.
fn mac_dispatcher() -> Option<PathBuf> {
    crate::config_engine::runtime_global_engine()
        .ok()?
        .windows
        .mac_dispatcher
        .as_deref()
        .map(crate::config_engine::WindowsSettings::resolve_dispatcher)
}

/// the configured profile a granted entry was admitted under.
fn profile_of(entry: &WindowEntry) -> Option<crate::config_engine::WindowProfile> {
    window_settings()
        .profiles
        .get(entry.profile.as_ref()?)
        .cloned()
}

fn window_settings() -> crate::config_engine::WindowsSettings {
    crate::config_engine::runtime_global_engine()
        .map(|engine| engine.windows.clone())
        .unwrap_or_default()
}
/// the exit code for a wait that timed out, as `bun remote` uses.
const EXIT_TIMED_OUT: i32 = 75;
/// 128 + SIGHUP: the launcher disappeared, which a terminal hangup would also mean.
const EXIT_LAUNCHER_GONE: i32 = 129;

/// a launcher that exits reparents this process, so a changed parent means the
/// request has no caller left to use its result.
fn launcher_gone(launcher: Option<libc::pid_t>) -> bool {
    // safety: getppid has no preconditions.
    launcher.is_some_and(|launcher| unsafe { libc::getppid() } != launcher)
}
/// how often a waiting request re-checks the gate and the machine.
const POLL: Duration = Duration::from_secs(1);

#[cfg(target_os = "macos")]
const UNNICED_PRIORITY: i32 = windows::UNNICED_PRIORITY;
/// what a heavy window asks for when it names no priority: before new bulk publishing, after every CI lane. an agent's build started over ssh carries no session, and publishing always names its own.
const HEAVY_PRIORITY: i32 = 6;

/// a job no wider than the machine's narrow size starts ahead of fresh wide and bulk work,
/// but below one aging step above HEAVY_PRIORITY and below the aging ceiling so waiting >narrow
/// jobs age past fresh narrow loops instead of starving indefinitely.
fn default_heavy_priority(cores: u32, policy: &crate::config_engine::MachinePolicy) -> i32 {
    match (policy.exec_narrow_cores, policy.priority_aging_ceiling) {
        (Some(narrow), Some(ceiling)) if (1..=narrow.get()).contains(&cores) => {
            let one_period = HEAVY_PRIORITY
                .saturating_add(i32::try_from(policy.priority_aging_step).unwrap_or(i32::MAX))
                .saturating_sub(1);
            HEAVY_PRIORITY.max(one_period.min(ceiling.saturating_sub(1)))
        }
        _ => HEAVY_PRIORITY,
    }
}
/// consecutive failed window rule runs a waiter rides out before it gives up.
const POLICY_RETRIES: u32 = 120;
/// how often an unchanged admission blocker is repeated to the caller.
const WAIT_HEARTBEAT: Duration = Duration::from_secs(60);
// a long wait on one blocker looks again for room on another machine this often.
const ELSEWHERE_INTERVAL: Duration = Duration::from_secs(300);

fn live_local_agent(machine_id: &str) -> bool {
    let Some(id) = crate::authorization::current_session() else {
        return false;
    };
    crate::authorization::local_actor(crate::session::now_ms()).is_ok_and(|actor| {
        actor.kind == crate::authorization::ActorKind::AgentSession
            && actor.id == id
            && crate::session::load_record(&id).is_ok_and(|record| {
                record.machine_id.as_deref() == Some(machine_id)
                    && record.model.is_some()
                    && crate::session::is_record_live(&record)
            })
    })
}

/// a profile's disk floor applies to both the job volume and home.
pub(super) fn profiled_policy(
    mut policy: crate::config_engine::MachinePolicy,
    profile: Option<&crate::config_engine::WindowProfile>,
    continuing: bool,
) -> crate::config_engine::MachinePolicy {
    if let Some(floor) = profile.and_then(|p| p.minimum_free_disk_gib) {
        policy.minimum_free_disk_gib = floor;
        policy.minimum_home_free_disk_gib = floor;
    } else if continuing
        && let Some(percent) = policy
            .existing_agent_disk_reserve_percent
            .filter(|v| *v > 0.0 && *v < 100.0)
    {
        // both limits describe free space on the job volume. HOME keeps its independent floor.
        let fraction = percent / 100.0;
        policy.minimum_free_disk_gib *= fraction;
        if policy.maximum_external_disk_used_percent > 0.0 {
            policy.maximum_external_disk_used_percent =
                100.0 - (100.0 - policy.maximum_external_disk_used_percent) * fraction;
        }
    }
    if profile.is_some_and(|p| p.allow_when_heavy_disabled) {
        policy.heavy_windows = policy.heavy_windows.max(1);
        policy.heavy_limits = None;
    }
    policy
}

fn local_window_config(
    machine: &crate::machine::Machine,
) -> Result<(
    crate::config_engine::MachinePolicy,
    crate::config_engine::WindowsSettings,
    bool,
)> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let mut policy = engine.machine_policy(machine.id(), machine.label());
    let stalled = crate::storage_admission::read(&policy);
    crate::storage_admission::apply_fallback(&mut policy, &stalled)?;
    let job_on_home = policy
        .heavy_data_dir
        .as_deref()
        .is_none_or(|dir| windows::work_disk_is_home(dir) != Some(false));
    Ok((policy, engine.windows.clone(), job_on_home))
}

/// how often a waiting request reads machine policy again.
const POLICY_REREAD: Duration = Duration::from_secs(15);

/// grant terms a caller declares beyond the window kind. profile values come
/// from `windows.profiles` configuration; a flag given here overrides them.
#[derive(Debug, Clone, Default)]
pub struct GrantTerms {
    pub profile: Option<String>,
    pub prepare: Option<String>,
    pub priority: Option<i32>,
    pub memory_mib: Option<u64>,
    pub scopes: Vec<String>,
    /// file holding a priority number while a live boost applies; read at every
    /// admission check, so removing it ends the boost.
    pub boost_file: Option<PathBuf>,
    /// quiet only: replace the heavy ancestor grant atomically on admission.
    pub successor: bool,
    /// retain the reservation when work is invisible to process-tree sampling.
    pub hold_cores: bool,
    pub max_load_1m: Option<f64>,
    /// the tree the job writes to: its volume, not the heavy data dir, takes the disk admission.
    pub tree: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum WindowRequest {
    Enroll {
        pids: Vec<u32>,
    },
    Release,
    Transferred {
        root_pid: u32,
    },
    Run {
        kind: WindowKind,
        local: bool,
        cores: u32,
        narrow: bool,
        no_cpu_pause: bool,
        independent: bool,
        service: bool,
        wait: bool,
        timeout: Option<String>,
        max: Option<String>,
        min_idle: Option<f64>,
        max_gpu_busy: Option<f64>,
        terms: GrantTerms,
        command: Vec<String>,
    },
    Status {
        all: bool,
        json: bool,
    },
    /// the live grant this process descends from; exit 1 when it has none.
    Ancestor {
        json: bool,
    },
    Place {
        need: PlaceNeed,
        machine: Option<String>,
        pool: Option<String>,
        window: WindowKind,
        wait: bool,
        timeout: Option<String>,
        json: bool,
    },
}

/// what a job asks of the machine `tm machine place` picks for it.
#[derive(Debug, Clone, Default)]
pub struct PlaceNeed {
    /// idle cores above the machine's heavy floor the job will use.
    pub cores: f64,
    pub priority: Option<i32>,
    /// memory the job will reserve; zero leaves the heavy budget unchecked.
    pub memory_mib: u64,
    pub max_ms: Option<u64>,
    pub quiet_profile_max_ms: Option<u64>,
    pub needs_agent_screen_recording: bool,
    /// the job renders on a hardware GPU (a macOS GPU sample under half busy).
    pub gpu: bool,
    /// minimum numeric OS product version required (e.g. `27.0` on macOS).
    pub min_os: Option<String>,
    /// the job's disk requirement can strengthen the configured floor.
    pub min_free_disk_gib: f64,
    /// scratch builds and caches may need room on HOME as well as the job volume.
    pub min_home_free_disk_gib: f64,
    /// live free GiB on the volume the job writes to on this machine. the load
    /// sample reads the job volume or HOME, which can differ from the tree the
    /// command builds in, so the local verdict also applies the job's floor here.
    pub local_tree_free_gib: Option<f64>,
    /// the caller named this machine, so its `explicit` placement policy does
    /// not exclude it: a named job runs there exactly as `tm window run` would.
    pub named: bool,
    /// the caller named a configured machine pool, so pool members with
    /// `explicit` agent placement remain eligible for this pool placement.
    pub pooled: bool,
    /// a bounded probe (`--window narrow` or `window=narrow`): placement
    /// skips live-agent and job caps and uses the probe idle floor.
    pub narrow: bool,
}

/// a GPU over this busy is already drawing for someone else.
const PLACE_GPU_BUSY_CEILING_PERCENT: f64 = 50.0;

pub fn run(request: WindowRequest) -> Result<i32> {
    let outcome = run_request(request);
    notes::finish();
    outcome
}

fn run_request(request: WindowRequest) -> Result<i32> {
    match request {
        WindowRequest::Enroll { pids } => {
            quiet::enroll(&pids)?;
            Ok(0)
        }
        WindowRequest::Release => phase_release::request(),
        WindowRequest::Transferred { root_pid } => {
            println!(
                "{}",
                serde_json::to_string(&crate::pty::transferred_window_pids(root_pid)?)?
            );
            Ok(0)
        }
        WindowRequest::Run {
            kind,
            local,
            cores,
            narrow,
            no_cpu_pause,
            independent,
            service,
            wait,
            timeout,
            max,
            min_idle,
            max_gpu_busy,
            terms,
            command,
        } => {
            crate::tcc::adopt_data_responsibility()?;
            run_in_window_terms(
                kind,
                (local, cores, narrow, service, no_cpu_pause, independent),
                // a heavy caller that states how long it will wait is asking to
                // queue for that long: refusing at once under its own bound left
                // nested builds exiting 75 with the bound unspent.
                (
                    timeout.as_deref(),
                    wait || (kind == WindowKind::Heavy && timeout.is_some()),
                ),
                max.as_deref(),
                min_idle,
                max_gpu_busy,
                &terms,
                &command,
            )
        }
        WindowRequest::Status { all, json } => status(all, json),
        WindowRequest::Ancestor { json } => ancestor(json),
        WindowRequest::Place {
            need,
            machine,
            pool,
            window,
            wait,
            timeout,
            json,
        } => place(
            need,
            machine.as_deref(),
            pool.as_deref(),
            window,
            wait,
            timeout.as_deref(),
            json,
        ),
    }
}

const ANCESTOR_PROBE_LIMIT: Duration = Duration::from_secs(30);

/// the first configured probe that verifies this process descends from capacity
/// held outside the gate (a CI lane slot, a Linux cgroup scope). a probe gets
/// `TM_ANCESTOR_PID` and exits 0 only after checking ancestry itself. its
/// isolation strength is unknown, so callers treat it as at most heavy.
/// a probe answers in milliseconds; one blocked on a stalled volume counts as no ancestor, so the window takes its own grant instead of hanging the job.
fn external_ancestor() -> Option<String> {
    if let Some((name, _)) = window_settings()
        .ancestor_probes
        .into_iter()
        .find(|(name, argv)| {
            let Some((program, args)) = argv.split_first() else {
                return false;
            };
            let mut probe = std::process::Command::new(program);
            probe
                .args(args)
                .env("TM_ANCESTOR_PID", std::process::id().to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            match crate::session_resources::run_command_with_timeout(
                probe,
                ANCESTOR_PROBE_LIMIT,
            ) {
                Ok(output) => output.status.success(),
                Err(error) => {
                    eprintln!(
                        "[tm window] ancestor probe `{name}` failed ({error:#}); taking this window's own grant"
                    );
                    false
                }
            }
        })
    {
        return Some(name);
    }
    linux_scope_ancestor()
}

/// the standard Linux backend's admitted scope, verified against the kernel
/// cgroup instead of configuration: a nested window inside admitted capacity
/// reuses it rather than taking a fresh grant against a capped view.
/// configured probes win; this is the fallback for hosts without one.
fn linux_scope_ancestor() -> Option<String> {
    let scope = std::env::var("LINUX_BUILD_SCOPE").ok()?;
    if !linux_admitted_scope_name(&scope) {
        return None;
    }
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    if !linux_scope_member(&scope, &cgroup) {
        return None;
    }
    Some("linux-scope".into())
}

/// scope unit names the Linux backend admits work under; anything else (login
/// sessions, user slices) is not admitted capacity.
fn linux_admitted_scope_name(scope: &str) -> bool {
    if scope.starts_with('/') || scope.contains("..") {
        return false;
    }
    let unit = scope.rsplit('/').next().unwrap_or("");
    unit.ends_with(".scope")
        && (unit.starts_with("remotebuild-")
            || unit.starts_with("ci-lane-")
            || unit.starts_with("judged-smoke-"))
}

/// cgroup v2 membership: the kernel file holds exactly `0::<scope>`.
fn linux_scope_member(scope: &str, cgroup: &str) -> bool {
    cgroup
        .lines()
        .any(|line| line.trim() == format!("0::/{scope}"))
}

/// the receiver contract for controllers: only a granted ancestor, verified by
/// kernel parentage and start identity, counts. `TM_WINDOW` is never read.
fn ancestor(json: bool) -> Result<i32> {
    let Some(grant) = windows::ancestor_grant(std::process::id())? else {
        let Some(name) = external_ancestor() else {
            return Ok(1);
        };
        if json {
            println!(
                "{}",
                serde_json::json!({ "kind": "external", "name": name })
            );
        } else {
            println!("external {name}");
        }
        return Ok(0);
    };
    if json {
        println!("{}", serde_json::to_string(&grant)?);
    } else {
        println!(
            "{} {} pid {}",
            grant.kind.as_str(),
            grant.id,
            grant.holder_pid
        );
    }
    Ok(0)
}

/// the bearer verifies identity; model/effort comes only from its owned record,
/// including the existing daemon-attested origin for model-less exec sessions.
fn authorize_no_cpu_pause() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("--no-cpu-pause is supported by the macOS CPU budget only");
    }
    let actor = crate::authorization::local_actor(crate::session::now_ms())
        .context("--no-cpu-pause requires verified session authority")?;
    if actor.kind != crate::authorization::ActorKind::AgentSession {
        bail!("--no-cpu-pause requires a verified agent session with a known model");
    }
    let mut record = crate::session::load_record(&actor.id)?;
    crate::session::enrich_session_list_from_events_read_only(&mut record);
    let identity = crate::session::privilege_origin_from_record(&record)
        .context("--no-cpu-pause refuses unknown model authority")?;
    let model = identity
        .model
        .as_deref()
        .filter(|model| !model.trim().is_empty() && *model != "unknown")
        .context("--no-cpu-pause refuses unknown model authority")?;
    let snapshot = crate::config_engine::refresh_runtime_global_snapshot()?;
    let engine = snapshot
        .engine
        .as_ref()
        .context("--no-cpu-pause has no configured eligibility")?;
    if !tm_policy::model_effort_allowed(
        &engine.value.windows.heavy_no_cpu_pause,
        Some(model),
        identity.effort.as_deref(),
    ) {
        bail!("--no-cpu-pause is not configured for this verified model/effort");
    }
    Ok(())
}

/// A quiet window measures local timing. Anything the existing classifiers
/// already recognize as explicitly remote or heavy work is refused at admission, with
/// the heavy path that owns it. No new allowlist lives here: commands the
/// classifiers do not know stay admitted, so measurement scripts keep running.
fn quiet_refusal(command: &[String]) -> Option<String> {
    let words = crate::commands::spawn::shell_words(command);
    let policy = std::env::current_dir()
        .ok()
        .map(|cwd| tm_policy::Policy::load_for(&cwd))
        .unwrap_or_else(tm_policy::Policy::empty);
    if policy.classify_heavy(&words).is_some() {
        return Some(format!(
            "a quiet window is for timing measurement, not heavy work; rerun as `tm run --window heavy -- {words}`: it starts on available capacity or returns exit 75"
        ));
    }
    let placement = match tm_policy::window_command_placement(&words) {
        Ok(placement) => placement,
        Err(error) => return Some(format!("cannot load command placement policy: {error:#}")),
    };
    match placement.target {
        tm_policy::WindowCommandPlacement::Local => None,
        tm_policy::WindowCommandPlacement::Remote => Some(format!(
            "a quiet window is for local timing measurement; this routes off this machine: rerun as `tm run --window heavy -- {words}` and let it route"
        )),
        // configured probes route only when requesting heavy admission.
        tm_policy::WindowCommandPlacement::Probe => None,
        tm_policy::WindowCommandPlacement::Portable => Some(format!(
            "a quiet window is for local timing measurement; this builds on the fleet: rerun as `tm run --window heavy -- {words}` and let it route"
        )),
        tm_policy::WindowCommandPlacement::Mac => Some(format!(
            "a quiet window is for local timing measurement; this builds on any eligible Mac: rerun as `tm run --window heavy -- {words}` and let it route"
        )),
        tm_policy::WindowCommandPlacement::Exempt | tm_policy::WindowCommandPlacement::Server => {
            None
        }
        tm_policy::WindowCommandPlacement::Narrow => Some(format!(
            "a quiet window is for local timing measurement; this admits beside other heavy work on resource fit: rerun as `tm run --window heavy -- {words}`"
        )),
    }
}

fn duration(value: Option<&str>) -> Result<Option<Duration>> {
    value
        .map(crate::timeutil::parse_duration_ms)
        .transpose()
        .map(|ms| ms.map(Duration::from_millis))
}

#[allow(clippy::too_many_arguments)]
fn run_in_window_terms(
    kind: WindowKind,
    placement: (bool, u32, bool, bool, bool, bool),
    timing: (Option<&str>, bool),
    max: Option<&str>,
    min_idle: Option<f64>,
    max_gpu_busy: Option<f64>,
    terms: &GrantTerms,
    command: &[String],
) -> Result<i32> {
    let (local, cores, narrow, service, no_cpu_pause, independent) = placement;
    // a window command belongs to the process that launched it; an independent
    // launcher is a detached session leader that owns its own lifetime.
    // safety: getppid has no preconditions.
    let launcher = (!independent).then(|| unsafe { libc::getppid() });
    let profile = terms
        .profile
        .as_deref()
        .map(configured_profile)
        .transpose()?;
    let prepare = terms
        .prepare
        .as_ref()
        .or_else(|| profile.as_ref()?.prepare.as_ref());
    let narrow =
        narrow || (kind == WindowKind::Heavy && profile.as_ref().is_some_and(|p| p.narrow));
    let cores = if cores == 0 {
        profile.as_ref().and_then(|p| p.cores).unwrap_or(0)
    } else {
        cores
    };
    let priority = terms.priority.or(profile.as_ref().and_then(|p| p.priority));
    let memory_mib = terms
        .memory_mib
        .or(profile.as_ref().and_then(|p| p.memory_mib));
    let scopes = if terms.scopes.is_empty() {
        profile
            .as_ref()
            .map(|p| p.scopes.clone())
            .unwrap_or_default()
    } else {
        terms.scopes.clone()
    };
    windows::validate_scopes(&scopes)?;
    let refusal_code = if kind == WindowKind::Quiet {
        EXIT_TIMED_OUT
    } else {
        1
    };
    let words = crate::commands::spawn::shell_words(command);
    let requires = tm_policy::command_requirements(&words);
    if windows::claims_screen_recording(&scopes)
        || requires.contains(&tm_policy::HostRequirement::ScreenRecording)
    {
        let grant = crate::commands::permissions::agent_screen_recording().or_else(|| {
            if cfg!(target_os = "macos") {
                crate::commands::load::daemon_status()
                    .ok()?
                    .load?
                    .agent_screen_recording
            } else {
                None
            }
        });
        if let Some(reason) = windows::screen_recording_refusal(grant) {
            eprintln!("[tm window] {} refused: {reason}", kind.as_str());
            return Ok(refusal_code);
        }
    }
    if local && macos_gui_requested(&scopes) && !macos_gui_session() {
        eprintln!("[tm window] macos-gui refused: no window server session");
        return Ok(refusal_code);
    }
    if terms.successor && kind != WindowKind::Quiet {
        bail!("--successor replaces a heavy ancestor grant with a quiet one");
    }
    if terms.hold_cores && (kind != WindowKind::Heavy || !local) {
        bail!("--hold-cores requires a local heavy window");
    }
    let (timeout, wait) = timing;
    let requested = duration(max)?;
    let profile_lease = profile.as_ref().and_then(|p| p.max_ms).map(|ms| ms.get());
    if independent {
        if kind != WindowKind::Heavy || !local || std::env::var_os("TM_WINDOW").is_some() {
            bail!("--independent requires its own heavy --local admission, never a nested window");
        }
        if requested.is_none_or(|bound| bound.is_zero())
            || duration(timeout)?.is_none_or(|bound| bound.is_zero())
        {
            bail!("--independent requires positive --max execution and --timeout admission bounds");
        }
        // safety: read our session, which must be separate from the observer.
        if unsafe { libc::getsid(0) } != std::process::id() as i32 {
            bail!("--independent requires a detached session-leader launcher");
        }
    }
    if kind == WindowKind::Heavy
        && (min_idle.is_some() || max_gpu_busy.is_some() || terms.max_load_1m.is_some())
    {
        bail!("--min-idle, --max-gpu-busy and --max-load-1m bound a quiet window only");
    }
    if kind == WindowKind::Quiet && (narrow || wait) {
        bail!("--narrow and --wait shape a heavy window only");
    }
    if kind == WindowKind::Quiet && service {
        bail!("--service shapes a heavy window only");
    }
    for (flag, value) in [("--min-idle", min_idle), ("--max-gpu-busy", max_gpu_busy)] {
        if let Some(percent) = value
            && !(0.0..=100.0).contains(&percent)
        {
            bail!("{flag} takes a percent from 0 to 100");
        }
    }
    if terms
        .max_load_1m
        .is_some_and(|load| !load.is_finite() || load < 0.0)
    {
        bail!("--max-load-1m takes a finite non-negative load");
    }
    if is_bare_shell(command) {
        bail!(
            "a window runs one bounded command; a bare shell holds it for as long as the shell \
             stays open, starving every queued request. Run the work itself: `tm run --window {} -- \
             <command>`. Long-lived servers take no window.",
            match kind {
                WindowKind::Heavy => "heavy",
                WindowKind::Quiet => "quiet",
            }
        );
    }
    let placement = tm_policy::window_command_placement(&words)?;
    if placement.target == tm_policy::WindowCommandPlacement::Server {
        bail!(
            "a window runs one bounded command; a server holds it until stopped, starving \
             every queued request. Run setup in a window, then run the server directly without \
             one: `{}`",
            command.join(" ")
        );
    }
    if no_cpu_pause {
        if kind != WindowKind::Heavy || !local {
            bail!("--no-cpu-pause requires heavy --local");
        }
        if std::env::var_os("TM_WINDOW").is_some() {
            bail!(
                "--no-cpu-pause must be requested on the outer admitted job, not a nested window"
            );
        }
        authorize_no_cpu_pause()?;
    }
    let ancestor = if kind == WindowKind::Quiet {
        windows::ancestor_grant(std::process::id())?
    } else {
        None
    };
    let predecessor = if terms.successor {
        match ancestor {
            Some(grant) if grant.kind == WindowKind::Heavy && grant.independent.is_none() => {
                Some(grant)
            }
            Some(_) => bail!("--successor needs a bounded heavy ancestor grant to replace"),
            None => bail!("--successor has no live ancestor grant in this state directory"),
        }
    } else if let Some(grant) = ancestor.filter(|grant| {
        cfg!(target_os = "macos")
            && grant.kind == WindowKind::Heavy
            && (grant.narrow || grant.resource_sized)
            && grant.independent.is_none()
    }) {
        let policy = windows::configured_local_policy()?;
        (policy.quiet_admits_narrow
            && policy.quiet_blocks_simulators
            && crate::session_resources::SimulatorOwner::for_entry(&grant)
                .has_claim(&crate::session_resources::read_sim_claims()?))
        .then_some(grant)
    } else {
        None
    };
    // a validated independent launcher reserves its own capacity even when its
    // observer has a grant; ordinary descendants still reuse the ancestor's.
    let admission = if independent {
        AncestorAdmission::Admit
    } else {
        ancestor_admission(kind)?
    };
    let admission = match admission {
        AncestorAdmission::Refuse(_) if predecessor.is_some() => AncestorAdmission::Admit,
        other => other,
    };
    if prepare.is_some() {
        anyhow::ensure!(
            matches!(admission, AncestorAdmission::Admit) && !terms.successor && !independent,
            "--prepare needs separate admission from the main command"
        );
    }
    let local = match admission {
        AncestorAdmission::Reuse(ancestor_kind) => {
            // remote work owns admission on its destination, so the cores it
            // names size that builder, not the ancestor's local grant.
            if kind == WindowKind::Heavy
                && !local
                && placement.target == tm_policy::WindowCommandPlacement::Remote
            {
                eprintln!(
                    "[tm window] remote work owns admission on its destination; no local window"
                );
                return exec_in_place(command, &Default::default());
            }
            let ancestor = windows::ancestor_grant(std::process::id())?;
            let reuse = match &ancestor {
                Some(grant) => {
                    if let Some(reason) =
                        nested_refusal(cores, memory_mib, &scopes, terms, profile.as_ref(), grant)
                    {
                        eprintln!("[tm window] {} refused: {reason}", kind.as_str());
                        return Ok(refusal_code);
                    }
                    true
                }
                // external capacity admits by count with unknown resources. a
                // request naming its own terms takes a measured grant beside it,
                // so the host budget sees what that phase actually uses.
                // a verified linux scope can cover terms bounded by its cgroup;
                // another grant can queue behind the load it already produces.
                None => {
                    !requests_terms(cores, memory_mib, &scopes, terms)
                        || (linux_scope_ancestor().is_some()
                            && linux_scope_covers(cores, memory_mib, &scopes, terms))
                }
            };
            if reuse {
                // a nested `tm run --window heavy --here` still asks the child to stay here.
                let mut environment = local_heavy_environment(kind, local)?;
                environment.insert("TM_WINDOW".into(), ancestor_kind.as_str().into());
                if let Some(grant) = ancestor.filter(|grant| grant.kind == WindowKind::Heavy) {
                    let cores = grant.cores.to_string();
                    for var in RUNTIME_THREAD_BUDGET_VARS {
                        if !caller_budget_var(var) {
                            environment.insert((*var).into(), cores.clone());
                        }
                    }
                    environment.insert("TM_EXEC_CPU_CORES".into(), cores);
                }
                return exec_in_place(command, &environment);
            }
            // the phase belongs to the verified external holder on this host.
            true
        }
        AncestorAdmission::Refuse(reason) => {
            eprintln!("[tm window] {} refused: {reason}", kind.as_str());
            return Ok(refusal_code);
        }
        AncestorAdmission::Admit => local,
    };
    // policy-sized probes admit here on resource fit, including with --local.
    let mut resource_sized = false;
    let mut movable = false;
    if kind == WindowKind::Heavy {
        resource_sized = placement.target == tm_policy::WindowCommandPlacement::Narrow;
        movable = matches!(
            placement.target,
            tm_policy::WindowCommandPlacement::Remote | tm_policy::WindowCommandPlacement::Portable
        );
        if placement.target == tm_policy::WindowCommandPlacement::Exempt
            && !narrow
            && prepare.is_none()
            && profile_lease.is_none()
            && requested.is_none()
        {
            eprintln!("[tm window] bounded utility; runs here with no window");
            return exec_in_place(command, &Default::default());
        }
        if !local && prepare.is_none() {
            match placement.target {
                tm_policy::WindowCommandPlacement::Remote => {
                    eprintln!(
                        "[tm window] remote work owns admission on its destination; no local window"
                    );
                    return exec_in_place(command, &Default::default());
                }
                // a probe is a temporary script of the checkout it runs in; when the
                // caller named this machine it has no meaning on a chosen builder.
                tm_policy::WindowCommandPlacement::Probe
                    if std::env::var_os(crate::commands::execution::NAMED_MACHINE_ENV)
                        .is_some() =>
                {
                    eprintln!(
                        "[tm window] the caller named this machine; the probe stays here under local admission"
                    );
                }
                tm_policy::WindowCommandPlacement::Portable
                | tm_policy::WindowCommandPlacement::Probe => {
                    // the configured execution dispatcher and the project's
                    // declarations place it. admission terms travel separately from
                    // the execution deadline, including if routing returns here.
                    // a tree with no execution.json has no project runner, so
                    // calling the dispatcher only comes back as local admission.
                    if crate::commands::execution::configured_dispatcher()?.is_some() {
                        if project_execution_configured() {
                            eprintln!("[tm window] portable work goes to automatic execution");
                            return crate::commands::execution::run(portable_request(
                                cores, narrow, service, timing, max, terms, command,
                            )?);
                        }
                        eprintln!(
                            "[tm window] this tree has no project execution config (stale branch, merge main); the command runs locally and is not placed on peers"
                        );
                    } else {
                        eprintln!(
                            "[tm window] portable work has no execution dispatcher configured; running here"
                        );
                    }
                }
                tm_policy::WindowCommandPlacement::Mac if cfg!(target_os = "macos") => {
                    match mac_route(command, cores, timeout, wait)? {
                        Ok(routed) => return exec_in_place(&routed, &Default::default()),
                        Err(reason) => eprintln!("[tm window] stays on this Mac: {reason}"),
                    }
                }
                tm_policy::WindowCommandPlacement::Local => {
                    if let Some(reason) = placement.reason {
                        eprintln!("[tm window] stays on this machine: {reason}");
                    }
                }
                // narrow probes admit locally on resource fit below.
                tm_policy::WindowCommandPlacement::Narrow => {}
                _ => {}
            }
        }
    }
    let timeout_arg = timeout;
    let timeout = duration(timeout_arg)?;
    let machine = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    let (mut host_policy, mut configured, mut job_on_home) = local_window_config(&machine)?;
    let continuing = kind == WindowKind::Heavy
        && !service
        && host_policy.existing_agent_disk_reserve_percent.is_some()
        && live_local_agent(machine.id());
    let mut policy = profiled_policy(host_policy.clone(), profile.as_ref(), continuing);
    let starts_on_lending_host = policy.quiet_lending.is_some();
    let bound = match kind {
        WindowKind::Quiet => windows::exclusive_limit(
            profile_lease.or(policy.quiet_max_ms),
            configured.quiet_max_ms,
        ),
        WindowKind::Heavy => profile_lease.filter(|&limit| limit > 0),
    }
    .map(Duration::from_millis);
    if let (Some(requested), Some(bound)) = (requested, bound)
        && (requested > bound || requested.is_zero())
    {
        let hint = if kind == WindowKind::Quiet && requested > bound {
            format!(" on {}", machine.label)
        } else {
            String::new()
        };
        bail!(
            "{} window lease must be positive and at most {}s{hint}",
            kind.as_str(),
            bound.as_secs_f64()
        );
    }
    let mut max = requested.or(bound);
    if kind == WindowKind::Quiet {
        let admission = crate::window_policy::evaluate_local(
            &machine,
            crate::events::now_ms(),
            Default::default(),
            crate::window_policy::Terms {
                profile: terms.profile.as_deref(),
                include_quiet: true,
                ..Default::default()
            },
        )?;
        if let Some(reason) = admission.quiet_refusal() {
            eprintln!("[tm window] quiet refused: {reason}");
            return Ok(refusal_code);
        }
        if let Some(reason) = quiet_refusal(command) {
            eprintln!("[tm window] quiet refused: {reason}");
            return Ok(refusal_code);
        }
    }
    if let Some(prepare) = prepare {
        anyhow::ensure!(!prepare.trim().is_empty(), "--prepare needs a command");
        let mut setup = std::process::Command::new(std::env::current_exe()?);
        setup.args(["run", "--here", "--window", "narrow", "--wait"]);
        if let Some(timeout) = timeout_arg {
            setup.args(["--wait-timeout", timeout]);
        }
        let status = setup
            .args(["--", "/bin/sh", "-c", prepare])
            .stdin(std::process::Stdio::null())
            .status()
            .context("run job preparation")?;
        if !status.success() {
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
        }
    }
    if let (WindowKind::Quiet, Some(limit)) = (kind, max) {
        eprintln!(
            "[tm window] quiet command execution limit: {}s after admission; --timeout limits admission waiting",
            limit.as_secs_f64()
        );
    }
    if macos_gui_requested(&scopes) && !macos_gui_session() {
        eprintln!("[tm window] macos-gui refused: no window server session");
        return Ok(refusal_code);
    }
    let pid = std::process::id();
    // the window rule sizes a heavy request that names no cores; it answers on each pass.
    let policy_cores = kind == WindowKind::Heavy && cores == 0;
    let command_line = command.join(" ");
    let job_kind = windows::job_kind(&command_line);
    let session = std::env::var("TM_SESSION").ok();
    let mut me = WindowEntry {
        id: format!("{pid}-{}", crate::events::now_ms()),
        kind,
        cores: if kind == WindowKind::Heavy {
            cores.max(1)
        } else {
            0
        },
        independent: independent.then(|| windows::IndependentWindow {
            max_ms: max
                .expect("validated independent bound")
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
            command_started_ms: 0,
        }),
        holder_pid: pid,
        holder_started_ms: windows::process_started_ms(pid)
            .context("reading this process's start time")?,
        pgid: None,
        maintenance_reserves_core: false,
        members: Vec::new(),
        session: session.clone(),
        command: command_line,
        expected_memory_mib: windows::expected_memory_mib(&job_kind),
        job_kind,
        argv: Some(command.to_vec()),
        since_ms: crate::events::now_ms(),
        granted_ms: None,
        lease_ms: max.map(|limit| limit.as_millis() as u64),
        borrowed_quiet: false,
        command_started_ms: None,
        waiting_for: None,
        quiet_blocker: None,
        quiet_wait: (kind == WindowKind::Quiet).then(|| windows::QuietWait::new(timeout)),
        noise_wait: false,
        alone_since_ms: None,
        unavailable: false,
        quiet_deferred: false,
        yielded: 0,
        min_cpu_idle_percent: min_idle,
        max_gpu_busy_percent: max_gpu_busy,
        max_load_1m: terms.max_load_1m,
        narrow,
        hold_cores: terms.hold_cores,
        resource_sized,
        requires_console: requires.contains(&tm_policy::HostRequirement::Console),
        movable,
        service,
        priority: priority.unwrap_or(match kind {
            WindowKind::Heavy => default_heavy_priority(cores, &policy),
            _ => 0,
        }),
        boost: None,
        memory_mib: memory_mib.unwrap_or(0),
        memory_exempt: profile.as_ref().is_some_and(|p| p.memory_exempt),
        scopes,
        successor_of: predecessor.as_ref().map(|grant| grant.id.clone()),
        profile: terms.profile.clone(),
    };
    // exec replaces the setup command itself; a child of setup cannot extend its lease.
    let handoff = predecessor.as_ref().filter(|grant| {
        terms.successor && grant.narrow && grant.lease_ms.is_some() && grant.pgid == Some(pid)
    });
    // background shells can leave SIGINT ignored. arm before queueing so a
    // cancelled request cannot start a command later.
    let mut signals =
        signal_hook::iterator::Signals::new([libc::SIGINT, libc::SIGTERM, libc::SIGHUP])
            .context("watching window termination signals")?;
    if let Some(grant) = handoff {
        windows::with_gate(|state| state.pending.push(me.clone()))?;
        phase_release::handoff(grant)?;
    }
    let mut simulator_owner = None;

    let mut policy_read = Instant::now();
    let mut quiet_work_free = std::cell::OnceCell::new();

    let started = Instant::now();
    let mut last_reason = String::new();
    let mut last_wait_line = Instant::now();
    let mut last_elsewhere = Instant::now();
    let can_compare = kind == WindowKind::Heavy
        && !service
        && !independent
        && !no_cpu_pause
        && !terms.hold_cores
        && terms.tree.is_none()
        && terms.boost_file.is_none()
        && profile.is_none()
        && prepare.is_none()
        && me.scopes.is_empty()
        && requires.is_empty()
        && std::env::var_os("CI").is_none()
        && std::env::var_os(crate::commands::execution::POOL_ENV).is_none();
    let mut queued = handoff.is_some();
    let mut draining: Option<(String, Instant)> = None;
    // when the gate last turned busy without a decision in between.
    let mut gate_busy_since: Option<Instant> = None;
    let mut last_idle_sample_ms = 0u64;
    let mut beside_idle = false;
    // a heavy wait that rests on cpu idle alone is confirmed over the
    // configured window before it stands; the next pass decides on it.
    // zero confirms nothing and refuses at once.
    let mut confirmed_idle: Option<f64> = None;
    let mut reported_quiet_deadline = None;
    let mut quiet_admitted = false;
    let mut quiet_admission = (kind == WindowKind::Quiet).then(|| {
        quiet::Monitor::new(
            configured.quiet_foreign_cores,
            configured.quiet_system_cores,
            &me.id,
        )
    });
    let mut sampling = false;
    let mut policy_failures = 0u32;
    let mut wait_progress = (!independent && (wait || service || kind == WindowKind::Quiet))
        .then(WaitProgress::from_env)
        .flatten();
    loop {
        if let Some(signal) = signals.pending().next() {
            if queued {
                windows::try_gate(POLL, |state| {
                    state.pending.retain(|entry| entry.id != me.id)
                })?;
            }
            return Ok(128 + signal);
        }
        if launcher_gone(launcher) {
            eprintln!(
                "[tm window] the process that launched this request is gone; leaving the queue"
            );
            return Ok(EXIT_LAUNCHER_GONE);
        }
        // a waiter can outlive a policy change (more heavy slots), so it reads
        // the policy again instead of queueing under the one it started with.
        // window bounds and lending ride along, so a hot config edit applies
        // to waiters too.
        if policy_read.elapsed() >= POLICY_REREAD {
            (host_policy, configured, job_on_home) = local_window_config(&machine)?;
            policy = profiled_policy(host_policy.clone(), profile.as_ref(), continuing);
            quiet_work_free.take();
            policy_read = Instant::now();
        }
        let admission_timeout = me.quiet_wait.map_or(timeout, |quiet| quiet.limit(&policy));
        if let Some(progress) = wait_progress.as_mut()
            && admission_timeout.is_some_and(|limit| !limit.is_zero())
            && progress.next_report <= Instant::now()
        {
            progress.report();
        }
        let time_left = || admission_timeout.map(|limit| limit.saturating_sub(started.elapsed()));
        let timed_out = || time_left().is_some_and(|left| left.is_zero());
        let expired = || Decision::Wait("admission deadline reached; command never started".into());
        let poll_wait = || time_left().map_or(POLL, |left| POLL.min(left));
        if kind == WindowKind::Quiet && reported_quiet_deadline != Some(admission_timeout) {
            let effective = admission_timeout.map_or_else(
                || "unbounded".into(),
                |limit| format!("{}s", limit.as_secs()),
            );
            let source = if timeout.is_some() {
                "requested"
            } else {
                "machine default"
            };
            eprintln!("[tm window] quiet admission deadline: {effective} ({source})");
            reported_quiet_deadline = Some(admission_timeout);
        }
        // followers running a policy process and a host census every second
        // can themselves keep a whole-host request below its idle threshold.
        if let Some((head, until)) = &draining
            && Instant::now() < *until
            && !timed_out()
            && windows::snapshot().is_ok_and(|s| {
                s.grants.is_empty() && s.pending.first().is_some_and(|p| &p.id == head)
            })
        {
            std::thread::sleep(poll_wait());
            continue;
        }
        draining = None;
        // quiet windows and trees on home share the job floor only when builds use that disk.
        let home_floor = |p: &crate::config_engine::MachinePolicy| {
            if job_on_home {
                p.minimum_free_disk_gib.max(p.minimum_home_free_disk_gib)
            } else {
                p.minimum_home_free_disk_gib
            }
        };
        let on_home = kind == WindowKind::Quiet
            || terms
                .tree
                .as_deref()
                .is_some_and(|tree| windows::work_disk_is_home(tree) == Some(true));
        let volume_policy = (on_home || terms.tree.is_some()).then(|| {
            let mut target = policy.clone();
            if on_home {
                target.minimum_free_disk_gib = home_floor(&policy);
                target.heavy_data_dir = None;
            } else {
                target.heavy_data_dir.clone_from(&terms.tree);
            }
            target
        });
        let admission_policy = volume_policy.as_ref().unwrap_or(&policy);
        let mut cpu_window = tm_machine::machine::CpuIdleWindow::default();
        let one_shot = kind == WindowKind::Heavy && !wait && !me.service;
        let mut measured = windows::measure(admission_policy, one_shot.then_some(&mut cpu_window))?;
        let confirming = confirmed_idle.is_some();
        measured.cpu_idle_percent = confirmed_idle.take().or(measured.cpu_idle_percent);
        let quiet_queue = if kind == WindowKind::Quiet {
            let local_agents =
                crate::session::count_live_local_agents(me.session.as_deref()).unwrap_or_default();
            let timeout_ms =
                admission_timeout.map(|limit| u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
            windows::snapshot()
                .ok()
                .map(|state| quiet_queue_facts(&state, &me, &policy, local_agents, timeout_ms))
        } else {
            None
        };
        // quiet admission checks home. its batch schedule needs the work disk too.
        let free_disk_gib = if kind == WindowKind::Quiet && !job_on_home {
            *quiet_work_free.get_or_init(|| {
                windows::disk_free_bytes(&host_policy)
                    .ok()
                    .map(|bytes| bytes as f64 / 2f64.powi(30))
            })
        } else {
            measured.free_disk_gib
        };
        // the rule is a script a starved host can run past its deadline; the
        // waiter keeps its place and asks again, giving up on a rule that stays down.
        measured.host.admission = match crate::window_policy::evaluate_local(
            &machine,
            measured.now_ms,
            crate::window_policy::Load {
                cores: measured.cores,
                load_1m: measured.load_1m,
                cpu_idle_percent: measured.cpu_idle_percent,
                io_stalled_processes: measured.io_stalled_processes,
                free_disk_gib,
                home_free_disk_gib: measured.home_free_disk_gib,
                quiet_queue,
                ..Default::default()
            },
            crate::window_policy::Terms {
                profile: terms.profile.as_deref(),
                include_quiet: kind == WindowKind::Quiet,
                include_governor_recovery: measured.governor_paused_jobs > 0,
                ..Default::default()
            },
        ) {
            Ok(admission) => {
                policy_failures = 0;
                admission
            }
            Err(error) if policy_failures < POLICY_RETRIES => {
                policy_failures += 1;
                eprintln!("[tm window] window policy unavailable, asking again: {error:#}");
                std::thread::sleep(POLL);
                continue;
            }
            Err(error) => return Err(error),
        };
        if policy_cores {
            me.cores = measured
                .host
                .admission
                .default_cores(windows::light_heavy(&me) || me.service);
        }
        if measured.host.admission.quiet_refusal().is_none() {
            quiet_admitted = true;
        } else if quiet_admitted {
            measured.host.admission.keep_quiet_admission();
        }
        let quiet_deferred =
            kind == WindowKind::Quiet && measured.host.admission.quiet_wait().is_some();
        me.quiet_deferred = quiet_deferred;
        if quiet_deferred {
            sampling = false;
        }
        measured.recovery_idle_percent = measured
            .host
            .admission
            .governor_recovery_idle_percent
            .unwrap_or_default();
        let live_agents = (kind == WindowKind::Heavy
            && policy.heavy_limits.is_some()
            && !windows::light_heavy(&me))
        .then(|| crate::session::count_live_agents().ok())
        .flatten();
        // sample held heavy jobs at most every sample interval, outside the gate; the sample is recorded under the gate below, so refused heavy attempts and polling quiet requests share one idle history (a refused-at-once heavy attempt takes one sample, which can never prove sustained idleness alone).
        let mut job_cpu = std::collections::HashMap::new();
        if configured.idle_heavy_sample_ms > 0
            && measured.now_ms.saturating_sub(last_idle_sample_ms)
                >= configured.idle_heavy_sample_ms
        {
            if let Ok(state) = windows::snapshot() {
                let sample_ms = if kind == WindowKind::Quiet {
                    10
                } else {
                    configured.idle_heavy_sample_ms
                };
                job_cpu = windows::sample_heavy_jobs(&state, measured.now_ms, sample_ms);
            }
            last_idle_sample_ms = measured.now_ms;
        }
        // a live boost file is read each pass; a missing or malformed one is no boost.
        let boost = terms
            .boost_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| text.trim().parse::<i32>().ok());
        // a drained registry says nothing about work started outside a window.
        // sample outside the gate, then keep the queue place until the same
        // detector used for intrusion warnings has observed a quiet interval.
        let simulator_policy = cfg!(target_os = "macos") && policy.quiet_blocks_simulators;
        // background work is not noise on a measuring host, so a long window waits for it by name.
        let upkeep = (sampling && policy.quiet_background_jobs && me.needs_isolation())
            .then(crate::scheduled_commands::running_schedule)
            .flatten();
        let quiet_sample = match (upkeep, quiet_admission.as_mut()) {
            (Some(schedule), _) => quiet::Admission::Sampling(format!(
                "waiting for the running schedule `{schedule}` to finish"
            )),
            (None, Some(monitor)) => monitor.admission_wait(sampling, predecessor.as_ref()),
            (None, None) => quiet::Admission::Quiet,
        };
        let mut on_cpu_idle = false;
        let mut orphans: Vec<u32> = Vec::new();
        let mut admitted = None;
        let mut queue = None;
        let answer = windows::try_gate(poll_wait(), |state| {
            // the job census and gate wait can outlive the load sample while
            // memory fills; read it again at the decision that grants work.
            if !me.memory_exempt {
                if measured.memory_pressure != Some(MemoryPressureLevel::Critical) {
                    measured.memory_pressure = tm_machine::machine::current_vm_memory_pressure();
                }
                measured.memory_available_bytes =
                    tm_machine::machine::current_memory_available_bytes();
            }
            let borrowing = (starts_on_lending_host || policy.quiet_lending.is_some())
                && kind == WindowKind::Heavy
                && !me.narrow
                && !me.resource_sized;
            let lending_limit = policy.quiet_lending.and_then(|lending| {
                windows::exclusive_limit(Some(lending.max_ms.get()), configured.quiet_max_ms)
            });
            if borrowing
                && let Some(limit) = lending_limit
                && requested.is_some_and(|requested| requested > Duration::from_millis(limit))
            {
                state.pending.retain(|entry| entry.id != me.id);
                return Decision::Refuse(format!(
                    "requested lease exceeds the timing host's {limit}ms lending limit"
                ));
            }
            let lend_max = state
                .quiet_lend_max_ms(&policy, measured.now_ms)
                .and(lending_limit);
            let me = &WindowEntry {
                boost,
                borrowed_quiet: borrowing,
                quiet_deferred,
                ..me.clone()
            };
            let mut orphan_blocker = None;
            for grant in windows::expired_grants(state, measured.now_ms) {
                if let Some(pgid) = grant.pgid {
                    signal_process_group(pgid, libc::SIGKILL);
                }
                for &(pid, start) in &grant.members {
                    if pid > 1 && windows::holder_alive(pid, start) {
                        // safety: the recorded descendant still owns its pid.
                        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                    }
                }
                orphan_blocker.get_or_insert_with(|| {
                    format!(
                        "ending window {} past its {}ms lease",
                        grant.id,
                        grant.lease_ms.expect("expired lease")
                    )
                });
            }
            if kind == WindowKind::Quiet && !quiet_deferred {
                orphans = windows::orphaned_maintenance_groups(state);
                state.pending.retain(|entry| !entry.borrowed_quiet);
            }
            if !borrowing || lend_max.is_some() {
                match state.pending.iter_mut().find(|entry| entry.id == me.id) {
                    Some(entry) => {
                        entry.cores = me.cores;
                        entry.boost = boost;
                        entry.borrowed_quiet = borrowing;
                        entry.quiet_deferred = quiet_deferred;
                    }
                    None => state.pending.push(me.clone()),
                }
            } else {
                state.pending.retain(|entry| entry.id != me.id);
            }
            // a new promotion binary may share the queue with old waiters.
            // use the measured HOME volume and each request's own floor.
            if let Some(free) = measured.home_free_disk_gib {
                for quiet in state
                    .pending
                    .iter_mut()
                    .filter(|entry| entry.kind == WindowKind::Quiet)
                {
                    let floor = quiet
                        .profile
                        .as_ref()
                        .and_then(|name| configured.profiles.get(name))
                        .and_then(|profile| profile.minimum_free_disk_gib)
                        .unwrap_or_else(|| home_floor(&host_policy));
                    quiet.unavailable = free < floor;
                }
            }
            let claims = if simulator_policy {
                match crate::session_resources::read_sim_claims() {
                    Ok(claims) => claims,
                    Err(error) => {
                        state.pending.retain(|entry| entry.id != me.id);
                        return Decision::Refuse(format!(
                            "cannot read simulator claims: {error:#}"
                        ));
                    }
                }
            } else {
                Vec::new()
            };
            let simulator_grant = if kind == WindowKind::Quiet {
                quiet::simulator_grant(state, me, &claims).map(|grant| grant.id.clone())
            } else {
                None
            };
            state.record_idle_samples(
                &job_cpu,
                measured.now_ms,
                configured.idle_heavy_light_cores,
                configured.idle_heavy_sample_ms,
            );
            let (
                queued_decision,
                heavy_waits_on_cpu_idle,
                heavy_beside_idle,
                heavy_draining_head,
                heavy_quiet_blocker,
                scope_blocker,
                lent,
                view,
            ) = if kind == WindowKind::Heavy {
                let outcome = match windows::decide_heavy_full(
                    state,
                    me,
                    admission_policy,
                    &measured,
                    configured.idle_heavy_lend_ms,
                    configured.idle_heavy_sample_ms,
                    live_agents,
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => windows::HeavyAdmitOutcome::blocked(Decision::Wait(format!(
                        "heavy window policy unavailable: {error:#}"
                    ))),
                };
                // an agent waiting on its slice must not hold up work outside it.
                #[cfg(not(target_os = "macos"))]
                let outcome = if !matches!(outcome.decision, Decision::Refuse(_))
                    && let Some(reason) = agent_slice_wait(state, me, admission_policy)
                {
                    windows::HeavyAdmitOutcome::blocked(Decision::Unavailable(reason))
                } else {
                    outcome
                };
                (
                    outcome.decision,
                    outcome.waits_on_cpu_idle,
                    outcome.beside_idle,
                    outcome.draining_whole_host_head,
                    outcome.quiet_blocker,
                    None,
                    std::collections::HashSet::new(),
                    state.clone(),
                )
            } else {
                // quiet timing keeps lending only to truly idle jobs.
                let mut lent = state.lent_grants(measured.now_ms, configured.idle_heavy_lend_ms);
                for grant in state.grants.iter().filter(|grant| grant.borrowed_quiet) {
                    lent.remove(&grant.id);
                }
                let view = windows::without_lent(state, &lent);
                // idle CPU capacity may be lent; ownership of a named resource
                // lasts until release, even while its command is idle.
                let scope_blocker = windows::admission_scope_wait(state, me, &policy, &measured);
                let queued_decision = windows::decide(&view, me, admission_policy, &measured);
                (
                    queued_decision,
                    false,
                    false,
                    None,
                    None,
                    scope_blocker,
                    lent,
                    view,
                )
            };
            let uses_simulator = kind == WindowKind::Heavy
                && !claims.is_empty()
                && simulator_owner
                    .get_or_insert_with(|| crate::session_resources::SimulatorOwner::for_entry(me))
                    .has_claim(&claims);
            let simulator_wait = simulator_grant
                .as_ref()
                .map(|id| format!("draining the simulator workload in window {id}"))
                .or_else(|| {
                    uses_simulator
                        .then(|| windows::simulator_heavy_wait(state, me, &policy, measured.now_ms))
                        .flatten()
                });
            let unavailable = matches!(queued_decision, Decision::Unavailable(_));
            // a sample spanning a drain counts the drained heavy's own processes
            // as outside noise and would open another heavy turn at once; skip it
            // so the next baseline starts on the drained host.
            sampling = kind == WindowKind::Quiet
                && windows::quiet_needs_sample(state, me, &policy, measured.now_ms)
                && simulator_grant.is_none()
                && !unavailable
                && windows::quiet_queue_wait(&view, me, &policy, &measured).is_none();
            // a request larger than the host cannot fit as load changes. reject
            // it under the gate so it never persists as a queue blocker.
            let predecessor_grants = if handoff.is_some() {
                &state.released
            } else {
                &state.grants
            };
            let decision = if let Some(reason) = &orphan_blocker {
                Decision::Wait(reason.clone())
            } else if borrowing && independent {
                Decision::Refuse("a lent timing window needs a command owned by its caller".into())
            } else if borrowing && lend_max.is_none() {
                if let Some(reason) = windows::heavy_quiet_wait(state, measured.now_ms) {
                    Decision::Wait(reason)
                } else if state.quiet_requested() {
                    Decision::Wait("a quiet request is waiting on this host".into())
                } else {
                    Decision::Wait(
                        "the quiet queue has not been idle long enough to lend this host".into(),
                    )
                }
            } else if let Some(predecessor) = &predecessor
                && !predecessor_grants.iter().any(|grant| {
                    grant.id == predecessor.id
                        && windows::holder_alive(grant.holder_pid, grant.holder_started_ms)
                })
            {
                Decision::Refuse("the heavy ancestor grant ended before quiet admission".into())
            } else if kind == WindowKind::Heavy
                && measured.cores > 0
                && u64::from(me.cores) > measured.cores
            {
                Decision::Refuse(format!(
                    "requested {} cores but this host has {} total cores; lower --cores or choose a larger host",
                    me.cores, measured.cores
                ))
            } else if timed_out() {
                expired()
            } else if matches!(
                queued_decision,
                Decision::Refuse(_) | Decision::Unavailable(_)
            ) {
                queued_decision.clone()
            } else if let Some(owner) = simulator_grant
                .as_ref()
                .and_then(|id| state.grants.iter().find(|grant| &grant.id == id))
                .filter(|grant| {
                    grant.session.is_some()
                        && grant.session == me.session
                        && std::env::var("TM_WINDOW").as_deref() == Ok("heavy")
                })
            {
                // a request launched from inside its session's own heavy job, whose
                // ancestry was lost, would wait on that job until its deadline.
                Decision::Refuse(format!(
                    "heavy window {} (`{}`) holds the simulator for this same session {}, and this quiet request runs inside heavy work, so it would wait on itself until the deadline; run the quiet step after that command ends",
                    owner.id,
                    owner.command_preview(),
                    owner.session.as_deref().unwrap_or_default()
                ))
            } else if let Some(reason) = &simulator_wait {
                Decision::Wait(reason.clone())
            } else if queued_decision == Decision::Grant {
                let quiet_blocker = match &quiet_sample {
                    quiet::Admission::Quiet => None,
                    quiet::Admission::Noise(reason) | quiet::Admission::Sampling(reason) => {
                        Some(reason.clone())
                    }
                };
                if let Some(reason) = scope_blocker.clone().or(quiet_blocker) {
                    Decision::Wait(reason)
                } else {
                    Decision::Grant
                }
            } else {
                queued_decision.clone()
            };
            // a disk shortfall is transient capacity like cpu and memory: an
            // explicit waiter or service provisioning holds its queue place
            // through it, resampling the unchanged floors each pass until its
            // admission bound. a one-shot still refuses at once with the
            // eligible-host hint below, and permanent refusals are untouched.
            let decision = match decision {
                Decision::Unavailable(reason)
                    if kind == WindowKind::Quiet && predecessor.is_none() || wait || me.service =>
                {
                    Decision::Wait(reason)
                }
                other => other,
            };
            let decision = if kind == WindowKind::Quiet
                && !quiet_deferred
                && let Decision::Wait(current) = &decision
                && !timed_out()
                // an earlier queued request can mask a running build in the wait reason.
                && (windows::quiet_is_draining(&view, me, &policy)
                    || windows::quiet_loan_until_ms(&machine.id, measured.now_ms).is_none())
                && let Some(reason) =
                    windows::watchdog::contended_wait(state, me, &policy, measured.now_ms, current)
            {
                Decision::Refuse(reason)
            } else {
                decision
            };
            on_cpu_idle = kind == WindowKind::Heavy
                && matches!(decision, Decision::Wait(_))
                && simulator_wait.is_none()
                && orphan_blocker.is_none()
                && heavy_waits_on_cpu_idle;
            if kind == WindowKind::Heavy
                && !on_cpu_idle
                && matches!(decision, Decision::Wait(_))
                && let Some(head_id) = heavy_draining_head
            {
                let interval = POLL.saturating_mul(state.pending.len() as u32);
                draining = Some((head_id, Instant::now() + interval.min(POLICY_REREAD)));
            }
            // no other window is held or goes first, so only this host's noise can hold it.
            let alone = me.kind == WindowKind::Quiet
                && !quiet_deferred
                && orphan_blocker.is_none()
                && scope_blocker.is_none()
                && simulator_wait.is_none()
                && (queued_decision == Decision::Grant
                    || windows::quiet_waits_on_noise(&view, me, &policy, &measured));
            let alone_since_ms = alone.then(|| {
                state
                    .pending
                    .iter()
                    .find(|entry| entry.id == me.id)
                    .and_then(|entry| entry.alone_since_ms)
                    .unwrap_or(measured.now_ms)
            });
            // the outside-noise monitor holds a request decide() already granted.
            let noise_wait = alone
                && matches!(decision, Decision::Wait(_))
                && !timed_out()
                && (queued_decision != Decision::Grant
                    || matches!(quiet_sample, quiet::Admission::Noise(_)));
            let decision = match decision {
                Decision::Wait(reason) if noise_wait => {
                    windows::quiet_noise_wait(alone_since_ms, &policy, measured.now_ms, reason)
                }
                decision => decision,
            };
            beside_idle = decision == Decision::Grant
                && if kind == WindowKind::Heavy {
                    heavy_beside_idle
                } else {
                    !lent.is_empty()
                        && windows::decide(state, me, admission_policy, &measured)
                            != Decision::Grant
                };
            if kind == WindowKind::Heavy
                && last_reason.is_empty()
                && matches!(decision, Decision::Wait(_) | Decision::Unavailable(_))
            {
                let (count, since) = state
                    .pending
                    .iter()
                    .filter(|entry| {
                        entry.id != me.id && !entry.unavailable && !entry.quiet_deferred
                    })
                    .fold((0, measured.now_ms), |(count, since), entry| {
                        (count + 1, since.min(entry.since_ms))
                    });
                if count > 0 {
                    queue = Some((count, measured.now_ms.saturating_sub(since)));
                }
            }
            match &decision {
                // only a one-shot heavy check releases its queue place.
                // explicit waiters and service provisioning keep their order
                // and report the blocker through `tm machine windows`.
                Decision::Wait(_) if one_shot => {
                    state.pending.retain(|entry| entry.id != me.id);
                }
                Decision::Wait(reason) => {
                    if let Some(entry) = state.pending.iter_mut().find(|entry| entry.id == me.id) {
                        entry.waiting_for = Some(reason.clone());
                        entry.record_quiet_blocker(
                            heavy_quiet_blocker.filter(|_| decision == queued_decision),
                            measured.now_ms,
                        );
                        entry.noise_wait = noise_wait;
                        entry.alone_since_ms = alone_since_ms;
                        entry.unavailable = unavailable;
                        entry.quiet_deferred = quiet_deferred;
                    }
                }
                _ => state.pending.retain(|entry| entry.id != me.id),
            }
            if decision == Decision::Grant {
                if let Some(head) =
                    windows::quiet_backfill_head(&view, me, admission_policy, &measured)
                {
                    state.quiet_backfilled_head = Some(head.to_owned());
                }
                // stamp the actual grant time, distinct from the request's
                // arrival: a grant that queued reports its held age from
                // here, so queued time never counts as held time.
                let mut granted = me.clone();
                granted.quiet_wait = None;
                granted.quiet_deferred = false;
                granted.granted_ms = Some(crate::events::now_ms());
                if borrowing {
                    granted.lease_ms =
                        lend_max.map(|cap| granted.lease_ms.map_or(cap, |lease| lease.min(cap)));
                }
                if kind == WindowKind::Quiet
                    && let Some(cap_ms) = measured.host.admission.quiet_max_lease_ms()
                {
                    granted.lease_ms =
                        Some(granted.lease_ms.map_or(cap_ms, |lease| lease.min(cap_ms)));
                }
                // the ancestor's grant becomes this one under the same lock.
                if let Some(ancestor) = &me.successor_of {
                    state.grants.retain(|grant| grant.id != *ancestor);
                    if let Some(monitor) = quiet_admission.as_mut() {
                        granted.members = monitor.take_prepared_members();
                    }
                }
                if kind == WindowKind::Heavy {
                    windows::record_quiet_yield(state, &granted, &policy, measured.now_ms);
                }
                admitted = Some(granted.clone());
                state.grants.push(granted);
            }
            decision
        })?;
        queued |= answer.is_some();
        match answer {
            Some(_) => gate_busy_since = None,
            None => {
                gate_busy_since.get_or_insert_with(Instant::now);
            }
        }
        // a merely busy gate says nothing about capacity: a one-shot heavy
        // keeps asking until the owner looks stuck instead of refusing.
        let gate_stuck = gate_busy_since.is_some_and(|since| since.elapsed() >= windows::GATE_WAIT);
        let mut decision = answer.clone().unwrap_or_else(|| {
            Decision::Wait(match windows::gate_holder() {
                Some(holder) => format!("the admission gate is locked by {holder}"),
                None => "the admission gate is locked by another process".into(),
            })
        });
        for pgid in orphans {
            eprintln!("[tm window] ending maintenance group {pgid} whose scheduler exited");
            crate::pty::end_process_group(pgid);
        }
        // a burst can fill one short sample: a cpu-idle wait is confirmed
        // over the configured window before it refuses or waits on.
        if on_cpu_idle && !confirming && configured.heavy_idle_confirm_ms > 0 {
            let window = Duration::from_millis(configured.heavy_idle_confirm_ms);
            if let Some(left) = time_left().filter(|left| *left <= window) {
                // keep the queue place until expiry without deciding on a partial sample.
                std::thread::sleep(left);
                decision = expired();
            } else {
                confirmed_idle = cpu_window.confirm(window);
                if confirmed_idle.is_some() {
                    continue;
                }
            }
        }
        let report_queue = || {
            if let Some((count, age)) = queue {
                eprintln!(
                    "[tm window] {} has {count} pending besides this request. Oldest wait {}.",
                    machine.label,
                    crate::commands::wait::format_duration_ms(age)
                );
            }
        };
        let not_admitted = || {
            if one_shot {
                report_queue();
                eprintln!(
                    "[tm window] {} declined this request. Add --wait before -- in your original tm run to queue, removing --param wait=false if set. Use --wait-timeout for admission and --max for execution.",
                    machine.label
                );
                if prepare.is_some() {
                    eprintln!("[tm window] preparation already ran. A new request repeats it.");
                }
            }
            report_window_timing(kind, started.elapsed(), None);
            if can_compare {
                suggest_capacity(machine.id(), placement.target, &me, priority, false);
            }
        };
        match decision {
            Decision::Grant => {
                me = admitted.expect("granted window");
                max = me.lease_ms.map(Duration::from_millis);
                if me.borrowed_quiet {
                    eprintln!(
                        "[tm window] quiet host lent for {}s",
                        max.expect("lent lease").as_secs_f64()
                    );
                }
                break;
            }
            Decision::Unavailable(reason) => {
                eprintln!("[tm window] {} host ineligible: {reason}", kind.as_str());
                not_admitted();
                return Ok(EXIT_TIMED_OUT);
            }
            Decision::Refuse(reason) => {
                eprintln!("[tm window] {} refused: {reason}", kind.as_str());
                return Ok(refusal_code);
            }
            // service provisioning polls through waits like --wait instead of
            // refusing at once, still bounded by --timeout.
            Decision::Wait(_) if answer.is_none() && !gate_stuck && one_shot && !timed_out() => {
                continue;
            }
            Decision::Wait(reason) if one_shot => {
                eprintln!("[tm window] heavy refused now: {reason}");
                not_admitted();
                return Ok(EXIT_TIMED_OUT);
            }
            Decision::Wait(reason) => {
                // held and waiting ages tick every poll; only a new blocker
                // is news to the log.
                let blocker: String = reason.chars().filter(|c| !c.is_ascii_digit()).collect();
                if blocker != last_reason {
                    eprintln!("[tm window] waiting for {}: {reason}", kind.as_str());
                    report_queue();
                    last_reason = blocker;
                    last_wait_line = Instant::now();
                } else if last_wait_line.elapsed() >= WAIT_HEARTBEAT {
                    // an unchanged blocker still reports once a minute, so a
                    // caller can tell a held job from a running quiet one.
                    eprintln!(
                        "[tm window] still waiting for {} after {}s: {reason}",
                        kind.as_str(),
                        started.elapsed().as_secs()
                    );
                    last_wait_line = Instant::now();
                }
                if can_compare && last_elsewhere.elapsed() >= ELSEWHERE_INTERVAL {
                    suggest_capacity(machine.id(), placement.target, &me, priority, true);
                    last_elsewhere = Instant::now();
                }
                if answer.is_some() && !confirming {
                    std::thread::sleep(poll_wait());
                }
                if timed_out() {
                    // a request left behind by a busy gate is pruned once
                    // this process exits, so leaving never waits on the gate.
                    if queued {
                        windows::try_gate(POLL, |state| {
                            state.pending.retain(|entry| entry.id != me.id)
                        })?;
                    }
                    let queued_for = started.elapsed();
                    eprintln!(
                        "[tm window] gave up waiting for {} on {} after {}s",
                        kind.as_str(),
                        machine.label,
                        queued_for.as_secs()
                    );
                    not_admitted();
                    return Ok(EXIT_TIMED_OUT);
                }
            }
        }
    }
    let queued_for = started.elapsed();
    let wait_deadline = wait_progress
        .filter(|progress| progress.reported)
        .and_then(|mut progress| progress.report());
    // a grant whose declared execution no longer fits its outer `tm wait` deadline runs under a tighter bound instead of refusing: the cap is the outer remainder minus teardown, so the inner bound fires first with its own receipt, never an outer kill mid-execution. only a remainder that cannot tear down cleanly releases the grant without starting. a validated independent launcher is exempt: it is a detached session leader the observer's deadline kill cannot reach, its own `--max` bounds it through its wrapper, and the inherited deadline names the observer's budget, never its own.
    if !independent {
        match outer_budget_check(max, wait_deadline) {
            OuterBudget::Fit => {}
            OuterBudget::Capped { remaining, capped } => {
                eprintln!(
                    "[tm window] {} granted after {}s with only {}s left of the outer wait deadline; capping execution to {}s so the outer deadline bounds the command (declared {})",
                    kind.as_str(),
                    queued_for.as_secs(),
                    remaining.as_secs(),
                    capped.as_secs(),
                    max.map_or_else(
                        || "unbounded".into(),
                        |limit| format!("{}s", limit.as_secs())
                    ),
                );
                max = Some(capped);
            }
            OuterBudget::Refuse(shortfall) => {
                let queued_secs = queued_for.as_secs();
                match max {
                    Some(limit) => {
                        eprintln!(
                            "[tm window] {} granted after {}s but only {}s remain of the outer wait deadline (needs {}s execution plus {}s teardown); command never started",
                            kind.as_str(),
                            queued_secs,
                            shortfall.remaining.as_secs(),
                            limit.as_secs(),
                            OUTER_DEADLINE_MARGIN.as_secs()
                        );
                        eprintln!(
                            "[tm window] size the outer wait past {}s (queued plus execution plus teardown) or retry when the queue is shorter",
                            queued_secs + limit.as_secs() + OUTER_DEADLINE_MARGIN.as_secs()
                        );
                    }
                    None => {
                        eprintln!(
                            "[tm window] {} granted after {}s but only {}s remain of the outer wait deadline (needs {}s to start); command never started",
                            kind.as_str(),
                            queued_secs,
                            shortfall.remaining.as_secs(),
                            OUTER_DEADLINE_MARGIN.as_secs()
                        );
                        eprintln!(
                            "[tm window] retry when the queue is shorter, or with a longer outer wait"
                        );
                    }
                }
                eprintln!(
                    "{}",
                    outer_budget_phase_line(
                        kind,
                        queued_for,
                        shortfall.remaining,
                        shortfall.needed
                    )
                );
                windows::with_gate(|state| {
                    state.grants.retain(|entry| entry.id != me.id);
                    state.released.retain(|entry| entry.id != me.id);
                })?;
                return Ok(EXIT_TIMED_OUT);
            }
        }
    }
    if let Some(budget) = policy.heavy_memory_mib {
        let booked = windows::memory_reservation(&me, budget, &policy);
        if booked > 0 && me.expected_memory_mib == Some(booked) && booked != me.memory_mib {
            eprintln!(
                "[tm window] books {booked} MiB of memory, from what earlier runs of this job needed"
            );
        } else if booked > 0 && me.memory_mib == 0 {
            eprintln!(
                "[tm window] default memory reservation: {booked} MiB; set the job's reservation with tm run --param memory_mib=MIB"
            );
        }
    }
    if beside_idle {
        eprintln!(
            "[tm window] admitted beside a heavy job idle for {}m",
            configured.idle_heavy_lend_ms / 60_000
        );
    }
    let result = (|| {
        let lease_ms = max.map(|limit| limit.as_millis() as u64);
        if lease_ms != me.lease_ms {
            me.lease_ms = lease_ms;
            windows::with_gate(|state| {
                if let Some(grant) = state.grants.iter_mut().find(|grant| grant.id == me.id) {
                    grant.lease_ms = lease_ms;
                }
            })?;
        }
        if no_cpu_pause {
            // refresh after a wait; refusal still releases the acquired grant below.
            authorize_no_cpu_pause()?;
            eprintln!(
                "[tm window] admitted with CPU pauses disabled for this job; accounting and cleanup remain active"
            );
        }
        run_command(
            kind,
            local,
            no_cpu_pause,
            wait,
            &policy,
            &me,
            max,
            queued_for,
            command,
            launcher,
            handoff.is_some(),
            wait_deadline,
            signals,
        )
    })();
    // the command's own outcome stands: a gate starved past its wait leaves this grant to the next
    // gate call, which drops entries whose process is gone.
    if let Err(error) = windows::with_gate(|state| {
        state.grants.retain(|entry| entry.id != me.id);
        state.released.retain(|entry| entry.id != me.id);
    }) {
        eprintln!("[tm window] grant left for the next gate call to drop: {error:#}");
    }
    result
}

const RED_QUEUE: Duration = Duration::from_secs(5 * 60);
const RED_WALL: Duration = Duration::from_secs(20 * 60);

fn report_window_timing(kind: WindowKind, queued: Duration, ran: Option<Duration>) {
    let wall = queued + ran.unwrap_or_default();
    let over = match (queued > RED_QUEUE, wall > RED_WALL) {
        (true, true) => " (queue over 5m, wall over 20m)",
        (true, false) => " (queue over 5m)",
        (false, true) => " (wall over 20m)",
        (false, false) => "",
    };
    let kind = kind.as_str();
    match ran {
        Some(ran) => eprintln!(
            "[tm window] {kind} window released: queued {}s, command ran {}s, wall {}s{over}",
            queued.as_secs(),
            ran.as_secs(),
            wall.as_secs(),
        ),
        None => eprintln!(
            "[tm window] {kind} not admitted: queued {}s, command never started{over}",
            queued.as_secs()
        ),
    }
    if !over.is_empty() && std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        eprintln!(
            "::warning::[iteration] tm {kind} window wall {}ms, queue {}ms{over}",
            wall.as_millis(),
            queued.as_millis(),
        );
    }
}

/// terminal evidence for a grant whose child never spawned: admitted, but the
/// command start was never observed. the spawn error follows at the call site.
fn spawn_failure_phase_line(kind: WindowKind, queued: Duration) -> String {
    format!(
        "[tm window] {} granted but the command never started ({}s queued)",
        kind.as_str(),
        queued.as_secs()
    )
}

/// teardown headroom a command started under `tm wait` must leave beyond its
/// own `--max`: the TERM grace is 5s, then reap and grant release. starting
/// with less races the outer kill mid-teardown and loses the release line.
const OUTER_DEADLINE_MARGIN: Duration = Duration::from_secs(10);

/// why granted work cannot start under an outer `tm wait` deadline: the
/// remaining outer time against the execution plus teardown it needs.
#[derive(Debug, PartialEq, Eq)]
struct OuterBudgetShortfall {
    remaining: Duration,
    needed: Duration,
}

/// what an outer `tm wait` deadline leaves for this grant's execution: the
/// declared bound fits, or it is capped to the remainder minus teardown so
/// the outer deadline bounds the actual command, or not even teardown fits
/// and the grant is released without starting.
#[derive(Debug, PartialEq, Eq)]
enum OuterBudget {
    Fit,
    Capped {
        remaining: Duration,
        capped: Duration,
    },
    Refuse(OuterBudgetShortfall),
}

/// how `remaining_ms` of an outer `tm wait` deadline fits `max` execution
/// plus teardown. unbounded work (`None`) fits on any remaining past the
/// margin; anything less cannot even tear down cleanly. a shortfall that
/// still leaves teardown room caps the command instead of refusing it.
fn outer_budget_fit(remaining_ms: u64, max: Option<Duration>) -> OuterBudget {
    let remaining = Duration::from_millis(remaining_ms);
    let needed = max
        .unwrap_or_default()
        .saturating_add(OUTER_DEADLINE_MARGIN);
    if remaining >= needed {
        return OuterBudget::Fit;
    }
    if remaining <= OUTER_DEADLINE_MARGIN {
        return OuterBudget::Refuse(OuterBudgetShortfall { remaining, needed });
    }
    OuterBudget::Capped {
        remaining,
        capped: remaining.saturating_sub(OUTER_DEADLINE_MARGIN),
    }
}

struct WaitProgress {
    path: PathBuf,
    timeout_ms: u64,
    wall_deadline_ms: Option<u64>,
    next_report: Instant,
    reported: bool,
}

impl WaitProgress {
    fn from_env() -> Option<Self> {
        Some(Self {
            path: std::env::var_os("TM_WAIT_PROGRESS")?.into(),
            timeout_ms: std::env::var("TM_WAIT_TIMEOUT_MS").ok()?.parse().ok()?,
            wall_deadline_ms: std::env::var("TM_WAIT_WALL_DEADLINE_MS")
                .ok()
                .and_then(|raw| raw.parse().ok()),
            next_report: Instant::now(),
            reported: false,
        })
    }

    fn report(&mut self) -> Option<u64> {
        let now_ms = crate::events::now_ms();
        self.next_report =
            Instant::now() + Duration::from_millis((self.timeout_ms / 3).clamp(1, 15_000));
        std::fs::write(&self.path, "").ok()?;
        self.reported = true;
        Some(
            now_ms
                .saturating_add(self.timeout_ms)
                .min(self.wall_deadline_ms.unwrap_or(u64::MAX)),
        )
    }
}

fn outer_budget_check(max: Option<Duration>, refreshed: Option<u64>) -> OuterBudget {
    let deadline_ms = refreshed.or_else(|| {
        let raw = std::env::var("TM_WAIT_DEADLINE_MS").ok()?;
        raw.trim().parse::<u64>().ok()
    });
    let Some(deadline_ms) = deadline_ms else {
        return OuterBudget::Fit;
    };
    outer_budget_fit(deadline_ms.saturating_sub(crate::events::now_ms()), max)
}

/// terminal evidence for a grant released before its command started: the
/// queue consumed the outer `tm wait` budget, so the declared execution no
/// longer fits inside it.
fn outer_budget_phase_line(
    kind: WindowKind,
    queued: Duration,
    remaining: Duration,
    needed: Duration,
) -> String {
    format!(
        "[tm window] {} outer budget exhausted: queued {}s, outer remaining {}s, needed {}s, command never started",
        kind.as_str(),
        queued.as_secs(),
        remaining.as_secs(),
        needed.as_secs()
    )
}

/// a `--timeout` duration as whole dispatcher seconds, rounded up: the
/// dispatchers take integer seconds, and a sub-second bound still bounds.
fn dispatcher_timeout_secs(timeout: Option<&str>) -> Result<Option<u64>> {
    let Some(timeout) = timeout else {
        return Ok(None);
    };
    let ms = crate::timeutil::parse_duration_ms(timeout)?;
    Ok(Some(ms.div_ceil(1000).max(1)))
}

/// nearest `.team-machine/execution.json` from the working directory to the git root.
fn project_execution_configured() -> bool {
    let Ok(mut directory) = std::env::current_dir() else {
        return false;
    };
    loop {
        if directory.join(".team-machine/execution.json").is_file() {
            return true;
        }
        // a worktree's `.git` is a file. stop at this checkout either way.
        if directory.join(".git").exists() {
            return false;
        }
        if !directory.pop() {
            return false;
        }
    }
}

/// preserve the window contract across automatic execution, including a route
/// back to local admission. admission timeout and command max are independent.
#[allow(clippy::too_many_arguments)]
fn portable_request(
    cores: u32,
    narrow: bool,
    service: bool,
    timing: (Option<&str>, bool),
    max: Option<&str>,
    terms: &GrantTerms,
    command: &[String],
) -> Result<crate::commands::execution::ExecRequest> {
    let mut params = std::collections::BTreeMap::new();
    for (name, enabled) in [("wait", timing.1), ("narrow", narrow), ("service", service)] {
        if enabled {
            params.insert(name.into(), "true".into());
        }
    }
    for (name, value) in [("admission_timeout_ms", timing.0), ("max_ms", max)] {
        if let Some(value) = value {
            params.insert(
                name.into(),
                crate::timeutil::parse_duration_ms(value)?.to_string(),
            );
        }
    }
    if let Some(profile) = &terms.profile {
        params.insert("profile".into(), profile.clone());
    }
    if let Some(priority) = terms.priority {
        params.insert("priority".into(), priority.to_string());
    }
    if let Some(memory_mib) = terms.memory_mib {
        params.insert("memory_mib".into(), memory_mib.to_string());
    }
    if !terms.scopes.is_empty() {
        params.insert("scopes".into(), serde_json::to_string(&terms.scopes)?);
    }
    if let Some(boost_file) = &terms.boost_file {
        params.insert(
            "boost_file".into(),
            boost_file.to_string_lossy().into_owned(),
        );
    }
    Ok(crate::commands::execution::ExecRequest {
        machine: None,
        pool: None,
        local: false,
        cores: (cores > 0).then_some(cores),
        kind: None,
        params,
        cwd: None,
        timeout: None,
        local_command_timeout: None,
        permissions: None,
        wait_stdin: false,
        command: command.to_vec(),
    })
}

/// the dispatcher invocation for a mac build: the requested cores,
/// timeout and wait ride along, so remote admission honors them instead of
/// the dispatcher's own fail-fast default (4 cores, 48 minutes, no wait).
fn mac_routed_command(
    dispatcher: &Path,
    prefix: &str,
    cores: u32,
    timeout_secs: Option<u64>,
    wait: bool,
    command: &[String],
) -> Vec<String> {
    let mut routed = vec![
        "bash".to_string(),
        dispatcher.to_string_lossy().into_owned(),
        "--mac".to_string(),
    ];
    if cores > 0 {
        routed.extend(["--cores".to_string(), cores.to_string()]);
    }
    if let Some(secs) = timeout_secs {
        routed.extend(["--timeout".to_string(), secs.to_string()]);
    }
    if wait {
        routed.push("--wait".to_string());
    }
    routed.extend([
        "--".to_string(),
        "bash".to_string(),
        "-c".to_string(),
        r#"cd -- "$1" && shift && exec "$@""#.to_string(),
        "tm-window-cwd".to_string(),
        if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        },
    ]);
    routed.extend_from_slice(command);
    routed
}

/// a Mac build runs through the configured mac dispatcher from the checkout
/// root: this Mac in place while it is half idle, otherwise a copy of the
/// checkout on the idlest eligible Mac. the job starts in the caller's
/// directory. with no dispatcher configured the build stays on this machine.
fn mac_route(
    command: &[String],
    cores: u32,
    timeout: Option<&str>,
    wait: bool,
) -> Result<std::result::Result<Vec<String>, String>> {
    let cwd = std::env::current_dir().context("reading the working directory")?;
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&cwd)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let Some(root) = git(&["rev-parse", "--show-toplevel"]) else {
        return Ok(Err(
            "it does not run inside a git checkout, so no other Mac can copy its inputs".into(),
        ));
    };
    if !std::path::Path::new(&root).join("bun.lock").is_file() {
        return Ok(Err(format!(
            "{root} has no bun.lock, so another Mac cannot install its dependencies"
        )));
    }
    let prefix = git(&["rev-parse", "--show-prefix"]).unwrap_or_default();
    let Some(dispatcher) = mac_dispatcher() else {
        return Ok(Err(
            "no mac dispatcher is configured, so the build stays on this machine".into(),
        ));
    };
    eprintln!(
        "[tm window] Mac build: runs here in place while this Mac is half idle, otherwise on the idlest eligible Mac; files it writes on another Mac come back only through .remote-out/"
    );
    std::env::set_current_dir(&root).with_context(|| format!("entering {root}"))?;
    let routed = mac_routed_command(
        &dispatcher,
        &prefix,
        cores,
        dispatcher_timeout_secs(timeout)?,
        wait,
        command,
    );
    Ok(Ok(routed))
}

const RUNTIME_THREAD_BUDGET_VARS: &[&str] = &[
    "JOBS",
    "GOMAXPROCS",
    "RAYON_NUM_THREADS",
    "TOKIO_WORKER_THREADS",
];

/// a budget variable equal to the inherited cpu budget came from that budget, not the caller.
fn caller_budget_var(name: &str) -> bool {
    std::env::var_os(name)
        .is_some_and(|val| Some(&val) != std::env::var_os("TM_EXEC_CPU_CORES").as_ref())
}

#[cfg(not(target_os = "macos"))]
fn agent_scope(pid: u32) -> Option<PathBuf> {
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let (parent, scope) = path.split_once("/app-tmremote.slice/")?;
    let unit = scope.split('/').next()?;
    Some(format!("/sys/fs/cgroup/{parent}/app-tmremote.slice/{unit}").into())
}

#[cfg(not(target_os = "macos"))]
fn agent_slice_wait(
    state: &windows::WindowState,
    me: &WindowEntry,
    policy: &crate::config_engine::MachinePolicy,
) -> Option<String> {
    let budget = policy.heavy_memory_mib.unwrap_or_default();
    let requested = windows::memory_reservation(me, budget, policy);
    if requested == 0 {
        return None;
    }
    let scope = agent_scope(me.holder_pid)?;
    let slice = scope.parent()?;
    let bytes = |path: PathBuf| {
        std::fs::read_to_string(path)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
    };
    let limit = ["memory.high", "memory.max"]
        .into_iter()
        .filter_map(|file| bytes(slice.join(file)))
        .min()?;
    // reserve each grant's full peak until it moves to its own scope,
    // then only the part not already charged to memory.current.
    let mut reserved = 0u64;
    for grant in &state.grants {
        if grant.id == me.id || me.successor_of.as_ref() == Some(&grant.id) {
            continue;
        }
        let peak = windows::memory_reservation(grant, budget, policy);
        if peak == 0 {
            continue;
        }
        let Some(holder) =
            agent_scope(grant.holder_pid).filter(|path| path.parent() == Some(slice))
        else {
            continue;
        };
        let used = grant
            .pgid
            .and_then(agent_scope)
            .filter(|path| path != &holder && path.parent() == Some(slice))
            .and_then(|path| bytes(path.join("memory.current")))
            .unwrap_or_default();
        reserved = reserved.saturating_add(peak.saturating_sub(used >> 20));
    }
    let current = bytes(slice.join("memory.current"))?;
    let free = (limit.saturating_sub(current) >> 20).saturating_sub(reserved);
    (requested > free).then(|| format!(
        "agent slice has {free} MiB free after {reserved} MiB outstanding, under the {requested} MiB requested"
    ))
}

/// oom kills in the agent shell slice, which counts every scope inside it; a
/// grant's own scope is gone by the time its command has exited.
#[cfg(not(target_os = "macos"))]
fn agent_slice_oom_kills(slice: &Path) -> Option<u64> {
    std::fs::read_to_string(slice.join("memory.events"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill ")?.trim().parse().ok())
}

/// a heavy grant inside a delegated ci runner service runs in its own leaf beside the
/// listener's, held to its cores the way an agent shell's grant is.
#[cfg(not(target_os = "macos"))]
struct RunnerLeaf(std::path::PathBuf);

#[cfg(not(target_os = "macos"))]
impl Drop for RunnerLeaf {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[cfg(not(target_os = "macos"))]
fn runner_grant_leaf(kind: WindowKind, cores: u32, id: &str) -> Result<Option<RunnerLeaf>> {
    if kind != WindowKind::Heavy || cores == 0 {
        return Ok(None);
    }
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")?;
    let Some(service) = cgroup.lines().find_map(|line| {
        let (slice, unit) = line.strip_prefix("0::/")?.split_once('/')?;
        // never move a job out of a memory-bounded child scope.
        let service = unit.strip_suffix("/runner")?;
        (matches!(slice, "system.slice" | "runners.slice")
            && !service.contains('/')
            && service.starts_with("actions.runner.")
            && service.ends_with(".service"))
        .then(|| format!("/sys/fs/cgroup/{slice}/{service}"))
    }) else {
        return Ok(None);
    };
    // an undelegated service keeps its processes at its root and cannot hold a leaf.
    let controllers = std::fs::read_to_string(format!("{service}/cgroup.subtree_control"))?;
    if !controllers.split_whitespace().any(|name| name == "cpu") {
        return Ok(None);
    }
    // a killed holder, or one whose command outlived it, never removed its leaf.
    for entry in std::fs::read_dir(&service).into_iter().flatten().flatten() {
        let holder = entry.file_name().to_str().and_then(|name| {
            let (pid, _) = name.strip_prefix("tm-window-")?.split_once('-')?;
            pid.parse().ok()
        });
        if holder.is_some_and(|pid| !crate::governor::pid_alive(pid)) {
            let _ = std::fs::remove_dir(entry.path());
        }
    }
    let leaf = RunnerLeaf(format!("{service}/tm-window-{id}").into());
    std::fs::create_dir(&leaf.0)?;
    std::fs::write(
        leaf.0.join("cpu.max"),
        format!("{} 100000", u64::from(cores) * 100_000),
    )?;
    std::fs::write(leaf.0.join("memory.swap.max"), "0")?;
    Ok(Some(leaf))
}

#[derive(Debug, PartialEq, Eq)]
enum AncestorAdmission {
    Reuse(WindowKind),
    Refuse(&'static str),
    Admit,
}

fn cpu_max_covers(limit: &str, cores: u32) -> bool {
    let Some((quota, period)) = limit.trim().split_once(' ') else {
        return false;
    };
    if quota == "max" {
        return true;
    }
    let (Ok(quota), Ok(period)) = (quota.parse::<u128>(), period.parse::<u128>()) else {
        return false;
    };
    period > 0 && u128::from(cores) * period <= quota
}

fn linux_scope_covers(
    cores: u32,
    memory_mib: Option<u64>,
    scopes: &[String],
    terms: &GrantTerms,
) -> bool {
    let Some(scope) = std::env::var_os("LINUX_BUILD_SCOPE") else {
        return false;
    };
    let cgroup = std::path::Path::new("/sys/fs/cgroup").join(scope);
    let cpu_covers = cores == 0
        || (std::env::var("TM_EXEC_CPU_CORES")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .is_some_and(|reserved| cores <= reserved)
            && std::fs::read_to_string(cgroup.join("cpu.max"))
                .ok()
                .is_some_and(|limit| cpu_max_covers(&limit, cores)));
    // memory.max bounds use but the scope reserves a separately learned peak.
    scopes.is_empty()
        && terms.priority.is_none()
        && terms.profile.is_none()
        && terms.boost_file.is_none()
        && cpu_covers
        && memory_mib.is_none()
}

/// whether a request names any admission term of its own.
fn requests_terms(
    cores: u32,
    memory_mib: Option<u64>,
    scopes: &[String],
    terms: &GrantTerms,
) -> bool {
    cores > 0
        || memory_mib.is_some()
        || !scopes.is_empty()
        || terms.priority.is_some()
        || terms.profile.is_some()
        || terms.boost_file.is_some()
}

/// why a nested request cannot ride its native ancestor's grant: reuse takes
/// no capacity of its own, so a term the ancestor does not already cover would
/// be dropped silently. the ancestor bounds cores, memory, scopes and priority;
/// launcher, nice and boost apply only to a fresh grant.
fn nested_refusal(
    cores: u32,
    memory_mib: Option<u64>,
    scopes: &[String],
    terms: &GrantTerms,
    profile: Option<&crate::config_engine::WindowProfile>,
    grant: &WindowEntry,
) -> Option<String> {
    if terms.boost_file.is_some() {
        return Some("a boost applies to a new grant, not a reused ancestor grant".into());
    }
    if grant.profile != terms.profile
        && let Some(profile) = profile
        && (!profile.launcher.is_empty() || profile.nice.is_some())
    {
        return Some(format!(
            "profile {} sets a launcher or nice that only a new grant applies",
            terms.profile.as_deref().unwrap_or_default()
        ));
    }
    // a quiet ancestor already excludes everything else.
    if grant.kind != WindowKind::Heavy {
        return None;
    }
    if cores > grant.cores {
        return Some(format!(
            "{cores} cores exceed the ancestor grant's {}",
            grant.cores
        ));
    }
    if memory_mib.is_some_and(|mib| mib > grant.memory_mib) {
        return Some("memory reservation exceeds the ancestor grant's".into());
    }
    if let Some(scope) = scopes.iter().find(|scope| {
        !grant
            .scopes
            .iter()
            .any(|held| windows::scope_covers(held, scope))
    }) {
        return Some(format!("scope {scope} is not held by the ancestor grant"));
    }
    if terms
        .priority
        .is_some_and(|priority| priority > grant.priority)
    {
        return Some("priority exceeds the ancestor grant's".into());
    }
    None
}

fn ancestor_admission(kind: WindowKind) -> Result<AncestorAdmission> {
    if let Some(grant) = windows::ancestor_grant(std::process::id())? {
        let ancestor = grant.kind;
        // a host that runs narrow work beside a measurement never drains a
        // narrow grant, so the measurement inside one (an exec's setup phase)
        // queues for its own quiet grant beside it.
        if kind == WindowKind::Quiet
            && ancestor == WindowKind::Heavy
            && (grant.narrow || grant.resource_sized)
            && windows::configured_local_policy()?.quiet_admits_narrow
        {
            return Ok(AncestorAdmission::Admit);
        }
        if kind == WindowKind::Quiet && ancestor != WindowKind::Quiet {
            return Ok(AncestorAdmission::Refuse(
                "cannot acquire a quiet window inside a heavy window; release the parent grant before requesting quiet isolation",
            ));
        }
        return Ok(AncestorAdmission::Reuse(ancestor));
    }
    // an external holder's strength is unknown: it can lend heavy capacity, never
    // a quiet window, so wrapping a lane holder around `window run` takes one grant.
    if external_ancestor().is_some() {
        return Ok(match kind {
            WindowKind::Heavy => AncestorAdmission::Reuse(WindowKind::Heavy),
            WindowKind::Quiet => AncestorAdmission::Refuse(
                "cannot acquire a quiet window inside external capacity of unknown isolation; release it first",
            ),
        });
    }
    // an inherited TM_WINDOW marker with no verified ancestor (a stage after
    // `tm machine grant release`, or a daemon detached from its job) confers nothing,
    // so it queues for its own grant like an unmarked process.
    if kind == WindowKind::Quiet
        && std::env::var("REMOTE_MAC_SLOT_HELD").ok().as_deref() == Some("1")
    {
        return Ok(AncestorAdmission::Refuse(
            "cannot acquire a quiet window inside a mac build slot; release the slot and run the measurement in its own quiet window",
        ));
    }
    Ok(AncestorAdmission::Admit)
}

fn exec_in_place(
    command: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> Result<i32> {
    let mut cmd = std::process::Command::new(&command[0]);
    cmd.args(&command[1..]);
    for (key, value) in env {
        cmd.env(key, value);
    }
    if let Some(path) = crate::process_env::prepend_mise_shims(std::env::var_os("PATH")) {
        cmd.env("PATH", path);
    }
    cmd.env(
        crate::process_env::MISE_TRUSTED_CONFIG_PATHS_ENV,
        crate::process_env::mise_trusted_config_paths(&std::env::current_dir()?),
    );
    let error = cmd.exec();
    Err(error).with_context(|| format!("exec {}", command[0]))
}

fn local_heavy_environment(
    kind: WindowKind,
    local: bool,
) -> Result<std::collections::BTreeMap<String, String>> {
    if kind == WindowKind::Heavy && local {
        Ok(crate::config_engine::runtime_global_engine()?
            .windows
            .local_heavy_environment
            .clone())
    } else {
        Ok(Default::default())
    }
}

fn apply_window_env(
    child: &mut std::process::Command,
    kind: WindowKind,
    heavy_data_dir: Option<&std::path::Path>,
    environment: &std::collections::BTreeMap<String, String>,
) {
    child.envs(environment);
    child.env("TM_WINDOW", kind.as_str());
    if let Some(dir) = heavy_data_dir {
        child.env("TM_HEAVY_DATA_DIR", dir);
    }
}

/// Run the command as the leader of its own process group, give that group
/// the terminal when this process has it, forward termination signals, and
/// end whatever is left of the group before returning.
#[allow(clippy::too_many_arguments)]
fn run_command(
    kind: WindowKind,
    local: bool,
    no_cpu_pause: bool,
    wait: bool,
    policy: &crate::config_engine::MachinePolicy,
    me: &WindowEntry,
    max: Option<Duration>,
    queued: Duration,
    command: &[String],
    launcher: Option<libc::pid_t>,
    handed_off: bool,
    wait_deadline: Option<u64>,
    mut signals: signal_hook::iterator::Signals,
) -> Result<i32> {
    let mut deadline = max
        .map(|lease| {
            let held =
                Duration::from_millis(windows::held_ms(me, crate::events::now_ms()).unwrap_or(0));
            Instant::now()
                .checked_add(lease.saturating_sub(held))
                .context("window lease is too long")
        })
        .transpose()?;
    // a profile's launcher classifies CPU/QoS for the command; the grant and
    // process group stay ours.
    let launched: Vec<String>;
    let command = match profile_of(me).map(|p| p.launcher).filter(|l| !l.is_empty()) {
        Some(launcher) => {
            launched = launcher
                .into_iter()
                .chain(command.iter().cloned())
                .collect();
            &launched[..]
        }
        None => command,
    };
    let mut release = (!me.borrowed_quiet)
        .then(|| phase_release::Listener::bind(me))
        .transpose()?;
    let mut phase_released = false;
    let terminal = Terminal::owned();
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        eprintln!(
            "[tm window] {} lease expired before the command started",
            kind.as_str()
        );
        return Ok(124);
    }
    if let Some(signal) = signals.pending().next() {
        return Ok(128 + signal);
    }
    // the shell execs and then waits. a blocking pre_exec never reaches exec,
    // so Command::spawn waits forever and the parent never releases the pipe.
    // the fork watch arms on the shell pid before the real command runs.
    #[cfg(target_os = "macos")]
    let (mut child, hold) = crate::pty::command_with_fork_watch_hold(
        std::ffi::OsStr::new(&command[0]),
        &command[1..],
        terminal.restore.is_some(),
    );
    #[cfg(not(target_os = "macos"))]
    let memory_max_mib = profile_of(me)
        .and_then(|profile| profile.narrow_memory_max_mib)
        .filter(|_| me.memory_mib == 0 && windows::light_heavy(me))
        .map(std::num::NonZeroU64::get);
    #[cfg(not(target_os = "macos"))]
    let agent = agent_scope(me.holder_pid);
    #[cfg(not(target_os = "macos"))]
    let oom_kills = || agent.as_deref()?.parent().and_then(agent_slice_oom_kills);
    #[cfg(not(target_os = "macos"))]
    let oom_kills_before = memory_max_mib.and_then(|_| oom_kills());
    // a heavy agent grant runs beside the original shell, with its own CPU budget.
    #[cfg(not(target_os = "macos"))]
    let mut child = if kind == WindowKind::Heavy && me.cores > 0 && agent.is_some() {
        let mut child = std::process::Command::new("systemd-run");
        child
            .args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--expand-environment=no",
                "--slice=app-tmremote.slice",
                "-p",
                "MemorySwapMax=0",
                "-p",
            ])
            .arg(format!("CPUQuota={}%", u64::from(me.cores) * 100));
        if let Some(mib) = memory_max_mib {
            child.arg("-p").arg(format!("MemoryMax={mib}M"));
        }
        child.arg("--").args(command);
        child
    } else {
        let mut child = std::process::Command::new(&command[0]);
        child.args(&command[1..]);
        child
    };
    #[cfg(not(target_os = "macos"))]
    let _runner_leaf = match runner_grant_leaf(kind, me.cores, &me.id)? {
        Some(leaf) => {
            use std::os::unix::ffi::OsStrExt;
            let procs = std::ffi::CString::new(leaf.0.join("cgroup.procs").as_os_str().as_bytes())?;
            // safety: only async-signal-safe calls between fork and exec.
            unsafe {
                child.pre_exec(move || {
                    let fd = libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                    if fd < 0 || libc::write(fd, b"0".as_ptr().cast(), 1) != 1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(fd);
                    Ok(())
                });
            }
            Some(leaf)
        }
        None => None,
    };
    #[cfg(not(target_os = "macos"))]
    {
        if terminal.restore.is_some() {
            // the child takes the terminal for its new group before it execs, so
            // the command can never read it from the background and stop on
            // SIGTTIN; a job-control shell does the same.
            // safety: only async-signal-safe calls between fork and exec.
            unsafe {
                child.pre_exec(|| {
                    let previous = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                    libc::tcsetpgrp(0, libc::getpgrp());
                    libc::signal(libc::SIGTTOU, previous);
                    Ok(())
                });
            }
        }
    }
    // landing and release work keeps the default: niced, its granted cores go to any plain command.
    #[cfg(target_os = "macos")]
    if kind == WindowKind::Heavy && me.priority < UNNICED_PRIORITY {
        // lower scheduling priority is inherited; excess CPU reserves later capacity.
        unsafe {
            child.pre_exec(|| {
                let priority = libc::getpriority(libc::PRIO_PROCESS, 0).max(10);
                if libc::setpriority(libc::PRIO_PROCESS, 0, priority) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // a configured profile's niceness replaces the default and fails the start
    // when it cannot be applied, so a declared policy never silently lapses.
    if let Some(nice) = profile_of(me).and_then(|p| p.nice) {
        // safety: setpriority is async-signal-safe.
        unsafe {
            child.pre_exec(move || {
                if libc::setpriority(libc::PRIO_PROCESS, 0, nice) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    child.process_group(0);
    let data_dir = if kind == WindowKind::Heavy {
        policy.heavy_data_dir.as_deref()
    } else {
        None
    };
    let environment = local_heavy_environment(kind, local)?;
    let mut quiet_monitor = (kind == WindowKind::Quiet).then(|| {
        let settings = window_settings();
        quiet::Monitor::start(
            settings.quiet_foreign_cores,
            settings.quiet_system_cores,
            &me.id,
            #[cfg(target_os = "macos")]
            policy.quiet_background_jobs,
        )
    });
    apply_window_env(&mut child, kind, data_dir, &environment);
    if kind == WindowKind::Heavy {
        let cores = me.cores.to_string();
        // builds and Go/Rust runtimes inherit the grant unless the caller set its own value
        for var in RUNTIME_THREAD_BUDGET_VARS {
            if !caller_budget_var(var) {
                child.env(var, &cores);
            }
        }
        child.env("TM_EXEC_CPU_CORES", cores);
    }
    child.env("TM_WINDOW_GRANT", &me.id);
    if me.independent.is_some() {
        // this producer owns its lifetime; nested work must inherit its own bound.
        child.env_remove("TM_WAIT_DEADLINE_MS");
        child.env_remove("TM_EXEC_OUTER_DEADLINE_MS");
        child.env_remove("TM_WAIT_PROGRESS");
    } else if let Some(deadline) = wait_deadline {
        child.env("TM_WAIT_DEADLINE_MS", deadline.to_string());
    }
    // nested dispatch must finish before this supervisor ends the command.
    // the supervisor starts its timer after spawn, so this estimate is
    // deliberately a little earlier and cannot extend an ancestor's bound.
    if let Some(lease_ms) = me.lease_ms {
        let deadline = me
            .granted_ms
            .expect("admitted window")
            .saturating_add(lease_ms);
        let deadline = if me.independent.is_some()
            || handed_off
            || windows::ancestor_released_quiet(std::process::id())?
        {
            deadline
        } else {
            std::env::var("TM_WINDOW_DEADLINE_MS")
                .ok()
                .and_then(|raw| raw.parse::<u64>().ok())
                .map_or(deadline, |outer| outer.min(deadline))
        };
        child.env("TM_WINDOW_DEADLINE_MS", deadline.to_string());
    }
    // an explicit --wait is the caller's opt-in to queue; a nested exec honors
    // it instead of exiting 75 on a busy remote builder.
    if wait && kind == WindowKind::Heavy {
        child.env(crate::commands::execution::NESTED_WAIT_ENV, "1");
    }
    if let Some(path) = crate::process_env::prepend_mise_shims(std::env::var_os("PATH")) {
        child.env("PATH", path);
    }
    child.env(
        crate::process_env::MISE_TRUSTED_CONFIG_PATHS_ENV,
        crate::process_env::mise_trusted_config_paths(&std::env::current_dir()?),
    );
    let command_started = Instant::now();
    let mut child = match child.spawn() {
        Ok(child) => child,
        Err(error) => {
            #[cfg(target_os = "macos")]
            if let Some((reader, writer)) = hold {
                // safety: the hold pipe's ends, closed because spawn failed.
                unsafe {
                    libc::close(reader);
                    libc::close(writer);
                }
            }
            eprintln!("{}: {error:#}", spawn_failure_phase_line(kind, queued));
            return Err(error).with_context(|| format!("start {}", command[0]));
        }
    };
    let pgid = child.id();
    // linux timeout census anchors on the live child, so a reaped pid can
    // never authorize signals. macOS records children from kevent instead.
    let child_start_ms = windows::process_started_ms(child.id());
    // identities recorded while a parent link or a descendant session still
    // exists. the fork watch catches a double-fork that reparents before the
    // next census; the census is the backstop for a fork the watch missed.
    let anchored = Arc::new(Mutex::new(HashMap::<u32, u64>::new()));
    #[cfg(target_os = "macos")]
    let mut hold_writer = {
        if let Some((reader, _)) = hold {
            // safety: the parent's copy of the read end. the child keeps its own.
            unsafe { libc::close(reader) };
        }
        hold.map(|(_, writer)| writer)
    };
    let mut watch = crate::pty::arm_fork_watch(pgid, Arc::clone(&anchored));
    #[cfg(not(target_os = "macos"))]
    let sample = |anchored: &Mutex<HashMap<u32, u64>>| {
        let Some(known) = child_start_ms else {
            return;
        };
        let Some(found) = crate::pty::anchored_window_processes(pgid, known) else {
            return;
        };
        let mut anchored = anchored.lock().unwrap_or_else(|err| err.into_inner());
        for (pid, start) in found {
            anchored.insert(pid, start);
        }
    };
    let cleanup_grace = if me.borrowed_quiet {
        Duration::ZERO
    } else {
        crate::pty::PROCESS_GROUP_GRACE
    };
    let mut stop_signal = libc::SIGTERM;
    #[cfg(target_os = "macos")]
    let mut budget = None;
    let mut deadline_exhausted = false;
    let mut launcher_lost = false;
    // every fallible operation after spawn returns here, never past teardown.
    // tracking is armed first, including while the macOS command is held.
    let outcome = (|| -> Result<Option<std::process::ExitStatus>> {
        let command_started_ms = crate::events::now_ms();
        windows::with_gate(|state| -> Result<()> {
            if let Some(grant) = state.grants.iter_mut().find(|grant| grant.id == me.id) {
                grant.pgid = Some(pgid);
                grant.command_started_ms = Some(command_started_ms);
            } else if kind == WindowKind::Quiet || me.borrowed_quiet {
                bail!("exclusive grant expired before command enrollment");
            }
            Ok(())
        })??;

        if me.independent.is_some() {
            let started =
                child_start_ms.context("independent command kernel identity unreadable")?;
            windows::with_gate(|state| -> Result<()> {
                let grant = state
                    .grants
                    .iter_mut()
                    .find(|grant| grant.id == me.id)
                    .context("independent grant disappeared before ownership transfer")?;
                let owner = grant
                    .independent
                    .as_mut()
                    .context("independent ownership request disappeared")?;
                owner.command_started_ms = started;
                Ok(())
            })??;
        }
        #[cfg(target_os = "macos")]
        if let Some(writer) = hold_writer.take() {
            // safety: closing the write end lets the enrolled shell exec the command.
            unsafe { libc::close(writer) };
        }
        if queued >= Duration::from_secs(1) {
            eprintln!(
                "[tm window] {} granted after {}s; the command is running now",
                kind.as_str(),
                queued.as_secs()
            );
        }
        #[cfg(target_os = "macos")]
        {
            budget = (kind == WindowKind::Heavy)
                .then(|| cpu::Budget::new(pgid, me.cores.max(1), Arc::clone(&anchored)));
        }
        #[cfg(target_os = "macos")]
        let (mut members, mut members_published) = (Vec::new(), None);
        let mut forks_seen = 0;
        let mut exit_event = crate::process_exit::subscribe(child.id()).ok().flatten();
        let mut exited = false;
        #[cfg(not(target_os = "macos"))]
        let mut last_census = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        loop {
            if let Some(status) = child.try_wait()? {
                break Ok(Some(status));
            }
            if let Some(listener) = release.as_ref()
                && let Some((peer, mut reply)) = listener.accept(me)?
            {
                // capture accounting before returning capacity; only a published
                // release stops it. supervision continues through the light phase.
                #[cfg(target_os = "macos")]
                let debt = budget.as_ref().map(cpu::Budget::debt_seconds);
                #[cfg(not(target_os = "macos"))]
                let debt: Option<f64> = None;
                let released = windows::with_gate(|state| {
                    let index = state.grants.iter().position(|grant| grant.id == me.id)?;
                    let handoff = me.narrow
                        && peer == pgid
                        && state.pending.iter().any(|entry| {
                            entry.kind == WindowKind::Quiet
                                && entry.successor_of.as_deref() == Some(&me.id)
                                && entry.holder_pid == peer
                                && Some(entry.holder_started_ms) == child_start_ms
                        });
                    if handoff && deadline.is_none_or(|limit| Instant::now() >= limit) {
                        return None;
                    }
                    let grant = state.grants.remove(index);
                    state.released.push(grant);
                    if !no_cpu_pause && let Some(debt) = debt {
                        state.reserve_cpu_debt(
                            &me.id,
                            me.cores.max(1),
                            debt,
                            crate::events::now_ms(),
                        );
                    }
                    Some(handoff)
                })?;
                use std::io::Write;
                if let Some(handoff) = released {
                    #[cfg(target_os = "macos")]
                    budget.take();
                    // the measurement is over: stop sampling noise and return other jobs their priority.
                    quiet_monitor = None;
                    // --max bounds the exclusive hold, which ends here.
                    if kind == WindowKind::Quiet {
                        deadline = None;
                    }
                    phase_released = true;
                    report_window_timing(kind, queued, Some(command_started.elapsed()));
                    if handoff {
                        deadline = None;
                        eprintln!(
                            "[tm window] narrow setup finished; quiet successor owns the queued workload"
                        );
                    } else {
                        eprintln!(
                            "[tm window] {} phase released; command and descendant cleanup continue",
                            kind.as_str()
                        );
                    }
                    let _ = reply.write_all(if handoff {
                        b"handed off\n"
                    } else {
                        b"released\n"
                    });
                    release = None;
                } else {
                    let _ = reply.write_all(b"refused\n");
                }
            }
            if let Some(signal) = signals.pending().next() {
                stop_signal = signal;
                eprintln!("[tm window] stop signal received; ending the command");
                break Ok(None);
            }
            if launcher_gone(launcher) {
                launcher_lost = true;
                eprintln!(
                    "[tm window] the process that launched this command is gone; ending the command"
                );
                break Ok(None);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                deadline_exhausted = true;
                eprintln!(
                    "[tm window] {} window reached its {}s limit; ending the command",
                    kind.as_str(),
                    max.unwrap_or_default().as_secs_f64()
                );
                break Ok(None);
            }
            if let Some(monitor) = quiet_monitor.as_mut() {
                monitor.tick(pgid, &anchored);
            }
            // keep detached descendants visible for quiet protection and lease recovery.
            if kind == WindowKind::Quiet || me.borrowed_quiet {
                let known: Vec<(u32, u64)> = {
                    let anchored = anchored.lock().unwrap_or_else(|err| err.into_inner());
                    if anchored.len() == forks_seen {
                        Vec::new()
                    } else {
                        forks_seen = anchored.len();
                        anchored.iter().map(|(&pid, &start)| (pid, start)).collect()
                    }
                };
                if !known.is_empty() {
                    let mut members: Vec<(u32, u64)> = known
                        .into_iter()
                        .filter(|&(pid, start)| {
                            start > 0 && windows::process_started_ms(pid) == Some(start)
                        })
                        .collect();
                    members.sort_unstable();
                    windows::with_gate(|state| {
                        if let Some(grant) = state.grants.iter_mut().find(|grant| grant.id == me.id)
                        {
                            grant.members.append(&mut members);
                            grant.members.sort_unstable();
                            grant.members.dedup();
                            grant.members.retain(|&(pid, start)| {
                                windows::process_started_ms(pid) == Some(start)
                            });
                        }
                    })?;
                }
            }
            #[cfg(target_os = "macos")]
            if let Some(budget) = budget.as_mut() {
                // accounting failures take the same teardown as every other error.
                budget.tick(watch.is_running())?;
                // other jobs' samples follow the holder and its group, so name each new descendant that left both. a busy gate is tried again next tick.
                if !me.borrowed_quiet
                    && members_published
                        .is_none_or(|at: Instant| at.elapsed() >= cpu::MEMBERS_INTERVAL)
                    && budget.detached.iter().any(|key| !members.contains(key))
                    && windows::try_gate(Duration::ZERO, |state| {
                        if let Some(grant) = state.grants.iter_mut().find(|grant| grant.id == me.id)
                        {
                            grant.members.clone_from(&budget.detached);
                        }
                    })?
                    .is_some()
                {
                    members.clone_from(&budget.detached);
                    members_published = Some(Instant::now());
                }
            }
            // macOS records forks from kevent. this census is the linux backstop;
            // on macOS it can block in a vnode read and never reach the timeout.
            #[cfg(not(target_os = "macos"))]
            if last_census.elapsed() >= Duration::from_millis(400) {
                sample(&anchored);
                last_census = Instant::now();
            }
            // the exit event ends a tick early; macos can deliver it before waitpid can reap the child.
            let tick = Duration::from_millis(if exited { 1 } else { 100 });
            match exit_event.as_ref().filter(|_| !exited) {
                Some(event) => match crate::process_exit::wait_event(event, Some(tick)) {
                    Ok(fired) => exited = fired,
                    Err(_) => exit_event = None,
                },
                None => std::thread::sleep(tick),
            }
        }
    })();
    #[cfg(target_os = "macos")]
    let debt = {
        let debt = budget.as_ref().map(cpu::Budget::debt_seconds);
        drop(budget);
        debt
    };
    let debt_sampled_at = Instant::now();
    watch.stop();
    // only an unreaped command can authorize a fresh census. macOS already
    // captured forks and must not block its error/deadline cleanup on a vnode.
    #[cfg(not(target_os = "macos"))]
    if !matches!(&outcome, Ok(Some(_))) {
        sample(&anchored);
    }
    let starts: Vec<(u32, u64)> = anchored
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .iter()
        .map(|(&pid, &start)| (pid, start))
        .collect();
    let descendants_settled = crate::pty::end_window_descendants(
        std::process::id(),
        pgid,
        &starts,
        stop_signal,
        cleanup_grace,
    );
    let status = child.wait();
    #[cfg(target_os = "macos")]
    drop(quiet_monitor);
    #[cfg(target_os = "macos")]
    if let Some(writer) = hold_writer.take() {
        // safety: the command is ended before its remaining hold pipe closes.
        unsafe { libc::close(writer) };
    }
    let ran = command_started.elapsed();
    drop(terminal);
    if phase_released {
        eprintln!("[tm window] command ended after phase release");
    } else {
        report_window_timing(kind, queued, Some(ran));
    }
    #[cfg(not(target_os = "macos"))]
    let debt: Option<f64> = None;
    if !no_cpu_pause && let Some(debt) = debt {
        // the command has finished. repayment holds only admission capacity.
        windows::with_gate(|state| {
            state.reserve_cpu_debt(
                &me.id,
                me.cores.max(1),
                (debt - debt_sampled_at.elapsed().as_secs_f64() * f64::from(me.cores.max(1)))
                    .max(0.0),
                crate::events::now_ms(),
            );
        })?;
    }
    outcome?;
    let status = status?;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    #[cfg(not(target_os = "macos"))]
    // systemd stops the rest of a scope with SIGTERM once the kernel kills one of its processes.
    if matches!(code - 128, libc::SIGKILL | libc::SIGTERM)
        && let (Some(limit), Some(before)) = (memory_max_mib, oom_kills_before)
        && oom_kills().is_some_and(|kills| kills > before)
    {
        eprintln!(
            "[tm window] the command was killed at the {limit} MiB memory limit of a narrow window that names no memory; reserve what it needs with tm run --param memory_mib=MIB"
        );
    }
    // a successful TERM handler still ran past the window's execution limit.
    // preserve existing nonzero child and signal outcomes after teardown.
    let code = if deadline_exhausted && code == 0 {
        124
    } else if launcher_lost {
        EXIT_LAUNCHER_GONE
    } else if !descendants_settled && code == 0 {
        1
    } else {
        code
    };
    Ok(code)
}

/// A command in a background process group that reads the terminal is
/// stopped by SIGTTIN, so when this process owns the terminal the command's
/// group takes it for its run (in `run_command`) and this process takes it
/// back when this value drops.
struct Terminal {
    restore: Option<libc::pid_t>,
}

impl Terminal {
    fn owned() -> Self {
        // safety: plain terminal queries on stdin.
        unsafe {
            let ours = libc::getpgrp();
            let owned = libc::isatty(0) == 1 && libc::tcgetpgrp(0) == ours;
            Self {
                restore: owned.then_some(ours),
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(ours) = self.restore {
            // safety: a plain terminal ioctl; SIGTTOU is ignored around it
            // because this process is in the background until it lands.
            unsafe {
                let previous = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                libc::tcsetpgrp(0, ours);
                libc::signal(libc::SIGTTOU, previous);
            }
        }
    }
}

/// what a dispatcher does with one machine's answer: `admit` starts the work
/// there now, `wait` may admit within the caller's deadline as capacity frees,
/// `skip` is out for this round (offline, stale or missing samples), and
/// `never` cannot take this request however long it waits (more cores than the
/// machine has, no heavy windows, named-work-only), so an invocation whose
/// every candidate is `never` ends at once instead of spending its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Disposition {
    Admit,
    Wait,
    Skip,
    Never,
}

/// one machine's answer to "would heavy work start here now".
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
struct WindowVerdict {
    disposition: Disposition,
    label: String,
    local: bool,
    /// the machine's configured placement tier; lower fills first after local.
    tier: u32,
    minimum_free_disk_gib: f64,
    minimum_home_free_disk_gib: f64,
    /// free space on HOME's volume in the load sample admission reads; absent when the host reported none.
    #[serde(skip_serializing_if = "Option::is_none")]
    home_free_disk_gib: Option<f64>,
    /// cores a heavy window here would grant now; admitted local work ranks first.
    score: Option<f64>,
    reason: String,
    /// highest priority already queued for heavy work here, so a caller can
    /// tell whether it would wait behind that queue. `None` when nothing is
    /// queued; an older machine that queues without reporting reads as
    /// `i64::MAX`.
    #[serde(skip_serializing_if = "Option::is_none")]
    queued_priority: Option<i64>,
    /// healthy busy quiet host eligible for `--pool ... --window quiet --wait`
    /// FIFO queueing when no host in the pool is immediately free: `(waiting quiet requests, cpu_idle)`.
    #[serde(skip)]
    quiet_queue_rank: Option<(u32, f64)>,
}

fn check_queue(
    load: &crate::machine::MachineLoad,
    decision: &crate::window_policy::Decision,
    policy: &crate::config_engine::MachinePolicy,
    settings: &crate::config_engine::WindowsSettings,
    need: &PlaceNeed,
    requested: u32,
    now_ms: u64,
) -> Result<crate::window_policy::AdmitHeavyDecision> {
    let windows = load.windows.as_ref().context("missing window summary")?;
    let queue = windows
        .heavy_queue
        .as_ref()
        .context("missing heavy queue")?;
    let reading = crate::admission::Reading::of(load);
    use crate::window_policy::{AdmitHeavyEntry, AdmitHeavyMeasured, AdmitHeavyState};
    let state = AdmitHeavyState {
        queue,
        policy: windows::admission_policy(
            policy,
            settings.idle_heavy_lend_ms,
            settings.idle_heavy_sample_ms,
            windows.heavy_admission_counts.map(|c| c.live_agents),
        ),
        measured: AdmitHeavyMeasured {
            now_ms,
            cores: load.cores,
            governor_paused_jobs: windows.governor_paused_jobs,
            recovery_idle_percent: decision.governor_recovery_idle_percent.unwrap_or_default(),
            cpu_idle_percent: reading.cpu_idle_percent,
            free_disk_gib: reading.free_disk_gib,
            free_disk_volume: None,
            home_free_disk_gib: reading.home_free_disk_gib,
            home_free_disk_volume: None,
            external_disk_used_percent: reading.external_disk_used_percent,
            memory_pressure: reading.memory_pressure,
            memory_available_bytes: reading.memory_available_bytes,
            console_aqua: None,
            host_admission: decision.host_admission(),
        },
    };
    let probe = AdmitHeavyEntry {
        cores: requested,
        narrow: need.narrow,
        movable: true,
        since_ms: now_ms,
        priority: need
            .priority
            .unwrap_or_else(|| default_heavy_priority(requested, policy)),
        memory_mib: need.memory_mib,
        ..AdmitHeavyEntry::probe()
    };
    crate::window_policy::admit_heavy(&state, probe)
}

/// rank fresh fleet observations using the same resource floors as the local gate.
fn rank_windows<'a>(
    machines: &[crate::commands::network::MachineInfo],
    kind: WindowKind,
    local_id: &str,
    need: &PlaceNeed,
    machine_terms: impl Fn(
        &crate::commands::network::MachineInfo,
    ) -> (
        &'a crate::config_engine::MachinePolicy,
        &'a crate::window_policy::Decision,
    ),
    now_ms: u64,
    settings: &crate::config_engine::WindowsSettings,
) -> Vec<WindowVerdict> {
    let heavy = kind == WindowKind::Heavy;
    let mut verdicts: Vec<_> = machines
        .iter()
        .map(|machine| {
            let local = machine.machine_id == local_id;
            let (policy, decision) = machine_terms(machine);
            let requested = if need.cores > 0.0 {
                (need.cores.ceil() as u32).max(1)
            } else {
                decision.default_cores(need.narrow)
            };
            let minimum_free_disk_gib = if heavy {
                policy.heavy_start_free_disk_gib()
            } else {
                policy.minimum_free_disk_gib
            }
            .max(need.min_free_disk_gib);
            let minimum_home_free_disk_gib = policy
                .minimum_home_free_disk_gib
                .max(need.min_home_free_disk_gib);
            let load = machine.load.as_ref();
            let windows = load.and_then(|load| load.windows.as_ref());
            let home_free_disk_gib =
                load.and_then(|load| crate::admission::Reading::of(load).home_free_disk_gib);
            let queued_priority = windows
                .filter(|windows| heavy && windows.heavy_waiting > 0)
                .map(|windows| windows.heavy_waiting_priority.unwrap_or(i64::MAX));
            // the profiling pool keeps a dedicated clock and lends its recording Mac between takes.
            let quiet_tier = u32::from(
                !heavy && need.pooled && policy.pool.as_deref() == Some("profiling")
                    && policy.measures_only() == need.needs_agent_screen_recording,
            );
            let verdict = |disposition, score, reason| WindowVerdict {
                disposition,
                label: machine.label.clone(),
                local,
                tier: if heavy {
                    policy.heavy_tier.saturating_add(decision.heavy_tier)
                } else {
                    1 + quiet_tier
                },
                minimum_free_disk_gib,
                minimum_home_free_disk_gib,
                home_free_disk_gib,
                score,
                reason,
                queued_priority,
                quiet_queue_rank: None,
            };
            let wait = |reason| verdict(Disposition::Wait, None, reason);
            let never = |reason| verdict(Disposition::Never, None, reason);
            if !machine.online {
                return verdict(Disposition::Skip, None, "offline".into());
            }
            if need.needs_agent_screen_recording
                && let Some(load) = load
                && let Some(reason) = windows::screen_recording_refusal(load.agent_screen_recording)
            {
                return never(reason.into());
            }
            let mut lending_ms = None;
            if heavy {
                // a restarting daemon reports no windows, so its settings answer too
                if policy.heavy_windows == 0
                    || windows.is_some_and(|windows| windows.heavy_slots == Some(0))
                {
                    return never("this machine takes no heavy windows".into());
                }
                if let Some(lending) = policy.quiet_lending {
                    let Some(lease) = need.max_ms else {
                        return never("this timing host lends only to jobs with --max".into());
                    };
                    if lease > lending.max_ms.get() {
                        return never(format!(
                            "requested lease exceeds the timing host's {}ms lending limit",
                            lending.max_ms
                        ));
                    }
                    lending_ms = Some(lease);
                }
                if local
                    && let Some(free) = need.local_tree_free_gib
                    && free < need.min_free_disk_gib
                {
                    let (shown, floor) = crate::admission::gib_pair(free, need.min_free_disk_gib);
                    return wait(format!(
                        "free disk {shown} GiB on the job's tree is under the {floor} GiB floor"
                    ));
                }
            } else if let Some(reason) = decision.quiet_refusal() {
                return never(reason.to_owned());
            }
            if !need.named
                && !need.pooled
                && lending_ms.is_none()
                && policy.placement == crate::config_engine::MachinePlacement::Explicit
            {
                return never("machine policy takes only named work".into());
            }
            if !heavy
                && let Some(requested_ms) = need.max_ms
                && let Some(limit_ms) = windows::exclusive_limit(
                    need.quiet_profile_max_ms.or(policy.quiet_max_ms),
                    settings.quiet_max_ms,
                )
                && requested_ms > limit_ms
            {
                return never(format!(
                    "quiet lease {}s exceeds {}s limit",
                    requested_ms as f64 / 1_000.0,
                    limit_ms as f64 / 1_000.0
                ));
            }
            let Some(load) = load else {
                return wait("load sample is missing".into());
            };
            if let Some(min_os) = need.min_os.as_deref() {
                match load.os_version.as_deref() {
                    Some(actual) if crate::machine::os_version_meets(actual, min_os) => {}
                    Some(actual) => return never(format!("OS {actual} is below required {min_os}")),
                    None => return wait(format!("OS version is not reported (need {min_os})")),
                }
            }
            if heavy {
                let idle_floor = decision.idle_floor(need.narrow);
                let limit = crate::admission::max_request_cores(load.cores, idle_floor);
                if u64::from(requested) > limit {
                    return never(format!("{requested} cores requested, over the {limit} this machine can schedule with its {idle_floor:.0}% idle floor (of {} cores)", load.cores));
                }
            }
            if load
                .sampled_at_ms
                .is_none_or(|at| now_ms.saturating_sub(at) > crate::placement::MAX_LOAD_AGE_MS)
            {
                return wait("load sample is stale".into());
            }
            if need.gpu {
                match load.gpu_busy_percent {
                    None => return never("reports no hardware GPU".into()),
                    Some(busy) if busy > PLACE_GPU_BUSY_CEILING_PERCENT => {
                        return wait(format!(
                            "GPU {busy:.0}% busy is over the {PLACE_GPU_BUSY_CEILING_PERCENT:.0}% ceiling"
                        ));
                    }
                    Some(_) => {}
                }
            }
            let Some(windows) = windows else {
                return wait(if heavy {
                    "heavy windows are not reported".into()
                } else {
                    "windows are not reported".into()
                });
            };
            let reading = crate::admission::Reading::of(load);
            let idle = load.cpu_idle_percent.filter(|idle| idle.is_finite());
            if heavy {
                if let Some(reason) = windows::heavy_limit_blocker(
                    policy,
                    windows.heavy_admission_counts,
                    need.narrow,
                    false,
                )
                .or_else(|| windows.heavy_blocker_at(now_ms))
                {
                    return wait(reason);
                }
                if let Some(lease) = lending_ms
                    && windows.quiet_lend_max_ms.is_none_or(|cap| lease > cap)
                {
                    return wait("the quiet queue has not been idle long enough to lend this host".into());
                }
                if windows.heavy_queue.is_none() && windows.heavy_memory_full {
                    return wait("held heavy windows reserve its heavy memory budget".into());
                }
                if windows.heavy_queue.is_none() && let Some(free) = windows.heavy_free_memory_mib
                    && need.memory_mib > free
                {
                    return wait(format!(
                        "{free} MiB of its heavy memory budget left after held and queued requests, under the {} MiB requested",
                        need.memory_mib
                    ));
                }
                let Some(idle) = idle else {
                    return wait("CPU idle sample is missing".into());
                };
                let base = crate::placement::machine_floors(policy, "heavy-work");
                let floors = crate::admission::Floors {
                    idle_percent: decision.idle_floor(need.narrow),
                    free_disk_gib: minimum_free_disk_gib,
                    home_free_disk_gib: minimum_home_free_disk_gib,
                    available_memory_mib: if base.available_memory_mib == 0 {
                        0
                    } else {
                        base.available_memory_mib.saturating_add(need.memory_mib)
                    },
                    ..base
                };
                let mut capacity = crate::admission::Capacity {
                    total_cores: load.cores,
                    held_cores: windows.heavy_reserved_cores,
                    requested_cores: requested,
                };
                if windows.heavy_queue.is_none() {
                    capacity.held_cores = capacity.held_cores.saturating_add(windows.heavy_waiting_cores);
                }
                if let Some(reason) = crate::admission::heavy_blocker(reading, floors, capacity) {
                    return wait(reason);
                }
                let mut cores = crate::admission::available_cores(idle, floors, capacity);
                if windows.heavy_queue.is_some() {
                    use crate::window_policy::AdmitHeavyVerdict;
                    match check_queue(load, decision, policy, settings, need, requested, now_ms) {
                        Ok(reply) if reply.decision == AdmitHeavyVerdict::Allow => {
                            // a wider job may lose its priority or block a waiting job's next turn.
                            cores = cores.min(f64::from(requested));
                        }
                        Ok(reply) if reply.decision == AdmitHeavyVerdict::Refuse => return never(reply.reason),
                        Ok(reply) => return wait(reply.reason),
                        Err(error) => return wait(format!("could not check the heavy queue: {error}")),
                    }
                }
                if !need.narrow {
                    let reported = windows.heavy_hold.as_ref().filter(|_| !local);
                    for hold in reported.into_iter().chain(decision.heavy_hold().as_ref()) {
                        // callers size the actual build from the score. a small probe's
                        // default priority does not carry over to a wider build.
                        let mut limit = hold.pass_cores.unwrap_or(0);
                        if let Some(min) = hold.pass_priority {
                            if need.priority.unwrap_or(HEAVY_PRIORITY) >= min {
                                continue;
                            }
                            if need.priority.is_none()
                                && let Some(narrow) = policy.exec_narrow_cores
                                && default_heavy_priority(narrow.get(), policy) >= min
                            {
                                limit = limit.max(narrow.get());
                            }
                        }
                        if requested > limit {
                            return wait(hold.reason.clone());
                        }
                        cores = cores.min(f64::from(limit));
                    }
                }
                return verdict(
                    Disposition::Admit,
                    Some(cores),
                    format!("admits heavy work now: {cores:.1} cores free above its floor after held and queued requests"),
                );
            }
            if let Some(reason) = crate::machine::WindowSummary::recovery_blocker(windows.governor_paused_jobs) {
                return wait(reason);
            }
            if windows.quiet && let Some(defect) = windows.quiet_defect_at(now_ms) {
                return wait(defect);
            }
            let floors = crate::admission::Floors {
                free_disk_gib: 0.0,
                home_free_disk_gib: minimum_home_free_disk_gib,
                max_external_disk_used_percent: 0.0,
                ..crate::placement::machine_floors(policy, "quiet-work")
            };
            if let Some(reason) = crate::admission::blocker(reading, floors) {
                return wait(reason);
            }
            let idle = idle.unwrap_or(0.0);
            if windows.quiet || windows.quiet_waiting {
                // an older binary reports that requests wait but not how many.
                let queued = windows.quiet_queued.max(u32::from(windows.quiet_waiting));
                return WindowVerdict {
                    quiet_queue_rank: Some((queued, idle)),
                    ..wait(if queued > 0 {
                        format!("{queued} quiet request(s) already waiting")
                    } else {
                        "a quiet window is running".into()
                    })
                };
            }
            if windows.heavy_held == 0 && windows.heavy_waiting == 0 {
                WindowVerdict {
                    tier: quiet_tier,
                    ..verdict(Disposition::Admit, Some(idle), format!("free for quiet work now ({idle:.0}% CPU idle)"))
                }
            } else {
                verdict(
                    Disposition::Admit,
                    Some(idle),
                    format!(
                        "quiet queue is free; will wait for {} held and {} waiting heavy window(s) ({idle:.0}% CPU idle)",
                        windows.heavy_held, windows.heavy_waiting
                    ),
                )
            }
        })
        .collect();
    verdicts.sort_by(|a, b| {
        b.score
            .is_some()
            .cmp(&a.score.is_some())
            .then_with(|| (heavy && b.local).cmp(&(heavy && a.local)))
            .then_with(|| a.tier.cmp(&b.tier))
            .then_with(|| {
                b.score
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&a.score.unwrap_or(f64::NEG_INFINITY))
            })
            .then_with(|| {
                if heavy {
                    std::cmp::Ordering::Equal
                } else {
                    a.label.cmp(&b.label)
                }
            })
    });
    verdicts
}

// a capacity sample cannot tell us whether another checkout has the caller's
// inputs or warm caches, so this names the machines and leaves the move to the
// caller. a request that still waits only hears about machines with room.
fn suggest_capacity(
    local_id: &str,
    placement: tm_policy::WindowCommandPlacement,
    me: &WindowEntry,
    priority: Option<i32>,
    waiting: bool,
) {
    let mac = match placement {
        tm_policy::WindowCommandPlacement::Portable => false,
        tm_policy::WindowCommandPlacement::Mac => true,
        tm_policy::WindowCommandPlacement::Local => cfg!(target_os = "macos"),
        _ => return,
    };
    let need = PlaceNeed {
        cores: f64::from(me.cores),
        priority,
        memory_mib: me.memory_mib,
        max_ms: me.lease_ms,
        narrow: windows::light_heavy(me),
        gpu: mac,
        ..Default::default()
    };
    let ranked = crate::commands::network::daemon_fleet_state_with_timeout(Some(POLL)).and_then(
        |snapshot| {
            let verdicts = rank_window(&snapshot, WindowKind::Heavy, local_id, &need)?;
            Ok((snapshot, verdicts))
        },
    );
    let Ok((snapshot, verdicts)) = ranked else {
        if !waiting {
            eprintln!("[tm window] could not verify capacity on other hosts");
        }
        return;
    };
    // another builder may have no memory history for this job.
    let request = WindowEntry {
        expected_memory_mib: None,
        ..me.clone()
    };
    let hosts = verdicts
        .into_iter()
        .filter(|v| !v.local && v.disposition == Disposition::Admit && v.queued_priority.is_none())
        .filter_map(|verdict| {
            let host = snapshot
                .machines
                .iter()
                .find(|m| m.label == verdict.label)?;
            let load = host.load.as_ref()?;
            let windows = load.windows.as_ref()?;
            let policy = &snapshot.policies[&host.machine_id].machine;
            if windows.quiet_waiting || (mac && load.operating_system.as_deref() != Some("macos")) {
                return None;
            }
            if let Some(budget) = policy.heavy_memory_mib
                && windows::memory_reservation(&request, budget, policy)
                    > windows.heavy_free_memory_mib?
            {
                return None;
            }
            Some(verdict.label)
        })
        .take(3)
        .collect::<Vec<_>>();
    if hosts.is_empty() {
        if waiting {
            return;
        }
        eprintln!("[tm window] no other host reports enough unqueued capacity for this request");
    } else {
        eprintln!(
            "[tm window] {}-core capacity without a queue on {}. Choose another host only if its checkout has the inputs and setup costs less than waiting.",
            me.cores,
            hosts.join(", ")
        );
    }
}

/// the Mac other than this one where heavy work starts soonest, ranked exactly as `tm machine
/// place` ranks it: its label and the cores it admits now.
pub(crate) fn best_heavy_mac(
    snapshot: &crate::fleet_state::FleetState,
    local_id: &str,
) -> Result<Option<(String, f64)>> {
    Ok(
        rank_window(snapshot, WindowKind::Heavy, local_id, &PlaceNeed::default())?
            .into_iter()
            .filter(|verdict| !verdict.local && verdict.disposition == Disposition::Admit)
            .find(|verdict| {
                snapshot.machines.iter().any(|machine| {
                    machine.label == verdict.label
                        && machine
                            .load
                            .as_ref()
                            .and_then(|load| load.operating_system.as_deref())
                            == Some("macos")
                })
            })
            .and_then(|verdict| Some((verdict.label, verdict.score?))),
    )
}

fn rank_window(
    snapshot: &crate::fleet_state::FleetState,
    window: WindowKind,
    local_id: &str,
    need: &PlaceNeed,
) -> Result<Vec<WindowVerdict>> {
    let engine = crate::config_engine::runtime_global_engine()?;
    let decisions = crate::window_policy::evaluate(
        snapshot.observed_at_ms,
        &crate::window_policy::observations(&snapshot.machines),
        crate::window_policy::Terms {
            include_quiet: window == WindowKind::Quiet,
            ..Default::default()
        },
    )?;
    Ok(rank_windows(
        &snapshot.machines,
        window,
        local_id,
        need,
        |machine| {
            let id = &machine.machine_id;
            (&snapshot.policies[id].machine, &decisions[id])
        },
        snapshot.observed_at_ms,
        &engine.windows,
    ))
}

#[derive(Debug, Clone)]
pub(crate) struct PoolSelection {
    pub label: String,
    pub local: bool,
    pub reason: String,
}

fn placement_can_change(verdicts: &[WindowVerdict]) -> bool {
    verdicts
        .iter()
        .any(|v| matches!(v.disposition, Disposition::Wait | Disposition::Skip))
}

fn pick_pool_verdict(
    verdicts: &[WindowVerdict],
    window: WindowKind,
    wait: bool,
) -> Option<PoolSelection> {
    if let Some(best) = verdicts.first().filter(|verdict| verdict.score.is_some()) {
        return Some(PoolSelection {
            label: best.label.clone(),
            local: best.local,
            reason: best.reason.clone(),
        });
    }
    // when every host in a quiet pool is already running healthy quiet work,
    // join the shortest FIFO quiet queue, then the least-loaded host, instead of spinning outside
    // all queues where direct --machine callers cut ahead indefinitely.
    if window == WindowKind::Quiet && wait {
        let best = verdicts
            .iter()
            .filter_map(|verdict| verdict.quiet_queue_rank.map(|rank| (rank, verdict)))
            .min_by(|((ta, ia), a), ((tb, ib), b)| {
                ta.cmp(tb)
                    .then_with(|| a.tier.cmp(&b.tier))
                    .then_with(|| ib.total_cmp(ia))
                    .then_with(|| a.label.cmp(&b.label))
            })
            .map(|(_, verdict)| verdict)?;
        return Some(PoolSelection {
            label: best.label.clone(),
            local: best.local,
            reason: format!("joining quiet queue ({})", best.reason),
        });
    }
    None
}

/// choose a free host from `pool` for `window`, polling until `deadline` if
/// every member is temporarily busy.
pub(crate) fn select_pool_machine(
    pool: &str,
    window: WindowKind,
    need: PlaceNeed,
    deadline: Option<Instant>,
) -> Result<PoolSelection> {
    if let Some(min_os) = need.min_os.as_deref() {
        anyhow::ensure!(
            crate::machine::parse_os_version(min_os).is_some(),
            "--min-os must be a numeric version such as 27.0, not `{min_os}`"
        );
    }
    let local = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    let need = PlaceNeed {
        pooled: true,
        ..need
    };
    let mut announced_wait = false;
    loop {
        let mut snapshot = crate::commands::network::daemon_fleet_state()?;
        snapshot.restrict_to_pool(pool)?;
        let verdicts = rank_window(&snapshot, window, local.id(), &need)?;
        if let Some(selected) = pick_pool_verdict(&verdicts, window, deadline.is_some()) {
            return Ok(selected);
        }
        let summary = verdicts
            .iter()
            .map(|verdict| format!("{}: {}", verdict.label, verdict.reason))
            .collect::<Vec<_>>()
            .join("; ");
        let can_retry = placement_can_change(&verdicts);
        if can_retry
            && let Some(left) = deadline.and_then(|end| end.checked_duration_since(Instant::now()))
        {
            if !announced_wait {
                eprintln!("[tm exec] pool {pool}: waiting for a free host ({summary})");
                announced_wait = true;
            }
            let interval = Duration::from_millis(500);
            std::thread::sleep(interval.min(left));
            if left > interval {
                continue;
            }
        }
        let hint = if can_retry && deadline.is_none() {
            " To wait for this pool add --wait before --, removing --param wait=false if set. Limit admission with --wait-timeout."
        } else {
            ""
        };
        bail!(
            "no host in pool `{pool}` admits {} work now ({summary}). Command never started.{hint}",
            window.as_str()
        );
    }
}

/// `tm machine place`: print the machine to send movable heavy or quiet work
/// to, or exit 75 naming why none admits it now. `--machine` judges one
/// machine, `--pool` restricts candidates to a configured pool, and `--wait`
/// rechecks until one admits.
fn place(
    need: PlaceNeed,
    machine: Option<&str>,
    pool: Option<&str>,
    window: WindowKind,
    wait: bool,
    timeout: Option<&str>,
    json: bool,
) -> Result<i32> {
    anyhow::ensure!(
        need.min_free_disk_gib.is_finite() && need.min_free_disk_gib >= 0.0,
        "minimum free disk GiB must be finite and nonnegative"
    );
    anyhow::ensure!(
        need.min_home_free_disk_gib.is_finite() && need.min_home_free_disk_gib >= 0.0,
        "minimum HOME free disk GiB must be finite and nonnegative"
    );
    if let Some(min_os) = need.min_os.as_deref() {
        anyhow::ensure!(
            crate::machine::parse_os_version(min_os).is_some(),
            "--min-os must be a numeric version such as 27.0, not `{min_os}`"
        );
    }
    let need = PlaceNeed {
        named: machine.is_some(),
        pooled: pool.is_some(),
        ..need
    };
    let deadline = match (wait, duration(timeout)?) {
        (true, Some(limit)) => Some(Instant::now() + limit),
        (true, None) => anyhow::bail!("--wait needs --timeout"),
        (false, _) => None,
    };
    let local = crate::machine::Machine::load_or_init().context("loading machine identity")?;
    let mut pinned: Option<(String, WindowVerdict)> = None;
    loop {
        let mut snapshot = crate::commands::network::daemon_fleet_state()?;
        if let Some((id, _)) = &pinned {
            snapshot.machines.retain(|m| m.machine_id == *id);
        } else if let Some(name) = machine {
            snapshot
                .machines
                .retain(|m| m.label.eq_ignore_ascii_case(name) || m.machine_id == name);
            anyhow::ensure!(
                !snapshot.machines.is_empty(),
                "no fleet machine is labelled {name}"
            );
        } else if let Some(pool) = pool {
            snapshot.restrict_to_pool(pool)?;
        }
        let verdicts = if let Some((_, missing)) = &pinned
            && snapshot.machines.is_empty()
        {
            vec![missing.clone()]
        } else {
            rank_window(&snapshot, window, local.id(), &need)?
        };
        let best = verdicts.first().filter(|verdict| verdict.score.is_some());
        if best.is_none()
            && placement_can_change(&verdicts)
            && let Some(left) = deadline.and_then(|end| end.checked_duration_since(Instant::now()))
        {
            // a partial snapshot can omit a previously resolved host. never borrow
            // its old capacity or follow its label to a different machine.
            if machine.is_some()
                && pinned.is_none()
                && let [target] = snapshot.machines.as_slice()
                && let [verdict] = verdicts.as_slice()
            {
                let mut missing = verdict.clone();
                missing.disposition = Disposition::Skip;
                missing.reason = "machine absent from latest fleet snapshot".into();
                missing.queued_priority = None;
                missing.quiet_queue_rank = None;
                pinned = Some((target.machine_id.clone(), missing));
            }
            std::thread::sleep(Duration::from_secs(1).min(left));
            continue;
        }
        if json {
            println!("{}", serde_json::to_string_pretty(&verdicts)?);
        } else if let Some(best) = best {
            // quiet and pooled placements print the host label directly so
            // callers can pass it to --machine for follow-up runs; legacy
            // heavy placement keeps `local` for this host.
            if window == WindowKind::Quiet || pool.is_some() {
                println!("{}", best.label);
            } else {
                println!("{}", if best.local { "local" } else { &best.label });
            }
        } else {
            for verdict in &verdicts {
                eprintln!("[tm window] {}: {}", verdict.label, verdict.reason);
            }
        }
        return Ok(if best.is_some() { 0 } else { EXIT_TIMED_OUT });
    }
}

fn status_json(state: &windows::WindowState) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(state)?;
    for (entry, row) in state
        .grants
        .iter()
        .zip(value["grants"].as_array_mut().unwrap())
    {
        // a retained process group can outlive its holder; it cannot verify that holder's pid.
        row["holder_live"] =
            windows::holder_alive(entry.holder_pid, entry.holder_started_ms).into();
        if entry.kind == WindowKind::Quiet
            && let Some(owner) = entry
                .session
                .as_deref()
                .and_then(crate::session_resources::sim_claim_owner)
        {
            row["simulator_owner"] = owner.into();
        }
    }
    for (index, (entry, row)) in state
        .pending
        .iter()
        .zip(value["pending"].as_array_mut().unwrap())
        .enumerate()
    {
        row["queue_arrival_position"] = (index + 1).into();
        // the admission reason a pending quiet request is waiting on, always present.
        row["noise_wait"] = entry.noise_wait.into();
        row["yielded"] = entry.yielded.into();
    }
    Ok(value)
}

fn status(all: bool, json: bool) -> Result<i32> {
    if all {
        let mut machines = crate::commands::network::daemon_fleet_state()?.machines;
        machines.sort_by_key(|machine| machine.label.to_ascii_lowercase());
        let rows: Vec<_> = machines
            .into_iter()
            .map(|machine| {
                (
                    machine.label,
                    machine.online,
                    machine.load.and_then(|load| load.windows),
                )
            })
            .collect();
        if json {
            let value: Vec<_> = rows
                .iter()
                .map(|(label, online, windows)| {
                    serde_json::json!({"label": label, "online": online, "windows": windows})
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&value)?);
            return Ok(0);
        }
        println!(
            "{:<12} {:>10} {:>13}  {:<7}  {:<17}  oldest active (queue + run)",
            "machine", "heavy held", "heavy waiting", "quiet", "oldest wait"
        );
        let now_ms = crate::events::now_ms();
        let age_since = |since: Option<u64>, limit, over, has_work| {
            since.map_or_else(
                || {
                    if has_work {
                        "unknown".into()
                    } else {
                        "-".into()
                    }
                },
                |since_ms| {
                    let age_ms = now_ms.saturating_sub(since_ms);
                    let age = crate::commands::wait::format_duration_ms(age_ms);
                    if Duration::from_millis(age_ms) > limit {
                        format!("{age} ({over})")
                    } else {
                        age
                    }
                },
            )
        };
        for (label, online, windows) in rows {
            match (online, windows) {
                (false, _) => println!("{label:<12} offline"),
                (true, Some(windows)) => {
                    let quiet = if windows.quiet {
                        "held"
                    } else if windows.quiet_waiting {
                        "waiting"
                    } else {
                        "no"
                    };
                    let waiting = age_since(
                        windows.oldest_waiting_since_ms,
                        RED_QUEUE,
                        "over 5m",
                        windows.heavy_waiting > 0 || windows.quiet_waiting,
                    );
                    let active = age_since(
                        windows.oldest_active_since_ms,
                        RED_WALL,
                        "over 20m",
                        windows.heavy_held > 0 || windows.quiet,
                    );
                    println!(
                        "{label:<12} {:>10} {:>13}  {quiet:<7}  {waiting:<17}  {active}",
                        windows.heavy_held, windows.heavy_waiting,
                    );
                }
                (true, None) => println!("{label:<12} unknown (not reported)"),
            }
        }
        return Ok(0);
    }
    windows::recover_quiet_pause();
    let state = windows::snapshot()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status_json(&state)?)?);
        return Ok(0);
    }
    let now = crate::events::now_ms();
    if state.grants.is_empty() && state.pending.is_empty() {
        println!("no windows held or waiting");
    }
    for (label, entries) in [("held", &state.grants), ("waiting", &state.pending)] {
        for (index, entry) in entries.iter().enumerate() {
            // held entries report the grant's own age, never the queue wait;
            // waiting entries report the request age. legacy grants have
            // no known held age.
            let age_ms = if label == "held" {
                windows::held_ms(entry, now)
            } else {
                Some(now.saturating_sub(entry.since_ms))
            };
            let age = age_ms
                .map(|ms| format!("{}s", ms / 1000))
                .unwrap_or_else(|| "unknown".into());
            println!(
                "{label:<8} {:<6} {:>7}  pid {:<7} {:<10} {}",
                entry.kind.as_str(),
                age,
                entry.holder_pid,
                entry.session.as_deref().unwrap_or("-"),
                entry.command_preview()
            );
            if let Some(reason) = &entry.waiting_for {
                println!(
                    "         queue arrival {} of {}: {reason}",
                    index + 1,
                    entries.len()
                );
            }
            if entry.noise_wait || entry.yielded > 0 {
                println!(
                    "         noise wait: {}; {} later heavy turn(s) yielded",
                    entry.noise_wait, entry.yielded
                );
            }
            // a running grant names its observed queue wait and run age
            // beside the held age, so live triage never reads queue delay
            // as execution. unspawned and legacy grants stay silent: their
            // run age is unknown, never invented.
            if label == "held"
                && let (Some(queued), Some(ran)) =
                    (windows::queued_ms(entry), windows::run_ms(entry, now))
            {
                println!("         queued {}s, ran {}s", queued / 1000, ran / 1000);
            }
        }
    }
    Ok(0)
}

fn quiet_queue_facts(
    state: &windows::WindowState,
    me: &WindowEntry,
    policy: &crate::config_engine::MachinePolicy,
    local_active_sessions: u32,
    admission_timeout_ms: Option<u64>,
) -> crate::window_policy::QuietQueueFacts {
    let held = state
        .grants
        .iter()
        .any(|grant| grant.kind == WindowKind::Quiet);
    let mut pending = 0u32;
    let mut oldest_pending_ms: Option<u64> = None;
    let mut saw_me = false;
    for entry in state
        .pending
        .iter()
        .filter(|entry| entry.kind == WindowKind::Quiet && !entry.unavailable)
    {
        pending = pending.saturating_add(1);
        oldest_pending_ms =
            Some(oldest_pending_ms.map_or(entry.since_ms, |oldest| oldest.min(entry.since_ms)));
        if entry.id == me.id {
            saw_me = true;
        }
    }
    if !saw_me {
        pending = pending.saturating_add(1);
        oldest_pending_ms =
            Some(oldest_pending_ms.map_or(me.since_ms, |oldest| oldest.min(me.since_ms)));
    }
    let heavy_held = state
        .grants
        .iter()
        .filter(|grant| grant.kind == WindowKind::Heavy && !grant.service)
        .count() as u32;
    crate::window_policy::QuietQueueFacts {
        held,
        pending,
        background_heavy: windows::quiet_requests_background_heavy(me, policy),
        oldest_pending_ms,
        last_ended_ms: state.recent_quiet_runs.last().map(|run| run.ended_ms),
        recent_runs: state.recent_quiet_runs.clone(),
        heavy_held,
        local_active_sessions,
        admission_timeout_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(
        label: &str,
        idle: f64,
        heavy_held: u32,
        heavy_waiting: u32,
        quiet: bool,
        quiet_waiting: bool,
    ) -> crate::commands::network::MachineInfo {
        let mut info: crate::commands::network::MachineInfo =
            serde_json::from_value(serde_json::json!({
                "machine_id": format!("mc-{label}"),
                "label": label,
                "online": true,
                "last_seen_ms": 1_000,
                "role": "peer",
                "load": {
                    "cores": 8,
                    "load_1m": 1.0,
                    "load_5m": 1.0,
                    "load_15m": 1.0,
                    "cpu_idle_percent": idle,
                    "gpu_busy_percent": 5.0,
                    "memory_pressure": "normal",
                    "memory_available_bytes": 8u64 * (1u64 << 30),
                    "disk_free_bytes": 100u64 * (1u64 << 30),
                    "home_disk_free_bytes": 100u64 * (1u64 << 30),
                    "work_disk_is_home": true,
                    "io_stalled_processes": 0,
                    "live_sessions": 0,
                    "active_sessions": 0,
                    "operating_system": "macos",
                    "sampled_at_ms": 1_000,
                },
            }))
            .expect("machine info");
        info.load.as_mut().unwrap().windows = Some(crate::machine::WindowSummary {
            governor_paused_jobs: 0,
            heavy_held,
            heavy_hold: None,
            heavy_reserved_cores: heavy_held,
            heavy_waiting,
            heavy_wait_reasons: Default::default(),
            heavy_waiting_cores: heavy_waiting,
            heavy_queue: None,
            heavy_waiting_priority: None,
            quiet,
            quiet_waiting,
            quiet_queued: u32::from(quiet_waiting),
            oldest_waiting_since_ms: None,
            oldest_active_since_ms: None,
            quiet_blocks_heavy: Some(quiet_waiting),
            heavy_slots: Some(1),
            heavy_admission_counts: None,
            heavy_memory_full: false,
            heavy_free_memory_mib: None,
            quiet_granted_ms: quiet.then_some(500),
            quiet_lease_ms: quiet.then_some(60_000),
            quiet_loan_until_ms: None,
            quiet_lend_max_ms: None,
        });
        info
    }

    #[test]
    fn window_placement_keeps_quiet_and_heavy_requests_within_admission() {
        let policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "fixture",
            "fixture",
        );
        let rank_quiet =
            |machines: &[crate::commands::network::MachineInfo],
             decisions: &std::collections::BTreeMap<String, crate::window_policy::Decision>,
             now_ms,
             needs_agent_screen_recording| {
                rank_windows(
                    machines,
                    WindowKind::Quiet,
                    "mc-pro",
                    &PlaceNeed {
                        pooled: true,
                        needs_agent_screen_recording,
                        ..Default::default()
                    },
                    |machine| (&policy, &decisions[&machine.machine_id]),
                    now_ms,
                    &Default::default(),
                )
            };
        {
            let mut machines = vec![
                machine("mac-6", 95.0, 0, 0, true, false),
                machine("mac-4", 90.0, 0, 1, false, false),
                machine("mac-5", 75.0, 0, 0, false, false),
                machine("mac-8", 99.0, 0, 0, false, false),
            ];
            machines[1].load.as_mut().unwrap().agent_screen_recording = Some(true);
            machines[2].load.as_mut().unwrap().agent_screen_recording = Some(false);
            let decisions = machines
                .iter()
                .map(|machine| {
                    let decision = if machine.label == "mac-8" {
                        serde_json::from_value(serde_json::json!({
                            "decision": "allow", "reason": "healthy",
                            "heavy_idle_percent": 0.0,
                            "quiet": {"decision": "refuse", "reason": "quiet disabled"}
                        }))
                        .unwrap()
                    } else {
                        crate::window_policy::Decision::default()
                    };
                    (machine.machine_id.clone(), decision)
                })
                .collect();
            let verdicts = rank_quiet(&machines, &decisions, 2_000, false);
            assert_eq!(verdicts[0].label, "mac-5");
            assert_eq!(verdicts[0].disposition, Disposition::Admit);
            assert_eq!(verdicts[0].tier, 0);
            assert_eq!(verdicts[1].label, "mac-4");
            assert_eq!(verdicts[1].disposition, Disposition::Admit);
            assert_eq!(verdicts[1].tier, 1);
            assert_eq!(verdicts[2].label, "mac-6");
            assert_eq!(verdicts[2].disposition, Disposition::Wait);
            assert_eq!(verdicts[3].label, "mac-8");
            assert_eq!(verdicts[3].disposition, Disposition::Never);

            let captures = rank_quiet(&machines, &decisions, 2_000, true);
            assert_eq!(captures[0].label, "mac-4");
            assert_eq!(captures[0].disposition, Disposition::Admit);
            let denied = captures.iter().find(|v| v.label == "mac-5").unwrap();
            assert_eq!(denied.disposition, Disposition::Never);
            assert!(
                denied
                    .reason
                    .contains("lacks macOS Screen Recording permission")
            );
        }

        {
            let mut wedged = machine("mac-9", 99.0, 0, 0, true, false);
            if let Some(windows) = wedged.load.as_mut().and_then(|l| l.windows.as_mut()) {
                windows.quiet_granted_ms = Some(1_000);
                windows.quiet_lease_ms = Some(1_000);
            }
            let machines = vec![
                machine("mac-1", 90.0, 0, 0, true, true),
                machine("mac-2", 70.0, 0, 0, true, false),
                machine("mac-3", 85.0, 0, 0, true, false),
                wedged,
            ];
            let decisions = machines
                .iter()
                .map(|m| {
                    (
                        m.machine_id.clone(),
                        crate::window_policy::Decision::default(),
                    )
                })
                .collect();
            let verdicts = rank_quiet(&machines, &decisions, 5_000, false);
            // without --wait, all busy hosts refuse immediate admission
            assert!(pick_pool_verdict(&verdicts, WindowKind::Quiet, false).is_none());
            // with --wait, skip the wedged host (mac-9) and the already-waiting host (mac-1),
            // picking the highest-idle running-quiet host (mac-3) to join its FIFO queue
            let picked =
                pick_pool_verdict(&verdicts, WindowKind::Quiet, true).expect("queued host");
            assert_eq!(picked.label, "mac-3");
            assert!(picked.reason.contains("joining quiet queue"));
            // once all have waiters the shorter queue wins over the idler host
            let mut long = machine("mac-1", 90.0, 0, 0, true, true);
            long.load
                .as_mut()
                .unwrap()
                .windows
                .as_mut()
                .unwrap()
                .quiet_queued = 5;
            let machines = vec![long, machine("mac-2", 70.0, 0, 0, true, true)];
            let verdicts = rank_quiet(&machines, &decisions, 1_000, false);
            let picked =
                pick_pool_verdict(&verdicts, WindowKind::Quiet, true).expect("queued host");
            assert_eq!(picked.label, "mac-2");
        }

        {
            let mut host = machine("mac-4", 90.0, 0, 0, false, false);
            host.load
                .as_mut()
                .unwrap()
                .windows
                .as_mut()
                .unwrap()
                .heavy_admission_counts = Some(crate::machine::HeavyAdmissionCounts {
                live_agents: 10,
                held_jobs: 0,
            });
            let machines = vec![host];
            let decisions = std::collections::BTreeMap::from([(
                machines[0].machine_id.clone(),
                serde_json::from_value(serde_json::json!({
                    "decision": "allow", "reason": "healthy",
                    "heavy_idle_percent": 25.0, "narrow_idle_percent": 0.0
                }))
                .unwrap(),
            )]);
            let policy = crate::config_engine::MachinePolicy {
                heavy_limits: Some(crate::config_engine::HeavyLimits {
                    max_jobs: 1,
                    max_live_agents: 5,
                }),
                ..policy.clone()
            };
            let rank_heavy = |narrow, cores| {
                rank_windows(
                    &machines,
                    WindowKind::Heavy,
                    "mc-other",
                    &PlaceNeed {
                        named: true,
                        narrow,
                        cores,
                        ..Default::default()
                    },
                    |machine| (&policy, &decisions[&machine.machine_id]),
                    2_000,
                    &Default::default(),
                )
            };
            let heavy = rank_heavy(false, 2.0);
            assert_eq!(heavy[0].disposition, Disposition::Wait);
            assert!(
                heavy[0]
                    .reason
                    .contains("10 live agents, over the 5-agent limit for heavy work")
            );
            let impossible = rank_heavy(false, 7.0);
            assert_eq!(impossible[0].disposition, Disposition::Never);
            assert!(impossible[0].reason.contains("over the 6"));
            let narrow = rank_heavy(true, 7.0);
            assert_eq!(narrow[0].disposition, Disposition::Admit);

            let sized: crate::window_policy::Decision = serde_json::from_value(serde_json::json!({
                "decision": "allow", "reason": "healthy",
                "heavy_idle_percent": 25.0, "narrow_idle_percent": 0.0, "heavy_cores": 7
            }))
            .unwrap();
            let rank_default = |narrow| {
                rank_windows(
                    &machines,
                    WindowKind::Heavy,
                    "mc-other",
                    &PlaceNeed {
                        named: true,
                        narrow,
                        ..Default::default()
                    },
                    |_| (&policy, &sized),
                    2_000,
                    &Default::default(),
                )
                .remove(0)
            };
            assert!(rank_default(false).reason.contains("7 cores requested"));
            assert_eq!(rank_default(true).disposition, Disposition::Admit);
        }

        {
            let mut host = machine("air-24", 90.0, 0, 0, false, false);
            let load = host.load.as_mut().unwrap();
            load.work_disk_is_home = Some(false);
            load.disk_free_bytes = Some(150 << 30);
            load.external_disk_total_bytes = Some(1_000 << 30);
            let machines = vec![host];
            let decisions = std::collections::BTreeMap::from([(
                machines[0].machine_id.clone(),
                serde_json::from_value(serde_json::json!({
                    "decision": "allow", "reason": "healthy",
                    "heavy_idle_percent": 0.0, "narrow_idle_percent": 0.0
                }))
                .unwrap(),
            )]);
            let rank = |cap, narrow| {
                let policy = crate::config_engine::MachinePolicy {
                    maximum_external_disk_used_percent: cap,
                    ..policy.clone()
                };
                rank_windows(
                    &machines,
                    WindowKind::Heavy,
                    "mc-other",
                    &PlaceNeed {
                        named: true,
                        narrow,
                        cores: 2.0,
                        ..Default::default()
                    },
                    |machine| (&policy, &decisions[&machine.machine_id]),
                    2_000,
                    &Default::default(),
                )
                .remove(0)
            };
            for narrow in [false, true] {
                let full = rank(80.0, narrow);
                assert_eq!(full.disposition, Disposition::Wait);
                assert_eq!(
                    full.reason,
                    "external volume is 85.0% used, at or over the 80% cap"
                );
                assert_eq!(rank(0.0, narrow).disposition, Disposition::Admit);
            }
        }

        {
            let mut host = machine("air-16", 90.0, 0, 0, false, false);
            host.load.as_mut().unwrap().memory_available_bytes = Some(4_855 << 20);
            let machines = vec![host];
            let decisions = std::collections::BTreeMap::from([(
                machines[0].machine_id.clone(),
                serde_json::from_value(serde_json::json!({
                    "decision": "allow", "reason": "healthy",
                    "heavy_idle_percent": 0.0, "narrow_idle_percent": 0.0
                }))
                .unwrap(),
            )]);
            let mut mem_policy = policy.clone();
            mem_policy.minimum_available_memory_mib = 2_048;
            let verdict = rank_windows(
                &machines,
                WindowKind::Heavy,
                "mc-other",
                &PlaceNeed {
                    named: true,
                    cores: 2.0,
                    memory_mib: 4_096,
                    ..Default::default()
                },
                |machine| (&mem_policy, &decisions[&machine.machine_id]),
                2_000,
                &Default::default(),
            )
            .remove(0);
            assert_eq!(verdict.disposition, Disposition::Wait);
            assert!(
                verdict.reason.contains("6144 MiB"),
                "unexpected reason: {}",
                verdict.reason
            );
            // a waiting host still says how much disk it has
            assert_eq!(verdict.home_free_disk_gib, Some(100.0));

            // a restarting daemon has reported nothing yet; its settings still rule it out
            let mut restarting = machines;
            restarting[0].load = None;
            mem_policy.heavy_windows = 0;
            let verdict = rank_windows(
                &restarting,
                WindowKind::Heavy,
                "mc-other",
                &PlaceNeed::default(),
                |machine| (&mem_policy, &decisions[&machine.machine_id]),
                2_000,
                &Default::default(),
            )
            .remove(0);
            assert_eq!(verdict.disposition, Disposition::Never);
        }
    }

    #[test]
    fn default_heavy_priority_lets_aged_wide_jobs_overtake_fresh_narrow_ones() {
        let mut policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "fixture",
            "fixture",
        );
        policy.exec_narrow_cores = std::num::NonZeroU32::new(4);
        policy.priority_aging_secs = 600;
        policy.priority_aging_step = 10;
        policy.priority_aging_ceiling = Some(20);

        let narrow = default_heavy_priority(4, &policy);
        let wide = default_heavy_priority(8, &policy);
        assert_eq!(narrow, 15);
        assert_eq!(wide, HEAVY_PRIORITY);

        let entry = |priority, since_ms| -> crate::windows::WindowEntry {
            serde_json::from_value(serde_json::json!({
                "id": "w1",
                "kind": "heavy",
                "holder_pid": 1,
                "holder_started_ms": 0,
                "command": "build",
                "since_ms": since_ms,
                "priority": priority,
            }))
            .unwrap()
        };
        let fresh_narrow =
            crate::windows::effective_priority(&entry(narrow, 600_000), &policy, 600_000);
        let aged_wide = crate::windows::effective_priority(&entry(wide, 0), &policy, 600_000);
        assert!(aged_wide > fresh_narrow);
    }
}
