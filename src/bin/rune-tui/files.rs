//! Files on disk: saving media to `~/Downloads/rune` under safe, portable
//! names without ever replacing a file (`store_download`, `write_new`), the
//! owner-only view cache (`~/.cache/rune/view`) and its pruning, and handing
//! files and links to mpv or the system opener (`play_media`, `system_open`,
//! `spawn_reaped`); `runs_programs` flags files that need a yes first.

use crate::*;

/// Guess a file extension from the first bytes.
pub fn sniff_ext(b: &[u8]) -> &'static str {
    match b {
        [0xff, 0xd8, ..] => "jpg",
        [0x89, b'P', b'N', b'G', ..] => "png",
        [b'G', b'I', b'F', ..] => "gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "webp",
        [b'%', b'P', b'D', b'F', ..] => "pdf",
        [_, _, _, _, b'f', b't', b'y', b'p', b'M', b'4', b'A', ..] => "m4a",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "mp4",
        _ => "bin",
    }
}

/// Where `s` saves: `~/Downloads/rune` (Windows: `%USERPROFILE%\Downloads\rune`).
fn download_dir() -> PathBuf {
    rune::dirs::downloads()
        .unwrap_or_else(|| PathBuf::from(".").join("Downloads"))
        .join("rune")
}

/// Write `data` to the download directory as `name` (adds " (n)" on clashes)
/// and return the path. If a file there (under `name` or a numbered variant)
/// already holds exactly `data`, reuse it, so saving or opening the same
/// picture again doesn't pile up copies.
pub fn store_download(name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    store_download_in(&download_dir(), name, data)
}

/// Longest file name [`safe_file_name`] returns, in bytes: file systems cap
/// names at 255, and a clash adds " (n)".
const MAX_FILE_NAME: usize = 200;

/// A sender-chosen file name made safe to create in a directory: no path
/// separators or control characters (which would also garble the status
/// line), no leading dots (hidden files, `..`), at most [`MAX_FILE_NAME`]
/// bytes with the extension kept. On Windows also what Windows refuses or
/// reads otherwise ([`windows_file_name`]).
pub fn safe_file_name(name: &str) -> String {
    let safe = portable_file_name(name);
    if cfg!(windows) {
        windows_file_name(&safe)
    } else {
        safe
    }
}

