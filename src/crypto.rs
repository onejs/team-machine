use anyhow::{Result, anyhow, ensure};
use std::fmt::Write as _;
use std::ptr::NonNull;

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(left, right).is_ok()
}

pub(crate) fn sha256(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes.as_ref())
        .as_ref()
        .try_into()
        .expect("SHA-256 digest length")
}

pub(crate) fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex(&sha256(bytes))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

pub(crate) struct HashWriter(pub(crate) aws_lc_rs::digest::Context);

impl std::io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn git_blob_hash(
    bytes: &[u8],
    algorithm: &'static aws_lc_rs::digest::Algorithm,
) -> String {
    let mut hash = aws_lc_rs::digest::Context::new(algorithm);
    hash.update(format!("blob {}\0", bytes.len()).as_bytes());
    hash.update(bytes);
    hex(hash.finish().as_ref())
}

struct AeadContext(NonNull<aws_lc_sys::EVP_AEAD_CTX>);

impl Drop for AeadContext {
    fn drop(&mut self) {
        // safety: the pointer comes from EVP_AEAD_CTX_new and is freed once here.
        unsafe { aws_lc_sys::EVP_AEAD_CTX_free(self.0.as_ptr()) }
    }
}

pub(crate) fn xchacha20_poly1305(
    encrypt: bool,
    key: &[u8; 32],
    nonce: &[u8; 24],
    input: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    aws_lc_rs::init();
    let output_len = if encrypt {
        input
            .len()
            .checked_add(16)
            .ok_or_else(|| anyhow!("message too long"))?
    } else {
        input.len()
    };
    // safety: the algorithm pointer is static and key points to 32 valid bytes.
    let ctx = unsafe {
        aws_lc_sys::EVP_AEAD_CTX_new(
            aws_lc_sys::EVP_aead_xchacha20_poly1305(),
            key.as_ptr(),
            key.len(),
            0,
        )
    };
    let ctx =
        AeadContext(NonNull::new(ctx).ok_or_else(|| anyhow!("initialize XChaCha20-Poly1305"))?);
    let mut output = vec![0u8; output_len];
    let mut written = 0;
    let operation = if encrypt {
        aws_lc_sys::EVP_AEAD_CTX_seal
    } else {
        aws_lc_sys::EVP_AEAD_CTX_open
    };
    // safety: the context and all slices remain live; output has the stated capacity and does not alias input.
    let ok = unsafe {
        operation(
            ctx.0.as_ptr(),
            output.as_mut_ptr(),
            &mut written,
            output.len(),
            nonce.as_ptr(),
            nonce.len(),
            input.as_ptr(),
            input.len(),
            aad.as_ptr(),
            aad.len(),
        )
    };
    ensure!(ok == 1, "XChaCha20-Poly1305 operation failed");
    output.truncate(written);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chacha20poly1305::{
        KeyInit, XChaCha20Poly1305, XNonce,
        aead::{Aead, Payload},
    };

    #[test]
    fn crypto_hashes_and_cipher_match_persisted_wire_formats() {
        {
            assert_eq!(
                git_blob_hash(b"", &aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY),
                "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
            );
            assert_eq!(
                git_blob_hash(b"", &aws_lc_rs::digest::SHA256),
                "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
            );
        }

        {
            assert_eq!(
                sha256_hex(b"abc"),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
        }

        {
            let key = [7; 32];
            let nonce = [9; 24];
            let aad = b"envelope context";
            let plaintext = b"persisted secret";
            let old = XChaCha20Poly1305::new((&key).into());
            let expected = old
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: plaintext,
                        aad,
                    },
                )
                .unwrap();
            let sealed = xchacha20_poly1305(true, &key, &nonce, plaintext, aad).unwrap();
            assert_eq!(sealed, expected);
            assert_eq!(
                xchacha20_poly1305(false, &key, &nonce, &expected, aad).unwrap(),
                plaintext
            );
            assert!(xchacha20_poly1305(false, &key, &nonce, &expected, b"other").is_err());
        }
    }
}
