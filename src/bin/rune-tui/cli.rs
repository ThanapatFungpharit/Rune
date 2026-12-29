//! Command-line options.
//!
//! Unknown options are refused rather than ignored: a mistyped
//! `--no-read-receipts` must not quietly send read receipts.

use std::path::{Path, PathBuf};

use crate::cells::CellMode;

pub const USAGE: &str = "\
Usage: rune-tui [OPTIONS] [SESSION]

A terminal chat client for LINE. SESSION names where you are logged in
(default: the active account's, $XDG_DATA_HOME/rune/accounts/<account>/session.json,
else ~/.local/share/rune/accounts/<account>/session.json; Windows:
%LOCALAPPDATA%\\rune\\accounts\\<account>\\session.json; a legacy ./session.json is
migrated when first used). Your login (tokens and Letter
Sealing keys) is kept with your messages in the store, SESSION with .db,
encrypted with a key in the system keychain; a SESSION file from an older
version moves in there at the next start. With no login, rune-tui logs in by
QR code; more accounts are added from Ctrl-x › Accounts.
With --no-store the login stays in the SESSION file.

Options:
  --no-read-receipts  never mark chats as read (others see no read receipt)
  --no-graphics       draw pictures with text instead of the terminal's
                      image protocol (Kitty, Sixel, iTerm2)
  --cells MODE        glyphs for text pictures: quadrant (default),
                      sextant or half
  --no-mouse          leave the mouse to the terminal (text selection)
  --db PATH           local message store and login (default: SESSION
                      with .db)
  --no-store          keep no messages on disk (in-memory store); the
                      login is kept in SESSION
  --log PATH          append diagnostics to PATH (mode 0600; RUST_LOG sets
                      the level, default info); never tokens or messages
  --plugins DIR       where plugins are installed (default:
                      $XDG_DATA_HOME/rune/plugins, else ~/.local/share/rune/plugins;
                      Windows: %LOCALAPPDATA%\\rune\\plugins)
  --no-plugins        start no plugin this run (they stay enabled)
  --default-keys      use the default keyboard shortcuts this run (yours
                      stay saved; change them in Settings › Shortcuts)
  -h, --help          show this help
  -V, --version       show the version
";

/// What to run with.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// The session path given on the command line; `None` means the default
    /// ([`session_path`]).
    pub session: Option<String>,
    pub read_receipts: bool,
    pub graphics: bool,
    pub mouse: bool,
    pub cells: CellMode,
    pub db: Option<PathBuf>,
    pub no_store: bool,
    pub log: Option<PathBuf>,
    pub plugins: Option<PathBuf>,
    pub no_plugins: bool,
    pub default_keys: bool,
    pub add_account: bool,
    /// Replace the saved login by a new QR login first.
    pub relogin: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            session: None,
            read_receipts: true,
            graphics: true,
            mouse: true,
            cells: CellMode::Quadrant,
            db: None,
            no_store: false,
            log: None,
            plugins: None,
            no_plugins: false,
            default_keys: false,
            add_account: false,
            relogin: false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Options),
    Help,
    Version,
}

