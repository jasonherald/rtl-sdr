//! Secure credential storage via the OS keyring.
//!
//! The store is selected at compile time.
//! - **Linux**: Secret Service D-Bus API (GNOME Keyring, `KeePassXC`)
//! - **macOS**: Keychain
//! - **Windows**: Credential Manager

use std::sync::{Arc, LazyLock};

use keyring_core::{CredentialStore, Entry, Error};

// Keep one connection, initialized on the first credential operation. Using
// an explicit store leaves keyring-core's process-wide default untouched.
static STORE: LazyLock<Option<Arc<CredentialStore>>> = LazyLock::new(platform_store);

fn platform_store() -> Option<Arc<CredentialStore>> {
    #[cfg(target_os = "macos")]
    use apple_native_keyring_store::keychain::Store;
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    use dbus_secret_service_keyring_store::Store;
    #[cfg(target_os = "windows")]
    use windows_native_keyring_store::Store;

    #[cfg(all(any(unix, windows), not(any(target_os = "ios", target_os = "android"))))]
    {
        Some(Store::new().ok()?)
    }
    #[cfg(not(all(any(unix, windows), not(any(target_os = "ios", target_os = "android")))))]
    None
}

/// Error type for keyring operations.
#[derive(Debug, thiserror::Error)]
pub enum KeyringError {
    #[error("no secure storage available — install GNOME Keyring or KeePassXC")]
    NoBackend,
    #[error("keyring error: {0}")]
    Platform(String),
}

/// Thin wrapper around the OS keyring for storing secrets.
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_string(),
        }
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), KeyringError> {
        let entry = self.entry(key)?;
        entry.set_password(value).map_err(map_keyring_error)
    }

    pub fn get(&self, key: &str) -> Result<Option<String>, KeyringError> {
        let entry = self.entry(key)?;
        match entry.get_password() {
            Ok(val) => Ok(Some(val)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(map_keyring_error(e)),
        }
    }

    pub fn delete(&self, key: &str) -> Result<(), KeyringError> {
        let entry = self.entry(key)?;
        match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(map_keyring_error(e)),
        }
    }

    /// Check whether a credential exists for the given key.
    ///
    /// The Secret Service API has no metadata-only existence query, so
    /// this reads the secret (and on a locked GNOME Keyring triggers the
    /// unlock prompt). Call it off the main thread, or cache the result.
    ///
    /// # Errors
    ///
    /// Returns a [`KeyringError`] if the keyring backend is unavailable.
    pub fn has(&self, key: &str) -> Result<bool, KeyringError> {
        self.get(key).map(|val| val.is_some())
    }

    fn entry(&self, key: &str) -> Result<Entry, KeyringError> {
        let store = STORE.as_ref().ok_or(KeyringError::NoBackend)?;
        Entry::new_in_store(store, &self.service, key).map_err(map_keyring_error)
    }
}

/// A locked or unreachable store lets the caller use its existing fallback.
fn map_keyring_error(e: Error) -> KeyringError {
    match e {
        Error::NoStorageAccess(_) | Error::NoDefaultStore => KeyringError::NoBackend,
        other => KeyringError::Platform(other.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Verify persistence on a desktop with an unlocked credential store.
    /// Run with `cargo test -p sdr-config -- --ignored`.
    #[test]
    #[ignore = "requires a real OS keyring (Secret Service / Keychain)"]
    fn keyring_round_trip_against_real_backend() {
        let store = KeyringStore::new("sdr-rs-keyring-selftest");
        let key = "round-trip-probe-681";
        let secret = "s3cr3t-value";

        store.set(key, secret).expect("set on a real backend");
        assert_eq!(
            store.get(key).expect("get on a real backend").as_deref(),
            Some(secret),
            "value must persist and round-trip through the keyring",
        );

        assert!(store.has(key).unwrap());
        store.set(key, "updated").unwrap();
        assert_eq!(store.get(key).unwrap().as_deref(), Some("updated"));
        store.delete(key).expect("delete on a real backend");
        store.delete(key).expect("deletion should be idempotent");
        assert_eq!(
            store.get(key).expect("get after delete"),
            None,
            "entry must be gone after delete",
        );
    }
}
