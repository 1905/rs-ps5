//! HLS download: resolve the playlist, concatenate its segments, then remux the result to MP4.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use url::Url;

use super::remux::{self, Container};
use super::{Scratch, permanent};

/// Downloads the HLS stream at `playlist` into a single `.mp4` at `dest`.
///
/// `fetch(url, range)` returns the body of `url`; `range`, when present, is the value for an
/// HTTP `Range` header (`bytes=a-b`). Its errors are returned unchanged, so callers can
/// downcast them, and returning an error is also how a download is cancelled. Problems with
/// the stream itself (encryption, unsupported or invalid playlists) are reported as
/// [`Permanent`](super::Permanent).
///
/// `dest` is only touched once the finished file is ready, and then replaced atomically.
pub fn download_hls(
    playlist: &Url,
    dest: &Path,
    fetch: impl FnMut(&Url, Option<&str>) -> Result<Vec<u8>>,
) -> Result<PathBuf> {
    download(playlist, dest, fetch, |input, container, discontinuous| {
        remux::to_mp4(input, container, dest, discontinuous)
    })
}

fn download(
    playlist: &Url,
    dest: &Path,
    mut fetch: impl FnMut(&Url, Option<&str>) -> Result<Vec<u8>>,
    finish: impl FnOnce(&Path, Container, bool) -> Result<()>,
) -> Result<PathBuf> {
    let master = text(fetch(playlist, None)?)?;
    let media = match best_variant(playlist, &master)? {
        Some(variant) if variant != *playlist => {
            MediaPlaylist::parse(&variant, &text(fetch(&variant, None)?)?)?
        }
        _ => MediaPlaylist::parse(playlist, &master)?,
    };

    // Concatenate (init +) segments into a hidden file next to the destination.
    let (mut part, mut file) = Scratch::create(dest, "download", "part")?;
    for item in media.init.iter().chain(&media.segments) {
        let bytes = fetch(&item.url, item.range.as_deref())?;
        file.write_all(&bytes)
            .with_context(|| format!("cannot write {}", part.path().display()))?;
    }
    file.sync_all()?;
    drop(file);

    // Sniff the real container and give the file a matching extension, which native
    // remuxers rely on.
    let container = match media.init {
        Some(_) => Container::FragmentedMp4,
        None => Container::sniff(part.path()),
    };
    part.retype(container.extension())?;

    match finish(part.path(), container, media.discontinuous) {
        Ok(()) => Ok(dest.to_owned()),
        Err(error) => {
            // A complete transport stream or fragmented MP4 may outlive the
            // cloud copy. A later sync can convert it without downloading again.
            if container == Container::FragmentedMp4 && !super::mp4::has_video(part.path()) {
                return Err(error);
            }
            let extension = match (container, media.discontinuous) {
                (Container::MpegTs, false) => "ts",
                (Container::MpegTs, true) => "discontinuous.ts",
                (Container::FragmentedMp4, false) => "fragmented.mp4",
                (Container::FragmentedMp4, true) => "discontinuous.mp4",
            };
            let raw = dest.with_extension(extension);
            std::fs::hard_link(part.path(), &raw).context("Could not preserve unconverted clip")?;
            eprintln!("Kept {} for later conversion ({error:#})", raw.display());
            Ok(raw)
        }
    }
}

/// A resource to fetch, optionally limited to an HTTP `Range` header value.
#[derive(Debug, PartialEq)]
struct Part {
    url: Url,
    range: Option<String>,
}

#[derive(Debug)]
struct MediaPlaylist {
    init: Option<Part>,
    segments: Vec<Part>,
    /// A discontinuity separates two segments, so timestamps restart mid-stream.
    discontinuous: bool,
}

impl MediaPlaylist {
    fn parse(base: &Url, text: &str) -> Result<Self> {
        let mut playlist = Self {
            init: None,
            segments: Vec::new(),
            discontinuous: false,
        };
        let mut pending_range = None;
        let mut next_offset = 0;
        for line in playlist_lines(text) {
            if line.starts_with("#EXT-X-KEY") {
                if let Some(method) = attr(line, "METHOD").filter(|method| *method != "NONE") {
                    return Err(permanent(format!("HLS stream is encrypted ({method})")));
                }
            } else if line.starts_with("#EXT-X-MAP") {
                if let Some(uri) = attr(line, "URI") {
                    if playlist.init.is_some() {
                        return Err(permanent(
                            "HLS with multiple init segments is not supported",
                        ));
                    }
                    let range = attr(line, "BYTERANGE")
                        .map(|spec| byte_range(spec, &mut 0))
                        .transpose()?;
                    playlist.init = Some(Part {
                        url: resolve(base, uri)?,
                        range,
                    });
                }
            } else if let Some(spec) = line.strip_prefix("#EXT-X-BYTERANGE:") {
                pending_range = Some(byte_range(spec, &mut next_offset)?);
            } else if line.starts_with("#EXT-X-DISCONTINUITY")
                && !line.starts_with("#EXT-X-DISCONTINUITY-SEQUENCE")
            {
                playlist.discontinuous |= !playlist.segments.is_empty();
            } else if !line.starts_with('#') {
                playlist.segments.push(Part {
                    url: resolve(base, line)?,
                    range: pending_range.take(),
                });
            }
        }
        if playlist.segments.is_empty() {
            return Err(permanent("HLS playlist has no segments"));
        }
        Ok(playlist)
    }
}

