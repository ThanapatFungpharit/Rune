//! Logging in and keeping the login: QR login, the missing-wasm help,
//! where the login lives (`LoginHome`: the store's `login` table or a
//! sealed session file, `find_login`), and making secret files owner-only.

use crate::*;

/// A new login by QR code; the caller keeps it ([`LoginHome::save`]).
pub async fn login() -> Result<Session, Box<dyn std::error::Error>> {
    println!("No saved login; logging in by QR code.");
    qr_login(rune::Tokens::default()).await
}

/// A new QR login to take the place of `old`, which LINE no longer accepts
/// (the caller keeps it). `owner` is the account it must be for: another
/// account's login would wipe this one's messages from the store.
pub async fn relogin(old: Session, owner: Option<String>) -> Result<Session, Box<dyn std::error::Error>> {
    println!("Logging in again by QR code (Ctrl-C to cancel; your saved data stays).");
    // Nothing of the old login but the device certificate, which saves the PIN.
    let new = qr_login(rune::Tokens {
        certificate: old.tokens.certificate.clone(),
        ..Default::default()
    })
    .await?;
    Ok(replace_login(old, owner, new)?)
}

/// `new` in place of `old`, for the same account only. Letter Sealing keys
/// that only `old` has are kept: older messages may still need them.
fn replace_login(old: Session, owner: Option<String>, mut new: Session) -> Result<Session, String> {
    let owner = old.tokens.mid.or(owner);
    if owner.is_some() && owner != new.tokens.mid {
        return Err("the QR code was scanned by a different LINE account; \
                    use Accounts › Add account for that one"
            .into());
    }
    for key in old.e2ee_keys {
        if !new.e2ee_keys.iter().any(|k| k.key_id == key.key_id) {
            new.e2ee_keys.push(key);
        }
    }
    if new.tokens.certificate.is_none() {
        new.tokens.certificate = old.tokens.certificate;
    }
    Ok(new)
}

async fn qr_login(tokens: rune::Tokens) -> Result<Session, Box<dyn std::error::Error>> {
    let client = Client::with_tokens(Config::default(), tokens)?;
    let res = client
        .qr_login(QrLoginOptions::default(), |ev| match ev {
            QrLoginEvent::QrUrl(url) => {
                if let Ok(code) = QrCode::new(url.as_bytes()) {
                    println!("{}", code.render::<Dense1x2>().quiet_zone(true).build());
                }
                println!("Scan with the LINE app.");
            }
            QrLoginEvent::Pin(pin) => println!("Enter PIN {pin} on your phone."),
        })
        .await?;
    Ok(Session {
        tokens: client.tokens(),
        e2ee_keys: res.e2ee_keys,
    })
}

/// The full-screen page shown when `ltsm.wasm` is missing: what is wrong and how
/// to fix it, until a key is pressed. Without a terminal (or if drawing fails)
/// the explanation goes to stderr instead.
pub fn show_missing_wasm(problem: &rune::ltsm::WasmProblem) {
    use crossterm::event::{Event, KeyEventKind, read};
    let help = problem.help();
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        eprintln!("{help}");
        return;
    }
    let mut terminal = ratatui::init();
    let lines: Vec<Line> = help
        .lines()
        .enumerate()
        .map(|(i, l)| match i {
            0 => Line::styled(
                l.to_owned(),
                Style::default()
                    .fg(theme::t().danger)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            ),
            _ if l.starts_with("  ") => Line::styled(l.to_owned(), theme::muted()),
            _ => Line::raw(l.to_owned()),
        })
        .chain([
            Line::raw(""),
            Line::styled("Press any key to quit.", theme::muted()),
        ])
        .collect();
    let drawn = terminal.draw(|f| {
        let block = Block::bordered()
            .title(" rune — secure module needed ")
            .border_style(Style::default().fg(theme::t().border));
        f.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(ratatui::widgets::Wrap { trim: false }),
            f.area(),
        );
    });
    if drawn.is_ok() {
        while let Ok(ev) = read() {
            if matches!(ev, Event::Key(k) if k.kind == KeyEventKind::Press) {
                break;
            }
        }
    }
    ratatui::restore();
    // Kept on screen after the alternate screen is gone, so the paths can be copied.
    eprintln!("{help}");
}

