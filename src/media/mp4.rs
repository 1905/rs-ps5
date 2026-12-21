//! Structural validation of a finished MP4: it must hold a video track and a real duration.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, ensure};

/// An fMP4 init segment can declare a zero duration. Still require well-formed
/// top-level boxes and a video track before retaining an unconverted clip.
pub(super) fn has_video(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    read_moov(&mut file, meta.len()).is_ok_and(|data| Movie::parse(&data).video_tracks > 0)
}

/// Accepts `path` only if it is a non-empty, regular (non-fragmented) MP4 whose movie header
/// declares a positive duration and which has at least one video track.
pub(super) fn validate(path: &Path) -> Result<()> {
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let len = file.metadata()?.len();
    ensure!(len > 0, "output is empty");
    let movie = Movie::parse(&read_moov(&mut file, len)?);
    ensure!(
        movie.video_tracks > 0 && movie.seconds > 0.0,
        "output not playable (videoTracks={}, duration={})",
        movie.video_tracks,
        movie.seconds
    );
    Ok(())
}

struct BoxHeader {
    kind: [u8; 4],
    /// Bytes taken by the header itself.
    len: u64,
    /// Total box size including the header; `None` means "to the end of the container".
    size: Option<u64>,
}

impl BoxHeader {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let (len, size) = match u32::from_be_bytes(array(bytes, 0)?) {
            0 => (8, None),
            1 => (16, Some(u64::from_be_bytes(array(bytes, 8)?))),
            size => (8, Some(u64::from(size))),
        };
        let kind = array(bytes, 4)?;
        size.is_none_or(|size| size >= len)
            .then_some(Self { kind, len, size })
    }
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at + N)?.try_into().ok()
}

/// Walks every top-level box of the file, checking that each one fits, and returns the
/// payload of `moov`.
fn read_moov(file: &mut File, len: u64) -> Result<Vec<u8>> {
    let mut moov = None;
    let mut offset = 0u64;
    while offset < len {
        file.seek(SeekFrom::Start(offset))?;
        let mut head = Vec::with_capacity(16);
        file.by_ref().take(16).read_to_end(&mut head)?;
        let header = BoxHeader::parse(&head)
            .with_context(|| format!("malformed MP4 box at byte {offset}"))?;
        let size = header.size.unwrap_or(len - offset);
        let end = offset
            .checked_add(size)
            .filter(|&end| end <= len)
            .with_context(|| format!("truncated MP4 box at byte {offset}"))?;
        if &header.kind == b"moov" && moov.is_none() {
            ensure!(size <= 64 * 1024 * 1024, "oversized movie header");
            let mut payload = vec![0u8; usize::try_from(size - header.len)?];
            file.seek(SeekFrom::Start(offset + header.len))?;
            file.read_exact(&mut payload)?;
            moov = Some(payload);
        }
        offset = end;
    }
    moov.context("output has no moov box")
}

/// The `(type, payload)` of each box laid end to end in `data`; stops at the first malformed one.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let header = BoxHeader::parse(data)?;
        let end = match header.size {
            Some(size) => usize::try_from(size).ok()?,
            None => data.len(),
        };
        let payload = data.get(header.len as usize..end)?;
        data = &data[end..];
        Some((header.kind, payload))
    })
}

struct Movie {
    video_tracks: usize,
    seconds: f64,
}

impl Movie {
    fn parse(moov: &[u8]) -> Self {
        let mut movie = Self {
            video_tracks: 0,
            seconds: 0.0,
        };
        for (kind, payload) in boxes(moov) {
            match &kind {
                b"mvhd" => movie.seconds = movie_seconds(payload).unwrap_or(0.0),
                b"trak" if is_video_track(payload) => movie.video_tracks += 1,
                _ => {}
            }
        }
        movie
    }
}

