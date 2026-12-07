use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub(crate) const CRASH_BUDGET_EXITS: usize = 5;
pub(crate) const CRASH_BUDGET_WINDOW: Duration = Duration::from_secs(5 * 60);

/// How long exits are absorbed while a dependency is down, before the crash
/// budget governs again.
///
/// Bounded rather than indefinite so a supervisor cannot go permanently quiet:
/// if the reachability probe is ever wrong about a network (a firewall that
/// blocks it, say), a genuinely crashing service still escalates, just later.
/// Long enough to cover the outages that actually happen -- a closed lid, a
/// flight, an ISP.
pub(crate) const DEPENDENCY_OUTAGE_PATIENCE: Duration = Duration::from_secs(12 * 60 * 60);

pub(crate) struct CrashBudget {
    exits: VecDeque<Instant>,
    absorbing_since: Option<Instant>,
}

impl CrashBudget {
    pub(crate) fn new() -> Self {
        Self {
            exits: VecDeque::with_capacity(CRASH_BUDGET_EXITS),
            absorbing_since: None,
        }
    }

    /// Record a child exit; `true` once the budget is spent.
    ///
    /// `dependency_available` is whether the things the child needs in order to
    /// run at all were up when it died. An exit taken while they were not is
    /// that outage rather than a crash, and does not count.
    ///
    /// Five exits inside five minutes is nothing for a service whose dependency
    /// just vanished -- cloudflared burns that in seconds -- so without this a
    /// brief outage stops a healthy service and pages someone for something
    /// they did not cause. On 2026-08-19 that took the tunnel down on two
    /// machines at once and left every remote route dead until a human noticed
    /// and restarted them by hand. The caller's normal backoff still runs, so
    /// the child keeps retrying throughout and comes back on its own when the
    /// dependency does.
    ///
    /// This generalizes the rule the cloud writer already applied to the local
    /// daemon. Classifying after the exit rather than before the spawn is
    /// deliberate, and matches that note: one rule then covers a child that
    /// never got off the ground and one killed mid-flight, for any number of
    /// restarts.
    pub(crate) fn record_exit(
        &mut self,
        now: Instant,
        service: &str,
        dependency_available: bool,
    ) -> bool {
        if dependency_available {
            if let Some(since) = self.absorbing_since.take() {
                eprintln!(
                    "[team-machine supervisor] {service} has its dependencies back after {}s; the crash budget governs again",
                    now.duration_since(since).as_secs()
                );
            }
        } else {
            let since = *self.absorbing_since.get_or_insert(now);
            let absorbed = now.duration_since(since);
            if absorbed < DEPENDENCY_OUTAGE_PATIENCE {
                eprintln!(
                    "[team-machine supervisor] {service} exited while it could not reach the network; charging this to the outage rather than the crash budget ({}s so far)",
                    absorbed.as_secs()
                );
                return false;
            }
            eprintln!(
                "[team-machine supervisor] {service} has had no network for {} minutes; letting the crash budget govern again",
                absorbed.as_secs() / 60
            );
        }
        while self
            .exits
            .front()
            .is_some_and(|exit| now.duration_since(*exit) > CRASH_BUDGET_WINDOW)
        {
            self.exits.pop_front();
        }
        self.exits.push_back(now);
        self.exits.len() >= CRASH_BUDGET_EXITS
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FailureMarker {
    service: String,
    detected_at_ms: u128,
    supervisor_pid: u32,
    exits: usize,
    window_seconds: u64,
    #[serde(default)]
    build_sha: Option<String>,
    #[serde(default)]
    runtime: Option<PathBuf>,
    last_failure: String,
    /// The exits that spent the budget were caused by a dependency this service
    /// does not own being down, not by the service itself. Such a marker clears
    /// itself on the next start attempt — see [`require_no_failure`].
    #[serde(default)]
    dependency_outage: bool,
}

pub(crate) fn failure_path(state_dir: &Path, service: &str) -> PathBuf {
    state_dir.join(format!("{service}.failed"))
}

pub(crate) fn clear_failure(state_dir: &Path, service: &str) -> Result<()> {
    let path = failure_path(state_dir, service);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

pub(crate) fn require_no_failure(state_dir: &Path, service: &str) -> Result<()> {
    require_no_failure_for_runtime(state_dir, service, None)
}

pub(crate) fn require_no_failure_for_runtime(
    state_dir: &Path,
    service: &str,
    runtime: Option<&Path>,
) -> Result<()> {
    let path = failure_path(state_dir, service);
    if !path.exists() {
        return Ok(());
    }
    let marker: FailureMarker = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    let current_build = crate::build_info::current().git_sha;
    if marker.build_sha.as_deref() != Some(current_build.as_str()) {
        clear_failure(state_dir, service)?;
        eprintln!(
            "[team-machine supervisor] retrying {service} under build {current_build}; its crash marker belongs to {}",
            marker.build_sha.as_deref().unwrap_or("a pre-build marker")
        );
        return Ok(());
    }
    if let (Some(failed), Some(selected)) = (marker.runtime.as_deref(), runtime)
        && failed != selected
    {
        clear_failure(state_dir, service)?;
        eprintln!(
            "[team-machine supervisor] retrying {service} with runtime {}; its crash marker belongs to {}",
            selected.display(),
            failed.display()
        );
        return Ok(());
    }
    // A service stopped by someone else's outage must not need a human to start
    // again once that outage is over. Holding those markers is what left this
    // machine with no fleet projection for twelve hours after a daemon restart
    // took the cloud writer down with it: the writer never caused the failure,
    // the daemon came back minutes later, and nothing retried. Retrying is
    // self-limiting — if the dependency is still down the budget re-escalates
    // within seconds, and the alert fires again.
    if marker.dependency_outage {
        clear_failure(state_dir, service)?;
        eprintln!(
            "[team-machine supervisor] retrying {service}; it was stopped by a dependency outage it did not cause ({})",
            marker.last_failure
        );
        return Ok(());
    }
    anyhow::bail!(
        "{service} is stopped after exhausting its crash budget under build {current_build}; inspect {} and restart it explicitly after fixing the failure",
        path.display()
    );
}

/// How long one connectivity probe may block.
const NETWORK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Anycast resolvers probed by literal IP, so proving the machine has a route
/// off itself never depends on the name resolution being tested separately.
const NETWORK_PROBE_ADDRS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

/// A name every probed resolver serves, used to prove resolution works at all.
const NETWORK_PROBE_NAME: &str = "one.one.one.one:443";

/// Whether this machine can currently reach the network its supervised
/// services need.
///
/// Two independent things must hold before a network-dependent child has any
/// chance of starting, and from the supervisor's side an outage of either is
/// indistinguishable from the child being broken: the machine needs a route off
/// itself, and it needs working name resolution.
///
/// Both are checked because the outage this exists for showed up as the second.
/// On 2026-08-19 cloudflared on two machines failed every edge SRV lookup
/// against `[::1]:53`, which is where Go's resolver goes when
/// `/etc/resolv.conf` names no nameserver. Whether the interfaces were also
/// down at that moment was never established, so this deliberately does not
/// depend on knowing: checking reachability alone would miss a resolver-only
/// failure, and checking resolution alone would miss a machine with no route,
/// and either miss ends in the same wrong answer -- calling the machine healthy
/// and stopping the service.
///
/// Neither probe is authoritative about the wider internet, and it does not
/// need to be. A false "unreachable" delays an alert; `DEPENDENCY_OUTAGE_PATIENCE`
/// bounds that. A false "reachable" costs only the pre-existing behaviour.
pub(crate) fn network_is_reachable() -> bool {
    NETWORK_PROBE_ADDRS.iter().any(|addr| {
        TcpStream::connect_timeout(
            &SocketAddr::new(IpAddr::V4(*addr), 443),
            NETWORK_PROBE_TIMEOUT,
        )
        .is_ok()
    }) && NETWORK_PROBE_NAME
        .to_socket_addrs()
        .is_ok_and(|mut resolved| resolved.next().is_some())
}

/// The lane a supervised service belongs to. Every service under this
/// supervisor is Team Machine's own (`cloud-writer`, `tunnel`), so the project
/// that owns the crash is the checkout the running binary was deployed from,
/// which is also where a fix for it has to land. `None` when the binary runs
/// outside a checkout. An alert with no lane is addressed to the coordinator
/// rather than guessed into somebody else's.
fn supervised_service_project() -> Option<String> {
    let executable = std::env::current_exe().ok()?;
    let root = crate::git::toplevel(executable.parent()?)?;
    Some(crate::scope::resolve(&root)).filter(|scope| !scope.is_empty())
}

pub(crate) fn escalate(
    state_dir: &Path,
    service: &str,
    last_failure: &str,
    dependency_outage: bool,
) -> Result<PathBuf> {
    // The supervisor used to resolve the lane manager itself and send to it on
    // every crash escalation. That was a second copy of the addressing rule and
    // an unconditional claim on an agent's attention.
    //
    // Both are gone: `deliver` posts the alert through the daemon, which turns
    // it into an inbox item and hands it to an agent only if the user's own
    // `inbox.rules` say a crashed service should wake somebody. A supervisor
    // crash is exactly the case a user WOULD write that rule for, but it is
    // their call to make and it lives in one place now.
    escalate_for_runtime(state_dir, service, last_failure, dependency_outage, None)
}

pub(crate) fn escalate_for_runtime(
    state_dir: &Path,
    service: &str,
    last_failure: &str,
    dependency_outage: bool,
    runtime: Option<&Path>,
) -> Result<PathBuf> {
    escalate_with(
        state_dir,
        service,
        last_failure,
        dependency_outage,
        runtime,
        |request| crate::commands::alert::deliver(request, true),
    )
}

fn escalate_with<F>(
    state_dir: &Path,
    service: &str,
    last_failure: &str,
    dependency_outage: bool,
    runtime: Option<&Path>,
    deliver: F,
) -> Result<PathBuf>
where
    F: FnOnce(&mut crate::commands::alert::AlertRequest) -> crate::commands::alert::AlertOutcome,
{
    let path = failure_path(state_dir, service);
    let marker = FailureMarker {
        service: service.to_string(),
        detected_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        supervisor_pid: std::process::id(),
        exits: CRASH_BUDGET_EXITS,
        window_seconds: CRASH_BUDGET_WINDOW.as_secs(),
        build_sha: Some(crate::build_info::current().git_sha),
        runtime: runtime.map(Path::to_path_buf),
        last_failure: last_failure.to_string(),
        dependency_outage,
    };
    let marker_result = (|| -> Result<()> {
        let tmp = path.with_extension(format!("failed.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(&marker)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, &path).with_context(|| format!("replace {}", path.display()))?;
        File::open(state_dir)?.sync_all()?;
        Ok(())
    })();

    let machine = crate::machine::Machine::load_or_init()
        .map(|machine| machine.current_label())
        .unwrap_or_else(|_| "unknown machine".to_string());
    let message = format!(
        "{service} crashed {CRASH_BUDGET_EXITS} times within {} minutes on {machine} and has been stopped. Last failure: {last_failure}. Inspect {}.",
        CRASH_BUDGET_WINDOW.as_secs() / 60,
        path.display()
    );
    let mut request = crate::commands::alert::AlertRequest {
        require_coordinator: false,
        title: "Team Machine crash loop stopped".to_string(),
        message,
        tier: crate::commands::alert::AlertTier::Strong,
        // `severity()` derives `warn` from Strong.
        severity: None,
        reference: None,
        session_id: None,
        session_label: None,
        machine: None,
        project: supervised_service_project(),
    };
    let outcome = deliver(&mut request);
    if let Err(error) = &marker_result {
        eprintln!(
            "[team-machine supervisor] {service} could not persist its crash-loop marker at {}: {error:#}",
            path.display()
        );
    }
    eprintln!(
        "[team-machine supervisor] {service} exhausted its crash budget; marker={} app_listeners={} local_notification={}{}",
        path.display(),
        outcome.listeners,
        outcome.notified,
        outcome
            .error
            .as_deref()
            .map(|error| format!(" broadcast_error={error}"))
            .unwrap_or_default()
    );
    marker_result?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::*;

    #[test]
    fn service_supervision_recovers_only_after_a_new_eligible_start() {
        {
            let state = tempfile::tempdir().unwrap();
            let mut budget = CrashBudget::new();
            let began = Instant::now();
            let mut observations = Vec::new();
            let mut alerts = 0;
            for attempt in 1..=CRASH_BUDGET_EXITS {
                let status = Command::new("/bin/sh")
                    .args(["-c", "exit 42"])
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(42));
                let crossed =
                    budget.record_exit(began + Duration::from_secs(attempt as u64), "probe", true);
                observations.push((attempt, crossed));
                if crossed {
                    escalate_with(
                        state.path(),
                        "probe",
                        "child exited with status 42",
                        false,
                        None,
                        |_| {
                            alerts += 1;
                            crate::commands::alert::AlertOutcome {
                                coordinator_accepted: false,
                                listeners: 1,
                                notified: true,
                                sound: false,
                                error: None,
                                suppressed: false,
                                handling: Some(crate::commands::alert::AlertHandling::Recorded),
                                item_id: None,
                            }
                        },
                    )
                    .unwrap();
                }
            }
            assert_eq!(
                observations,
                vec![(1, false), (2, false), (3, false), (4, false), (5, true)]
            );
            assert_eq!(alerts, 1);
            let marker = failure_path(state.path(), "probe");
            assert!(marker.is_file());
            let marker_json: serde_json::Value =
                serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(marker_json["exits"], CRASH_BUDGET_EXITS);
            assert_eq!(marker_json["lastFailure"], "child exited with status 42");
            assert_eq!(
                fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert!(require_no_failure(state.path(), "probe").is_err());
            println!(
                "positive: attempts={observations:?} alert_count={alerts} marker={}",
                marker.display()
            );

            let negative_state = tempfile::tempdir().unwrap();
            let status = Command::new("/bin/sh")
                .args(["-c", "exit 42"])
                .status()
                .unwrap();
            let mut negative_budget = CrashBudget::new();
            let crossed = negative_budget.record_exit(Instant::now(), "probe", true);
            assert_eq!(status.code(), Some(42));
            assert!(!crossed);
            assert!(!failure_path(negative_state.path(), "probe").exists());
            println!("negative: attempts=1 alert_count=0 marker=false");

            clear_failure(state.path(), "probe").unwrap();
            require_no_failure(state.path(), "probe").unwrap();
        }

        {
            let state = tempfile::tempdir().unwrap();
            let marker = failure_path(state.path(), "probe");
            fs::write(
                &marker,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "service": "probe",
                    "detectedAtMs": 1,
                    "supervisorPid": 2,
                    "exits": CRASH_BUDGET_EXITS,
                    "windowSeconds": CRASH_BUDGET_WINDOW.as_secs(),
                    "lastFailure": "legacy runtime failed"
                }))
                .unwrap(),
            )
            .unwrap();
            require_no_failure(state.path(), "probe").unwrap();
            assert!(!marker.exists(), "a pre-build marker must be consumed");

            fs::write(
                &marker,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "service": "probe",
                    "detectedAtMs": 1,
                    "supervisorPid": 2,
                    "exits": CRASH_BUDGET_EXITS,
                    "windowSeconds": CRASH_BUDGET_WINDOW.as_secs(),
                    "buildSha": "older-build",
                    "lastFailure": "old runtime failed"
                }))
                .unwrap(),
            )
            .unwrap();

            require_no_failure(state.path(), "probe").unwrap();
            assert!(
                !marker.exists(),
                "the obsolete stop marker must be consumed"
            );

            let alert = |_: &mut crate::commands::alert::AlertRequest| {
                crate::commands::alert::AlertOutcome {
                    coordinator_accepted: false,
                    listeners: 0,
                    notified: false,
                    sound: false,
                    error: None,
                    suppressed: false,
                    handling: Some(crate::commands::alert::AlertHandling::Recorded),
                    item_id: None,
                }
            };
            escalate_with(
                state.path(),
                "probe",
                "current runtime failed",
                false,
                None,
                alert,
            )
            .unwrap();
            let marker_json: serde_json::Value =
                serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(
                marker_json["buildSha"],
                crate::build_info::current().git_sha
            );
            assert!(require_no_failure(state.path(), "probe").is_err());
            let first_runtime = state.path().join("cloud-writer-first.js");
            let next_runtime = state.path().join("cloud-writer-next.js");
            assert!(
                require_no_failure_for_runtime(state.path(), "probe", Some(&next_runtime)).is_err()
            );
            escalate_with(
                state.path(),
                "probe",
                "writer failed",
                false,
                Some(&first_runtime),
                alert,
            )
            .unwrap();
            let bound: serde_json::Value =
                serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(bound["runtime"], serde_json::json!(first_runtime));
            assert!(
                require_no_failure_for_runtime(state.path(), "probe", Some(&first_runtime))
                    .is_err()
            );
            assert!(require_no_failure(state.path(), "probe").is_err());
            require_no_failure_for_runtime(state.path(), "probe", Some(&next_runtime)).unwrap();
            assert!(!marker.exists());
        }

