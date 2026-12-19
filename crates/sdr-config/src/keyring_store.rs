//! Secure credential storage via the OS keyring.
//!
//! The store is selected at compile time.
//! - **Linux**: Secret Service D-Bus API (GNOME Keyring, `KeePassXC`)
//! - **macOS**: Keychain
//! - **Windows**: Credential Manager

use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error};
use once_cell::sync::OnceCell;

static PLATFORM: Backend = Backend::new(platform_store);

struct Backend {
    store: OnceCell<Arc<CredentialStore>>,
    connect: fn() -> keyring_core::Result<Arc<CredentialStore>>,
}

impl Backend {
    const fn new(connect: fn() -> keyring_core::Result<Arc<CredentialStore>>) -> Self {
        Self {
            store: OnceCell::new(),
            connect,
        }
    }

    // A session bus can appear after login. Share successful connections
    // across callers and let the next operation retry failed initialization.
    fn store(&self) -> Result<&Arc<CredentialStore>, KeyringError> {
        self.store
            .get_or_try_init(|| (self.connect)().map_err(|_| KeyringError::NoBackend))
    }
}

fn platform_store() -> keyring_core::Result<Arc<CredentialStore>> {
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
        Ok(Store::new()?)
    }
    #[cfg(not(all(any(unix, windows), not(any(target_os = "ios", target_os = "android")))))]
    Err(Error::NoDefaultStore)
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
    backend: &'static Backend,
}

impl KeyringStore {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_string(),
            backend: &PLATFORM,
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
        let store = self.backend.store()?;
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

    use keyring_core::mock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_store(backend: &'static Backend) -> KeyringStore {
        KeyringStore {
            service: "sdr-rs".into(),
            backend,
        }
    }

    #[test]
    fn existing_credentials_survive_updates_and_deletion_is_idempotent() {
        static BACKEND: Backend = Backend::new(|| Ok(mock::Store::new()?));
        let key = "radioreference-password";
        let store = BACKEND.store().unwrap();
        let existing = Entry::new_in_store(store, "sdr-rs", key).unwrap();
        existing.set_password("previous").unwrap();

        let client = test_store(&BACKEND);
        assert_eq!(client.get(key).unwrap().as_deref(), Some("previous"));
        client.set(key, "updated").unwrap();
        assert_eq!(existing.get_password().unwrap(), "updated");
        assert!(test_store(&BACKEND).has(key).unwrap());
        client.delete(key).unwrap();
        client.delete(key).unwrap();
        assert_eq!(client.get(key).unwrap(), None);
        assert!(!client.has(key).unwrap());
    }

    #[test]
    fn failed_connection_is_retried_and_success_is_shared() {
        static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
        static BACKEND: Backend = Backend::new(|| {
            if ATTEMPTS.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(Error::PlatformFailure(
                    std::io::Error::other("bus not ready").into(),
                ));
            }
            Ok(mock::Store::new()?)
        });
        let client = test_store(&BACKEND);
        assert!(matches!(client.get("key"), Err(KeyringError::NoBackend)));
        client.set("key", "value").unwrap();
        assert_eq!(
            test_store(&BACKEND).get("key").unwrap().as_deref(),
            Some("value")
        );
        assert_eq!(ATTEMPTS.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn unsupported_platform_returns_no_backend_for_every_operation() {
        static UNSUPPORTED: Backend = Backend::new(|| Err(Error::NoDefaultStore));
        let client = test_store(&UNSUPPORTED);
        assert!(matches!(client.get("key"), Err(KeyringError::NoBackend)));
        assert!(matches!(client.has("key"), Err(KeyringError::NoBackend)));
        assert!(matches!(
            client.set("key", "value"),
            Err(KeyringError::NoBackend)
        ));
        assert!(matches!(client.delete("key"), Err(KeyringError::NoBackend)));
    }

    #[test]
    fn locked_store_requests_fallback_without_losing_the_entry() {
        static BACKEND: Backend = Backend::new(|| Ok(mock::Store::new()?));
        let client = test_store(&BACKEND);
        client.set("key", "value").unwrap();
        let entry = client.entry("key").unwrap();
        let cred = entry.as_any().downcast_ref::<mock::Cred>().unwrap();
        cred.set_error(Error::NoStorageAccess(
            std::io::Error::other("locked").into(),
        ));
        assert!(matches!(client.get("key"), Err(KeyringError::NoBackend)));
        assert_eq!(client.get("key").unwrap().as_deref(), Some("value"));
        cred.set_error(Error::Invalid("key".into(), "invalid".into()));
        assert!(matches!(client.get("key"), Err(KeyringError::Platform(_))));
    }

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
