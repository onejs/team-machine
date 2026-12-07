//! Human presence and identity verification for interactive CLI sends.
//!
//! Provides Touch ID biometrics on macOS with fallback to an Argon2id-hashed PIN
//! synced across the fleet via Team Machine's existing context mechanism.

use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rand::{TryRngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};

const PIN_VERSION: u8 = 1;
const SALT_BYTES: usize = 16;
const KEY_BYTES: usize = 32;
const ARGON_MEMORY_KIB: u32 = 64 * 1024;
const ARGON_ITERATIONS: u32 = 3;
const ARGON_PARALLELISM: u32 = 1;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn tm_can_auth_touchid() -> libc::c_int;
    fn tm_auth_touchid(reason: *const libc::c_char) -> libc::c_int;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PinRecord {
    pub version: u8,
    pub kdf: String,
    pub salt: String,
    pub hash: String,
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
    pub updated_at_ms: u64,
}

/// Whether Touch ID biometrics is available on this machine.
pub fn biometrics_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { tm_can_auth_touchid() == 1 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Prompt for Touch ID on macOS if available.
///
/// Returns:
/// - `Some(true)` if Touch ID succeeded.
/// - `Some(false)` if Touch ID was attempted but failed or was cancelled by user.
/// - `None` if Touch ID is not available on this platform/session.
pub fn try_touchid(reason: &str) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        let c_reason = CString::new(reason).ok()?;
        let res = unsafe { tm_auth_touchid(c_reason.as_ptr()) };
        match res {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = reason;
        None
    }
}

/// Hash a PIN string with Argon2id using the given salt.
pub fn hash_pin(pin: &str, salt: &[u8]) -> Result<String> {
    let params = Params::new(
        ARGON_MEMORY_KIB,
        ARGON_ITERATIONS,
        ARGON_PARALLELISM,
        Some(KEY_BYTES),
    )
    .map_err(|error| anyhow!("invalid Argon2 parameters: {error}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0_u8; KEY_BYTES];
    argon
        .hash_password_into(pin.as_bytes(), salt, &mut out)
        .map_err(|error| anyhow!("Argon2 hash failed: {error}"))?;
    Ok(BASE64.encode(out))
}

/// Verify a PIN string against a stored PinRecord.
pub fn verify_pin(pin: &str, record: &PinRecord) -> bool {
    let Ok(salt) = BASE64.decode(&record.salt) else {
        return false;
    };
    let Ok(expected_hash) = BASE64.decode(&record.hash) else {
        return false;
    };
    let params = match Params::new(
        record.memory_kib,
        record.iterations,
        record.parallelism,
        Some(KEY_BYTES),
    ) {
        Ok(params) => params,
        Err(_) => return false,
    };
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0_u8; KEY_BYTES];
    if argon
        .hash_password_into(pin.as_bytes(), &salt, &mut out)
        .is_err()
    {
        return false;
    }
    crate::crypto::constant_time_eq(&out, &expected_hash)
}

/// Candidate paths where pin.json may be stored or synced.
pub fn pin_paths() -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if let Ok(state_dir) = crate::paths::state_dir() {
        paths.push(state_dir.join("pin.json"));
    }
    if let Ok(context_state) = crate::global_context::context_state() {
        paths.push(context_state.join("pin.json"));
        paths.push(
            context_state
                .join("account-credentials")
                .join("envelopes")
                .join("pin.json"),
        );
    }
    if let Ok(repo) = crate::global_context::context_repo() {
        paths.push(repo.join("accounts").join("pin.json"));
    }
    Ok(paths)
}

/// Load the configured PIN record, if one exists.
pub fn load_pin() -> Result<Option<PinRecord>> {
    for path in pin_paths()? {
        if path.is_file() {
            let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            if let Ok(record) = serde_json::from_slice::<PinRecord>(&bytes) {
                return Ok(Some(record));
            }
        }
    }
    Ok(None)
}

/// Save a new PIN, hashing it with Argon2id and storing it locally and in context.
pub fn save_pin(pin: &str) -> Result<()> {
    let trimmed = pin.trim();
    if trimmed.len() < 4 {
        bail!("PIN must be at least 4 characters long");
    }
    let mut salt = [0_u8; SALT_BYTES];
    OsRng
        .try_fill_bytes(&mut salt)
        .map_err(|error| anyhow!("OS CSPRNG failed: {error}"))?;
    let hash = hash_pin(trimmed, &salt)?;
    let record = PinRecord {
        version: PIN_VERSION,
        kdf: "argon2id".to_string(),
        salt: BASE64.encode(salt),
        hash,
        memory_kib: ARGON_MEMORY_KIB,
        iterations: ARGON_ITERATIONS,
        parallelism: ARGON_PARALLELISM,
        updated_at_ms: crate::session::now_ms(),
    };
    let json = serde_json::to_vec_pretty(&record).context("serialize pin record")?;
    let _lock = crate::global_context::ContextLock::acquire("git")?;

    // 1. Local state directory (mode 0600)
    let local_path = crate::paths::state_dir()?.join("pin.json");
    crate::paths::atomic_write_private(&local_path, &json)?;

    // 2. Context state directory
    if let Ok(context_state) = crate::global_context::context_state() {
        let _ = fs::create_dir_all(&context_state);
        let _ = crate::paths::atomic_write_private(&context_state.join("pin.json"), &json);
    }

    // 3. Standalone context repo accounts dir, if present (writer machine)
    if let Ok(repo) = crate::global_context::context_repo() {
        let accounts_dir = repo.join("accounts");
        if accounts_dir.is_dir() {
            let _ = crate::paths::atomic_write_private(&accounts_dir.join("pin.json"), &json);
        }
    }

    Ok(())
}