/// Characters Windows does not allow in a file name (`:` would also name
/// an NTFS alternate data stream), besides `/`, `\` and control characters.
const WINDOWS_FORBIDDEN: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// Device names Windows reserves in every folder, also with an extension
/// (`nul.txt` is the null device). The superscript digits count too.
fn windows_reserved(stem: &str) -> bool {
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let (Some(port), Some(digit)) = (stem.get(..3), stem.get(3..)) else {
        return false;
    };
    matches!(port, "COM" | "LPT")
        && matches!(
            digit,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

/// A [`safe_file_name`] made safe for Windows too: no
/// [`WINDOWS_FORBIDDEN`] characters, no trailing dots or spaces (Windows
/// drops them, so `x.exe.` would be `x.exe`), no reserved device name.
fn windows_file_name(safe: &str) -> String {
    let name: String = safe
        .chars()
        .map(|c| {
            if WINDOWS_FORBIDDEN.contains(&c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return "file".to_owned();
    }
    let stem = name.split('.').next().unwrap_or(name);
    if windows_reserved(stem) {
        return format!("_{name}");
    }
    name.to_owned()
}

/// The platform-independent part of [`safe_file_name`].
fn portable_file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim_start_matches('.').trim_end();
    if safe.trim_matches('.').is_empty() {
        return "file".to_owned();
    }
    if safe.len() <= MAX_FILE_NAME {
        return safe.to_owned();
    }
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && e.len() <= 16 => (s, &safe[s.len()..]),
        _ => (safe, ""),
    };
    let mut cut = MAX_FILE_NAME - ext.len();
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{ext}", &stem[..cut])
}

/// Create `p` and write `data` to it, failing with `AlreadyExists` instead of
/// replacing (or writing through a symlink at) anything already there. A
/// failed write leaves no partial file behind.
pub fn write_new(p: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(p)?;
    let written = f.write_all(data).and_then(|()| f.sync_all());
    // Closed first: Windows keeps an open file's name taken.
    drop(f);
    if written.is_err() {
        let _ = std::fs::remove_file(p);
    }
    written
}

fn store_download_in(dir: &std::path::Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    // Never let a server-supplied name escape the directory.
    let safe = safe_file_name(name);
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
        _ => (safe.clone(), String::new()),
    };
    let mut p = dir.join(&safe);
    let mut n = 1;
    loop {
        match std::fs::symlink_metadata(&p) {
            // Cheap length check before reading the file back.
            Ok(meta)
                if meta.is_file()
                    && meta.len() == data.len() as u64
                    && std::fs::read(&p).is_ok_and(|b| b == data) =>
            {
                return Ok(p);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match write_new(&p, data) {
                Ok(()) => return Ok(p),
                // Another save took the name first: look at what it wrote.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
        }
        p = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
}

/// Whether the system opener might run a file of this name as a program
/// (or install or launch something) rather than show it: launchers,
/// scripts, executables, installers and packages. The sender picks the
/// name, so opening one is asked first. Judged on the name as it is
/// written to disk ([`safe_file_name`]).
pub fn runs_programs(name: &str) -> bool {
    let safe = safe_file_name(name);
    // Windows drops trailing dots and spaces: `x.exe. .` is `x.exe` there.
    let ext = safe
        .trim_end_matches(['.', ' '])
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        // Linux launchers, scripts and packages
        "desktop" | "sh" | "bash" | "zsh" | "csh" | "ksh" | "fish" | "run" | "bin" | "appimage"
            | "flatpakref" | "flatpakrepo" | "snap" | "deb" | "rpm" | "so"
            // interpreters a desktop may associate with their files
            | "jar" | "jnlp" | "py" | "pyw" | "pl" | "rb" | "php" | "js" | "mjs" | "lua" | "tcl"
            // macOS
            | "app" | "command" | "tool" | "pkg" | "mpkg" | "dmg" | "scpt" | "applescript"
            | "workflow" | "terminal" | "webloc" | "dylib"
            // Windows (run by Wine where it is installed)
            | "exe" | "msi" | "msp" | "mst" | "com" | "bat" | "cmd" | "scr" | "pif" | "lnk" | "ps1"
            | "psm1" | "psd1" | "vb" | "vbs" | "vbe" | "jse" | "ws" | "wsf" | "wsh" | "hta" | "reg"
            | "cpl" | "msc" | "dll" | "ocx" | "sys" | "inf" | "url" | "scf" | "chm" | "gadget"
            | "application" | "appref-ms" | "settingcontent-ms" | "library-ms" | "search-ms"
            | "appx" | "appxbundle" | "msix" | "msixbundle" | "appinstaller"
            // browser extensions
            | "xpi" | "crx"
    )
}

/// Video or audio, judged by the file extension. (GIFs and other
/// animations play in the viewer.)
pub fn is_motion_file(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "mp4"
            | "m4v"
            | "mov"
            | "webm"
            | "mkv"
            | "avi"
            | "3gp"
            | "m4a"
            | "mp3"
            | "aac"
            | "ogg"
            | "oga"
            | "opus"
            | "wav"
            | "flac"
    )
}

/// The mpv command line for `path`: its own window (also for audio, so it
/// can be closed), never touching rune's terminal.
fn mpv_args(path: &std::path::Path) -> Vec<std::ffi::OsString> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    vec![
        "--force-window=immediate".into(),
        "--no-terminal".into(),
        format!("--title=rune · {name}").into(),
        "--".into(),
        path.as_os_str().to_owned(),
    ]
}

/// Play a downloaded file in mpv. Without mpv, fall back to the system app.
/// Returns the status line; a failed playback is reported later.
pub fn play_media(tx: &mpsc::UnboundedSender<AppEvent>, path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let spawned = std::process::Command::new("mpv")
        .args(mpv_args(path))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match spawned {
        Ok(mut child) => {
            let (tx, n) = (tx.clone(), name.clone());
            std::thread::spawn(move || {
                if let Ok(st) = child.wait()
                    && !st.success()
                {
                    let code = st.code().map_or("a signal".into(), |c| format!("code {c}"));
                    let _ = tx.send(AppEvent::Status(format!("mpv could not play {n} (exit {code})")));
                }
            });
            format!("playing {name} in mpv")
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match open_external(path) {
            Ok(()) => format!("mpv is not installed — opened {name} with the system app"),
            Err(e) => format!("mpv is not installed and the system app failed: {e}"),
        },
        Err(e) => format!("could not start mpv: {e}"),
    }
}

pub fn open_external(path: &std::path::Path) -> std::io::Result<()> {
    system_open(path.as_os_str())
}

/// The desktop's own opener for a file or a web link: `open` on macOS,
/// `explorer.exe` on Windows (run directly, never through `cmd /c start`,
/// whose shell would read `&`, `^` and `%` in a link), else `xdg-open`.
const SYSTEM_OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else if cfg!(windows) {
    "explorer.exe"
} else {
    "xdg-open"
};

/// Hand `target` (a file path or a checked web link) to [`SYSTEM_OPENER`],
/// detached. (`explorer.exe` exits with 1 even when it opened the target;
/// the status is not looked at.)
pub fn system_open(target: &std::ffi::OsStr) -> std::io::Result<()> {
    spawn_reaped(std::process::Command::new(SYSTEM_OPENER).arg(target))
}

/// Start a program that goes its own way (an opener, a notifier), detached
/// from the terminal, and wait for it on a thread so that it does not stay
/// behind as a zombie process once it exits.
pub fn spawn_reaped(cmd: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let reaper = std::thread::Builder::new()
        .name("reap-child".into())
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(e) = reaper {
        tracing::warn!("cannot wait for a started program: {e}");
    }
    Ok(())
}

/// Where pictures are written for the system viewer to open (not the
/// download folder, which is for what you save): `view` in rune's cache
/// directory ([`rune::dirs::cache`]: `$XDG_CACHE_HOME/rune/view`, Windows
/// `%LOCALAPPDATA%\rune\cache\view`), else under the temporary directory.
pub fn view_dir() -> PathBuf {
    rune::dirs::cache()
        .unwrap_or_else(|| std::env::temp_dir().join("rune"))
        .join("view")
}

/// Files in [`view_dir`] older than this are removed at start-up.
pub const VIEW_CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// ... and the newest ones are kept only up to this total size.
pub const VIEW_CACHE_BYTES: u64 = 1 << 30;

/// Remove the files in `dir` older than `max_age`, then the oldest of the
/// rest until they total at most `max_bytes`. Returns how many went. A
/// missing directory is fine; subdirectories and symlinks are left alone.
pub fn prune_dir(
    dir: &std::path::Path,
    max_age: Duration,
    max_bytes: u64,
    now: std::time::SystemTime,
) -> std::io::Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let meta = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    // Newest first: what is kept is a prefix.
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut kept = 0u64;
    let mut removed = 0;
    for (modified, len, path) in files {
        let old = now.duration_since(modified).is_ok_and(|age| age > max_age);
        if old || kept + len > max_bytes {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept += len;
        }
    }
    Ok(removed)
}

/// [`view_dir`], created if needed and private to this user: it holds
/// decrypted copies of media and pictures. Every writer goes through here.
pub fn private_view_dir() -> std::io::Result<PathBuf> {
    let dir = view_dir();
    make_private_dir(&dir)?;
    Ok(dir)
}

/// Create `dir` (and its parents) owner-only, and make an existing one
/// owner-only too: a directory created earlier with the default mode (by an
/// older version, or by hand) would otherwise stay readable by everyone.
pub fn make_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        b.mode(0o700);
        b.create(dir)?;
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(std::io::Error::other(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    b.create(dir)
}

/// Write `data` to [`view_dir`] for opening (private to this user).
pub fn store_for_viewing(name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    let dir = private_view_dir()?;
    store_download_in(&dir, name, data)
}

impl App {
    pub fn clear_cache(&mut self) {
        if let Err(e) = self.store.clear() {
            self.status = format!("could not clear: {e}");
            return;
        }
        self.saved(self.store.bind_account(&self.me));
        for ticket in self.receipts.clear() {
            if let Some(task) = self.receipt_tasks.remove(&ticket) {
                task.abort();
            }
        }
        // Copies of media opened from the cleared chats go too.
        if let Err(e) = prune_dir(&view_dir(), Duration::ZERO, 0, std::time::SystemTime::now()) {
            tracing::warn!("emptying {} failed: {e}", view_dir().display());
        }
        self.messages.clear();
        self.read_marks.clear();
        self.no_older.clear();
        self.stale.clear();
        self.reload_pins();
        self.chats.clear();
        self.more_chats = MoreChats::Ready(None);
        // The store dropped the drafts and unsent messages with the chats.
        self.drafts.clear();
        self.outbox.clear();
        self.uploads.retain(|u| u.failed.is_none());
        self.input.clear();
        self.replying = None;
        self.open = None;
        self.focus = Focus::Chats;
        self.list.select(None);
        self.status = "local data cleared — reloading…".into();
        spawn_chat_list(self.client.clone(), self.tx.clone());
        spawn_contacts(self.client.clone(), self.tx.clone(), self.store.clone(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn repeated_downloads_reuse_the_file() {
        let dir = std::env::temp_dir().join(format!("rune-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = store_download_in(&dir, "pic.jpg", b"one").unwrap();
        let b = store_download_in(&dir, "pic.jpg", b"one").unwrap();
        let c = store_download_in(&dir, "pic.jpg", b"two").unwrap();
        let d = store_download_in(&dir, "pic.jpg", b"two").unwrap();
        assert_eq!(a, b);
        assert_eq!(c, d);
        assert_ne!(a, c);
        assert_eq!(c.file_name().unwrap(), "pic (1).jpg");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sender_file_names_are_made_safe() {
        assert_eq!(safe_file_name("../../.bashrc"), "_.._.bashrc");
        assert_eq!(safe_file_name(".hidden.txt"), "hidden.txt");
        assert_eq!(safe_file_name(".."), "file");
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(safe_file_name("a\x1b[2Jb\n.jpg"), "a_[2Jb_.jpg");
        let long = format!("{}.jpeg", "é".repeat(300));
        let s = safe_file_name(&long);
        assert!(s.len() <= MAX_FILE_NAME && s.ends_with(".jpeg"), "{s}");
        let no_ext = "x".repeat(400);
        assert_eq!(safe_file_name(&no_ext).len(), MAX_FILE_NAME);
        // What Windows refuses or reads otherwise is made safe there only.
        let windows = |s: &str| windows_file_name(&portable_file_name(s));
        let expect = |s: &str, on_windows: &str| {
            assert_eq!(windows(s), on_windows, "{s:?}");
            let here = if cfg!(windows) { on_windows } else { s };
            assert_eq!(safe_file_name(s), here, "{s:?}");
        };
        expect("a<b>c:d\"e|f?g*h.txt", "a_b_c_d_e_f_g_h.txt");
        expect("report.pdf:evil.exe", "report.pdf_evil.exe");
        expect("x.exe.", "x.exe");
        expect("notes. .", "notes");
        for reserved in [
            "CON",
            "con.txt",
            "Nul.tar.gz",
            "aux",
            "PRN.jpg",
            "COM1",
            "lpt9.log",
            "COM¹.txt",
        ] {
            expect(reserved, &format!("_{reserved}"));
        }
        for fine in [
            "console.txt",
            "COM0",
            "LPT10",
            "nullify.png",
            "com1x.txt",
            "สวัสดี.jpg",
        ] {
            expect(fine, fine);
        }
        assert_eq!(windows("..."), "file");
        assert_eq!(windows(" ."), "file");
        assert_eq!(windows("con ."), "_con");
    }

    #[test]
    fn downloads_never_replace_or_write_through_existing_entries() {
        let dir = std::env::temp_dir().join(format!("rune-dl-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A symlink under the wanted name is skipped, its target untouched.
        let target = dir.join("target");
        std::fs::write(&target, b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.join("pic.jpg")).unwrap();
        let p = store_download_in(&dir, "pic.jpg", b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        // Concurrent saves of different files under one name each get their own.
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8u8)
                .map(|i| {
                    let dir = &dir;
                    s.spawn(move || store_download_in(dir, "same.bin", &[i; 4096]).unwrap())
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (i, p) in paths.iter().enumerate() {
            assert_eq!(std::fs::read(p).unwrap(), vec![i as u8; 4096]);
        }
        // `write_new` refuses an existing path.
        let e = write_new(&target, b"x").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn view_cache_prune_drops_old_files_then_the_oldest_over_budget() {
        let dir = std::env::temp_dir().join(format!("rune-view-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let now = std::time::SystemTime::now();
        let put = |name: &str, len: usize, age_secs: u64| {
            let p = dir.join(name);
            std::fs::write(&p, vec![0u8; len]).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(age_secs)).unwrap();
        };
        put("ancient.jpg", 10, 30 * 24 * 3600);
        put("old.mp4", 60, 300);
        put("mid.png", 30, 200);
        put("new.gif", 30, 100);
        let week = Duration::from_secs(7 * 24 * 3600);
        assert_eq!(prune_dir(&dir, week, 100, now).unwrap(), 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        // Too old: gone; over the 100-byte budget: the oldest goes; directories stay.
        assert_eq!(left, ["mid.png", "new.gif", "sub"]);
        // Emptying (clear local data).
        assert_eq!(prune_dir(&dir, Duration::ZERO, 0, now).unwrap(), 2);
        assert_eq!(prune_dir(&dir.join("missing"), week, 0, now).unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn motion_media_goes_to_mpv() {
        assert!(is_motion_file("clip.MP4") && is_motion_file("voice.m4a"));
        assert!(
            !is_motion_file("a.gif") && !is_motion_file("s.apng"),
            "animations play in the viewer"
        );
        assert!(!is_motion_file("photo.jpg") && !is_motion_file("notes.pdf") && !is_motion_file("README"));
        let args = |p: &str| -> Vec<String> {
            mpv_args(std::path::Path::new(p))
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let mp4 = args("/d/line-1.mp4");
        assert!(
            mp4.contains(&"--no-terminal".to_owned()),
            "mpv must leave rune's terminal alone"
        );
        assert_eq!(
            mp4[mp4.len() - 2..],
            ["--".to_owned(), "/d/line-1.mp4".to_owned()]
        );
        // A file name starting with "-" is never read as an option.
        assert_eq!(args("-x.mp4").last().unwrap(), "-x.mp4");

        let msg = |v: serde_json::Value| -> UiMsg {
            to_ui(&serde_json::from_value::<Message>(v).unwrap(), None).unwrap()
        };
        assert!(msg(serde_json::json!({"id": "1", "contentType": 2})).plays());
        assert!(msg(serde_json::json!({"id": "1", "contentType": 3})).plays());
        assert!(
            !msg(serde_json::json!({"id": "1", "contentType": 1})).plays(),
            "GIFs play from the viewer"
        );
        assert!(
            !msg(serde_json::json!({"id": "1", "contentType": 7, "contentMetadata": {"STKID": "9", "STKOPT": "A"}})).plays(),
            "animated stickers play in the viewer"
        );
        assert!(
            !msg(serde_json::json!({"id": "1", "contentType": 7, "contentMetadata": {"STKID": "9"}})).plays()
        );
        assert!(
            msg(serde_json::json!({"id": "1", "contentType": 14, "contentMetadata": {"FILE_NAME": "a.mkv"}}))
                .plays()
        );
        assert!(
            !msg(
                serde_json::json!({"id": "1", "contentType": 14, "contentMetadata": {"FILE_NAME": "a.zip"}})
            )
            .plays()
        );
        let mut unsent = msg(serde_json::json!({"id": "1", "contentType": 2}));
        unsent.unsent = true;
        assert!(!unsent.plays());
    }

    /// Regression: the notification icon writer created the view cache with
    /// the default mode (0755), and the private mode was applied only when
    /// the directory did not exist yet, so decrypted media copies could land
    /// in a directory everyone can list and read.
    #[cfg(unix)]
    #[test]
    fn the_view_cache_is_made_private_even_if_it_already_exists() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("rune-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("rune/view");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_private_dir(&dir).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let fresh = base.join("new/view");
        make_private_dir(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o700);
        // A file where the directory should be is an error, not written through.
        let file = base.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(make_private_dir(&file).is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn file_types_that_run_programs_are_recognised_by_their_name_on_disk() {
        for risky in [
            "setup.desktop",
            "Install.SH",
            "invoice.pdf.exe",
            "tool.jar",
            "a.AppImage",
            "x.desktop ",  // trailing space is trimmed when written
            "x.desktop..", // so are trailing dots, for this check
            "..hidden.sh",
        ] {
            assert!(runs_programs(risky), "{risky}");
        }
        // Windows' own, in any case and with the trailing dots and spaces
        // Windows drops.
        for ext in [
            "exe", "com", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "msi", "msp",
            "scr", "pif", "lnk", "hta", "cpl", "reg", "jar", "appx", "msix",
        ] {
            for name in [
                format!("a.{ext}"),
                format!("a.{}", ext.to_ascii_uppercase()),
                format!("photo.jpg.{ext}. ."),
                format!("a.{ext} . "),
            ] {
                assert!(runs_programs(&name), "{name:?}");
            }
        }
        for safe in [
            "photo.jpg",
            "notes.txt",
            "report.pdf",
            "song.mp3",
            "README",
            "desktop",
            ".sh",
        ] {
            assert!(!runs_programs(safe), "{safe}");
        }
    }

    #[test]
    fn opening_a_file_that_can_run_programs_is_asked_first() {
        let mut a = app();
        a.remember_full(
            "01".into(),
            FullMedia {
                data: b"[Desktop Entry]".to_vec(),
                file_name: "photos.desktop".into(),
                picture: None,
                note: None,
            },
        );
        a.finish("01", After::Open);
        let Some(Modal::Confirm(c)) = &a.modal else {
            panic!("expected a confirmation, got status {:?}", a.status);
        };
        assert!(!c.yes, "starts on Cancel");
        assert_eq!(c.action, Action::OpenAnyway("01".into()));
        assert!(c.text.contains("photos.desktop") && c.text.contains("run programs"));
        assert!(!a.status.starts_with("opening"), "nothing was opened");
        // Agreeing after the download was dropped says so instead of doing nothing.
        a.modal = None;
        a.run_action(Action::OpenAnyway("gone".into()));
        assert!(a.status.contains("no longer kept"), "{}", a.status);
    }
}