/// The highest-bandwidth (then highest-resolution) variant, if `text` is a master playlist.
fn best_variant(base: &Url, text: &str) -> Result<Option<Url>> {
    let lines: Vec<&str> = playlist_lines(text).collect();
    let mut best: Option<((u64, u64), &str)> = None;
    for pair in lines.windows(2) {
        let (tag, uri) = (pair[0], pair[1]);
        if !tag.starts_with("#EXT-X-STREAM-INF") || uri.starts_with('#') {
            continue;
        }
        let bandwidth = attr(tag, "BANDWIDTH")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let pixels = attr(tag, "RESOLUTION").and_then(pixels).unwrap_or(0);
        if best.is_none_or(|(rank, _)| (bandwidth, pixels) > rank) {
            best = Some(((bandwidth, pixels), uri));
        }
    }
    best.map(|(_, uri)| resolve(base, uri)).transpose()
}

/// `1920x1080` -> 2073600.
fn pixels(resolution: &str) -> Option<u64> {
    let (width, height) = resolution.split_once(['x', 'X'])?;
    width
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(height.trim().parse().ok()?)
}

/// The value of `key` in a tag's `KEY=value,KEY="quoted, value"` attribute list.
fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = line.split_once(':')?.1;
    while let Some((name, tail)) = rest.split_once('=') {
        let (value, tail) = match tail.strip_prefix('"') {
            Some(quoted) => {
                let (value, tail) = quoted.split_once('"').unwrap_or((quoted, ""));
                (value, tail.split_once(',').map_or("", |(_, tail)| tail))
            }
            None => {
                let (value, tail) = tail.split_once(',').unwrap_or((tail, ""));
                (value.trim(), tail)
            }
        };
        // Tolerate a stray valueless attribute in front of this one.
        if name.rsplit(',').next().unwrap_or(name).trim() == key {
            return Some(value);
        }
        rest = tail;
    }
    None
}

/// `length[@offset]` -> an HTTP `Range` value. The offset defaults to `next`, the end of the
/// previous range, which is advanced past this one.
fn byte_range(spec: &str, next: &mut u64) -> Result<String> {
    let invalid = || permanent(format!("invalid HLS byte range \"{spec}\""));
    let (length, offset) = match spec.split_once('@') {
        Some((length, offset)) => (length, Some(offset)),
        None => (spec, None),
    };
    let length = length
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&length| length > 0)
        .ok_or_else(invalid)?;
    let offset = match offset {
        Some(offset) => offset.trim().parse::<u64>().map_err(|_| invalid())?,
        None => *next,
    };
    let end = offset.checked_add(length).ok_or_else(invalid)?;
    *next = end;
    Ok(format!("bytes={offset}-{}", end - 1))
}

fn resolve(base: &Url, link: &str) -> Result<Url> {
    base.join(link)
        .map_err(|error| permanent(format!("invalid URI \"{link}\" in HLS playlist: {error}")))
}

fn text(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| permanent("HLS playlist is not valid UTF-8"))
}

