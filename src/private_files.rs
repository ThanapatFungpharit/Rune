//! Files only their owner may read: atomic owner-only writes, and checks for
//! secret files that other users can read.
//!
//! Unix permissions only; on Windows these files rely on the ACLs of the
//! profile folders they live in, and the checks report nothing.

use std::path::Path;

/// Write `data` to `path` atomically (a temp file beside it, synced, then
/// renamed over it), created mode 0600 on Unix.
pub fn write_atomically(path: &Path, data: &[u8]) -> std::io::Result<()> {
    // Unique temp name: concurrent saves (e.g. a token-refresh watcher and
    // the main task) must not rename each other's file away.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{sequence}.tmp", std::process::id()));
    let temporary = path.with_file_name(name);
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        let mut file = options.open(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// The permission bits of `path` when users other than its owner may read
/// or write it (group or others bits set); `None` when it is private, or
/// on Windows. A missing file is `Ok(None)`.
pub fn readable_by_others(path: &Path) -> std::io::Result<Option<u32>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) => {
                let mode = meta.permissions().mode() & 0o777;
                Ok((mode & 0o077 != 0).then_some(mode))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}

/// Take group and others' access away from `path` when they have any (as
/// `chmod go-rwx`). Returns the mode it had when it changed it, `None` when
/// it was already private, missing, or on Windows.
pub fn make_owner_only(path: &Path) -> std::io::Result<Option<u32>> {
    let Some(mode) = readable_by_others(path)? else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o700))?;
    }
    Ok(Some(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_writes_are_owner_only_and_leave_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("rune-private-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret");
        write_atomically(&path, b"one").unwrap();
        write_atomically(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(readable_by_others(&path).unwrap(), None);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(readable_by_others(&dir.join("missing")).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn loose_files_are_found_and_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rune-loose-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.db");
        std::fs::write(&path, b"x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(readable_by_others(&path).unwrap(), Some(0o644));
        assert_eq!(make_owner_only(&path).unwrap(), Some(0o644));
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(make_owner_only(&path).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
