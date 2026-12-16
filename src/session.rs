//! Saving and restoring a logged-in session.
//!
//! A session holds the access and refresh tokens, the device certificate and
//! the Letter Sealing private keys. [`Session::save`] seals it: the file holds
//! the session encrypted with AES-256-GCM under a random key that is kept in
//! the system keychain ([`crate::keychain`]), so the file alone (a backup, a
//! synced folder, another program reading it) gives nothing away. Where there
//! is no keychain (a headless Linux machine, `RUNE_NO_KEYCHAIN`), it is plain
//! JSON instead, owner-only on Unix, and [`Session::save`] says so.
//!
//! [`Session::load`] reads both forms, so files written by earlier versions
//! (always plain) keep working; the next save seals them.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::auth::E2eeKey;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::keychain::{Keychain, KeychainError, SystemKeychain};
use crate::transport::{Config, Tokens};

/// Everything needed to resume without scanning a QR code again.
///
/// Contains the access/refresh tokens and Letter Sealing private keys —
/// store it like a password. [`Session::save`] seals it with a key kept in
/// the system keychain, or writes it owner-only where there is none.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub tokens: Tokens,
    #[serde(default)]
    pub e2ee_keys: Vec<E2eeKey>,
}

/// How a session file is kept on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protection {
    /// Encrypted; its key is in the keychain.
    Sealed,
    /// Plain JSON (owner-only on Unix). `why` is the keychain's answer when a
    /// save could not seal it; `None` for a file read as found.
    Plain { why: Option<KeychainError> },
}

impl Protection {
    pub fn is_sealed(&self) -> bool {
        matches!(self, Protection::Sealed)
    }
}

/// The `format` of a sealed session file.
const SEALED_FORMAT: &str = "rune-sealed-session";
const SEALED_VERSION: u32 = 1;
/// Prefix of the keychain entries that hold session keys.
const ENTRY_PREFIX: &str = "session-key-";

/// A sealed session file: the session's JSON, encrypted.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SealedFile {
    format: String,
    version: u32,
    /// The keychain entry (under service [`crate::keychain::SERVICE`]) holding the key.
    keychain_entry: String,
    /// 96-bit AES-GCM nonce, base64; new on every save.
    nonce: String,
    /// AES-256-GCM ciphertext and tag, base64.
    ciphertext: String,
}

/// Additional data bound into the seal: a file cannot be made to name
/// another key without failing to open.
fn associated_data(keychain_entry: &str) -> Vec<u8> {
    format!("{SEALED_FORMAT}/{SEALED_VERSION}/{keychain_entry}").into_bytes()
}

/// The keys that seal session files, from a keychain, remembered once used.
///
/// The memory matters: a session loaded at start keeps being saved (token
/// refreshes) without asking the keychain again, and a keychain that stops
/// answering later never makes a sealed file plain.
pub struct SessionKeys {
    keychain: Box<dyn Keychain>,
    known_keys: Mutex<HashMap<String, [u8; 32]>>,
    /// One save at a time, so concurrent first saves agree on one key.
    save_lock: Mutex<()>,
}

impl std::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionKeys")
            .field("keychain", &self.keychain.describe())
            .finish_non_exhaustive()
    }
}

impl SessionKeys {
    pub fn new(keychain: impl Keychain + 'static) -> Self {
        SessionKeys {
            keychain: Box::new(keychain),
            known_keys: Mutex::new(HashMap::new()),
            save_lock: Mutex::new(()),
        }
    }

