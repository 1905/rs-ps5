//! Turns a downloaded HLS stream (concatenated MPEG-TS segments, or fMP4 init + fragments)
//! into one regular `.mp4`.
//!
//! Order of attempts:
//! 1. System ffmpeg (`-c copy`), if installed; its result is validated before it is accepted.
//! 2. The Rust transport stream muxer or AVFoundation for fragmented MP4.
//!    Streams with HLS discontinuities still need ffmpeg.

use std::env::consts::EXE_SUFFIX;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use wait_timeout::ChildExt;

use super::{Scratch, mp4, permanent, ts};

/// ffmpeg is killed if it runs longer than this.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// ffprobe only reads stream headers.
const PROBE_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of each output stream of a child process is kept.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// How long to wait for a finished child's pipes to close.
const PIPE_GRACE: Duration = Duration::from_secs(5);

/// `PS5CAPTURES_FFMPEG=/path` overrides discovery.
const FFMPEG_VAR: &str = "PS5CAPTURES_FFMPEG";
/// `PS5CAPTURES_NO_FFMPEG=1` hides ffmpeg.
const NO_FFMPEG_VAR: &str = "PS5CAPTURES_NO_FFMPEG";
/// Checked before `PATH`, which is minimal for apps launched outside a shell.
const FFMPEG_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/ffmpeg",
    "/usr/local/bin/ffmpeg",
    "/opt/local/bin/ffmpeg",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Container {
    MpegTs,
    FragmentedMp4,
}

impl Container {
    /// MPEG-TS if the file starts with two sync bytes a packet apart, otherwise (f)MP4.
    pub(super) fn sniff(path: &Path) -> Self {
        if ts::is_transport_stream(path) {
            Self::MpegTs
        } else {
            Self::FragmentedMp4
        }
    }

    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::MpegTs => "ts",
            Self::FragmentedMp4 => "mp4",
        }
    }
}

/// The ffmpeg executable to use, if any: the `PS5CAPTURES_FFMPEG` override, a well-known
/// install location, or the first match on `PATH`. `PS5CAPTURES_NO_FFMPEG=1` disables it.
pub fn ffmpeg() -> Option<PathBuf> {
    find_ffmpeg(|name| std::env::var_os(name), FFMPEG_CANDIDATES)
}

fn find_ffmpeg(var: impl Fn(&str) -> Option<OsString>, well_known: &[&str]) -> Option<PathBuf> {
    if var(NO_FFMPEG_VAR).is_some_and(|value| value == "1") {
        return None;
    }
    if let Some(forced) = var(FFMPEG_VAR).map(PathBuf::from) {
        return is_executable(&forced).then_some(forced);
    }
    let name = format!("ffmpeg{EXE_SUFFIX}");
    let path = var("PATH").unwrap_or_default();
    let on_path = std::env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&name));
    well_known
        .iter()
        .map(|candidate| PathBuf::from(*candidate))
        .chain(on_path)
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && has_execute_permission(&meta))
}