        // A service the crash budget stopped because a dependency it does not own
        // was down must start again on its own once something tries, rather than
        // waiting for a human to notice hours later.
        {
            let state = tempfile::tempdir().unwrap();
            let marker = failure_path(state.path(), "probe");
            let alert = |_: &mut crate::commands::alert::AlertRequest| {
                crate::commands::alert::AlertOutcome {
                    coordinator_accepted: false,
                    listeners: 0,
                    notified: false,
                    sound: false,
                    error: None,
                    suppressed: false,
                    handling: None,
                    item_id: None,
                }
            };

            // Control: the service's own crash, under the current build, still
            // holds. Without this the test would pass even if the marker were
            // simply never enforced.
            escalate_with(
                state.path(),
                "probe",
                "runtime panicked",
                false,
                None,
                alert,
            )
            .unwrap();
            assert!(
                require_no_failure(state.path(), "probe").is_err(),
                "a crash the service caused must still need a human"
            );
            assert!(marker.exists(), "and must leave its marker in place");

            clear_failure(state.path(), "probe").unwrap();
            escalate_with(
                state.path(),
                "probe",
                "the local daemon never returned to serving",
                true,
                None,
                alert,
            )
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&fs::read(&marker).unwrap()).unwrap()["dependencyOutage"],
                serde_json::json!(true),
                "the marker must record whose failure it was"
            );
            require_no_failure(state.path(), "probe").unwrap();
            assert!(
                !marker.exists(),
                "a dependency-outage marker must be consumed so the service retries"
            );
        }
    }
}