/// Seal a session that was read as plain JSON (as rune wrote it before it
/// used the keychain), so its secrets leave the file. Where there is no
/// keychain it stays plain; a failed save leaves it as it was. Returns how
/// the session is kept now and whether this call sealed it.
pub async fn seal_plain_session(session: &Session, path: &str, protection: Protection) -> (Protection, bool) {
    if protection.is_sealed() {
        return (protection, false);
    }
    match session.save_async(path).await {
        Ok(Protection::Sealed) => {
            tracing::info!("sealed the session in {path}; its key is in the system keychain");
            (Protection::Sealed, true)
        }
        Ok(plain) => {
            if let Protection::Plain { why: Some(why) } = &plain {
                tracing::warn!("the session in {path} stays a plain file: {why}");
            }
            (plain, false)
        }
        Err(e) => {
            tracing::warn!("sealing the session in {path} failed: {e}");
            (protection, false)
        }
    }
}

/// Where this run keeps the login (tokens, Letter Sealing keys).
#[derive(Clone)]
pub enum LoginHome {
    /// Inside the message store, which is encrypted where there is a keychain.
    Store(Store),
    /// A session file: with `--no-store`, or a sealed one left beside a store
    /// the keychain could not encrypt this run.
    File(String),
}

impl LoginHome {
    pub async fn save(&self, session: Session) -> rune::Result<()> {
        match self {
            LoginHome::Store(store) => store.run(move |store| store.save_session(&session)).await,
            LoginHome::File(path) => session.save_async(path).await.map(drop),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            LoginHome::Store(store) => store
                .path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "the message store".into()),
            LoginHome::File(path) => path.clone(),
        }
    }
}

/// The login found at start-up, and where it is kept.
pub struct FoundLogin {
    pub session: Session,
    pub home: LoginHome,
    /// It was in a session file and has just moved into the store.
    pub moved_into_store: bool,
    /// How the session file was found ([`LoginHome::File`] only).
    pub file_protection: Protection,
}

/// The saved login: the one kept in `store`, else the session file at
/// `json_path` (as rune kept it before), which moves into the store unless
/// that would put a sealed login into an unencrypted store. `None`: there
/// is none (log in). `store_sealed` is `None` without a store on disk.
pub fn find_login(
    store: &Store,
    store_sealed: Option<bool>,
    json_path: &str,
    keys: &rune::SessionKeys,
) -> Result<Option<FoundLogin>, String> {
    if store_sealed.is_some() {
        let kept = store
            .session()
            .map_err(|e| format!("cannot read the login kept in the message store: {e}"))?;
        if let Some(session) = kept {
            if std::path::Path::new(json_path).exists() {
                tracing::warn!("{json_path} is not used: the login kept in the message store is");
            }
            return Ok(Some(FoundLogin {
                session,
                home: LoginHome::Store(store.clone()),
                moved_into_store: false,
                file_protection: Protection::Plain { why: None },
            }));
        }
    }
    let (session, protection) = match Session::load_with(json_path, keys) {
        Ok(found) => found,
        Err(rune::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "cannot read the session {json_path}: {e}\n\
                 Fix it, or move it away to log in again by QR code."
            ));
        }
    };
    let file = |session, file_protection| {
        Ok(Some(FoundLogin {
            session,
            home: LoginHome::File(json_path.to_owned()),
            moved_into_store: false,
            file_protection,
        }))
    };
    match store_sealed {
        None => file(session, protection),
        // Never from a sealed file into an unencrypted store.
        Some(false) if protection.is_sealed() => file(session, protection),
        Some(_) => {
            if let Err(e) = store.save_session(&session) {
                tracing::warn!("moving the login from {json_path} into the message store failed: {e}");
                return file(session, protection);
            }
            // Its key goes from the keychain too.
            if let Err(e) = Session::delete_with(json_path, keys) {
                tracing::warn!("{json_path} was moved into the message store but not removed: {e}");
            }
            tracing::info!("moved the login from {json_path} into the message store");
            Ok(Some(FoundLogin {
                session,
                home: LoginHome::Store(store.clone()),
                moved_into_store: true,
                file_protection: protection,
            }))
        }
    }
}

