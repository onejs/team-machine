//! Password-encrypted credential snapshots for configured provider accounts.
//!
//! Ciphertext lives in the standalone context Git checkout. The random vault
//! key is wrapped by a password-derived key there and cached locally, mode
//! 0600, after one unlock on each machine. Provider credentials never enter
//! context plaintext or Team Machine's config/session stores.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rand::{TryRngCore, rngs::OsRng};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use zeroize::Zeroizing;

use crate::accounts::{AccountAdapter, AccountConfiguration, AccountProvider};

const VAULT_VERSION: u8 = 1;
const CREDENTIAL_VERSION: u8 = 1;
const SALT_BYTES: usize = 16;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const ARGON_MEMORY_KIB: u32 = 64 * 1024;
const ARGON_ITERATIONS: u32 = 3;
const ARGON_PARALLELISM: u32 = 1;
const MAX_CREDENTIAL_BYTES: usize = 1024 * 1024;
const VAULT_AAD: &[u8] = b"team-machine-account-credential-vault-v1";

/// Muse derives its config root from `XDG_CONFIG_HOME`; an account home is that root (`config/`) plus `data/` (see `muse_profile_env`).
const MUSE_AUTH_FILE: &str = "config/muse/auth.json";

pub(crate) const REGISTRY_SOURCE: &str = "fleet.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRegistration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_email: Option<String>,
    pub home: String,
    pub make_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum CredentialChange {
    Register {
        registration: AccountRegistration,
        envelope: CredentialFile,
    },
    Save(CredentialFile),
    Select {
        provider: String,
        default_account: String,
    },
    Remove {
        provider: String,
        account: String,
    },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryAccounts {
    providers: BTreeMap<String, RegistryProvider>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryProvider {
    #[serde(skip_serializing_if = "Option::is_none")]
    default_account: Option<String>,
    accounts: BTreeMap<String, Option<RegistryProfile>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_email: Option<String>,
    home: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultFile {
    version: u8,
    kdf: String,
    salt: String,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    cipher: String,
    nonce: String,
    wrapped_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialFile {
    version: u8,
    provider: String,
    account: String,
    credential_file: String,
    source_machine_id: String,
    updated_at_ms: u64,
    cipher: String,
    nonce: String,
    ciphertext: String,
    plaintext_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    companions: Vec<CredentialFile>,
}

impl CredentialFile {
    pub(crate) fn account(&self) -> &str {
        &self.account
    }
}

pub(crate) fn setup_vault(interactive: bool) -> Result<()> {
    if vault_unlocked() {
        return reconcile_installed_snapshots();
    }
    if !interactive {
        if vault_path()?.is_file() {
            println!("Run `tm setup` interactively to unlock the account credential vault.");
        }
        return Ok(());
    }
    if vault_path()?.is_file() {
        return unlock();
    }
    if crate::global_context::manifest_path()?.is_file()
        && crate::global_context::credential_writer()?
            == crate::machine::Machine::load_or_init()?.id()
    {
        return init();
    }
    Ok(())
}

fn init() -> Result<()> {
    ensure_context_checkout()?;
    let path = repository_accounts_dir()?.join("vault.json");
    if path.exists() {
        bail!("account credential vault already exists; run `tm setup` on this machine");
    }
    let password = read_new_password()?;
    let mut vault_key = Zeroizing::new([0_u8; KEY_BYTES]);
    OsRng
        .try_fill_bytes(vault_key.as_mut())
        .map_err(|error| anyhow!("operating-system CSPRNG failed: {error}"))?;
    let vault = wrap_vault_key(password.as_bytes(), &vault_key)?;
    write_synced_json(Path::new("vault.json"), &vault)?;
    write_local_key(&vault_key)?;
    println!("account credential vault initialized and unlocked on this machine");
    crate::global_context::publish()?;
    Ok(())
}

fn unlock() -> Result<()> {
    let vault = read_vault()?;
    let password = read_password("Account credential password: ")?;
    let vault_key = unwrap_vault_key(password.as_bytes(), &vault)?;
    write_local_key(&vault_key)?;
    reconcile_installed_snapshots()?;
    println!("account credential vault unlocked on this machine");
    Ok(())
}

pub(crate) fn guided_login_saves_to_vault() -> Result<bool> {
    if !crate::global_context::manifest_path()?.is_file()
        && crate::global_context::load_applied()?.is_none()
    {
        return Ok(false);
    }
    read_local_key()?;
    crate::global_context::credential_writer()?;
    Ok(true)
}

pub(crate) fn read_setup_token(
    provider: &AccountProvider,
    account: &str,
    home: &Path,
) -> Result<()> {
    if provider.adapter() != AccountAdapter::Claude {
        bail!("--oauth-token-stdin applies to Claude accounts");
    }
    let mut token = Zeroizing::new(String::new());
    io::stdin()
        .take((MAX_CREDENTIAL_BYTES + 1) as u64)
        .read_to_string(&mut token)
        .context("read Claude setup token from stdin")?;
    let token = token.trim().as_bytes();
    validate_credential_plaintext(token, provider, account, ".oauth-token")?;
    crate::paths::atomic_write_private(&home.join(".oauth-token"), token)
}

pub(crate) fn save(
    provider: &AccountProvider,
    account: &str,
    home: &Path,
    registration: Option<AccountRegistration>,
) -> Result<()> {
    let provider = supported_provider(provider.as_str())?;
    crate::commands::account::validate_account_name(account)?;
    let (file_name, plaintext, companions) = read_provider_credentials(&provider, home)?;
    let vault_key = read_local_key()?;
    let mut envelope = seal_credential(&provider, account, &file_name, &plaintext, &vault_key)?;
    for (companion_file, companion_bytes) in companions {
        envelope.companions.push(seal_credential(
            &provider,
            account,
            &companion_file,
            &companion_bytes,
            &vault_key,
        )?);
    }
    let change = match registration {
        Some(registration) => CredentialChange::Register {
            registration,
            envelope,
        },
        None => CredentialChange::Save(envelope),
    };
    send_change(change)
}

pub(crate) fn send_change(change: CredentialChange) -> Result<()> {
    let writer = crate::global_context::credential_writer()?;
    let local = crate::machine::Machine::load_or_init()?;
    let commit = if writer == local.id() {
        apply_change(change)?
    } else {
        let client = crate::commands::federated::DaemonClient::load_fleet()?;
        #[derive(Deserialize)]
        struct Response {
            payload: Receipt,
        }
        #[derive(Deserialize)]
        struct Receipt {
            commit: String,
        }
        let response: Response = client.post_json_with_timeout(
            &format!("/api/machines/{writer}/account-credential"),
            &change,
            std::time::Duration::from_secs(60),
        )?;
        response.payload.commit
    };
    println!("Published account change in context {commit}");
    Ok(())
}

pub(crate) fn apply_change(change: CredentialChange) -> Result<String> {
    let repo = crate::global_context::context_repo()?;
    let registry = repo.join(REGISTRY_SOURCE);
    if crate::global_context::credential_writer()? != crate::machine::Machine::load_or_init()?.id()
    {
        bail!("account changes must be delivered to the context writer");
    }
    match change {
        CredentialChange::Save(envelope) => store_snapshot_with(&envelope, |envelope| {
            crate::global_context::publish_account_change(&[(
                repository_credential(&repo, &envelope.provider, &envelope.account),
                Some(serde_json::to_vec_pretty(envelope)?),
            )])
        }),
        CredentialChange::Register {
            registration,
            envelope,
        } => {
            validate_portable_home(&registration.home)?;
            store_snapshot_with(&envelope, |envelope| {
                let _git = crate::global_context::ContextLock::acquire("git")?;
                let (document, mut config) = read_registry(&registry)?;
                let settings = config
                    .providers
                    .entry(envelope.provider.clone())
                    .or_default();
                if settings
                    .accounts
                    .get(&envelope.account)
                    .and_then(Option::as_ref)
                    .is_some_and(|previous| previous.home != registration.home)
                {
                    bail!(
                        "{} {} is already registered with another home",
                        envelope.provider,
                        envelope.account
                    );
                }
                settings.accounts.insert(
                    envelope.account.clone(),
                    Some(RegistryProfile {
                        home: registration.home,
                        display_email: registration.display_email,
                    }),
                );
                if registration.make_default {
                    settings.default_account = Some(envelope.account.clone());
                }
                crate::global_context::publish_registry_change_locked(&[
                    (registry, Some(write_registry(document, &config)?)),
                    (
                        repository_credential(&repo, &envelope.provider, &envelope.account),
                        Some(serde_json::to_vec_pretty(envelope)?),
                    ),
                ])
            })
        }
        CredentialChange::Select {
            provider,
            default_account,
        } => {
            let provider = AccountProvider::parse(&provider)?;
            let _git = crate::global_context::ContextLock::acquire("git")?;
            let cfg = crate::config_engine::refresh_runtime_global_snapshot()?;
            let selected =
                crate::accounts::configured_account(cfg.as_ref(), &provider, &default_account)?;
            let (document, mut config) = read_registry(&registry)?;
            config
                .providers
                .entry(provider.as_str().into())
                .or_default()
                .default_account = Some(selected);
            crate::global_context::publish_registry_change_locked(&[(
                registry,
                Some(write_registry(document, &config)?),
            )])
        }
        CredentialChange::Remove { provider, account } => {
            let provider = crate::accounts::AccountProvider::parse(&provider)?;
            crate::commands::account::validate_account_name(&account)?;
            let _git = crate::global_context::ContextLock::acquire("git")?;
            let (document, mut config) = read_registry(&registry)?;
            let settings = config
                .providers
                .entry(provider.as_str().to_string())
                .or_default();
            let cfg = crate::config_engine::refresh_runtime_global_snapshot()?;
            crate::accounts::configured_account(cfg.as_ref(), &provider, &account)?;
            let configured = &cfg
                .engine
                .as_ref()
                .context("missing configuration")?
                .value
                .accounts
                .providers[provider.as_str()];
            if settings
                .default_account
                .as_ref()
                .or(configured.default_account.as_ref())
                .is_none_or(|active| active == &account)
            {
                settings.default_account = configured
                    .accounts
                    .keys()
                    .find(|name| *name != &account)
                    .cloned();
            }
            settings.accounts.insert(account.clone(), None);
            crate::global_context::publish_registry_change_locked(&[
                (registry, Some(write_registry(document, &config)?)),
                (
                    repository_credential(&repo, provider.as_str(), &account),
                    None,
                ),
            ])
        }
    }
}

fn repository_credential(repo: &Path, provider: &str, account: &str) -> PathBuf {
    repo.join("accounts")
        .join(provider)
        .join(format!("{account}.json"))
}

fn read_registry(path: &Path) -> Result<(serde_json::Value, RegistryAccounts)> {
    let document = match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", path.display()))?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let accounts = match document.get("accounts") {
        Some(accounts) => serde_json::from_value(accounts.clone())
            .with_context(|| format!("read accounts in {}", path.display()))?,
        None => RegistryAccounts::default(),
    };
    Ok((document, accounts))
}

fn write_registry(mut document: serde_json::Value, accounts: &RegistryAccounts) -> Result<Vec<u8>> {
    document
        .as_object_mut()
        .context("fleet.json must hold an object")?
        .insert("accounts".into(), serde_json::to_value(accounts)?);
    Ok(serde_json::to_vec_pretty(&document)?)
}

pub(crate) fn validate_portable_home(home: &str) -> Result<()> {
    if !home.strip_prefix("~/").is_some_and(|relative| {
        !relative.is_empty()
            && !relative.contains(['\\', '$', '\0'])
            && relative
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
    }) {
        bail!("fleet account home must be a path under the login home, written as ~/<path>");
    }
    Ok(())
}

#[cfg(test)]
fn store_snapshot(envelope: &CredentialFile) -> Result<()> {
    store_snapshot_with(envelope, |envelope| {
        let relative = PathBuf::from(&envelope.provider).join(format!("{}.json", envelope.account));
        write_synced_json(&relative, envelope)
    })
}

fn store_snapshot_with<T>(
    envelope: &CredentialFile,
    write: impl FnOnce(&CredentialFile) -> Result<T>,
) -> Result<T> {
    crate::commands::account::validate_account_name(&envelope.account)?;
    let local = crate::machine::Machine::load_or_init()?;
    if crate::global_context::credential_writer()? != local.id() {
        bail!("account credential saves must be delivered to the context writer");
    }
    let provider = supported_provider(&envelope.provider)?;
    validate_credential_file(envelope, provider.as_str(), &envelope.account)?;
    let key = read_local_key()?;
    for file in std::iter::once(envelope).chain(&envelope.companions) {
        let plaintext = open_credential(file, &provider, &envelope.account, &key)?;
        validate_credential_plaintext(
            &plaintext,
            &provider,
            &envelope.account,
            &file.credential_file,
        )?;
    }
    if provider.adapter() == AccountAdapter::Codex {
        return crate::codex_refresh::adopt_saved_login_with(envelope, write);
    }
    write(envelope)
}

pub(crate) fn codex_snapshot(account: &str) -> Result<Option<CredentialFile>> {
    let path = credential_path(&AccountProvider::named("codex"), account)?;
    if !path.is_file() {
        return Ok(None);
    }
    let envelope: CredentialFile = crate::paths::read_json(&path)?;
    validate_credential_file(&envelope, "codex", account)?;
    Ok(Some(envelope))
}

pub(crate) fn open_codex_snapshot(
    envelope: &CredentialFile,
    account: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    validate_credential_file(envelope, "codex", account)?;
    let provider = AccountProvider::named("codex");
    open_credential(envelope, &provider, account, &*read_local_key()?)
}

pub(crate) fn seal_codex_snapshot(account: &str, plaintext: &[u8]) -> Result<CredentialFile> {
    let provider = AccountProvider::named("codex");
    seal_credential(
        &provider,
        account,
        "auth.json",
        plaintext,
        &*read_local_key()?,
    )
}

pub(crate) fn write_codex_snapshot(envelope: &CredentialFile) -> Result<()> {
    write_synced_json(
        &Path::new("codex").join(format!("{}.json", envelope.account)),
        envelope,
    )
}

#[cfg(test)]
pub(crate) fn write_test_vault_key() {
    write_local_key(&[7_u8; KEY_BYTES]).unwrap();
}

pub(crate) fn codex_chain_dir() -> Result<PathBuf> {
    Ok(crate::global_context::context_state()?
        .join("account-credentials")
        .join("codex-chains"))
}

fn open_credential(
    file: &CredentialFile,
    provider: &AccountProvider,
    account: &str,
    key: &[u8; KEY_BYTES],
) -> Result<Zeroizing<Vec<u8>>> {
    let nonce = decode_array::<NONCE_BYTES>("credential nonce", &file.nonce)?;
    let ciphertext = BASE64
        .decode(&file.ciphertext)
        .context("decode credential ciphertext")?;
    let plaintext = Zeroizing::new(decrypt(
        key,
        &nonce,
        &ciphertext,
        &credential_aad(provider, account, &file.credential_file),
    )?);
    if crate::crypto::sha256_hex(&*plaintext) != file.plaintext_sha256 {
        bail!("decrypted credential hash does not match its envelope");
    }
    Ok(plaintext)
}

fn seal_credential(
    provider: &AccountProvider,
    account: &str,
    file_name: &str,
    plaintext: &[u8],
    vault_key: &[u8; KEY_BYTES],
) -> Result<CredentialFile> {
    validate_credential_plaintext(plaintext, provider, account, file_name)?;
    let nonce = random_nonce()?;
    let ciphertext = encrypt(
        vault_key,
        &nonce,
        plaintext,
        &credential_aad(provider, account, file_name),
    )?;
    Ok(CredentialFile {
        version: CREDENTIAL_VERSION,
        provider: provider.as_str().to_string(),
        account: account.to_string(),
        credential_file: file_name.to_string(),
        source_machine_id: crate::machine::Machine::load_or_init()?.id().to_string(),
        updated_at_ms: crate::session::now_ms(),
        cipher: "xchacha20poly1305".to_string(),
        nonce: BASE64.encode(nonce),
        ciphertext: BASE64.encode(ciphertext),
        plaintext_sha256: crate::crypto::sha256_hex(plaintext),
        companions: Vec::new(),
    })
}

pub(crate) fn restore_revoked_codex_account(account: &str, home: &Path) -> Result<bool> {
    let provider = AccountProvider::named("codex");
    if !snapshot_present(&provider, account) || !vault_unlocked() {
        return Ok(false);
    }
    let envelope: CredentialFile = crate::paths::read_json(&credential_path(&provider, account)?)?;
    validate_credential_file(&envelope, provider.as_str(), account)?;
    let key = read_local_key()?;
    let plaintext = open_credential(&envelope, &provider, account, &key)?;
    if read_home_credential(home, &envelope.credential_file)?
        .is_some_and(|existing| existing.as_slice() == plaintext.as_slice())
    {
        return Ok(false);
    }
    restore_snapshot(&envelope, &provider, account, home, &key, true, true)?;
    Ok(true)
}

pub(crate) fn reconcile_installed_snapshots() -> Result<()> {
    let _apply = crate::global_context::ContextLock::acquire("apply")?;
    reconcile_installed_snapshots_locked(None)
}

pub(crate) fn reconcile_installed_snapshots_locked(previous_store: Option<&Path>) -> Result<()> {
    if !vault_unlocked() {
        return Ok(());
    }
    let config = crate::config_engine::runtime_global_snapshot()?;
    let key = read_local_key()?;
    let mut errors = Vec::new();
    for name in config.configured_provider_names() {
        let provider = AccountProvider::parse(&name)?;
        for account in config.configured_account_names(&provider) {
            let Some(settings) = config
                .engine
                .as_ref()
                .and_then(|engine| engine.value.accounts.providers.get(&name))
                .and_then(|settings| settings.accounts.get(&account))
            else {
                continue;
            };
            if let Err(error) = (|| -> Result<()> {
                let path = credential_path(&provider, &account)?;
                let bytes = match fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(error) => {
                        return Err(error).with_context(|| format!("read {}", path.display()));
                    }
                };
                let envelope: CredentialFile = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", path.display()))?;
                let home = PathBuf::from(crate::accounts::expand_configured_account_home(
                    &settings.home.to_string_lossy(),
                )?);
                let previous = previous_store
                    .and_then(|root| {
                        fs::read(root.join(&name).join(format!("{account}.json"))).ok()
                    })
                    .and_then(|bytes| serde_json::from_slice::<CredentialFile>(&bytes).ok());
                reconcile_snapshot(
                    &envelope,
                    previous.as_ref(),
                    &provider,
                    &account,
                    &home,
                    &key,
                )
            })() {
                errors.push(format!("{name} {account}: {error:#}"));
            }
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(())
}

fn reconcile_snapshot(
    envelope: &CredentialFile,
    previously_deployed: Option<&CredentialFile>,
    provider: &AccountProvider,
    account: &str,
    home: &Path,
    key: &[u8; KEY_BYTES],
) -> Result<()> {
    validate_credential_file(envelope, provider.as_str(), account)?;
    if !home.is_absolute() {
        bail!("account home must be absolute: {}", home.display());
    }
    let generation = |snapshot: &CredentialFile| {
        let mut generation = vec![home.to_string_lossy().into_owned()];
        for file in std::iter::once(snapshot).chain(&snapshot.companions) {
            generation.push(file.credential_file.clone());
            generation.push(file.plaintext_sha256.clone());
        }
        crate::crypto::sha256_hex(serde_json::to_vec(&generation).expect("serialize strings"))
    };
    let digest = generation(envelope);
    let mut missing = false;
    for file in std::iter::once(envelope).chain(&envelope.companions) {
        missing |= read_home_credential(home, &file.credential_file)?.is_none();
    }
    let receipt = crate::global_context::context_state()?
        .join("account-credentials")
        .join("restored")
        .join(provider.as_str())
        .join(account);
    let previous = match fs::read_to_string(&receipt) {
        Ok(value) => Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("read {}", receipt.display())),
    };
    if previous.as_deref() == Some(&digest) && !missing {
        return Ok(());
    }
    let unchanged_from_prior_deploy = previous.is_none()
        && !missing
        && previously_deployed.is_some_and(|snapshot| generation(snapshot) == digest);
    if unchanged_from_prior_deploy
        || restore_snapshot(envelope, provider, account, home, key, true, true)?.is_some()
    {
        crate::paths::atomic_write_private(&receipt, digest.as_bytes())?;
    }
    Ok(())
}

pub(crate) fn vault_unlocked() -> bool {
    read_local_key().is_ok()
}

pub(crate) fn snapshot_present(provider: &AccountProvider, account: &str) -> bool {
    credential_path(provider, account)
        .map(|path| path.is_file())
        .unwrap_or(false)
}

fn restore_snapshot(
    envelope: &CredentialFile,
    provider: &AccountProvider,
    account: &str,
    home: &Path,
    vault_key: &[u8; KEY_BYTES],
    force: bool,
    quiet: bool,
) -> Result<Option<bool>> {
    validate_credential_file(envelope, provider.as_str(), account)?;
    let files = std::iter::once(envelope)
        .chain(&envelope.companions)
        .map(|file| {
            Ok((
                file.credential_file.clone(),
                open_credential(file, provider, account, vault_key)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    install_files(provider, account, home, files, force, quiet)
}

pub(crate) fn install_login(
    provider: &AccountProvider,
    account: &str,
    source: &Path,
    home: &Path,
) -> Result<()> {
    let (name, primary, mut files) = read_provider_credentials(provider, source)?;
    files.insert(0, (name, primary));
    install_files(provider, account, home, files, true, true)?
        .context("sign-in was not installed")?;
    Ok(())
}

fn install_files(
    provider: &AccountProvider,
    account: &str,
    home: &Path,
    credentials: Vec<(String, Zeroizing<Vec<u8>>)>,
    force: bool,
    quiet: bool,
) -> Result<Option<bool>> {
    let primary = credentials[0].0.clone();
    let mut files = Vec::new();
    for (name, plaintext) in credentials {
        validate_credential_plaintext(&plaintext, provider, account, &name)?;
        let destination = home.join(&name);
        let existing = read_home_credential(home, &name)?;
        if existing
            .as_deref()
            .is_some_and(|bytes| bytes != plaintext.as_slice())
            && !force
        {
            bail!(
                "{} already contains a different credential; rerun with --force to replace it",
                destination.display()
            );
        }
        files.push((destination, plaintext, existing));
    }
    let (destination, plaintext, existing_file) = &files[0];
    let primary_b64 = BASE64.encode(plaintext.as_slice());
    let check = crate::scripts::harness_credentials(
        provider.as_str(),
        &crate::scripts::HarnessCredentialsRequest {
            action: Some(crate::scripts::HarnessCredentialsAction::CheckRestore),
            account: Some(account),
            home: Some(home),
            primary_file: Some(&primary),
            content_base64: Some(&primary_b64),
            force,
            ..Default::default()
        },
    )?
    .unwrap_or_default();
    if let Some(skip_reason) = check.skip_reason {
        if !quiet {
            println!("{skip_reason}");
        }
        return Ok(None);
    }
    if let Some(conflict) = check.conflict {
        bail!("{conflict}");
    }
    let has_keychain_item = check.has_keychain_item;
    for (index, (destination, plaintext, _)) in files.iter().enumerate() {
        if let Err(error) = crate::paths::atomic_write_private(destination, plaintext) {
            for (previous, _, existing) in files[..index].iter().rev() {
                match existing {
                    Some(bytes) => crate::paths::atomic_write_private(previous, bytes),
                    None => fs::remove_file(previous)
                        .with_context(|| format!("remove {}", previous.display())),
                }
                .context("roll back partially restored account credential")?;
            }
            return Err(error).context("restore account credential snapshot");
        }
    }
    if has_keychain_item
        && let Err(error) = crate::scripts::harness_credentials(
            provider.as_str(),
            &crate::scripts::HarnessCredentialsRequest {
                action: Some(crate::scripts::HarnessCredentialsAction::AfterRestore),
                account: Some(account),
                home: Some(home),
                primary_file: Some(&primary),
                ..Default::default()
            },
        )
    {
        let rollback = match existing_file.as_deref() {
            Some(bytes) => crate::paths::atomic_write_private(destination, bytes),
            None => fs::remove_file(destination)
                .with_context(|| format!("remove {}", destination.display())),
        };
        if let Err(rollback) = rollback {
            bail!(
                "remove prior Keychain credential failed: {error:#}; restore {} failed: {rollback:#}",
                destination.display()
            );
        }
        return Err(error).context("remove prior Keychain credential");
    }
    // the files changed, so the stored health describes a gone credential; without this a stale sign-out keeps routing refusing until a manual refresh.
    let reset = crate::accounts::invalidate_restored_account_status(provider, account)?;
    if !quiet {
        println!(
            "restored {} credential for {} into {}",
            provider.as_str(),
            account,
            destination.display()
        );
    }
    if reset && !quiet {
        println!(
            "{} {}: health reset to unknown until the next refresh; back in automatic routing",
            provider.as_str(),
            account
        );
    }
    Ok(Some(reset))
}

fn supported_provider(raw: &str) -> Result<AccountProvider> {
    let provider = AccountProvider::parse(raw)?;
    anyhow::ensure!(
        crate::scripts::has_account_harness(provider.as_str()),
        "`{}` has no account credential hook",
        provider.as_str()
    );
    Ok(provider)
}

type ProviderCredentialPayload = (
    String,
    Zeroizing<Vec<u8>>,
    Vec<(String, Zeroizing<Vec<u8>>)>,
);

fn read_provider_credentials(
    provider: &AccountProvider,
    home: &Path,
) -> Result<ProviderCredentialPayload> {
    let result = crate::scripts::harness_credentials(
        provider.as_str(),
        &crate::scripts::HarnessCredentialsRequest {
            action: Some(crate::scripts::HarnessCredentialsAction::Read),
            home: Some(home),
            ..Default::default()
        },
    )?
    .with_context(|| format!("harness script for {} is unavailable", provider.as_str()))?;
    let primary = result.primary.with_context(|| {
        format!(
            "no {} credential found for {}; log in to this account first",
            provider.as_str(),
            home.display()
        )
    })?;
    let primary_bytes = Zeroizing::new(
        BASE64
            .decode(&primary.content_base64)
            .context("decode harness credential primary bytes")?,
    );
    let mut companions = Vec::with_capacity(result.companions.len());
    for companion in result.companions {
        let bytes = Zeroizing::new(
            BASE64
                .decode(&companion.content_base64)
                .context("decode harness credential companion bytes")?,
        );
        companions.push((companion.path, bytes));
    }
    Ok((primary.path, primary_bytes, companions))
}

fn read_home_credential(home: &Path, file: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let path = home.join(file);
    for parent in path
        .ancestors()
        .skip(1)
        .take_while(|parent| *parent != home)
    {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                bail!(
                    "credential parent is not a regular directory: {}",
                    parent.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", parent.display()));
            }
        }
    }
    read_regular_credential_file(&path)
}

fn read_regular_credential_file(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("credential path is a symlink: {}", path.display())
        }
        Ok(metadata) if !metadata.is_file() => {
            bail!("credential path is not a regular file: {}", path.display())
        }
        Ok(_) => Ok(Some(Zeroizing::new(
            fs::read(path).with_context(|| format!("read {}", path.display()))?,
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn validate_credential_plaintext(
    bytes: &[u8],
    provider: &AccountProvider,
    account: &str,
    file_name: &str,
) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_CREDENTIAL_BYTES {
        bail!(
            "{} {} credential size must be between 1 byte and {MAX_CREDENTIAL_BYTES} bytes",
            provider.as_str(),
            account
        );
    }
    // keep file-credential boundary validation in pure Rust so high-frequency Codex OAuth token rotations never spawn bun.
    match provider.adapter() {
        AccountAdapter::Codex
        | AccountAdapter::Opencode
        | AccountAdapter::Grok
        | AccountAdapter::Muse => {
            if provider.adapter() == AccountAdapter::Muse {
                let value: serde_json::Value = serde_json::from_slice(bytes)
                    .map_err(|_| anyhow!("parse Muse credential JSON"))?;
                let meta = value
                    .pointer("/providers/meta")
                    .context("Muse credential has no meta provider")?;
                if meta.get("storage").and_then(serde_json::Value::as_str) == Some("keychain") {
                    bail!(
                        "Muse snapshot contains a Keychain pointer; save it again on the logged-in source Mac"
                    );
                }
                if !["access_token", "api_key"].iter().any(|key| {
                    meta.get(key)
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                }) {
                    bail!("Muse credential must contain an access token or API key");
                }
            }
            if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
                bail!(
                    "{} {} credential must be a JSON object",
                    provider.as_str(),
                    account
                );
            }
            let mut deserializer = serde_json::Deserializer::from_slice(bytes);
            IgnoredAny::deserialize(&mut deserializer)
                .map_err(|_| anyhow!("parse {} {} credential JSON", provider.as_str(), account))?;
            deserializer
                .end()
                .map_err(|_| anyhow!("parse {} {} credential JSON", provider.as_str(), account))?;
            return Ok(());
        }
        AccountAdapter::Claude | AccountAdapter::Agy | AccountAdapter::Unsupported => {}
    }
    let encoded = BASE64.encode(bytes);
    let result = crate::scripts::harness_credentials(
        provider.as_str(),
        &crate::scripts::HarnessCredentialsRequest {
            action: Some(crate::scripts::HarnessCredentialsAction::Validate),
            account: Some(account),
            file: Some(file_name),
            content_base64: Some(&encoded),
            ..Default::default()
        },
    )?
    .with_context(|| format!("harness script for {} is unavailable", provider.as_str()))?;
    if result.valid != Some(true) {
        bail!(
            "{} {} {}",
            provider.as_str(),
            account,
            result
                .error
                .unwrap_or_else(|| "credential validation failed".to_string())
        );
    }
    Ok(())
}

fn wrap_vault_key(password: &[u8], vault_key: &[u8; KEY_BYTES]) -> Result<VaultFile> {
    let mut salt = [0_u8; SALT_BYTES];
    OsRng
        .try_fill_bytes(&mut salt)
        .map_err(|error| anyhow!("operating-system CSPRNG failed: {error}"))?;
    let derived = derive_password_key(password, &salt)?;
    let nonce = random_nonce()?;
    let wrapped_key = encrypt(&derived, &nonce, vault_key, VAULT_AAD)?;
    Ok(VaultFile {
        version: VAULT_VERSION,
        kdf: "argon2id".to_string(),
        salt: BASE64.encode(salt),
        memory_kib: ARGON_MEMORY_KIB,
        iterations: ARGON_ITERATIONS,
        parallelism: ARGON_PARALLELISM,
        cipher: "xchacha20poly1305".to_string(),
        nonce: BASE64.encode(nonce),
        wrapped_key: BASE64.encode(wrapped_key),
    })
}

fn unwrap_vault_key(password: &[u8], vault: &VaultFile) -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    validate_vault_file(vault)?;
    let salt = decode_array::<SALT_BYTES>("vault salt", &vault.salt)?;
    let nonce = decode_array::<NONCE_BYTES>("vault nonce", &vault.nonce)?;
    let wrapped_key = BASE64
        .decode(&vault.wrapped_key)
        .context("decode wrapped vault key")?;
    let derived = derive_password_key_with_params(
        password,
        &salt,
        vault.memory_kib,
        vault.iterations,
        vault.parallelism,
    )?;
    let key = decrypt(&derived, &nonce, &wrapped_key, VAULT_AAD).map_err(|_| {
        anyhow!("account credential password is incorrect or vault metadata was changed")
    })?;
    let key: [u8; KEY_BYTES] = key
        .try_into()
        .map_err(|_| anyhow!("wrapped account credential vault key must be {KEY_BYTES} bytes"))?;
    Ok(Zeroizing::new(key))
}

fn derive_password_key(password: &[u8], salt: &[u8; SALT_BYTES]) -> Result<Zeroizing<[u8; 32]>> {
    derive_password_key_with_params(
        password,
        salt,
        ARGON_MEMORY_KIB,
        ARGON_ITERATIONS,
        ARGON_PARALLELISM,
    )
}

fn derive_password_key_with_params(
    password: &[u8],
    salt: &[u8; SALT_BYTES],
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
) -> Result<Zeroizing<[u8; 32]>> {
    if password.is_empty() {
        bail!("account credential password must not be empty");
    }
    let params = Params::new(memory_kib, iterations, parallelism, Some(KEY_BYTES))
        .map_err(|error| anyhow!("invalid account credential KDF parameters: {error}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; KEY_BYTES]);
    argon2
        .hash_password_into(password, salt, key.as_mut())
        .map_err(|error| anyhow!("derive account credential key: {error}"))?;
    Ok(key)
}

fn encrypt(
    key: &[u8; KEY_BYTES],
    nonce: &[u8; NONCE_BYTES],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    crate::crypto::xchacha20_poly1305(true, key, nonce, plaintext, aad)
        .map_err(|_| anyhow!("encrypt account credential"))
}

fn decrypt(
    key: &[u8; KEY_BYTES],
    nonce: &[u8; NONCE_BYTES],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    crate::crypto::xchacha20_poly1305(false, key, nonce, ciphertext, aad).map_err(|_| {
        anyhow!("encrypted account credential is damaged or belongs to another account")
    })
}

fn random_nonce() -> Result<[u8; NONCE_BYTES]> {
    let mut nonce = [0_u8; NONCE_BYTES];
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|error| anyhow!("operating-system CSPRNG failed: {error}"))?;
    Ok(nonce)
}

fn credential_aad(provider: &AccountProvider, account: &str, file: &str) -> Vec<u8> {
    format!(
        "team-machine-account-credential-v1\0{}\0{account}\0{file}",
        provider.as_str()
    )
    .into_bytes()
}

fn read_new_password() -> Result<Zeroizing<String>> {
    let first = read_password("New account credential password: ")?;
    let second = read_password("Confirm account credential password: ")?;
    if first != second {
        bail!("account credential passwords do not match");
    }
    Ok(first)
}

fn read_password(prompt: &str) -> Result<Zeroizing<String>> {
    let password =
        rpassword::prompt_password(prompt).context("read account credential password")?;
    if password.is_empty() {
        bail!("account credential password must not be empty");
    }
    Ok(Zeroizing::new(password))
}

fn ensure_context_checkout() -> Result<()> {
    let manifest = crate::global_context::manifest_path()?;
    if !manifest.is_file() {
        bail!(
            "Team Machine context is not initialized at {}; set up context before saving account credentials",
            manifest.display()
        );
    }
    Ok(())
}

fn accounts_dir() -> Result<PathBuf> {
    Ok(crate::global_context::context_state()?
        .join("account-credentials")
        .join("envelopes"))
}

fn repository_accounts_dir() -> Result<PathBuf> {
    Ok(crate::global_context::context_repo()?.join("accounts"))
}

fn vault_path() -> Result<PathBuf> {
    Ok(accounts_dir()?.join("vault.json"))
}

fn local_key_path() -> Result<PathBuf> {
    Ok(crate::global_context::context_state()?
        .join("account-credentials")
        .join("vault-key"))
}

/// when the account's saved credential last changed; `None` without one.
pub(crate) fn credential_updated_at_ms(provider: &AccountProvider, account: &str) -> Option<u64> {
    #[derive(Deserialize)]
    struct Stamp {
        updated_at_ms: u64,
    }
    let path = credential_path(provider, account).ok()?;
    crate::paths::read_json_opt::<Stamp>(&path)
        .ok()
        .flatten()
        .map(|stamp| stamp.updated_at_ms)
}

fn credential_path(provider: &AccountProvider, account: &str) -> Result<PathBuf> {
    crate::commands::account::validate_account_name(account)?;
    Ok(accounts_dir()?
        .join(provider.as_str())
        .join(format!("{account}.json")))
}

fn write_synced_json(relative: &Path, value: &impl Serialize) -> Result<()> {
    let _git_lock = crate::global_context::ContextLock::acquire("git")?;
    let _lock = crate::global_context::ContextLock::acquire("apply")?;
    let mut bytes = serde_json::to_vec_pretty(value).context("serialize account credential")?;
    bytes.push(b'\n');
    crate::paths::atomic_write_private(&accounts_dir()?.join(relative), &bytes)?;
    crate::paths::atomic_write_private(&repository_accounts_dir()?.join(relative), &bytes)
}

fn read_vault() -> Result<VaultFile> {
    let path = vault_path()?;
    crate::paths::read_json(&path).with_context(|| {
        format!(
            "read account credential vault {}; run `tm context update` or initialize it first",
            path.display()
        )
    })
}

fn read_local_key() -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    let path = local_key_path()?;
    let bytes = fs::read(&path).with_context(|| {
        format!(
            "account credential vault is locked; run `tm setup` ({})",
            path.display()
        )
    })?;
    let key: [u8; KEY_BYTES] = bytes
        .try_into()
        .map_err(|_| anyhow!("local account credential vault key must be {KEY_BYTES} bytes"))?;
    Ok(Zeroizing::new(key))
}

fn write_local_key(key: &[u8; KEY_BYTES]) -> Result<()> {
    crate::paths::atomic_write_private(&local_key_path()?, key)
}

fn decode_array<const N: usize>(label: &str, raw: &str) -> Result<[u8; N]> {
    BASE64
        .decode(raw)
        .with_context(|| format!("decode {label}"))?
        .try_into()
        .map_err(|_| anyhow!("{label} must be {N} bytes"))
}

fn validate_vault_file(vault: &VaultFile) -> Result<()> {
    if vault.version != VAULT_VERSION
        || vault.kdf != "argon2id"
        || vault.cipher != "xchacha20poly1305"
        || vault.memory_kib != ARGON_MEMORY_KIB
        || vault.iterations != ARGON_ITERATIONS
        || vault.parallelism != ARGON_PARALLELISM
    {
        bail!("unsupported account credential vault format");
    }
    decode_array::<SALT_BYTES>("vault salt", &vault.salt)?;
    decode_array::<NONCE_BYTES>("vault nonce", &vault.nonce)?;
    let wrapped = BASE64
        .decode(&vault.wrapped_key)
        .context("decode wrapped vault key")?;
    if wrapped.len() != KEY_BYTES + 16 {
        bail!("wrapped vault key has an invalid length");
    }
    Ok(())
}

fn describe_harness_files(provider: &str) -> Result<Option<(Vec<String>, Vec<String>)>> {
    // keep file-credential file tables in pure Rust so high-frequency Codex OAuth refresh paths never spawn bun.
    match provider {
        "codex" | "opencode" | "grok" => {
            return Ok(Some((vec!["auth.json".to_string()], Vec::new())));
        }
        "muse" => {
            return Ok(Some((vec![MUSE_AUTH_FILE.to_string()], Vec::new())));
        }
        _ => {}
    }
    if !AccountProvider::parse(provider).is_ok_and(|parsed| parsed.as_str() == provider) {
        return Ok(None);
    }
    let Some(described) = crate::scripts::harness_credentials(
        provider,
        &crate::scripts::HarnessCredentialsRequest {
            action: Some(crate::scripts::HarnessCredentialsAction::Describe),
            ..Default::default()
        },
    )?
    else {
        return Ok(None);
    };
    Ok(Some((described.primary_files, described.companion_files)))
}

fn validate_credential_file(
    credential: &CredentialFile,
    expected_provider: &str,
    expected_account: &str,
) -> Result<()> {
    let (primary_files, expected_companions) = describe_harness_files(expected_provider)?
        .ok_or_else(|| anyhow!("unsupported encrypted account credential provider"))?;
    validate_credential_metadata(
        credential,
        expected_provider,
        expected_account,
        &primary_files,
        &expected_companions,
    )?;
    if !primary_files
        .iter()
        .any(|f| f == &credential.credential_file)
    {
        bail!(
            "encrypted {expected_provider} credential must target one of its primary credential files"
        );
    }
    if credential.companions.len() != expected_companions.len() {
        bail!("encrypted account credential contains unexpected companion files");
    }
    for (companion, expected_file) in credential.companions.iter().zip(&expected_companions) {
        if companion.credential_file != *expected_file || !companion.companions.is_empty() {
            bail!("encrypted account credential contains unexpected companion files");
        }
        validate_credential_metadata(
            companion,
            expected_provider,
            expected_account,
            &primary_files,
            &expected_companions,
        )?;
    }
    Ok(())
}

fn validate_credential_metadata(
    credential: &CredentialFile,
    expected_provider: &str,
    expected_account: &str,
    primary_files: &[String],
    companion_files: &[String],
) -> Result<()> {
    if credential.version != CREDENTIAL_VERSION
        || credential.cipher != "xchacha20poly1305"
        || credential.provider != expected_provider
        || credential.account != expected_account
    {
        bail!("encrypted account credential metadata does not match its path");
    }
    if credential.credential_file.contains(['\\', ':', '\0'])
        || credential
            .credential_file
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        bail!("encrypted account credential path must stay inside the account home");
    }
    let allowed = primary_files
        .iter()
        .chain(companion_files)
        .any(|file| file == &credential.credential_file);
    if !allowed {
        bail!("encrypted account credential targets an unexpected provider file");
    }
    crate::paths::validate_machine_id(&credential.source_machine_id)
        .context("encrypted account credential has an invalid source machine id")?;
    decode_array::<NONCE_BYTES>("credential nonce", &credential.nonce)?;
    let ciphertext_bytes = BASE64
        .decode(&credential.ciphertext)
        .context("decode credential ciphertext")?;
    if !(16..=MAX_CREDENTIAL_BYTES + 16).contains(&ciphertext_bytes.len()) {
        bail!("credential ciphertext has an invalid length");
    }
    if credential.plaintext_sha256.len() != 64
        || !credential
            .plaintext_sha256
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        bail!("credential plaintext hash is invalid");
    }
    Ok(())
}

/// keeps the account-owned top-level directory closed to arbitrary files while ordinary context validation still scans every envelope for leaked secret patterns.
pub(crate) fn validate_context_accounts(repo: &Path) -> Result<()> {
    validated_context_account_paths(&repo.join("accounts")).map(|_| ())
}

fn validated_context_account_paths(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    if !root.is_dir() {
        bail!("context accounts path must be a directory");
    }
    let vault_path = root.join("vault.json");
    let vault: VaultFile = crate::paths::read_json(&vault_path)
        .with_context(|| format!("context accounts require {}", vault_path.display()))?;
    validate_vault_file(&vault)?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name == "vault.json" || name == "pin.json") && entry.file_type()?.is_file() {
            paths.push(path);
            continue;
        }
        if !entry.file_type()?.is_dir()
            || !supported_provider(&name).is_ok_and(|provider| provider.as_str() == name)
        {
            bail!(
                "context accounts contains unsupported path {}",
                path.display()
            );
        }
        for credential in fs::read_dir(&path)? {
            let credential = credential?;
            let credential_path = credential.path();
            if !credential.file_type()?.is_file()
                || credential_path.extension().and_then(|value| value.to_str()) != Some("json")
            {
                bail!(
                    "context accounts contains unsupported path {}",
                    credential_path.display()
                );
            }
            let account = credential_path
                .file_stem()
                .and_then(|value| value.to_str())
                .context("context account credential filename is not UTF-8")?;
            crate::commands::account::validate_account_name(account)?;
            let envelope: CredentialFile = crate::paths::read_json(&credential_path)?;
            validate_credential_file(&envelope, &name, account)?;
            paths.push(credential_path);
        }
    }
    Ok(paths)
}

pub(crate) fn context_bundle_files(
    repo: &Path,
) -> Result<Vec<crate::global_context::BundleAccountFile>> {
    let root = repo.join("accounts");
    let mut paths = validated_context_account_paths(&root)?;
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            let relative_path = path
                .strip_prefix(&root)
                .context("context account file escaped its root")?
                .to_string_lossy()
                .replace('\\', "/");
            Ok(crate::global_context::BundleAccountFile {
                relative_path,
                sha256: crate::crypto::sha256_hex(&bytes),
                bytes: BASE64.encode(bytes),
            })
        })
        .collect()
}