/// Duration from an `mvhd` payload; `None` when it is missing or marked as unknown.
fn movie_seconds(mvhd: &[u8]) -> Option<f64> {
    let (timescale, duration) = match *mvhd.first()? {
        0 => {
            let duration = u32::from_be_bytes(array(mvhd, 16)?);
            (
                u32::from_be_bytes(array(mvhd, 12)?),
                (duration != u32::MAX).then_some(u64::from(duration))?,
            )
        }
        1 => {
            let duration = u64::from_be_bytes(array(mvhd, 24)?);
            (
                u32::from_be_bytes(array(mvhd, 20)?),
                (duration != u64::MAX).then_some(duration)?,
            )
        }
        _ => return None,
    };
    (timescale > 0).then(|| duration as f64 / f64::from(timescale))
}

/// Whether a `trak` payload's media handler (`mdia/hdlr`) is `vide`.
fn is_video_track(trak: &[u8]) -> bool {
    boxes(trak)
        .filter(|(kind, _)| kind == b"mdia")
        .flat_map(|(_, mdia)| boxes(mdia))
        .any(|(kind, hdlr)| &kind == b"hdlr" && hdlr.get(8..12) == Some(&b"vide"[..]))
}

#[cfg(test)]
pub(super) mod fixtures {
    pub fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// A `moov` box with a version 0 movie header and one track of the given handler type.
    pub fn moov(handler: &[u8; 4], timescale: u32, duration: u32) -> Vec<u8> {
        let mut mvhd = vec![0u8; 12];
        mvhd.extend(timescale.to_be_bytes());
        mvhd.extend(duration.to_be_bytes());
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(handler);
        let trak = boxed(b"trak", &boxed(b"mdia", &boxed(b"hdlr", &hdlr)));
        boxed(b"moov", &[boxed(b"mvhd", &mvhd), trak].concat())
    }

    /// A minimal regular MP4: five seconds, one video track.
    pub fn movie() -> Vec<u8> {
        [
            boxed(b"ftyp", b"isom\0\0\0\0"),
            moov(b"vide", 1000, 5000),
            boxed(b"mdat", b"frames"),
        ]
        .concat()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::fixtures::{boxed, moov, movie};
    use super::*;

    fn check(bytes: &[u8]) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        validate(file.path())
    }

    fn rejection(bytes: &[u8]) -> String {
        check(bytes).unwrap_err().to_string()
    }

    #[test]
    fn accepts_a_regular_movie_with_video() {
        check(&movie()).unwrap();
    }

    #[test]
    fn finds_moov_behind_a_64_bit_box() {
        let mut mdat = 1u32.to_be_bytes().to_vec();
        mdat.extend_from_slice(b"mdat");
        mdat.extend(22u64.to_be_bytes());
        mdat.extend_from_slice(b"frames");
        check(&[boxed(b"ftyp", b"isom"), mdat, moov(b"vide", 600, 1)].concat()).unwrap();
    }

    #[test]
    fn reads_version_1_movie_headers() {
        let mut mvhd = vec![1u8, 0, 0, 0];
        mvhd.extend([0u8; 16]);
        mvhd.extend(90_000u32.to_be_bytes());
        mvhd.extend(450_000u64.to_be_bytes());
        assert_eq!(movie_seconds(&mvhd), Some(5.0));

        mvhd.truncate(24);
        mvhd.extend(u64::MAX.to_be_bytes());
        assert_eq!(movie_seconds(&mvhd), None);
    }

    #[test]
    fn rejects_files_that_would_not_play() {
        assert_eq!(rejection(b""), "output is empty");
        assert!(rejection(&moov(b"soun", 1000, 5000)).contains("videoTracks=0"));
        // A fragmented MP4 keeps its duration out of the movie header.
        assert!(rejection(&moov(b"vide", 1000, 0)).contains("duration=0"));
        assert!(rejection(&moov(b"vide", 0, 5000)).contains("duration=0"));
        assert!(rejection(&moov(b"vide", 1000, u32::MAX)).contains("duration=0"));
        assert!(rejection(&boxed(b"ftyp", b"isom")).contains("no moov"));
        assert!(rejection(b"garbage").contains("malformed"));

        let whole = movie();
        assert!(rejection(&whole[..whole.len() - 3]).contains("truncated"));
    }
}
