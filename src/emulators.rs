//! Emulator socket measurements and admission occupancy.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::process::Command;

use crate::config_engine::MachinePolicy;
use crate::session_resources::SimClaim;

/// the console ports adb scans for emulators: emulator-5554..emulator-5682,
/// each with its adb port one above.
const FIRST_CONSOLE_PORT: u16 = 5554;
const LAST_CONSOLE_PORT: u16 = 5682;

/// (local port, remote endpoint) -> bytes in plus out, for one process's
/// connections on an emulator's console and adb ports.
pub type Traffic = BTreeMap<(u16, String), u64>;

/// one `nettop` sample of a process's tcp sockets.
#[derive(Debug, Default, PartialEq)]
pub struct Sockets {
    pub listening: BTreeSet<u16>,
    pub connections: Traffic,
}

fn port_of(endpoint: &str) -> Option<u16> {
    endpoint.rsplit([':', '.']).next()?.parse().ok()
}

/// `nettop -L 1 -m tcp -n -J bytes_in,bytes_out -p <pid>` rows:
/// `tcp4 127.0.0.1:5555<->127.0.0.1:58954,300,5000,`; a `*:*` remote is a
/// listener. the per-process header and summary rows are skipped.
pub fn parse_nettop(text: &str) -> Sockets {
    let mut sockets = Sockets::default();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("tcp4 ").or(line.strip_prefix("tcp6 ")) else {
            continue;
        };
        let mut fields = rest.split(',');
        let Some((local, remote)) = fields.next().and_then(|pair| pair.split_once("<->")) else {
            continue;
        };
        let Some(port) = port_of(local) else {
            continue;
        };
        if remote.starts_with('*') {
            sockets.listening.insert(port);
            continue;
        }
        let bytes: u64 = fields
            .take(2)
            .filter_map(|field| field.trim().parse::<u64>().ok())
            .sum();
        *sockets
            .connections
            .entry((port, remote.to_string()))
            .or_default() += bytes;
    }
    sockets
}

/// the serial a process serves: the lowest console port in adb's range that
/// it listens on together with the adb port above it.
pub fn serial_of(sockets: &Sockets) -> Option<String> {
    (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT)
        .step_by(2)
        .find(|port| sockets.listening.contains(port) && sockets.listening.contains(&(port + 1)))
        .map(|port| format!("emulator-{port}"))
}

fn console_port(serial: &str) -> Option<u16> {
    serial
        .to_ascii_lowercase()
        .strip_prefix("emulator-")?
        .parse()
        .ok()
}

/// the connections on this serial's console and adb ports.
pub fn serial_traffic(sockets: &Sockets, serial: &str) -> Traffic {
    let Some(console) = console_port(serial) else {
        return Traffic::new();
    };
    sockets
        .connections
        .iter()
        .filter(|((port, _), _)| *port == console || *port == console + 1)
        .map(|(key, bytes)| (key.clone(), *bytes))
        .collect()
}

/// one running emulator process as sampled this tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub serial: String,
    pub pid: u32,
    pub started_ms: u64,
    pub traffic: Traffic,
}

#[derive(Debug, Clone)]
struct Seen {
    pid: u32,
    started_ms: u64,
    traffic: Traffic,
    quiet_since_ms: u64,
}

/// when each running emulator's ports last carried traffic, as far as this
/// daemon has seen. an emulator first seen, a new process on the serial, a
/// byte moved or a connection opened or closed restarts its quiet clock; a
/// serial missing from a sample loses its history, so only uninterrupted
/// fresh samples ever prove an emulator idle.
#[derive(Debug, Default)]
pub struct IdleTracker {
    seen: HashMap<String, Seen>,
}

