//! durable daemon-owned cloud row outbox.
//!
//! the daemon appends plaintext logical rows here before any upload attempt.
//! the owner-only file is a local trust boundary. a JavaScript stock-Zero
//! sidecar reads batches through the daemon API, and Orez encrypts selected
//! columns at the final HTTP transport boundary. Rust never constructs or
//! parses ciphertext.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};
use rand::{TryRngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use tokio::sync::Mutex;

use crate::cloud_row::{CLOUD_ROW_VERSION, CloudKey, CloudRowOp, CloudValue};
use crate::crypto::constant_time_eq;

pub const CLOUD_WRITER_CONFIG_VERSION: u8 = 1;
pub const CLOUD_SCHEMA_ID: &str = "agentbus-cloud-v1";
const OUTBOX_RECORD_VERSION: u8 = 1;
const OUTBOX_CHECKPOINT_VERSION: u8 = 1;
const ACK_VERSION: u8 = 1;

/// Bumped whenever this machine's sequence numbering restarts, so a caller that
/// remembers what it already published can tell that the edge's cursor moved out
/// from under it. Read it with [`sequence_generation`].
static SEQUENCE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The current sequence generation. Changes only when the epoch rewinds.
pub fn sequence_generation() -> u64 {
    SEQUENCE_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// Stamp a new sequence epoch, strictly greater than any the edge can hold.
///
/// THE INVARIANT: a rewind always produces an epoch strictly greater than any
/// epoch this source has ever published, INCLUDING when the rewind destroyed
/// every local record of the previous one.
///
/// That last clause is why this is a wall clock rather than a counter. The
/// event that rewinds a cursor is usually the event that loses it — the legacy
/// ack migration zeroes the file, and an operator recovering an outbox moves it
/// aside by hand. A counter stored beside the cursor dies with it and restarts
/// at the same value, so the SECOND rewind republishes an epoch the edge
/// already holds, the edge reads equal epochs as an ordinary replay, and the
/// silent drop returns — this time under a mechanism everyone believes is
/// fixed. Time does not restart when a file is deleted.
///
/// `previous` floors it so the epoch is strictly monotonic even within a
/// millisecond, or if local state survived. A clock that regresses is the one
/// case this cannot cover, and it is covered at the other end instead: the edge
/// refuses an epoch below its stored one loudly rather than dropping the batch.
fn stamp_sequence_epoch(previous: u64) -> u64 {
    crate::events::now_ms().max(previous.saturating_add(1))
}

/// Highest epoch this source has ever stamped, kept OUTSIDE the ack file.
///
/// The ack file is the thing that gets zeroed, migrated, and moved aside by
/// hand, so an epoch stored only there restarts from the clock every time and
/// two rewinds close together can stamp the same millisecond. This breadcrumb
/// makes the floor survive losing the cursor, which is the common case; the
/// clock in [`stamp_sequence_epoch`] covers the rarer one where this is lost
/// too, because time has advanced since the epoch it would be replacing.
///
/// Read failures are floors of zero rather than errors: a missing or corrupt
/// breadcrumb must not stop a source from publishing, it just falls back to the
/// clock.
fn read_epoch_floor(path: &Path) -> u64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn write_epoch_floor(path: &Path, epoch: u64) -> Result<()> {
    write_atomic_json(path, &epoch)
}
const PROJECTION_VERSION: u8 = 1;
const CONFIG_FILE: &str = "cloud-writer.json";
const SIDECAR_TOKEN_FILE: &str = "writer.token";
const JS_MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;
/// minimum journal size before compaction is considered. a second gate below
/// requires the acknowledged prefix to amortize the checkpoint and retained
/// suffix that the rewrite must copy.
const OUTBOX_COMPACTION_RECORDS: usize = 256;
const OUTBOX_COMPACTION_BYTES: u64 = 4 * 1024 * 1024;
/// force compaction past this acknowledged backlog even when the rewrite ratio
/// is unfavorable. the ratio gate below optimizes disk i/o (don't rewrite 47mb
/// to save 40mb), but a large acknowledged prefix also costs ram: 11k acked
/// records hold ~300mb of `StoredRecord`s that nothing reads again, and the
/// daemon kept them for its whole lifetime because 40mb never quite reached
/// half of an 87mb file.
const OUTBOX_COMPACTION_FORCE_RECORDS: usize = 2000;
const OUTBOX_COMPACTION_FORCE_BYTES: u64 = 8 * 1024 * 1024;
/// keep one authoritative mutation below the Durable Object's working-set
/// ceiling. a 250-row production batch encoded to 1.25 MiB and repeatedly
/// reset the isolate before it could advance any writer cursor. The byte cap
/// still protects unusually large rows; this row cap bounds the per-row query
/// and mutation work that dominates ordinary projection batches.
const CLOUD_BATCH_MAX_ROWS: usize = 32;
/// the push transport refuses a request body past this, measured on the
/// encoded bytes, so it is the ceiling every batch has to clear after
/// encryption (`MAX_HTTP_REQUEST_BYTES` in orez-lite's client transport).
const CLOUD_TRANSPORT_MAX_BYTES: usize = 1024 * 1024;
/// plaintext stays below this envelope so the encrypted batch still fits
/// [`CLOUD_TRANSPORT_MAX_BYTES`].
///
/// encrypted columns are base64 ciphertext, so the wire batch is bigger than
/// the plaintext that produced it, and this used to be set to the transport
/// ceiling itself. A backlog then filled a batch to the full 1 MiB, it reached
/// the wire at 1,373,359 bytes, and the writer retried that same rejected batch
/// forever: the whole fleet stopped publishing behind one oversized push. Five
/// eighths of the ceiling allows 1.6x growth against the 1.31x measured there,
/// while still leaving a row carrying a [`CLOUD_VALUE_REFUSAL_BYTES`] column
/// room to ship.
const CLOUD_BATCH_PLAINTEXT_MAX_BYTES: usize = CLOUD_TRANSPORT_MAX_BYTES / 8 * 5;

/// largest single column value this outbox will accept.
///
/// a record here is a promise that the row can be shipped. A value the current
/// destination cannot store breaks that promise in the worst possible way: the
/// row is durable, the writer cannot apply it, and because a batch applies
/// atomically it blocks every row behind it forever. That is what an
/// unbounded `turn.summary_json` did. One turn's activity list reached 3.0 MB,
/// rejected by the far side as `SQLITE_TOOBIG`, with the backlog growing at
/// ~430 rows/min behind it.
///
/// this is a backstop, not the real ceiling, and it is not the destination's
/// cap. It sits twice the projection's own turn-summary budget and under
/// [`CLOUD_BATCH_PLAINTEXT_MAX_BYTES`], so a correctly bounded producer never
/// approaches it and a value this outbox accepts can still ship. Tripping it
/// means a column grew unbounded and nobody bounded it. The largest non-turn
/// value observed across a live window was a 19 KB message body, 27x under
/// this.
const CLOUD_VALUE_REFUSAL_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudWriterConfig {
    pub version: u8,
    #[serde(rename = "networkID")]
    pub network_id: String,
    #[serde(rename = "schemaID")]
    pub schema_id: String,
    #[serde(rename = "codecID")]
    pub codec_id: String,
    pub origin: String,
    pub auth_token: String,
    pub approves_device_enrollments: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_string"
    )]
    pub enrollment_auth_token: Option<String>,
    pub tunnel_origin: String,
    pub encryption_public_key: String,
    pub encryption_key_fingerprint: String,
    pub keyring_path: PathBuf,
}

fn deserialize_present_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

impl CloudWriterConfig {
    pub fn load() -> Result<Option<Self>> {
        if is_policy_off() {
            return Ok(None);
        }
        Self::load_installed()
    }

    pub fn load_installed() -> Result<Option<Self>> {
        let path = config_path()?;
        let Some(mut config) = Self::load_at(&path)? else {
            return Ok(None);
        };
        let current_state = crate::paths::state_dir()?;
        let legacy_state = crate::paths::login_home_dir()?.join(".agentbus");
        if migrate_legacy_keyring_path(&mut config, &current_state, &legacy_state) {
            write_atomic_json(&path, &config)
                .with_context(|| format!("migrate keyring path in {}", path.display()))?;
        }
        Ok(Some(config))
    }

    pub(crate) fn load_at(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => {
                let mode = fs::metadata(path)?.permissions().mode();
                if mode & 0o077 != 0 {
                    bail!(
                        "{} contains cloud credentials and must have mode 0600",
                        path.display()
                    );
                }
                let config: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", path.display()))?;
                config.validate()?;
                Ok(Some(config))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != CLOUD_WRITER_CONFIG_VERSION {
            bail!("unsupported cloud writer config version {}", self.version);
        }
        if self.network_id.is_empty()
            || self.network_id.len() > 128
            || !self
                .network_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            bail!("invalid cloud network id {:?}", self.network_id);
        }
        if self.schema_id != CLOUD_SCHEMA_ID {
            bail!(
                "cloud writer schema mismatch: expected {CLOUD_SCHEMA_ID}, got {}",
                self.schema_id
            );
        }
        if self.codec_id != format!("orez-e1:{}:{}", self.network_id, self.schema_id) {
            bail!("cloud writer codec identity does not match network/schema");
        }
        let origin = reqwest::Url::parse(&self.origin).context("parse cloud writer origin")?;
        let Some(host) = origin.host_str() else {
            bail!("cloud writer origin must be an absolute HTTPS URL");
        };
        let loopback_http = origin.scheme() == "http" && is_loopback_host(host);
        if (origin.scheme() != "https" && !loopback_http)
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != format!("/{}", self.network_id)
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            bail!(
                "cloud writer origin must be the exact HTTPS network URL except for loopback development"
            );
        }
        if self.auth_token.is_empty() {
            bail!("cloud writer auth token is empty");
        }
        match (
            self.approves_device_enrollments,
            self.enrollment_auth_token.as_deref(),
        ) {
            (true, Some(token)) if !token.is_empty() => {}
            (true, _) => bail!("cloud enrollment auth token is required for the coordinator"),
            (false, None) => {}
            (false, Some(_)) => {
                bail!("cloud enrollment auth token must be omitted for a participant")
            }
        }
        let tunnel = reqwest::Url::parse(&self.tunnel_origin)
            .context("parse cloud machine tunnel origin")?;
        if tunnel.scheme() != "https"
            || tunnel.host_str().is_none()
            || tunnel.username() != ""
            || tunnel.password().is_some()
            || tunnel.path() != "/"
            || tunnel.query().is_some()
            || tunnel.fragment().is_some()
        {
            bail!("cloud machine tunnel must be an HTTPS origin");
        }
        let encryption_public_key = validate_base64url_32(
            "cloud machine encryption public key",
            &self.encryption_public_key,
        )?;
        let encryption_key_fingerprint = validate_base64url_32(
            "cloud machine encryption key fingerprint",
            &self.encryption_key_fingerprint,
        )?;
        if crate::crypto::sha256(encryption_public_key).as_slice() != encryption_key_fingerprint {
            bail!("cloud machine encryption key fingerprint does not match its public key");
        }
        if !self.keyring_path.is_absolute() {
            bail!("cloud writer keyringPath must be absolute");
        }
        Ok(())
    }
}

fn validate_base64url_32(label: &str, value: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .with_context(|| format!("decode {label}"))?;
    if decoded.len() != 32 {
        bail!("{label} must encode 32 bytes");
    }
    Ok(decoded)
}

fn is_loopback_host(host: &str) -> bool {
    let address = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    address.eq_ignore_ascii_case("localhost")
        || address
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

// the rename left an absolute keyring path under .agentbus in existing config
// files. migrate that exact path only when the durable keyring is already at
// the current state root, preserving the network identity and key contents.
fn migrate_legacy_keyring_path(
    config: &mut CloudWriterConfig,
    current_state: &Path,
    legacy_state: &Path,
) -> bool {
    let legacy_path = legacy_state
        .join("cloud-keyrings")
        .join(format!("{}.json", config.network_id));
    if config.keyring_path != legacy_path || config.keyring_path.is_file() {
        return false;
    }
    let current_path = current_state
        .join("cloud-keyrings")
        .join(format!("{}.json", config.network_id));
    if !current_path.is_file() {
        return false;
    }
    config.keyring_path = current_path;
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudRowBatch {
    pub version: u8,
    #[serde(rename = "networkID")]
    pub network_id: String,
    #[serde(rename = "schemaID")]
    pub schema_id: String,
    #[serde(rename = "codecID")]
    pub codec_id: String,
    #[serde(rename = "sourceID")]
    pub source_id: String,
    pub acked_seq: u64,
    pub from_seq: u64,
    pub through_seq: u64,
    /// Which generation of this source's numbering `from_seq`/`through_seq`
    /// belong to. A sequence identifies content only within its epoch.
    pub sequence_epoch: u64,
    pub rows: Vec<CloudBatchRow>,
}

/// What one `reset_pending` discarded, for the operator who ran it.
#[derive(Debug, Clone)]
pub struct RetainPendingOutcome {
    /// Unpublishable records removed from the log.
    pub dropped: usize,
    /// Records kept and renumbered behind the acknowledged cursor.
    pub kept: usize,
    /// The sequence epoch opened so the edge accepts the renumbered stream.
    pub epoch: u64,
    /// The exact prior log, preserved before the rewrite.
    pub backup: PathBuf,
}

pub struct ResetPendingOutcome {
    /// Unacknowledged records dropped from the log.
    pub discarded: usize,
    /// The acknowledged cursor the log and projection were rewound to.
    pub through_seq: u64,
    /// Timeline rows queued for removal from the old cloud projection.
    pub retired_timeline_rows: usize,
    /// The exact prior log, preserved before the rewrite.
    pub backup: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudBatchRow {
    pub seq: u64,
    #[serde(flatten)]
    pub op: CloudRowOp,
}

/// The sessions the edge just refused for ownership, reported by the sidecar
/// writer so the daemon can drop exactly those pending rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudRefused {
    pub version: u8,
    #[serde(rename = "sourceID")]
    pub source_id: String,
    #[serde(rename = "sessionIDs")]
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudAck {
    pub version: u8,
    #[serde(rename = "sourceID")]
    pub source_id: String,
    pub through_seq: u64,
    /// The epoch the batch being acknowledged was issued under.
    ///
    /// Without this an acknowledgement minted under one generation of numbering
    /// can advance the cursor of another, which is the same defect this whole
    /// mechanism exists to remove: a cursor moving over rows that were never
    /// stored under the numbering it now claims. Defaults to 0 so an
    /// acknowledgement from a writer that predates epochs is refused rather
    /// than silently applied.
    #[serde(default)]
    pub sequence_epoch: u64,
}

#[derive(Debug, Clone, Serialize)]
struct UnsignedRecord<'a> {
    version: u8,
    seq: u64,
    op: &'a CloudRowOp,
}

#[derive(Debug, Clone, Deserialize)]
struct StoredRecord {
    version: u8,
    seq: u64,
    op: CloudRowOp,
    checksum: String,
    #[serde(skip)]
    encoded_len: u64,
    #[serde(skip)]
    op_checksum: Option<String>,
    #[serde(skip)]
    turn_summary_compacted: bool,
}

#[derive(Serialize)]
struct StoredRecordRef<'a> {
    version: u8,
    seq: u64,
    op: &'a CloudRowOp,
    checksum: &'a str,
}

impl Serialize for StoredRecord {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let op = self.expanded_op().map_err(serde::ser::Error::custom)?;
        StoredRecordRef {
            version: self.version,
            seq: self.seq,
            op: op.as_ref(),
            checksum: &self.checksum,
        }
        .serialize(serializer)
    }
}

impl StoredRecord {
    fn compact_turn_summary(&mut self) -> Result<()> {
        if self.turn_summary_compacted || self.op.table() != "turn" {
            return Ok(());
        }
        self.op_checksum = Some(checksum_json(&self.op)?);
        let (mut value, encoded_summary, key_columns) = {
            let Some(value) = self.op.value() else {
                return Ok(());
            };
            let Some(summary) = value.get("summary_json") else {
                return Ok(());
            };
            let encoded_summary = serde_json::to_string(summary)?;
            if encoded_summary.len() > CLOUD_VALUE_REFUSAL_BYTES {
                return Ok(());
            }
            (
                value.clone(),
                encoded_summary,
                self.op.key().keys().cloned().collect::<Vec<_>>(),
            )
        };
        value.insert("summary_json".into(), Value::String(encoded_summary));
        let primary_key: Vec<&str> = key_columns.iter().map(String::as_str).collect();
        self.op = CloudRowOp::put("turn", &primary_key, value)?;
        self.turn_summary_compacted = true;
        Ok(())
    }

    fn expanded_op(&self) -> Result<std::borrow::Cow<'_, CloudRowOp>> {
        if !self.turn_summary_compacted {
            return Ok(std::borrow::Cow::Borrowed(&self.op));
        }
        let mut op = self.op.clone();
        let value = match &mut op {
            CloudRowOp::Put { value, .. } => value,
            CloudRowOp::Del { .. } => bail!("compacted turn record became a delete"),
        };
        let summary = value
            .get_mut("summary_json")
            .context("compacted turn record lost summary_json")?;
        let encoded = summary
            .as_str()
            .context("compacted turn summary is not encoded JSON")?;
        *summary = serde_json::from_str(encoded).context("expand compacted turn summary")?;
        Ok(std::borrow::Cow::Owned(op))
    }

    fn projection_checksum(&self) -> Result<String> {
        if let Some(checksum) = self.op_checksum.as_ref() {
            return Ok(checksum.clone());
        }
        checksum_json(&*self.expanded_op()?)
    }
}

#[derive(Debug, Clone, Serialize)]
struct UnsignedCheckpoint<'a> {
    kind: &'static str,
    version: u8,
    through_seq: u64,
    projection: &'a ProjectionState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCheckpoint {
    kind: String,
    version: u8,
    through_seq: u64,
    projection: ProjectionState,
    checksum: String,
}

impl Default for StoredCheckpoint {
    fn default() -> Self {
        Self {
            kind: "checkpoint".into(),
            version: OUTBOX_CHECKPOINT_VERSION,
            through_seq: 0,
            projection: ProjectionState::default(),
            checksum: String::new(),
        }
    }
}

