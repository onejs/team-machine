use std::collections::{HashMap, HashSet};
use std::io;
use std::mem::{MaybeUninit, size_of};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::process_classifier::{
    ProcessClass, classify, comm_base, is_ci_runner, is_harness_base, is_tm_control_base,
};
use crate::process_env::{markers_owner, process_markers, proven_session_wrapper};
use crate::process_hygiene::PsRow;
use crate::session::SessionRecord;
use crate::windows::{self, WindowKind, WindowState};

// xnu's proc_info_private.h. unlike getpriority, this reports the target's
// external bit independently of any self-imposed background policy.
const INTERNAL_BACKGROUND: u32 = 0x8000;
const EXTERNAL_BACKGROUND: u32 = 0x10000;
const PROC_PIDT_BSDINFOWITHUNIQID: libc::c_int = 18;

#[repr(C)]
struct ProcessInfo {
    bsd: libc::proc_bsdinfo,
    executable_uuid: [u8; 16],
    unique_id: u64,
    original_parent: u64,
    pid_version: i32,
    original_parent_version: i32,
    reserved: [u64; 2],
}

impl ProcessInfo {
    fn read(pid: u32) -> Option<Self> {
        let mut info = MaybeUninit::<Self>::uninit();
        let size = size_of::<Self>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                PROC_PIDT_BSDINFOWITHUNIQID,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if read != size {
            return None;
        }
        let info = unsafe { info.assume_init() };
        (info.bsd.pbi_uid == unsafe { libc::geteuid() }
            && info.unique_id != 0
            && !crate::session::bsdinfo_is_defunct(&info.bsd))
        .then_some(info)
    }

    fn started_us(&self) -> u64 {
        self.bsd.pbi_start_tvsec * 1_000_000 + self.bsd.pbi_start_tvusec
    }

    fn change(&self, from_us: u64) -> Change {
        Change {
            pid: self.bsd.pbi_pid,
            started_us: self.started_us(),
            from_us,
            session_leader: self.session_id() == self.bsd.pbi_pid,
        }
    }

    fn session_id(&self) -> u32 {
        unsafe { libc::getsid(self.bsd.pbi_pid as libc::pid_t) }
            .try_into()
            .unwrap_or(0)
    }
}

#[derive(Deserialize, Serialize)]
struct Change {
    pid: u32,
    started_us: u64,
    from_us: u64,
    session_leader: bool,
}

impl Change {
    fn set_background(&self, unique_id: u64, background: bool) -> Result<bool> {
        let Some(info) = ProcessInfo::read(self.pid) else {
            anyhow::ensure!(
                !windows::holder_alive(self.pid, self.started_us / 1_000),
                "pid {} priority unavailable",
                self.pid
            );
            return Ok(false);
        };
        if info.unique_id != unique_id || info.started_us() != self.started_us {
            return Ok(false);
        }
        let flags = info.bsd.pbi_flags;
        if (background && flags & (INTERNAL_BACKGROUND | EXTERNAL_BACKGROUND) != 0)
            || (!background && flags & EXTERNAL_BACKGROUND == 0)
        {
            return Ok(false);
        }
        let value = if background { libc::PRIO_DARWIN_BG } else { 0 };
        // the same operation as taskpolicy -b/-B -p without a helper process.
        if unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, self.pid, value) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).with_context(|| format!("pid {} priority", self.pid));
            }
            return Ok(false);
        }
        Ok(true)
    }
}

#[derive(Deserialize, Serialize)]
struct Ledger {
    grant: String,
    boot_ms: u64,
    changed: HashMap<u64, Change>,
}