#[cfg(unix)]
fn has_execute_permission(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_execute_permission(_: &fs::Metadata) -> bool {
    true
}

/// Remuxes `input` into an `.mp4` at `output` without re-encoding.
///
/// The result is written to a hidden temp file next to `output` and renamed into place
/// atomically; `input` is never modified or deleted. Set `discontinuous` when the stream
/// contains HLS discontinuities: only ffmpeg can convert those, and without ffmpeg the call
/// fails with [`Permanent`](super::Permanent).
pub fn remux(input: &Path, output: &Path, discontinuous: bool) -> Result<()> {
    to_mp4(input, Container::sniff(input), output, discontinuous)
}

pub(super) fn to_mp4(
    input: &Path,
    container: Container,
    output: &Path,
    discontinuous: bool,
) -> Result<()> {
    let encoder = ffmpeg()
        .map(|exe| move |tmp: &Path| run_ffmpeg(&exe, input, container, tmp, discontinuous));
    convert(output, discontinuous, encoder, |tmp| match container {
        Container::MpegTs => remux_ts(input, tmp),
        Container::FragmentedMp4 => crate::platform::remux(input, tmp),
    })
}

/// AVAssetExportSession cannot read transport streams. The Rust fallback consumes
/// only the local, already assembled clip. No network or encryption support is used.
fn remux_ts(input: &Path, output: &Path) -> Result<()> {
    use hls_transmux::{
        HlsInput, MemorySource, SourceLocation, TransmuxOptions, transmux_hls_to_mp4_async,
    };
    // MemorySource and the MP4 muxer retain copies. Preserve larger inputs on disk.
    anyhow::ensure!(
        input.metadata()?.len() <= 256 * 1024 * 1024,
        "Install ffmpeg for clips over 256 MiB"
    );
    let source = MemorySource::new()
        .text(
            "local.m3u8",
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nclip.ts\n#EXT-X-ENDLIST\n",
        )
        .segment("clip.ts", fs::read(input)?);
    let stream = HlsInput::custom(
        std::sync::Arc::new(source),
        SourceLocation::File("local.m3u8".into()),
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(transmux_hls_to_mp4_async(
            stream,
            output,
            TransmuxOptions::default(),
        ))?;
    mp4::validate(output)
}

/// Tries `ffmpeg` (validating what it wrote), then `native`. Each writes to a temp path, and
/// the first success is moved to `output` atomically.
fn convert(
    output: &Path,
    discontinuous: bool,
    ffmpeg: Option<impl FnOnce(&Path) -> Result<()>>,
    native: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    // Reserve a unique name, but let each attempt create the file itself: the native remuxer
    // requires a missing output, and ffmpeg should apply the default permissions.
    let (tmp, placeholder) = Scratch::create(output, "remux", "mp4")?;
    drop(placeholder);

    let mut errors: Vec<String> = Vec::new();
    let have_ffmpeg = ffmpeg.is_some();
    if let Some(ffmpeg) = ffmpeg {
        tmp.clear()?;
        let attempt = ffmpeg(tmp.path()).and_then(|()| mp4::validate(tmp.path()));
        match attempt {
            Ok(()) => return tmp.publish(output),
            Err(error) => errors.push(format!("ffmpeg: {error:#}")),
        }
    }

    if !discontinuous {
        tmp.clear()?;
        match native(tmp.path()) {
            Ok(()) => return tmp.publish(output),
            Err(error) => errors.push(format!("native: {error:#}")),
        }
    } else if have_ffmpeg {
        errors.push("native: cannot convert a stream with HLS discontinuities".to_owned());
    } else {
        return Err(permanent(
            "Remux failed: stream has HLS discontinuities; install ffmpeg to convert it",
        ));
    }
    bail!("Remux failed: {}", errors.join("; "))
}

fn run_ffmpeg(
    ffmpeg: &Path,
    input: &Path,
    container: Container,
    output: &Path,
    discontinuous: bool,
) -> Result<()> {
    let hevc = is_hevc(ffmpeg, input, container);
    run(
        ffmpeg,
        &ffmpeg_args(input, container, output, discontinuous, hevc),
        PROCESS_TIMEOUT,
    )?;
    Ok(())
}

fn ffmpeg_args(
    input: &Path,
    container: Container,
    output: &Path,
    discontinuous: bool,
    hevc: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    args.extend(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"].map(OsString::from));
    if discontinuous {
        args.extend(["-fflags", "+genpts+igndts"].map(OsString::from));
    }
    args.push(OsString::from("-i"));
    args.push(input.as_os_str().to_owned());
    args.extend(["-map", "0:v:0", "-map", "0:a?", "-c", "copy"].map(OsString::from));
    if container == Container::MpegTs {
        args.extend(["-bsf:a", "aac_adtstoasc"].map(OsString::from));
    }
    if hevc {
        // QuickTime only plays HEVC in MP4 when it is tagged hvc1.
        args.extend(["-tag:v", "hvc1"].map(OsString::from));
    }
    args.extend(["-movflags", "+faststart", "-f", "mp4"].map(OsString::from));
    args.push(output.as_os_str().to_owned());
    args
}

/// Whether the first video stream is HEVC, according to the ffprobe next to `ffmpeg`, or
/// else our own look at a transport stream's program map.
fn is_hevc(ffmpeg: &Path, input: &Path, container: Container) -> bool {
    let ffprobe = ffmpeg.with_file_name(format!("ffprobe{EXE_SUFFIX}"));
    if is_executable(&ffprobe) {
        let mut args: Vec<OsString> = [
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "default=nw=1:nk=1",
        ]
        .map(OsString::from)
        .to_vec();
        args.push(input.as_os_str().to_owned());
        let stdout = run(&ffprobe, &args, PROBE_TIMEOUT).unwrap_or_default();
        if let Some(codec) = stdout.lines().map(str::trim).find(|line| !line.is_empty()) {
            return codec == "hevc";
        }
    }
    container == Container::MpegTs && ts::video_codec(input) == Some(ts::VideoCodec::Hevc)
}

/// Runs a process to completion and returns its stdout, killing it after `timeout`.
/// A failure to start, a non-zero exit, and a timeout are all errors carrying stderr.
fn run(exe: &Path, args: &[OsString], timeout: Duration) -> Result<String> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {}", exe.display()))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let status = child.wait_timeout(timeout);
    if !matches!(status, Ok(Some(_))) {
        // Timed out, or the wait itself failed: never leave the process behind.
        let _ = child.kill();
        let _ = child.wait();
    }
    let stdout = collect(stdout);
    let stderr: String = collect(stderr).trim().chars().take(500).collect();

    match status.with_context(|| format!("cannot wait for {}", exe.display()))? {
        Some(status) if status.success() => Ok(stdout),
        Some(status) => bail!("{status}: {stderr}"),
        None => bail!("timed out after {}s. {stderr}", timeout.as_secs()),
    }
}

/// Reads a pipe to its end on a helper thread, so the child never blocks on a full pipe.
/// Only the first [`OUTPUT_LIMIT`] bytes are kept.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 8192];
        if let Some(mut pipe) = pipe {
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        let room = OUTPUT_LIMIT - kept.len();
                        kept.extend_from_slice(&buffer[..read.min(room)]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        let _ = sender.send(kept);
    });
    receiver
}

/// The drained output. A stray grandchild can hold a pipe open after the child is gone, so
/// this waits only briefly rather than for the pipe's end.
fn collect(output: mpsc::Receiver<Vec<u8>>) -> String {
    String::from_utf8_lossy(&output.recv_timeout(PIPE_GRACE).unwrap_or_default()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::super::Permanent;
    use super::super::mp4::fixtures;
    use super::*;

    type Attempt = fn(&Path) -> Result<()>;
    const NO_FFMPEG: Option<Attempt> = None;

    fn write_movie(tmp: &Path) -> Result<()> {
        assert!(
            !tmp.exists(),
            "each attempt must start from a missing output"
        );
        fs::write(tmp, fixtures::movie())?;
        Ok(())
    }

    fn write_garbage(tmp: &Path) -> Result<()> {
        fs::write(tmp, b"not an mp4")?;
        Ok(())
    }

    fn fail(_: &Path) -> Result<()> {
        bail!("boom")
    }

    fn write_then_fail(tmp: &Path) -> Result<()> {
        fs::write(tmp, b"partial")?;
        bail!("boom")
    }

    fn unused(_: &Path) -> Result<()> {
        unreachable!("this attempt must not run")
    }

    /// A directory holding an existing `clip.mp4` with the content `old`.
    fn destination() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("clip.mp4");
        fs::write(&dest, b"old").unwrap();
        (dir, dest)
    }

    fn file_count(dir: &tempfile::TempDir) -> usize {
        fs::read_dir(dir.path()).unwrap().count()
    }

    #[test]
    fn valid_ffmpeg_output_replaces_the_destination() {
        let (dir, dest) = destination();
        convert(&dest, false, Some(write_movie as Attempt), unused).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), fixtures::movie());
        assert_eq!(file_count(&dir), 1);
    }

    #[test]
    fn rejected_ffmpeg_output_falls_back_to_the_native_remuxer() {
        let (dir, dest) = destination();
        convert(&dest, false, Some(write_garbage as Attempt), write_movie).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), fixtures::movie());
        assert_eq!(file_count(&dir), 1);
    }

    #[test]
    fn native_remuxer_is_used_without_ffmpeg() {
        let (dir, dest) = destination();
        // The native remuxer validates its own output, so it is published as is.
        convert(&dest, false, NO_FFMPEG, |tmp: &Path| {
            assert!(
                !tmp.exists(),
                "the native remuxer requires a missing output"
            );
            fs::write(tmp, b"native")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"native");
        assert_eq!(file_count(&dir), 1);
    }

    #[test]
    fn failure_reports_every_attempt_and_keeps_the_destination() {
        let (dir, dest) = destination();
        let error = convert(&dest, false, Some(fail as Attempt), write_then_fail).unwrap_err();
        let message = error.to_string();
        assert!(
            message.starts_with("Remux failed: ffmpeg: boom; native: boom"),
            "{message}"
        );
        assert!(error.downcast_ref::<Permanent>().is_none());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert_eq!(file_count(&dir), 1);
    }

    #[test]
    fn discontinuous_streams_need_ffmpeg() {
        let (dir, dest) = destination();

        let missing = convert(&dest, true, NO_FFMPEG, unused).unwrap_err();
        let reason = &missing
            .downcast_ref::<Permanent>()
            .expect("a Permanent error")
            .0;
        assert!(reason.contains("install ffmpeg"), "{reason}");

        let failed = convert(&dest, true, Some(fail as Attempt), unused).unwrap_err();
        assert!(failed.downcast_ref::<Permanent>().is_none());
        assert!(failed.to_string().contains("ffmpeg: boom"), "{failed}");

        convert(&dest, true, Some(write_movie as Attempt), unused).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), fixtures::movie());
        assert_eq!(file_count(&dir), 1);
    }

    #[test]
    fn ffmpeg_arguments_follow_the_stream() {
        let args = |container, discontinuous, hevc| {
            ffmpeg_args(
                Path::new("in"),
                container,
                Path::new("out.mp4"),
                discontinuous,
                hevc,
            )
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
        };
        assert_eq!(
            args(Container::FragmentedMp4, false, false),
            "-nostdin -hide_banner -loglevel error -y -i in -map 0:v:0 -map 0:a? -c copy \
             -movflags +faststart -f mp4 out.mp4"
        );
        assert_eq!(
            args(Container::MpegTs, true, true),
            "-nostdin -hide_banner -loglevel error -y -fflags +genpts+igndts -i in \
             -map 0:v:0 -map 0:a? -c copy -bsf:a aac_adtstoasc -tag:v hvc1 \
             -movflags +faststart -f mp4 out.mp4"
        );
    }

    #[cfg(unix)]
    mod unix {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        use super::*;

        fn executable(path: &Path) -> PathBuf {
            fs::write(path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            path.to_owned()
        }

        fn find(vars: &[(&str, &Path)], well_known: &[&str]) -> Option<PathBuf> {
            let var = |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.as_os_str().to_owned())
            };
            find_ffmpeg(var, well_known)
        }

        #[test]
        fn ffmpeg_is_found_on_the_path_after_well_known_locations() {
            let dir = tempfile::tempdir().unwrap();
            let empty = dir.path().join("empty");
            let bin = dir.path().join("bin");
            let opt = dir.path().join("opt");
            for sub in [&empty, &bin, &opt] {
                fs::create_dir(sub).unwrap();
            }
            let on_path = executable(&bin.join("ffmpeg"));
            let path = std::env::join_paths([&empty, &bin]).unwrap();
            let vars = [("PATH", Path::new(&path))];

            assert_eq!(find(&vars, &[]).as_deref(), Some(on_path.as_path()));
            assert_eq!(find(&[("PATH", empty.as_path())], &[]), None);

            let well_known = executable(&opt.join("ffmpeg"));
            let found = find(&vars, &[well_known.to_str().unwrap()]);
            assert_eq!(found.as_deref(), Some(well_known.as_path()));
        }

        #[test]
        fn environment_overrides_ffmpeg_discovery() {
            let dir = tempfile::tempdir().unwrap();
            let found = executable(&dir.path().join("ffmpeg"));
            let forced = executable(&dir.path().join("custom-ffmpeg"));
            let plain = dir.path().join("not-executable");
            fs::write(&plain, b"").unwrap();
            let path = ("PATH", dir.path());

            assert_eq!(find(&[path], &[]).as_deref(), Some(found.as_path()));
            let overridden = find(&[path, (FFMPEG_VAR, forced.as_path())], &[]);
            assert_eq!(overridden.as_deref(), Some(forced.as_path()));
            // A bad override does not fall back to discovery.
            assert_eq!(find(&[path, (FFMPEG_VAR, plain.as_path())], &[]), None);
            assert_eq!(find(&[path, (NO_FFMPEG_VAR, Path::new("1"))], &[]), None);
        }

        fn sh(script: &str) -> Result<String> {
            sh_with_timeout(script, Duration::from_secs(30))
        }

        fn sh_with_timeout(script: &str, timeout: Duration) -> Result<String> {
            run(
                Path::new("/bin/sh"),
                &["-c", script].map(OsString::from),
                timeout,
            )
        }

        #[test]
        fn run_returns_stdout_and_reports_failures_with_stderr() {
            assert_eq!(sh("printf hello").unwrap(), "hello");

            let failure = sh("echo broken >&2; exit 3").unwrap_err().to_string();
            assert!(
                failure.contains("3") && failure.ends_with(": broken"),
                "{failure}"
            );

            assert!(
                run(
                    Path::new("/nonexistent/ffmpeg"),
                    &[],
                    Duration::from_secs(1)
                )
                .is_err()
            );
        }

        #[test]
        fn run_kills_a_process_that_outlives_its_timeout() {
            let started = Instant::now();
            let error =
                sh_with_timeout("echo stuck >&2; exec sleep 30", Duration::from_millis(300))
                    .unwrap_err()
                    .to_string();
            assert!(error.starts_with("timed out after 0s. stuck"), "{error}");
            assert!(started.elapsed() < Duration::from_secs(20));
        }

        #[test]
        fn run_caps_captured_output() {
            let output = sh("head -c 200000 /dev/zero | tr '\\0' x").unwrap();
            assert_eq!(output.len(), OUTPUT_LIMIT);
        }
    }
}