impl StoredCheckpoint {
    fn from_projection(through_seq: u64, projection: ProjectionState) -> Result<Self> {
        let checksum = checksum_json(&UnsignedCheckpoint {
            kind: "checkpoint",
            version: OUTBOX_CHECKPOINT_VERSION,
            through_seq,
            projection: &projection,
        })?;
        Ok(Self {
            kind: "checkpoint".into(),
            version: OUTBOX_CHECKPOINT_VERSION,
            through_seq,
            projection,
            checksum,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AckState {
    version: u8,
    source_id: String,
    through_seq: u64,
    /// Which generation of this source's sequence numbering the cursor belongs
    /// to. See [`CloudOutbox::sequence_epoch`].
    ///
    /// Zero means "no epoch on record", which is both a file written before
    /// epochs existed and a file that was deleted and re-created. Open stamps a
    /// fresh one in either case, because both are exactly the situation whose
    /// numbering may already have been rewound underneath an edge that kept
    /// counting.
    #[serde(default)]
    sequence_epoch: u64,
}

impl Default for AckState {
    fn default() -> Self {
        Self {
            version: ACK_VERSION,
            source_id: String::new(),
            through_seq: 0,
            // stamped by `open`, never a constant: a constant is what makes a
            // second rewind collide with the epoch the edge already holds.
            sequence_epoch: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ProjectionEntry {
    checksum: String,
    key: CloudKey,
    /// Shared, because the outbox holds two projections (the acknowledged
    /// checkpoint and the live one) that agree on nearly every row, and
    /// compaction and reconcile copy them again. The values are every row this
    /// source ever published — tens of thousands of session rows, hundreds of
    /// MB as `Value` trees — so an owned value per copy is what held a
    /// daemon at gigabytes of RSS. Serializes exactly as the bare value.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Arc<CloudValue>>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct ProjectionState {
    version: u8,
    entries: BTreeMap<String, ProjectionEntry>,
}

impl Clone for ProjectionState {
    fn clone(&self) -> Self {
        Self {
            version: self.version,
            entries: self.entries.clone(),
        }
    }
}

impl Default for ProjectionState {
    fn default() -> Self {
        Self {
            version: PROJECTION_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

fn compact_projection_value(table: &str, value: Option<&CloudValue>) -> Option<Arc<CloudValue>> {
    let value = value?;
    if table != "turn" {
        return Some(Arc::new(value.clone()));
    }
    Some(Arc::new(
        value
            .get("session_id")
            .map(|session_id| BTreeMap::from([("session_id".into(), session_id.clone())]))
            .unwrap_or_default(),
    ))
}

fn compact_projection(projection: &mut ProjectionState) {
    for (identity, entry) in &mut projection.entries {
        if identity.starts_with("turn:") {
            entry.value = compact_projection_value("turn", entry.value.as_deref());
        }
    }
}

/// Exclusive ownership of one outbox, held for the lifetime of the handle.
///
/// The outbox is a single-writer log: [`CloudOutbox::append_batch`] numbers
/// each record from the tail it holds in memory, so a second process appending
/// to the same file restarts numbering from whatever tail it read at its own
/// open. `O_APPEND` keeps both writers' bytes intact, which is what makes this
/// so quiet: the file stays parseable while the sequence walks backwards, and
/// nothing notices until the next open revalidates it and the outbox is already
/// unusable. A non-blocking lock turns that into a failure at open.
///
/// The lock lives on its own file rather than on the JSONL because
/// [`write_compacted_outbox`] renames a fresh file over the outbox path; a lock
/// held on the data file would survive only on the unlinked inode.
struct OutboxLock(File);

impl OutboxLock {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("open cloud outbox lock {}", path.display()))?;
        ensure_owner_permissions(path, 0o600)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                bail!(
                    "another Team Machine process already writes this cloud outbox ({}). \
                     the outbox is single-writer: a second writer numbers records from \
                     its own tail and corrupts the durable log",
                    path.display()
                );
            }
            return Err(error).with_context(|| format!("lock {}", path.display()));
        }
        Ok(Self(file))
    }
}

impl Drop for OutboxLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub struct CloudOutbox {
    config: CloudWriterConfig,
    source_id: String,
    outbox_path: PathBuf,
    ack_path: PathBuf,
    epoch_floor_path: PathBuf,
    checkpoint: StoredCheckpoint,
    records: Vec<StoredRecord>,
    ack: AckState,
    projection: ProjectionState,
    /// Pending records dropped by the most recent rewind, for the operator who
    /// asked for one.
    last_discarded: usize,
    /// Declared last so it is released only after every other field is dropped.
    _lock: OutboxLock,
}

/// The session a session-owned child row proves ownership through, mirroring
/// the edge's `assertRowsOwned`: child tables resolve through their value's
/// `session_id`, everything else (including deletes, which carry no value)
/// resolves to nothing. Keep in step with `isSessionOwnedCloudTable` in
/// `gui/server/src/cloud/batch.ts`.
fn session_owned_child_session(op: &CloudRowOp) -> Option<&str> {
    match op.table() {
        "message" | "transcript_part" | "turn" | "summary_chunk" => op
            .value()
            .and_then(|value| value.get("session_id"))
            .and_then(Value::as_str),
        _ => None,
    }
}

/// The session a put publishes for, whose move this machine must not publish
/// through. Deletes carry no value and pass: a release hands its row back with
/// one, and an edge that no longer holds the row ignores it.
fn session_put_owner(op: &CloudRowOp) -> Option<&str> {
    op.value()?;
    match op.table() {
        "session" | "session_roster" => op.key().get("id").and_then(Value::as_str),
        _ => session_owned_child_session(op),
    }
}

impl CloudOutbox {
    pub fn open(root: &Path, config: CloudWriterConfig, source_id: &str) -> Result<Self> {
        config.validate()?;
        validate_component("source id", source_id)?;
        let outbox_root = root.join("cloud-outbox");
        ensure_owner_dir(&outbox_root)?;
        let dir = outbox_root.join(&config.network_id);
        ensure_owner_dir(&dir)?;
        let outbox_path = dir.join(format!("{source_id}.jsonl"));
        let ack_path = dir.join(format!("{source_id}.ack.json"));
        let epoch_floor_path = dir.join(format!("{source_id}.epoch.json"));
        let legacy_projection_path = dir.join(format!("{source_id}.projection.json"));
        let legacy_projection_temp_path = legacy_projection_path.with_extension("tmp");
        let lock_path = dir.join(format!("{source_id}.lock"));
        // claimed before the file is read: a writer that must not be here pays
        // nothing, and never gets far enough to append.
        let lock = OutboxLock::acquire(&lock_path)?;
        ensure_outbox_file(&outbox_path)?;
        let mut ack = read_json_or_default::<AckState>(&ack_path)?;

        if ack.version != ACK_VERSION {
            bail!("unsupported cloud ack version {}", ack.version);
        }
        if !ack.source_id.is_empty() && ack.source_id != source_id {
            bail!("cloud ack source identity mismatch");
        }
        // No epoch on record means the cursor state was written before epochs
        // existed OR was destroyed and re-created — a hand-moved ack file looks
        // exactly like a fresh one. Both mean this source may be about to reuse
        // sequence numbers the edge still holds, so stamp a fresh epoch rather
        // than assume continuity. This is the path that makes recovery work on
        // the second rewind and every one after it, not just the first.
        let mut stamped_fresh_epoch = false;
        if ack.sequence_epoch == 0 {
            ack.sequence_epoch = stamp_sequence_epoch(read_epoch_floor(&epoch_floor_path));
            write_epoch_floor(&epoch_floor_path, ack.sequence_epoch)?;
            write_atomic_json(&ack_path, &ack)?;
            stamped_fresh_epoch = true;
        }
        // Old writers did not persist an ack state until the edge accepted a
        // row. A newly enrolled source could therefore accumulate a complete
        // local projection before its first upload, including rows mirrored
        // from another machine. None of those records can be durable cloud
        // history when the source has never established an acknowledgement.
        //
        // Preserve the exact log, reset it before parsing it into memory, and
        // persist the zero cursor as the one-time migration marker. The daemon
        // rebuild immediately below reprojects every durable source. Fresh
        // outboxes also persist this marker before their first append, so an
        // ordinary restart never discards a current pending queue.
        if ack.source_id.is_empty() {
            let pending_bytes = fs::metadata(&outbox_path)?.len();
            let durable_floor = durable_checkpoint_floor(&outbox_path)?;
            if durable_floor != 0 {
                bail!(
                    "cloud ack state is missing while the durable outbox checkpoint is at \
                     sequence {durable_floor}; refusing to reset acknowledged history"
                );
            }
            let backup = if pending_bytes == 0 {
                None
            } else {
                let backup = backup_outbox(&outbox_path)?;
                let checkpoint = StoredCheckpoint::from_projection(0, ProjectionState::default())?;
                write_compacted_outbox(&outbox_path, &checkpoint, &[])?;
                Some(backup)
            };
            ack.source_id = source_id.to_string();
            // This migration rewinds numbering to zero, so the edge must be
            // told the numbers it already consumed no longer mean what they
            // did. Stamping here rather than relying on the open-time stamp
            // below keeps the bump attached to the rewind that needs it.
            ack.sequence_epoch =
                stamp_sequence_epoch(ack.sequence_epoch.max(read_epoch_floor(&epoch_floor_path)));
            write_epoch_floor(&epoch_floor_path, ack.sequence_epoch)?;
            write_atomic_json(&ack_path, &ack)?;
            stamped_fresh_epoch = true;
            if let Some(backup) = backup {
                tracing::warn!(
                    "cloud outbox: reset {pending_bytes} bytes of unacknowledged legacy \
                     projection; exact prior log kept at {}",
                    backup.display()
                );
            }
        }
        let LoadedOutbox {
            mut checkpoint,
            mut records,
            duplicate_sequence_repairs,
            gap_sequence_repairs,
            durable_last_seq,
        } = read_records(&outbox_path, ack.through_seq)?;
        if ack.through_seq < checkpoint.through_seq {
            bail!("cloud ack cursor is behind the durable outbox checkpoint");
        }
        if ack.through_seq > durable_last_seq {
            bail!("cloud ack cursor is ahead of the durable outbox");
        }
        // records written before turn summaries were bounded can never ship.
        // regenerate them here, at the one place the log is already being read
        // and validated, so the lane heals on start instead of needing a
        // manual repair while the backlog grows.
        let oversized_repairs = rebound_oversized_records(&mut records)?;
        // auto-exposed sites used to be keyed by port alone, so two machines
        // running the same dev port minted one shared `site` row id. The edge
        // refuses the machine that did not get there first, and that refusal is
        // permanent and total: it blocks the outbox cursor, so every record
        // queued behind it, including the acknowledgements every fleet control
        // verb waits on, can never ship. The machine goes on serving reads from
        // what it published before the wedge while accepting no commands at
        // all. Re-key pending auto sites onto the machine-scoped id the fixed
        // projector emits. Acknowledged rows stay immutable; only the row's real
        // owner could ever have published one.
        let legacy_auto_site_prefix = format!("site-{}-", crate::sites::AUTO_SESSION_ID);
        let mut auto_site_rekeys = Vec::new();
        for record in records
            .iter_mut()
            .filter(|record| record.seq > ack.through_seq && record.op.table() == "site")
        {
            // key off the key, not the value: a delete carries no value, and a
            // pending delete of the shared id wedges the cursor exactly as hard
            // as the put does. Scope by this outbox's own source, which is
            // always known here, rather than the row's machine_id, which a put
            // may omit and a delete never carries at all.
            let Some(port) = record
                .op
                .key()
                .get("site_id")
                .and_then(Value::as_str)
                .and_then(|id| id.strip_prefix(&legacy_auto_site_prefix))
                .and_then(|port| port.parse::<u16>().ok())
            else {
                continue;
            };
            let rekeyed = crate::sites::auto_site_id(Some(source_id), port);
            if rekeyed == format!("{legacy_auto_site_prefix}{port}") {
                continue;
            }
            record.op = match &record.op {
                CloudRowOp::Put { value, .. } => {
                    let mut value = value.clone();
                    value.insert("site_id".to_string(), Value::String(rekeyed));
                    CloudRowOp::put("site", &["site_id"], value)?
                }
                CloudRowOp::Del { .. } => CloudRowOp::del(
                    "site",
                    CloudKey::from([("site_id".to_string(), Value::String(rekeyed))]),
                )?,
            };
            record.op_checksum = Some(checksum_json(&record.op)?);
            record.checksum = checksum_json(&UnsignedRecord {
                version: record.version,
                seq: record.seq,
                op: &record.op,
            })?;
            record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
            auto_site_rekeys.push(record.seq);
        }
        // the old share projector treated every locally stored share as this
        // machine's cloud row, including peer mirrors. collect each affected
        // identity before filtering so a later compensating delete from the
        // corrected projector cannot remain behind and delete the real owner's
        // row. only pending records are eligible; the edge could never have
        // acknowledged one of these ownership violations.
        let mut repairable_share_identities: std::collections::HashSet<String> = records
            .iter()
            .filter(|record| record.seq > ack.through_seq)
            .filter_map(|record| {
                (record.op.table() == "share_item")
                    .then(|| record.op.value())
                    .flatten()
                    .and_then(|value| value.get("machine_id"))
                    .and_then(Value::as_str)
                    .filter(|owner| *owner != source_id)
                    .and_then(|_| record.op.identity().ok())
            })
            .collect();
        // the pre-fix projector also stamped mirrored rows with this source's
        // machine id, so their payload alone looks valid. the corrected
        // projector follows each one with a delete after recovering the real
        // owner. when this source has never uploaded anything, a pending share
        // history ending in delete is an unpublished no-op. remove its whole
        // history so the false put cannot block the compensating delete behind
        // it. a source with any acknowledgement keeps deletes because they can
        // target rows that really reached the edge.
        if ack.through_seq == 0 {
            let mut final_share_operations = HashMap::new();
            for record in records
                .iter()
                .filter(|record| record.op.table() == "share_item")
            {
                final_share_operations.insert(
                    record.op.identity()?,
                    matches!(record.op, CloudRowOp::Del { .. }),
                );
            }
            repairable_share_identities.extend(
                final_share_operations
                    .into_iter()
                    .filter_map(|(identity, deleted)| deleted.then_some(identity)),
            );
        }
        let mut removed_share_records = Vec::new();
        if !repairable_share_identities.is_empty() {
            records.retain(|record| {
                let remove = record.seq > ack.through_seq
                    && record.op.table() == "share_item"
                    && record
                        .op
                        .identity()
                        .is_ok_and(|identity| repairable_share_identities.contains(&identity));
                if remove {
                    removed_share_records.push(record.seq);
                }
                !remove
            });
            for (seq, record) in (checkpoint.through_seq + 1..).zip(records.iter_mut()) {
                record.seq = seq;
                record.checksum = {
                    let op = record.expanded_op()?;
                    checksum_json(&UnsignedRecord {
                        version: record.version,
                        seq,
                        op: op.as_ref(),
                    })?
                };
                record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
            }
        }
        // The edge requires a batch to begin at ackedSeq + 1 and to carry
        // strictly contiguous sequences (`assertCloudBatch` in
        // server/src/cloud/batch.ts), so a gap anywhere above the cursor wedges
        // the writer on "cloud batch does not start after the daemon
        // acknowledgement" and the supervisor crash-loops it.
        //
        // A backstop for the repairs above: `read_records` already closes a
        // gap it finds on disk, so on a healthy log this walk is a no-op.
        // Acknowledged records keep the sequences they shipped under: the walk
        // starts at the checkpoint and every sequence at or below the cursor is
        // already contiguous with it, so only pending records can move, and
        // only downward into a hole. Never renumber a sequence the edge has
        // already applied - it treats a sequence as the durable identity of
        // content (`batch.ts:63-69`), so reusing one for different content
        // makes it silently apply nothing. See plans/outbox-pending-collapse.md.
        let mut resequenced_records = 0_usize;
        for (seq, record) in (checkpoint.through_seq + 1..).zip(records.iter_mut()) {
            if record.seq == seq {
                continue;
            }
            record.seq = seq;
            record.checksum = {
                let op = record.expanded_op()?;
                checksum_json(&UnsignedRecord {
                    version: record.version,
                    seq,
                    op: op.as_ref(),
                })?
            };
            record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
            resequenced_records += 1;
        }
        for record in &mut records {
            record.compact_turn_summary()?;
        }
        if resequenced_records > 0
            || !oversized_repairs.is_empty()
            || !auto_site_rekeys.is_empty()
            || !removed_share_records.is_empty()
            || !duplicate_sequence_repairs.is_empty()
            || !gap_sequence_repairs.is_empty()
        {
            if checkpoint.checksum.is_empty() {
                checkpoint = StoredCheckpoint::from_projection(
                    checkpoint.through_seq,
                    std::mem::take(&mut checkpoint.projection),
                )?;
            }
            // the rewrite below replaces values in place. preserve the exact
            // original log first and sync both the copy and its directory, so
            // the repair remains reversible after a crash.
            let backup = backup_outbox(&outbox_path)?;
            write_compacted_outbox(&outbox_path, &checkpoint, &records)?;
            if resequenced_records > 0 {
                tracing::warn!(
                    "cloud outbox: closed sequence gaps across {resequenced_records} record(s); \
                     the edge refuses a batch that does not begin at its cursor + 1 or that \
                     carries a gap; prior log kept at {}",
                    backup.display()
                );
            }
            for (seq, elided) in &oversized_repairs {
                tracing::warn!(
                    "cloud outbox: record {seq} was written before turn summaries were bounded; \
                     regenerated without its {elided} oldest activities so it can ship"
                );
            }
            if !removed_share_records.is_empty() {
                tracing::warn!(
                    "cloud outbox: removed {} pending unshippable share record(s) across {} \
                     share(s); prior log kept at {}",
                    removed_share_records.len(),
                    repairable_share_identities.len(),
                    backup.display()
                );
            }
            if !duplicate_sequence_repairs.is_empty() {
                tracing::warn!(
                    "cloud outbox: repaired {} pending duplicate sequence occurrence(s); \
                     prior log kept at {}",
                    duplicate_sequence_repairs.len(),
                    backup.display()
                );
            }
            if !gap_sequence_repairs.is_empty() {
                tracing::warn!(
                    "cloud outbox: closed {} pending sequence gap(s) so the log can open and \
                     ship again; prior log kept at {}",
                    gap_sequence_repairs.len(),
                    backup.display()
                );
            }
            if !auto_site_rekeys.is_empty() {
                tracing::warn!(
                    "cloud outbox: re-keyed {} pending auto-exposed site record(s) onto \
                     machine-scoped ids; prior log kept at {}",
                    auto_site_rekeys.len(),
                    backup.display()
                );
            }
            if removed_share_records.is_empty()
                && auto_site_rekeys.is_empty()
                && duplicate_sequence_repairs.is_empty()
            {
                tracing::warn!(
                    "cloud outbox: regenerated {} oversized record(s); prior log kept at {}",
                    oversized_repairs.len(),
                    backup.display()
                );
            }
        }
        let projection = projection_from_checkpoint(&checkpoint, &records)?;
        // this sidecar was never authoritative and duplicated the entire
        // projection on every checkpoint. remove it only after the durable
        // checkpoint and record log have rebuilt successfully. the temp can
        // remain after a crash during the former atomic cache replacement.
        let mut removed_legacy_projection = false;
        for path in [&legacy_projection_path, &legacy_projection_temp_path] {
            match fs::remove_file(path) {
                Ok(()) => removed_legacy_projection = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("remove obsolete cloud projection cache {}", path.display())
                    });
                }
            }
        }
        if removed_legacy_projection {
            File::open(&dir)?.sync_all()?;
        }

        let mut outbox = Self {
            config,
            source_id: source_id.to_string(),
            outbox_path,
            ack_path,
            epoch_floor_path,
            checkpoint,
            records,
            ack: AckState {
                source_id: source_id.to_string(),
                ..ack
            },
            projection,
            last_discarded: 0,
            _lock: lock,
        };
        // An operator asks for a pending reset by dropping a marker beside the
        // outbox, and it is consumed HERE rather than by the CLI, because the
        // outbox is single-writer and the daemon holds that lock for its whole
        // life. A CLI that opened the log directly would either be refused or,
        // worse, race the daemon for the lock. Requesting it out of band and
        // performing it inside the one legitimate writer keeps the invariant.
        let reset_marker = outbox.outbox_path.with_extension("reset-pending");
        let mut reset_performed = false;
        if reset_marker.exists() {
            let outcome = outbox.reset_pending()?;
            // remove only after the rewrite is durable, so a crash mid-reset
            // replays it rather than skipping it.
            fs::remove_file(&reset_marker)
                .with_context(|| format!("clear reset marker {}", reset_marker.display()))?;
            tracing::warn!(
                "cloud outbox: pending reset discarded {} record(s) above sequence {}; \
                 queued {} timeline retirement delete(s); prior log kept at {}",
                outcome.discarded,
                outcome.through_seq,
                outcome.retired_timeline_rows,
                outcome.backup.display()
            );
            reset_performed = true;
        }
        // Same out-of-band request, same single-writer reason. This one forces
        // a fresh epoch WITHOUT discarding anything: the recovery for a source
        // whose numbering the edge has already consumed but whose content it
        // never stored.
        // A fresh epoch stamped above means the edge will restart this source's
        // cursor, so the memory of what was already shipped describes rows the
        // edge is about to forget. Clearing it is what makes the rows lost
        // during a silent window get re-projected rather than deduplicated away.
        if stamped_fresh_epoch && !reset_performed {
            outbox.drop_previous_generation()?;
        }
        // Remove pending rows this machine cannot publish, keeping the rest.
        // Ownership comes from the durable session records, which are the same
        // authority the writer now uses when it decides what to project, and
        // NOT from the local Zero projection: the bug that produced these rows
        // was the projection branding another machine's session as this one's,
        // so asking it would agree with the bug.
        let drop_marker = outbox.outbox_path.with_extension("drop-unowned");
        if drop_marker.exists() {
            // Read the records tolerantly and one at a time. `list_records_durable`
            // is all-or-nothing and a single unreadable file fails the whole walk:
            // there is a 0-byte session record in this fleet's state directory
            // right now, and taking the error as an empty set would clear the
            // marker having dropped nothing while reporting success. A record this
            // cannot read leaves that session's ownership UNKNOWN, and unknown
            // ownership keeps the row. Only a session positively proven to belong
            // to another machine is dropped.
            let mut unowned: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut unreadable = 0usize;
            let mut session_dirs = vec![root.join("sessions")];
            if let Ok(scopes) = fs::read_dir(root.join("scopes")) {
                session_dirs.extend(scopes.flatten().map(|scope| scope.path().join("sessions")));
            }
            for dir in session_dirs {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_none_or(|ext| ext != "json") {
                        continue;
                    }
                    let parsed = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
                    let Some(record) = parsed else {
                        unreadable += 1;
                        continue;
                    };
                    let Some(id) = record.get("id").and_then(Value::as_str) else {
                        unreadable += 1;
                        continue;
                    };
                    if record.get("machine_id").and_then(Value::as_str) != Some(source_id) {
                        unowned.insert(id.to_string());
                    }
                }
            }
            // the coordinator id belongs to the network host, so on a participant
            // any row under it is a duplicate the edge refuses, whatever the local
            // record claims.
            if root.join("network.json").exists() {
                unowned.insert("coordinator".to_string());
            }
            tracing::warn!(
                "cloud outbox: {} session(s) belong to another machine or have no owner; \
                 {unreadable} record(s) were unreadable and their rows are kept",
                unowned.len()
            );
            let outcome = outbox.retain_pending(|op| {
                let session = match op.table() {
                    "session" | "session_roster" => op.key().get("id").and_then(Value::as_str),
                    "message" | "transcript_part" | "turn" | "summary_chunk" => op
                        .value()
                        .and_then(|value| value.get("session_id"))
                        .and_then(Value::as_str),
                    _ => None,
                };
                session.is_none_or(|id| !unowned.contains(id))
            })?;
            fs::remove_file(&drop_marker)
                .with_context(|| format!("clear drop marker {}", drop_marker.display()))?;
            tracing::warn!(
                "cloud outbox: removed {} unpublishable pending record(s), kept {} in sequence \
                 epoch {}, prior log at {}",
                outcome.dropped,
                outcome.kept,
                outcome.epoch,
                outcome.backup.display()
            );
        }
        let rotate_marker = outbox.outbox_path.with_extension("rotate-epoch");
        if rotate_marker.exists() {
            if reset_performed {
                fs::remove_file(&rotate_marker)
                    .with_context(|| format!("clear rotate marker {}", rotate_marker.display()))?;
                tracing::warn!(
                    "cloud outbox: coalesced the requested sequence rotation into the pending reset"
                );
            } else {
                let epoch = outbox.rewind_sequence_epoch()?;
                fs::remove_file(&rotate_marker)
                    .with_context(|| format!("clear rotate marker {}", rotate_marker.display()))?;
                tracing::warn!(
                    "cloud outbox: opened sequence epoch {epoch} by request; the edge will \
                     restart its cursor for this source"
                );
            }
        }
        outbox.drop_unpublishable_pending()?;
        outbox.compact_acknowledged_if_due();
        Ok(outbox)
    }

    /// Drop pending rows the edge would refuse as not owned by this
    /// source, plus child inserts whose parent session is retired. One such
    /// row crash-loops the writer and freezes the projection. Ownership here
    /// is the machine_id on the pending op itself, not the durable session
    /// file: those files can still name this machine after a row was branded,
    /// which is how drop-unowned missed the poison row.
    ///
    /// A retired parent is a session whose last retained session-table op is
    /// a delete: the edge has applied (or will apply, earlier in this same
    /// queue) the parent delete, so a child insert for it fails the
    /// parent-session ownership proof and the whole batch is refused. Child
    /// deletes for retired parents are kept: the edge explicitly accepts a
    /// delete whose session row is already absent, so those drain on their own.
    ///
    /// A reordered parent is the shape retirement misses: the edge provably
    /// lacks the session (an acknowledged dismiss that already landed) while
    /// a session put for it sits LATER in the pending queue than a child
    /// insert (a dismiss, then a summarizer backfill, then a reconcile
    /// re-projection, as alpha-32 showed with `summary_chunk m14875:1`
    /// wedging the writer 8,834 times). Nothing here is unowned and nothing
    /// is retired, so without this trigger the poison batch is served
    /// forever. Running the retain re-sorts every session put first, which
    /// covers the child in its batch with zero rows dropped; the trigger is
    /// one-shot because after the sort no child precedes its put.
    ///
    /// "The edge lacks the session" is read compaction-durably: retained
    /// acknowledged records where they survive, else the checkpoint
    /// projection, whose entries compaction removes on delete and keeps on
    /// put. A session absent from both had its dismiss compacted away or was
    /// never published; the edge holds neither, so a child of one still
    /// needs its put re-sorted ahead of it. Coverage itself is positional:
    /// the last pending session op before the child must be a put, since a
    /// pending delete lands first no matter what precedes it.
    ///
    /// edge state can disagree with local ownership after a move. those
    /// rows are handled by the existing writer-to-daemon refusal feedback
    /// in `drop_refused_sessions`, using the exact session identity.
    pub fn drop_unpublishable_pending(&mut self) -> Result<usize> {
        let unowned = self.unowned_pending_session_rows("session");
        let unowned_rosters = self.unowned_pending_session_rows("session_roster");
        // scan retained history, not just the pending tail: a delete the edge
        // already acknowledged removed the parent too.
        let mut last_session_put: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        // for the reorder trigger below: per session, whether the last
        // ACKNOWLEDGED session op is a put, and the newest pending session
        // put. collected in this same pass so the drain loop pays no extra
        // full scan.
        let mut last_acked_put: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut pending_put_max: std::collections::HashMap<String, u64> =
            std::collections::HashMap::new();
        for record in self.records.iter() {
            let Ok(op) = record.expanded_op() else {
                continue;
            };
            if op.table() != "session" {
                continue;
            }
            if let Some(id) = op.key().get("id").and_then(Value::as_str) {
                let is_put = op.value().is_some();
                last_session_put.insert(id.to_string(), is_put);
                if record.seq <= self.ack.through_seq {
                    last_acked_put.insert(id.to_string(), is_put);
                } else if is_put {
                    pending_put_max
                        .entry(id.to_string())
                        .and_modify(|max| {
                            *max = (*max).max(record.seq);
                        })
                        .or_insert(record.seq);
                }
            }
        }
        let retired: std::collections::HashSet<String> = last_session_put
            .into_iter()
            .filter(|(_, is_put)| !is_put)
            .map(|(id, _)| id)
            .collect();
        // a child insert the edge would refuse, yet no drop set catches.
        // coverage is positional: the child ships in some batch, covered only
        // by a session put in that same batch or an earlier one, or by a
        // session row the edge already stores. in queue order that means the
        // last session op before the child must be a put — an earlier put
        // followed by a pending delete does NOT cover, the delete lands
        // first — else the acknowledged state must still hold the session.
        // when neither covers it but a later pending put would after a
        // re-sort, run the retain: its session-first sort covers the child
        // with zero rows dropped. fires at most once per wedge: after the
        // sort every pending put precedes every pending child. a rescuing
        // put that would have shared the child's batch anyway makes this one
        // harmless reorder: the batch row limit is supplied per request by
        // the writer, so the daemon cannot predict boundaries and firing is
        // the safe side of unknowable.
        //
        // `record.op`, not `expanded_op`: turn-summary expansion only
        // rewrites summary_json, so table, key, put-vs-delete and session_id
        // are identical either way, and this pass skips a clone plus a JSON
        // parse per compacted turn on every drain.
        let mut pending_last_is_put: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut reorder_sessions: Vec<String> = Vec::new();
        let mut reorder_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for record in self
            .records
            .iter()
            .filter(|row| row.seq > self.ack.through_seq)
        {
            let op = &record.op;
            if op.table() == "session" {
                if let Some(id) = op.key().get("id").and_then(Value::as_str) {
                    pending_last_is_put.insert(id.to_string(), op.value().is_some());
                }
                continue;
            }
            let Some(session_id) = session_owned_child_session(op) else {
                continue;
            };
            let covered = match pending_last_is_put.get(session_id) {
                Some(is_put) => *is_put,
                // no pending session op precedes the child: covered only if
                // the edge still stores the session row.
                None => {
                    if let Some(is_put) = last_acked_put.get(session_id) {
                        *is_put
                    } else {
                        self.checkpoint_holds_session(session_id)
                    }
                }
            };
            if covered {
                continue;
            }
            let rescued_after = pending_put_max
                .get(session_id)
                .is_some_and(|max| *max > record.seq);
            if rescued_after && reorder_seen.insert(session_id.to_string()) {
                reorder_sessions.push(session_id.to_string());
            }
        }
        let keep = |op: &CloudRowOp| {
            // the roster owns itself through machine_id, even if its session
            // copy differs or is absent. it does not need a live parent.
            if op.table() == "session_roster" {
                return op
                    .key()
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !unowned_rosters.contains(id));
            }
            let session = match op.table() {
                "session" => op.key().get("id").and_then(Value::as_str),
                _ => session_owned_child_session(op),
            };
            let Some(id) = session else {
                return true;
            };
            if unowned.contains(id) {
                return false;
            }
            if op.table() == "session" {
                return true;
            }
            !(retired.contains(id) && op.value().is_some())
        };
        // `retired` holds every session whose retained history ends in a
        // delete, pending children or not, so it is non-empty after any session
        // delete. the retain below backs up and rewrites the whole log and opens
        // a sequence epoch, so run it only when it drops or re-sorts something.
        let drops_any = self
            .records
            .iter()
            .filter(|row| row.seq > self.ack.through_seq)
            .any(|row| {
                // a foreign put a later owned put supersedes passes `keep`, yet
                // the edge refuses the batch carrying it: the coalescing retain
                // must still run.
                !keep(&row.op)
                    || (matches!(row.op.table(), "session" | "session_roster")
                        && row
                            .op
                            .value()
                            .and_then(|value| value.get("machine_id"))
                            .and_then(Value::as_str)
                            .is_some_and(|machine_id| machine_id != self.source_id))
            });
        if !drops_any && reorder_sessions.is_empty() {
            return Ok(0);
        }
        if !reorder_sessions.is_empty() {
            const MAX_NAMED_SESSIONS: usize = 8;
            let shown = reorder_sessions.len().min(MAX_NAMED_SESSIONS);
            let mut named = reorder_sessions[..shown].join(", ");
            if reorder_sessions.len() > MAX_NAMED_SESSIONS {
                named.push_str(&format!(
                    " (and {} more)",
                    reorder_sessions.len() - MAX_NAMED_SESSIONS
                ));
            }
            tracing::warn!(
                "cloud outbox: re-sorting pending queue so session puts precede child inserts \
                 for {named}; the edge no longer holds those session rows"
            );
        }
        let outcome = self.retain_pending(keep)?;
        tracing::warn!(
            "cloud outbox: dropped {} pending row(s) not publishable by {}; \
             kept {} in sequence epoch {}",
            outcome.dropped,
            self.source_id,
            outcome.kept,
            outcome.epoch
        );
        Ok(outcome.dropped)
    }

    /// apply the same direct ownership proof to sessions and rosters. retained
    /// puts and the acknowledged checkpoint preserve legitimate move deletes.
    fn unowned_pending_session_rows(&self, table: &str) -> std::collections::HashSet<String> {
        let mut owners = std::collections::HashMap::new();
        for record in self.records.iter() {
            let op = &record.op;
            if op.table() != table {
                continue;
            }
            if let Some(id) = op.key().get("id").and_then(Value::as_str)
                && let Some(machine_id) = op
                    .value()
                    .and_then(|v| v.get("machine_id"))
                    .and_then(Value::as_str)
            {
                owners.insert(id.to_string(), machine_id.to_string());
            }
        }

        // the latest pending op per identity decides, matching the coalescing
        // in `retain_pending`: a later owned put corrects an earlier foreign one.
        let mut unowned = std::collections::HashSet::new();
        for record in self
            .records
            .iter()
            .filter(|row| row.seq > self.ack.through_seq)
        {
            let op = &record.op;
            if op.table() != table {
                continue;
            }
            let Some(id) = op.key().get("id").and_then(Value::as_str) else {
                continue;
            };
            let is_unowned = if let Some(machine_id) = op
                .value()
                .and_then(|value| value.get("machine_id"))
                .and_then(Value::as_str)
            {
                machine_id != self.source_id
            } else {
                // a row the edge acknowledged from this source is this
                // source's to delete, whatever the id prefix says: a failed
                // move's target hands back the row its import published.
                match owners.get(id).map(String::as_str).or_else(|| {
                    self.checkpoint_session_row(table, id)
                        .and_then(|value| value.get("machine_id"))
                        .and_then(Value::as_str)
                }) {
                    Some(owner) => owner != self.source_id,
                    None => !crate::session::is_session_owned_by_machine(id, &self.source_id),
                }
            };
            if is_unowned {
                unowned.insert(id.to_string());
            } else {
                unowned.remove(id);
            }
        }
        unowned
    }

    /// Drop the pending rows the edge just refused for ownership, and nothing
    /// else. The edge names the sessions it still holds under another source;
    /// every pending row that proves ownership through one of them — its
    /// session and roster puts and deletes, its timeline puts, and its timeline deletes
    /// resolved through the projection — is unpublishable by this source, and
    /// keeping any one of them serves the same refused batch forever.
    ///
    /// A report that matches nothing pending drops nothing and, unlike the
    /// other retains, opens no new sequence epoch: a stale or duplicate
    /// report must not churn the edge cursor.
    pub fn drop_refused_sessions(
        &mut self,
        source_id: &str,
        session_ids: &[String],
    ) -> Result<usize> {
        if source_id != self.source_id {
            bail!(
                "refused sessions name source {source_id}, this outbox publishes as {}",
                self.source_id
            );
        }
        let refused: std::collections::HashSet<&str> =
            session_ids.iter().map(String::as_str).collect();
        if refused.is_empty() {
            return Ok(0);
        }
        // a pending delete has already erased its value from the current
        // projection. resolve its session from the acknowledged checkpoint
        // and the last put in the retained log instead.
        let pending_child_deletes: std::collections::HashSet<String> = self
            .records
            .iter()
            .filter(|record| record.seq > self.ack.through_seq)
            .filter(|record| {
                record.op.value().is_none()
                    && matches!(
                        record.op.table(),
                        "message" | "transcript_part" | "turn" | "summary_chunk"
                    )
            })
            .filter_map(|record| record.op.identity().ok())
            .collect();
        let mut delete_owners: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for identity in &pending_child_deletes {
            if let Some(owner) = self
                .checkpoint
                .projection
                .entries
                .get(identity)
                .and_then(|entry| entry.value.as_ref())
                .and_then(|value| value.get("session_id"))
                .and_then(Value::as_str)
            {
                delete_owners.insert(identity.clone(), owner.to_string());
            }
        }
        for record in &self.records {
            if let Some(session_id) = session_owned_child_session(&record.op)
                && let Ok(identity) = record.op.identity()
                && pending_child_deletes.contains(&identity)
            {
                delete_owners.insert(identity, session_id.to_string());
            }
        }
        let refused_delete_identities: std::collections::HashSet<String> = delete_owners
            .into_iter()
            .filter(|(_, session_id)| refused.contains(session_id.as_str()))
            .map(|(identity, _)| identity)
            .collect();
        let belongs_to_refused = |op: &CloudRowOp| -> bool {
            if matches!(op.table(), "session" | "session_roster") {
                return op
                    .key()
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| refused.contains(id));
            }
            if let Some(session_id) = session_owned_child_session(op) {
                return refused.contains(session_id);
            }
            op.identity()
                .is_ok_and(|identity| refused_delete_identities.contains(&identity))
        };
        let hits = self
            .records
            .iter()
            .filter(|record| record.seq > self.ack.through_seq)
            .any(|record| belongs_to_refused(&record.op));
        if !hits {
            tracing::warn!(
                "cloud outbox: the edge refused sessions {} but none are pending; nothing dropped",
                refused.into_iter().collect::<Vec<_>>().join(", "),
            );
            return Ok(0);
        }
        let outcome = self.retain_pending(|op| !belongs_to_refused(op))?;
        tracing::warn!(
            "cloud outbox: dropped {} pending row(s) for session(s) the edge refused for ownership; \
             kept {} in sequence epoch {}",
            outcome.dropped,
            outcome.kept,
            outcome.epoch
        );
        Ok(outcome.dropped)
    }

