//! Sealed credential storage for LG webOS 3.5 using AES-256-GCM + HKDF-SHA256.
//!
//! Derives a device-bound key from `/etc/machine-id` (when readable) plus a
//! 32-byte random `.device_key` (`0o600`) persisted inside the `0o700`
//! credential directory, and seals each grant with a 12-byte random nonce and
//! AAD bound to `SERVICE` + slot key.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use ring::rand::SecureRandom;
use ring::{aead, hkdf};

use crate::credentials::SERVICE;
const SEALED_HEADER: &[u8] = b"spotifast-sealed-grant-1\0";
const APP_ID: &str = "rocks.spotifast.app";
const DEVICE_KEY_FILE: &str = ".device_key";
const DEVICE_KEY_LEN: usize = 32;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
pub enum SealedError {
    #[error("credential store I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("random number generation failed")]
    Rng,
    #[error("sealed credential payload is invalid or corrupted")]
    Crypto,
    #[error("invalid credential slot name")]
    InvalidSlot,
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, mutable reference; a volatile
        // write ensures the compiler cannot elide wiping secret material.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

fn validate_slot(slot: &str) -> Result<(), SealedError> {
    if slot.is_empty()
        || slot == "."
        || slot == ".."
        || slot.starts_with('.')
        || slot.contains("..")
        || slot.bytes().any(|b| matches!(b, b'/' | b'\\' | b'\0'))
    {
        return Err(SealedError::InvalidSlot);
    }
    Ok(())
}

/// Injectively encodes `slot` using `%XX` for any byte outside `[A-Za-z0-9_-]`.
/// Because `%` itself encodes to `%25`, distinct slots never collide.
fn encode_slot_stem(slot: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(slot.len());
    for byte in slot.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn ensure_private_dir(dir: &Path) -> Result<(), SealedError> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_private_atomic(
    dir: &Path,
    target: &Path,
    stem: &str,
    data: &[u8],
) -> Result<(), SealedError> {
    ensure_private_dir(dir)?;
    let safe_stem = encode_slot_stem(stem);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{safe_stem}.{}.{seq}.tmp", std::process::id()));

    let write_result = (|| -> Result<(), SealedError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)?;
        if let Ok(dir_handle) = File::open(dir) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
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

    /// Validates `slot` and returns its unique, collision-free on-disk path inside `self.dir`.
    pub fn checked_slot_path(&self, slot: &str) -> Result<PathBuf, SealedError> {
        validate_slot(slot)?;
        Ok(self.dir.join(format!("{}.sealed", encode_slot_stem(slot))))
    }

    /// Returns the validated on-disk path for `slot` inside `self.dir`.
    pub fn slot_path(&self, slot: &str) -> Result<PathBuf, SealedError> {
        self.checked_slot_path(slot)
    }

    fn slot_aad(slot: &str) -> Vec<u8> {
        format!("{SERVICE}\n{slot}").into_bytes()
    }

    /// Seals `secret` with a 12-byte random nonce and `context` as AAD.
    pub fn seal(&self, secret: &[u8], context: &[u8]) -> Result<Vec<u8>, SealedError> {
        let key = self.derived_key()?;
        let mut nonce = [0u8; aead::NONCE_LEN];
        ring::rand::SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| SealedError::Rng)?;

        let mut payload = secret.to_vec();
        if key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(context),
                &mut payload,
            )
            .is_err()
        {
            zeroize_bytes(&mut payload);
            return Err(SealedError::Crypto);
        }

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
        let plaintext_len = match key.open_in_place(
            aead::Nonce::assume_unique_for_key(nonce_array),
            aead::Aad::from(context),
            &mut buf,
        ) {
            Ok(plaintext) => plaintext.len(),
            Err(_) => {
                zeroize_bytes(&mut buf);
                return Err(SealedError::Crypto);
            }
        };
        zeroize_bytes(&mut buf[plaintext_len..]);
        buf.truncate(plaintext_len);
        Ok(buf)
    }

    /// Reads and unseals a named slot file from `self.dir`.
    pub fn read_slot(&self, slot: &str) -> Result<Option<Vec<u8>>, SealedError> {
        let path = self.checked_slot_path(slot)?;
        match fs::read(&path) {
            Ok(bytes) => self.unseal(&bytes, &Self::slot_aad(slot)).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(SealedError::Io(err)),
        }
    }

