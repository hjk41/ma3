//! Secret encryption for values the user may view again (API keys, decision L3-6).
//!
//! Format: `nonce (12 bytes) || AES-256-GCM ciphertext+tag`. Hashing for
//! authentication is separate (`sha256_hex`), so the ciphertext is only used for
//! display in an authenticated browser session.

use aes_gcm::aead::{Aead, KeyInit, OsRng, rand_core::RngCore};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest, Sha256};

/// Encrypt `plaintext` with a 32-byte key.
pub fn encrypt_secret(key: &[u8; 32], plaintext: &[u8]) -> anyhow::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)?;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext)
        .map_err(|_| anyhow::anyhow!("encryption failed"))?;
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt a value produced by [`encrypt_secret`].
pub fn decrypt_secret(key: &[u8; 32], data: &[u8]) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(data.len() > 12, "ciphertext too short");
    let cipher = Aes256Gcm::new_from_slice(key)?;
    let (nonce, ciphertext) = data.split_at(12);
    cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| anyhow::anyhow!("decryption failed"))
}

/// Lowercase hex SHA-256, used for API key / token / session / invite hashes.
pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper_detection() {
        let key = [3u8; 32];
        let sealed = encrypt_secret(&key, b"ma3k_example").unwrap();
        assert_eq!(decrypt_secret(&key, &sealed).unwrap(), b"ma3k_example");
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decrypt_secret(&key, &tampered).is_err());
        assert!(decrypt_secret(&[4u8; 32], &sealed).is_err());
    }

    #[test]
    fn nonces_differ() {
        let key = [3u8; 32];
        assert_ne!(
            encrypt_secret(&key, b"x").unwrap(),
            encrypt_secret(&key, b"x").unwrap()
        );
    }

    #[test]
    fn sha256_hex_matches_v1_key_hash_format() {
        assert_eq!(sha256_hex("abc").len(), 64);
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