    /// Whether the compaction-durable checkpoint still holds a session row.
    ///
    /// Compaction folds acknowledged records into the checkpoint with deletes
    /// removing the entry and puts keeping it, so a valued entry means the
    /// last compacted op was a put and the edge stores the row. Absent means
    /// the last compacted op was a delete — or the session was never
    /// published — and the edge holds nothing either way. Callers prefer
    /// retained acknowledged records where they survive; this answers for the
    /// compacted past they no longer cover.
    fn checkpoint_holds_session(&self, session_id: &str) -> bool {
        self.checkpoint_session(session_id).is_some()
    }

    /// The session row the edge acknowledged from this source, if it still
    /// holds one.
    fn checkpoint_session(&self, session_id: &str) -> Option<&CloudValue> {
        self.checkpoint_session_row("session", session_id)
    }

    fn checkpoint_session_row(&self, table: &str, session_id: &str) -> Option<&CloudValue> {
        // reuse the one identity formatter rather than hand-rolling
        // `session:{"id":...}`: if the session key ever becomes composite,
        // this keeps matching instead of silently missing every session.
        let key = CloudKey::from([("id".to_string(), Value::String(session_id.to_string()))]);
        let identity = CloudRowOp::del(table, key)
            .and_then(|op| op.identity())
            .ok()?;
        self.checkpoint
            .projection
            .entries
            .get(&identity)?
            .value
            .as_deref()
    }

