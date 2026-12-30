//! Files and directories for this user alone.
//!
//! Sessions say what somebody looked at, and served bytes are read back as
//! if this program wrote them. So nobody else may read or plant either.

use std::{
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// Whether a path is a directory itself, and not a link to one.
pub(crate) fn is_own_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

/// Makes sure that `path` is a directory only this user can use. A link in
/// its place is refused: it can point at files of another program.
pub fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    if !is_own_dir(path) {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is a link and not a directory", path.display()),
        ));
    }
    if fs::symlink_metadata(path)?.permissions().mode() & 0o777 != 0o700 {
        // Only the owner can do this, so it also refuses a directory that
        // somebody else made.
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes a whole file that only this user can read, in a directory that is
/// made by [`private_dir`]. A reader sees the old file or the new one, and a
/// failure leaves the old one.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    /// Tells apart two writes at once in one process.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    let part = path.with_extension(format!(
        "part-{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    // `create_new` neither follows a link nor opens a file that is there.
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| fs::rename(&part, path));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}
