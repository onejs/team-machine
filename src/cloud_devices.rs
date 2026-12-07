//! machine-local trust registry for device X25519 keys.
//!
//! the Cloudflare enrollment registry is intentionally not an authority here: a
//! compromised Worker can replace any row it serves. A phone registers its
//! public key through the bearer-authenticated daemon pairing path, and the
//! cloud writer reads that owner-only record over its loopback sidecar channel.
//!
//! Registration is two-step. A phone POST only ever creates a *pending* record;
//! the owner promotes it with `tm app relay device approve <request-id>` after
//! comparing the printed fingerprint out of band. Someone holding a photographed
//! QR can therefore create a pending request but can never make a key trusted.
//! Only approved keys reach `list`, which is what the cloud writer's capability
//! authority reads.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use serde::{Deserialize, Serialize};

const REGISTRY_VERSION: u8 = 1;
/// an unapproved pending request self-expires after ten wall-clock minutes.
const PENDING_TTL_MS: u64 = 10 * 60 * 1000;
/// a denial/expiry tombstone outlives the phone's five-minute attempt window, so
/// a client always observes the real outcome instead of an ambiguous `404`.
const TOMBSTONE_TTL_MS: u64 = 10 * 60 * 1000;

/// How long `tm app relay pair open` leaves the pairing window armed. Long enough to
/// walk to the phone and scan, short enough that an unattended window is not a
/// standing grant. The window is also consumed the moment a device pairs.
const PAIRING_WINDOW_TTL_MS: u64 = 15 * 60 * 1000;

/// every failure mode the HTTP layer must be able to tell apart. Mapping all of
/// these onto one status class is what would let a caller confuse "already
/// paired to another key" with "malformed request", so the classes are carried
/// out of the registry rather than reconstructed from an error string.
#[derive(Debug)]
pub enum DeviceError {
    /// the single generic public `401`. Every local pairing authorization
    /// failure — tunnel marker, missing bearer, wrong bearer, missing or
    /// unusable `expected-phone.json`, unexpected network or device id — must
    /// be indistinguishable from the outside.
    Unauthorized,
    BadRequest(String),
    Conflict(String),
    NotFound,
    Gone {
        request_id: String,
        reason: GoneReason,
    },
    Storage(String),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "unauthorized"),
            Self::BadRequest(message) | Self::Conflict(message) | Self::Storage(message) => {
                write!(f, "{message}")
            }
            Self::NotFound => write!(f, "no such pairing request"),
            Self::Gone { reason, .. } => match reason {
                GoneReason::Denied => write!(f, "the pairing request was denied"),
                GoneReason::Expired => write!(f, "the pairing request expired"),
            },
        }
    }
}

impl std::error::Error for DeviceError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoneReason {
    Denied,
    Expired,
}