    /// append a changed logical row exactly once per observed projection. the
    /// projection index is rebuilt from the fsynced JSONL on restart, so a
    /// crash between the append and the next open cannot duplicate the row.
    pub fn append(&mut self, op: CloudRowOp) -> Result<Option<u64>> {
        Ok(self.append_batch(vec![op])?.into_iter().next())
    }

    fn prepare_record(
        &self,
        seq: u64,
        op: CloudRowOp,
        op_checksum: String,
    ) -> Result<(ProjectionEntry, StoredRecord)> {
        if seq > JS_MAX_SAFE_SEQUENCE {
            bail!("cloud outbox exhausted the JavaScript-safe sequence range");
        }
        let candidate = self.batch_from_rows(vec![CloudBatchRow {
            seq,
            op: op.clone(),
        }]);
        let candidate_bytes = serde_json::to_vec(&candidate)?.len();
        if candidate_bytes > CLOUD_BATCH_PLAINTEXT_MAX_BYTES {
            bail!(
                "cloud row {} is {candidate_bytes} bytes in its batch envelope, past the \
                 {CLOUD_BATCH_PLAINTEXT_MAX_BYTES} byte plaintext limit",
                op.table()
            );
        }
        let checksum = checksum_json(&UnsignedRecord {
            version: OUTBOX_RECORD_VERSION,
            seq,
            op: &op,
        })?;
        let projected = ProjectionEntry {
            checksum: op_checksum.clone(),
            key: op.key().clone(),
            value: compact_projection_value(op.table(), op.value()),
        };
        let mut record = StoredRecord {
            version: OUTBOX_RECORD_VERSION,
            seq,
            op,
            checksum,
            encoded_len: 0,
            op_checksum: Some(op_checksum),
            turn_summary_compacted: false,
        };
        record.compact_turn_summary()?;
        Ok((projected, record))
    }

    /// Append a projection tick with one JSONL sync.
    ///
    /// Deduplication advances through the staged projection in input order, so
    /// repeated identities in a batch have the same final state as individual
    /// appends. The JSONL is durable before in-memory state moves.
    ///
    /// the fsynced JSONL is the only projection authority. `open` rebuilds the
    /// in-memory index from its checkpoint and records, so an additional
    /// projection metadata write bought no durability. It cost a full
    /// re-serialization of the entire projection per appended row, which is
    /// O(total state) work to record one row: with a 20 MB projection and a
    /// backlog draining at ~430 rows/min it held a core at 100%.
    pub fn append_batch(&mut self, ops: Vec<CloudRowOp>) -> Result<Vec<u64>> {
        // stage only identities changed by this input. Looking in the overlay
        // first preserves ordered dedupe when one batch names the same row more
        // than once, without copying every unrelated projected row.
        let mut staged = BTreeMap::new();
        let mut records = Vec::new();
        let mut seq = self
            .records
            .last()
            .map(|row| row.seq + 1)
            .unwrap_or(self.checkpoint.through_seq + 1);

        // the one fence every session writer ends at. a writer that checked
        // its session before a release or finalize landed is refused here,
        // under the append lock, instead of queueing a put the edge would
        // refuse against the other machine's row. nothing is written for a
        // refused batch.
        let mut checked = std::collections::HashMap::new();
        for op in &ops {
            if let Some(id) = session_put_owner(op)
                && *checked
                    .entry(id)
                    .or_insert_with(|| crate::session_move::cloud_publish_withheld(id))
            {
                bail!(
                    "cloud {} put for session `{id}` refused: its move or retirement withholds it",
                    op.table()
                );
            }
        }

        for op in ops {
            if op.version() != CLOUD_ROW_VERSION {
                bail!("unsupported cloud row version {}", op.version());
            }
            refuse_oversized_value(&op)?;
            let identity = op.identity()?;
            let op_checksum = checksum_json(&op)?;
            if staged
                .get(&identity)
                .or_else(|| self.projection.entries.get(&identity))
                .is_some_and(|entry| entry.checksum == op_checksum)
            {
                continue;
            }
            let (projected, record) = self.prepare_record(seq, op, op_checksum)?;
            records.push(record);
            staged.insert(identity, projected);
            seq += 1;
        }

        if records.is_empty() {
            return Ok(Vec::new());
        }
        append_records(&self.outbox_path, &mut records)?;
        let appended = records.iter().map(|record| record.seq).collect();
        self.records.extend(records);
        for (identity, entry) in staged {
            self.projection.entries.insert(identity, entry);
        }
        Ok(appended)
    }

    pub fn reconcile_table(&mut self, table: &str, keep: &[String]) -> Result<Vec<u64>> {
        let keep: std::collections::HashSet<&str> = keep.iter().map(String::as_str).collect();
        let stale: Vec<CloudKey> = self
            .projection
            .entries
            .iter()
            .filter(|(identity, entry)| {
                identity.starts_with(&format!("{table}:"))
                    && entry.value.is_some()
                    && entry
                        .key
                        .values()
                        .next()
                        .and_then(Value::as_str)
                        .is_some_and(|id| !keep.contains(id))
            })
            .map(|(_, entry)| entry.key.clone())
            .collect();
        self.append_batch(
            stale
                .into_iter()
                .map(|key| CloudRowOp::del(table, key))
                .collect::<Result<Vec<_>>>()?,
        )
    }

    pub fn patch_row(
        &mut self,
        table: &str,
        key: CloudKey,
        patch: CloudValue,
    ) -> Result<Option<CloudValue>> {
        let identity = CloudRowOp::del(table, key.clone())?.identity()?;
        let Some(mut value) = self
            .projection
            .entries
            .get(&identity)
            .and_then(|entry| entry.value.as_deref().cloned())
        else {
            return Ok(None);
        };
        value.extend(patch);
        let primary_key: Vec<&str> = key.keys().map(String::as_str).collect();
        self.append(CloudRowOp::put(table, &primary_key, value.clone())?)?;
        Ok(Some(value))
    }

    pub fn reconcile_partition(
        &mut self,
        table: &str,
        partition_column: &str,
        partition_value: &str,
        keep: &[String],
    ) -> Result<Vec<u64>> {
        let keep: std::collections::HashSet<&str> = keep.iter().map(String::as_str).collect();
        let stale: Vec<CloudKey> = self
            .projection
            .entries
            .iter()
            .filter(|(identity, entry)| {
                identity.starts_with(&format!("{table}:"))
                    && entry.value.as_ref().is_some_and(|value| {
                        value.get(partition_column).and_then(Value::as_str) == Some(partition_value)
                            && entry
                                .key
                                .values()
                                .next()
                                .and_then(Value::as_str)
                                .is_some_and(|id| !keep.contains(id))
                    })
            })
            .map(|(_, entry)| entry.key.clone())
            .collect();
        self.append_batch(
            stale
                .into_iter()
                .map(|key| CloudRowOp::del(table, key))
                .collect::<Result<Vec<_>>>()?,
        )
    }

    pub fn reconcile_sessions(
        &mut self,
        self_machine: &str,
        keep_machines: &[String],
        live_ids: &[String],
        now_ms: u64,
    ) -> Result<()> {
        let keep_machines: std::collections::HashSet<&str> =
            keep_machines.iter().map(String::as_str).collect();
        let live_ids: std::collections::HashSet<&str> =
            live_ids.iter().map(String::as_str).collect();
        let session_values: Vec<(CloudKey, Arc<CloudValue>)> = self
            .projection
            .entries
            .iter()
            .filter(|(identity, entry)| identity.starts_with("session:") && entry.value.is_some())
            .filter_map(|(_, entry)| Some((entry.key.clone(), entry.value.clone()?)))
            .collect();
        let stale_session_ids: std::collections::HashSet<String> = session_values
            .iter()
            .filter_map(|(key, value)| {
                let machine = value.get("machine_id").and_then(Value::as_str)?;
                (machine == self_machine && !keep_machines.contains(machine))
                    .then(|| key.values().next()?.as_str().map(str::to_string))
                    .flatten()
            })
            .collect();
        for table in ["message", "summary_chunk"] {
            let stale_keys: Vec<CloudKey> = self
                .projection
                .entries
                .iter()
                .filter(|(identity, entry)| {
                    identity.starts_with(&format!("{table}:"))
                        && entry.value.as_ref().is_some_and(|value| {
                            value
                                .get("session_id")
                                .and_then(Value::as_str)
                                .is_some_and(|id| stale_session_ids.contains(id))
                        })
                })
                .map(|(_, entry)| entry.key.clone())
                .collect();
            for key in stale_keys {
                self.append(CloudRowOp::del(table, key)?)?;
            }
        }
        // roster rows key by the session id, so the same stale set drops them.
        // they move with their session or not at all: a roster row without its
        // session is undiscoverable, and the edge refuses neither half alone.
        let roster_values: std::collections::HashMap<String, (CloudKey, Arc<CloudValue>)> = self
            .projection
            .entries
            .iter()
            .filter(|(identity, entry)| {
                identity.starts_with("session_roster:") && entry.value.is_some()
            })
            .filter_map(|(_, entry)| {
                let id = entry.key.values().next()?.as_str()?.to_string();
                Some((id, (entry.key.clone(), entry.value.clone()?)))
            })
            .collect();
        for id in &stale_session_ids {
            if let Some((key, _)) = roster_values.get(id) {
                self.append(CloudRowOp::del("session_roster", key.clone())?)?;
            }
        }
        for (key, value) in session_values {
            let id = key
                .values()
                .next()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if stale_session_ids.contains(&id) {
                self.append(CloudRowOp::del("session", key)?)?;
                continue;
            }
            // a session mid-move keeps even its exited mark local: the edge
            // still holds the other side's row, so any write as this machine
            // is refused and wedges the writer.
            if value.get("machine_id").and_then(Value::as_str) == Some(self_machine)
                && (value.get("exited_at_ms").is_none_or(Value::is_null)
                    || value.get("live") != Some(&Value::Bool(false)))
                && !live_ids.contains(id.as_str())
                && !crate::session_move::cloud_publish_withheld(&id)
            {
                let mut patch = CloudValue::from([
                    ("state".into(), Value::String("exited".into())),
                    ("live".into(), Value::Bool(false)),
                ]);
                // repair old live flags without changing the recorded exit time.
                if value.get("exited_at_ms").is_none_or(Value::is_null) {
                    patch.insert("exited_at_ms".into(), Value::from(now_ms));
                    patch.insert("last_state_change_ms".into(), Value::from(now_ms));
                }
                self.patch_row("session", key, patch)?;
                // the roster follows its session's accepted authority: the
                // same mark, on its scalars and inside its blob. the exit
                // timestamp lives in the metadata, repaired under the same
                // rule, so the two rows agree on when the session ended.
                if let Some((roster_key, roster_value)) = roster_values.get(&id)
                    && roster_value.get("machine_id").and_then(Value::as_str) == Some(self_machine)
                {
                    // repair rule matches the session mark: a missing exit
                    // timestamp is stamped now, a recorded one is preserved.
                    let repaired_exit = roster_value
                        .get("metadata")
                        .and_then(|metadata| metadata.get("exited_at_ms"))
                        .is_none_or(Value::is_null);
                    let mut roster_metadata =
                        roster_value.get("metadata").cloned().unwrap_or(Value::Null);
                    if let Some(object) = roster_metadata.as_object_mut() {
                        object.insert("state".into(), Value::String("exited".into()));
                        object.insert("live".into(), Value::Bool(false));
                        if repaired_exit {
                            object.insert("exited_at_ms".into(), Value::from(now_ms));
                            object.insert("last_state_change_ms".into(), Value::from(now_ms));
                        }
                    }
                    let mut roster_patch =
                        CloudValue::from([("state".into(), Value::String("exited".into()))]);
                    if repaired_exit {
                        roster_patch.insert("last_state_change_ms".into(), Value::from(now_ms));
                    }
                    roster_patch.insert("metadata".into(), roster_metadata);
                    self.patch_row("session_roster", roster_key.clone(), roster_patch)?;
                }
            }
        }
        Ok(())
    }

    /// Delete the timeline of sessions that exited before `cutoff_ms`, and the
    /// session row itself, with every child row, for sessions that exited
    /// before `session_cutoff_ms`. Children go first, as in
    /// [`Self::reconcile_sessions`], so no child is ever left without its
    /// session.
    pub fn prune_exited_history(
        &mut self,
        cutoff_ms: u64,
        session_cutoff_ms: u64,
        keep_session_ids: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut exited = std::collections::HashSet::new();
        let mut expired = Vec::new();
        for (identity, entry) in &self.projection.entries {
            if !identity.starts_with("session:") {
                continue;
            }
            let Some(exited_at) = entry
                .value
                .as_ref()
                .and_then(|value| value.get("exited_at_ms")?.as_u64())
            else {
                continue;
            };
            let Some(id) = entry.key.values().next().and_then(Value::as_str) else {
                continue;
            };
            // a session mid-move is pruned from neither its timeline nor
            // itself: a delete the edge refuses wedges the writer exactly
            // like a refused put. kept sessions (parked agents' latest) stay
            // readable past the window, timelines included.
            if keep_session_ids.contains(id) {
                continue;
            }
            if exited_at < cutoff_ms && !crate::session_move::cloud_publish_withheld(id) {
                exited.insert(id.to_string());
            }
            if exited_at < session_cutoff_ms && !crate::session_move::cloud_publish_withheld(id) {
                expired.push((id.to_string(), entry.key.clone()));
            }
        }
        let expired_ids: std::collections::HashSet<&str> =
            expired.iter().map(|(id, _)| id.as_str()).collect();
        let mut deletions = Vec::new();
        for table in ["message", "summary_chunk", "turn", "transcript_part"] {
            let timeline = matches!(table, "message" | "summary_chunk");
            let stale: Vec<CloudKey> = self
                .projection
                .entries
                .iter()
                .filter(|(identity, entry)| {
                    identity.starts_with(&format!("{table}:"))
                        && entry.value.as_ref().is_some_and(|value| {
                            value
                                .get("session_id")
                                .and_then(Value::as_str)
                                .is_some_and(|id| {
                                    expired_ids.contains(id) || (timeline && exited.contains(id))
                                })
                        })
                })
                .map(|(_, entry)| entry.key.clone())
                .collect();
            for key in stale {
                deletions.push(CloudRowOp::del(table, key)?);
            }
        }
        for (_, key) in &expired {
            deletions.push(CloudRowOp::del("session", key.clone())?);
        }
        // the roster retires with its session: same expired set, same batch,
        // so the edge never holds a roster row for a session it dropped.
        let expired_roster_keys: Vec<CloudKey> = self
            .projection
            .entries
            .iter()
            .filter(|(identity, entry)| {
                identity.starts_with("session_roster:")
                    && entry.value.is_some()
                    && entry
                        .key
                        .values()
                        .next()
                        .and_then(Value::as_str)
                        .is_some_and(|id| expired_ids.contains(id))
            })
            .map(|(_, entry)| entry.key.clone())
            .collect();
        for key in expired_roster_keys {
            deletions.push(CloudRowOp::del("session_roster", key)?);
        }
        self.append_batch(deletions)?;
        Ok(())
    }

