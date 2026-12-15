//! The operating system's secret store, where rune keeps the keys that seal
//! its secret files (see [`crate::session`]).
//!
//! [`SystemKeychain`] is the platform's own store: the login Keychain on
//! macOS, Credential Manager on Windows, the Secret Service (GNOME Keyring,
//! KWallet) over D-Bus on Linux and the BSDs. Headless machines often have
//! none; callers then fall back to an owner-only file. Setting
//! `RUNE_NO_KEYCHAIN` to anything but empty or `0` makes rune behave as if
//! there were none.
//!
//! [`MemoryKeychain`] keeps secrets in this process only (tests, and
//! applications that manage their own storage).

use std::collections::HashMap;
use std::sync::Mutex;

/// The service name rune's entries are filed under in the system keychain.
pub const SERVICE: &str = "rune";

/// Why a keychain could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// There is no keychain to use here (none installed or running, or
    /// `RUNE_NO_KEYCHAIN` is set). Callers may fall back to a file.
    #[error("no system keychain is available: {0}")]
    Unavailable(String),
    /// The keychain is there but refused or failed the request (locked,
    /// access denied, a platform error).
    #[error("the system keychain failed: {0}")]
    Failed(String),
}

/// A place to keep small secrets by name.
pub trait Keychain: Send + Sync {
    /// What to call this store in messages ("the system keychain").
    fn describe(&self) -> &'static str;
    /// The secret filed as `account`, `None` when there is no such entry.
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, KeychainError>;
    /// File `secret` as `account`, replacing any earlier one.
    fn set(&self, account: &str, secret: &[u8]) -> Result<(), KeychainError>;
    /// Remove the entry `account`; removing a missing entry succeeds.
    fn delete(&self, account: &str) -> Result<(), KeychainError>;
}

/// A shared keychain is a keychain (several [`crate::SessionKeys`] over one store).
impl<K: Keychain + ?Sized> Keychain for std::sync::Arc<K> {
    fn describe(&self) -> &'static str {
        (**self).describe()
    }
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        (**self).get(account)
    }
    fn set(&self, account: &str, secret: &[u8]) -> Result<(), KeychainError> {
        (**self).set(account, secret)
    }
    fn delete(&self, account: &str) -> Result<(), KeychainError> {
        (**self).delete(account)
    }
}

/// The platform's secret store, under the service name [`SERVICE`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemKeychain;

impl SystemKeychain {
    /// True when `RUNE_NO_KEYCHAIN` asks rune not to use the system keychain.
    pub fn disabled_by_environment() -> bool {
        disabled_by(std::env::var_os("RUNE_NO_KEYCHAIN").as_deref())
    }

    fn entry(account: &str) -> Result<keyring::Entry, KeychainError> {
        if Self::disabled_by_environment() {
            return Err(KeychainError::Unavailable("RUNE_NO_KEYCHAIN is set".into()));
        }
        keyring::Entry::new(SERVICE, account).map_err(classify)
    }
}

fn disabled_by(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Sort a keyring error into "there is no keychain" (fall back to a file)
/// and "the keychain failed" (an error to show). The messages carry no
/// secret: keyring errors describe the request, never its data.
fn classify(error: keyring::Error) -> KeychainError {
    use keyring::Error as E;
    match error {
        // No store for this platform, or one that cannot be reached at all
        // (no D-Bus session, no Secret Service running). A locked store or a
        // dismissed prompt (NoStorageAccess) is a failure, not a missing store:
        // falling back to a plain file there would undo the user's choice.
        E::NoDefaultStore => KeychainError::Unavailable(error.to_string()),
        E::PlatformFailure(ref platform) if looks_unreachable(&platform.to_string()) => {
            KeychainError::Unavailable(error.to_string())
        }
        // Never format the data a BadEncoding/BadDataFormat error carries.
        E::BadEncoding(_) | E::BadDataFormat(..) => {
            KeychainError::Failed("an entry holds data in an unexpected format".into())
        }
        other => KeychainError::Failed(other.to_string()),
    }
}

/// D-Bus failures that mean there is no session bus or no Secret Service on
/// it, as zbus and secret-service word them.
fn looks_unreachable(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "dbus_session_bus_address",
        "session bus",
        "no such file or directory",
        "connection refused",
        "serviceunknown",
        "service unknown",
        "not provided by any .service files",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

impl Keychain for SystemKeychain {
    fn describe(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "the macOS Keychain"
        } else if cfg!(windows) {
            "Windows Credential Manager"
        } else {
            "the Secret Service keyring"
        }
    }

    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        match Self::entry(account)?.get_secret() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(classify(e)),
        }
    }

    fn set(&self, account: &str, secret: &[u8]) -> Result<(), KeychainError> {
        Self::entry(account)?.set_secret(secret).map_err(classify)
    }

    fn delete(&self, account: &str) -> Result<(), KeychainError> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(classify(e)),
        }
    }
}

