//! Encryption for channel targets (webhook URLs and their secrets) and for the credentials in a
//! site's crawl access settings (basic auth password, custom header values).
//!
//! AES-256-GCM with a key derived from `SECRET_KEY`, one key per purpose (a fixed label each); the
//! key itself is never stored. The stored form is a random 12-byte nonce followed by the
//! ciphertext (which ends in the 16-byte tag). Site credentials are also bound to their site
//! (the site ID as associated data), so a sealed value copied to another site's row won't open.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;

/// The fixed label the channel key is derived under, so the same `SECRET_KEY` can serve other
/// purposes later without sharing a key.
const KEY_LABEL: &[u8] = b"codoseo channel key v1";
const NONCE_LEN: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("the stored value is too short to be valid")]
    TooShort,
    #[error("the stored value could not be decrypted (wrong key or damaged data)")]
    Decrypt,
}

/// The AES-256-GCM key for channel targets.
#[derive(Clone)]
pub struct ChannelKey {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for ChannelKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChannelKey(..)")
    }
}

impl ChannelKey {
    /// HMAC-SHA256 of the fixed label, keyed by `secret_key`: 32 bytes.
    pub fn derive(secret_key: &str) -> ChannelKey {
        ChannelKey {
            cipher: cipher_for(secret_key, KEY_LABEL),
        }
    }

    /// Nonce (12 random bytes) followed by the ciphertext and tag.
    pub fn encrypt(&self, plaintext: &[u8]) -> Vec<u8> {
        seal(&self.cipher, plaintext, b"")
    }

    /// Reverses [`ChannelKey::encrypt`]; fails on a wrong key or any changed byte.
    pub fn decrypt(&self, bytes: &[u8]) -> Result<Vec<u8>, CryptoError> {
        open(&self.cipher, bytes, b"")
    }
}

/// The label the site access key is derived under.
const ACCESS_KEY_LABEL: &[u8] = b"codoseo site access key v1";

/// The AES-256-GCM key for the credentials in sites' access settings: its own key, derived from
/// `SECRET_KEY` under its own label.
#[derive(Clone)]
pub struct AccessKey {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for AccessKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessKey(..)")
    }
}

impl AccessKey {
    pub fn derive(secret_key: &str) -> AccessKey {
        AccessKey {
            cipher: cipher_for(secret_key, ACCESS_KEY_LABEL),
        }
    }

    /// Seals `plaintext` bound to `owner` (the site's ID): nonce, then ciphertext and tag.
    pub fn seal(&self, plaintext: &[u8], owner: &[u8]) -> Vec<u8> {
        seal(&self.cipher, plaintext, owner)
    }

    /// Reverses [`AccessKey::seal`]; fails on a wrong key, another owner or any changed byte.
    pub fn open(&self, bytes: &[u8], owner: &[u8]) -> Result<Vec<u8>, CryptoError> {
        open(&self.cipher, bytes, owner)
    }
}

/// HMAC-SHA256 of `label`, keyed by `secret_key`: 32 bytes, an AES-256 key.
fn cipher_for(secret_key: &str, label: &[u8]) -> Aes256Gcm {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(label);
    let key = mac.finalize().into_bytes();
    Aes256Gcm::new_from_slice(&key).expect("HMAC-SHA256 output is 32 bytes")
}

fn seal(cipher: &Aes256Gcm, plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::try_from(&nonce_bytes[..]).expect("nonce is 12 bytes");
    let sealed = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("AES-GCM encryption of an in-memory buffer cannot fail");
    let mut out = Vec::with_capacity(NONCE_LEN + sealed.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&sealed);
    out
}

fn open(cipher: &Aes256Gcm, bytes: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if bytes.len() <= NONCE_LEN {
        return Err(CryptoError::TooShort);
    }
    let (nonce_bytes, sealed) = bytes.split_at(NONCE_LEN);
    let nonce = Nonce::try_from(nonce_bytes).map_err(|_| CryptoError::TooShort)?;
    cipher
        .decrypt(&nonce, Payload { msg: sealed, aad })
        .map_err(|_| CryptoError::Decrypt)
}

#[cfg(test)]
mod access_key_tests {
    use super::*;

    #[test]
    fn sealed_credentials_open_only_with_the_same_key_and_site() {
        let key = AccessKey::derive("k1");
        let sealed = key.seal(b"hunter2", b"site-a");
        assert!(!sealed.windows(7).any(|w| w == b"hunter2"));
        assert_eq!(key.open(&sealed, b"site-a").unwrap(), b"hunter2");
        assert!(key.open(&sealed, b"site-b").is_err());
        assert!(AccessKey::derive("k2").open(&sealed, b"site-a").is_err());
        // Not the channel key either, though both come from the same SECRET_KEY.
        assert!(ChannelKey::derive("k1").decrypt(&sealed).is_err());
        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(key.open(&damaged, b"site-a").is_err());
        assert!(key.open(b"short", b"site-a").is_err());
    }
}
