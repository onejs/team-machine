use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{WindowEntry, WindowKind, WindowState, age, holder_alive, holder_label};
use crate::config_engine::MachinePolicy;

const STATE_FILE: &str = "watchdog.json";

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Watchdog {
    first_seen: HashMap<String, u64>,
    notices: HashMap<String, Notice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reported_waits_through_ms: Option<u64>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Notice {
    entry_id: String,
    title: String,
    message: String,
    sent: bool,
}

impl Watchdog {
    fn read(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, path: &Path) -> Result<()> {
        crate::paths::atomic_write_private(path, &serde_json::to_vec(self)?)
    }

    fn record(
        &mut self,
        state: &WindowState,
        ceiling: u64,
        policy: &MachinePolicy,
        now: u64,
    ) -> HashSet<String> {
        self.first_seen
            .retain(|id, _| state.grants.iter().any(|grant| grant.id == *id));
        self.notices.retain(|_, notice| {
            !notice.sent
                || state
                    .grants
                    .iter()
                    .chain(&state.pending)
                    .any(|entry| entry.id == notice.entry_id)
        });
        let mut expired = HashSet::new();
        if ceiling == 0 {
            self.reported_waits_through_ms = None;
            return expired;
        }
        for grant in state.grants.iter().filter(|grant| exclusive(grant)) {
            let since = grant
                .granted_ms
                .or(grant.command_started_ms)
                .unwrap_or_else(|| *self.first_seen.entry(grant.id.clone()).or_insert(now));
            if now.saturating_sub(since) < ceiling {
                continue;
            }
            expired.insert(grant.id.clone());
            self.notices.entry(format!("expired:{}", grant.id)).or_insert_with(|| Notice {
                entry_id: grant.id.clone(),
                title: "Quiet window overdue".into(),
                message: format!("Grant {} held {} by {} reached its {} ceiling. The daemon is ending the grant.",
                    grant.id, age(now, since), holder_label(grant), age(ceiling, 0)),
                sent: false,
            });
        }
        let waiters = state
            .pending
            .iter()
            .filter(|entry| entry.kind == WindowKind::Quiet);
        let oldest = waiters.clone().min_by_key(|entry| entry.since_ms);
        // each grant lasts at most the ceiling, so a queue of n drains within n ceilings.
        let drain = ceiling.saturating_mul(waiters.clone().count().max(1) as u64);
        // keep the report active until every waiter it covered has left the queue.
        self.reported_waits_through_ms = self
            .reported_waits_through_ms
            .filter(|through| oldest.is_some_and(|entry| entry.since_ms <= *through));
        if self.reported_waits_through_ms.is_none()
            && let Some(entry) = oldest.filter(|entry| now.saturating_sub(entry.since_ms) >= drain)
        {
            self.reported_waits_through_ms = waiters.map(|entry| entry.since_ms).max();
            self.notices
                .entry(format!("waiting:{}", entry.id))
                .or_insert_with(|| Notice {
                    entry_id: entry.id.clone(),
                    title: "Quiet window waiting".into(),
                    message: wait_message(entry, state, policy, now, false),
                    sent: false,
                });
        }
        expired
    }
}

fn exclusive(entry: &WindowEntry) -> bool {
    entry.kind == WindowKind::Quiet || entry.borrowed_quiet
}

pub(crate) fn contended_drain(
    state: &WindowState,
    quiet: &WindowEntry,
    policy: &MachinePolicy,
    now: u64,
) -> Option<String> {
    if policy.quiet_patience_secs == 0 || quiet.successor_of.is_some() {
        return None;
    }
    let mut blocked = state
        .pending
        .iter()
        .skip_while(|entry| entry.id != quiet.id)
        .skip(1)
        .filter(|entry| {
            entry.kind == WindowKind::Heavy
                && !entry.unavailable
                && entry.successor_of.is_none()
                && !super::light_heavy(entry)
        });
    let oldest = blocked.next()?;
    let waited = now.saturating_sub(oldest.since_ms);
    if waited < policy.quiet_patience_secs.saturating_mul(1000) {
        return None;
    }
    let count = 1 + blocked.count();
    Some(format!(
        "Released a quiet reservation that held {count} later heavy requests for up to {}. Retry on a quieter host. {}",
        age(now, oldest.since_ms),
        wait_message(quiet, state, policy, now, true),
    ))
}

pub(crate) fn record_contended(quiet: &WindowEntry, reason: &str) -> Result<()> {
    let path = super::windows_dir()?.join(STATE_FILE);
    let mut watchdog = Watchdog::read(&path)?;
    watchdog.notices.insert(
        format!("contended:{}", quiet.id),
        Notice {
            entry_id: quiet.id.clone(),
            title: "Quiet window waiting".into(),
            message: reason.into(),
            sent: false,
        },
    );
    watchdog.write(&path)
}

fn wait_message(
    entry: &WindowEntry,
    state: &WindowState,
    policy: &MachinePolicy,
    now: u64,
    contended: bool,
) -> String {
    let reason = entry
        .waiting_for
        .as_deref()
        .unwrap_or("waiting for admission");
    let quiet = state
        .grants
        .iter()
        .filter(|grant| grant.kind == WindowKind::Quiet);
    let draining = super::counted_heavy(&state.grants).filter(|grant| {
        (contended || reason.starts_with("draining "))
            && super::drains_before_quiet(grant, policy)
            && entry.successor_of.as_deref() != Some(&grant.id)
    });
    let blockers = quiet
        .chain(draining)
        .take(3)
        .map(|grant| {
            let held = grant
                .granted_ms
                .map_or_else(|| "unknown".into(), |at| age(now, at));
            format!("{} ({}, held {held})", grant.id, holder_label(grant))
        })
        .collect::<Vec<_>>()
        .join(", ");
    let detail = if blockers.is_empty() {
        reason.to_owned()
    } else {
        format!("Blocking grants: {blockers}")
    };
    let queued = state
        .pending
        .iter()
        .filter(|entry| entry.kind == WindowKind::Quiet)
        .count();
    let queue = if queued > 1 {
        format!(" The quiet queue has {queued} requests.")
    } else {
        String::new()
    };
    format!(
        "Request {} has waited {} under {}. {detail}.{queue}",
        entry.id,
        age(now, entry.since_ms),
        holder_label(entry)
    )
}

// keep admission closed until the enrolled workload has actually stopped.
fn end_work(grant: &WindowEntry) -> bool {
    let mut running = false;
    if let Some(pgid) = grant.pgid.filter(|&pgid| {
        crate::pty::process_group_alive(pgid) && unsafe { libc::getpgrp() } != pgid as i32
    }) {
        running = true;
        crate::pty::signal_process_group(pgid, libc::SIGKILL);
    }
    for &(pid, started) in &grant.members {
        if pid > 1 && pid != std::process::id() && holder_alive(pid, started) {
            running = true;
            // safety: this pid still has the member's recorded start identity.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
    running
}

pub(crate) fn maintain(machine: &crate::machine::Machine) -> Result<Vec<(String, Notice)>> {
    let dir = super::windows_dir()?;
    let path = dir.join(STATE_FILE);
    let snapshot = super::read_state(&dir.join("state.json"))?;
    let quiet = snapshot.grants.iter().any(exclusive)
        || snapshot
            .pending
            .iter()
            .any(|entry| entry.kind == WindowKind::Quiet)
        || path.exists();
    if !quiet {
        if crate::quiet_pause::journal_exists(&dir) {
            super::try_gate(Duration::from_millis(200), |_| ())?;
        }
        return Ok(Vec::new());
    }
    let engine = crate::config_engine::runtime_global_engine()?;
    let policy = engine.machine_policy(machine.id(), machine.label());
    Ok(super::try_gate(Duration::from_millis(200), |state| {
        maintain_gated(
            &path,
            state,
            engine.windows.quiet_max_ms,
            &policy,
            crate::events::now_ms(),
        )
    })?
    .transpose()?
    .unwrap_or_default())
}

fn maintain_gated(
    path: &Path,
    state: &mut WindowState,
    ceiling: u64,
    policy: &MachinePolicy,
    now: u64,
) -> Result<Vec<(String, Notice)>> {
    let mut watchdog = Watchdog::read(path)?;
    let previous = watchdog.clone();
    let expired = watchdog.record(state, ceiling, policy, now);
    if watchdog != previous {
        if watchdog == Watchdog::default() {
            std::fs::remove_file(path)?;
        } else {
            watchdog.write(path)?;
        }
    }
    state
        .grants
        .retain(|grant| !expired.contains(&grant.id) || end_work(grant));
    Ok(watchdog
        .notices
        .into_iter()
        .filter(|(_, notice)| !notice.sent)
        .collect())
}

pub(crate) fn mail(machine: String, notices: Vec<(String, Notice)>) {
    use crate::commands::alert::{AlertRequest, AlertTier, mail_machine_agent_keyed};
    static MAIL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_mail) = MAIL.try_lock() else { return };
    for (key, notice) in notices {
        let request = AlertRequest {
            require_coordinator: false,
            title: notice.title,
            message: notice.message,
            tier: AlertTier::Strong,
            session_id: None,
            session_label: None,
            machine: Some(machine.clone()),
            project: None,
            severity: None,
            reference: None,
        };
        let message_id = format!("window-watchdog:{machine}:{key}");
        let result = mail_machine_agent_keyed(&request, "window-watchdog", Some(&message_id))
            .and_then(|_| {
                super::with_gate(|_| -> Result<()> {
                    let path = super::windows_dir()?.join(STATE_FILE);
                    let mut watchdog = Watchdog::read(&path)?;
                    if let Some(notice) = watchdog.notices.get_mut(&key) {
                        notice.sent = true;
                        watchdog.write(&path)?;
                    }
                    Ok(())
                })?
            });
        if let Err(error) = result {
            tracing::warn!(%error, %key, "cannot deliver window watchdog notice");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    use super::super::tests::entry;
    use super::*;

    #[test]
    fn revokes_exclusive_work_and_keeps_one_notice_per_incident() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let policy = crate::config_engine::machine_policy(
            &Default::default(),
            &Default::default(),
            "machine",
            "machine",
        );
        let mut workload = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut loan = entry("borrowed", WindowKind::Heavy);
        loan.borrowed_quiet = true;
        loan.granted_ms = Some(1_000);
        loan.pgid = Some(workload.id());
        let mut quiet = entry("held", WindowKind::Quiet);
        quiet.granted_ms = loan.granted_ms;
        quiet.holder_pid = std::process::id();
        quiet.holder_started_ms = super::super::process_started_ms(quiet.holder_pid).unwrap();
        let mut maintenance = entry("maintenance", WindowKind::Heavy);
        maintenance.command = "pty retention".into();
        maintenance.granted_ms = Some(1);
        let mut waiter = entry("profiling", WindowKind::Quiet);
        waiter.since_ms = 1_000;
        waiter.waiting_for = Some("draining heavy work".into());
        let mut state = WindowState {
            grants: vec![loan, quiet, maintenance],
            pending: vec![waiter],
            ..Default::default()
        };
        assert!(
            maintain_gated(&path, &mut state, 300_000, &policy, 300_999)
                .unwrap()
                .is_empty()
        );
        let notices = maintain_gated(&path, &mut state, 300_000, &policy, 301_000).unwrap();
        assert_eq!(notices.len(), 3);
        assert_eq!(workload.wait().unwrap().signal(), Some(libc::SIGKILL));
        let mut watchdog = Watchdog::read(&path).unwrap();
        let wait = watchdog.notices.get_mut("waiting:profiling").unwrap();
        assert!(wait.message.contains("pty retention"));
        wait.sent = true;
        watchdog.write(&path).unwrap();

        let pending = maintain_gated(&path, &mut state, 300_000, &policy, 320_000).unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(state.grants.len(), 1);
        assert_eq!(state.grants[0].id, "maintenance");
    }
}
