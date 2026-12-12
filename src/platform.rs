//! Small OS-specific helpers; Unix gets the strict checks, other systems a documented fallback.

use std::fs::Metadata;
use std::path::Path;

/// Hard-link count (1 when the platform cannot tell; hard-link rejection is then Unix-only).
pub fn nlink(meta: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::nlink(meta)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        1
    }
}

/// (mtime, ctime) in nanoseconds, used to fingerprint an installed package tree.
pub fn times(meta: &Metadata) -> (i64, i64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
            meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
        )
    }
    #[cfg(not(unix))]
    {
        let ns = |t: std::io::Result<std::time::SystemTime>| {
            t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as i64)
        };
        (ns(meta.modified()), ns(meta.created()))
    }
}

/// Create a directory (and parents) readable only by the owner where the platform supports modes.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Open (creating) a lock file. Windows `LockFileEx` needs read/write access, not append-only.
pub fn lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// `Ok(true)` when the exclusive lock was taken, `Ok(false)` when another holder has it.
pub fn try_lock(file: &std::fs::File) -> std::io::Result<bool> {
    match fs4::FileExt::try_lock(file) {
        Ok(()) => Ok(true),
        Err(fs4::TryLockError::WouldBlock) => Ok(false),
        Err(fs4::TryLockError::Error(e)) => Err(e),
    }
}

/// Read-only SQLite URI for a path: `\\?\` verbatim prefixes removed, separators normalized and
/// URI-special characters percent-encoded, so Windows and unusual Unix paths both open.
pub fn ro_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/");
    let mut out = String::from("file:");
    let b = raw.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        out.push_str("///"); // drive letter: file:///C:/...
    }
    for c in raw.chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out.push_str("?mode=ro");
    out
}

#[cfg(test)]
mod tests {
    use super::ro_uri;
    use std::path::Path;

    #[test]
    fn uris() {
        assert_eq!(
            ro_uri(Path::new("/a b/c?d#e%f.sqlite")),
            "file:/a b/c%3fd%23e%25f.sqlite?mode=ro"
        );
        assert_eq!(
            ro_uri(Path::new(r"\\?\C:\Users\x\o.sqlite")),
            "file:///C:/Users/x/o.sqlite?mode=ro"
        );
        assert_eq!(
            ro_uri(Path::new(".cache/x/o.sqlite")),
            "file:.cache/x/o.sqlite?mode=ro",
            "a relative path stays relative"
        );
    }
}