impl Ledger {
    fn read(path: &Path, boot_ms: u64) -> Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let ledger: Self = serde_json::from_slice(&bytes)?;
        if ledger.boot_ms != boot_ms {
            std::fs::remove_file(path)?;
            return Ok(None);
        }
        Ok(Some(ledger))
    }

    fn persist(&self, path: &Path) -> Result<()> {
        crate::paths::atomic_write_private(path, &serde_json::to_vec(self)?)
    }

    fn inherit(&mut self, processes: &[ProcessInfo]) -> bool {
        let previous = self.changed.len();
        let sessions: HashMap<_, _> = processes
            .iter()
            .filter_map(|info| {
                let change = self.changed.get(&info.unique_id)?;
                change
                    .session_leader
                    .then_some((change.pid, change.from_us))
            })
            .collect();
        // original parent survives launchd adoption. visit parents first so
        // one scan covers new generations, including inside a proven session
        // where an intermediate parent already exited.
        for info in processes {
            if info.bsd.pbi_flags & EXTERNAL_BACKGROUND != 0
                && !self.changed.contains_key(&info.unique_id)
                && (self
                    .changed
                    .get(&info.original_parent)
                    .is_some_and(|parent| info.started_us() > parent.from_us)
                    || (!sessions.is_empty()
                        && sessions
                            .get(&info.session_id())
                            .is_some_and(|from| info.started_us() > *from)))
            {
                self.changed
                    .insert(info.unique_id, info.change(info.started_us()));
            }
        }
        self.changed.len() != previous
    }

    fn restore(&mut self, path: &Path) -> Result<()> {
        // a final scan after clearing the parents catches forks that raced
        // release. persist the new identities before clearing their bit.
        for _ in 0..2 {
            let processes = census(crate::process_env::same_user_pids()?);
            if self.inherit(&processes) {
                self.persist(path)?;
            }
            let mut first_error = None;
            let mut changes: Vec<_> = self.changed.iter().collect();
            changes.sort_unstable_by_key(|(unique_id, _)| *unique_id);
            for (&unique_id, change) in changes {
                if let Err(error) = change.set_background(unique_id, false) {
                    first_error.get_or_insert(error);
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        if self.inherit(&census(crate::process_env::same_user_pids()?)) {
            self.persist(path)?;
            anyhow::bail!("new descendants inherited quiet priority during release");
        }
        Ok(std::fs::remove_file(path)?)
    }
}

fn census(pids: impl IntoIterator<Item = u32>) -> Vec<ProcessInfo> {
    let mut infos: Vec<_> = pids
        .into_iter()
        .filter(|&pid| pid > 1)
        .filter_map(ProcessInfo::read)
        .collect();
    infos.sort_unstable_by_key(|info| info.unique_id);
    infos
}

/// this user's processes at darwin background priority: e-cores only, throttled io.
pub(crate) fn background(rows: &[PsRow]) -> HashSet<u32> {
    let uid = unsafe { libc::geteuid() };
    census(rows.iter().filter(|row| row.uid == uid).map(|row| row.pid))
        .into_iter()
        .filter(|info| info.bsd.pbi_flags & (INTERNAL_BACKGROUND | EXTERNAL_BACKGROUND) != 0)
        .map(|info| info.bsd.pbi_pid)
        .collect()
}

fn boot_ms() -> Result<u64> {
    crate::startup_recovery::platform_boot_time_ms().context("OS boot time unavailable")
}

fn held(state: &WindowState, id: &str) -> bool {
    state.grants.iter().any(|entry| {
        entry.kind == WindowKind::Quiet
            && entry.id == id
            && windows::holder_alive(entry.holder_pid, entry.holder_started_ms)
    })
}

pub(crate) fn apply(
    grant: &str,
    rows: &[PsRow],
    measured: &HashSet<u32>,
    sessions: &[SessionRecord],
) -> Result<()> {
    let path = crate::home_layout::GOVERNOR_QUIET_PRIORITY.path()?;
    let boot_ms = boot_ms()?;
    let uid = unsafe { libc::geteuid() };
    let processes = census(rows.iter().filter(|row| row.uid == uid).map(|row| row.pid));
    let machine = crate::machine::this_machine_id();
    let candidates = owned_jobs(&processes, sessions, machine.as_deref(), measured, uid);
    windows::with_gate(|state| -> Result<()> {
        let mut ledger = Ledger::read(&path, boot_ms)?;
        if let Some(previous) = &mut ledger
            && previous.grant != grant
        {
            if held(state, &previous.grant) {
                return Ok(());
            }
            previous.restore(&path)?;
            ledger = None;
        }
        if !held(state, grant) {
            return Ok(());
        }
        let mut ledger = ledger.unwrap_or_else(|| Ledger {
            grant: grant.into(),
            boot_ms,
            changed: HashMap::new(),
        });
        let inherited = ledger.inherit(&processes);
        let supervisors: HashSet<_> = state
            .pending
            .iter()
            .chain(&state.grants)
            .chain(&state.released)
            .map(|entry| (entry.holder_pid, entry.holder_started_ms))
            .chain(super::window_ancestors(state))
            .chain(windows::quiet_members(state))
            .collect();
        let mut additions = Vec::new();
        for info in candidates {
            let pid = info.bsd.pbi_pid;
            if supervisors.contains(&(pid, info.started_us() / 1_000))
                || ledger.changed.contains_key(&info.unique_id)
                || info.bsd.pbi_flags & (INTERNAL_BACKGROUND | EXTERNAL_BACKGROUND) != 0
            {
                continue;
            }
            additions.push(info);
        }
        if additions.is_empty() && !inherited {
            return Ok(());
        }
        let from_us = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros())?;
        for info in &additions {
            ledger.changed.insert(info.unique_id, info.change(from_us));
        }
        ledger.persist(&path)?;
        let planned = ledger.changed.len();
        for info in additions.into_iter().rev() {
            let id = info.unique_id;
            match ledger.changed[&id].set_background(id, true) {
                Ok(true) => (),
                Ok(false) => {
                    ledger.changed.remove(&id);
                }
                Err(error) => {
                    ledger.changed.remove(&id);
                    tracing::warn!(%error, "cannot apply quiet window priority");
                }
            }
        }
        if ledger.changed.len() != planned {
            ledger.persist(&path)?;
        }
        Ok(())
    })?
}

fn owned_jobs<'a>(
    processes: &'a [ProcessInfo],
    records: &[SessionRecord],
    machine: Option<&str>,
    measured: &HashSet<u32>,
    uid: u32,
) -> Vec<&'a ProcessInfo> {
    let mut sessions = HashMap::new();
    let mut leaders = HashMap::new();
    let mut wrappers = HashSet::new();
    for record in records.iter().filter(|record| {
        record.headless
            && record.launch_actor_kind.is_some()
            && !crate::authorization::human_launched(record)
            && !super::user_owned_session_command(record)
            && record
                .machine_id
                .as_deref()
                .is_none_or(|id| Some(id) == machine)
    }) {
        if let Some(wrapper) = proven_session_wrapper(record) {
            sessions.insert(record.id.as_str(), record);
            leaders.insert(record.pid, (record, wrapper));
            wrappers.insert(wrapper);
        }
    }
    if sessions.is_empty() {
        return Vec::new();
    }
    let mut lineage = HashMap::new();
    processes
        .iter()
        .filter(|info| {
            let pid = info.bsd.pbi_pid;
            if measured.contains(&pid) || wrappers.contains(&pid) {
                return false;
            }
            let markers = process_markers(pid);
            let record = match markers.as_ref() {
                Some(markers) if markers.user_owned || markers.independent => None,
                Some(markers) if markers.session.is_some() => {
                    markers_owner(markers, machine).and_then(|id| sessions.get(id).copied())
                }
                // platform binaries can hide their environment from sysctl.
                _ => leaders
                    .get(&pid)
                    .filter(|(_, wrapper)| info.bsd.pbi_ppid == *wrapper)
                    .map(|(record, _)| *record)
                    .or_else(|| lineage.get(&info.original_parent).copied()),
            };
            let Some(record) = record else { return false };
            lineage.insert(info.unique_id, record);
            if pid == record.pid && record.harness != crate::harness::Harness::Shell {
                return false;
            }
            crate::session_resources::process_exe_path(pid).is_some_and(|exe| {
                let base = comm_base(&exe);
                !exe.starts_with("/System/")
                    && !exe.starts_with("/usr/libexec/")
                    && !is_harness_base(&base)
                    && !is_tm_control_base(&base)
                    && !is_ci_runner(&base)
                    && !matches!(
                        classify(&exe, "", uid, false, false, false, &[]).class,
                        ProcessClass::System | ProcessClass::Nevertouch
                    )
            })
        })
        .collect()
}

pub(crate) fn release(grant: &str) -> Result<()> {
    recover_ledger(Some(grant))
}

pub(super) fn recover() -> Result<()> {
    recover_ledger(None)
}

fn recover_ledger(released: Option<&str>) -> Result<()> {
    let path = crate::home_layout::GOVERNOR_QUIET_PRIORITY.path()?;
    if !path.try_exists()? {
        return Ok(());
    }
    windows::with_gate(|state| -> Result<()> {
        if let Some(mut ledger) = Ledger::read(&path, boot_ms()?)?
            && (released == Some(ledger.grant.as_str()) || !held(state, &ledger.grant))
        {
            ledger.restore(&path)?;
        }
        Ok(())
    })?
}