/// Trimmed, non-empty lines.
fn playlist_lines(text: &str) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}')
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::Permanent;
    use super::*;

    const MASTER: &str = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360\n\
        low/index.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=50,BANDWIDTH=900,CODECS=\"avc1.64002a,mp4a.40.2\",RESOLUTION=1920x1080\n\
        high/index.m3u8\n";

    const FMP4_MEDIA: &str = "#EXTM3U\n\
        #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"4@0\"\n\
        #EXT-X-BYTERANGE:3@4\n\
        media.mp4\n\
        #EXT-X-DISCONTINUITY\n\
        #EXT-X-BYTERANGE:3\n\
        media.mp4\n\
        #EXT-X-ENDLIST\n";

    #[derive(Debug, thiserror::Error)]
    #[error("http {0}")]
    struct Http(u16);

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn part(link: &str, range: Option<&str>) -> Part {
        Part {
            url: url(link),
            range: range.map(str::to_owned),
        }
    }

    fn permanent_message<T: std::fmt::Debug>(result: Result<T>) -> String {
        result
            .unwrap_err()
            .downcast::<Permanent>()
            .expect("a Permanent error")
            .0
    }

    #[test]
    fn attr_reads_quoted_and_bare_values_by_exact_name() {
        let line = "#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=5,BANDWIDTH=9,CODECS=\"avc1,mp4a\",RESOLUTION=1280x720";
        assert_eq!(attr(line, "BANDWIDTH"), Some("9"));
        assert_eq!(attr(line, "AVERAGE-BANDWIDTH"), Some("5"));
        assert_eq!(attr(line, "CODECS"), Some("avc1,mp4a"));
        assert_eq!(attr(line, "RESOLUTION"), Some("1280x720"));
        assert_eq!(attr(line, "FRAME-RATE"), None);
        assert_eq!(
            attr(
                "#EXT-X-MAP:URI=\"init.mp4?a=b,c\",BYTERANGE=\"4@0\"",
                "BYTERANGE"
            ),
            Some("4@0")
        );
        assert_eq!(attr("#EXT-X-ENDLIST", "URI"), None);
    }

    #[test]
    fn byte_ranges_default_to_the_end_of_the_previous_range() {
        let mut next = 0;
        assert_eq!(byte_range("100@50", &mut next).unwrap(), "bytes=50-149");
        assert_eq!(byte_range("25", &mut next).unwrap(), "bytes=150-174");
        assert_eq!(next, 175);
        for spec in ["0", "", "x@1", "5@y", "-3"] {
            assert!(
                permanent_message(byte_range(spec, &mut next)).contains("byte range"),
                "{spec}"
            );
        }
        assert_eq!(next, 175);
    }

    #[test]
    fn best_variant_prefers_bandwidth_then_resolution() {
        let base = url("https://cdn.example/v/master.m3u8?token=1");
        assert_eq!(
            best_variant(&base, MASTER).unwrap(),
            Some(url("https://cdn.example/v/high/index.m3u8"))
        );

        let tied = "#EXT-X-STREAM-INF:BANDWIDTH=5,RESOLUTION=640x360\na.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5,RESOLUTION=1280X720\nb.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5,RESOLUTION=1280x720\nc.m3u8\n";
        assert_eq!(
            best_variant(&base, tied).unwrap(),
            Some(url("https://cdn.example/v/b.m3u8"))
        );

        assert_eq!(
            best_variant(&base, "#EXTM3U\n#EXTINF:4,\na.ts\n").unwrap(),
            None
        );
    }

    #[test]
    fn media_playlist_collects_segments_and_ranges() {
        let base = url("https://cdn.example/v/index.m3u8?token=1");
        let text = "\u{feff}#EXTM3U\r\n\
            #EXT-X-DISCONTINUITY-SEQUENCE:3\r\n\
            #EXT-X-KEY:METHOD=NONE\r\n\
            #EXT-X-DISCONTINUITY\r\n\
            #EXTINF:4.0,\r\n\
            a.ts\r\n\
            #EXT-X-BYTERANGE:10@5\r\n\
            b.ts\r\n\
            #EXT-X-BYTERANGE:10\r\n\
            b.ts\r\n\
            \r\n\
            /other/c.ts?x=1\r\n\
            #EXT-X-ENDLIST\r\n";
        let playlist = MediaPlaylist::parse(&base, text).unwrap();
        assert_eq!(playlist.init, None);
        assert_eq!(
            playlist.segments,
            [
                part("https://cdn.example/v/a.ts", None),
                part("https://cdn.example/v/b.ts", Some("bytes=5-14")),
                part("https://cdn.example/v/b.ts", Some("bytes=15-24")),
                part("https://cdn.example/other/c.ts?x=1", None),
            ]
        );
        // A discontinuity before the first segment does not split the stream.
        assert!(!playlist.discontinuous);
    }

    #[test]
    fn media_playlist_reads_the_init_segment_and_discontinuities() {
        let base = url("https://cdn.example/v/high/index.m3u8");
        let playlist = MediaPlaylist::parse(&base, FMP4_MEDIA).unwrap();
        assert_eq!(
            playlist.init,
            Some(part(
                "https://cdn.example/v/high/init.mp4",
                Some("bytes=0-3")
            ))
        );
        assert_eq!(playlist.segments.len(), 2);
        assert!(playlist.discontinuous);
    }

    #[test]
    fn unusable_playlists_are_permanent_errors() {
        let base = url("https://cdn.example/index.m3u8");
        let parse = |text: &str| permanent_message(MediaPlaylist::parse(&base, text));

        let encrypted = parse("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\na.ts\n");
        assert!(encrypted.contains("encrypted (AES-128)"), "{encrypted}");

        let maps = parse("#EXT-X-MAP:URI=\"a.mp4\"\ns1.m4s\n#EXT-X-MAP:URI=\"b.mp4\"\ns2.m4s\n");
        assert!(maps.contains("multiple init segments"), "{maps}");

        assert!(parse("#EXTM3U\n#EXT-X-ENDLIST\n").contains("no segments"));
        assert!(parse("#EXT-X-BYTERANGE:0@0\na.ts\n").contains("byte range"));
        assert!(permanent_message(text(vec![0xFF, 0xFE])).contains("UTF-8"));
    }

    #[test]
    fn downloads_the_best_variant_in_order_and_hands_it_to_the_remuxer() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("clip.mp4");
        let mut seen = None;

        download(
            &url("https://cdn.example/v/master.m3u8"),
            &dest,
            |url, range| {
                Ok(match (url.path(), range) {
                    ("/v/master.m3u8", None) => MASTER.as_bytes().to_vec(),
                    ("/v/high/index.m3u8", None) => FMP4_MEDIA.as_bytes().to_vec(),
                    ("/v/high/init.mp4", Some("bytes=0-3")) => b"INIT".to_vec(),
                    ("/v/high/media.mp4", Some("bytes=4-6")) => b"one".to_vec(),
                    ("/v/high/media.mp4", Some("bytes=7-9")) => b"two".to_vec(),
                    other => panic!("unexpected request {other:?}"),
                })
            },
            |input, container, discontinuous| {
                assert_eq!(input.parent(), Some(dir.path()));
                let extension = input
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_owned);
                seen = Some((fs::read(input)?, extension, container, discontinuous));
                Ok(())
            },
        )
        .unwrap();

        let (bytes, extension, container, discontinuous) = seen.unwrap();
        assert_eq!(bytes, b"INITonetwo");
        assert_eq!(extension.as_deref(), Some("mp4"));
        assert_eq!(container, Container::FragmentedMp4);
        assert!(discontinuous);
        // The intermediate is gone, and this fake remuxer never created the destination.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn transport_streams_are_recognised_from_the_downloaded_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut packet = vec![0u8; 188];
        packet[0] = 0x47;
        let mut seen = None;

        download(
            &url("https://cdn.example/index.m3u8"),
            &dir.path().join("clip.mp4"),
            |url, _| {
                Ok(match url.path() {
                    "/index.m3u8" => b"#EXTM3U\n#EXTINF:4,\na.ts\n#EXTINF:4,\nb.ts\n".to_vec(),
                    _ => packet.clone(),
                })
            },
            |input, container, discontinuous| {
                let extension = input
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_owned);
                seen = Some((fs::read(input)?.len(), extension, container, discontinuous));
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(
            seen,
            Some((376, Some("ts".to_owned()), Container::MpegTs, false))
        );
    }

    #[test]
    fn failed_conversion_preserves_complete_sources_and_discontinuities() {
        use crate::media::{discontinuous, mp4::fixtures::movie, pending};
        for (ext, bytes, gap) in [
            ("ts", vec![0x47; 188 * 2], false),
            ("discontinuous.ts", vec![0x47; 188 * 2], true),
            ("fragmented.mp4", movie(), false),
            ("discontinuous.mp4", movie(), true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let dest = dir.path().join("clip.mp4");
            let path = download(
                &url("https://cdn.example/index.m3u8"),
                &dest,
                |url, _| {
                    Ok(match url.path() {
                        "/index.m3u8" if gap => b"#EXTM3U\na\n#EXT-X-DISCONTINUITY\nb\n".to_vec(),
                        "/index.m3u8" => b"#EXTM3U\na\nb\n".to_vec(),
                        "/a" => bytes[..bytes.len() / 2].to_vec(),
                        _ => bytes[bytes.len() / 2..].to_vec(),
                    })
                },
                |_, _, _| anyhow::bail!("converter unavailable"),
            )
            .unwrap();
            assert_eq!(path, dest.with_extension(ext));
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(pending(&path));
            assert_eq!(discontinuous(&path), gap);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn fetch_errors_propagate_unchanged_and_leave_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let error = download(
            &url("https://cdn.example/index.m3u8"),
            &dir.path().join("clip.mp4"),
            |url, _| match url.path() {
                "/index.m3u8" => Ok(b"#EXTM3U\na.ts\nb.ts\n".to_vec()),
                "/a.ts" => Ok(b"data".to_vec()),
                _ => Err(Http(403).into()),
            },
            |_, _, _| -> Result<()> { unreachable!("nothing to remux") },
        )
        .unwrap_err();

        assert_eq!(error.downcast_ref::<Http>().map(|http| http.0), Some(403));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
