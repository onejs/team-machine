//! Signed, monotonic fleet membership shared by the cloud data plane.
//!
//! The coordinator derives this snapshot only from machine identities that
//! completed federation pairing and device identities approved locally by the
//! owner. The coordinator signs the complete snapshot with its Ed25519 machine
//! identity. Participants verify that identity against the coordinator
//! fingerprint pinned in `network.json` before caching the snapshot.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::cloud_devices::{TrustedDeviceV1, control_dir};
use crate::federation::{Network, PeerRecord};
use crate::machine::Machine;

const SNAPSHOT_VERSION: u8 = 1;
const SIGNING_DOMAIN: &[u8] = b"agentbus-fleet-membership-v1";
const MAX_FLEET_MEMBERS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FleetKeyRotationV1 {
    pub version: u8,
    pub previous_key_fingerprint: String,
    pub authorized_by_machine_id: String,
    pub authorized_at_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PinnedMachineEncryptionKeyV1 {
    pub version: u8,
    pub machine_id: String,
    pub public_key: String,
    pub key_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FleetMembershipState {
    Active,
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FleetMachineMembershipV1 {
    pub version: u8,
    pub state: FleetMembershipState,
    pub encryption_key: PinnedMachineEncryptionKeyV1,
    pub rotation: Option<FleetKeyRotationV1>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FleetDevicePrincipalV1 {
    pub version: u8,
    pub algorithm: String,
    pub device_id: String,
    pub public_key: String,
    pub key_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FleetDeviceMembershipV1 {
    pub version: u8,
    pub state: FleetMembershipState,
    pub principal: FleetDevicePrincipalV1,
    pub rotation: Option<FleetKeyRotationV1>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FleetMembershipSnapshotV1 {
    pub version: u8,
    pub network_id: String,
    pub revision: u64,
    pub issued_at_ms: u64,
    pub admin_machine_id: String,
    pub machines: Vec<FleetMachineMembershipV1>,
    pub devices: Vec<FleetDeviceMembershipV1>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignedFleetMembershipV1 {
    pub version: u8,
    pub admin_identity_public_key: String,
    pub snapshot: FleetMembershipSnapshotV1,
    pub signature: String,
}

fn registry_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join("fleet-membership.json")
}

pub fn coordinator_snapshot(network_id: &str, now_ms: u64) -> Result<SignedFleetMembershipV1> {
    if Network::load()?.is_some() {
        bail!("only the federation coordinator can issue fleet membership");
    }
    let mut machine = Machine::load_or_init().context("load coordinator identity")?;
    let encryption_public_key = machine
        .begin_encryption_enrollment()
        .context("prepare coordinator encryption identity")?
        .public_key
        .clone();
    let peers = PeerRecord::load_all().context("load paired fleet machines")?;
    let devices = crate::cloud_devices::list().map_err(anyhow::Error::msg)?;
    reconcile_and_sign_at(
        &control_dir()?,
        network_id,
        &machine,
        &encryption_public_key,
        peers,
        devices,
        now_ms,
    )
}

pub fn install_participant_snapshot(
    signed: SignedFleetMembershipV1,
) -> Result<FleetMembershipSnapshotV1> {
    let network = Network::load()?.context("this machine is not a federation participant")?;
    let machine = Machine::load_or_init().context("load participant identity")?;
    install_at(&control_dir()?, &network, &machine, signed)
}

/// The authorization boundary consumes local approvals plus the active device
/// principals in the last coordinator-signed snapshot. Local approvals win on
/// duplicate identity; conflicting keys fail closed instead of being merged.
pub fn authorized_devices() -> Result<Vec<TrustedDeviceV1>> {
    let devices = crate::cloud_devices::list().map_err(anyhow::Error::msg)?;
    let Some(signed) = verified_membership_at(&control_dir()?)? else {
        return Ok(devices);
    };
    merge_authorized_devices(devices, signed)
}

pub fn authorized_encryption_recipients() -> Result<Vec<TrustedDeviceV1>> {
    let devices = crate::cloud_devices::list().map_err(anyhow::Error::msg)?;
    let Some(signed) = verified_membership_at(&control_dir()?)? else {
        return Ok(devices);
    };
    merge_authorized_encryption_recipients(devices, signed)
}

fn verified_membership_at(dir: &Path) -> Result<Option<SignedFleetMembershipV1>> {
    let Some(signed) = load_at(dir)? else {
        return Ok(None);
    };
    if let Some(network) = Network::load()? {
        verify_participant_envelope(&signed, &network)?;
    } else {
        let machine = Machine::load_or_init().context("load coordinator identity")?;
        verify_coordinator_envelope(
            &signed,
            &signed.snapshot.network_id,
            machine.id(),
            &machine.keypair.public,
        )?;
    }
    Ok(Some(signed))
}

/// Return the last locally verified signed membership without issuing a new
/// coordinator snapshot. Participants use this for their supervised cloud
/// sidecar; the sidecar needs the signed expected-machine set even when the
/// legacy coordinator link is currently absent.
pub fn local_verified_membership() -> Result<Option<SignedFleetMembershipV1>> {
    verified_membership_at(&control_dir()?)
}

/// The machine that issued the last verified membership: the network host that
/// runs network-placement agents. `None` when no signed membership is installed.
pub fn network_host_machine_id() -> Result<Option<String>> {
    Ok(local_verified_membership()?.map(|signed| signed.snapshot.admin_machine_id))
}

fn merge_authorized_devices(
    mut devices: Vec<TrustedDeviceV1>,
    signed: SignedFleetMembershipV1,
) -> Result<Vec<TrustedDeviceV1>> {
    let mut device_ids: HashSet<String> = devices
        .iter()
        .map(|device| device.device_id.clone())
        .collect();
    let mut fingerprints: HashSet<String> = devices
        .iter()
        .map(|device| device.key_fingerprint.clone())
        .collect();
    for membership in signed.snapshot.devices {
        if membership.state != FleetMembershipState::Active {
            continue;
        }
        let principal = membership.principal;
        if device_ids.contains(&principal.device_id)
            || fingerprints.contains(&principal.key_fingerprint)
        {
            let exact = devices.iter().any(|device| {
                device.device_id == principal.device_id
                    && device.public_key == principal.public_key
                    && device.key_fingerprint == principal.key_fingerprint
            });
            if !exact {
                bail!("local and fleet device registries disagree");
            }
            continue;
        }
        device_ids.insert(principal.device_id.clone());
        fingerprints.insert(principal.key_fingerprint.clone());
        devices.push(TrustedDeviceV1 {
            version: 1,
            device_id: principal.device_id,
            public_key: principal.public_key,
            key_fingerprint: principal.key_fingerprint,
            paired_at_ms: signed.snapshot.issued_at_ms,
        });
    }
    devices.sort_by(|left, right| left.device_id.cmp(&right.device_id));
    Ok(devices)
}

fn merge_authorized_encryption_recipients(
    devices: Vec<TrustedDeviceV1>,
    signed: SignedFleetMembershipV1,
) -> Result<Vec<TrustedDeviceV1>> {
    let issued_at_ms = signed.snapshot.issued_at_ms;
    let machines = signed.snapshot.machines.clone();
    let mut recipients = merge_authorized_devices(devices, signed)?;
    let mut device_ids: HashSet<String> = recipients
        .iter()
        .map(|device| device.device_id.clone())
        .collect();
    let mut fingerprints: HashSet<String> = recipients
        .iter()
        .map(|device| device.key_fingerprint.clone())
        .collect();
    for membership in machines {
        if membership.state != FleetMembershipState::Active {
            continue;
        }
        let key = membership.encryption_key;
        if !device_ids.insert(key.machine_id.clone())
            || !fingerprints.insert(key.key_fingerprint.clone())
        {
            bail!("fleet machine and device encryption identities collide");
        }
        recipients.push(TrustedDeviceV1 {
            version: 1,
            device_id: key.machine_id,
            public_key: key.public_key,
            key_fingerprint: key.key_fingerprint,
            paired_at_ms: issued_at_ms,
        });
    }
    recipients.sort_by(|left, right| left.device_id.cmp(&right.device_id));
    Ok(recipients)
}

pub fn is_device_active(device_id: &str) -> Result<bool> {
    Ok(authorized_devices()?
        .iter()
        .any(|device| device.device_id == device_id))
}

pub fn is_machine_active(machine_id: &str) -> Result<bool> {
    Ok(active_machine_key(machine_id)?.is_some())
}

pub(crate) fn active_machine_key(machine_id: &str) -> Result<Option<String>> {
    let Some(signed) = verified_membership_at(&control_dir()?)? else {
        return Ok(None);
    };
    Ok(signed
        .snapshot
        .machines
        .into_iter()
        .find(|membership| {
            membership.state == FleetMembershipState::Active
                && membership.encryption_key.machine_id == machine_id
        })
        .map(|membership| membership.encryption_key.public_key))
}

/// Whether the last signed membership revoked this exact machine key. The
/// fleet never reactivates a revoked key, so the coordinator refuses to pair
/// one: the machine would join, publish, and read as stale everywhere.
pub fn machine_key_revoked(machine_id: &str, public_key: &str) -> Result<bool> {
    Ok(verified_membership_at(&control_dir()?)?
        .is_some_and(|signed| snapshot_revokes_key(&signed.snapshot, machine_id, public_key)))
}

fn snapshot_revokes_key(
    snapshot: &FleetMembershipSnapshotV1,
    machine_id: &str,
    public_key: &str,
) -> bool {
    snapshot.machines.iter().any(|membership| {
        membership.state == FleetMembershipState::Revoked
            && membership.encryption_key.machine_id == machine_id
            && membership.encryption_key.public_key == public_key
    })
}

/// Machines the fleet admin positively removed. Missing snapshots, unlisted
/// machines and load errors all read as NOT revoked — absence is not death,
/// so an unenrolled or unreachable fleet keeps every foreign claim. The task
/// lease sweep snapshots this once per tick as its dead-machine fallback.
pub fn revoked_machine_ids() -> Vec<String> {
    let Ok(Some(signed)) = local_verified_membership() else {
        return Vec::new();
    };
    signed
        .snapshot
        .machines
        .iter()
        .filter(|membership| membership.state == FleetMembershipState::Revoked)
        .map(|membership| membership.encryption_key.machine_id.clone())
        .collect()
}

fn reconcile_and_sign_at(
    dir: &Path,
    network_id: &str,
    machine: &Machine,
    machine_public_key: &str,
    peers: Vec<PeerRecord>,
    devices: Vec<TrustedDeviceV1>,
    now_ms: u64,
) -> Result<SignedFleetMembershipV1> {
    let _guard = registry_lock()
        .lock()
        .map_err(|_| anyhow::anyhow!("fleet membership registry lock poisoned"))?;
    if now_ms == 0 {
        bail!("system clock is unavailable");
    }
    validate_identifier(network_id, "network id")?;
    validate_identifier(machine.id(), "admin machine id")?;
    validate_x25519_key(machine_public_key, "admin machine key")?;

    let previous = load_at(dir)?;
    if let Some(previous) = previous.as_ref() {
        verify_coordinator_envelope(previous, network_id, machine.id(), &machine.keypair.public)?;
    }

    let mut active_machines = BTreeMap::new();
    active_machines.insert(machine.id().to_string(), machine_public_key.to_string());
    for peer in peers {
        let Some(enrollment) = peer.encryption_enrollment else {
            continue;
        };
        validate_identifier(&peer.machine_id, "peer machine id")?;
        validate_x25519_key(&enrollment.public_key, "peer machine key")?;
        active_machines.insert(peer.machine_id, enrollment.public_key);
    }
    let mut active_devices = BTreeMap::new();
    for device in devices {
        validate_identifier(&device.device_id, "device id")?;
        validate_x25519_key(&device.public_key, "device key")?;
        active_devices.insert(
            device.device_id,
            (device.public_key, device.key_fingerprint),
        );
    }

    let previous_snapshot = previous.as_ref().map(|value| &value.snapshot);
    let mut revision = previous_snapshot.map_or(1, |snapshot| snapshot.revision + 1);
    let machines = reconcile_machines(
        previous_snapshot.map(|snapshot| snapshot.machines.as_slice()),
        &active_machines,
        machine.id(),
        revision,
    )?;
    let fleet_devices = reconcile_devices(
        previous_snapshot.map(|snapshot| snapshot.devices.as_slice()),
        &active_devices,
        machine.id(),
        revision,
    )?;

    if let Some(previous) = previous {
        if same_membership(&previous.snapshot.machines, &machines)
            && same_membership(&previous.snapshot.devices, &fleet_devices)
        {
            return Ok(previous);
        }
    } else {
        revision = 1;
    }

    let snapshot = FleetMembershipSnapshotV1 {
        version: SNAPSHOT_VERSION,
        network_id: network_id.to_string(),
        revision,
        issued_at_ms: now_ms,
        admin_machine_id: machine.id().to_string(),
        machines,
        devices: fleet_devices,
    };
    validate_snapshot(&snapshot)?;
    let signature = machine
        .keypair
        .sign(&signing_payload(&snapshot)?)
        .context("sign fleet membership")?;
    let signed = SignedFleetMembershipV1 {
        version: SNAPSHOT_VERSION,
        admin_identity_public_key: machine.keypair.public.clone(),
        snapshot,
        signature,
    };
    write_at(dir, &signed)?;
    Ok(signed)
}

fn install_at(
    dir: &Path,
    network: &Network,
    machine: &Machine,
    signed: SignedFleetMembershipV1,
) -> Result<FleetMembershipSnapshotV1> {
    let _guard = registry_lock()
        .lock()
        .map_err(|_| anyhow::anyhow!("fleet membership registry lock poisoned"))?;
    verify_participant_envelope(&signed, network)?;
    let local_key = machine
        .encryption_keypair
        .as_ref()
        .context("participant has no encryption identity")?;
    let local_membership = signed
        .snapshot
        .machines
        .iter()
        .find(|membership| membership.encryption_key.machine_id == machine.id())
        .context("fleet membership does not include this machine")?;
    if local_membership.state != FleetMembershipState::Active
        || local_membership.encryption_key.public_key != local_key.public_key
    {
        bail!("fleet membership does not authorize this machine identity");
    }

    if let Some(previous) = load_at(dir)? {
        verify_participant_envelope(&previous, network)?;
        validate_transition(
            &previous.snapshot,
            &signed.snapshot,
            Some((machine.id(), local_key.public_key.as_str())),
        )?;
        if signed.snapshot.revision == previous.snapshot.revision {
            return Ok(previous.snapshot);
        }
    }
    write_at(dir, &signed)?;
    Ok(signed.snapshot)
}

fn reconcile_machines(
    previous: Option<&[FleetMachineMembershipV1]>,
    active: &BTreeMap<String, String>,
    admin_machine_id: &str,
    revision: u64,
) -> Result<Vec<FleetMachineMembershipV1>> {
    let mut result = Vec::new();
    let previous = previous
        .unwrap_or_default()
        .iter()
        .map(|membership| {
            (
                membership.encryption_key.machine_id.clone(),
                membership.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    for (machine_id, public_key) in active {
        let fingerprint = x25519_fingerprint(public_key)?;
        let prior = previous.get(machine_id);
        if prior.is_some_and(|membership| {
            membership.encryption_key.public_key == *public_key
                && membership.state == FleetMembershipState::Revoked
        }) {
            result.push(prior.cloned().expect("checked"));
            continue;
        }
        result.push(FleetMachineMembershipV1 {
            version: 1,
            state: FleetMembershipState::Active,
            encryption_key: PinnedMachineEncryptionKeyV1 {
                version: 1,
                machine_id: machine_id.clone(),
                public_key: public_key.clone(),
                key_fingerprint: fingerprint,
            },
            rotation: prior.and_then(|membership| {
                (membership.encryption_key.public_key != *public_key).then(|| FleetKeyRotationV1 {
                    version: 1,
                    previous_key_fingerprint: membership.encryption_key.key_fingerprint.clone(),
                    authorized_by_machine_id: admin_machine_id.to_string(),
                    authorized_at_revision: revision,
                })
            }),
        });
    }
    for (machine_id, prior) in previous {
        if active.contains_key(&machine_id) {
            continue;
        }
        result.push(FleetMachineMembershipV1 {
            state: FleetMembershipState::Revoked,
            rotation: None,
            ..prior
        });
    }
    result.sort_by(|left, right| {
        left.encryption_key
            .machine_id
            .cmp(&right.encryption_key.machine_id)
    });
    Ok(result)
}

fn reconcile_devices(
    previous: Option<&[FleetDeviceMembershipV1]>,
    active: &BTreeMap<String, (String, String)>,
    admin_machine_id: &str,
    revision: u64,
) -> Result<Vec<FleetDeviceMembershipV1>> {
    let mut result = Vec::new();
    let previous = previous
        .unwrap_or_default()
        .iter()
        .map(|membership| (membership.principal.device_id.clone(), membership.clone()))
        .collect::<BTreeMap<_, _>>();
    for (device_id, (public_key, supplied_fingerprint)) in active {
        let fingerprint = x25519_fingerprint(public_key)?;
        if fingerprint != *supplied_fingerprint {
            bail!("approved device fingerprint does not match its public key");
        }
        let prior = previous.get(device_id);
        if prior.is_some_and(|membership| {
            membership.principal.public_key == *public_key
                && membership.state == FleetMembershipState::Revoked
        }) {
            result.push(prior.cloned().expect("checked"));
            continue;
        }
        result.push(FleetDeviceMembershipV1 {
            version: 1,
            state: FleetMembershipState::Active,
            principal: FleetDevicePrincipalV1 {
                version: 1,
                algorithm: "X25519".to_string(),
                device_id: device_id.clone(),
                public_key: public_key.clone(),
                key_fingerprint: fingerprint,
            },
            rotation: prior.and_then(|membership| {
                (membership.principal.public_key != *public_key).then(|| FleetKeyRotationV1 {
                    version: 1,
                    previous_key_fingerprint: membership.principal.key_fingerprint.clone(),
                    authorized_by_machine_id: admin_machine_id.to_string(),
                    authorized_at_revision: revision,
                })
            }),
        });
    }
    for (device_id, prior) in previous {
        if active.contains_key(&device_id) {
            continue;
        }
        result.push(FleetDeviceMembershipV1 {
            state: FleetMembershipState::Revoked,
            rotation: None,
            ..prior
        });
    }
    result.sort_by(|left, right| left.principal.device_id.cmp(&right.principal.device_id));
    Ok(result)
}

fn validate_snapshot(snapshot: &FleetMembershipSnapshotV1) -> Result<()> {
    if snapshot.version != SNAPSHOT_VERSION || snapshot.revision == 0 || snapshot.issued_at_ms == 0
    {
        bail!("invalid fleet membership snapshot");
    }
    if snapshot
        .machines
        .len()
        .saturating_add(snapshot.devices.len())
        > MAX_FLEET_MEMBERS
    {
        bail!("fleet membership exceeds {MAX_FLEET_MEMBERS} identities");
    }
    validate_identifier(&snapshot.network_id, "network id")?;
    validate_identifier(&snapshot.admin_machine_id, "admin machine id")?;
    let mut machine_ids = HashSet::new();
    let mut machine_fingerprints = HashSet::new();
    let mut admin_active = false;
    for membership in &snapshot.machines {
        if membership.version != 1 || membership.encryption_key.version != 1 {
            bail!("invalid fleet machine membership");
        }
        validate_identifier(&membership.encryption_key.machine_id, "machine id")?;
        if !machine_ids.insert(&membership.encryption_key.machine_id) {
            bail!("fleet membership repeats a machine");
        }
        if !machine_fingerprints.insert(&membership.encryption_key.key_fingerprint) {
            bail!("fleet membership repeats a machine key");
        }
        validate_x25519_key(&membership.encryption_key.public_key, "machine key")?;
        if x25519_fingerprint(&membership.encryption_key.public_key)?
            != membership.encryption_key.key_fingerprint
        {
            bail!("fleet machine fingerprint mismatch");
        }
        validate_rotation(&membership.state, membership.rotation.as_ref(), snapshot)?;
        if membership.encryption_key.machine_id == snapshot.admin_machine_id
            && membership.state == FleetMembershipState::Active
        {
            admin_active = true;
        }
    }
    if !admin_active {
        bail!("fleet membership does not contain its active admin");
    }
    let mut device_ids = HashSet::new();
    let mut device_fingerprints = HashSet::new();
    for membership in &snapshot.devices {
        if membership.version != 1
            || membership.principal.version != 1
            || membership.principal.algorithm != "X25519"
        {
            bail!("invalid fleet device membership");
        }
        validate_identifier(&membership.principal.device_id, "device id")?;
        if !device_ids.insert(&membership.principal.device_id) {
            bail!("fleet membership repeats a device");
        }
        if !device_fingerprints.insert(&membership.principal.key_fingerprint) {
            bail!("fleet membership repeats a device key");
        }
        validate_x25519_key(&membership.principal.public_key, "device key")?;
        if x25519_fingerprint(&membership.principal.public_key)?
            != membership.principal.key_fingerprint
        {
            bail!("fleet device fingerprint mismatch");
        }
        validate_rotation(&membership.state, membership.rotation.as_ref(), snapshot)?;
    }
    Ok(())
}

fn validate_rotation(
    state: &FleetMembershipState,
    rotation: Option<&FleetKeyRotationV1>,
    snapshot: &FleetMembershipSnapshotV1,
) -> Result<()> {
    if let Some(rotation) = rotation
        && (*state != FleetMembershipState::Active
            || rotation.version != 1
            || rotation.authorized_by_machine_id != snapshot.admin_machine_id
            || rotation.authorized_at_revision != snapshot.revision)
    {
        bail!("fleet key rotation is not authorized by this snapshot");
    }
    Ok(())
}

/// `local` is the installing participant's own machine id and encryption key.
/// A catch-up across several revisions never sees the single revision that
/// carried this machine's rotation (only the immediate successor does), so the
/// participant's possession of the new private key stands in for it. Foreign
/// keys keep requiring a rotation naming their predecessor.
fn validate_transition(
    previous: &FleetMembershipSnapshotV1,
    next: &FleetMembershipSnapshotV1,
    local: Option<(&str, &str)>,
) -> Result<()> {
    validate_snapshot(next)?;
    if next.network_id != previous.network_id
        || next.admin_machine_id != previous.admin_machine_id
        || next.revision < previous.revision
    {
        bail!("fleet membership scope or revision rollback");
    }
    if next.revision == previous.revision {
        if next != previous {
            bail!("fleet membership revision fork");
        }
        return Ok(());
    }
    validate_machine_transitions(&previous.machines, &next.machines, local)?;
    validate_device_transitions(&previous.devices, &next.devices)?;
    Ok(())
}

fn validate_machine_transitions(
    previous: &[FleetMachineMembershipV1],
    next: &[FleetMachineMembershipV1],
    local: Option<(&str, &str)>,
) -> Result<()> {
    let next = next
        .iter()
        .map(|membership| (&membership.encryption_key.machine_id, membership))
        .collect::<BTreeMap<_, _>>();
    for prior in previous {
        let current = next
            .get(&prior.encryption_key.machine_id)
            .context("fleet machine was removed without revocation")?;
        let holds_new_key = local.is_some_and(|(id, key)| {
            id == prior.encryption_key.machine_id && key == current.encryption_key.public_key
        });
        if holds_new_key
            && current.state == FleetMembershipState::Active
            && prior.encryption_key.public_key != current.encryption_key.public_key
        {
            continue;
        }
        validate_member_transition(
            &prior.state,
            &prior.encryption_key.public_key,
            &prior.encryption_key.key_fingerprint,
            &current.state,
            &current.encryption_key.public_key,
            current.rotation.as_ref(),
        )?;
    }
    let previous_ids = previous
        .iter()
        .map(|membership| &membership.encryption_key.machine_id)
        .collect::<HashSet<_>>();
    if next.values().any(|membership| {
        !previous_ids.contains(&membership.encryption_key.machine_id)
            && membership.rotation.is_some()
    }) {
        bail!("new fleet machine cannot claim a rotation");
    }
    Ok(())
}

fn validate_device_transitions(
    previous: &[FleetDeviceMembershipV1],
    next: &[FleetDeviceMembershipV1],
) -> Result<()> {
    let next = next
        .iter()
        .map(|membership| (&membership.principal.device_id, membership))
        .collect::<BTreeMap<_, _>>();
    for prior in previous {
        let current = next
            .get(&prior.principal.device_id)
            .context("fleet device was removed without revocation")?;
        validate_member_transition(
            &prior.state,
            &prior.principal.public_key,
            &prior.principal.key_fingerprint,
            &current.state,
            &current.principal.public_key,
            current.rotation.as_ref(),
        )?;
    }
    let previous_ids = previous
        .iter()
        .map(|membership| &membership.principal.device_id)
        .collect::<HashSet<_>>();
    if next.values().any(|membership| {
        !previous_ids.contains(&membership.principal.device_id) && membership.rotation.is_some()
    }) {
        bail!("new fleet device cannot claim a rotation");
    }
    Ok(())
}

fn validate_member_transition(
    previous_state: &FleetMembershipState,
    previous_key: &str,
    previous_fingerprint: &str,
    next_state: &FleetMembershipState,
    next_key: &str,
    rotation: Option<&FleetKeyRotationV1>,
) -> Result<()> {
    if previous_key == next_key {
        if rotation.is_some() {
            bail!("fleet rotation does not replace its predecessor key");
        }
        if *previous_state == FleetMembershipState::Revoked
            && *next_state == FleetMembershipState::Active
        {
            bail!("fleet membership cannot reactivate a revoked key");
        }
        return Ok(());
    }
    if *next_state != FleetMembershipState::Active
        || rotation.map(|rotation| rotation.previous_key_fingerprint.as_str())
            != Some(previous_fingerprint)
    {
        bail!("fleet key replacement is not authorized");
    }
    Ok(())
}

fn verify_coordinator_envelope(
    signed: &SignedFleetMembershipV1,
    network_id: &str,
    admin_machine_id: &str,
    admin_public_key: &str,
) -> Result<()> {
    validate_snapshot(&signed.snapshot)?;
    if signed.version != 1
        || signed.snapshot.network_id != network_id
        || signed.snapshot.admin_machine_id != admin_machine_id
        || signed.admin_identity_public_key != admin_public_key
    {
        bail!("persisted fleet membership does not match this coordinator");
    }
    crate::machine::verify_signature(
        admin_public_key,
        &signing_payload(&signed.snapshot)?,
        &signed.signature,
    )
    .context("verify persisted fleet membership signature")
}

fn verify_participant_envelope(signed: &SignedFleetMembershipV1, network: &Network) -> Result<()> {
    validate_snapshot(&signed.snapshot)?;
    if signed.version != 1 || signed.snapshot.network_id != network.network_id {
        bail!("fleet membership does not match the joined network");
    }
    if crate::federation::sha256_hex(signed.admin_identity_public_key.as_bytes())
        != network.trust_fingerprint
    {
        bail!("fleet membership signer does not match the pinned coordinator");
    }
    crate::machine::verify_signature(
        &signed.admin_identity_public_key,
        &signing_payload(&signed.snapshot)?,
        &signed.signature,
    )
    .context("verify coordinator fleet membership signature")
}

fn signing_payload(snapshot: &FleetMembershipSnapshotV1) -> Result<Vec<u8>> {
    let encoded = serde_json::to_vec(snapshot).context("serialize fleet membership")?;
    let mut payload = Vec::with_capacity(SIGNING_DOMAIN.len() + 4 + encoded.len());
    payload.extend_from_slice(SIGNING_DOMAIN);
    payload.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
    payload.extend_from_slice(&encoded);
    Ok(payload)
}

fn load_at(dir: &Path) -> Result<Option<SignedFleetMembershipV1>> {
    let path = snapshot_path(dir);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse {}", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn write_at(dir: &Path, signed: &SignedFleetMembershipV1) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = snapshot_path(dir);
    let temp = dir.join(format!(
        ".fleet-membership.{}.tmp",
        crate::federation::random_hex(8)
    ));
    let bytes = serde_json::to_vec_pretty(signed).context("serialize fleet membership")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("create {}", temp.display()))?;
    file.write_all(&bytes)
        .with_context(|| format!("write {}", temp.display()))?;
    file.sync_all()
        .with_context(|| format!("sync {}", temp.display()))?;
    fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod {}", path.display()))?;
    Ok(())
}

fn x25519_fingerprint(public_key: &str) -> Result<String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(public_key)
        .context("decode X25519 public key")?;
    Ok(URL_SAFE_NO_PAD.encode(crate::crypto::sha256(bytes)))
}

fn validate_x25519_key(public_key: &str, label: &str) -> Result<()> {
    let bytes = URL_SAFE_NO_PAD
        .decode(public_key)
        .with_context(|| format!("decode {label}"))?;
    if bytes.len() != 32 || URL_SAFE_NO_PAD.encode(&bytes) != public_key {
        bail!("{label} must be canonical unpadded base64url X25519");
    }
    Ok(())
}

fn validate_identifier(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        bail!("invalid {label}");
    }
    Ok(())
}

fn same_membership<T: PartialEq>(left: &[T], right: &[T]) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
    use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};

    use crate::federation::{EncryptionEnrollmentRecordV1, EncryptionEnrollmentState};
    use crate::machine::{EncryptionKeyAlgorithm, EncryptionKeypair, Keypair};

    #[test]
    fn fleet_snapshot_install_requires_pinned_authority_and_a_valid_generation() {
        {
            let root = tempfile::tempdir().unwrap();
            let admin_dir = root.path().join("admin");
            let peer_dir = root.path().join("peer");
            let admin = machine("mc-admin", 1, 11);
            let peer = machine("mc-peer", 2, 17);
            let device = trusted_device("phone", 23);
            let signed = reconcile_and_sign_at(
                &admin_dir,
                "net-test",
                &admin,
                &admin.encryption_keypair.as_ref().unwrap().public_key,
                vec![peer_record(&peer)],
                vec![device.clone()],
                100,
            )
            .unwrap();
            let network = network_for(&admin, "net-test");

            let installed = install_at(&peer_dir, &network, &peer, signed.clone()).unwrap();
            assert_eq!(installed.revision, 1);
            assert_eq!(
                merge_authorized_devices(vec![], signed.clone()).unwrap(),
                vec![TrustedDeviceV1 {
                    paired_at_ms: 100,
                    ..device.clone()
                }]
            );
            assert_eq!(
                merge_authorized_encryption_recipients(vec![], signed.clone())
                    .unwrap()
                    .into_iter()
                    .map(|recipient| recipient.device_id)
                    .collect::<Vec<_>>(),
                vec!["mc-admin", "mc-peer", "phone"]
            );

            let mut forged = signed.clone();
            forged.signature = BASE64.encode([7u8; 64]);
            assert!(install_at(&root.path().join("forged"), &network, &peer, forged).is_err());

            let other_peer = machine("mc-other", 3, 29);
            assert!(install_at(&root.path().join("other"), &network, &other_peer, signed).is_err());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let admin_dir = root.path().join("admin");
            let admin = machine("mc-admin", 1, 11);
            let admin_key = admin
                .encryption_keypair
                .as_ref()
                .unwrap()
                .public_key
                .clone();
            let old_peer = machine("mc-peer", 2, 17);
            let other = machine("mc-other", 3, 29);
            let sign = |peers: Vec<PeerRecord>, at: u64| {
                reconcile_and_sign_at(
                    &admin_dir,
                    "net-test",
                    &admin,
                    &admin_key,
                    peers,
                    vec![],
                    at,
                )
                .unwrap()
            };
            let first = sign(vec![peer_record(&old_peer), peer_record(&other)], 100);
            let new_peer = machine("mc-peer", 5, 43);
            // the rotation lives only in this revision; the next one clears it
            sign(vec![peer_record(&new_peer), peer_record(&other)], 200);
            let latest = sign(vec![peer_record(&new_peer), peer_record(&other)], 300);
            assert_eq!(latest.snapshot.revision, 3);
            assert!(
                latest
                    .snapshot
                    .machines
                    .iter()
                    .all(|membership| membership.rotation.is_none())
            );

            let network = network_for(&admin, "net-test");
            let lagging = root.path().join("lagging");
            install_at(&lagging, &network, &old_peer, first.clone()).unwrap();
            // the old key no longer appears, so the catch-up cannot install
            assert!(install_at(&lagging, &network, &old_peer, latest.clone()).is_err());
            // the participant holding the new key installs across the gap
            assert_eq!(
                install_at(&lagging, &network, &new_peer, latest.clone())
                    .unwrap()
                    .revision,
                3
            );

            // a participant that does not hold the replaced foreign key still refuses
            let bystander = root.path().join("bystander");
            install_at(&bystander, &network, &other, first).unwrap();
            assert!(install_at(&bystander, &network, &other, latest).is_err());
        }

        {
            let root = tempfile::tempdir().unwrap();
            let admin_dir = root.path().join("admin");
            let peer_dir = root.path().join("peer");
            let admin = machine("mc-admin", 6, 51);
            let peer = machine("mc-peer", 7, 53);
            let first = reconcile_and_sign_at(
                &admin_dir,
                "net-test",
                &admin,
                &admin.encryption_keypair.as_ref().unwrap().public_key,
                vec![peer_record(&peer)],
                vec![trusted_device("phone", 59)],
                100,
            )
            .unwrap();
            let network = network_for(&admin, "net-test");
            install_at(&peer_dir, &network, &peer, first.clone()).unwrap();
            let second = reconcile_and_sign_at(
                &admin_dir,
                "net-test",
                &admin,
                &admin.encryption_keypair.as_ref().unwrap().public_key,
                vec![peer_record(&peer)],
                vec![],
                200,
            )
            .unwrap();
            install_at(&peer_dir, &network, &peer, second).unwrap();
            assert!(install_at(&peer_dir, &network, &peer, first).is_err());
        }
    }

    #[test]
    fn reconciliation_retains_revocations_and_requires_a_successor_key() {
        let root = tempfile::tempdir().unwrap();
        let admin = machine("mc-admin", 4, 31);
        let peer = machine("mc-peer", 5, 37);
        let first = reconcile_and_sign_at(
            root.path(),
            "net-test",
            &admin,
            &admin.encryption_keypair.as_ref().unwrap().public_key,
            vec![peer_record(&peer)],
            vec![trusted_device("phone", 41)],
            100,
        )
        .unwrap();
        assert_eq!(first.snapshot.revision, 1);

        let revoked = reconcile_and_sign_at(
            root.path(),
            "net-test",
            &admin,
            &admin.encryption_keypair.as_ref().unwrap().public_key,
            vec![],
            vec![],
            200,
        )
        .unwrap();
        assert_eq!(revoked.snapshot.revision, 2);
        assert_eq!(
            revoked
                .snapshot
                .machines
                .iter()
                .find(|entry| entry.encryption_key.machine_id == "mc-peer")
                .unwrap()
                .state,
            FleetMembershipState::Revoked
        );
        let peer_key = &peer.encryption_keypair.as_ref().unwrap().public_key;
        assert!(snapshot_revokes_key(&revoked.snapshot, "mc-peer", peer_key));
        assert!(!snapshot_revokes_key(&first.snapshot, "mc-peer", peer_key));

        let unchanged = reconcile_and_sign_at(
            root.path(),
            "net-test",
            &admin,
            &admin.encryption_keypair.as_ref().unwrap().public_key,
            vec![peer_record(&peer)],
            vec![trusted_device("phone", 41)],
            300,
        )
        .unwrap();
        assert_eq!(unchanged.snapshot.revision, 2);

        let replacement = machine("mc-peer", 5, 43);
        let rotated = reconcile_and_sign_at(
            root.path(),
            "net-test",
            &admin,
            &admin.encryption_keypair.as_ref().unwrap().public_key,
            vec![peer_record(&replacement)],
            vec![trusted_device("phone", 47)],
            400,
        )
        .unwrap();
        assert_eq!(rotated.snapshot.revision, 3);
        assert!(!snapshot_revokes_key(
            &rotated.snapshot,
            "mc-peer",
            &replacement.encryption_keypair.as_ref().unwrap().public_key
        ));
        let peer_rotation = rotated
            .snapshot
            .machines
            .iter()
            .find(|entry| entry.encryption_key.machine_id == "mc-peer")
            .unwrap()
            .rotation
            .as_ref()
            .unwrap();
        assert_eq!(peer_rotation.authorized_at_revision, 3);
        assert_eq!(
            peer_rotation.previous_key_fingerprint,
            x25519_fingerprint(&peer.encryption_keypair.as_ref().unwrap().public_key).unwrap()
        );
    }

    fn machine(id: &str, identity_seed: u8, encryption_seed: u8) -> Machine {
        let signing = Ed25519KeyPair::from_seed_unchecked(&[identity_seed; 32]).unwrap();
        Machine {
            id: id.to_string(),
            label: id.to_string(),
            session_prefix: "test".to_string(),
            hostname: "test.local".to_string(),
            created_at_ms: 1,
            keypair: Keypair {
                public: BASE64.encode(signing.public_key().as_ref()),
                private: BASE64.encode([identity_seed; 32]),
            },
            encryption_keypair: Some(EncryptionKeypair {
                version: 1,
                algorithm: EncryptionKeyAlgorithm::X25519,
                public_key: URL_SAFE_NO_PAD.encode([encryption_seed; 32]),
                private_key: URL_SAFE_NO_PAD.encode([encryption_seed.wrapping_add(1); 32]),
            }),
        }
    }

    fn peer_record(machine: &Machine) -> PeerRecord {
        PeerRecord {
            machine_id: machine.id.clone(),
            label: machine.label.clone(),
            session_prefix: machine.session_prefix.clone(),
            pubkey: machine.keypair.public.clone(),
            token_hash: "token".to_string(),
            token_issued_at_ms: 1,
            previous_token_hash: None,
            paired_at_ms: 1,
            encryption_enrollment: Some(Box::new(EncryptionEnrollmentRecordV1 {
                version: 1,
                request_id: "request".to_string(),
                algorithm: EncryptionKeyAlgorithm::X25519,
                public_key: machine
                    .encryption_keypair
                    .as_ref()
                    .unwrap()
                    .public_key
                    .clone(),
                current_epoch: None,
                state: EncryptionEnrollmentState::Pending,
                pairing_challenge: "challenge".to_string(),
                identity_signature: "signature".to_string(),
            })),
        }
    }

    fn trusted_device(id: &str, seed: u8) -> TrustedDeviceV1 {
        let public_key = URL_SAFE_NO_PAD.encode([seed; 32]);
        TrustedDeviceV1 {
            version: 1,
            device_id: id.to_string(),
            key_fingerprint: x25519_fingerprint(&public_key).unwrap(),
            public_key,
            paired_at_ms: 1,
        }
    }

    fn network_for(admin: &Machine, network_id: &str) -> Network {
        Network {
            network_id: network_id.to_string(),
            name: network_id.to_string(),
            coordinator_url: "https://admin.test".to_string(),
            machine_token: "token".to_string().into(),
            joined_at_ms: 1,
            trust_fingerprint: crate::federation::sha256_hex(admin.keypair.public.as_bytes()),
            encryption_enrollment: None,
            coordinator_lan_urls: Vec::new(),
        }
    }
}