/// Store key: how the login was kept at the last start ("sealed"/"plain").
const SESSION_PROTECTION_KEY: &str = "cache.session-protection";

/// What a protection notice is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// The message store, with the login in it.
    Store,
    /// A session file.
    LoginFile,
}

/// A status-line note on how the login (and the messages) are kept: once when
/// start-up encrypted them, and when they are unencrypted (no keychain) where
/// they were not before.
pub fn protection_notice(
    protection: &Protection,
    encrypted_now: bool,
    kept: Kept,
    path: &str,
    store: &Store,
) -> Option<String> {
    let state = if protection.is_sealed() { "sealed" } else { "plain" };
    let before = store.get(SESSION_PROTECTION_KEY).ok().flatten();
    let _ = store.set(SESSION_PROTECTION_KEY, state);
    let (what, stay) = match kept {
        Kept::Store => ("your messages and login", "stay"),
        Kept::LoginFile => ("your login", "stays"),
    };
    if encrypted_now {
        let mut what = what.to_owned();
        what[..1].make_ascii_uppercase();
        return Some(format!(
            "{what} {} now encrypted, with the key in {}",
            if kept == Kept::Store { "are" } else { "is" },
            SystemKeychain.describe()
        ));
    }
    if protection.is_sealed() || before.as_deref() == Some("plain") {
        return None;
    }
    let cause = match protection {
        Protection::Plain {
            why: Some(rune::keychain::KeychainError::Failed(_)),
        } => "The system keychain gave no key",
        _ => "No system keychain",
    };
    Some(format!(
        "{cause}: {what} {stay} in {path} unencrypted, readable only by you"
    ))
}

/// SQLite's `-wal`/`-shm` file beside a database.
pub fn sqlite_companion(db: &std::path::Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Take other users' access away from files that hold secrets (the session,
/// the message store), as files made by hand or copied may have it. Returns
/// a note for each file it changed or could not change.
pub fn make_secret_files_private(paths: &[PathBuf]) -> Vec<String> {
    let mut notes = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match rune::private_files::make_owner_only(path) {
            Ok(Some(mode)) => {
                tracing::warn!(
                    "{} was readable by other users (mode {mode:o}); made it private",
                    path.display()
                );
                notes.push(format!("{name} was readable by other users; it is private now"));
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("cannot make {} private: {e}", path.display());
                notes.push(format!("{name} may be readable by other users: {e}"));
            }
        }
    }
    notes
}

pub enum RunExit {
    Quit,
    Switch(PathBuf),
    AddAccount,
    /// Log in again by QR code, for the account at this session path.
    Relogin(PathBuf),
}

pub fn move_account_data(
    session_path: &Path,
    account_session: &Path,
    move_store: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = account_session
        .parent()
        .ok_or("account session has no parent directory")?;
    make_private_dir(directory)?;
    let mut sources = vec![(session_path.to_owned(), account_session.to_owned())];
    if move_store {
        let old_db = session_path.with_extension("db");
        let new_db = account_session.with_extension("db");
        sources.push((old_db.clone(), new_db.clone()));
        for suffix in ["-wal", "-shm"] {
            sources.push((
                PathBuf::from(format!("{}{suffix}", old_db.display())),
                PathBuf::from(format!("{}{suffix}", new_db.display())),
            ));
        }
    }

    let mut moved = Vec::new();
    for (from, to) in sources {
        if from.exists() {
            if let Err(e) = std::fs::rename(&from, &to) {
                for (moved_from, moved_to) in moved.into_iter().rev() {
                    let _ = std::fs::rename(moved_to, moved_from);
                }
                return Err(format!("cannot move account data {}: {e}", from.display()).into());
            }
            moved.push((from, to));
        }
    }
    Ok(())
}

pub async fn create_account(accounts: &std::path::Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let session = login().await?;
    let client = session.clone().into_client(Config::default())?;
    let profile = client.profile().await?;
    let directory = cli::account_directory(accounts, &profile.display_name, &profile.mid);
    let target = directory.join("session.json");
    let db = target.with_extension("db");
    if target.exists() || db.exists() {
        return Ok(target);
    }
    make_private_dir(&directory)?;
    // The new account keeps its login in its own store, like any other.
    let session = Session::from_client(&client);
    tokio::task::spawn_blocking(move || -> rune::Result<()> {
        let (store, _) = Store::open_protected(&db, &SystemKeychain)?;
        store.save_session(&session)
    })
    .await
    .map_err(std::io::Error::other)??;
    cli::save_active_account(accounts, &target)?;
    Ok(target)
}