/// Parse the arguments after the program name. `--opt VALUE` and
/// `--opt=VALUE` both work; `--` ends the options.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut o = Options::default();
    let mut session: Option<String> = None;
    let mut args = args.into_iter();
    let mut options_done = false;
    while let Some(arg) = args.next() {
        if options_done || !arg.starts_with('-') || arg == "-" {
            if session.replace(arg.clone()).is_some() {
                return Err(format!(
                    "unexpected argument {arg:?}: only one session path is taken"
                ));
            }
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |what: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| args.next())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{name} needs {what}"))
        };
        let flag = |inline: &Option<String>| match inline {
            Some(_) => Err(format!("{name} takes no value")),
            None => Ok(()),
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--" => options_done = true,
            "--no-read-receipts" => {
                flag(&inline)?;
                o.read_receipts = false;
            }
            "--no-graphics" => {
                flag(&inline)?;
                o.graphics = false;
            }
            "--no-mouse" => {
                flag(&inline)?;
                o.mouse = false;
            }
            "--no-store" => {
                flag(&inline)?;
                o.no_store = true;
            }
            "--cells" => {
                let v = value("a mode")?;
                o.cells = CellMode::parse(&v)
                    .ok_or_else(|| format!("--cells: expected half, quadrant or sextant, got {v:?}"))?;
            }
            "--db" => o.db = Some(PathBuf::from(value("a path")?)),
            "--log" => o.log = Some(PathBuf::from(value("a path")?)),
            "--plugins" => o.plugins = Some(PathBuf::from(value("a directory")?)),
            "--no-plugins" => {
                flag(&inline)?;
                o.no_plugins = true;
            }
            "--default-keys" => {
                flag(&inline)?;
                o.default_keys = true;
            }
            "--internal-add-account" => {
                flag(&inline)?;
                o.add_account = true;
            }
            "--internal-relogin" => {
                flag(&inline)?;
                o.relogin = true;
            }
            _ => return Err(format!("unknown option {name} (see --help)")),
        }
    }
    if o.no_plugins && o.plugins.is_some() {
        return Err("--plugins and --no-plugins contradict each other".into());
    }
    if o.no_store && o.db.is_some() {
        return Err("--db and --no-store contradict each other".into());
    }
    o.session = session;
    Ok(Command::Run(o))
}

/// The old default session path, relative to the working directory.
pub const LEGACY_SESSION: &str = "session.json";

/// The folder holding rune's data directory ([`rune::dirs::data`], which always
/// ends in `rune`): `$XDG_DATA_HOME` (only when absolute, as the spec requires),
/// else `~/.local/share`; on Windows `%LOCALAPPDATA%`.
pub fn data_home() -> Option<PathBuf> {
    rune::dirs::data().and_then(|d| d.parent().map(PathBuf::from))
}

/// The session to use: the one given, else `<data home>/rune/session.json`,
/// unless that does not exist and `./session.json` (the default before rune
/// could be installed) does: a missing session means a new QR login, which
/// must not happen just because the default moved.
pub fn session_path(given: Option<&str>, data_home: Option<PathBuf>) -> PathBuf {
    if let Some(g) = given {
        return PathBuf::from(g);
    }
    let Some(home) = data_home else {
        return PathBuf::from(LEGACY_SESSION);
    };
    let default = home.join("rune").join("session.json");
    let legacy = PathBuf::from(LEGACY_SESSION);
    if !default.exists() && legacy.exists() {
        legacy
    } else {
        default
    }
}

/// Choose the current account, falling back to the legacy/default session.
pub fn default_session_path(accounts: Option<&Path>, data_home: Option<PathBuf>) -> std::io::Result<PathBuf> {
    let Some(accounts) = accounts else {
        return Ok(session_path(None, data_home));
    };
    let available = discover_accounts(accounts)?;
    Ok(active_account_path(accounts, &available)
        .or_else(|| available.first().map(|account| account.session.clone()))
        .unwrap_or_else(|| session_path(None, data_home)))
}

/// One saved account discovered below the private `accounts` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub directory: PathBuf,
    pub session: PathBuf,
    pub display_name: String,
}