    /// Seals and atomically writes a named slot file with `0o600` permissions
    /// inside a `0o700` directory, fsynced before rename.
    pub fn write_slot(&self, slot: &str, secret: &[u8]) -> Result<(), SealedError> {
        let target = self.checked_slot_path(slot)?;
        ensure_private_dir(&self.dir)?;
        let sealed = self.seal(secret, &Self::slot_aad(slot))?;
        write_private_atomic(&self.dir, &target, slot, &sealed)
    }

    /// Securely deletes a named slot file by overwriting it with zeros and
    /// fsyncing before unlinking. Ignores `NotFound`.
    pub fn secure_delete_slot(&self, slot: &str) -> Result<(), SealedError> {
        let path = self.checked_slot_path(slot)?;
        match OpenOptions::new().write(true).open(&path) {
            Ok(mut file) => {
                if let Ok(meta) = file.metadata() {
                    let len = usize::try_from(meta.len()).unwrap_or(0);
                    if len > 0 {
                        let zeros = vec![0u8; len.min(64 * 1024)];
                        let mut remaining = len;
                        while remaining > 0 {
                            let chunk = remaining.min(zeros.len());
                            let _ = file.write_all(&zeros[..chunk]);
                            remaining -= chunk;
                        }
                        let _ = file.sync_all();
                    }
                }
                drop(file);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) => {
                // Still attempt unlink below so permission errors are reported accurately.
            }
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(SealedError::Io(err)),
        }
    }

    /// Deletes a named slot file if it exists (delegates to [`Self::secure_delete_slot`]).
    pub fn delete_slot(&self, slot: &str) -> Result<(), SealedError> {
        self.secure_delete_slot(slot)
    }

    fn derived_key(&self) -> Result<&aead::LessSafeKey, SealedError> {
        if let Some(key) = self.key.get() {
            return Ok(key);
        }
        let mut device_key = self.load_or_create_device_key()?;
        let mut machine_id = fs::read("/etc/machine-id").unwrap_or_default();
        let mut ikm = Vec::with_capacity(machine_id.len() + device_key.len());
        ikm.extend_from_slice(&machine_id);
        ikm.extend_from_slice(&device_key);

        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, APP_ID.as_bytes());
        let prk = salt.extract(&ikm);

        zeroize_bytes(&mut ikm);
        zeroize_bytes(&mut device_key);
        zeroize_bytes(&mut machine_id);