pub(crate) fn validate_context_bundle_files(
    files: &[crate::global_context::BundleAccountFile],
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut decoded = Vec::with_capacity(files.len());
    for file in files {
        if !seen.insert(file.relative_path.clone()) {
            bail!(
                "context bundle contains duplicate account file {}",
                file.relative_path
            );
        }
        let bytes = BASE64
            .decode(&file.bytes)
            .context("decode context account credential file")?;
        if crate::crypto::sha256_hex(&bytes) != file.sha256 {
            bail!(
                "context account credential hash mismatch for {}",
                file.relative_path
            );
        }
        decoded.push((file.relative_path.as_str(), bytes));
    }
    let vault = decoded
        .iter()
        .find(|(path, _)| *path == "vault.json")
        .context("context account credential bundle has no vault.json")?;
    validate_vault_file(
        &serde_json::from_slice(&vault.1).context("parse bundled account credential vault")?,
    )?;
    for (path, bytes) in decoded {
        if path == "vault.json" || path == "pin.json" {
            continue;
        }
        let mut parts = path.split('/');
        let provider = parts.next().unwrap_or_default();
        let file = parts.next().unwrap_or_default();
        if parts.next().is_some() {
            bail!("context account bundle contains unsupported path {path}");
        }
        let account = file
            .strip_suffix(".json")
            .context("context account credential must end in .json")?;
        crate::commands::account::validate_account_name(account)?;
        let envelope: CredentialFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse bundled account credential {path}"))?;
        validate_credential_file(&envelope, provider, account)?;
    }
    Ok(())
}

