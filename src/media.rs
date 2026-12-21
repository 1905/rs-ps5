//! Media pipeline: download an HLS stream and remux it into one regular, widely playable `.mp4`.
//!
//! [`download_hls`] concatenates the stream's segments next to the destination and hands the
//! result to ffmpeg, with Rust and AVFoundation fallbacks. If conversion fails,
//! keep the assembled source for local repair. Never publish an incomplete download.

mod hls;
mod mp4;
mod remux;
mod ts;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub use hls::download_hls;
pub use remux::{ffmpeg, remux};

/// Retained HLS sources need the same timestamp handling on every retry.
pub(crate) fn discontinuous(path: &Path) -> bool {
    path.file_stem().is_some_and(|s| {
        Path::new(s)
            .extension()
            .is_some_and(|e| e == "discontinuous")
    })
}

pub(crate) fn pending(path: &Path) -> bool {
    !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        || discontinuous(path)
        || path
            .file_stem()
            .is_some_and(|s| Path::new(s).extension().is_some_and(|e| e == "fragmented"))
}

/// A failure that retrying cannot fix: the stream is encrypted, uses an unsupported HLS
/// feature, or its playlist is invalid.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Permanent(pub String);

fn permanent(message: impl Into<String>) -> anyhow::Error {
    Permanent(message.into()).into()
}

/// A hidden, uniquely named sibling of a target file. It is deleted on drop unless it was
/// published first.
struct Scratch(PathBuf);

impl Scratch {
    /// Creates an empty `.{stem}.{tag}-{random}.{extension}` next to `target`.
    fn create(target: &Path, tag: &str, extension: &str) -> Result<(Self, File)> {
        let dir = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let mut stem = target.file_stem().unwrap_or_default().to_string_lossy();
        if stem.len() > 220 {
            stem = "clip".into();
        }
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!(".{stem}.{tag}-"))
            .suffix(&format!(".{extension}"))
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666))
            .tempfile_in(dir)
            .with_context(|| format!("cannot create a temporary file in {}", dir.display()))?
            .keep()
            .map_err(|error| error.error)?;
        Ok((Self(path), file))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Deletes the file (if any) while keeping its name reserved for this guard.
    fn clear(&self) -> io::Result<()> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Renames the file so that it carries `extension` instead.
    fn retype(&mut self, extension: &str) -> io::Result<()> {
        let renamed = self.0.with_extension(extension);
        fs::rename(&self.0, &renamed)?;
        self.0 = renamed;
        Ok(())
    }

    /// Atomically moves the file to `target`, replacing whatever is there.
    fn publish(self, target: &Path) -> Result<()> {
        fs::rename(&self.0, target)
            .with_context(|| format!("cannot move the result to {}", target.display()))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_is_a_hidden_sibling_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("clip.mp4");
        let (mut scratch, file) = Scratch::create(&target, "download", "part").unwrap();
        drop(file);

        let name = scratch
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(
            name.starts_with(".clip.download-") && name.ends_with(".part"),
            "{name}"
        );
        assert_eq!(scratch.path().parent(), Some(dir.path()));

        let part = scratch.path().to_owned();
        scratch.retype("ts").unwrap();
        let typed = scratch.path().to_owned();
        assert_eq!(typed, part.with_extension("ts"));
        assert!(typed.exists() && !part.exists());

        scratch.clear().unwrap();
        scratch.clear().unwrap();
        assert!(!typed.exists());

        fs::write(&typed, b"data").unwrap();
        drop(scratch);
        assert!(!typed.exists());
    }

    #[test]
    fn publish_replaces_the_target_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("clip.mp4");
        fs::write(&target, b"old").unwrap();

        let (scratch, file) = Scratch::create(&target, "remux", "mp4").unwrap();
        drop(file);
        fs::write(scratch.path(), b"new").unwrap();
        scratch.publish(&target).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