/// Moves a login kept before accounts existed (`session_path` outside the
/// accounts directory: its file and/or store) into the account directory
/// named after LINE's display name and MID. Returns the new session path, or
/// `None` when there is nothing to move.
pub async fn migrate_legacy_account(
    accounts: &Path,
    session_path: &Path,
    move_store: bool,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    if session_path.parent().and_then(Path::parent) == Some(accounts) {
        return Ok(None);
    }
    let db = session_path.with_extension("db");
    if !session_path.exists() && !db.exists() {
        return Ok(None);
    }
    // Read the login with every handle closed again before any file moves.
    let json = session_path.to_string_lossy().into_owned();
    let found = tokio::task::spawn_blocking(move || -> Result<Option<Session>, String> {
        let (store, sealed) = if db.exists() {
            let (store, opened) = Store::open_protected(&db, &SystemKeychain).map_err(|e| e.to_string())?;
            (store, Some(opened.protection.is_sealed()))
        } else {
            (Store::open_in_memory().map_err(|e| e.to_string())?, None)
        };
        let found = find_login(&store, sealed, &json, rune::SessionKeys::system())?;
        Ok(found.map(|f| f.session))
    })
    .await
    .map_err(std::io::Error::other)??;
    let Some(session) = found else {
        return Ok(None);
    };
    let client = session.into_client(Config::default())?;
    let profile = match client.profile().await {
        // Used where it is until the user has logged in again.
        Err(e) if e.needs_login() => {
            tracing::warn!("the login is not moved into an account directory yet: {e}");
            return Ok(None);
        }
        profile => profile?,
    };
    let directory = cli::account_directory(accounts, &profile.display_name, &profile.mid);
    let account_session = directory.join("session.json");
    if !account_session.exists() && !account_session.with_extension("db").exists() {
        move_account_data(session_path, &account_session, move_store)?;
    }
    cli::save_active_account(accounts, &account_session)?;
    Ok(Some(account_session))
}

pub fn restart_with_session(
    opts: &cli::Options,
    session: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    restart_process(opts, Some(session), None)
}

pub fn restart_for_add(opts: &cli::Options) -> Result<(), Box<dyn std::error::Error>> {
    restart_process(opts, None, Some("--internal-add-account"))
}

pub fn restart_for_relogin(
    opts: &cli::Options,
    session: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    restart_process(opts, Some(session), Some("--internal-relogin"))
}

