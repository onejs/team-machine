//! One refresh owner for every vault-synced Codex login.
//!
//! Codex rotates its ChatGPT refresh token on every refresh, and the provider
//! revokes the whole chain when an already rotated token is presented again.
//! A login synced to several machines therefore must never refresh upstream
//! from more than one place. Every Team Machine launch of a vault-synced codex
//! account points `CODEX_REFRESH_TOKEN_URL_OVERRIDE` at the local daemon, which
//! asks the context writer. The writer holds the chain head, refreshes upstream
//! only when the caller presents that head, and answers a caller holding any
//! earlier token of the chain with the current head. Callers get the head as a
//! vault envelope, so plaintext tokens never leave a machine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::account_credentials::CredentialFile;
use crate::accounts::{AccountAdapter, AccountConfiguration, AccountProvider};

pub(crate) const UPSTREAM_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

/// What the writer keeps per account, outside the context checkout.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chain {
    head: CredentialFile,
    /// sha256 of every refresh token this chain has handed out.
    known: BTreeSet<String>,
    /// the provider's refusal of the head; nothing refreshes until a new login is saved.
    revoked: Option<String>,
}

/// A codex refresh as the local daemon forwards it: the caller's request
/// fields with the refresh token hashed and sealed for the writer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefreshRequest {
    pub account: String,
    pub refresh_sha256: String,
    #[serde(default)]
    pub sealed_refresh_token: Option<CredentialFile>,
    pub params: Map<String, Json>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RefreshOutcome {
    /// the chain's current login, sealed with the vault key.
    Head { credential: Box<CredentialFile> },
    /// the provider refused the head; relay its answer.
    Refused { status: u16, body: String },
    /// the token is not part of a fleet chain: an independent local login.
    Unknown,
}

pub(crate) struct Upstream {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The refresh never reached the provider, so the head is still current.
#[derive(Debug)]
pub(crate) struct NotSent;

impl std::error::Error for NotSent {}

impl std::fmt::Display for NotSent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("codex token refresh did not reach the provider")
    }
}

/// Request fields codex sends that the writer passes upstream; anything else
/// a local caller adds stays here.
const FORWARDED_PARAMS: &[&str] = &["client_id", "grant_type", "scope", "refresh_reason"];

/// Provider codes that end a refresh chain for good.
const CHAIN_ENDING_CODES: &[&str] = &[
    "refresh_token_reused",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "token_revoked",
    "invalid_grant",
];

fn refusal(code: &str, message: &str) -> RefreshOutcome {
    RefreshOutcome::Refused {
        status: 401,
        body: serde_json::json!({ "error": { "code": code, "message": message } }).to_string(),
    }
}

/// Whether this machine's `account` login is the fleet chain: a vault snapshot
/// exists and the vault is unlocked, so the broker can open what it is handed.
pub(crate) fn fleet_chain(provider: &AccountProvider, account: &str) -> bool {
    provider.adapter() == AccountAdapter::Codex
        && crate::account_credentials::vault_unlocked()
        && crate::account_credentials::snapshot_present(provider, account)
}

/// Point a codex launch at the local broker when its home is a fleet chain.
/// The configured daemon port is used even while the daemon is down: a
/// refused connection is a transient refresh failure, while a direct refresh
/// would rotate the chain behind the writer's back.
pub(crate) fn insert_env(home: &str, env: &mut BTreeMap<String, String>) {
    let Ok(config) = crate::config_engine::runtime_global_snapshot() else {
        return;
    };
    let provider = AccountProvider::named("codex");
    let Some(account) = config
        .configured_account_names(&provider)
        .into_iter()
        .find(|account| {
            config
                .account_home(&provider, account)
                .is_ok_and(|configured| configured == home)
        })
    else {
        return;
    };
    if !fleet_chain(&provider, &account) {
        return;
    }
    let base = format!(
        "http://127.0.0.1:{}/codex-auth/{account}",
        crate::commands::daemon::configured_port()
    );
    env.insert(
        "CODEX_REFRESH_TOKEN_URL_OVERRIDE".to_string(),
        format!("{base}/oauth/token"),
    );
    // a logout on one machine must not revoke the login every machine shares.
    env.insert(
        "CODEX_REVOKE_TOKEN_URL_OVERRIDE".to_string(),
        format!("{base}/oauth/revoke"),
    );
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::crypto::sha256_hex(bytes)
}