    /// The process-wide keys from the [`SystemKeychain`], used by
    /// [`Session::load`] and [`Session::save`].
    pub fn system() -> &'static SessionKeys {
        static SYSTEM: LazyLock<SessionKeys> = LazyLock::new(|| SessionKeys::new(SystemKeychain));
        &SYSTEM
    }

    pub fn keychain(&self) -> &dyn Keychain {
        &*self.keychain
    }

    fn remembered(&self, entry: &str) -> Option<[u8; 32]> {
        lock(&self.known_keys).get(entry).copied()
    }

    fn remember(&self, entry: &str, key: [u8; 32]) {
        lock(&self.known_keys).insert(entry.to_owned(), key);
    }

    /// The key filed as `entry`: remembered, else from the keychain.
    fn key(&self, entry: &str) -> std::result::Result<Option<[u8; 32]>, KeychainError> {
        if let Some(key) = self.remembered(entry) {
            return Ok(Some(key));
        }
        let Some(stored) = self.keychain.get(entry)? else {
            return Ok(None);
        };
        let key: [u8; 32] = stored
            .try_into()
            .map_err(|_| KeychainError::Failed(format!("the keychain entry {entry} is not a 256-bit key")))?;
        self.remember(entry, key);
        Ok(Some(key))
    }

    /// A new random key, filed in the keychain.
    fn new_key(&self) -> std::result::Result<(String, [u8; 32]), KeychainError> {
        let mut key = [0u8; 32];
        let mut id = [0u8; 12];
        getrandom::fill(&mut key)
            .and_then(|()| getrandom::fill(&mut id))
            .map_err(|e| KeychainError::Failed(format!("no random numbers: {e}")))?;
        let entry = format!("{ENTRY_PREFIX}{}", hex(&id));
        self.keychain.set(&entry, &key)?;
        self.remember(&entry, key);
        Ok((entry, key))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What is at a session path, without opening a seal.
enum Stored {
    Missing,
    Plain(Session),
    Sealed(SealedFile),
}

fn read_stored(path: &Path) -> Result<Stored> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::Missing),
        Err(e) => return Err(e.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value.get("format").is_some() {
        let sealed: SealedFile = serde_json::from_value(value)?;
        if sealed.format != SEALED_FORMAT {
            return Err(Error::Keychain(format!(
                "unknown session format {:?}",
                sealed.format
            )));
        }
        if sealed.version != SEALED_VERSION {
            return Err(Error::Keychain(format!(
                "the session was sealed by a newer rune (format version {})",
                sealed.version
            )));
        }
        return Ok(Stored::Sealed(sealed));
    }
    Ok(Stored::Plain(serde_json::from_value(value)?))
}

fn seal(session: &Session, entry: &str, key: &[u8; 32]) -> Result<Vec<u8>> {
    let plaintext = serde_json::to_vec(session)?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|e| Error::Keychain(format!("no random numbers: {e}")))?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    let aad = associated_data(entry);
    let ciphertext = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| Error::Keychain("sealing the session failed".into()))?;
    let file = SealedFile {
        format: SEALED_FORMAT.into(),
        version: SEALED_VERSION,
        keychain_entry: entry.to_owned(),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    Ok(serde_json::to_vec_pretty(&file)?)
}

fn unseal(sealed: &SealedFile, keys: &SessionKeys) -> Result<Session> {
    let entry = &sealed.keychain_entry;
    let key = keys
        .key(entry)
        .map_err(|e| Error::Keychain(format!("cannot get the session's key: {e}")))?
        .ok_or_else(|| {
            Error::Keychain(format!(
                "the session's key ({entry}) is not in {}; log in again",
                keys.keychain().describe()
            ))
        })?;
    let damaged = || Error::Keychain("the sealed session is damaged or was sealed with another key".into());
    let nonce = B64.decode(&sealed.nonce).map_err(|_| damaged())?;
    let ciphertext = B64.decode(&sealed.ciphertext).map_err(|_| damaged())?;
    let nonce: [u8; 12] = nonce.try_into().map_err(|_| damaged())?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(key));
    let aad = associated_data(entry);
    let plaintext = cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| damaged())?;
    Ok(serde_json::from_slice(&plaintext)?)
}