        let okm = prk
            .expand(&[b"webos-sealed-files-v1"], &aead::AES_256_GCM)
            .map_err(|_| SealedError::Crypto)?;
        let derived = aead::LessSafeKey::new(okm.into());
        Ok(self.key.get_or_init(|| derived))
    }

    fn load_or_create_device_key(&self) -> Result<[u8; DEVICE_KEY_LEN], SealedError> {
        ensure_private_dir(&self.dir)?;
        let path = self.dir.join(DEVICE_KEY_FILE);
        match fs::read(&path) {
            Ok(mut bytes) if bytes.len() == DEVICE_KEY_LEN => {
                let mut key = [0u8; DEVICE_KEY_LEN];
                key.copy_from_slice(&bytes);
                zeroize_bytes(&mut bytes);
                Ok(key)
            }
            Ok(mut bytes) => {
                zeroize_bytes(&mut bytes);
                Err(SealedError::Crypto)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut key = [0u8; DEVICE_KEY_LEN];
                ring::rand::SystemRandom::new()
                    .fill(&mut key)
                    .map_err(|_| SealedError::Rng)?;
                if let Err(err) = write_private_atomic(&self.dir, &path, "device_key", &key) {
                    zeroize_bytes(&mut key);
                    return Err(err);
                }
                Ok(key)
            }
            Err(err) => Err(SealedError::Io(err)),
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
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "spotifast-webos-sealed-{name}-{}-{seq}",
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

        assert!(matches!(
            store.unseal(&sealed, b"slot-b"),
            Err(SealedError::Crypto)
        ));
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(matches!(
            store.unseal(&sealed, b"slot-a"),
            Err(SealedError::Crypto)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_ciphertext_cannot_be_transplanted_across_slots() {
        let dir = temp_store_dir("transplant");
        let store = WebOsSealedFiles::new(dir.clone());
        store
            .write_slot("profile1:personal-web", b"dummy-personal-token")
            .unwrap();

        let on_disk = fs::read(store.checked_slot_path("profile1:personal-web").unwrap()).unwrap();
        fs::write(
            store.checked_slot_path("profile1:shared-web").unwrap(),
            &on_disk,
        )
        .unwrap();

        assert!(matches!(
            store.read_slot("profile1:shared-web"),
            Err(SealedError::Crypto)
        ));
        assert_eq!(
            store.read_slot("profile1:personal-web").unwrap().as_deref(),
            Some(b"dummy-personal-token".as_slice())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_file_round_trip_uses_0700_dir_and_0600_file_permissions() {
        let dir = temp_store_dir("slots");
        let store = WebOsSealedFiles::new(dir.clone());
        store.write_slot("playback", b"cred-bytes").unwrap();

        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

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
        store.secure_delete_slot("playback").unwrap();
        assert!(!dir.join("playback.sealed").exists());
        assert_eq!(store.read_slot("playback").unwrap(), None);
        // Deleting a missing slot is idempotent.
        store.secure_delete_slot("playback").unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_device_key_is_not_silently_overwritten() {
        let dir = temp_store_dir("corrupt-key");
        fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join(DEVICE_KEY_FILE);
        let corrupt = b"short-corrupt-key";
        fs::write(&key_path, corrupt).unwrap();

        let store = WebOsSealedFiles::new(dir.clone());
        assert!(matches!(
            store.write_slot("playback", b"cred-bytes"),
            Err(SealedError::Crypto)
        ));
        assert!(matches!(
            store.seal(b"secret", b"ctx"),
            Err(SealedError::Crypto)
        ));
        // The existing `.device_key` file must remain untouched (not clobbered).
        assert_eq!(fs::read(&key_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_device_key_returns_io_error_without_overwriting() {
        let dir = temp_store_dir("unreadable-key");
        let store = WebOsSealedFiles::new(dir.clone());
        store.write_slot("playback", b"cred-bytes").unwrap();
        let key_path = dir.join(DEVICE_KEY_FILE);
        let original_key = fs::read(&key_path).unwrap();

        // Remove read permissions from `.device_key`.
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o000)).unwrap();
        let fresh_store = WebOsSealedFiles::new(dir.clone());
        let read_result = fresh_store.read_slot("playback");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();

        // When running as root, chmod 0o000 may still be readable; only assert
        // Io error when the OS actually denied the read.
        if unsafe { libc::geteuid() } != 0 {
            assert!(matches!(read_result, Err(SealedError::Io(_))));
        }
        assert_eq!(fs::read(&key_path).unwrap(), original_key);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_and_invalid_slots_are_rejected() {
        let dir = temp_store_dir("invalid-slots");
        let store = WebOsSealedFiles::new(dir.clone());

        for bad in [
            "../x", "/tmp/x", "a/b", "a\\b", "", ".", "..", ".hidden", "a..b", "a\0b",
        ] {
            assert!(
                matches!(store.checked_slot_path(bad), Err(SealedError::InvalidSlot)),
                "expected InvalidSlot for checked_slot_path({bad:?})"
            );
            assert!(
                matches!(store.read_slot(bad), Err(SealedError::InvalidSlot)),
                "expected InvalidSlot for read_slot({bad:?})"
            );
            assert!(
                matches!(
                    store.write_slot(bad, b"secret"),
                    Err(SealedError::InvalidSlot)
                ),
                "expected InvalidSlot for write_slot({bad:?})"
            );
            assert!(
                matches!(store.secure_delete_slot(bad), Err(SealedError::InvalidSlot)),
                "expected InvalidSlot for secure_delete_slot({bad:?})"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn distinct_slots_never_collide_on_disk() {
        let dir = temp_store_dir("no-collision");
        let store = WebOsSealedFiles::new(dir.clone());

        let path_colon = store.checked_slot_path("a:b").unwrap();
        let path_under = store.checked_slot_path("a_b").unwrap();
        let path_dot = store.checked_slot_path("a.b").unwrap();
        let path_pct = store.checked_slot_path("a%3Ab").unwrap();

        assert_ne!(path_colon, path_under);
        assert_ne!(path_colon, path_dot);
        assert_ne!(path_colon, path_pct);
        assert_ne!(path_under, path_dot);

        store.write_slot("a:b", b"secret-colon").unwrap();
        store.write_slot("a_b", b"secret-under").unwrap();
        store.write_slot("a.b", b"secret-dot").unwrap();

        assert_eq!(
            store.read_slot("a:b").unwrap().as_deref(),
            Some(b"secret-colon".as_slice())
        );
        assert_eq!(
            store.read_slot("a_b").unwrap().as_deref(),
            Some(b"secret-under".as_slice())
        );
        assert_eq!(
            store.read_slot("a.b").unwrap().as_deref(),
            Some(b"secret-dot".as_slice())
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