impl GoneReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterTrustedDeviceV1 {
    pub version: u8,
    pub network_id: String,
    pub device_id: String,
    pub recipient: TrustedDeviceRecipientV1,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedDeviceRecipientV1 {
    pub version: u8,
    pub algorithm: String,
    pub public_key: String,
    pub key_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PendingDeviceV1 {
    pub version: u8,
    pub request_id: String,
    pub network_id: String,
    pub device_id: String,
    pub public_key: String,
    pub key_fingerprint: String,
    pub requested_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ActiveDeviceV1 {
    pub version: u8,
    pub request_id: String,
    pub network_id: String,
    pub device_id: String,
    pub public_key: String,
    pub key_fingerprint: String,
    pub requested_at_ms: u64,
    pub paired_at_ms: u64,
}

impl ActiveDeviceV1 {
    /// the loopback sidecar's view. The cloud writer's capability authority
    /// exact-key parses this shape, and it deliberately carries neither the
    /// request id nor the network id — a wrap decision keys off the device id
    /// and fingerprint only.
    fn to_sidecar(&self) -> TrustedDeviceV1 {
        TrustedDeviceV1 {
            version: self.version,
            device_id: self.device_id.clone(),
            public_key: self.public_key.clone(),
            key_fingerprint: self.key_fingerprint.clone(),
            paired_at_ms: self.paired_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustedDeviceV1 {
    pub version: u8,
    pub device_id: String,
    pub public_key: String,
    pub key_fingerprint: String,
    pub paired_at_ms: u64,
}

/// what both the POST and the status GET return. `state` is the discriminator
/// the phone reads; the HTTP layer also maps it onto `202` vs `200`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceRecord {
    Pending(PendingDeviceV1),
    Active(ActiveDeviceV1),
}

impl DeviceRecord {
    pub fn to_json(&self) -> serde_json::Value {
        let (state, mut value) = match self {
            Self::Pending(record) => ("pending", serde_json::json!(record)),
            Self::Active(record) => ("active", serde_json::json!(record)),
        };
        if let Some(object) = value.as_object_mut() {
            object.insert("state".to_string(), serde_json::json!(state));
        }
        value
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct TombstoneV1 {
    version: u8,
    request_id: String,
    reason: GoneReason,
    recorded_at_ms: u64,
    expires_at_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryV1 {
    version: u8,
    devices: Vec<ActiveDeviceV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingDeviceV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tombstone: Option<TombstoneV1>,
}

/// the owner-only binding that names the one phone identity this beta accepts.
/// It exists so a copied daemon bearer cannot register an attacker-chosen
/// device id: the daemon never learns the phone's Worker token, only which
/// `(network_id, device_id)` pair is legitimate.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedPhoneV1 {
    version: u8,
    network_id: String,
    device_id: String,
}

/// The owner's armed pairing window: the one thing that pairs the designated
/// phone without a second human step. Absent or expired, every pairing path
/// behaves exactly as it did before this file knew about windows.
///
/// It relaxes the APPROVAL step only, never the route. `serve` still refuses
/// pairing over the public tunnel whether or not a window is open, and
/// `connect::cloud_connect_payload` still hands the phone a tailnet pairing URL,
/// so a window changes nothing about which networks can reach this machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PairingWindowV1 {
    pub version: u8,
    pub opened_at_ms: u64,
    pub expires_at_ms: u64,
}

/// A device proof is rejected if its `signed_at_ms` is more than this far from
/// this machine's clock. Mirrors `federation::HELLO_SKEW_TOLERANCE_MS`, and is
/// the replay guard for a proof that is otherwise stateless.
pub const DEVICE_PROOF_SKEW_TOLERANCE_MS: u64 = 5 * 60 * 1_000;

/// Why an approved device failed to prove possession of its recipient key.
#[derive(Debug, PartialEq, Eq)]
pub enum DeviceProof {
    /// The key is approved, the timestamp is fresh, and the MAC verified.
    Ok(TrustedDeviceV1),
    /// No approved row for this device id. A never-enrolled device and a
    /// revoked one are the same answer, which is the point: revocation is
    /// absence from this registry.
    Untrusted,
    /// `signed_at_ms` is outside the accepted window.
    Stale,
    /// The MAC did not verify against the public key recorded at approval time.
    BadProof,
}

/// The canonical byte string a device MACs to prove it still holds the private
/// half of its approved recipient key.
///
/// Length-prefixed fields after a domain string, matching
/// `encodeProtocolContext` in `gui/features/tm/encryption/encoding.ts` so the
/// phone and this daemon build identical bytes. Binding the machine id, the
/// device id, and a timestamp means a captured proof cannot be replayed against
/// a different machine, a different device, or a stale clock window.
pub fn device_proof_context(machine_id: &str, device_id: &str, signed_at_ms: u64) -> Vec<u8> {
    proof_context(&[
        b"agentbus-cloud-profile-refresh-v1",
        machine_id.as_bytes(),
        device_id.as_bytes(),
        &signed_at_ms.to_be_bytes(),
    ])
}

fn proof_context(fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for bytes in fields {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

pub(crate) const DEVICE_REQUEST_HEADER: &str = "x-team-machine-device-request";
pub(crate) const PAIRING_NONCE_HEADER: &str = "x-team-machine-pairing-nonce";
pub const DIRECT_NETWORK_ID: &str = "direct";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DirectPairingProofV1 {
    version: u8,
    nonce_sha256: String,
    expires_at_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeviceRequestProof {
    pub version: u8,
    pub device_id: String,
    pub signed_at_ms: u64,
    pub proof: String,
}

pub(crate) fn device_request_context(
    machine_id: &str,
    device_id: &str,
    signed_at_ms: u64,
    method: &str,
    path: &str,
    body: &[u8],
) -> Vec<u8> {
    proof_context(&[
        b"team-machine-device-request-v1",
        machine_id.as_bytes(),
        device_id.as_bytes(),
        &signed_at_ms.to_be_bytes(),
        method.as_bytes(),
        path.as_bytes(),
        crate::federation::sha256_hex(body).as_bytes(),
    ])
}

pub(crate) fn verify_device_request(
    machine_private_key: &[u8; 32],
    machine_id: &str,
    request: &DeviceRequestProof,
    method: &str,
    path: &str,
    body: &[u8],
    now_ms: u64,
) -> Result<DeviceProof, DeviceError> {
    if request.version != 1 {
        return Ok(DeviceProof::BadProof);
    }
    let devices = list_all_at(&control_dir().map_err(storage)?)?;
    verify_device_context(
        devices,
        machine_private_key,
        &request.device_id,
        request.signed_at_ms,
        &request.proof,
        now_ms,
        &device_request_context(
            machine_id,
            &request.device_id,
            request.signed_at_ms,
            method,
            path,
            body,
        ),
    )
}

/// Verify that the caller holds the private key of an approved device.
///
/// The order mirrors `federation::authenticate_hello`, and so does the rule that
/// matters most: the public key is read from the registry, never from the
/// request, so a caller cannot re-key itself behind the owner's back. The shared
/// secret is X25519 between this machine's enrollment key and the device's
/// approved public key, which is the same pairing
/// `MachineCapabilityAuthority.sharedSecret` already uses to bind a capability
/// to a device.
pub fn verify_device_proof(
    machine_private_key: &[u8; 32],
    machine_id: &str,
    device_id: &str,
    signed_at_ms: u64,
    proof_b64: &str,
    now_ms: u64,
) -> Result<DeviceProof, DeviceError> {
    verify_device_proof_at(
        &control_dir().map_err(storage)?,
        machine_private_key,
        machine_id,
        device_id,
        signed_at_ms,
        proof_b64,
        now_ms,
    )
}

fn verify_device_proof_at(
    dir: &Path,
    machine_private_key: &[u8; 32],
    machine_id: &str,
    device_id: &str,
    signed_at_ms: u64,
    proof_b64: &str,
    now_ms: u64,
) -> Result<DeviceProof, DeviceError> {
    verify_device_context(
        list_at(dir)?,
        machine_private_key,
        device_id,
        signed_at_ms,
        proof_b64,
        now_ms,
        &device_proof_context(machine_id, device_id, signed_at_ms),
    )
}

fn verify_device_context(
    devices: Vec<TrustedDeviceV1>,
    machine_private_key: &[u8; 32],
    device_id: &str,
    signed_at_ms: u64,
    proof_b64: &str,
    now_ms: u64,
    context: &[u8],
) -> Result<DeviceProof, DeviceError> {
    let Some(device) = devices
        .into_iter()
        .find(|device| device.device_id == device_id)
    else {
        return Ok(DeviceProof::Untrusted);
    };
    // Cheap replay guard before the curve operation, as in authenticate_hello.
    if now_ms.abs_diff(signed_at_ms) > DEVICE_PROOF_SKEW_TOLERANCE_MS {
        return Ok(DeviceProof::Stale);
    }
    let Ok(public_key) = URL_SAFE_NO_PAD.decode(&device.public_key) else {
        return Err(DeviceError::Storage(
            "approved device public key is not base64url".to_string(),
        ));
    };
    let Ok(public_key): Result<[u8; 32], _> = public_key.try_into() else {
        return Err(DeviceError::Storage(
            "approved device public key is not 32 bytes".to_string(),
        ));
    };
    let Ok(shared) = tm_machine::crypto::x25519_shared(machine_private_key, &public_key) else {
        return Ok(DeviceProof::BadProof);
    };
    let expected = hmac_sha256(&shared, context);
    let Ok(provided) = URL_SAFE_NO_PAD.decode(proof_b64) else {
        return Ok(DeviceProof::BadProof);
    };
    if !crate::crypto::constant_time_eq(&provided, &expected) {
        return Ok(DeviceProof::BadProof);
    }
    Ok(DeviceProof::Ok(device))
}

/// HMAC-SHA256, matching `hmac(sha256, key, message)` from @noble/hashes on the
/// phone side. The enrollment possession proof already uses that construction
/// (`enrollmentCrypto.ts:141`), so both proofs share one scheme.
pub(crate) fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key);
    aws_lc_rs::hmac::sign(&key, message)
        .as_ref()
        .try_into()
        .expect("SHA-256 tag length")
}

fn registry_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn control_dir() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?.join("cloud-control"))
}

fn registry_path(dir: &Path) -> PathBuf {
    dir.join("trusted-devices.json")
}

fn expected_phone_path(dir: &Path) -> PathBuf {
    dir.join("expected-phone.json")
}

fn pairing_window_path(dir: &Path) -> PathBuf {
    dir.join("pairing-window.json")
}

fn direct_pairing_proof_path(dir: &Path) -> PathBuf {
    dir.join("direct-pairing-proof.json")
}

pub fn arm_direct_pairing_nonce(now_ms: u64) -> Result<String, DeviceError> {
    arm_direct_pairing_nonce_at(&control_dir().map_err(storage)?, now_ms)
}

fn arm_direct_pairing_nonce_at(dir: &Path, now_ms: u64) -> Result<String, DeviceError> {
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    let nonce = new_request_id();
    let proof = DirectPairingProofV1 {
        version: REGISTRY_VERSION,
        nonce_sha256: URL_SAFE_NO_PAD.encode(crate::crypto::sha256(nonce.as_bytes())),
        expires_at_ms: now_ms.saturating_add(PAIRING_WINDOW_TTL_MS),
    };
    write_direct_pairing_proof(dir, Some(&proof))?;
    Ok(nonce)
}

#[cfg(test)]
pub fn register(
    request: RegisterTrustedDeviceV1,
    now_ms: u64,
) -> Result<DeviceRecord, DeviceError> {
    register_with_nonce(request, None, now_ms)
}

pub fn register_with_nonce(
    request: RegisterTrustedDeviceV1,
    direct_nonce: Option<&str>,
    now_ms: u64,
) -> Result<DeviceRecord, DeviceError> {
    register_with_nonce_at(
        &control_dir().map_err(storage)?,
        request,
        direct_nonce,
        now_ms,
    )
}

pub fn status(request_id: &str, now_ms: u64) -> Result<DeviceRecord, DeviceError> {
    status_at(&control_dir().map_err(storage)?, request_id, now_ms)
}

pub fn approve(request_id: &str, now_ms: u64) -> Result<ActiveDeviceV1, DeviceError> {
    approve_at(&control_dir().map_err(storage)?, request_id, now_ms)
}

pub fn deny(request_id: &str, now_ms: u64) -> Result<PendingDeviceV1, DeviceError> {
    deny_at(&control_dir().map_err(storage)?, request_id, now_ms)
}

/// approved devices only. A pending key is never visible here, so it can never
/// reach `MachineCapabilityAuthority` or the cloud writer's approval loop.
pub fn list() -> Result<Vec<TrustedDeviceV1>, DeviceError> {
    list_at(&control_dir().map_err(storage)?)
}

/// Untrust an approved device. This registry is the single authority for that
/// decision, so removing the row is the whole of revocation and every consumer
/// follows from it:
///
/// - `cloud_fleet::reconcile_devices` derives `FleetMembershipState::Revoked`
///   from a principal's ABSENCE here, so the next signed snapshot carries the
///   revocation to every machine and the phone's own fleet registry refuses it.
/// - the cloud writer's approval loop reads `authorized_encryption_recipients`,
///   so it stops wrapping new content keys to the device.
/// - `MachineCapabilityAuthority::mint` stops issuing it capabilities.
/// - `connect_profile_refresh` stops handing it refreshed cloud credentials.
///
/// Revocation was previously unreachable: the state existed and propagated, but
/// nothing could remove a row, so an owner had no way to untrust a phone at all.
pub fn revoke(device_id: &str, now_ms: u64) -> Result<TrustedDeviceV1, DeviceError> {
    revoke_at(&control_dir().map_err(storage)?, device_id, now_ms)
}

/// The approved device matching `device_id`, or `None`. Callers proving a
/// device's possession of its recipient key read the public key recorded at
/// approval time, never one supplied by the request.
pub fn active_device(device_id: &str) -> Result<Option<TrustedDeviceV1>, DeviceError> {
    Ok(list_all_at(&control_dir().map_err(storage)?)?
        .into_iter()
        .find(|device| device.device_id == device_id))
}

fn storage(error: anyhow::Error) -> DeviceError {
    DeviceError::Storage(format!("{error:#}"))
}

#[cfg(test)]
fn register_at(
    dir: &Path,
    request: RegisterTrustedDeviceV1,
    now_ms: u64,
) -> Result<DeviceRecord, DeviceError> {
    register_with_nonce_at(dir, request, None, now_ms)
}

fn register_with_nonce_at(
    dir: &Path,
    request: RegisterTrustedDeviceV1,
    direct_nonce: Option<&str>,
    now_ms: u64,
) -> Result<DeviceRecord, DeviceError> {
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    validate_registration(&request)?;
    let is_direct = request.network_id == DIRECT_NETWORK_ID;
    let (armed, consume_direct_proof) = if is_direct {
        // direct physical-QR pairing never touches expected-phone.json or the
        // cloud pairing window; it only auto-promotes when presenting the
        // single-use nonce whose SHA-256 was recorded by an uncaptured `tm app connect`.
        let matched = direct_nonce_matches(dir, direct_nonce, now_ms);
        (matched, matched)
    } else {
        let expected = load_expected_phone(dir)?;
        // this beta binds pairing to exactly one provisioned phone identity. A
        // mismatch is an authorization failure, not a validation hint, so it shares
        // the one generic 401.
        if request.network_id != expected.network_id || request.device_id != expected.device_id {
            return Err(DeviceError::Unauthorized);
        }
        // read once, before any registry mutation, so every exit below agrees about
        // whether the owner had pairing armed for this request.
        (load_pairing_window(dir, now_ms).is_some(), false)
    };

    let mut registry = read_registry(dir)?;
    let swept = sweep(&mut registry, now_ms);

    if let Some(active) = registry
        .devices
        .iter()
        .find(|device| device.device_id == request.device_id)
    {
        if active.public_key != request.recipient.public_key
            || active.key_fingerprint != request.recipient.key_fingerprint
        {
            return Err(DeviceError::Conflict(
                "device is already paired to a different encryption key; re-pair it locally"
                    .to_string(),
            ));
        }
        let record = active.clone();
        if swept {
            write_registry(dir, &registry)?;
        }
        return Ok(DeviceRecord::Active(record));
    }
    if registry
        .devices
        .iter()
        .any(|device| device.key_fingerprint == request.recipient.key_fingerprint)
    {
        return Err(DeviceError::Conflict(
            "device encryption key is already paired to a different device".to_string(),
        ));
    }

    if let Some(pending) = registry.pending.as_ref() {
        // an identical retry is idempotent: same request id, same timestamp. A
        // different key while a request is in flight is refused rather than
        // allowed to evict the record the owner is about to compare.
        if pending.network_id == request.network_id
            && pending.device_id == request.device_id
            && pending.public_key == request.recipient.public_key
            && pending.key_fingerprint == request.recipient.key_fingerprint
        {
            let record = pending.clone();
            // a request that landed just before the owner armed pairing is the
            // same request, so the window promotes it rather than making the
            // phone register a second time to benefit from it.
            if armed {
                let active = promote(&mut registry, record, now_ms);
                if consume_direct_proof {
                    write_direct_pairing_proof(dir, None)?;
                } else {
                    write_pairing_window(dir, None)?;
                }
                write_registry(dir, &registry)?;
                return Ok(DeviceRecord::Active(active));
            }
            if swept {
                write_registry(dir, &registry)?;
            }
            return Ok(DeviceRecord::Pending(record));
        }
        let detail =
            if pending.network_id == request.network_id && pending.device_id == request.device_id {
                format!("Device pairing request {} is pending.", pending.request_id)
            } else {
                "Another device pairing request is pending.".to_string()
            };
        return Err(DeviceError::Conflict(format!(
            "{detail} Finish or deny it, then try again."
        )));
    }

    let pending = PendingDeviceV1 {
        version: REGISTRY_VERSION,
        request_id: new_request_id(),
        network_id: request.network_id,
        device_id: request.device_id,
        public_key: request.recipient.public_key,
        key_fingerprint: request.recipient.key_fingerprint,
        requested_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(PENDING_TTL_MS),
    };
    if armed {
        // The owner armed pairing on this machine (either via `tm app relay pair open`
        // matching `expected-phone.json`, or via a single-use physical-QR nonce
        // from an uncaptured `tm app connect`). Consume the one-shot proof before
        // returning so a second device cannot ride the same authorization.
        let active = promote(&mut registry, pending, now_ms);
        if consume_direct_proof {
            write_direct_pairing_proof(dir, None)?;
        } else {
            write_pairing_window(dir, None)?;
        }
        write_registry(dir, &registry)?;
        return Ok(DeviceRecord::Active(active));
    }
    registry.pending = Some(pending.clone());
    // persisted before the response so a lost reply can be resumed with the
    // same request id instead of minting a second one.
    write_registry(dir, &registry)?;
    Ok(DeviceRecord::Pending(pending))
}

fn status_at(dir: &Path, request_id: &str, now_ms: u64) -> Result<DeviceRecord, DeviceError> {
    let _guard = lock()?;
    let mut registry = read_registry(dir)?;
    if sweep(&mut registry, now_ms) {
        write_registry(dir, &registry)?;
    }
    lookup(&registry, request_id)
}

fn lookup(registry: &RegistryV1, request_id: &str) -> Result<DeviceRecord, DeviceError> {
    if let Some(active) = registry
        .devices
        .iter()
        .find(|device| device.request_id == request_id)
    {
        return Ok(DeviceRecord::Active(active.clone()));
    }
    if let Some(pending) = registry
        .pending
        .as_ref()
        .filter(|pending| pending.request_id == request_id)
    {
        return Ok(DeviceRecord::Pending(pending.clone()));
    }
    if let Some(tombstone) = registry
        .tombstone
        .as_ref()
        .filter(|tombstone| tombstone.request_id == request_id)
    {
        return Err(DeviceError::Gone {
            request_id: tombstone.request_id.clone(),
            reason: tombstone.reason,
        });
    }
    Err(DeviceError::NotFound)
}

fn approve_at(dir: &Path, request_id: &str, now_ms: u64) -> Result<ActiveDeviceV1, DeviceError> {
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    let mut registry = read_registry(dir)?;
    sweep(&mut registry, now_ms);

    let pending = match lookup(&registry, request_id)? {
        // approving an already-active record is idempotent and never rewrites
        // the stored key or its pairing timestamp.
        DeviceRecord::Active(active) => return Ok(active),
        DeviceRecord::Pending(pending) => pending,
    };
    if registry.devices.iter().any(|device| {
        device.device_id == pending.device_id || device.key_fingerprint == pending.key_fingerprint
    }) {
        return Err(DeviceError::Conflict(
            "device is already paired; approval never replaces an active key".to_string(),
        ));
    }

    let active = promote(&mut registry, pending, now_ms);
    write_registry(dir, &registry)?;
    Ok(active)
}

/// Move a pending record into the trusted set. The one place a device becomes
/// active, shared by the owner's explicit `approve` and by the armed pairing
/// window, so both produce byte-identical registry state.
fn promote(registry: &mut RegistryV1, pending: PendingDeviceV1, now_ms: u64) -> ActiveDeviceV1 {
    let active = ActiveDeviceV1 {
        version: REGISTRY_VERSION,
        request_id: pending.request_id,
        network_id: pending.network_id,
        device_id: pending.device_id,
        public_key: pending.public_key,
        key_fingerprint: pending.key_fingerprint,
        requested_at_ms: pending.requested_at_ms,
        paired_at_ms: now_ms,
    };
    registry.pending = None;
    registry.devices.push(active.clone());
    registry
        .devices
        .sort_by(|left, right| left.device_id.cmp(&right.device_id));
    active
}

fn deny_at(dir: &Path, request_id: &str, now_ms: u64) -> Result<PendingDeviceV1, DeviceError> {
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    let mut registry = read_registry(dir)?;
    sweep(&mut registry, now_ms);

    let pending = match lookup(&registry, request_id)? {
        DeviceRecord::Active(_) => {
            return Err(DeviceError::Conflict(
                "that request is already an active pairing; denial never removes an active key"
                    .to_string(),
            ));
        }
        DeviceRecord::Pending(pending) => pending,
    };
    registry.pending = None;
    registry.tombstone = Some(TombstoneV1 {
        version: REGISTRY_VERSION,
        request_id: pending.request_id.clone(),
        reason: GoneReason::Denied,
        recorded_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(TOMBSTONE_TTL_MS),
    });
    write_registry(dir, &registry)?;
    Ok(pending)
}

fn revoke_at(dir: &Path, device_id: &str, now_ms: u64) -> Result<TrustedDeviceV1, DeviceError> {
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    let mut registry = read_registry(dir)?;
    let swept = sweep(&mut registry, now_ms);
    let Some(index) = registry
        .devices
        .iter()
        .position(|device| device.device_id == device_id)
    else {
        if swept {
            write_registry(dir, &registry)?;
        }
        return Err(DeviceError::NotFound);
    };
    let removed = registry.devices.remove(index);
    // No tombstone. Tombstones exist so a phone polling its own pairing request
    // observes the real outcome instead of an ambiguous 404, and they expire.
    // Revocation is permanent and its observable effect is the absence itself,
    // which is exactly what `reconcile_devices` reads.
    write_registry(dir, &registry)?;
    Ok(removed.to_sidecar())
}

fn list_at(dir: &Path) -> Result<Vec<TrustedDeviceV1>, DeviceError> {
    let _guard = lock()?;
    Ok(read_registry(dir)?
        .devices
        .iter()
        .filter(|device| device.network_id != DIRECT_NETWORK_ID)
        .map(ActiveDeviceV1::to_sidecar)
        .collect())
}

fn list_all_at(dir: &Path) -> Result<Vec<TrustedDeviceV1>, DeviceError> {
    let _guard = lock()?;
    Ok(read_registry(dir)?
        .devices
        .iter()
        .map(ActiveDeviceV1::to_sidecar)
        .collect())
}

/// retire an unapproved request once it ages out, and drop a tombstone once the
/// client's attempt window can no longer be observing it. Returns whether the
/// caller must persist the result.
fn sweep(registry: &mut RegistryV1, now_ms: u64) -> bool {
    let mut changed = false;
    if let Some(pending) = registry.pending.as_ref()
        && now_ms >= pending.expires_at_ms
    {
        registry.tombstone = Some(TombstoneV1 {
            version: REGISTRY_VERSION,
            request_id: pending.request_id.clone(),
            reason: GoneReason::Expired,
            recorded_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(TOMBSTONE_TTL_MS),
        });
        registry.pending = None;
        changed = true;
    }
    if let Some(tombstone) = registry.tombstone.as_ref()
        && now_ms >= tombstone.expires_at_ms
    {
        registry.tombstone = None;
        changed = true;
    }
    changed
}

fn lock() -> Result<std::sync::MutexGuard<'static, ()>, DeviceError> {
    registry_lock()
        .lock()
        .map_err(|_| DeviceError::Storage("trusted device registry lock is poisoned".to_string()))
}

fn new_request_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn validate_registration(request: &RegisterTrustedDeviceV1) -> Result<(), DeviceError> {
    if request.version != REGISTRY_VERSION
        || request.recipient.version != REGISTRY_VERSION
        || request.recipient.algorithm != "X25519"
        || !valid_identifier(&request.device_id)
        || !valid_identifier(&request.network_id)
    {
        return Err(DeviceError::BadRequest(
            "invalid trusted device registration".to_string(),
        ));
    }
    validate_key_material(
        &request.recipient.public_key,
        &request.recipient.key_fingerprint,
    )
}

/// the daemon recomputes `SHA-256(public_key)` rather than trusting the caller's
/// fingerprint, and requires the canonical base64url encoding of both, so the
/// value the owner compares out of band is the value that gets stored.
fn validate_key_material(public_key: &str, key_fingerprint: &str) -> Result<(), DeviceError> {
    let invalid = || DeviceError::BadRequest("invalid trusted device encryption key".to_string());
    let decoded_key = URL_SAFE_NO_PAD.decode(public_key).map_err(|_| invalid())?;
    let decoded_fingerprint = URL_SAFE_NO_PAD
        .decode(key_fingerprint)
        .map_err(|_| invalid())?;
    if decoded_key.len() != 32
        || decoded_fingerprint.len() != 32
        || URL_SAFE_NO_PAD.encode(&decoded_key) != public_key
        || URL_SAFE_NO_PAD.encode(&decoded_fingerprint) != key_fingerprint
        || crate::crypto::sha256(&decoded_key).as_slice() != decoded_fingerprint
    {
        return Err(invalid());
    }
    Ok(())
}

pub fn valid_request_id(value: &str) -> bool {
    value.len() == 22
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// a missing, malformed, or group/other-readable binding disables pairing with
/// the same generic 401 as a bad bearer. It must never explain which.
fn load_expected_phone(dir: &Path) -> Result<ExpectedPhoneV1, DeviceError> {
    let path = expected_phone_path(dir);
    let bytes = fs::read(&path).map_err(|_| DeviceError::Unauthorized)?;
    let metadata = fs::metadata(&path).map_err(|_| DeviceError::Unauthorized)?;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(DeviceError::Unauthorized);
    }
    if fs::metadata(dir)
        .map(|meta| meta.permissions().mode() & 0o077 != 0)
        .unwrap_or(true)
    {
        return Err(DeviceError::Unauthorized);
    }
    let expected: ExpectedPhoneV1 =
        serde_json::from_slice(&bytes).map_err(|_| DeviceError::Unauthorized)?;
    if expected.version != REGISTRY_VERSION
        || !valid_identifier(&expected.network_id)
        || !valid_identifier(&expected.device_id)
    {
        return Err(DeviceError::Unauthorized);
    }
    Ok(expected)
}

/// Read the armed pairing window, or `None` when pairing is closed. Every
/// failure reads as closed: a missing file, a malformed one, a group/other
/// readable one, or an expired one. A window can only ever widen what is
/// permitted, so anything we cannot fully verify must fail shut.
fn load_pairing_window(dir: &Path, now_ms: u64) -> Option<PairingWindowV1> {
    let path = pairing_window_path(dir);
    let bytes = fs::read(&path).ok()?;
    if fs::metadata(&path).ok()?.permissions().mode() & 0o077 != 0 {
        return None;
    }
    if fs::metadata(dir)
        .map(|meta| meta.permissions().mode() & 0o077 != 0)
        .unwrap_or(true)
    {
        return None;
    }
    let window: PairingWindowV1 = serde_json::from_slice(&bytes).ok()?;
    if window.version != REGISTRY_VERSION || now_ms == 0 || now_ms >= window.expires_at_ms {
        return None;
    }
    Some(window)
}

pub fn open_pairing_window(now_ms: u64) -> Result<PairingWindowV1, DeviceError> {
    let dir = control_dir().map_err(storage)?;
    let _guard = lock()?;
    if now_ms == 0 {
        return Err(DeviceError::Storage(
            "system clock is unavailable".to_string(),
        ));
    }
    // arming is refused unless this machine actually has a designated phone.
    // Without one `register_at` rejects every request anyway, so an armed window
    // could only ever be a tunnel opening with nothing behind it.
    load_expected_phone(&dir)?;
    let window = PairingWindowV1 {
        version: REGISTRY_VERSION,
        opened_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(PAIRING_WINDOW_TTL_MS),
    };
    write_pairing_window(&dir, Some(&window))?;
    Ok(window)
}

pub fn close_pairing_window() -> Result<(), DeviceError> {
    let dir = control_dir().map_err(storage)?;
    let _guard = lock()?;
    write_pairing_window(&dir, None)
}

fn write_pairing_window(dir: &Path, window: Option<&PairingWindowV1>) -> Result<(), DeviceError> {
    write_pairing_window_inner(dir, window).map_err(storage)
}

fn direct_nonce_matches(dir: &Path, direct_nonce: Option<&str>, now_ms: u64) -> bool {
    let Some(nonce) = direct_nonce.filter(|value| valid_request_id(value)) else {
        return false;
    };
    let path = direct_pairing_proof_path(dir);
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    let Ok(metadata) = fs::metadata(&path) else {
        return false;
    };
    if metadata.permissions().mode() & 0o077 != 0 {
        return false;
    }
    if fs::metadata(dir)
        .map(|meta| meta.permissions().mode() & 0o077 != 0)
        .unwrap_or(true)
    {
        return false;
    }
    let Ok(proof) = serde_json::from_slice::<DirectPairingProofV1>(&bytes) else {
        return false;
    };
    if proof.version != REGISTRY_VERSION || now_ms == 0 || now_ms >= proof.expires_at_ms {
        return false;
    }
    let Ok(expected) = URL_SAFE_NO_PAD.decode(&proof.nonce_sha256) else {
        return false;
    };
    if expected.len() != 32 {
        return false;
    }
    let actual = crate::crypto::sha256(nonce.as_bytes());
    crate::crypto::constant_time_eq(&actual, &expected)
}

fn write_direct_pairing_proof(
    dir: &Path,
    proof: Option<&DirectPairingProofV1>,
) -> Result<(), DeviceError> {
    write_direct_pairing_proof_inner(dir, proof).map_err(storage)
}

fn write_direct_pairing_proof_inner(
    dir: &Path,
    proof: Option<&DirectPairingProofV1>,
) -> Result<()> {
    let path = direct_pairing_proof_path(dir);
    let Some(proof) = proof else {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
        }
        return Ok(());
    };
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let temp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("open {}", temp.display()))?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(&mut file, proof)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn write_pairing_window_inner(dir: &Path, window: Option<&PairingWindowV1>) -> Result<()> {
    let path = pairing_window_path(dir);
    let Some(window) = window else {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", path.display()));
            }
        }
        return Ok(());
    };
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let temp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("open {}", temp.display()))?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(&mut file, window)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn read_registry(dir: &Path) -> Result<RegistryV1, DeviceError> {
    read_registry_inner(dir).map_err(storage)
}

fn read_registry_inner(dir: &Path) -> Result<RegistryV1> {
    let path = registry_path(dir);
    match fs::read(&path) {
        Ok(bytes) => {
            let metadata = fs::metadata(&path)?;
            if metadata.permissions().mode() & 0o077 != 0 {
                bail!("{} must have mode 0600", path.display());
            }
            let registry: RegistryV1 = serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?;
            if registry.version != REGISTRY_VERSION {
                bail!("unsupported trusted device registry version");
            }
            for device in &registry.devices {
                validate_stored_key(&device.public_key, &device.key_fingerprint)?;
            }
            if let Some(pending) = registry.pending.as_ref() {
                validate_stored_key(&pending.public_key, &pending.key_fingerprint)?;
            }
            Ok(registry)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(RegistryV1 {
            version: REGISTRY_VERSION,
            devices: Vec::new(),
            pending: None,
            tombstone: None,
        }),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn validate_stored_key(public_key: &str, key_fingerprint: &str) -> Result<()> {
    validate_key_material(public_key, key_fingerprint)
        .map_err(|error| anyhow::anyhow!("stored trusted device is corrupt: {error}"))
}

fn write_registry(dir: &Path, registry: &RegistryV1) -> Result<(), DeviceError> {
    write_registry_inner(dir, registry).map_err(storage)
}

fn write_registry_inner(dir: &Path, registry: &RegistryV1) -> Result<()> {
    let path = registry_path(dir);
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let temp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("open {}", temp.display()))?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(&mut file, registry)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const NETWORK: &str = "net-beta";
    const DEVICE: &str = "phone-1";

    fn control(expected_network: &str, expected_device: &str) -> TempDir {
        let root = TempDir::new().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = expected_phone_path(root.path());
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "network_id": expected_network,
                "device_id": expected_device,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        root
    }

    fn registration(network: &str, device_id: &str, key: [u8; 32]) -> RegisterTrustedDeviceV1 {
        RegisterTrustedDeviceV1 {
            version: 1,
            network_id: network.to_string(),
            device_id: device_id.to_string(),
            recipient: TrustedDeviceRecipientV1 {
                version: 1,
                algorithm: "X25519".to_string(),
                public_key: URL_SAFE_NO_PAD.encode(key),
                key_fingerprint: URL_SAFE_NO_PAD.encode(crate::crypto::sha256(key)),
            },
        }
    }

    fn pending_of(record: DeviceRecord) -> PendingDeviceV1 {
        match record {
            DeviceRecord::Pending(pending) => pending,
            DeviceRecord::Active(active) => {
                panic!(
                    "expected a pending record, got active {}",
                    active.request_id
                )
            }
        }
    }

    fn arm(dir: &Path, now_ms: u64) {
        write_pairing_window(
            dir,
            Some(&PairingWindowV1 {
                version: REGISTRY_VERSION,
                opened_at_ms: now_ms,
                expires_at_ms: now_ms + PAIRING_WINDOW_TTL_MS,
            }),
        )
        .unwrap();
    }

    #[test]
    fn device_approval_and_proofs_bind_the_key_to_its_owner() {
        {
            let root = control(NETWORK, DEVICE);
            let dir = root.path();
            arm(dir, 100);
            // arming relaxes the route and the approval step. It does not widen the
            // identity gate, which is the property the tunnel opening depends on.
            assert!(matches!(
                register_at(dir, registration(NETWORK, "phone-attacker", [9; 32]), 100),
                Err(DeviceError::Unauthorized)
            ));
            assert!(matches!(
                register_at(dir, registration("net-other", DEVICE, [9; 32]), 100),
                Err(DeviceError::Unauthorized)
            ));
            assert!(load_pairing_window(dir, 100).is_some());
        }

        {
            let root = control(NETWORK, DEVICE);
            let dir = root.path();
            let pending =
                pending_of(register_at(dir, registration(NETWORK, DEVICE, [7; 32]), 100).unwrap());

            let active = approve_at(dir, &pending.request_id, 2_000).unwrap();
            assert_eq!(active.request_id, pending.request_id);
            assert_eq!(active.public_key, pending.public_key);
            assert_eq!(active.requested_at_ms, 100);
            assert_eq!(active.paired_at_ms, 2_000);

            // now, and only now, the cloud writer can see it.
            let listed = list_at(dir).unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].key_fingerprint, pending.key_fingerprint);
            assert_eq!(listed[0].paired_at_ms, 2_000);

            // a post-approval POST and status read both report the same active row.
            assert_eq!(
                status_at(dir, &pending.request_id, 3_000).unwrap(),
                DeviceRecord::Active(active.clone())
            );
            assert_eq!(
                register_at(dir, registration(NETWORK, DEVICE, [7; 32]), 3_000).unwrap(),
                DeviceRecord::Active(active)
            );
        }

        {
            let root = control(NETWORK, DEVICE);
            let dir = root.path();
            register_at(dir, registration(NETWORK, DEVICE, [7; 32]), 100).unwrap();
            let path = registry_path(dir);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );

            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(list_at(dir), Err(DeviceError::Storage(_))));

            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&path, br#"{"version":1,"devices":[],"extra":true}"#).unwrap();
            assert!(matches!(list_at(dir), Err(DeviceError::Storage(_))));
        }