    pub fn batch(&self, after: u64, limit: usize) -> Result<CloudRowBatch> {
        if after != self.ack.through_seq {
            bail!(
                "cloud batch cursor mismatch: daemon acked {}, writer requested {after}",
                self.ack.through_seq
            );
        }
        if limit == 0 || limit > 1_000 {
            bail!("cloud batch limit must be between 1 and 1000");
        }
        let empty_bytes = serde_json::to_vec(&self.batch_from_rows(Vec::new()))?.len();
        let after_digits = decimal_digits(after);
        let mut rows = Vec::new();
        let mut row_bytes = 0;
        for record in self
            .records
            .iter()
            .filter(|row| row.seq > after)
            .take(limit.min(CLOUD_BATCH_MAX_ROWS))
        {
            let row = CloudBatchRow {
                seq: record.seq,
                op: record.expanded_op()?.into_owned(),
            };
            let encoded = serde_json::to_vec(&row)?.len();
            let first_seq = rows
                .first()
                .map(|row: &CloudBatchRow| row.seq)
                .unwrap_or(row.seq);
            let candidate_bytes = empty_bytes
                + row_bytes
                + encoded
                + usize::from(!rows.is_empty())
                + decimal_digits(first_seq)
                + decimal_digits(row.seq)
                - 2 * after_digits;
            if candidate_bytes > CLOUD_BATCH_PLAINTEXT_MAX_BYTES {
                if rows.is_empty() {
                    bail!(
                        "cloud outbox row {} cannot fit the {} byte plaintext batch limit",
                        row.seq,
                        CLOUD_BATCH_PLAINTEXT_MAX_BYTES
                    );
                }
                break;
            }
            row_bytes += encoded + usize::from(!rows.is_empty());
            rows.push(row);
        }
        Ok(self.batch_from_rows(rows))
    }

    /// Which generation of this source's sequence numbering the log is on.
    ///
    /// A sequence number only identifies content within one epoch. Every path
    /// that rewinds numbering — discarding the pending queue, or the legacy ack
    /// migration — must bump this through [`CloudOutbox::rewind_sequence_epoch`],
    /// because the edge dedupes by sequence and cannot otherwise tell content it
    /// has already applied from different content reusing those numbers. It
    /// answered the second case as "already seen, success" and dropped it, which
    /// is how a healthy-looking fleet went dark for a day.
    /// Start a new generation of sequence numbering, because the old one is
    /// about to be reused for different content.
    ///
    /// Persisted BEFORE the rewind it authorizes, so a crash in between leaves
    /// an epoch the edge has not seen rather than reused numbers it cannot
    /// distinguish. A spare epoch costs one cursor reset; a reused one costs
    /// silent history loss.
    /// Drop everything that belonged to the previous numbering generation:
    /// the memory of what was shipped, AND the queue still numbered for it.
    ///
    /// Clearing only the memory is what took the fleet down. A machine that ran
    /// through a silent window has session rows that were enqueued,
    /// "acknowledged" by an edge that stored nothing, and compacted away, while
    /// the message rows for those sessions stayed queued. Carry that queue into
    /// a new generation and the edge is handed message rows whose owning
    /// session it has never seen and which no longer exist anywhere, so
    /// `assertRowsOwned` refuses every batch and the writer crash-loops until
    /// its budget trips. Two machines reached that state.
    ///
    /// Those orphaned rows are DELIBERATELY dropped and this is not data loss.
    /// Their sessions exited longer ago than `EXITED_HISTORY_RETENTION_MS`, so
    /// nothing re-projects the session rows that would authorise them, and the
    /// edge could never have accepted them under any epoch. Restoring them is
    /// not a fix, it is a re-break -- do not "repair" this by keeping the queue.
    ///
    /// What replaces them is a re-projection from durable state, which the
    /// reconcile tick performs for live sessions, newest first, upserting each
    /// session row before mirroring its messages so ownership always resolves.
    fn drop_previous_generation(&mut self) -> Result<usize> {
        let through_seq = self.ack.through_seq;
        let discarded = self
            .records
            .iter()
            .filter(|record| record.seq > through_seq)
            .count();
        let checkpoint =
            StoredCheckpoint::from_projection(through_seq, ProjectionState::default())?;
        write_compacted_outbox(&self.outbox_path, &checkpoint, &[])?;
        self.checkpoint = checkpoint;
        self.records = Vec::new();
        self.projection = projection_from_checkpoint(&self.checkpoint, &self.records)?;
        Ok(discarded)
    }

    fn open_sequence_epoch(&mut self) -> Result<u64> {
        // A rewind restarts the edge's cursor for this machine, so anything a
        // caller remembers having already published is no longer true. Bump the
        // generation before the epoch changes so a suppressor keyed on it
        // republishes rather than skipping rows the edge no longer holds.
        SEQUENCE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
        let floor = self
            .ack
            .sequence_epoch
            .max(read_epoch_floor(&self.epoch_floor_path));
        self.ack.sequence_epoch = stamp_sequence_epoch(floor);
        write_epoch_floor(&self.epoch_floor_path, self.ack.sequence_epoch)?;
        write_atomic_json(&self.ack_path, &self.ack)?;
        Ok(self.ack.sequence_epoch)
    }

    pub fn rewind_sequence_epoch(&mut self) -> Result<u64> {
        let epoch = self.open_sequence_epoch()?;
        self.last_discarded = self.drop_previous_generation()?;
        Ok(epoch)
    }

    /// The last sequence the log holds, acknowledged or not.
    ///
    /// `head_seq() - ack.through_seq` is the pending depth, which is what tells
    /// a drain loop whether it is recovering a backlog or merely idling. The
    /// writer cannot infer that from a batch: a short batch means "no more
    /// rows" and "the byte cap cut this one short" equally.
    pub fn head_seq(&self) -> u64 {
        self.records
            .last()
            .map(|row| row.seq)
            .unwrap_or(self.checkpoint.through_seq)
    }

    fn batch_from_rows(&self, rows: Vec<CloudBatchRow>) -> CloudRowBatch {
        let after = self.ack.through_seq;
        let from_seq = rows.first().map(|row| row.seq).unwrap_or(after);
        let through_seq = rows.last().map(|row| row.seq).unwrap_or(after);
        CloudRowBatch {
            version: 1,
            network_id: self.config.network_id.clone(),
            schema_id: self.config.schema_id.clone(),
            codec_id: self.config.codec_id.clone(),
            source_id: self.source_id.clone(),
            acked_seq: self.ack.through_seq,
            from_seq,
            through_seq,
            sequence_epoch: self.ack.sequence_epoch,
            rows,
        }
    }

    pub fn acknowledge(
        &mut self,
        source_id: &str,
        through_seq: u64,
        sequence_epoch: u64,
    ) -> Result<CloudAck> {
        if source_id != self.source_id {
            bail!("cloud acknowledgement source identity mismatch");
        }
        // An acknowledgement is only meaningful for the numbering it was issued
        // under. A rotation between the batch and its acknowledgement makes this
        // stale, and applying it would advance the cursor over rows that were
        // never sent under the current epoch.
        if sequence_epoch != self.ack.sequence_epoch {
            bail!(
                "cloud acknowledgement is for sequence epoch {sequence_epoch}, but this source \
                 is on epoch {}",
                self.ack.sequence_epoch
            );
        }
        if through_seq < self.ack.through_seq {
            bail!("cloud acknowledgement moved backwards");
        }
        let last_seq = self.head_seq();
        if through_seq > last_seq {
            bail!("cloud acknowledgement is ahead of the durable outbox");
        }
        if through_seq > self.ack.through_seq
            && through_seq != self.checkpoint.through_seq
            && !self.records.iter().any(|row| row.seq == through_seq)
        {
            bail!("cloud acknowledgement is not an outbox record boundary");
        }
        if through_seq != self.ack.through_seq {
            let next = AckState {
                through_seq,
                ..self.ack.clone()
            };
            write_atomic_json(&self.ack_path, &next)?;
            self.ack = next;
            self.compact_acknowledged_if_due();
        }
        Ok(CloudAck {
            version: ACK_VERSION,
            source_id: self.source_id.clone(),
            through_seq: self.ack.through_seq,
            sequence_epoch: self.ack.sequence_epoch,
        })
    }

    /// Move the cursor BACK to a sequence the edge reports it actually holds,
    /// so the rows between there and the local cursor ship again.
    ///
    /// The edge is authoritative for what it durably kept, and it can hold less
    /// than it acknowledged: `acknowledge` above advances this cursor on the
    /// strength of a mutation result, and nothing afterwards re-reads the edge
    /// to confirm the write survived. When it does not, the two cursors part
    /// and every later batch is refused as a gap, because the edge only accepts
    /// a batch starting at its own cursor + 1.
    ///
    /// Recovering that by rotating the sequence epoch works but is lossy: the
    /// rotation discards the whole pending queue to restart numbering, and on
    /// 2026-08-14 that queue held about 60,000 rows. Rewinding instead re-sends
    /// exactly the disputed range, whose rows are unchanged content under
    /// unchanged sequence numbers, so the edge applies them as it would have
    /// the first time.
    ///
    /// Refused unless the rows are all still here to send. Below the checkpoint
    /// they have been compacted away, and pretending to rewind there would
    /// advance the cursor over content the edge never receives — the silent
    /// drop this whole mechanism exists to prevent. A caller that hits that
    /// refusal still has `rotate-sequence-epoch`.
    pub fn rewind_acknowledgement(
        &mut self,
        source_id: &str,
        through_seq: u64,
        sequence_epoch: u64,
    ) -> Result<CloudAck> {
        if source_id != self.source_id {
            bail!("cloud acknowledgement source identity mismatch");
        }
        if sequence_epoch != self.ack.sequence_epoch {
            bail!(
                "cloud rewind is for sequence epoch {sequence_epoch}, but this source is on \
                 epoch {}",
                self.ack.sequence_epoch
            );
        }
        if through_seq > self.ack.through_seq {
            bail!(
                "cloud rewind to {through_seq} is ahead of the acknowledged cursor {}; use an \
                 acknowledgement to move forward",
                self.ack.through_seq
            );
        }
        if through_seq < self.checkpoint.through_seq {
            bail!(
                "cloud rewind to {through_seq} is below the durable checkpoint {}; those records \
                 are compacted and can no longer be sent",
                self.checkpoint.through_seq
            );
        }
        if through_seq != self.checkpoint.through_seq
            && !self.records.iter().any(|row| row.seq == through_seq)
        {
            bail!("cloud rewind target {through_seq} is not an outbox record boundary");
        }
        if through_seq != self.ack.through_seq {
            let next = AckState {
                through_seq,
                ..self.ack.clone()
            };
            write_atomic_json(&self.ack_path, &next)?;
            self.ack = next;
        }
        Ok(CloudAck {
            version: ACK_VERSION,
            source_id: self.source_id.clone(),
            through_seq: self.ack.through_seq,
            sequence_epoch: self.ack.sequence_epoch,
        })
    }

    pub fn acked_seq(&self) -> u64 {
        self.ack.through_seq
    }

    fn compact_acknowledged_if_due(&mut self) {
        let acknowledged = self
            .records
            .partition_point(|record| record.seq <= self.ack.through_seq);
        let acknowledged_bytes = self.records[..acknowledged]
            .iter()
            .fold(0_u64, |total, record| {
                total.saturating_add(record.encoded_len)
            });
        if acknowledged < OUTBOX_COMPACTION_RECORDS && acknowledged_bytes < OUTBOX_COMPACTION_BYTES
        {
            return;
        }
        let force = acknowledged >= OUTBOX_COMPACTION_FORCE_RECORDS
            || acknowledged_bytes >= OUTBOX_COMPACTION_FORCE_BYTES;
        if !force {
            let outbox_bytes = match fs::metadata(&self.outbox_path) {
                Ok(metadata) => metadata.len(),
                Err(error) => {
                    tracing::warn!(
                        "cloud outbox compaction deferred: read {} size: {error}",
                        self.outbox_path.display()
                    );
                    return;
                }
            };
            let rewrite_bytes = outbox_bytes.saturating_sub(acknowledged_bytes);
            if acknowledged_bytes < rewrite_bytes {
                return;
            }
        }
        if let Err(error) = self.compact_acknowledged() {
            // the acknowledgement is already durable. a failed atomic
            // compaction leaves the prior JSONL intact and must not make the
            // sidecar retry from a cursor the daemon has advanced. open calls
            // this gate too, so a restart retries a due compaction.
            tracing::warn!("cloud outbox compaction deferred: {error:#}");
        }
    }

    /// Discard every unacknowledged record and rewind the projection to the
    /// state the edge actually holds, so the next rebuild re-projects current
    /// state from scratch.
    ///
    /// This is a recovery path for a log whose PENDING region cannot ship and
    /// cannot be repaired in place — rows ordered so the edge refuses them, for
    /// instance, where the only fix is to stop replaying that history and
    /// project current state again.
    ///
    /// Two properties make it safe, and both must hold or this loses data
    /// silently:
    ///
    /// * The projection is rewound with the records, not left alone.
    ///   `append_batch` skips an append whose identity already carries the same
    ///   checksum in `projection.entries`, so dropping records while keeping
    ///   the projection makes a rebuild re-emit NOTHING and the dropped content
    ///   is gone with no error.
    /// * Only records ABOVE the acknowledged cursor are dropped, and the
    ///   checkpoint stays at that cursor. The edge treats a sequence as the
    ///   durable identity of content, so the rows appended afterwards start at
    ///   `ack + 1` — exactly where the edge expects them — carrying content it
    ///   has never seen under those numbers.
    ///
    /// The discarded rows are a projection of durable local state, not the only
    /// copy: `sync::bootstrap::rebuild` re-enumerates every durable session and
    /// its event log. The cost is the cloud mirror missing anything that is
    /// never written again.
    /// Remove pending records this source cannot publish, keeping every other
    /// queued row.
    ///
    /// `reset_pending` is the blunt version of this: it discards the whole
    /// unacknowledged tail, which also throws away timeline history for
    /// sessions whose window has passed. This keeps that history and removes
    /// only what the edge is right to refuse.
    ///
    /// Renumbering is not optional, and it is why this opens an epoch. The
    /// edge requires a batch to be contiguous and to start exactly at its
    /// cursor + 1, so simply omitting a record leaves a gap that is refused as
    /// `cloud batch rows are not contiguous` before it is ever sent. A fresh
    /// epoch tells the edge these sequence numbers describe a new generation
    /// and makes it restart its cursor for this source.
    ///
    /// Every removal is logged with its identity. A row that vanishes without
    /// a record of what it was is indistinguishable from data loss.
    pub fn retain_pending(
        &mut self,
        keep: impl Fn(&CloudRowOp) -> bool,
    ) -> Result<RetainPendingOutcome> {
        let through_seq = self.ack.through_seq;
        let backup = backup_outbox(&self.outbox_path)?;
        // Opened before the rewrite for the same reason the reset does it: a
        // crash in between must spend an epoch rather than reuse numbers.
        let epoch = self.open_sequence_epoch()?;

        // Collapse superseded writes to the last op per identity, then drop the
        // unpublishable ones.
        //
        // Collapsing is content-preserving, not a sample. The edge applies a
        // put as an upsert, so its stored state after replaying every queued
        // write is exactly the last write per identity; the intermediate values
        // were never retained there and replaying them changes nothing. It
        // matters because the edge charges ONE SPEND UNIT PER ROW against a
        // 100,000/day budget, and this queue is 28 superseded writes per
        // identity: sending it verbatim spends 84% of a day's writes to reach
        // state that ~3% reproduces exactly, and exhausting that budget stalls
        // every cloud write, the phone's included, until midnight UTC.
        //
        // This is only sound because no producer emits a partial row any more.
        // While one did, an earlier put could carry a column a later put
        // omitted, and keeping only the last would have lost it.
        let mut last_by_identity: std::collections::HashMap<String, (u64, CloudRowOp)> =
            std::collections::HashMap::new();
        let mut unencodable = Vec::new();
        for record in self.records.iter().filter(|r| r.seq > through_seq) {
            match record.op.identity() {
                Ok(identity) => {
                    last_by_identity.insert(identity, (record.seq, record.op.clone()));
                }
                // An op whose identity will not serialize cannot be collapsed
                // safely, so it is kept as-is rather than silently discarded.
                Err(_) => unencodable.push((record.seq, record.op.clone())),
            }
        }
        let superseded = self.records.iter().filter(|r| r.seq > through_seq).count()
            - last_by_identity.len()
            - unencodable.len();

        let mut surviving: Vec<(u64, CloudRowOp)> =
            last_by_identity.into_values().chain(unencodable).collect();
        // A session row must not land in a later batch than rows that prove
        // their ownership through it: the edge resolves a session-owned row's
        // owner from the session rows in the SAME batch, falling back to what
        // it already stores. Ordering every session put first keeps that
        // resolvable no matter where the batch boundaries fall.
        surviving.sort_by_key(|(seq, op)| {
            let session_first = !(op.table() == "session" && op.value().is_some());
            (session_first, *seq)
        });

        let mut kept_ops = Vec::new();
        let mut dropped = 0usize;
        for (seq, op) in surviving {
            if keep(&op) {
                kept_ops.push(op);
                continue;
            }
            dropped += 1;
            tracing::warn!(
                "cloud outbox: dropping unpublishable pending record seq={seq} identity={}",
                op.identity().unwrap_or_else(|_| "<unencodable>".into())
            );
        }
        tracing::warn!(
            "cloud outbox: collapsed {superseded} superseded pending write(s) into the last \
             value for each identity"
        );

        // The checkpoint must describe state through the ACKNOWLEDGED cursor,
        // which is what the edge actually holds. `self.projection` also has
        // every pending record applied, so using it would claim the edge
        // already stores rows that have not been sent.
        let mut acknowledged = self.checkpoint.projection.clone();
        for record in self.records.iter().filter(|r| r.seq <= through_seq) {
            apply_projection_record(&mut acknowledged, record, false)?;
        }
        let checkpoint = StoredCheckpoint::from_projection(through_seq, acknowledged)?;
        let mut records = Vec::with_capacity(kept_ops.len());
        for (seq, op) in (through_seq + 1..).zip(kept_ops) {
            let op_checksum = checksum_json(&op)?;
            let (_, mut record) = self.prepare_record(seq, op, op_checksum)?;
            record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
            records.push(record);
        }
        write_compacted_outbox(&self.outbox_path, &checkpoint, &records)?;
        let kept = records.len();
        self.checkpoint = checkpoint;
        self.records = records;
        self.projection = projection_from_checkpoint(&self.checkpoint, &self.records)?;
        tracing::warn!(
            "cloud outbox: dropped {dropped} unpublishable pending record(s), kept {kept}, \
             opened sequence epoch {epoch}; the edge restarts its cursor for this source"
        );
        Ok(RetainPendingOutcome {
            dropped,
            kept,
            epoch,
            backup,
        })
    }