fn refresh_token(auth: &[u8]) -> Result<String> {
    let value: Json = serde_json::from_slice(auth).context("parse codex auth.json")?;
    value
        .pointer("/tokens/refresh_token")
        .and_then(Json::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .context("codex auth.json has no refresh token")
}

fn chain_path(account: &str) -> Result<PathBuf> {
    crate::commands::account::validate_account_name(account)?;
    Ok(crate::account_credentials::codex_chain_dir()?.join(format!("{account}.json")))
}

fn lock_chain(account: &str) -> Result<std::fs::File> {
    let path = chain_path(account)?.with_extension("lock");
    std::fs::create_dir_all(path.parent().context("chain lock has no parent")?)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    crate::accounts::lock_exclusive(&file)?;
    Ok(file)
}

fn load_chain(account: &str) -> Result<Option<Chain>> {
    let path = chain_path(account)?;
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn save_chain(account: &str, chain: &Chain) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(chain).context("serialize codex chain")?;
    crate::paths::atomic_write_private(&chain_path(account)?, &bytes)
}

/// A codex login saved to the vault on the writer. A token the chain already
/// handed out is an older copy of the fleet login, and taking it as a new root
/// would refresh a rotated token and revoke everything; the head stays.
/// Anything else is a fresh login and starts a new chain.
#[cfg(test)]
fn adopt_saved_login(envelope: &CredentialFile) -> Result<()> {
    adopt_saved_login_with(envelope, crate::account_credentials::write_codex_snapshot)
}

pub(crate) fn adopt_saved_login_with<T>(
    envelope: &CredentialFile,
    write: impl FnOnce(&CredentialFile) -> Result<T>,
) -> Result<T> {
    let account = envelope.account();
    let _lock = lock_chain(account)?;
    let saved = refresh_token(&crate::account_credentials::open_codex_snapshot(
        envelope, account,
    )?)?;
    let hash = sha256_hex(saved.as_bytes());
    if let Some(chain) = load_chain(account)?
        && chain.known.contains(&hash)
    {
        return write(&chain.head);
    }
    save_chain(
        account,
        &Chain {
            head: envelope.clone(),
            known: BTreeSet::from([hash]),
            revoked: None,
        },
    )?;
    write(envelope)
}

/// Answer one refresh on the writer. The chain lock is held across the
/// upstream call, so concurrent callers queue and the later ones receive the
/// head the first one minted.
pub(crate) fn writer_refresh(
    request: &RefreshRequest,
    upstream: &dyn Fn(&[u8]) -> Result<Upstream>,
) -> Result<RefreshOutcome> {
    let account = request.account.as_str();
    let _lock = lock_chain(account)?;
    let saved = load_chain(account)?;
    let mut bootstrap_candidate = false;
    let mut chain = match saved {
        Some(chain) => chain,
        None => {
            let Some(head) = crate::account_credentials::codex_snapshot(account)? else {
                return Ok(RefreshOutcome::Unknown);
            };
            bootstrap_candidate = true;
            let token = refresh_token(&crate::account_credentials::open_codex_snapshot(
                &head, account,
            )?)?;
            let mut chain = Chain {
                head,
                known: BTreeSet::from([sha256_hex(token.as_bytes())]),
                revoked: None,
            };
            if !chain.known.contains(&request.refresh_sha256) {
                let sealed = request.sealed_refresh_token.as_ref().context(
                    "codex refresh needs an updated local broker to initialize the chain",
                )?;
                let token = refresh_token(&crate::account_credentials::open_codex_snapshot(
                    sealed, account,
                )?)?;
                if sha256_hex(token.as_bytes()) != request.refresh_sha256 {
                    bail!("sealed codex refresh token does not match its hash");
                }
                let mut auth: Json = serde_json::from_slice(
                    &crate::account_credentials::open_codex_snapshot(&chain.head, account)?,
                )?;
                auth["tokens"]["refresh_token"] = Json::String(token);
                chain.head = crate::account_credentials::seal_codex_snapshot(
                    account,
                    &serde_json::to_vec(&auth)?,
                )?;
                chain.known.insert(request.refresh_sha256.clone());
            }
            chain
        }
    };
    if !chain.known.contains(&request.refresh_sha256) {
        // handing a stale copy the head refreshes nothing upstream, and a
        // refusal left that machine's sessions dead until a manual restore.
        if chain.revoked.is_none() {
            return Ok(RefreshOutcome::Head {
                credential: Box::new(chain.head),
            });
        }
        return Ok(refusal(
            "refresh_token_invalidated",
            &format!(
                "this machine's codex login differs from the fleet login; run `tm account login codex {account}` to sign in and sync"
            ),
        ));
    }
    if let Some(body) = &chain.revoked {
        return Ok(RefreshOutcome::Refused {
            status: 401,
            body: body.clone(),
        });
    }
    let head = crate::account_credentials::open_codex_snapshot(&chain.head, account)?;
    let head_token = refresh_token(&head)?;
    if sha256_hex(head_token.as_bytes()) != request.refresh_sha256 {
        return Ok(RefreshOutcome::Head {
            credential: Box::new(chain.head),
        });
    }
    let mut params: Map<String, Json> = request
        .params
        .iter()
        .filter(|(key, _)| FORWARDED_PARAMS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if params.get("grant_type").and_then(Json::as_str) != Some("refresh_token") {
        bail!("codex token refresh must use grant_type refresh_token");
    }
    params.insert("refresh_token".to_string(), Json::String(head_token));
    let reply = match upstream(&serde_json::to_vec(&params)?) {
        Ok(reply) => reply,
        Err(error) if error.downcast_ref::<NotSent>().is_some() => return Err(error),
        Err(error) => {
            // the provider may have rotated the head without our hearing the
            // new one; presenting the old head again would revoke the chain.
            let message =
                format!("codex token refresh outcome unknown ({error:#}); save a new login");
            return end_chain(account, &mut chain, &message);
        }
    };
    if !(200..300).contains(&reply.status) {
        let body = String::from_utf8_lossy(&reply.body).into_owned();
        if !bootstrap_candidate
            && reply.status == 401
            && CHAIN_ENDING_CODES.iter().any(|code| body.contains(code))
        {
            return end_chain(account, &mut chain, &body);
        }
        return Ok(RefreshOutcome::Refused {
            status: reply.status,
            body,
        });
    }
    let minted: Map<String, Json> = match serde_json::from_slice(&reply.body) {
        Ok(minted) => minted,
        Err(error) => {
            let message =
                format!("unreadable codex token refresh reply ({error}); save a new login");
            return end_chain(account, &mut chain, &message);
        }
    };
    let mut auth: Json = serde_json::from_slice(&head).context("parse codex auth.json")?;
    let tokens = auth
        .get_mut("tokens")
        .and_then(Json::as_object_mut)
        .context("codex auth.json has no tokens")?;
    for key in ["id_token", "access_token", "refresh_token"] {
        if let Some(value) = minted.get(key).filter(|value| value.is_string()) {
            tokens.insert(key.to_string(), value.clone());
        }
    }
    auth["last_refresh"] =
        Json::String(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
    let next = serde_json::to_vec_pretty(&auth)?;
    let credential = crate::account_credentials::seal_codex_snapshot(account, &next)?;
    chain
        .known
        .insert(sha256_hex(refresh_token(&next)?.as_bytes()));
    chain.head = credential.clone();
    save_chain(account, &chain)?;
    // carried by the next context publish, so a fresh restore starts near the head.
    crate::account_credentials::write_codex_snapshot(&credential)?;
    Ok(RefreshOutcome::Head {
        credential: Box::new(credential),
    })
}

/// Stop refreshing a chain the provider ended or may have rotated unseen; every
/// machine reads it signed out until a new login is saved.
fn end_chain(account: &str, chain: &mut Chain, reason: &str) -> Result<RefreshOutcome> {
    chain.revoked = Some(reason.to_string());
    save_chain(account, chain)?;
    crate::accounts::record_codex_chain_revoked(account, reason);
    Ok(RefreshOutcome::Refused {
        status: 401,
        body: reason.to_string(),
    })
}

pub(crate) fn upstream_http(body: &[u8]) -> Result<Upstream> {
    let response = crate::http::blocking(std::time::Duration::from_secs(30))?
        .post(UPSTREAM_TOKEN_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .send()
        .map_err(|error| {
            if error.is_connect() {
                anyhow::Error::new(NotSent).context(error.to_string())
            } else {
                anyhow::Error::new(error).context("codex token refresh request")
            }
        })?;
    Ok(Upstream {
        status: response.status().as_u16(),
        body: response
            .bytes()
            .context("read codex token refresh reply")?
            .to_vec(),
    })
}

/// Serve a refresh a local codex process sent to its broker URL. Returns the
/// HTTP status and body codex reads as the token endpoint's answer.
pub(crate) fn local_refresh(
    account: &str,
    body: &[u8],
    ask_writer: &dyn Fn(&RefreshRequest) -> Result<RefreshOutcome>,
    upstream: &dyn Fn(&[u8]) -> Result<Upstream>,
) -> Result<Upstream> {
    crate::commands::account::validate_account_name(account)?;
    let mut params: Map<String, Json> =
        serde_json::from_slice(body).context("parse codex token refresh request")?;
    let Some(Json::String(token)) = params.remove("refresh_token") else {
        bail!("codex token refresh request has no refresh token");
    };
    let request = RefreshRequest {
        account: account.to_string(),
        refresh_sha256: sha256_hex(token.as_bytes()),
        sealed_refresh_token: Some(crate::account_credentials::seal_codex_snapshot(
            account,
            &serde_json::to_vec(&serde_json::json!({"tokens": {"refresh_token": token}}))?,
        )?),
        params,
    };
    match ask_writer(&request)? {
        RefreshOutcome::Head { credential } => {
            if credential.account() != account {
                bail!(
                    "writer answered for codex account `{}`",
                    credential.account()
                );
            }
            let auth: Json = serde_json::from_slice(
                &crate::account_credentials::open_codex_snapshot(&credential, account)?,
            )
            .context("parse codex auth.json")?;
            let tokens = auth
                .get("tokens")
                .context("codex auth.json has no tokens")?;
            let reply = serde_json::json!({
                "id_token": tokens.get("id_token"),
                "access_token": tokens.get("access_token"),
                "refresh_token": tokens.get("refresh_token"),
            });
            Ok(Upstream {
                status: 200,
                body: serde_json::to_vec(&reply)?,
            })
        }
        RefreshOutcome::Refused { status, body } => Ok(Upstream {
            status,
            body: body.into_bytes(),
        }),
        RefreshOutcome::Unknown => upstream(body),
    }
}

/// The writer route for this machine: answered in process on the writer,
/// otherwise through the fleet route the way account measurements travel.
pub(crate) fn ask_fleet_writer(request: &RefreshRequest) -> Result<RefreshOutcome> {
    let writer = crate::global_context::credential_writer()?;
    if writer == crate::machine::Machine::load_or_init()?.id() {
        return writer_refresh(request, &upstream_http);
    }
    let client = crate::commands::federated::DaemonClient::load_fleet()?;
    let reply: Json =
        client.post_json(&format!("/api/machines/{writer}/codex-refresh"), request)?;
    serde_json::from_value(
        reply
            .get("payload")
            .cloned()
            .context("writer reply has no payload")?,
    )
    .context("parse writer codex refresh reply")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    /// The provider's token endpoint: each refresh rotates the head, and
    /// presenting a rotated token revokes the chain.
    struct FakeProvider {
        head: String,
        minted: usize,
        rotated: HashSet<String>,
        revoked: bool,
        reject_next: bool,
        calls: usize,
    }

    impl FakeProvider {
        fn refresh(&mut self, body: &[u8]) -> Upstream {
            self.calls += 1;
            let request: Json = serde_json::from_slice(body).unwrap();
            let token = request["refresh_token"].as_str().unwrap().to_string();
            assert_eq!(request["client_id"], "client");
            assert!(request.get("extra").is_none());
            if std::mem::take(&mut self.reject_next) {
                return Upstream {
                    status: 401,
                    body: br#"{"error":{"code":"invalid_client"}}"#.to_vec(),
                };
            }
            if self.revoked || token != self.head {
                self.revoked |= self.rotated.contains(&token);
                return Upstream {
                    status: 401,
                    body: br#"{"error":{"code":"refresh_token_reused"}}"#.to_vec(),
                };
            }
            self.rotated.insert(token);
            self.minted += 1;
            self.head = format!("rt-{}", self.minted);
            Upstream {
                status: 200,
                body: serde_json::to_vec(&serde_json::json!({
                    "id_token": format!("id-{}", self.minted),
                    "access_token": format!("at-{}", self.minted),
                    "refresh_token": self.head,
                }))
                .unwrap(),
            }
        }
    }

    /// One machine's codex: it holds its own copy of auth.json and refreshes
    /// the way codex does, persisting whatever the token endpoint returns.
    struct Machine {
        auth: Json,
    }

    impl Machine {
        fn refresh(
            &mut self,
            ask_writer: &dyn Fn(&RefreshRequest) -> Result<RefreshOutcome>,
            upstream: &dyn Fn(&[u8]) -> Result<Upstream>,
        ) -> u16 {
            let body = serde_json::to_vec(&serde_json::json!({
                "client_id": "client",
                "grant_type": "refresh_token",
                "extra": "dropped",
                "refresh_token": self.auth["tokens"]["refresh_token"],
            }))
            .unwrap();
            let reply = local_refresh("personal", &body, ask_writer, upstream).unwrap();
            if reply.status == 200 {
                let minted: Json = serde_json::from_slice(&reply.body).unwrap();
                for key in ["id_token", "access_token", "refresh_token"] {
                    self.auth["tokens"][key] = minted[key].clone();
                }
            }
            reply.status
        }
    }

    #[test]
    fn codex_refresh_keeps_shared_credentials_usable_across_generations() {
        {
            let (_guard, _tmp) = crate::test_env::EnvGuard::temp_state_home();
            crate::account_credentials::write_test_vault_key();
            let login = serde_json::json!({
                "OPENAI_API_KEY": null,
                "tokens": {"id_token": "id-0", "access_token": "at-0", "refresh_token": "rt-0", "account_id": "acct"},
                "last_refresh": "2026-11-16T00:00:00Z",
            });
            let saved = crate::account_credentials::seal_codex_snapshot(
                "personal",
                &serde_json::to_vec(&login).unwrap(),
            )
            .unwrap();
            crate::account_credentials::write_codex_snapshot(&saved).unwrap();
            adopt_saved_login(&saved).unwrap();

            let provider = RefCell::new(FakeProvider {
                head: "rt-0".to_string(),
                minted: 0,
                rotated: HashSet::new(),
                revoked: false,
                reject_next: false,
                calls: 0,
            });
            let upstream = |body: &[u8]| Ok(provider.borrow_mut().refresh(body));
            let ask_writer = |request: &RefreshRequest| writer_refresh(request, &upstream);
            let mut machines: Vec<Machine> = (0..3)
                .map(|_| Machine {
                    auth: login.clone(),
                })
                .collect();

            // every machine starts from the same synced copy and each refreshes
            // twice, interleaved, the order that revoked the chain before.
            for machine in [0, 1, 2, 0, 2, 1] {
                assert_eq!(machines[machine].refresh(&ask_writer, &upstream), 200);
            }
            let provider_state = provider.borrow();
            assert!(!provider_state.revoked);
            // only a caller holding the head reaches the provider; the rest catch up.
            assert_eq!(provider_state.calls, 2);
            drop(provider_state);
            for machine in &machines {
                assert_eq!(machine.auth["tokens"]["refresh_token"], "rt-2");
            }

            // a re-save of an older copy keeps the head instead of rooting a rotated token.
            adopt_saved_login(&saved).unwrap();
            assert_eq!(machines[1].refresh(&ask_writer, &upstream), 200);
            assert!(!provider.borrow().revoked);
            assert_eq!(machines[1].auth["tokens"]["refresh_token"], "rt-3");

            // an unrelated 401 (a caller's odd client id) is relayed but keeps the chain.
            provider.borrow_mut().reject_next = true;
            assert_eq!(machines[1].refresh(&ask_writer, &upstream), 401);
            assert_eq!(machines[1].refresh(&ask_writer, &upstream), 200);
            assert_eq!(machines[1].auth["tokens"]["refresh_token"], "rt-4");

            // a token the saved chain never issued gets the head, never sent upstream.
            let calls = provider.borrow().calls;
            machines[2].auth["tokens"]["refresh_token"] = Json::String("stale-copy".into());
            assert_eq!(machines[2].refresh(&ask_writer, &upstream), 200);
            assert_eq!(machines[2].auth["tokens"]["refresh_token"], "rt-4");
            assert_eq!(provider.borrow().calls, calls);

            // a reply lost after the provider may have rotated ends the chain rather
            // than presenting the old head again.
            let lost = |_: &[u8]| -> Result<Upstream> { bail!("timed out reading the reply") };
            let ask_lost = |request: &RefreshRequest| writer_refresh(request, &lost);
            assert_eq!(machines[1].refresh(&ask_lost, &lost), 401);
            assert_eq!(machines[0].refresh(&ask_writer, &upstream), 401);
            assert_eq!(provider.borrow().calls, calls);
            assert!(!provider.borrow().revoked);
        }

        {
            let (_guard, _tmp) = crate::test_env::EnvGuard::temp_state_home();
            crate::account_credentials::write_test_vault_key();
            let login = serde_json::json!({
                "tokens": {"id_token": "id-old", "access_token": "at-old", "refresh_token": "rt-old", "account_id": "acct"},
            });
            let saved = crate::account_credentials::seal_codex_snapshot(
                "personal",
                &serde_json::to_vec(&login).unwrap(),
            )
            .unwrap();
            crate::account_credentials::write_codex_snapshot(&saved).unwrap();

            let provider = RefCell::new(FakeProvider {
                head: "rt-0".to_string(),
                minted: 0,
                rotated: HashSet::new(),
                revoked: false,
                reject_next: false,
                calls: 0,
            });
            let upstream = |body: &[u8]| Ok(provider.borrow_mut().refresh(body));
            let ask_writer = |request: &RefreshRequest| writer_refresh(request, &upstream);
            let mut snapshot_holder = Machine {
                auth: login.clone(),
            };
            assert_eq!(snapshot_holder.refresh(&ask_writer, &upstream), 401);
            assert!(load_chain("personal").unwrap().is_none());
            let mut stale = Machine {
                auth: login.clone(),
            };
            stale.auth["tokens"]["refresh_token"] = Json::String("expired".into());
            assert_eq!(stale.refresh(&ask_writer, &upstream), 401);
            assert!(load_chain("personal").unwrap().is_none());

            let mut current = Machine {
                auth: login.clone(),
            };
            current.auth["tokens"]["refresh_token"] = Json::String("rt-0".into());
            assert_eq!(current.refresh(&ask_writer, &upstream), 200);
            assert_eq!(current.auth["tokens"]["refresh_token"], "rt-1");
            assert!(load_chain("personal").unwrap().is_some());
            let calls = provider.borrow().calls;
            assert_eq!(stale.refresh(&ask_writer, &upstream), 200);
            assert_eq!(stale.auth["tokens"]["refresh_token"], "rt-1");
            assert_eq!(provider.borrow().calls, calls);
            assert!(!provider.borrow().revoked);
        }
    }
}