/// Encode a display name for use as one path component. The MID suffix keeps
/// two accounts with the same LINE display name distinct.
pub fn account_directory_name(display_name: &str, mid: &str) -> String {
    fn encode(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    let mut name = encode(display_name.trim());
    if name.is_empty() || name == "." || name == ".." {
        name = "Account".into();
    }
    if name.len() > 120 {
        name.truncate(120);
        while name.ends_with('%') || name.as_bytes().get(name.len().saturating_sub(2)) == Some(&b'%') {
            name.pop();
        }
    }
    format!("{name}~{}", encode(mid))
}

pub fn account_directory(accounts: &Path, display_name: &str, mid: &str) -> PathBuf {
    accounts.join(account_directory_name(display_name, mid))
}

/// List only real account directories with a regular session file; symlinks
/// and unrelated files in the directory are ignored.
pub fn discover_accounts(accounts: &Path) -> std::io::Result<Vec<Account>> {
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(accounts) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let directory = entry.path();
        // The login lives in `session.db` (or, with `--no-store` or a store the
        // keychain could not encrypt, in `session.json`); `session` names both.
        let session = directory.join("session.json");
        let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
        if !is_file(&session) && !is_file(&session.with_extension("db")) {
            continue;
        }
        let encoded = entry.file_name().to_string_lossy().into_owned();
        let label = encoded.split_once('~').map_or(encoded.as_str(), |(name, _)| name);
        let display_name: String = decode_component(label)
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        found.push(Account {
            directory,
            session,
            display_name: if display_name.is_empty() {
                "Account".into()
            } else {
                display_name
            },
        });
    }
    found.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.session.cmp(&b.session))
    });
    Ok(found)
}

fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(a), Some(b)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            decoded.push(a * 16 + b);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn active_account_path(accounts: &Path, available: &[Account]) -> Option<PathBuf> {
    let active = std::fs::read_to_string(accounts.join("active-account")).ok()?;
    let active = active.trim();
    available
        .iter()
        .find(|a| a.directory.file_name().is_some_and(|n| n == active))
        .map(|a| a.session.clone())
}

