//! `tm app secret <name>`: ask the owner's phone for a password it keeps.
//!
//! The question carries a one-time X25519 public key. The phone approves with
//! Face ID and answers `sealed:` + base64url(phone key | nonce | ciphertext),
//! XChaCha20-Poly1305 under HMAC-SHA256(shared, context), so the answer that
//! syncs and persists through the inbox is useless without this process's
//! private key, which never leaves memory.

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::TryRngCore;
use zeroize::Zeroizing;

use crate::commands::inbox::{ReaderDelivery, deliver, publish_to_reader, wait_for_answer};
use crate::inbox::{self, InboxKind, InboxPayload, NewInboxItem, SecretRequest};

const SEALED_PREFIX: &str = "sealed:";
const KEY_CONTEXT: &[u8] = b"tm-secret-v1";

#[derive(clap::Args, Debug, Clone)]
pub struct SecretGetRequest {
    #[arg(
        value_name = "NAME",
        help = "The password's name as saved on the phone"
    )]
    pub name: String,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Why the password is needed, shown with the request"
    )]
    pub reason: Option<String>,
    #[arg(
        long = "timeout",
        value_name = "SECONDS",
        default_value_t = 300,
        help = "Give up after this long"
    )]
    pub timeout_seconds: u64,
}

pub fn run(request: SecretGetRequest) -> Result<i32> {
    let name = request.name.trim().to_string();
    if name.is_empty() {
        bail!("tm app secret needs the name of a password saved on the phone");
    }
    let mut private_key = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(private_key.as_mut())
        .expect("operating-system CSPRNG failed");
    let public_key = tm_machine::crypto::x25519_public(&private_key)?;

    let item = inbox::post(NewInboxItem {
        kind: Some(InboxKind::Question),
        title: format!("Share the \u{201c}{name}\u{201d} password?"),
        body: request.reason.unwrap_or_default(),
        payload: InboxPayload {
            awaiting_answer: Some(true),
            secret_request: Some(SecretRequest {
                name: name.clone(),
                public_key: URL_SAFE_NO_PAD.encode(public_key),
            }),
            ..InboxPayload::default()
        },
        ..NewInboxItem::default()
    })?;
    let waiter = inbox::acquire_waiter_lock(&item.item_id)?;
    if publish_to_reader(&item)? == ReaderDelivery::Queued {
        eprintln!(
            "queued {} for the owner's inbox; it has not confirmed it yet and is retried every 15s",
            item.item_id
        );
    }
    deliver(&item)?;

    let answered = wait_for_answer(&item.item_id, request.timeout_seconds)?;
    let Some(answer) = answered.answer.as_deref() else {
        inbox::stop_waiting(&item.item_id)?;
        waiter.finish();
        eprintln!(
            "no answer for the \u{201c}{name}\u{201d} password after {}s",
            request.timeout_seconds
        );
        return Ok(1);
    };
    waiter.finish();
    let Some(sealed) = answer.strip_prefix(SEALED_PREFIX) else {
        eprintln!("the owner declined to share the \u{201c}{name}\u{201d} password");
        return Ok(1);
    };
    let secret = open(&private_key, &public_key, &item.item_id, sealed)?;
    println!("{}", secret.as_str());
    Ok(0)
}

fn open(
    private_key: &[u8; 32],
    public_key: &[u8; 32],
    item_id: &str,
    sealed: &str,
) -> Result<Zeroizing<String>> {
    let bytes = URL_SAFE_NO_PAD
        .decode(sealed.trim())
        .context("the sealed answer is not base64url")?;
    if bytes.len() < 32 + 24 + 16 {
        bail!("the sealed answer is too short");
    }
    let (phone_key, rest) = bytes.split_at(32);
    let (nonce, ciphertext) = rest.split_at(24);
    let phone_key: [u8; 32] = phone_key.try_into().expect("split at 32");
    let shared = Zeroizing::new(tm_machine::crypto::x25519_shared(private_key, &phone_key)?);
    let mut context = KEY_CONTEXT.to_vec();
    context.extend_from_slice(&phone_key);
    context.extend_from_slice(public_key);
    let key = Zeroizing::new(crate::cloud_devices::hmac_sha256(shared.as_ref(), &context));
    let nonce: &[u8; 24] = nonce.try_into().expect("split at 24");
    let plaintext =
        crate::crypto::xchacha20_poly1305(false, &key, nonce, ciphertext, item_id.as_bytes())
            .map_err(|_| anyhow::anyhow!("the sealed answer did not decrypt for this request"))?;
    Ok(Zeroizing::new(
        String::from_utf8(plaintext).context("the password is not UTF-8")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // sealed by the phone's sealSecret (gui/features/tm/secrets/sealSecret.ts)
    // for the request key of private [3; 32], item `i-1`, password `hunter2`,
    // with a phone key of [7; 32] and a nonce of [9; 24].
    const PHONE_SEALED: &str = "E75P6uryBMf9M1j8nAByGIHRdCeBKCJ-xnTzf3_pe20JCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkfs8MgoAT3pnGplZCOcOBC4puNuZt0vg";

    #[test]
    fn opens_only_the_phone_answer_sealed_to_its_own_request() {
        let private_key = [3u8; 32];
        let public_key = x25519_dalek::x25519(private_key, x25519_dalek::X25519_BASEPOINT_BYTES);
        assert_eq!(
            open(&private_key, &public_key, "i-1", PHONE_SEALED)
                .unwrap()
                .as_str(),
            "hunter2"
        );
        assert!(open(&private_key, &public_key, "i-2", PHONE_SEALED).is_err());
        assert!(open(&[4u8; 32], &public_key, "i-1", PHONE_SEALED).is_err());
    }
}
