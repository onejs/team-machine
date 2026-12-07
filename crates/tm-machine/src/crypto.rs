use anyhow::{Result, anyhow};
use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey, X25519};

pub fn x25519_public(private: &[u8; 32]) -> Result<[u8; 32]> {
    let key = PrivateKey::from_private_key(&X25519, private)
        .map_err(|_| anyhow!("invalid X25519 private key"))?;
    let public = key
        .compute_public_key()
        .map_err(|_| anyhow!("X25519 public key derivation failed"))?;
    public
        .as_ref()
        .try_into()
        .map_err(|_| anyhow!("invalid X25519 public key length"))
}

pub fn x25519_shared(private: &[u8; 32], public: &[u8; 32]) -> Result<[u8; 32]> {
    let key = PrivateKey::from_private_key(&X25519, private)
        .map_err(|_| anyhow!("invalid X25519 private key"))?;
    agreement::agree(
        &key,
        UnparsedPublicKey::new(&X25519, public),
        anyhow!("invalid X25519 shared key"),
        |shared| {
            shared
                .try_into()
                .map_err(|_| anyhow!("invalid X25519 shared key length"))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

    #[test]
    fn x25519_matches_existing_key_and_proof_format() {
        let alice = [0x42; 32];
        let bob = [0x27; 32];
        let alice_public = x25519(alice, X25519_BASEPOINT_BYTES);
        let bob_public = x25519(bob, X25519_BASEPOINT_BYTES);
        assert_eq!(x25519_public(&alice).unwrap(), alice_public);
        assert_eq!(
            x25519_shared(&alice, &bob_public).unwrap(),
            x25519(alice, bob_public)
        );
        assert_eq!(
            x25519_shared(&bob, &alice_public).unwrap(),
            x25519(bob, alice_public)
        );
        assert!(x25519_shared(&alice, &[0; 32]).is_err());
    }
}
