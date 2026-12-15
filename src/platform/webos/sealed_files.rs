//! Sealed credential storage for LG webOS 3.5 using AES-256-GCM + HKDF-SHA256.
//!
//! Derives a device-bound key from `/etc/machine-id` (when readable) plus a
//! 32-byte random `.device_key` (`0o600`) persisted inside the credential
//! directory, and seals each grant with a 12-byte random nonce and AAD.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ring::rand::SecureRandom;
use ring::{aead, hkdf};

const SEALED_HEADER: &[u8] = b"spotifast-sealed-grant-1\0";
const APP_ID: &str = "rocks.spotifast.app";
const DEVICE_KEY_FILE: &str = ".device_key";
const DEVICE_KEY_LEN: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum SealedError {
    #[error("credential store I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("random number generation failed")]
    Rng,
    #[error("sealed credential payload is invalid or corrupted")]
    Crypto,
}

/// Sealed file backend for webOS 3.5.
pub struct WebOsSealedFiles {
    dir: PathBuf,
    key: OnceLock<aead::LessSafeKey>,
}

impl WebOsSealedFiles {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            key: OnceLock::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Seals `secret` with a 12-byte random nonce and `context` as AAD.
    pub fn seal(&self, secret: &[u8], context: &[u8]) -> Result<Vec<u8>, SealedError> {
        let key = self.derived_key()?;
        let mut nonce = [0u8; aead::NONCE_LEN];
        ring::rand::SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| SealedError::Rng)?;

        let mut payload = secret.to_vec();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(context),
            &mut payload,
        )
        .map_err(|_| SealedError::Crypto)?;

        let mut out = Vec::with_capacity(SEALED_HEADER.len() + aead::NONCE_LEN + payload.len());
        out.extend_from_slice(SEALED_HEADER);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Unseals a payload produced by [`Self::seal`] with matching `context` AAD.
    pub fn unseal(&self, sealed: &[u8], context: &[u8]) -> Result<Vec<u8>, SealedError> {
        let rest = sealed
            .strip_prefix(SEALED_HEADER)
            .ok_or(SealedError::Crypto)?;
        if rest.len() < aead::NONCE_LEN + aead::AES_256_GCM.tag_len() {
            return Err(SealedError::Crypto);
        }
        let (nonce_bytes, ciphertext) = rest.split_at(aead::NONCE_LEN);
        let nonce_array: [u8; aead::NONCE_LEN] =
            nonce_bytes.try_into().map_err(|_| SealedError::Crypto)?;
        let key = self.derived_key()?;
        let mut buf = ciphertext.to_vec();
        let plaintext = key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce_array),
                aead::Aad::from(context),
                &mut buf,
            )
            .map_err(|_| SealedError::Crypto)?;
        Ok(plaintext.to_vec())
    }

    /// Reads and unseals a named slot file from `self.dir`.
    pub fn read_slot(&self, slot: &str) -> Result<Option<Vec<u8>>, SealedError> {
        let path = self.slot_path(slot);
        match fs::read(&path) {
            Ok(bytes) => self.unseal(&bytes, slot.as_bytes()).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(SealedError::Io(err)),
        }
    }

    /// Seals and atomically writes a named slot file with `0o600` permissions.
    pub fn write_slot(&self, slot: &str, secret: &[u8]) -> Result<(), SealedError> {
        fs::create_dir_all(&self.dir)?;
        let sealed = self.seal(secret, slot.as_bytes())?;
        let target = self.slot_path(slot);
        let tmp = self.dir.join(format!(".{slot}.tmp"));
        fs::write(&tmp, &sealed)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, &target)?;
        Ok(())
    }

    /// Deletes a named slot file if it exists.
    pub fn delete_slot(&self, slot: &str) -> Result<(), SealedError> {
        let path = self.slot_path(slot);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(SealedError::Io(err)),
        }
    }

    fn slot_path(&self, slot: &str) -> PathBuf {
        self.dir.join(format!("{slot}.sealed"))
    }

    fn derived_key(&self) -> Result<&aead::LessSafeKey, SealedError> {
        if let Some(key) = self.key.get() {
            return Ok(key);
        }
        let device_key = self.load_or_create_device_key()?;
        let machine_id = fs::read("/etc/machine-id").unwrap_or_default();
        let mut ikm = Vec::with_capacity(machine_id.len() + device_key.len());
        ikm.extend_from_slice(&machine_id);
        ikm.extend_from_slice(&device_key);

        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, APP_ID.as_bytes());
        let prk = salt.extract(&ikm);
        let okm = prk
            .expand(&[b"webos-sealed-files-v1"], &aead::AES_256_GCM)
            .map_err(|_| SealedError::Crypto)?;
        let derived = aead::LessSafeKey::new(okm.into());
        Ok(self.key.get_or_init(|| derived))
    }

    fn load_or_create_device_key(&self) -> Result<[u8; DEVICE_KEY_LEN], SealedError> {
        fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(DEVICE_KEY_FILE);
        match fs::read(&path) {
            Ok(bytes) if bytes.len() == DEVICE_KEY_LEN => {
                let mut key = [0u8; DEVICE_KEY_LEN];
                key.copy_from_slice(&bytes);
                Ok(key)
            }
            Ok(_) | Err(_) => {
                let mut key = [0u8; DEVICE_KEY_LEN];
                ring::rand::SystemRandom::new()
                    .fill(&mut key)
                    .map_err(|_| SealedError::Rng)?;
                let tmp = self.dir.join(".device_key.tmp");
                fs::write(&tmp, key)?;
                fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
                fs::rename(&tmp, &path)?;
                Ok(key)
            }
        }
    }
}

impl crate::platform::CredentialSealer for WebOsSealedFiles {
    fn seal(&self, secret: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
        self.seal(secret, context).map_err(|e| e.to_string())
    }

    fn unseal(&self, sealed: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
        self.unseal(sealed, context).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "spotifast-webos-sealed-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn seal_and_unseal_round_trip() {
        let dir = temp_store_dir("roundtrip");
        let store = WebOsSealedFiles::new(dir.clone());
        let secret = b"spotify-refresh-token-payload";
        let context = b"rocks.spotifast.Spotifast\npersonal-web";

        let sealed = store.seal(secret, context).unwrap();
        assert!(sealed.starts_with(SEALED_HEADER));
        assert_ne!(&sealed[SEALED_HEADER.len() + aead::NONCE_LEN..], secret);

        let unsealed = store.unseal(&sealed, context).unwrap();
        assert_eq!(unsealed, secret);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_aad_or_tampered_ciphertext_fails() {
        let dir = temp_store_dir("tamper");
        let store = WebOsSealedFiles::new(dir.clone());
        let mut sealed = store.seal(b"secret", b"slot-a").unwrap();

        assert!(store.unseal(&sealed, b"slot-b").is_err());
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(store.unseal(&sealed, b"slot-a").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_file_round_trip_uses_0600_permissions() {
        let dir = temp_store_dir("slots");
        let store = WebOsSealedFiles::new(dir.clone());
        store.write_slot("playback", b"cred-bytes").unwrap();

        let key_mode = fs::metadata(dir.join(DEVICE_KEY_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(key_mode, 0o600);

        let slot_mode = fs::metadata(dir.join("playback.sealed"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(slot_mode, 0o600);

        assert_eq!(
            store.read_slot("playback").unwrap().as_deref(),
            Some(b"cred-bytes".as_slice())
        );
        store.delete_slot("playback").unwrap();
        assert_eq!(store.read_slot("playback").unwrap(), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