impl Session {
    /// Read a session file, sealed or plain, using the system keychain.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::load_with(path, SessionKeys::system())?.0)
    }

    /// Read a session file with `keys`, and say how it is kept. A missing
    /// file is an [`Error::Io`] with kind `NotFound`; a sealed file whose key
    /// cannot be had is an [`Error::Keychain`].
    pub fn load_with(path: impl AsRef<Path>, keys: &SessionKeys) -> Result<(Self, Protection)> {
        let path = path.as_ref();
        match read_stored(path)? {
            Stored::Missing => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
            Stored::Sealed(sealed) => Ok((unseal(&sealed, keys)?, Protection::Sealed)),
            Stored::Plain(session) => {
                if let Ok(Some(mode)) = crate::private_files::readable_by_others(path) {
                    tracing::warn!(
                        "{} holds login secrets and can be read by other users (mode {mode:o})",
                        path.display()
                    );
                }
                Ok((session, Protection::Plain { why: None }))
            }
        }
    }

    /// [`Session::load`] on the blocking pool, for async callers.
    pub async fn load_async(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::load_with_protection_async(path).await?.0)
    }

    /// [`Session::load_with`] the system keychain, on the blocking pool.
    pub async fn load_with_protection_async(path: impl AsRef<Path>) -> Result<(Self, Protection)> {
        let path = path.as_ref().to_owned();
        crate::blocking::run(move || Self::load_with(path, SessionKeys::system())).await
    }

    /// [`Session::save`] on the blocking pool, for async callers (it waits
    /// for the disk: the file is synced before the rename). Once started, the
    /// write finishes even if the returned future is dropped.
    pub async fn save_async(&self, path: impl AsRef<Path>) -> Result<Protection> {
        let (s, path) = (self.clone(), path.as_ref().to_owned());
        crate::blocking::run(move || s.save(path)).await
    }

    /// Write the session, sealed with the system keychain where there is
    /// one (see [`Session::save_with`]).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<Protection> {
        self.save_with(path, SessionKeys::system())
    }

    /// Write the session atomically (temp file + rename, mode 0600 on Unix),
    /// sealed with a key from `keys`.
    ///
    /// A file that is already sealed keeps its key. A new or plain file gets
    /// a new key; when the keychain cannot file one, the session is written
    /// plain and the result says why. A sealed file is never rewritten plain:
    /// if its key is gone and no new one can be filed, the save fails.
    pub fn save_with(&self, path: impl AsRef<Path>, keys: &SessionKeys) -> Result<Protection> {
        let path = path.as_ref();
        let _one_at_a_time = lock(&keys.save_lock);
        let current_entry = match read_stored(path) {
            Ok(Stored::Sealed(sealed)) => Some(sealed.keychain_entry),
            // A damaged or unreadable file is replaced, as before.
            Ok(Stored::Missing | Stored::Plain(_)) | Err(_) => None,
        };
        let reused = match &current_entry {
            Some(entry) => keys.key(entry).ok().flatten().map(|key| (entry.clone(), key)),
            None => None,
        };
        let (data, protection) = match reused.map(Ok).unwrap_or_else(|| keys.new_key()) {
            Ok((entry, key)) => (seal(self, &entry, &key)?, Protection::Sealed),
            Err(e) if current_entry.is_some() => {
                return Err(Error::Keychain(format!(
                    "{} is sealed, and no key to seal it again could be had: {e}",
                    path.display()
                )));
            }
            Err(e) => (
                serde_json::to_vec_pretty(self)?,
                Protection::Plain { why: Some(e) },
            ),
        };
        crate::private_files::write_atomically(path, &data)?;
        Ok(protection)
    }

    /// Remove a session file and, for a sealed one, its key from the system
    /// keychain (logging out on this machine). A missing file is not an error.
    pub fn delete(path: impl AsRef<Path>) -> Result<()> {
        Self::delete_with(path, SessionKeys::system())
    }

    /// [`Session::delete`] with `keys`. The file goes first, so a keychain
    /// that refuses leaves an unused key behind, never a file without its key.
    pub fn delete_with(path: impl AsRef<Path>, keys: &SessionKeys) -> Result<()> {
        let path = path.as_ref();
        let _one_at_a_time = lock(&keys.save_lock);
        let entry = match read_stored(path) {
            Ok(Stored::Sealed(sealed)) => Some(sealed.keychain_entry),
            _ => None,
        };
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(entry) = entry {
            lock(&keys.known_keys).remove(&entry);
            keys.keychain
                .delete(&entry)
                .map_err(|e| Error::Keychain(format!("the session's key stays in the keychain: {e}")))?;
        }
        Ok(())
    }

    /// Snapshot a client's current tokens and Letter Sealing keys.
    pub fn from_client(client: &Client) -> Self {
        Session {
            tokens: client.tokens(),
            e2ee_keys: client.e2ee_keys(),
        }
    }

    /// Build a client from this session (tokens + Letter Sealing keys).
    pub fn into_client(self, config: Config) -> Result<Client> {
        let client = Client::with_tokens(config, self.tokens)?;
        client.load_e2ee_keys(&self.e2ee_keys)?;
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keychain::{MemoryKeychain, NoKeychain};

    /// A scratch directory, removed when dropped.
    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new(name: &str) -> Self {
            let mut random = [0u8; 4];
            getrandom::fill(&mut random).unwrap();
            let dir =
                std::env::temp_dir().join(format!("rune-{name}-{}-{}", std::process::id(), hex(&random)));
            std::fs::create_dir_all(&dir).unwrap();
            ScratchDir(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A session with made-up secrets that must never reach the disk in the clear.
    fn secret_session() -> Session {
        let mut session = Session::default();
        session.tokens.mid = Some("u0123".into());
        session.tokens.access_token = Some("ACCESS-TOKEN-NOT-ON-DISK".into());
        session.tokens.refresh_token = Some("REFRESH-TOKEN-NOT-ON-DISK".into());
        session.e2ee_keys = vec![E2eeKey {
            key_id: 7,
            exported: "PRIVATE-KEY-NOT-ON-DISK".into(),
        }];
        session
    }

    fn file_text(path: &Path) -> String {
        String::from_utf8(std::fs::read(path).unwrap()).unwrap()
    }

    fn assert_no_secret_in(text: &str) {
        for secret in ["ACCESS-TOKEN", "REFRESH-TOKEN", "PRIVATE-KEY"] {
            assert!(!text.contains(secret), "{secret} is readable in the file");
        }
    }

    #[test]
    fn a_saved_session_is_sealed_and_reads_back() {
        let dir = ScratchDir::new("sealed");
        let path = dir.0.join("session.json");
        let keys = SessionKeys::new(MemoryKeychain::new());
        let session = secret_session();
        assert_eq!(session.save_with(&path, &keys).unwrap(), Protection::Sealed);
        assert_no_secret_in(&file_text(&path));
        assert_eq!(
            Session::load_with(&path, &keys).unwrap(),
            (session, Protection::Sealed)
        );
    }

    #[test]
    fn another_process_reads_it_back_from_the_keychain_alone() {
        let dir = ScratchDir::new("fresh-keys");
        let path = dir.0.join("session.json");
        let keychain = std::sync::Arc::new(MemoryKeychain::new());
        let session = secret_session();
        session
            .save_with(&path, &SessionKeys::new(keychain.clone()))
            .unwrap();
        // A new SessionKeys remembers nothing: the key comes from the keychain.
        let (loaded, protection) = Session::load_with(&path, &SessionKeys::new(keychain)).unwrap();
        assert_eq!((loaded, protection), (session, Protection::Sealed));
    }

    #[test]
    fn saving_again_keeps_one_key_and_a_new_nonce() {
        let dir = ScratchDir::new("one-key");
        let path = dir.0.join("session.json");
        let keychain = std::sync::Arc::new(MemoryKeychain::new());
        let keys = SessionKeys::new(keychain.clone());
        let mut session = secret_session();
        session.save_with(&path, &keys).unwrap();
        let first = file_text(&path);
        session.tokens.access_token = Some("ACCESS-TOKEN-RENEWED".into());
        session.save_with(&path, &keys).unwrap();
        let second = file_text(&path);
        assert_eq!(keychain.len(), 1);
        let entry = |text: &str| serde_json::from_str::<SealedFile>(text).unwrap();
        assert_eq!(entry(&first).keychain_entry, entry(&second).keychain_entry);
        assert_ne!(entry(&first).nonce, entry(&second).nonce);
        assert_eq!(Session::load_with(&path, &keys).unwrap().0, session);
    }

    #[test]
    fn a_plain_file_from_an_older_rune_is_read_and_sealed_on_the_next_save() {
        let dir = ScratchDir::new("migrate");
        let path = dir.0.join("session.json");
        let session = secret_session();
        // What rune wrote before it used the keychain.
        std::fs::write(&path, serde_json::to_vec_pretty(&session).unwrap()).unwrap();
        let keys = SessionKeys::new(MemoryKeychain::new());
        let (loaded, protection) = Session::load_with(&path, &keys).unwrap();
        assert_eq!(protection, Protection::Plain { why: None });
        assert_eq!(loaded, session);
        assert_eq!(loaded.save_with(&path, &keys).unwrap(), Protection::Sealed);
        assert_no_secret_in(&file_text(&path));
        assert_eq!(Session::load_with(&path, &keys).unwrap().0, session);
    }

    #[test]
    fn without_a_keychain_it_is_written_plain_and_says_why() {
        let dir = ScratchDir::new("no-keychain");
        let path = dir.0.join("session.json");
        let keys = SessionKeys::new(NoKeychain);
        let session = secret_session();
        let protection = session.save_with(&path, &keys).unwrap();
        assert!(matches!(
            protection,
            Protection::Plain {
                why: Some(KeychainError::Unavailable(_))
            }
        ));
        assert_eq!(crate::private_files::readable_by_others(&path).unwrap(), None);
        assert_eq!(Session::load_with(&path, &keys).unwrap().0, session);
    }

    #[test]
    fn a_sealed_file_is_never_rewritten_plain() {
        let dir = ScratchDir::new("no-downgrade");
        let path = dir.0.join("session.json");
        let session = secret_session();
        session
            .save_with(&path, &SessionKeys::new(MemoryKeychain::new()))
            .unwrap();
        let sealed = file_text(&path);
        // The key is gone and no keychain can file a new one.
        let error = session
            .save_with(&path, &SessionKeys::new(NoKeychain))
            .unwrap_err();
        assert!(matches!(error, Error::Keychain(_)), "{error}");
        assert_eq!(file_text(&path), sealed);
    }

    #[test]
    fn a_remembered_key_keeps_saving_when_the_keychain_stops_answering() {
        let dir = ScratchDir::new("remembered");
        let path = dir.0.join("session.json");
        let keychain = std::sync::Arc::new(MemoryKeychain::new());
        let keys = SessionKeys::new(keychain.clone());
        let mut session = secret_session();
        session.save_with(&path, &keys).unwrap();
        let entry: SealedFile = serde_json::from_str(&file_text(&path)).unwrap();
        keychain.delete(&entry.keychain_entry).unwrap();
        session.tokens.access_token = Some("ACCESS-TOKEN-RENEWED".into());
        assert_eq!(session.save_with(&path, &keys).unwrap(), Protection::Sealed);
        assert_eq!(Session::load_with(&path, &keys).unwrap().0, session);
    }

    #[test]
    fn a_missing_key_or_a_damaged_seal_is_an_error_never_a_missing_session() {
        let dir = ScratchDir::new("errors");
        let path = dir.0.join("session.json");
        let session = secret_session();
        session
            .save_with(&path, &SessionKeys::new(MemoryKeychain::new()))
            .unwrap();
        let missing_key = Session::load_with(&path, &SessionKeys::new(MemoryKeychain::new())).unwrap_err();
        assert!(matches!(missing_key, Error::Keychain(_)), "{missing_key}");
        assert_no_secret_in(&missing_key.to_string());

        // Point the file at another key: the bound entry name makes it fail.
        let keys = SessionKeys::new(MemoryKeychain::new());
        session.save_with(dir.0.join("other.json"), &keys).unwrap();
        let other: SealedFile = serde_json::from_str(&file_text(&dir.0.join("other.json"))).unwrap();
        let mut tampered: SealedFile = serde_json::from_str(&file_text(&path)).unwrap();
        tampered.keychain_entry = other.keychain_entry;
        std::fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        let damaged = Session::load_with(&path, &keys).unwrap_err();
        assert!(matches!(damaged, Error::Keychain(_)), "{damaged}");
    }

    #[test]
    fn deleting_a_session_removes_its_key_too() {
        let dir = ScratchDir::new("delete");
        let path = dir.0.join("session.json");
        let keychain = std::sync::Arc::new(MemoryKeychain::new());
        let keys = SessionKeys::new(keychain.clone());
        secret_session().save_with(&path, &keys).unwrap();
        assert_eq!(keychain.len(), 1);
        Session::delete_with(&path, &keys).unwrap();
        assert!(!path.exists());
        assert!(keychain.is_empty());
        Session::delete_with(&path, &keys).unwrap();
    }

    /// The whole path through the real system keychain: seal, read back with
    /// nothing remembered, delete (file and key). Run by hand, or by CI:
    /// `cargo test --lib -- --ignored system_keychain`.
    #[test]
    #[ignore = "uses the system keychain"]
    fn system_keychain_seals_and_opens_a_session() {
        let dir = ScratchDir::new("system-keychain");
        let path = dir.0.join("session.json");
        let session = secret_session();
        let protection = session.save(&path).expect("save");
        assert_eq!(protection, Protection::Sealed, "no keychain here?");
        assert_no_secret_in(&file_text(&path));
        let entry: SealedFile = serde_json::from_str(&file_text(&path)).unwrap();
        let reloaded = Session::load_with(&path, &SessionKeys::new(SystemKeychain));
        Session::delete(&path).expect("delete");
        assert_eq!(reloaded.expect("load").0, session);
        assert_eq!(
            SystemKeychain.get(&entry.keychain_entry).expect("get"),
            None,
            "key left behind"
        );
    }

    #[test]
    fn a_newer_format_is_refused() {
        let dir = ScratchDir::new("newer");
        let path = dir.0.join("session.json");
        let newer = serde_json::json!({
            "format": SEALED_FORMAT, "version": 2, "keychainEntry": "x", "nonce": "", "ciphertext": ""
        });
        std::fs::write(&path, newer.to_string()).unwrap();
        let error = Session::load_with(&path, &SessionKeys::new(MemoryKeychain::new())).unwrap_err();
        assert!(error.to_string().contains("newer rune"), "{error}");
    }

    #[test]
    fn debug_output_shows_no_secret() {
        let keys = SessionKeys::new(MemoryKeychain::new());
        assert_no_secret_in(&format!("{:?} {keys:?}", secret_session()));
    }

    #[tokio::test]
    async fn async_load_of_a_missing_file_is_not_found() {
        let dir = ScratchDir::new("missing");
        let missing = Session::load_async(dir.0.join("missing.json")).await.unwrap_err();
        assert!(matches!(missing, crate::Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound));
    }

    #[tokio::test]
    #[should_panic(expected = "from the blocking pool")]
    async fn a_panic_on_the_blocking_pool_reaches_the_caller() {
        crate::blocking::run(|| panic!("from the blocking pool")).await
    }

    #[test]
    fn concurrent_saves_do_not_collide_and_share_one_key() {
        let dir = ScratchDir::new("concurrent");
        let path = dir.0.join("session.json");
        let keychain = std::sync::Arc::new(MemoryKeychain::new());
        let keys = std::sync::Arc::new(SessionKeys::new(keychain.clone()));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let (path, keys) = (path.clone(), keys.clone());
                std::thread::spawn(move || {
                    let mut s = Session::default();
                    s.tokens.mid = Some(format!("u{i}"));
                    s.save_with(&path, &keys).unwrap();
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(Session::load_with(&path, &keys).unwrap().0.tokens.mid.is_some());
        assert_eq!(keychain.len(), 1, "one key for one file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let leftovers = std::fs::read_dir(&dir.0).unwrap().count();
        assert_eq!(leftovers, 1, "temp files left behind");
    }
}