fn restart_process(
    opts: &cli::Options,
    session: Option<&std::path::Path>,
    task: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::ffi::OsString;

    let mut args = Vec::<OsString>::new();
    if !opts.read_receipts {
        args.push("--no-read-receipts".into());
    }
    if !opts.graphics {
        args.push("--no-graphics".into());
    }
    if !opts.mouse {
        args.push("--no-mouse".into());
    }
    let mode = match opts.cells {
        CellMode::Half => "half",
        CellMode::Quadrant => "quadrant",
        CellMode::Sextant => "sextant",
    };
    args.extend(["--cells".into(), mode.into()]);
    if let Some(db) = &opts.db {
        args.extend(["--db".into(), db.as_os_str().to_owned()]);
    }
    if opts.no_store {
        args.push("--no-store".into());
    }
    if let Some(log) = &opts.log {
        args.extend(["--log".into(), log.as_os_str().to_owned()]);
    }
    if let Some(plugins) = &opts.plugins {
        args.extend(["--plugins".into(), plugins.as_os_str().to_owned()]);
    }
    if opts.no_plugins {
        args.push("--no-plugins".into());
    }
    if opts.default_keys {
        args.push("--default-keys".into());
    }
    if let Some(task) = task {
        args.push(task.into());
    }
    if let Some(session) = session {
        args.push(session.as_os_str().to_owned());
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().into())
    }
    #[cfg(not(unix))]
    {
        let status = command.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("rune-tui replacement exited with {status}").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_tells_when_the_login_is_encrypted_or_left_plain() {
        let store = Store::open_in_memory().unwrap();
        let plain = Protection::Plain { why: None };
        let notice = protection_notice(&plain, false, Kept::LoginFile, "s.json", &store).unwrap();
        assert!(
            notice.contains("No system keychain") && notice.contains("your login stays in s.json"),
            "{notice}"
        );
        assert_eq!(
            protection_notice(&plain, false, Kept::LoginFile, "s.json", &store),
            None,
            "said once"
        );
        let sealed = protection_notice(&Protection::Sealed, true, Kept::LoginFile, "s.json", &store).unwrap();
        assert!(sealed.starts_with("Your login is now encrypted"), "{sealed}");
        assert_eq!(
            protection_notice(&Protection::Sealed, false, Kept::Store, "s.db", &store),
            None
        );
        // Back to unencrypted (the keychain went away): said again.
        let locked = Protection::Plain {
            why: Some(rune::keychain::KeychainError::Failed("locked".into())),
        };
        let notice = protection_notice(&locked, false, Kept::Store, "s.db", &store).unwrap();
        assert!(
            notice.starts_with("The system keychain gave no key")
                && notice.contains("your messages and login stay in s.db"),
            "{notice}"
        );
        let store_sealed = protection_notice(&Protection::Sealed, true, Kept::Store, "s.db", &store).unwrap();
        assert!(
            store_sealed.starts_with("Your messages and login are now encrypted"),
            "{store_sealed}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn secret_files_others_can_read_are_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rune-secret-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("session.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        let notes = make_secret_files_private(&[db.clone(), sqlite_companion(&db, "-wal")]);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("session.db was readable"), "{notes:?}");
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(make_secret_files_private(&[db]).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migrating_legacy_account_data_preserves_session_and_store_files() {
        let root = std::env::temp_dir().join(format!("rune-account-migration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let legacy = root.join("session.json");
        let legacy_db = root.join("session.db");
        let account_session = root.join("accounts/Alice~U1/session.json");
        let account_db = account_session.with_extension("db");
        let session = Session::default();
        session.save(&legacy).unwrap();
        for (path, value) in [
            (legacy_db.clone(), b"database".as_slice()),
            (
                PathBuf::from(format!("{}-wal", legacy_db.display())),
                b"wal".as_slice(),
            ),
            (
                PathBuf::from(format!("{}-shm", legacy_db.display())),
                b"shm".as_slice(),
            ),
        ] {
            std::fs::write(path, value).unwrap();
        }

        move_account_data(&legacy, &account_session, true).unwrap();

        assert!(!legacy.exists());
        assert!(!legacy_db.exists());
        assert_eq!(Session::load(&account_session).unwrap(), session);
        assert_eq!(std::fs::read(&account_db).unwrap(), b"database");
        assert_eq!(
            std::fs::read(PathBuf::from(format!("{}-wal", account_db.display()))).unwrap(),
            b"wal"
        );
        assert_eq!(
            std::fs::read(PathBuf::from(format!("{}-shm", account_db.display()))).unwrap(),
            b"shm"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A directory for one test, removed when dropped.
    struct LoginDir(PathBuf);

    impl Drop for LoginDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl LoginDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rune-login-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            LoginDir(dir)
        }

        fn json(&self) -> String {
            self.0.join("session.json").to_string_lossy().into_owned()
        }
    }

    fn some_login() -> Session {
        let mut session = Session::default();
        session.tokens.mid = Some("u0123".into());
        session.tokens.access_token = Some("not-a-real-token".into());
        session
    }

    #[test]
    fn a_new_login_replaces_only_the_same_accounts_and_keeps_older_keys() {
        let key = |key_id, exported: &str| rune::E2eeKey {
            key_id,
            exported: exported.into(),
        };
        let mut old = some_login();
        old.tokens.certificate = Some("cert".into());
        old.e2ee_keys = vec![key(1, "old"), key(2, "old")];
        let mut new = some_login();
        new.tokens.access_token = Some("new".into());
        new.e2ee_keys = vec![key(2, "new"), key(3, "new")];

        let kept = replace_login(old.clone(), None, new.clone()).unwrap();
        assert_eq!(kept.tokens.access_token.as_deref(), Some("new"));
        assert_eq!(kept.tokens.certificate.as_deref(), Some("cert"));
        let mut keys = kept.e2ee_keys;
        keys.sort_by_key(|k| k.key_id);
        assert_eq!(keys, [key(1, "old"), key(2, "new"), key(3, "new")]);

        new.tokens.mid = Some("u9999".into());
        let err = replace_login(old.clone(), None, new.clone()).unwrap_err();
        assert!(err.contains("different LINE account"), "{err}");
        // A login without its mid: the store knows whose it is.
        old.tokens.mid = None;
        assert!(replace_login(old, Some("u0123".into()), new).is_err());
    }

    #[test]
    fn only_a_missing_session_leads_to_a_new_login() {
        let dir = LoginDir::new("missing");
        let (store, json) = (Store::open_in_memory().unwrap(), dir.json());
        let keys = rune::SessionKeys::new(rune::keychain::NoKeychain);
        assert!(
            find_login(&store, Some(true), &json, &keys).unwrap().is_none(),
            "missing: log in"
        );
        std::fs::write(&json, b"{ truncated").unwrap();
        let err = find_login(&store, Some(true), &json, &keys).err().unwrap();
        assert!(err.contains("cannot read the session"), "{err}");
        assert_eq!(std::fs::read(&json).unwrap(), b"{ truncated", "left as it was");
    }

    #[test]
    fn a_session_file_moves_into_the_store_and_its_key_goes() {
        let dir = LoginDir::new("move");
        let (store, json) = (Store::open_in_memory().unwrap(), dir.json());
        let keychain = std::sync::Arc::new(rune::keychain::MemoryKeychain::new());
        let keys = rune::SessionKeys::new(keychain.clone());
        assert_eq!(some_login().save_with(&json, &keys).unwrap(), Protection::Sealed);
        assert_eq!(keychain.len(), 1);

        let found = find_login(&store, Some(true), &json, &keys).unwrap().unwrap();
        assert!(found.moved_into_store);
        assert!(matches!(found.home, LoginHome::Store(_)));
        assert_eq!(found.session, some_login());
        assert_eq!(store.session().unwrap(), Some(some_login()));
        assert!(!std::path::Path::new(&json).exists(), "the file is gone");
        assert_eq!(keychain.len(), 0, "and its key with it");

        // From then on the store has it.
        let found = find_login(&store, Some(true), &json, &keys).unwrap().unwrap();
        assert!(!found.moved_into_store && matches!(found.home, LoginHome::Store(_)));
    }

    #[test]
    fn a_sealed_session_file_never_moves_into_an_unencrypted_store() {
        let dir = LoginDir::new("sealed-stays");
        let (store, json) = (Store::open_in_memory().unwrap(), dir.json());
        let keys = rune::SessionKeys::new(rune::keychain::MemoryKeychain::new());
        some_login().save_with(&json, &keys).unwrap();
        let found = find_login(&store, Some(false), &json, &keys).unwrap().unwrap();
        assert!(matches!(&found.home, LoginHome::File(path) if *path == json));
        assert!(!found.moved_into_store);
        assert_eq!(store.session().unwrap(), None);
        assert!(std::path::Path::new(&json).exists());

        // A plain file goes into an unencrypted store: nothing is lost by it.
        let plain = rune::SessionKeys::new(rune::keychain::NoKeychain);
        std::fs::remove_file(&json).unwrap();
        some_login().save_with(&json, &plain).unwrap();
        let found = find_login(&store, Some(false), &json, &plain).unwrap().unwrap();
        assert!(found.moved_into_store);
        assert!(!std::path::Path::new(&json).exists());
    }

    #[test]
    fn without_a_store_on_disk_the_session_file_stays() {
        let dir = LoginDir::new("no-store");
        let (store, json) = (Store::open_in_memory().unwrap(), dir.json());
        let keys = rune::SessionKeys::new(rune::keychain::NoKeychain);
        some_login().save_with(&json, &keys).unwrap();
        let found = find_login(&store, None, &json, &keys).unwrap().unwrap();
        assert!(matches!(found.home, LoginHome::File(_)));
        assert_eq!(found.file_protection, Protection::Plain { why: None });
        assert_eq!(store.session().unwrap(), None);
    }
}