pub(crate) struct ContextBundleSwap {
    root: PathBuf,
    backup: Option<PathBuf>,
}

impl ContextBundleSwap {
    pub(crate) fn previous_store(&self) -> Option<&Path> {
        self.backup.as_deref()
    }

    pub(crate) fn commit(self) -> Result<()> {
        if let Some(backup) = self.backup {
            fs::remove_dir_all(&backup)
                .with_context(|| format!("remove previous {}", backup.display()))?;
        }
        Ok(())
    }

    pub(crate) fn rollback(self) -> Result<()> {
        if self.root.exists() {
            fs::remove_dir_all(&self.root)
                .with_context(|| format!("remove installed {}", self.root.display()))?;
        }
        if let Some(backup) = self.backup {
            fs::rename(&backup, &self.root).with_context(|| {
                format!(
                    "restore previous account credentials from {}",
                    backup.display()
                )
            })?;
        }
        Ok(())
    }
}

pub(crate) fn install_context_bundle(
    files: &[crate::global_context::BundleAccountFile],
) -> Result<ContextBundleSwap> {
    validate_context_bundle_files(files)?;
    let root = accounts_dir()?;
    let parent = root
        .parent()
        .context("account credential store has no parent")?;
    fs::create_dir_all(parent)?;
    if root.exists() && !root.is_dir() {
        bail!(
            "account credential envelope store is not a directory: {}",
            root.display()
        );
    }
    let transaction = format!(
        "{}.{}",
        std::process::id(),
        crate::federation::random_hex(8)
    );
    let staging = parent.join(format!(".envelopes.{transaction}.next"));
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .with_context(|| format!("remove stale {}", staging.display()))?;
    }
    fs::create_dir(&staging).with_context(|| format!("create {}", staging.display()))?;
    let staged = (|| -> Result<()> {
        for file in files {
            let relative = Path::new(&file.relative_path);
            let bytes = BASE64
                .decode(&file.bytes)
                .context("decode context account credential file")?;
            crate::paths::atomic_write_private(&staging.join(relative), &bytes)?;
        }
        Ok(())
    })();
    if let Err(error) = staged {
        if let Err(cleanup) = fs::remove_dir_all(&staging) {
            bail!(
                "stage account credentials failed: {error:#}; remove {} failed: {cleanup}",
                staging.display()
            );
        }
        return Err(error).context("stage account credentials");
    }
    let backup = parent.join(format!(".envelopes.{transaction}.old"));
    if root.exists()
        && let Err(error) = fs::rename(&root, &backup)
    {
        if let Err(cleanup) = fs::remove_dir_all(&staging) {
            bail!(
                "stage previous {} failed: {error}; remove {} failed: {cleanup}",
                root.display(),
                staging.display()
            );
        }
        return Err(error).with_context(|| format!("stage previous {}", root.display()));
    }
    if let Err(error) = fs::rename(&staging, &root) {
        if backup.exists()
            && let Err(rollback) = fs::rename(&backup, &root)
        {
            bail!(
                "install {} failed: {error}; restore previous account credentials failed: {rollback}",
                root.display()
            );
        }
        if let Err(cleanup) = fs::remove_dir_all(&staging) {
            bail!(
                "install {} failed: {error}; remove {} failed: {cleanup}",
                root.display(),
                staging.display()
            );
        }
        return Err(error).with_context(|| format!("install {}", root.display()));
    }
    Ok(ContextBundleSwap {
        root,
        backup: backup.exists().then_some(backup),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle_file(
        relative_path: &str,
        bytes: Vec<u8>,
    ) -> crate::global_context::BundleAccountFile {
        crate::global_context::BundleAccountFile {
            relative_path: relative_path.to_string(),
            sha256: crate::crypto::sha256_hex(&bytes),
            bytes: BASE64.encode(bytes),
        }
    }

    #[test]
    fn credential_snapshots_bind_the_account_and_keep_the_current_login() {
        {
            let (_guard, tmp) = crate::test_env::EnvGuard::temp_state_home();
            let home = tmp.path().join("codex");
            fs::create_dir_all(&home).unwrap();
            let provider = AccountProvider::named("codex");
            let key = [4_u8; KEY_BYTES];
            write_local_key(&key).unwrap();
            let vault_path = credential_path(&provider, "work").unwrap();
            let revoked = br#"{"tokens":{"refresh_token":"revoked"}}"#;
            let working = br#"{"tokens":{"refresh_token":"working"}}"#;
            for (vaulted, restored) in [
                (None, false),
                (Some(revoked.as_slice()), false),
                (Some(working.as_slice()), true),
            ] {
                fs::write(home.join("auth.json"), revoked).unwrap();
                if let Some(bytes) = vaulted {
                    let envelope =
                        seal_credential(&provider, "work", "auth.json", bytes, &key).unwrap();
                    crate::paths::atomic_write_private(
                        &vault_path,
                        &serde_json::to_vec(&envelope).unwrap(),
                    )
                    .unwrap();
                }
                assert_eq!(
                    restore_revoked_codex_account("work", &home).unwrap(),
                    restored
                );
                assert_eq!(
                    fs::read(home.join("auth.json")).unwrap(),
                    vaulted.unwrap_or(revoked)
                );
            }
        }

        {
            let _state = crate::machine::TempStateHome::new();
            let provider = supported_provider("grok").unwrap();
            assert_eq!(provider.adapter(), AccountAdapter::Grok);
            let key = [7_u8; KEY_BYTES];
            let plaintext = br#"{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"token","user_id":"user-1"}}"#;
            let envelope =
                seal_credential(&provider, "personal", "auth.json", plaintext, &key).unwrap();
            validate_credential_file(&envelope, "grok", "personal").unwrap();
            validate_credential_plaintext(plaintext, &provider, "personal", "auth.json").unwrap();
            let opened = open_credential(&envelope, &provider, "personal", &key).unwrap();
            assert_eq!(opened.as_slice(), plaintext.as_slice());
            let home = tempfile::tempdir().unwrap();
            restore_snapshot(
                &envelope,
                &provider,
                "personal",
                home.path(),
                &key,
                false,
                true,
            )
            .unwrap();
            let written = home.path().join("auth.json");
            assert_eq!(std::fs::read(&written).unwrap(), plaintext.as_slice());
            #[cfg(unix)]
            assert_eq!(
                std::os::unix::fs::PermissionsExt::mode(
                    &std::fs::metadata(&written).unwrap().permissions()
                ),
                0o100600,
                "a restored grok login must stay owner-only"
            );
        }

        {
            use crate::accounts::AccountStatus;
            let _state = crate::machine::TempStateHome::new();
            let now = crate::session::now_ms();
            let provider = supported_provider("codex").unwrap();
            // a returning machine holds a probe-measured sign-out from before its
            // credentials were restored; an operator pause is a routing exclusion.
            crate::accounts::record_test_account_status(
                &provider,
                "personal",
                AccountStatus::SignedOut,
                None,
                None,
                Some(now),
                "codex_app_server",
            )
            .unwrap();
            crate::accounts::record_test_account_status(
                &provider,
                "work",
                AccountStatus::Paused,
                None,
                None,
                Some(now),
                "manual",
            )
            .unwrap();
            let key = [4_u8; KEY_BYTES];
            for account in ["personal", "work"] {
                let home = tempfile::tempdir().unwrap();
                let envelope = seal_credential(
                    &provider,
                    account,
                    "auth.json",
                    br#"{"tokens":{"refresh_token":"probe-refresh"}}"#,
                    &key,
                )
                .unwrap();
                restore_snapshot(
                    &envelope,
                    &provider,
                    account,
                    home.path(),
                    &key,
                    false,
                    true,
                )
                .unwrap();
            }
            let raw = std::fs::read(
                crate::paths::state_dir()
                    .unwrap()
                    .join("accounts")
                    .join("state.json"),
            )
            .unwrap();
            let state: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(
                state["statuses"]["codex:personal"]["status"], "unknown",
                "a restored credential supersedes the stale sign-out it replaced"
            );
            assert_eq!(state["statuses"]["codex:personal"]["source"], "manual");
            assert_eq!(
                state["statuses"]["codex:work"]["status"], "paused",
                "a restore replaces files, never the operator's routing exclusion"
            );
        }

        {
            let key = [9_u8; KEY_BYTES];
            let nonce = [3_u8; NONCE_BYTES];
            let plaintext = br#"{"tokens":{"access_token":"secret"}}"#;
            let ciphertext = encrypt(
                &key,
                &nonce,
                plaintext,
                &credential_aad(&AccountProvider::named("codex"), "work", "auth.json"),
            )
            .unwrap();
            assert!(
                decrypt(
                    &key,
                    &nonce,
                    &ciphertext,
                    &credential_aad(&AccountProvider::named("codex"), "personal", "auth.json")
                )
                .is_err()
            );
        }

        {
            let _state = crate::machine::TempStateHome::new();
            let local = crate::machine::Machine::load_or_init().unwrap();
            let manifest = crate::global_context::manifest_path().unwrap();
            fs::create_dir_all(manifest.parent().unwrap()).unwrap();
            fs::write(
            &manifest,
            format!("version = 1\n[git]\nwriter_machine = {:?}\n[[targets]]\nid = 'test'\nharness = 'muse'\n", local.id()),
        )
        .unwrap();
            let key = [4; KEY_BYTES];
            write_local_key(&key).unwrap();
            let provider = supported_provider("muse").unwrap();
            let plaintext =
                br#"{"providers":{"meta":{"storage":"file","access_token":"fake-source-login"}}}"#;
            let envelope =
                seal_credential(&provider, "work", MUSE_AUTH_FILE, plaintext, &key).unwrap();
            store_snapshot(&envelope).unwrap();
            let saved =
                fs::read(repository_accounts_dir().unwrap().join("muse/work.json")).unwrap();
            assert!(!String::from_utf8_lossy(&saved).contains("fake-source-login"));
            let mut wrong_account = envelope.clone();
            wrong_account.account = "../../escape".into();
            assert!(store_snapshot(&wrong_account).is_err());
            let wrong_key = seal_credential(
                &provider,
                "work",
                MUSE_AUTH_FILE,
                plaintext,
                &[9; KEY_BYTES],
            )
            .unwrap();
            assert!(store_snapshot(&wrong_key).is_err());
            assert_eq!(
                fs::read(repository_accounts_dir().unwrap().join("muse/work.json")).unwrap(),
                saved
            );
            fs::write(
            &manifest,
            "version = 1\n[git]\nwriter_machine = 'mc-other'\n[[targets]]\nid = 'test'\nharness = 'muse'\n",
        )
        .unwrap();
            assert!(store_snapshot(&envelope).is_err());
        }
    }

    const AGY_AUTH_FILE: &str = "antigravity-oauth-token";
    const AGY_ONBOARDING_FILE: &str = "cache/onboarding.json";

    fn agy_snapshot(key: &[u8; KEY_BYTES]) -> CredentialFile {
        let provider = supported_provider("agy").unwrap();
        let mut envelope = seal_credential(&provider, "personal", AGY_AUTH_FILE,
            br#"{"token":{"access_token":"probe-access","refresh_token":"probe-refresh","expiry":"2000-01-01T00:00:00Z"},"auth_method":"oauth-personal","id_token":"probe-id"}"#, key).unwrap();
        envelope.companions.push(
            seal_credential(
                &provider,
                "personal",
                AGY_ONBOARDING_FILE,
                br#"{"onboardingComplete":true,"consumerOnboardingComplete":true}"#,
                key,
            )
            .unwrap(),
        );
        envelope
    }

    #[test]
    fn deployed_login_updates_both_files_and_keeps_local_refreshes_within_a_generation() {
        let state = tempfile::tempdir().unwrap();
        let mut env = crate::test_env::EnvGuard::new();
        env.set_var("TM_HOME", state.path());
        let provider = supported_provider("agy").unwrap();
        let key = [7_u8; KEY_BYTES];
        let envelope = agy_snapshot(&key);
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("cache")).unwrap();
        fs::write(
            home.path().join(AGY_ONBOARDING_FILE),
            br#"{"onboardingComplete":false}"#,
        )
        .unwrap();
        reconcile_snapshot(&envelope, None, &provider, "personal", home.path(), &key).unwrap();
        assert_eq!(
            fs::read(home.path().join(AGY_AUTH_FILE)).unwrap(),
            open_credential(&envelope, &provider, "personal", &key)
                .unwrap()
                .as_slice()
        );
        assert_eq!(
            fs::read(home.path().join(AGY_ONBOARDING_FILE)).unwrap(),
            open_credential(&envelope.companions[0], &provider, "personal", &key)
                .unwrap()
                .as_slice()
        );
        fs::write(home.path().join(AGY_AUTH_FILE), b"local-refreshed-token").unwrap();
        reconcile_snapshot(&envelope, None, &provider, "personal", home.path(), &key).unwrap();
        assert_eq!(
            fs::read(home.path().join(AGY_AUTH_FILE)).unwrap(),
            b"local-refreshed-token"
        );
        let replacement = br#"{"token":{"refresh_token":"new-generation"}}"#;
        let mut updated =
            seal_credential(&provider, "personal", AGY_AUTH_FILE, replacement, &key).unwrap();
        updated.companions = envelope.companions.clone();
        reconcile_snapshot(
            &updated,
            Some(&envelope),
            &provider,
            "personal",
            home.path(),
            &key,
        )
        .unwrap();
        assert_eq!(
            fs::read(home.path().join(AGY_AUTH_FILE)).unwrap(),
            replacement
        );
    }

    #[test]
    fn authenticated_context_bundle_installs_and_rolls_back_account_snapshot() {
        let home = crate::machine::TempStateHome::new();
        crate::paths::create_state_dir().unwrap();
        let key = [5_u8; KEY_BYTES];
        let vault = wrap_vault_key(b"one time password", &key).unwrap();
        let plaintext = br#"{"tokens":{"access_token":"secret"}}"#;
        let nonce = [6_u8; NONCE_BYTES];
        let envelope = CredentialFile {
            version: CREDENTIAL_VERSION,
            provider: "codex".to_string(),
            account: "work".to_string(),
            credential_file: "auth.json".to_string(),
            source_machine_id: "mc-source".to_string(),
            updated_at_ms: 1,
            cipher: "xchacha20poly1305".to_string(),
            nonce: BASE64.encode(nonce),
            ciphertext: BASE64.encode(
                encrypt(
                    &key,
                    &nonce,
                    plaintext,
                    &credential_aad(&AccountProvider::named("codex"), "work", "auth.json"),
                )
                .unwrap(),
            ),
            plaintext_sha256: crate::crypto::sha256_hex(plaintext),
            companions: Vec::new(),
        };
        let files = vec![
            bundle_file("vault.json", serde_json::to_vec(&vault).unwrap()),
            bundle_file("codex/work.json", serde_json::to_vec(&envelope).unwrap()),
        ];
        install_context_bundle(&files).unwrap().commit().unwrap();
        let credential_path = home
            .path()
            .join("context-state/account-credentials/envelopes/codex/work.json");
        let initial_credential = fs::read(&credential_path).unwrap();
        assert!(
            home.path()
                .join("context-state/account-credentials/envelopes/vault.json")
                .is_file()
        );
        assert!(credential_path.is_file());

        let mut updated = envelope;
        updated.updated_at_ms = 2;
        let changed_files = vec![
            bundle_file("vault.json", serde_json::to_vec(&vault).unwrap()),
            bundle_file("codex/work.json", serde_json::to_vec(&updated).unwrap()),
        ];
        let swap = install_context_bundle(&changed_files).unwrap();
        assert_ne!(fs::read(&credential_path).unwrap(), initial_credential);
        swap.rollback().unwrap();
        assert_eq!(fs::read(&credential_path).unwrap(), initial_credential);
    }
}