/// Secrets kept in this process's memory only.
#[derive(Default)]
pub struct MemoryKeychain {
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryKeychain {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many entries it holds.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// True when it holds no entry.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl std::fmt::Debug for MemoryKeychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryKeychain")
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

impl Keychain for MemoryKeychain {
    fn describe(&self) -> &'static str {
        "the in-memory keychain"
    }

    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(self.lock().get(account).cloned())
    }

    fn set(&self, account: &str, secret: &[u8]) -> Result<(), KeychainError> {
        self.lock().insert(account.to_owned(), secret.to_vec());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), KeychainError> {
        self.lock().remove(account);
        Ok(())
    }
}

/// A keychain that is never there: everything falls back to files.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoKeychain;

impl Keychain for NoKeychain {
    fn describe(&self) -> &'static str {
        "no keychain"
    }

    fn get(&self, _account: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Err(KeychainError::Unavailable("none configured".into()))
    }

    fn set(&self, _account: &str, _secret: &[u8]) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable("none configured".into()))
    }

    fn delete(&self, _account: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable("none configured".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_switch_takes_only_a_non_empty_non_zero_value() {
        use std::ffi::OsStr;
        assert!(!disabled_by(None));
        assert!(!disabled_by(Some(OsStr::new(""))));
        assert!(!disabled_by(Some(OsStr::new("0"))));
        assert!(disabled_by(Some(OsStr::new("1"))));
        assert!(disabled_by(Some(OsStr::new("yes"))));
    }

    #[test]
    fn a_missing_session_bus_counts_as_no_keychain() {
        assert!(looks_unreachable(
            "D-Bus error: DBUS_SESSION_BUS_ADDRESS environment variable not set"
        ));
        assert!(looks_unreachable(
            "org.freedesktop.DBus.Error.ServiceUnknown: The name org.freedesktop.secrets was not provided by any .service files"
        ));
        assert!(!looks_unreachable("access denied"));
    }

    #[test]
    fn memory_keychain_files_replaces_and_removes() {
        let keychain = MemoryKeychain::new();
        assert_eq!(keychain.get("a").unwrap(), None);
        keychain.set("a", b"one").unwrap();
        keychain.set("a", b"two").unwrap();
        assert_eq!(keychain.get("a").unwrap().as_deref(), Some(&b"two"[..]));
        keychain.delete("a").unwrap();
        keychain.delete("a").unwrap();
        assert!(keychain.is_empty());
        assert!(!format!("{keychain:?}").contains("two"));
    }

    /// Talks to the real system keychain (creates and removes one entry).
    /// Run by hand, or by CI on macOS and Windows:
    /// `cargo test --lib keychain::tests::system_keychain -- --ignored`.
    #[test]
    #[ignore = "uses the system keychain"]
    fn system_keychain_round_trip() {
        let keychain = SystemKeychain;
        let account = format!("test-{}-{}", std::process::id(), random_hex());
        let secret = [7u8; 32];
        keychain.set(&account, &secret).expect("set");
        let read_back = keychain.get(&account).expect("get");
        keychain.delete(&account).expect("delete");
        assert_eq!(read_back.as_deref(), Some(&secret[..]));
        assert_eq!(keychain.get(&account).expect("get after delete"), None);
    }

    fn random_hex() -> String {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).unwrap();
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