pub fn save_active_account(accounts: &Path, session: &Path) -> std::io::Result<()> {
    let Some(directory) = session.parent() else {
        return Ok(());
    };
    let Some(name) = directory.file_name() else {
        return Ok(());
    };
    let tmp = accounts.join(format!("active-account.{}.tmp", std::process::id()));
    std::fs::write(&tmp, name.to_string_lossy().as_bytes())?;
    std::fs::rename(tmp, accounts.join("active-account"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Options, String> {
        match parse(args.iter().map(|s| s.to_string()))? {
            Command::Run(o) => Ok(o),
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn defaults_and_every_option() {
        assert_eq!(run(&[]).unwrap(), Options::default());
        let o = run(&[
            "--no-read-receipts",
            "--no-graphics",
            "--no-mouse",
            "--cells",
            "sextant",
            "--db=/tmp/x.db",
            "--log",
            "/tmp/rune.log",
            "--plugins=/tmp/plugins",
            "me.json",
        ])
        .unwrap();
        assert_eq!(o.plugins, Some(PathBuf::from("/tmp/plugins")));
        assert!(run(&["--no-plugins"]).unwrap().no_plugins);
        assert!(run(&["--default-keys"]).unwrap().default_keys);
        assert!(run(&["--internal-add-account"]).unwrap().add_account);
        assert!(run(&["--internal-relogin", "me.json"]).unwrap().relogin);
        assert!(!o.read_receipts && !o.graphics && !o.mouse);
        assert_eq!(o.cells, CellMode::Sextant);
        assert_eq!(o.db, Some(PathBuf::from("/tmp/x.db")));
        assert_eq!(o.log, Some(PathBuf::from("/tmp/rune.log")));
        assert_eq!(o.session.as_deref(), Some("me.json"));
        // A value that looks like the session path is the option's value.
        assert_eq!(run(&["--db", "a.json"]).unwrap().session, None);
    }

    #[test]
    fn mistakes_are_refused_not_ignored() {
        assert!(
            run(&["--no-read-reciepts"])
                .unwrap_err()
                .contains("unknown option")
        );
        assert!(run(&["--cells"]).unwrap_err().contains("needs"));
        assert!(run(&["--cells", "dots"]).is_err());
        assert!(run(&["--no-mouse=yes"]).unwrap_err().contains("no value"));
        assert!(run(&["a.json", "b.json"]).unwrap_err().contains("only one"));
        assert!(run(&["--no-store", "--db", "x.db"]).is_err());
        assert!(run(&["--no-plugins", "--plugins", "d"]).is_err());
        assert!(run(&["--no-plugins=1"]).is_err());
        assert!(run(&["--default-keys=no"]).is_err());
    }

    #[test]
    fn help_version_and_double_dash() {
        let p = |a: &[&str]| parse(a.iter().map(|s| s.to_string())).unwrap();
        assert_eq!(p(&["-h"]), Command::Help);
        assert_eq!(p(&["--no-mouse", "--help"]), Command::Help);
        assert_eq!(p(&["--version"]), Command::Version);
        assert_eq!(
            run(&["--", "--odd-name.json"]).unwrap().session.as_deref(),
            Some("--odd-name.json")
        );
    }

    #[test]
    fn session_defaults_to_the_data_dir() {
        let home = std::env::temp_dir().join(format!("rune-cli-home-{}", std::process::id()));
        let default = home.join("rune/session.json");
        // Given: always that. No home at all: the working directory.
        assert_eq!(
            session_path(Some("me.json"), Some(home.clone())),
            PathBuf::from("me.json")
        );
        assert_eq!(session_path(None, None), PathBuf::from(LEGACY_SESSION));
        // The tests run in the crate root, which has no session.json in CI; when a
        // developer's is there, it is used until the data dir has one.
        let expect_missing = if PathBuf::from(LEGACY_SESSION).exists() {
            PathBuf::from(LEGACY_SESSION)
        } else {
            default.clone()
        };
        assert_eq!(session_path(None, Some(home.clone())), expect_missing);
        std::fs::create_dir_all(default.parent().unwrap()).unwrap();
        std::fs::write(&default, "{}").unwrap();
        assert_eq!(session_path(None, Some(home.clone())), default);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn account_directories_are_safe_unique_and_discoverable() {
        let root = std::env::temp_dir().join(format!("rune-accounts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_ne!(
            account_directory_name("../Alice/β", "U123"),
            account_directory_name("../Alice/β", "U456")
        );
        let dir = account_directory(&root, "../Alice/β", "U123");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("session.json"), "{}").unwrap();
        std::fs::create_dir(root.join("not-an-account")).unwrap();
        std::fs::create_dir(root.join("ignored~U999")).unwrap();
        let accounts = discover_accounts(&root).unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].display_name, "../Alice/β");
        save_active_account(&root, &accounts[0].session).unwrap();
        assert_eq!(
            active_account_path(&root, &accounts),
            Some(accounts[0].session.clone())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_session_prefers_accounts_then_falls_back() {
        let root = std::env::temp_dir().join(format!("rune-session-choice-{}", std::process::id()));
        let accounts_dir = root.join("data/rune/accounts");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&accounts_dir).unwrap();
        assert_eq!(
            default_session_path(Some(&accounts_dir), Some(root.clone())).unwrap(),
            session_path(None, Some(root.clone()))
        );

        let account = account_directory(&accounts_dir, "Alice", "U123");
        std::fs::create_dir_all(&account).unwrap();
        let account_session = account.join("session.json");
        std::fs::write(&account_session, "{}").unwrap();
        let available = discover_accounts(&accounts_dir).unwrap();
        save_active_account(&accounts_dir, &account_session).unwrap();
        assert_eq!(
            default_session_path(Some(&accounts_dir), Some(root.clone())).unwrap(),
            active_account_path(&accounts_dir, &available).unwrap()
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn man_page_lists_every_option() {
        let man = include_str!("../../../packaging/rune-tui.1");
        for line in USAGE.lines().map(str::trim_start).filter(|l| l.starts_with('-')) {
            let opt = line.split([' ', ',']).next().unwrap();
            assert!(
                man.contains(&opt.replace('-', "\\-")),
                "{opt} missing from rune-tui.1"
            );
        }
    }
}
