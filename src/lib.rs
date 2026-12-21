mod auth;
mod gallery;
mod media;
pub mod platform;
mod store;
mod sync;

use anyhow::{Context, Result};
pub use auth::{Session, SignedOut};
use std::fs::File;
use std::io::Write;
use std::path::Path;
pub use store::{Capture, Store, copy_unique, home, open};
pub use sync::Report;

// Swift 1.2's ISO8601 decoder rejects fractional seconds on these shared files.
fn iso_seconds<S: serde::Serializer>(
    value: &chrono::DateTime<chrono::Utc>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().context("missing parent directory")?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) struct LockGuard(File);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn try_lock(path: &Path) -> Result<Option<LockGuard>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(LockGuard(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn watchdog() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(45 * 60));
        eprintln!("sync timed out after 45 minutes");
        std::process::exit(3)
    });
}