        {
            let root = control(NETWORK, DEVICE);
            let dir = root.path();
            let device_private = [9u8; 32];
            let device_public =
                x25519_dalek::x25519(device_private, x25519_dalek::X25519_BASEPOINT_BYTES);
            let machine_private = [4u8; 32];
            let machine_public =
                x25519_dalek::x25519(machine_private, x25519_dalek::X25519_BASEPOINT_BYTES);
            let pending = pending_of(
                register_at(dir, registration(NETWORK, DEVICE, device_public), 100).unwrap(),
            );
            approve_at(dir, &pending.request_id, 2_000).unwrap();

            let shared = x25519_dalek::x25519(device_private, machine_public);
            let proof = URL_SAFE_NO_PAD.encode(hmac_sha256(
                &shared,
                &device_proof_context("mc-1", DEVICE, 10_000),
            ));
            // the same proof that just worked
            assert!(matches!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &proof,
                    10_000
                )
                .unwrap(),
                DeviceProof::Ok(_)
            ));

            let removed = revoke_at(dir, DEVICE, 12_000).unwrap();
            assert_eq!(removed.device_id, DEVICE);
            assert!(list_at(dir).unwrap().is_empty());
            assert!(matches!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &proof,
                    10_000
                )
                .unwrap(),
                DeviceProof::Untrusted
            ));
            // revoking twice is an honest miss, not a silent success
            assert!(matches!(
                revoke_at(dir, DEVICE, 13_000),
                Err(DeviceError::NotFound)
            ));
        }

        {
            let root = control(NETWORK, DEVICE);
            let dir = root.path();
            let device_private = [9u8; 32];
            let device_public =
                x25519_dalek::x25519(device_private, x25519_dalek::X25519_BASEPOINT_BYTES);
            let machine_private = [4u8; 32];
            let machine_public =
                x25519_dalek::x25519(machine_private, x25519_dalek::X25519_BASEPOINT_BYTES);
            let pending = pending_of(
                register_at(dir, registration(NETWORK, DEVICE, device_public), 100).unwrap(),
            );
            approve_at(dir, &pending.request_id, 2_000).unwrap();
            let shared = x25519_dalek::x25519(device_private, machine_public);
            let proof_for = |machine_id: &str, signed_at_ms: u64| {
                URL_SAFE_NO_PAD.encode(hmac_sha256(
                    &shared,
                    &device_proof_context(machine_id, DEVICE, signed_at_ms),
                ))
            };

            // replayed outside the window
            assert_eq!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &proof_for("mc-1", 10_000),
                    10_000 + DEVICE_PROOF_SKEW_TOLERANCE_MS + 1,
                )
                .unwrap(),
                DeviceProof::Stale
            );
            // a proof captured for another machine cannot be replayed here
            assert_eq!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &proof_for("mc-2", 10_000),
                    10_000,
                )
                .unwrap(),
                DeviceProof::BadProof
            );
            // a proof for a different timestamp than the one presented
            assert_eq!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &proof_for("mc-1", 11_000),
                    10_000,
                )
                .unwrap(),
                DeviceProof::BadProof
            );
            // a different device key entirely
            let intruder = x25519_dalek::x25519([3u8; 32], machine_public);
            assert_eq!(
                verify_device_proof_at(
                    dir,
                    &machine_private,
                    "mc-1",
                    DEVICE,
                    10_000,
                    &URL_SAFE_NO_PAD.encode(hmac_sha256(
                        &intruder,
                        &device_proof_context("mc-1", DEVICE, 10_000)
                    )),
                    10_000,
                )
                .unwrap(),
                DeviceProof::BadProof
            );
        }
    }

    /// RFC 4231 test cases 1, 2, and 3. The phone MACs with @noble's
    /// `hmac(sha256, ...)`, so this implementation has to be real HMAC and not
    /// merely self-consistent, or the two sides would agree with each other and
    /// with nothing else.
    #[test]
    fn hmac_sha256_matches_the_rfc_4231_vectors() {
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        // a key longer than the 64-byte block is hashed first
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