    pub fn reset_pending(&mut self) -> Result<ResetPendingOutcome> {
        let through_seq = self.ack.through_seq;
        // A sequence rewind has to forget the prior projection because an old
        // acknowledgement is not proof that the edge stored that row. Timeline
        // bodies are the exception we must remember long enough to remove:
        // current writers no longer publish them, so a rebuild cannot replace
        // the old rows with anything that would let reconciliation discover
        // them again. Queue their exact keys as deletes in the new generation
        // before the old projection is discarded.
        let retired_timeline_rows = self
            .projection
            .entries
            .iter()
            .filter_map(|(identity, entry)| {
                let table = if identity.starts_with("message:") {
                    "message"
                } else if identity.starts_with("turn:") {
                    "turn"
                } else {
                    return None;
                };
                Some((table, entry.key.clone()))
            })
            .collect::<Vec<_>>();
        // Preserve the exact prior log before anything rewrites it, so the
        // discard stays reversible after a crash.
        let backup = backup_outbox(&self.outbox_path)?;
        // Opening the epoch first is deliberate. If the process stops before
        // the atomic outbox rewrite, the reset marker remains and the next boot
        // spends another epoch rather than reusing sequence numbers.
        let epoch = self.open_sequence_epoch()?;
        let discarded = self
            .records
            .iter()
            .filter(|record| record.seq > through_seq)
            .count();
        let checkpoint =
            StoredCheckpoint::from_projection(through_seq, ProjectionState::default())?;
        let mut records = Vec::with_capacity(retired_timeline_rows.len());
        for (seq, (table, key)) in (through_seq + 1..).zip(retired_timeline_rows) {
            let op = CloudRowOp::del(table, key)?;
            let op_checksum = checksum_json(&op)?;
            let (_, mut record) = self.prepare_record(seq, op, op_checksum)?;
            // append_records normally fills this after serialization. The
            // reset installs the prepared records through one atomic rewrite,
            // so it records the same byte cost here for in-memory batching.
            record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
            records.push(record);
        }
        // Publish the empty baseline and every retirement together. There is
        // no crash window where the old identities have been forgotten but
        // only part of their delete set is durable.
        write_compacted_outbox(&self.outbox_path, &checkpoint, &records)?;
        let retired_timeline_rows = records.len();
        self.checkpoint = checkpoint;
        self.records = records;
        self.projection = projection_from_checkpoint(&self.checkpoint, &self.records)?;
        self.last_discarded = discarded;
        tracing::warn!(
            "cloud outbox: discarded {discarded} pending record(s) and opened sequence epoch \
             {epoch}; queued {retired_timeline_rows} timeline retirement delete(s); the edge \
             restarts its cursor for this source and the projection is rebuilt from durable state"
        );
        Ok(ResetPendingOutcome {
            discarded,
            through_seq,
            retired_timeline_rows,
            backup,
        })
    }

    fn compact_acknowledged(&mut self) -> Result<()> {
        let through_seq = self.ack.through_seq;
        if through_seq <= self.checkpoint.through_seq {
            return Ok(());
        }
        let mut projection = self.checkpoint.projection.clone();
        for record in self
            .records
            .iter()
            .filter(|record| record.seq <= through_seq)
        {
            apply_projection_record(&mut projection, record, false)?;
        }
        let checkpoint = StoredCheckpoint::from_projection(through_seq, projection)?;
        let retained: Vec<StoredRecord> = self
            .records
            .iter()
            .filter(|record| record.seq > through_seq)
            .cloned()
            .collect();
        write_compacted_outbox(&self.outbox_path, &checkpoint, &retained)?;
        self.checkpoint = checkpoint;
        self.records = retained;
        self.projection = projection_from_checkpoint(&self.checkpoint, &self.records)?;
        Ok(())
    }
}

fn projection_from_checkpoint(
    checkpoint: &StoredCheckpoint,
    records: &[StoredRecord],
) -> Result<ProjectionState> {
    let mut projection = checkpoint.projection.clone();
    for record in records {
        apply_projection_record(&mut projection, record, true)?;
    }
    Ok(projection)
}

fn apply_projection_record(
    projection: &mut ProjectionState,
    record: &StoredRecord,
    retain_delete: bool,
) -> Result<()> {
    let identity = record.op.identity()?;
    if record.op.value().is_none() && !retain_delete {
        projection.entries.remove(&identity);
    } else {
        projection.entries.insert(
            identity,
            ProjectionEntry {
                checksum: record.projection_checksum()?,
                key: record.op.key().clone(),
                value: compact_projection_value(record.op.table(), record.op.value()),
            },
        );
    }
    Ok(())
}

type SharedOutbox = Arc<Mutex<CloudOutbox>>;

/// What this process knows about one outbox identity.
///
/// [`CloudOutbox::open`] validates every record in the durable log, so on a
/// file the daemon cannot use, the failure is both deterministic and as
/// expensive as the log is large. Caching only success meant each periodic
/// projection re-read, re-parsed and re-hashed the entire file to reach the
/// same verdict, and a 15 MB outbox turned one bad record into a pegged core.
/// The verdict is latched instead, and re-evaluated by the next daemon start
/// once the durable state has actually been repaired.
enum OutboxSlot {
    Open(SharedOutbox),
    Unopenable(String),
}

static OUTBOXES: OnceLock<Mutex<HashMap<String, OutboxSlot>>> = OnceLock::new();

fn global_outboxes() -> &'static Mutex<HashMap<String, OutboxSlot>> {
    OUTBOXES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn config_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("TM_CLOUD_CONFIG") {
        return Ok(PathBuf::from(path));
    }
    Ok(crate::paths::state_dir()?.join(CONFIG_FILE))
}

pub(crate) fn disabled_config_path_at(config: &Path) -> Result<PathBuf> {
    let stem = config
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("cloud writer config name is not valid UTF-8")?;
    let name = match config.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if !extension.is_empty() => format!("{stem}.disabled.{extension}"),
        _ => format!("{stem}.disabled"),
    };
    Ok(config.with_file_name(name))
}

fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("cloud writer config has no parent")?;
    File::open(parent)
        .with_context(|| format!("open {}", parent.display()))?
        .sync_all()
        .with_context(|| format!("sync {}", parent.display()))
}

/// move the owner-only writer credentials out of the daemon's configured path.
///
/// a stopped writer must stay stopped after the daemon restarts. The credentials
/// remain intact so an explicit `tm app relay writer start` can restore them.
pub(crate) fn disable_config_at(config: &Path) -> Result<bool> {
    if !can_disable_config_at(config)? {
        return Ok(false);
    }
    let disabled = disabled_config_path_at(config)?;
    fs::hard_link(config, &disabled)
        .with_context(|| format!("disable cloud writer config {}", config.display()))?;
    fs::remove_file(config)
        .with_context(|| format!("finish disabling cloud writer config {}", config.display()))?;
    sync_parent(config)?;
    Ok(true)
}

/// verify that stopping can durably disable the configured writer first.
pub(crate) fn can_disable_config_at(config: &Path) -> Result<bool> {
    if CloudWriterConfig::load_at(config)?.is_none() {
        return Ok(false);
    }
    let disabled = disabled_config_path_at(config)?;
    if disabled.try_exists()? {
        bail!(
            "refusing to replace existing disabled cloud writer config {}",
            disabled.display()
        );
    }
    Ok(true)
}

/// restore credentials that a prior `tm app relay writer stop` retained locally.
pub(crate) fn restore_disabled_config_at(config: &Path) -> Result<bool> {
    if config.try_exists()? {
        return Ok(false);
    }
    let disabled = disabled_config_path_at(config)?;
    if CloudWriterConfig::load_at(&disabled)?.is_none() {
        return Ok(false);
    }
    fs::rename(&disabled, config)
        .with_context(|| format!("enable cloud writer config {}", config.display()))?;
    sync_parent(config)?;
    Ok(true)
}

/// Whether a writer that WAS enrolled is being held offline.
///
/// `stop` retains the credentials at the disabled path so the writer stays down
/// across restarts. Nothing else on disk tells that apart from a machine that
/// never enrolled, so a stopped writer reads exactly like "no cloud here" while
/// the machine publishes nothing to the fleet. Every place that reports writer
/// state asks this so the two cannot be confused again.
pub fn is_disabled() -> Result<bool> {
    is_disabled_at(&config_path()?)
}

pub(crate) fn is_disabled_at(config: &Path) -> Result<bool> {
    if config.try_exists()? {
        return Ok(false);
    }
    Ok(CloudWriterConfig::load_at(&disabled_config_path_at(config)?)?.is_some())
}

#[cfg(test)]
pub(crate) fn test_config(root: &Path, network_id: &str) -> CloudWriterConfig {
    use base64::Engine;
    let encryption_public_key = [7_u8; 32];
    CloudWriterConfig {
        version: CLOUD_WRITER_CONFIG_VERSION,
        network_id: network_id.into(),
        schema_id: CLOUD_SCHEMA_ID.into(),
        codec_id: format!("orez-e1:{network_id}:{CLOUD_SCHEMA_ID}"),
        origin: format!("https://cloud.test/{network_id}"),
        auth_token: "secret".into(),
        approves_device_enrollments: true,
        enrollment_auth_token: Some("enrollment-secret".into()),
        tunnel_origin: "https://machine-cloud.test".into(),
        encryption_public_key: base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(encryption_public_key),
        encryption_key_fingerprint: base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(crate::crypto::sha256(encryption_public_key)),
        keyring_path: root.join("keyring.json"),
    }
}

pub fn sidecar_token_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir()?
        .join("cloud-outbox")
        .join(SIDECAR_TOKEN_FILE))
}

/// load or create the credential reserved for the headless cloud writer.
///
/// the general daemon bearer deliberately has a loopback development bypass.
/// cloud outbox plaintext and acknowledgements cannot share that trust path,
/// so their handlers require this separate owner-only secret as well.
pub fn sidecar_token() -> Result<String> {
    let path = sidecar_token_path()?;
    sidecar_token_at(&path)
}

fn sidecar_token_at(path: &Path) -> Result<String> {
    if let Some(parent) = path.parent() {
        ensure_owner_dir(parent)?;
    }
    match read_sidecar_token(path) {
        Ok(token) => return Ok(token),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("read {}", path.display()));
        }
        Err(_) => {}
    }

    let mut bytes = [0_u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .expect("operating-system CSPRNG failed");
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return read_sidecar_token(path)
                .with_context(|| format!("read concurrently-created {}", path.display()));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("create {}", path.display()));
        }
    };
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(token)
}

pub fn sidecar_token_matches(provided: &str) -> Result<bool> {
    let expected = sidecar_token()?;
    Ok(constant_time_eq(provided.as_bytes(), expected.as_bytes()))
}

pub fn is_policy_off() -> bool {
    crate::windows::configured_local_policy().is_ok_and(|policy| !policy.cloud_writer)
}

/// the fleet default for cloud writers (`machines.defaults.cloud_writer`), on when unset.
pub fn fleet_policy_on() -> bool {
    crate::config_engine::runtime_global_engine()
        .ok()
        .and_then(|engine| {
            engine
                .machines
                .get("defaults")
                .and_then(|defaults| defaults.cloud_writer)
        })
        .unwrap_or(true)
}

/// whether fleet reads come from the cloud projection. A host that still runs
/// a writer while the fleet default is off is the only publisher: every peer's
/// projection rows are frozen, so it reads the live federation mirror instead.
pub fn reads_fleet_projection() -> bool {
    is_configured() && fleet_policy_on()
}

pub fn is_configured() -> bool {
    !is_policy_off() && config_path().is_ok_and(|path| path.is_file())
}

pub async fn shared() -> Result<Option<SharedOutbox>> {
    let Some(config) = CloudWriterConfig::load()? else {
        return Ok(None);
    };
    let source_id = crate::machine::Machine::load_or_init()?.id;
    let identity = format!("{}:{source_id}", config.network_id);
    let mut outboxes = global_outboxes().lock().await;
    match outboxes.get(&identity) {
        Some(OutboxSlot::Open(outbox)) => {
            if outbox.lock().await.config != config {
                bail!("cloud writer config changed; restart the daemon");
            }
            return Ok(Some(Arc::clone(outbox)));
        }
        Some(OutboxSlot::Unopenable(verdict)) => bail!("{verdict}"),
        None => {}
    }
    let root = crate::paths::state_dir()?;
    match CloudOutbox::open(&root, config, &source_id) {
        Ok(outbox) => {
            let outbox = Arc::new(Mutex::new(outbox));
            outboxes.insert(identity, OutboxSlot::Open(Arc::clone(&outbox)));
            Ok(Some(outbox))
        }
        Err(error) => {
            let verdict = format!(
                "cloud outbox is unusable until it is repaired and the daemon restarts: {error:#}"
            );
            tracing::error!("{verdict}");
            outboxes.insert(identity, OutboxSlot::Unopenable(verdict.clone()));
            bail!(verdict)
        }
    }
}

pub async fn append_batch(ops: Vec<CloudRowOp>) -> Result<Vec<u64>> {
    let Some(outbox) = shared().await? else {
        return Ok(Vec::new());
    };
    outbox.lock().await.append_batch(ops)
}

pub async fn reconcile_table(table: &str, keep: &[String]) -> Result<Vec<u64>> {
    let Some(outbox) = shared().await? else {
        return Ok(Vec::new());
    };
    outbox.lock().await.reconcile_table(table, keep)
}

pub async fn patch_row(
    table: &str,
    key: CloudKey,
    patch: CloudValue,
) -> Result<Option<CloudValue>> {
    let Some(outbox) = shared().await? else {
        return Ok(None);
    };
    outbox.lock().await.patch_row(table, key, patch)
}

pub async fn reconcile_partition(
    table: &str,
    partition_column: &str,
    partition_value: &str,
    keep: &[String],
) -> Result<Vec<u64>> {
    let Some(outbox) = shared().await? else {
        return Ok(Vec::new());
    };
    outbox
        .lock()
        .await
        .reconcile_partition(table, partition_column, partition_value, keep)
}

pub async fn reconcile_sessions(
    self_machine: &str,
    keep_machines: &[String],
    live_ids: &[String],
    now_ms: u64,
) -> Result<()> {
    let Some(outbox) = shared().await? else {
        return Ok(());
    };
    outbox
        .lock()
        .await
        .reconcile_sessions(self_machine, keep_machines, live_ids, now_ms)
}

pub async fn prune_exited_history(
    cutoff_ms: u64,
    session_cutoff_ms: u64,
    keep_session_ids: &std::collections::HashSet<String>,
) -> Result<()> {
    let Some(outbox) = shared().await? else {
        return Ok(());
    };
    outbox
        .lock()
        .await
        .prune_exited_history(cutoff_ms, session_cutoff_ms, keep_session_ids)
}

fn validate_component(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        bail!("invalid cloud {label} {value:?}");
    }
    Ok(())
}

fn read_sidecar_token(path: &Path) -> std::io::Result<String> {
    let metadata = fs::metadata(path)?;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} must have mode 0600", path.display()),
        ));
    }
    let token = fs::read_to_string(path)?.trim().to_string();
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a valid cloud sidecar token", path.display()),
        ));
    }
    Ok(token)
}

fn ensure_owner_permissions(path: &Path, mode: u32) -> Result<()> {
    // chmod emits a filesystem event even when the mode is already correct.
    // outbox reads and appends must not generate their own metadata churn.
    if fs::metadata(path)?.permissions().mode() & 0o7777 != mode {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("chmod {mode:04o} {}", path.display()))?;
    }
    Ok(())
}

fn ensure_owner_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    ensure_owner_permissions(path, 0o700)?;
    Ok(())
}

/// What one durable outbox load yielded, including the sequence repairs the
/// read had to apply to make the log usable at all.
#[derive(Default)]
struct LoadedOutbox {
    checkpoint: StoredCheckpoint,
    records: Vec<StoredRecord>,
    duplicate_sequence_repairs: Vec<u64>,
    gap_sequence_repairs: Vec<u64>,
    durable_last_seq: u64,
}

