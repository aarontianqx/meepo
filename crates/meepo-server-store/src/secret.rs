//! Encryption of credentials at rest: AES-256-GCM under a key the operator supplies.

use std::fmt;

use aes_gcm::aead::{Aead, Generate, Key, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};

const NONCE_BYTES: usize = 12;

/// The operator's master key (`MEEPO_SECRET_KEY`): 32 bytes written as 64 hex characters.
#[derive(Clone)]
pub struct SecretKey(Key<Aes256Gcm>);

/// Why a credential could not be sealed or opened.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("the key must be 64 hexadecimal characters (32 bytes)")]
    BadKey,
    #[error("the stored credential cannot be decrypted with this key")]
    Unreadable,
    #[error("the credential could not be encrypted")]
    Seal,
}

impl SecretKey {
    /// Parses the key from its hex form.
    pub fn parse(hex: &str) -> Result<SecretKey, SecretError> {
        let hex = hex.trim();
        if hex.len() != 64 || !hex.is_ascii() {
            return Err(SecretError::BadKey);
        }
        let mut key = Key::<Aes256Gcm>::default();
        for (byte, pair) in key.iter_mut().zip(hex.as_bytes().chunks(2)) {
            let digits = std::str::from_utf8(pair).map_err(|_| SecretError::BadKey)?;
            *byte = u8::from_str_radix(digits, 16).map_err(|_| SecretError::BadKey)?;
        }
        Ok(SecretKey(key))
    }

    /// `nonce || ciphertext`. `context` (the owning row's id) is authenticated but not stored, so a
    /// ciphertext copied into another row no longer opens.
    pub(crate) fn seal(&self, context: &str, plaintext: &str) -> Result<Vec<u8>, SecretError> {
        let nonce = Nonce::generate();
        let ciphertext = Aes256Gcm::new(&self.0)
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: context.as_bytes(),
                },
            )
            .map_err(|_| SecretError::Seal)?;
        let mut sealed = nonce.to_vec();
        sealed.extend(ciphertext);
        Ok(sealed)
    }

    /// The plaintext of a value [`SecretKey::seal`] produced for the same `context`.
    pub(crate) fn open(&self, context: &str, sealed: &[u8]) -> Result<String, SecretError> {
        let (nonce, ciphertext) = sealed
            .split_at_checked(NONCE_BYTES)
            .ok_or(SecretError::Unreadable)?;
        let nonce = Nonce::try_from(nonce).map_err(|_| SecretError::Unreadable)?;
        let plaintext = Aes256Gcm::new(&self.0)
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: context.as_bytes(),
                },
            )
            .map_err(|_| SecretError::Unreadable)?;
        String::from_utf8(plaintext).map_err(|_| SecretError::Unreadable)
    }
}

impl fmt::Debug for SecretKey {
    // The key must never reach a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fill: &str) -> SecretKey {
        SecretKey::parse(&fill.repeat(32)).unwrap()
    }

    #[test]
    fn a_sealed_value_opens_under_the_same_key_and_context() {
        let key = key("ab");
        let sealed = key.seal("prov_1", "sk-secret").unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"sk-secret"));
        assert_eq!(key.open("prov_1", &sealed).unwrap(), "sk-secret");
    }

    #[test]
    fn the_same_value_seals_differently_each_time() {
        let key = key("ab");
        assert_ne!(
            key.seal("p", "same").unwrap(),
            key.seal("p", "same").unwrap()
        );
    }

    #[test]
    fn another_key_context_or_corruption_does_not_open() {
        let sealed = key("ab").seal("prov_1", "sk-secret").unwrap();
        assert!(key("cd").open("prov_1", &sealed).is_err());
        assert!(key("ab").open("prov_2", &sealed).is_err());
        let mut corrupt = sealed.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(key("ab").open("prov_1", &corrupt).is_err());
        assert!(key("ab").open("prov_1", &sealed[..5]).is_err());
    }

    #[test]
    fn only_a_64_digit_hex_key_parses() {
        for bad in ["", "ab", &"zz".repeat(32), &"ab".repeat(33)] {
            assert!(SecretKey::parse(bad).is_err(), "{bad:?}");
        }
        assert!(SecretKey::parse(&"AB".repeat(32)).is_ok());
    }

    #[test]
    fn the_key_is_not_printed() {
        assert_eq!(format!("{:?}", key("ab")), "SecretKey(<redacted>)");
    }
}