impl IdleTracker {
    pub(crate) fn observe(
        &mut self,
        rows: &[crate::process_hygiene::ProcRow],
        own_uid: u32,
        now_ms: u64,
    ) -> Vec<EmulatorObservation> {
        let samples = rows
            .iter()
            .filter(|row| row.uid == own_uid && is_emulator_process(&row.exe))
            .filter_map(|row| {
                let started_ms = row.start_ms?;
                let sockets = sample_sockets(row.pid)?;
                let serial = serial_of(&sockets)?;
                Some(Sample {
                    traffic: serial_traffic(&sockets, &serial),
                    serial,
                    pid: row.pid,
                    started_ms,
                })
            });
        let mut next = HashMap::new();
        for sample in samples {
            let quiet_since_ms = match self.seen.get(&sample.serial) {
                Some(seen)
                    if seen.pid == sample.pid
                        && seen.started_ms == sample.started_ms
                        && seen.traffic == sample.traffic =>
                {
                    seen.quiet_since_ms
                }
                _ => now_ms,
            };
            next.insert(
                sample.serial,
                Seen {
                    pid: sample.pid,
                    started_ms: sample.started_ms,
                    traffic: sample.traffic,
                    quiet_since_ms,
                },
            );
        }
        let observations = next
            .iter()
            .map(|(serial, seen)| EmulatorObservation {
                serial: serial.clone(),
                pid: seen.pid,
                started_ms: seen.started_ms,
                quiet_since_ms: seen.quiet_since_ms,
            })
            .collect();
        self.seen = next;
        observations
    }
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct EmulatorObservation {
    serial: String,
    pid: u32,
    started_ms: u64,
    quiet_since_ms: u64,
}

/// the one session holding `serial`, when exactly one does. a `pid:` holder
/// is a person or tool, never a session, so it owns nothing provable here.
pub fn claim_owner(serial: &str, claims: &[SimClaim]) -> Option<(String, u64)> {
    let rows: Vec<&SimClaim> = claims
        .iter()
        .filter(|claim| claim.udid.eq_ignore_ascii_case(serial))
        .collect();
    let owners: BTreeSet<&str> = rows.iter().map(|claim| claim.session.as_str()).collect();
    let [owner] = owners.into_iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    if owner.starts_with("pid:") {
        return None;
    }
    let claimed_at = rows.iter().map(|claim| claim.claimed_at).max()?;
    Some((owner.to_string(), claimed_at))
}

/// sample one emulator process's sockets; `None` when nettop fails.
pub fn sample_sockets(pid: u32) -> Option<Sockets> {
    let output = Command::new("/usr/bin/nettop")
        .args(["-L", "1", "-m", "tcp", "-n", "-J", "bytes_in,bytes_out"])
        .args(["-p", &pid.to_string()])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_nettop(&String::from_utf8_lossy(&output.stdout)))
}

/// an emulator's own process: `qemu-system-*`, which serves the ports. the
/// `emulator` launcher above it serves nothing.
pub fn is_emulator_process(exe: &str) -> bool {
    exe.rsplit('/')
        .next()
        .is_some_and(|base| base.starts_with("qemu-system"))
}

/// heavy window slots claimed running emulators occupy: one each, at most
/// `emulator_heavy_slots`, and never the last slot, so builds still progress
/// beside a persistent emulator.
pub fn occupancy(claimed_running: u32, policy: &MachinePolicy) -> u32 {
    claimed_running
        .min(policy.emulator_heavy_slots)
        .min(policy.heavy_windows.saturating_sub(1))
}

/// [`occupancy`] measured here: android claim rows whose holder is not proven
/// ended and whose console port has a listener.
pub fn heavy_occupants(policy: &MachinePolicy) -> u32 {
    if occupancy(u32::MAX, policy) == 0 {
        return 0;
    }
    let claims = crate::session_resources::read_sim_claims().unwrap_or_default();
    let serials: BTreeSet<String> = claims
        .iter()
        .filter(|claim| console_port(&claim.udid).is_some())
        .filter(|claim| {
            claim.session.starts_with("pid:")
                || !crate::session_resources::claim_session_ended(&claim.session, 0)
        })
        .map(|claim| claim.udid.to_ascii_lowercase())
        .collect();
    if crate::windows::quiet_active() {
        return occupancy(serials.len() as u32, policy);
    }
    let running = serials
        .iter()
        .filter_map(|serial| console_port(serial))
        .filter(|port| console_listening(*port))
        .count();
    occupancy(running as u32, policy)
}

fn console_listening(port: u16) -> bool {
    Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
        .output()
        .is_ok_and(|output| !output.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETTOP: &str = "\
,bytes_in,bytes_out,
qemu-system-aarch64.84368,9300,9300,
tcp4 127.0.0.1:5554<->*:*,,,
tcp4 127.0.0.1:5555<->*:*,,,
tcp4 127.0.0.1:8554<->*:*,,,
tcp4 127.0.0.1:5555<->127.0.0.1:61000,4000,5000,
tcp4 127.0.0.1:8554<->127.0.0.1:61010,300,0,
";

    #[test]
    fn emulator_port_census_binds_load_without_leaving_no_slot() {
        {
            let sockets = parse_nettop(NETTOP);
            assert_eq!(serial_of(&sockets).as_deref(), Some("emulator-5554"));
            // the grpc port's bytes are not adb or console traffic.
            assert_eq!(
                serial_traffic(&sockets, "emulator-5554"),
                [((5555, "127.0.0.1:61000".to_string()), 9000)].into()
            );
            assert_eq!(
                serial_of(&parse_nettop("tcp4 127.0.0.1:5554<->*:*,,,\n")),
                None
            );
        }

        {
            let policy = |heavy_windows, emulator_heavy_slots| MachinePolicy {
                heavy_windows,
                emulator_heavy_slots,
                ..crate::config_engine::machine_policy(
                    &Default::default(),
                    &Default::default(),
                    "m",
                    "m",
                )
            };
            assert_eq!(occupancy(3, &policy(4, 0)), 0);
            assert_eq!(occupancy(3, &policy(4, 2)), 2);
            assert_eq!(occupancy(3, &policy(3, 5)), 2);
            assert_eq!(occupancy(1, &policy(1, 1)), 0);
            assert_eq!(occupancy(1, &policy(2, 1)), 1);
        }
    }
}