fn read_records(path: &Path, acknowledged_through: u64) -> Result<LoadedOutbox> {
    let mut file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedOutbox::default());
        }
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    ensure_owner_permissions(path, 0o600)?;
    let mut reader = BufReader::new(file.try_clone()?);
    let mut checkpoint = StoredCheckpoint::default();
    let mut records = Vec::new();
    let mut duplicate_sequence_repairs = Vec::new();
    let mut gap_sequence_repairs = Vec::new();
    let mut sequence_offset = 0_i64;
    let mut disk_previous = 0_u64;
    let mut valid_len = 0_u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            file.set_len(valid_len)?;
            file.sync_all()?;
            break;
        }
        // Peek the kind without building a `Value`: the checkpoint line carries
        // the whole projection (tens of MB), and a generic tree of it on the way
        // to the typed parse tripled the daemon's peak memory at open.
        #[derive(Deserialize)]
        struct LineKind {
            kind: Option<String>,
        }
        let kind: LineKind = serde_json::from_slice(&line)
            .with_context(|| format!("parse complete record in {}", path.display()))?;
        if kind.kind.as_deref() == Some("checkpoint") {
            if valid_len != 0 {
                bail!("cloud outbox checkpoint is not the first record");
            }
            checkpoint = serde_json::from_slice(&line)
                .with_context(|| format!("parse checkpoint in {}", path.display()))?;
            validate_checkpoint(&checkpoint)?;
            compact_projection(&mut checkpoint.projection);
            checkpoint = StoredCheckpoint::from_projection(
                checkpoint.through_seq,
                std::mem::take(&mut checkpoint.projection),
            )?;
            disk_previous = checkpoint.through_seq;
            valid_len += read as u64;
            continue;
        }
        let mut record: StoredRecord = serde_json::from_slice(&line)
            .with_context(|| format!("parse complete record in {}", path.display()))?;
        record.encoded_len = read as u64;
        validate_record(&record)?;
        let expected = disk_previous
            .checked_add(1)
            .context("cloud outbox sequence exceeds u64")?;
        let disk_seq = record.seq;
        if disk_seq == disk_previous && disk_seq > acknowledged_through {
            sequence_offset += 1;
            duplicate_sequence_repairs.push(disk_seq);
        } else if disk_seq != expected {
            // A gap ABOVE the cursor is repairable, and refusing it is worse
            // than closing it: the edge rejects any batch that is not
            // contiguous from its cursor, so a log with a hole can never ship
            // again, and refusing to open makes /api/cloud/rows 500 so the
            // writer cannot even start. That combination took this machine's
            // whole projection down. Close the hole by shifting the rest down,
            // the mirror of the duplicate repair above. A gap at or below the
            // cursor is different: those records already shipped, so a missing
            // one means the durable log lost data the edge has, and that must
            // still fail loudly.
            if disk_seq > expected && expected > acknowledged_through {
                sequence_offset -= disk_seq.saturating_sub(expected) as i64;
                gap_sequence_repairs.push(disk_seq);
            } else {
                bail!(
                    "cloud outbox sequence gap: expected {expected}, got {}",
                    record.seq
                );
            }
        }
        disk_previous = disk_seq;
        if sequence_offset != 0 {
            record.seq = record
                .seq
                .checked_add_signed(sequence_offset)
                .context("cloud outbox sequence repair overflow")?;
            if record.seq > JS_MAX_SAFE_SEQUENCE {
                bail!(
                    "cloud outbox sequence repair exceeded the JavaScript-safe range at {}",
                    record.seq
                );
            }
            record.checksum = checksum_json(&UnsignedRecord {
                version: record.version,
                seq: record.seq,
                op: &record.op,
            })?;
            record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
        }
        record.op_checksum = Some(checksum_json(&record.op)?);
        record.compact_turn_summary()?;
        valid_len += read as u64;
        records.push(record);
    }
    file.seek(SeekFrom::End(0))?;
    Ok(LoadedOutbox {
        checkpoint,
        records,
        duplicate_sequence_repairs,
        gap_sequence_repairs,
        durable_last_seq: disk_previous,
    })
}

fn durable_checkpoint_floor(path: &Path) -> Result<u64> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line)? == 0 {
        return Ok(0);
    }
    if !line.ends_with(b"\n") {
        bail!("cloud outbox first record is incomplete");
    }
    let value: serde_json::Value = serde_json::from_slice(&line)
        .with_context(|| format!("parse first record in {}", path.display()))?;
    if value.get("kind").and_then(Value::as_str) == Some("checkpoint") {
        let checkpoint: StoredCheckpoint = serde_json::from_value(value)
            .with_context(|| format!("parse checkpoint in {}", path.display()))?;
        validate_checkpoint(&checkpoint)?;
        return Ok(checkpoint.through_seq);
    }
    let record: StoredRecord = serde_json::from_value(value)
        .with_context(|| format!("parse first record in {}", path.display()))?;
    validate_record(&record)?;
    if record.seq != 1 {
        bail!(
            "cloud outbox without a checkpoint starts at sequence {}",
            record.seq
        );
    }
    Ok(0)
}

fn ensure_outbox_file(path: &Path) -> Result<()> {
    let created = !path.exists();
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create cloud outbox {}", path.display()))?;
    ensure_owner_permissions(path, 0o600)?;
    file.sync_all()?;
    if created && let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn validate_record(record: &StoredRecord) -> Result<()> {
    if record.version != OUTBOX_RECORD_VERSION {
        bail!("unsupported cloud outbox record version {}", record.version);
    }
    let unsigned = UnsignedRecord {
        version: record.version,
        seq: record.seq,
        op: &record.op,
    };
    if checksum_json(&unsigned)? != record.checksum {
        bail!("cloud outbox checksum mismatch at sequence {}", record.seq);
    }
    Ok(())
}

fn validate_checkpoint(checkpoint: &StoredCheckpoint) -> Result<()> {
    if checkpoint.kind != "checkpoint" || checkpoint.version != OUTBOX_CHECKPOINT_VERSION {
        bail!("unsupported cloud outbox checkpoint");
    }
    if checkpoint.projection.version != PROJECTION_VERSION {
        bail!("unsupported cloud projection checkpoint version");
    }
    let unsigned = UnsignedCheckpoint {
        kind: "checkpoint",
        version: checkpoint.version,
        through_seq: checkpoint.through_seq,
        projection: &checkpoint.projection,
    };
    if checksum_json(&unsigned)? != checkpoint.checksum {
        bail!(
            "cloud outbox checkpoint checksum mismatch at sequence {}",
            checkpoint.through_seq
        );
    }
    Ok(())
}

/// refuse a row carrying a column no destination can store.
///
/// refusing rather than truncating is the point. The caller still holds the
/// source the row was folded from, so it can produce a correctly bounded row;
/// silently shrinking one here would put a value on the wire that claims to be
/// the whole row and is not. The refusal surfaces as a `sync writer: cloud …
/// append failed` error in the daemon log and stops that one session's
/// timeline mirror from advancing its cursor, so the fold retries every tick
/// until the producer is fixed. Nothing durable is written, no other session
/// is affected, and the durable event log still holds everything.
fn refuse_oversized_value(op: &CloudRowOp) -> Result<()> {
    let Some(value) = op.value() else {
        return Ok(());
    };
    for (column, column_value) in value {
        let bytes = serde_json::to_vec(column_value)?.len();
        if bytes > CLOUD_VALUE_REFUSAL_BYTES {
            bail!(
                "cloud row {}.{column} is {bytes} bytes, past the {CLOUD_VALUE_REFUSAL_BYTES} \
                 byte limit this outbox will ship. the producer must bound this column before \
                 the row can be appended",
                op.table()
            );
        }
    }
    Ok(())
}

fn decimal_digits(value: u64) -> usize {
    value
        .checked_ilog10()
        .map_or(1, |digits| digits as usize + 1)
}

/// byte budget used only to repair legacy `turn.summary_json` outbox rows.
///
/// old writers let one turn grow to 8342 activities and 3.0 MB, wedging the
/// cloud writer with `SQLITE_TOOBIG`. current sync ticks never build turn rows,
/// but an old durable outbox must still drain before its projection can retire.
const LEGACY_TURN_SUMMARY_BUDGET_BYTES: usize = 256 * 1024;

fn bound_legacy_turn_summary(summary: &mut Value) -> usize {
    let serialized_len = |value: &Value| {
        serde_json::to_vec(value)
            .expect("serializing a serde_json::Value cannot fail")
            .len()
    };
    let whole = serialized_len(summary);
    if whole <= LEGACY_TURN_SUMMARY_BUDGET_BYTES {
        return 0;
    }
    let prior_elided = summary
        .get("elided_activities")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let activities = {
        let Some(activities) = summary.get_mut("activities").and_then(Value::as_array_mut) else {
            return 0;
        };
        if activities.is_empty() {
            return 0;
        }
        std::mem::take(activities)
    };

    let total = activities.len();
    // serialize the small envelope once with the largest elision count this
    // call can produce. its digit count can only shrink after the keep count is
    // known, so the remaining budget is conservative and exact to a few bytes.
    summary["elided_activities"] = serde_json::json!(prior_elided.saturating_add(total));
    let envelope = serialized_len(summary);
    let mut budget = LEGACY_TURN_SUMMARY_BUDGET_BYTES.saturating_sub(envelope);
    let mut keep = 0;
    for activity in activities.iter().rev() {
        let cost = serialized_len(activity) + usize::from(keep > 0);
        if cost > budget {
            break;
        }
        budget -= cost;
        keep += 1;
    }
    let elided = total - keep;
    summary["activities"] = Value::Array(activities.into_iter().skip(elided).collect());
    summary["elided_activities"] = serde_json::json!(prior_elided.saturating_add(elided));
    debug_assert!(serialized_len(summary) <= LEGACY_TURN_SUMMARY_BUDGET_BYTES);
    elided
}

/// bring records written before their column was bounded back inside the
/// budget, so a legacy oversized row cannot wedge the writer forever.
///
/// this is the counterpart to [`refuse_oversized_value`], and the split is
/// deliberate. At append the producer is still holding the source and must be
/// made to emit a correct row, so an oversized value is refused. Here the
/// producer is long gone and the record is already durable, so the only
/// choices are to bring it back inside the budget or to leave the whole cloud
/// lane wedged behind it. the legacy value drops its oldest activities only so
/// the pending row and its retirement can drain; every activity remains in the
/// durable event log, which is what `build_turns` reads.
///
/// only that one column is understood. an oversized value anywhere else is
/// left alone and reported, because blindly trimming a column whose shape we
/// do not know would be data loss rather than regeneration. `open` then
/// refuses the outbox instead of quietly mangling it.
fn rebound_oversized_records(records: &mut [StoredRecord]) -> Result<Vec<(u64, usize)>> {
    let mut repairs = Vec::new();
    for record in records.iter_mut() {
        let Some(value) = record.op.value() else {
            continue;
        };
        let mut oversized = Vec::new();
        for (column, column_value) in value {
            if serde_json::to_vec(column_value)?.len() > CLOUD_VALUE_REFUSAL_BYTES {
                oversized.push(column.clone());
            }
        }
        if oversized.is_empty() {
            continue;
        }
        if record.op.table() != "turn" || oversized != ["summary_json"] {
            bail!(
                "cloud outbox record {} ({}) carries oversized column(s) {} that cannot be \
                 regenerated here",
                record.seq,
                record.op.table(),
                oversized.join(", ")
            );
        }
        let mut value = value.clone();
        let summary = value
            .get_mut("summary_json")
            .context("turn record lost its summary_json")?;
        let elided = bound_legacy_turn_summary(summary);
        let primary_key: Vec<&str> = record.op.key().keys().map(String::as_str).collect();
        record.op = CloudRowOp::put("turn", &primary_key, value)?;
        record.op_checksum = Some(checksum_json(&record.op)?);
        record.turn_summary_compacted = false;
        refuse_oversized_value(&record.op)?;
        record.checksum = checksum_json(&UnsignedRecord {
            version: record.version,
            seq: record.seq,
            op: &record.op,
        })?;
        record.encoded_len = serde_json::to_vec(&record)?.len() as u64 + 1;
        repairs.push((record.seq, elided));
    }
    Ok(repairs)
}

fn append_records(path: &Path, records: &mut [StoredRecord]) -> Result<()> {
    for record in records.iter_mut() {
        record.compact_turn_summary()?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("open cloud outbox {}", path.display()))?;
    ensure_owner_permissions(path, 0o600)?;
    let original_len = file.metadata()?.len();
    let append_result = (|| -> Result<()> {
        for record in records {
            let encoded = serde_json::to_vec(&*record)?;
            file.write_all(&encoded)?;
            file.write_all(b"\n")?;
            record.encoded_len = encoded.len() as u64 + 1;
        }
        file.sync_all()?;
        Ok(())
    })();
    if let Err(append_error) = append_result {
        file.set_len(original_len)
            .and_then(|()| file.sync_all())
            .with_context(|| {
                format!(
                    "restore cloud outbox {} after append failed: {append_error:#}",
                    path.display()
                )
            })?;
        return Err(append_error);
    }
    Ok(())
}

fn write_compacted_outbox(
    path: &Path,
    checkpoint: &StoredCheckpoint,
    records: &[StoredRecord],
) -> Result<()> {
    let parent = path.parent().context("cloud outbox path has no parent")?;
    ensure_owner_dir(parent)?;
    let temp = path.with_extension("compact.tmp");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .with_context(|| format!("open {}", temp.display()))?;
    ensure_owner_permissions(&temp, 0o600)?;
    let mut file = BufWriter::new(file);
    serde_json::to_writer(&mut file, checkpoint)?;
    file.write_all(b"\n")?;
    for record in records {
        serde_json::to_writer(&mut file, record)?;
        file.write_all(b"\n")?;
    }
    file.flush()?;
    file.get_ref().sync_all()?;
    drop(file);
    fs::rename(&temp, path)
        .with_context(|| format!("replace compacted cloud outbox {}", path.display()))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn backup_outbox(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("cloud outbox path has no parent")?;
    // back-to-back repairs land in one millisecond and share a clock stamp
    // (linux ci collided three migration backups onto one stamp), so the
    // stamp alone cannot name the file: the pid separates processes and the
    // counter separates same-stamp repairs in this process. create_new still
    // guards against a foreign file winning the same name.
    static BACKUP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = crate::events::now_ms();
    let pid = std::process::id();
    let sequence = BACKUP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let backup = path.with_extension(format!("pre-repair-{stamp}-{pid}-{sequence}.jsonl"));
    let mut original =
        File::open(path).with_context(|| format!("open cloud outbox {}", path.display()))?;
    let mut backup_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&backup)
        .with_context(|| format!("back up cloud outbox to {}", backup.display()))?;
    std::io::copy(&mut original, &mut backup_file)?;
    backup_file.sync_all()?;
    File::open(parent)?.sync_all()?;
    Ok(backup)
}

fn checksum_json<T: Serialize>(value: &T) -> Result<String> {
    let mut writer =
        crate::crypto::HashWriter(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256));
    serde_json::to_writer(&mut writer, value)?;
    Ok(crate::crypto::hex(writer.0.finish().as_ref()))
}