/// Remove configured PIN files.
pub fn clear_pin() -> Result<()> {
    let _lock = crate::global_context::ContextLock::acquire("git")?;
    for path in pin_paths()? {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Verify that a human operator is present to authorize a CLI action.
///
/// Authentication order:
/// 1. `TM_SEND_UNVERIFIED=1` bypass.
/// 2. `TM_PIN` environment variable (for non-interactive scripts / test runs).
/// 3. Touch ID biometrics prompt (if available).
/// 4. PIN prompt (if Touch ID is unavailable or cancelled, and a PIN is configured).
/// 5. Prompt to set a PIN (if Touch ID is unavailable and no PIN is yet configured in an interactive terminal).
pub fn verify_human_presence(reason: &str) -> Result<()> {
    if std::env::var("TM_SEND_UNVERIFIED").as_deref() == Ok("1") {
        return Ok(());
    }

    if let Ok(env_pin) = std::env::var("TM_PIN") {
        let record =
            load_pin()?.ok_or_else(|| anyhow!("TM_PIN was provided but no PIN is configured"))?;
        if verify_pin(&env_pin, &record) {
            return Ok(());
        } else {
            bail!("invalid PIN provided via TM_PIN");
        }
    }

    // a caller with no terminal on stdin, stdout or stderr cannot answer a
    // Touch ID dialog or a PIN prompt; refuse before waiting on one. a piped
    // `--stdin` send from a shell keeps its terminal stderr and still verifies.
    if !std::io::stdin().is_terminal()
        && !std::io::stdout().is_terminal()
        && !std::io::stderr().is_terminal()
    {
        bail!(
            "human verification needs an interactive terminal; set TM_PIN or pass --unverified. An agent sends from its own session: use `tm send --machine <target-machine> <session> ...`, or run `tm send` on a peer through `tm exec`."
        );
    }

    // over ssh the Touch ID dialog opens on this machine's screen, where the
    // caller is not, and the command waits on it silently.
    let touchid_res = if std::env::var_os("SSH_CONNECTION").is_some() {
        None
    } else {
        try_touchid(reason)
    };
    if let Some(true) = touchid_res {
        return Ok(());
    }

    // Touch ID either failed/cancelled (Some(false)) or is not available on this machine (None).
    let existing_pin = load_pin()?;
    if let Some(record) = existing_pin {
        if std::io::stdin().is_terminal() {
            let entered = rpassword::prompt_password("Team Machine PIN: ")
                .context("read PIN from terminal")?;
            if verify_pin(&entered, &record) {
                return Ok(());
            } else {
                bail!("incorrect PIN");
            }
        } else {
            bail!(
                "Touch ID unavailable and terminal is non-interactive; set TM_PIN or pass --unverified. An agent sends from its own session: use `tm send --machine <target-machine> <session> ...`, or run `tm send` on a peer through `tm exec`."
            );
        }
    }

    // No PIN configured
    if let Some(false) = touchid_res {
        bail!("Touch ID verification failed");
    }

    if std::io::stdin().is_terminal() {
        eprintln!("Touch ID is not available on this machine and no PIN is configured.");
        eprintln!("Set a Team Machine PIN to verify CLI sends:");
        let p1 =
            rpassword::prompt_password("New PIN (min 4 characters): ").context("read new PIN")?;
        if p1.trim().len() < 4 {
            bail!("PIN must be at least 4 characters long");
        }
        let p2 = rpassword::prompt_password("Confirm PIN: ").context("read PIN confirmation")?;
        if p1 != p2 {
            bail!("PINs do not match");
        }
        save_pin(&p1)?;
        eprintln!("PIN configured and verified.");
        Ok(())
    } else {
        bail!(
            "Touch ID is not available and no PIN is configured. Run `tm setup pin set` to configure a PIN, or pass --unverified. An agent sends from its own session: use `tm send --machine <target-machine> <session> ...`, or run `tm send` on a peer through `tm exec`."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_short_pin() {
        let err = save_pin("123").unwrap_err();
        assert!(err.to_string().contains("at least 4 characters"));
    }
}