fn read_json_or_default<T>(path: &Path) -> Result<T>
where
    T: for<'de> Deserialize<'de> + Default,
{
    match fs::read(path) {
        Ok(bytes) => {
            ensure_owner_permissions(path, 0o600)?;
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn write_atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().context("cloud metadata path has no parent")?;
    ensure_owner_dir(parent)?;
    crate::paths::atomic_write_json_private(path, value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn outbox_keeps_only_authoritative_and_unacknowledged_writes() {
        {
            use std::os::unix::fs::MetadataExt;

            let root = TempDir::new().unwrap();
            let directory = root.path().join("outbox");
            fs::create_dir(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
            ensure_owner_dir(&directory).unwrap();
            let private_dir = fs::metadata(&directory).unwrap();
            assert_eq!(private_dir.permissions().mode() & 0o7777, 0o700);

            let path = directory.join("metadata.json");
            fs::write(&path, b"{}").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                read_json_or_default::<Value>(&path).unwrap(),
                serde_json::json!({})
            );
            let private_file = fs::metadata(&path).unwrap();
            assert_eq!(private_file.permissions().mode() & 0o7777, 0o600);
            let private_dir = fs::metadata(&directory).unwrap();

            std::thread::sleep(std::time::Duration::from_millis(20));
            ensure_owner_dir(&directory).unwrap();
            assert_eq!(
                read_json_or_default::<Value>(&path).unwrap(),
                serde_json::json!({})
            );
            for (path, original) in [(&directory, private_dir), (&path, private_file)] {
                let after = fs::metadata(path).unwrap();
                assert_eq!(
                    (after.ctime(), after.ctime_nsec()),
                    (original.ctime(), original.ctime_nsec())
                );
            }
            assert_eq!(fs::read(&path).unwrap(), b"{}");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            read_json_or_default::<Value>(&path).unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                0o600
            );
        }

        {
            let root = TempDir::new().unwrap();
            let mut outbox =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            // one identity written three times: only its last value matters, because
            // the edge stores an upsert and charges a spend unit per row
            outbox.append(share_put("keep", "mc-test")).unwrap();
            outbox.append(share_put("keep", "mc-test")).unwrap();
            outbox.append(share_put("keep", "mc-test")).unwrap();
            // a session this machine does not own; the edge refuses it and one such
            // row wedges the whole drain
            outbox
                .append(
                    CloudRowOp::put(
                        "session",
                        &["id"],
                        BTreeMap::from([
                            ("id".into(), Value::String("s-foreign".into())),
                            ("machine_id".into(), Value::String("mc-test".into())),
                        ]),
                    )
                    .unwrap(),
                )
                .unwrap();
            outbox.append(share_put("other", "mc-test")).unwrap();

            let outcome = outbox
                .retain_pending(|op| {
                    op.key().get("id").and_then(Value::as_str) != Some("s-foreign")
                })
                .unwrap();

            assert_eq!(outcome.dropped, 1);
            // three writes to "keep" collapse to one, plus "other"
            assert_eq!(outcome.kept, 2);
            let rows = outbox.batch(outbox.acked_seq(), 1_000).unwrap().rows;
            let identities: Vec<String> =
                rows.iter().map(|row| row.op.identity().unwrap()).collect();
            assert!(identities.iter().any(|i| i.contains("keep")));
            assert!(identities.iter().any(|i| i.contains("other")));
            assert!(!identities.iter().any(|i| i.contains("s-foreign")));
            // renumbered contiguously behind the acknowledged cursor, which is what
            // lets the edge accept the stream at all
            let seqs: Vec<u64> = rows.iter().map(|row| row.seq).collect();
            assert_eq!(seqs, vec![1, 2]);
            assert!(outcome.backup.exists());
        }

        {
            let root = TempDir::new().unwrap();
            let mut outbox =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            // an acknowledged roster owner wins over the id prefix and session copy.
            outbox.append(roster_put_op("m14311", "mc-test")).unwrap();
            outbox
                .append(roster_put_op("s-checkpoint-foreign", "mc-other"))
                .unwrap();
            let through = outbox.records.last().unwrap().seq;
            outbox
                .acknowledge("mc-test", through, outbox.ack.sequence_epoch)
                .unwrap();
            outbox.compact_acknowledged().unwrap();
            assert!(outbox.records.is_empty());
            outbox.append(roster_del_op("m14311")).unwrap();
            outbox
                .append(roster_del_op("s-checkpoint-foreign"))
                .unwrap();
            outbox.append(session_put_op("s-split")).unwrap();
            outbox.append(roster_put_op("s-split", "mc-other")).unwrap();
            outbox
                .append(roster_put_op("s-retired", "mc-test"))
                .unwrap();
            outbox.append(session_del_op("s-retired")).unwrap();

            assert_eq!(outbox.drop_unpublishable_pending().unwrap(), 2);
            let rows = outbox.batch(outbox.acked_seq(), 100).unwrap().rows;
            assert_eq!(rows.len(), 4);
            assert!(rows.iter().any(|row| row.op == roster_del_op("m14311")));
            assert!(rows.iter().any(|row| row.op == session_put_op("s-split")));
            assert!(
                rows.iter()
                    .any(|row| row.op == roster_put_op("s-retired", "mc-test"))
            );
            assert!(rows.iter().any(|row| row.op == session_del_op("s-retired")));
        }
    }

    fn config(root: &Path) -> CloudWriterConfig {
        test_config(root, "net-test")
    }

    fn put(id: &str, body: &str) -> CloudRowOp {
        CloudRowOp::put(
            "message",
            &["id"],
            BTreeMap::from([
                ("id".into(), Value::String(id.into())),
                ("body".into(), Value::String(body.into())),
            ]),
        )
        .unwrap()
    }

    fn roster_put_op(id: &str, owner: &str) -> CloudRowOp {
        CloudRowOp::put(
            "session_roster",
            &["id"],
            BTreeMap::from([
                ("id".into(), Value::String(id.into())),
                ("machine_id".into(), Value::String(owner.into())),
            ]),
        )
        .unwrap()
    }

    fn roster_del_op(id: &str) -> CloudRowOp {
        CloudRowOp::del(
            "session_roster",
            BTreeMap::from([("id".into(), Value::String(id.into()))]),
        )
        .unwrap()
    }

    #[test]
    fn drop_unpublishable_pending_drops_child_inserts_for_retired_parents() {
        {
            let root = TempDir::new().unwrap();
            let mut outbox =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            let session_put = |id: &str| {
                CloudRowOp::put(
                    "session",
                    &["id"],
                    BTreeMap::from([
                        ("id".into(), Value::String(id.into())),
                        ("machine_id".into(), Value::String("mc-test".into())),
                    ]),
                )
                .unwrap()
            };
            let session_del = |id: &str| {
                CloudRowOp::del(
                    "session",
                    BTreeMap::from([("id".into(), Value::String(id.into()))]),
                )
                .unwrap()
            };
            let child_put = |table: &str, id: &str, session_id: &str| {
                CloudRowOp::put(
                    table,
                    &["id"],
                    BTreeMap::from([
                        ("id".into(), Value::String(id.into())),
                        ("session_id".into(), Value::String(session_id.into())),
                    ]),
                )
                .unwrap()
            };
            // live parent: child insert ships
            outbox.append(session_put("s-live")).unwrap();
            outbox
                .append(child_put("message", "m-live", "s-live"))
                .unwrap();
            // retired parent: the late summary insert would fail the edge's
            // parent-session ownership proof and refuse the whole batch
            outbox.append(session_put("s-gone")).unwrap();
            outbox.append(session_del("s-gone")).unwrap();
            outbox
                .append(child_put("summary_chunk", "c-orphan", "s-gone"))
                .unwrap();
            // child deletes drain: the edge accepts a delete whose session row is
            // already absent
            outbox
                .append(
                    CloudRowOp::del(
                        "message",
                        BTreeMap::from([("id".into(), Value::String("m-gone".into()))]),
                    )
                    .unwrap(),
                )
                .unwrap();
            // re-mirrored parent: last session op is a put, so the child ships
            outbox.append(session_put("s-back")).unwrap();
            outbox.append(session_del("s-back")).unwrap();
            outbox
                .append(
                    CloudRowOp::put(
                        "session",
                        &["id"],
                        BTreeMap::from([
                            ("id".into(), Value::String("s-back".into())),
                            ("machine_id".into(), Value::String("mc-test".into())),
                            ("exited_at_ms".into(), Value::Number(1.into())),
                        ]),
                    )
                    .unwrap(),
                )
                .unwrap();
            outbox
                .append(child_put("turn", "t-back", "s-back"))
                .unwrap();

            assert_eq!(outbox.drop_unpublishable_pending().unwrap(), 1);
            let rows = outbox.batch(outbox.acked_seq(), 1_000).unwrap().rows;
            let identities: Vec<String> =
                rows.iter().map(|row| row.op.identity().unwrap()).collect();
            assert!(identities.iter().any(|i| i.contains("m-live")));
            assert!(identities.iter().any(|i| i.contains("s-gone")));
            assert!(identities.iter().any(|i| i.contains("m-gone")));
            assert!(identities.iter().any(|i| i.contains("t-back")));
            assert!(!identities.iter().any(|i| i.contains("c-orphan")));
        }

        {
            let root = TempDir::new().unwrap();
            let mut first = CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            assert_eq!(first.append(put("m1", "one")).unwrap(), Some(1));
            assert_eq!(first.append(put("m2", "two")).unwrap(), Some(2));
            assert_eq!(first.batch(0, 10).unwrap().through_seq, 2);
            drop(first);

            let mut restarted =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            let replay = restarted.batch(0, 10).unwrap();
            assert_eq!(
                replay.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
                [1, 2]
            );
            restarted
                .acknowledge("mc-test", 2, restarted.ack.sequence_epoch)
                .unwrap();
            drop(restarted);

            let mut after_ack =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            assert!(after_ack.batch(2, 10).unwrap().rows.is_empty());
            assert_eq!(after_ack.append(put("m3", "three")).unwrap(), Some(3));
        }
    }

    fn share_put(id: &str, machine_id: &str) -> CloudRowOp {
        CloudRowOp::put(
            "share_item",
            &["share_id"],
            BTreeMap::from([
                ("share_id".into(), Value::String(id.into())),
                ("machine_id".into(), Value::String(machine_id.into())),
            ]),
        )
        .unwrap()
    }

    fn session_put_op(id: &str) -> CloudRowOp {
        CloudRowOp::put(
            "session",
            &["id"],
            BTreeMap::from([
                ("id".into(), Value::String(id.into())),
                ("machine_id".into(), Value::String("mc-test".into())),
            ]),
        )
        .unwrap()
    }

    fn session_del_op(id: &str) -> CloudRowOp {
        CloudRowOp::del(
            "session",
            BTreeMap::from([("id".into(), Value::String(id.into()))]),
        )
        .unwrap()
    }

    fn child_put_op(table: &str, id: &str, session_id: &str) -> CloudRowOp {
        CloudRowOp::put(
            table,
            &["id"],
            BTreeMap::from([
                ("id".into(), Value::String(id.into())),
                ("session_id".into(), Value::String(session_id.into())),
            ]),
        )
        .unwrap()
    }

    fn exited_session_put_op(id: &str, exited_at_ms: Option<u64>) -> CloudRowOp {
        let mut value = BTreeMap::from([
            ("id".into(), Value::String(id.into())),
            ("machine_id".into(), Value::String("mc-test".into())),
        ]);
        if let Some(exited_at_ms) = exited_at_ms {
            value.insert("exited_at_ms".into(), Value::from(exited_at_ms));
        }
        CloudRowOp::put("session", &["id"], value).unwrap()
    }

    const HOUR: u64 = 60 * 60 * 1000;
    const NOW: u64 = 100 * HOUR;

    /// Outbox holding a session past the row cutoff, one past only the
    /// timeline cutoff, one recently exited and one live, each with children.
    fn outbox_with_exited_sessions(root: &Path) -> CloudOutbox {
        let mut outbox = CloudOutbox::open(root, config(root), "mc-test").unwrap();
        for (id, exited_at) in [
            ("s-expired", Some(NOW - 30 * HOUR)),
            ("s-stale", Some(NOW - 24 * HOUR - HOUR / 2)),
            ("s-recent", Some(NOW - 20 * HOUR)),
            ("s-live", None),
        ] {
            outbox.append(exited_session_put_op(id, exited_at)).unwrap();
            for table in ["message", "summary_chunk", "turn", "transcript_part"] {
                outbox
                    .append(child_put_op(table, &format!("{table}-{id}"), id))
                    .unwrap();
            }
        }
        outbox
    }

    #[test]
    fn outbox_retention_keeps_parked_rows_and_removes_children_first() {
        {
            let root = TempDir::new().unwrap();
            let mut outbox = outbox_with_exited_sessions(root.path());
            let head = outbox.head_seq();

            outbox
                .prune_exited_history(
                    NOW - 24 * HOUR,
                    NOW - 25 * HOUR,
                    &std::collections::HashSet::new(),
                )
                .unwrap();

            let deletes: Vec<String> = outbox
                .batch(outbox.acked_seq(), 1_000)
                .unwrap()
                .rows
                .iter()
                .filter(|row| row.seq > head)
                .map(|row| {
                    assert!(row.op.value().is_none(), "the prune only deletes");
                    row.op.identity().unwrap()
                })
                .collect();
            let expected_children = [
                "message-s-expired",
                "message-s-stale",
                "summary_chunk-s-expired",
                "summary_chunk-s-stale",
                "turn-s-expired",
                "transcript_part-s-expired",
            ];
            for child in expected_children {
                assert!(
                    deletes.iter().any(|identity| identity.contains(child)),
                    "{child} must be deleted: {deletes:?}"
                );
            }
            assert_eq!(deletes.len(), expected_children.len() + 1, "{deletes:?}");
            assert!(
                deletes.last().unwrap().starts_with("session:")
                    && deletes.last().unwrap().contains("s-expired"),
                "the session row goes last, after every child: {deletes:?}"
            );
            assert!(!outbox.checkpoint_holds_session("s-expired"));
        }

        {
            let root = TempDir::new().unwrap();
            let mut outbox = outbox_with_exited_sessions(root.path());
            let head = outbox.head_seq();
            let keep = std::collections::HashSet::from(["s-expired".to_string()]);

            outbox
                .prune_exited_history(NOW - 24 * HOUR, NOW - 25 * HOUR, &keep)
                .unwrap();

            let deletes: Vec<String> = outbox
                .batch(outbox.acked_seq(), 1_000)
                .unwrap()
                .rows
                .iter()
                .filter(|row| row.seq > head)
                .map(|row| row.op.identity().unwrap())
                .collect();
            assert!(
                !deletes
                    .iter()
                    .any(|identity| identity.contains("s-expired")),
                "a kept session and its children must survive: {deletes:?}"
            );
            assert!(
                deletes.iter().any(|identity| identity.contains("s-stale")),
                "other expired sessions' children still go: {deletes:?}"
            );
        }
    }

    #[test]
    fn outbox_retention_and_checkpoints_preserve_surviving_rows() {
        // The pruned checkpoint must be a valid checkpoint whose surviving rows are
        // byte-identical to what they were before the prune: deletion removes rows,
        // it never rewrites the ones it keeps.
        {
            let root = TempDir::new().unwrap();
            let mut outbox = outbox_with_exited_sessions(root.path());
            let epoch = outbox.ack.sequence_epoch;
            outbox
                .acknowledge("mc-test", outbox.head_seq(), epoch)
                .unwrap();
            outbox.compact_acknowledged().unwrap();
            let before: BTreeMap<String, String> = outbox
                .checkpoint
                .projection
                .entries
                .iter()
                .map(|(identity, entry)| (identity.clone(), serde_json::to_string(entry).unwrap()))
                .collect();

            outbox
                .prune_exited_history(
                    NOW - 24 * HOUR,
                    NOW - 25 * HOUR,
                    &std::collections::HashSet::new(),
                )
                .unwrap();
            outbox
                .acknowledge("mc-test", outbox.head_seq(), epoch)
                .unwrap();
            outbox.compact_acknowledged().unwrap();
            drop(outbox);

            let reopened = CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
            let after: BTreeMap<String, String> = reopened
                .checkpoint
                .projection
                .entries
                .iter()
                .map(|(identity, entry)| (identity.clone(), serde_json::to_string(entry).unwrap()))
                .collect();
            assert_eq!(after.len(), before.len() - 7, "{:?}", after.keys());
            for (identity, entry) in &after {
                assert_eq!(Some(entry), before.get(identity), "{identity} changed");
            }
            assert!(!after.keys().any(|identity| identity.contains("s-expired")));
            assert!(
                after.keys().any(
                    |identity| identity.starts_with("session:") && identity.contains("s-stale")
                )
            );
        }

        {
            let root = TempDir::new().unwrap();
            let cfg = config(root.path());
            let mut outbox = CloudOutbox::open(root.path(), cfg.clone(), "mc-test").unwrap();
            assert_eq!(
                outbox
                    .append_batch(vec![put("m1", "one"), put("m1", "two"), put("m2", "three"),])
                    .unwrap(),
                vec![1, 2, 3]
            );
            drop(outbox);

            let mut restarted = CloudOutbox::open(root.path(), cfg, "mc-test").unwrap();
            assert!(
                restarted
                    .append_batch(vec![put("m1", "two"), put("m2", "three")])
                    .unwrap()
                    .is_empty(),
                "the fsynced batch must rebuild the same final projection"
            );
            assert_eq!(restarted.batch(0, 10).unwrap().rows.len(), 3);
        }
    }

    #[test]
    fn outbox_rejects_invalid_values_and_writer_state() {
        {
            let root = TempDir::new().unwrap();
            let mut outbox =
                CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();

            assert!(
                outbox
                    .append(put("too-large", &"x".repeat(CLOUD_VALUE_REFUSAL_BYTES)))
                    .is_err()
            );
            assert!(outbox.records.is_empty());
            assert!(outbox.projection.entries.is_empty());
            assert_eq!(outbox.append(put("m1", "one")).unwrap(), Some(1));
        }

        {
            let root = TempDir::new().unwrap();
            let mut wrong_schema = config(root.path());
            wrong_schema.schema_id = "wrong".into();
            assert!(wrong_schema.validate().is_err());

            let mut wrong_codec = config(root.path());
            wrong_codec.codec_id = "orez-e1:other:agentbus-cloud-v1:x".into();
            assert!(wrong_codec.validate().is_err());

            let mut exact_manifest_codec = config(root.path());
            exact_manifest_codec.codec_id.push_str(":manifest-hash");
            assert!(exact_manifest_codec.validate().is_err());

            let mut remote_http = config(root.path());
            remote_http.origin = "http://cloud.example.test/net-test".into();
            assert!(remote_http.validate().is_err());

            for origin in [
                "http://localhost:4848/net-test",
                "http://127.0.0.1:4848/net-test",
                "http://127.0.0.2:4848/net-test",
                "http://[::1]:4848/net-test",
            ] {
                let mut loopback_http = config(root.path());
                loopback_http.origin = origin.into();
                assert!(loopback_http.validate().is_ok(), "rejected {origin}");
            }

            for network_id in ["", "net.test", "net/test"] {
                let mut invalid_network = config(root.path());
                invalid_network.network_id = network_id.into();
                assert!(invalid_network.validate().is_err());
            }
            let mut oversized_network = config(root.path());
            oversized_network.network_id = "n".repeat(129);
            assert!(oversized_network.validate().is_err());

            for origin in [
                "https://cloud.test",
                "https://cloud.test/other",
                "https://cloud.test/net-test/",
                "https://user@cloud.test/net-test",
                "https://cloud.test/net-test?query",
                "https://cloud.test/net-test#fragment",
            ] {
                let mut invalid_origin = config(root.path());
                invalid_origin.origin = origin.into();
                assert!(invalid_origin.validate().is_err(), "accepted {origin}");
            }
        }
    }

    #[test]
    fn acknowledgement_compacts_records_into_a_restartable_checkpoint() {
        let root = TempDir::new().unwrap();
        let mut outbox = CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
        let projected: Vec<_> = (0..OUTBOX_COMPACTION_RECORDS)
            .map(|index| put(&format!("m{index}"), "value"))
            .collect();
        let through_seq = *outbox.append_batch(projected).unwrap().last().unwrap();
        outbox
            .acknowledge("mc-test", through_seq, outbox.ack.sequence_epoch)
            .unwrap();

        assert!(outbox.records.is_empty());
        assert_eq!(outbox.checkpoint.through_seq, through_seq);
        assert_eq!(
            fs::read_to_string(&outbox.outbox_path)
                .unwrap()
                .lines()
                .count(),
            1
        );
        drop(outbox);

        let mut restarted = CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
        assert!(restarted.batch(through_seq, 10).unwrap().rows.is_empty());
        assert_eq!(
            restarted.append(put("next", "value")).unwrap(),
            Some(through_seq + 1)
        );
    }

    #[test]
    fn failed_ack_persistence_does_not_advance_the_in_memory_authority() {
        let root = TempDir::new().unwrap();
        let mut outbox = CloudOutbox::open(root.path(), config(root.path()), "mc-test").unwrap();
        outbox.append(put("m1", "one")).unwrap();
        fs::remove_file(&outbox.ack_path).unwrap();
        fs::create_dir(&outbox.ack_path).unwrap();

        assert!(
            outbox
                .acknowledge("mc-test", 1, outbox.ack.sequence_epoch)
                .is_err()
        );
        assert_eq!(outbox.acked_seq(), 0);
        assert_eq!(outbox.batch(0, 10).unwrap().rows.len(), 1);
    }
}

#[cfg(test)]
mod sequence_epoch_tests {
    use super::*;
    use tempfile::TempDir;

    fn cfg(root: &Path) -> CloudWriterConfig {
        test_config(root, "net-epoch")
    }

    fn put(id: &str) -> CloudRowOp {
        CloudRowOp::put(
            "session",
            &["id"],
            CloudValue::from([
                ("id".to_string(), Value::String(id.to_string())),
                (
                    "machine_id".to_string(),
                    Value::String("mc-epoch".to_string()),
                ),
            ]),
        )
        .unwrap()
    }

    /// An acknowledgement is only meaningful for the numbering it was issued
    /// under. Applying one across a rotation would advance the cursor over rows
    /// that were never sent under the epoch it now claims -- the same defect
    /// this mechanism exists to remove, one level up.
    #[test]
    fn an_acknowledgement_from_another_epoch_is_refused() {
        let root = TempDir::new().unwrap();
        let mut outbox = CloudOutbox::open(root.path(), cfg(root.path()), "mc-epoch").unwrap();
        outbox.append(put("s1")).unwrap();
        let issued = outbox.batch(0, 10).unwrap();
        assert_eq!(issued.rows.len(), 1);

        outbox.rewind_sequence_epoch().unwrap();
        let error = outbox
            .acknowledge("mc-epoch", issued.through_seq, issued.sequence_epoch)
            .expect_err("a stale-epoch acknowledgement was applied");
        assert!(
            error.to_string().contains("sequence epoch"),
            "unexpected refusal: {error}"
        );
        assert_eq!(outbox.acked_seq(), 0, "the cursor moved on a stale ack");
    }
}
