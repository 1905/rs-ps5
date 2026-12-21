# PS5 Captures

A native macOS library for PlayStation 5 captures, written in Rust with GPUI. The app, background sync and CLI share one Rust library. A small Objective-C bridge provides WebKit sign-in, Keychain migration, file dragging and AVFoundation support.

## What it does

- **Always-on library.** Sync saves available captures locally. Downloaded files remain in the library after they expire from PSN. Your library lives in `~/Library/Application Support/PS5Captures/`.
- **Background sync.** The app refreshes every three hours while open. The optional LaunchAgent keeps syncing when the app is closed.
- **PlayStation account sign-in.** Sign in with PSN, including two-factor authentication. The app and CLI share an owner-only `auth.json` file. The app never stores your password.
- **Instant browsing.** Month-grouped grid, filters for screenshots and clips, game search, keyboard navigation, Quick Look, and full-resolution files one right-click away.
- **Clip conversion.** The app saves clips as MP4. If conversion fails, it keeps the complete transport stream or recognized fragmented MP4 for a later local retry.
- **CLI included.** Use `ps5ctl` to search, open, copy and sync captures.

## Download

Prebuilt macOS 14+ disk images are published on [GitHub Releases](https://github.com/1905/rs-ps5/releases):

- **Apple Silicon Macs (M1–M4):** `PS5Captures-<version>-arm64.dmg`
- **Intel Macs:** `PS5Captures-<version>-x86_64.dmg`

Open the DMG and drag `PS5Captures.app` to `Applications`. Because release builds are ad-hoc signed, right-click the app and choose **Open** on first launch (or run `xattr -dr com.apple.quarantine /Applications/PS5Captures.app`).

To put the bundled `ps5ctl` CLI on your `PATH`:

```sh
ln -sfn /Applications/PS5Captures.app/Contents/MacOS/ps5ctl /usr/local/bin/ps5ctl
```

## Build & run

Use a macOS 14+ builder with current Xcode command line tools and stable Rust. The app uses ffmpeg when available. Without it, Rust converts supported MPEG-TS clips up to 256 MiB and AVFoundation handles compatible fragmented MP4 files. Install ffmpeg for larger transport streams and clips with timestamp discontinuities.

```sh
./build.sh        # builds PS5Captures.app and ps5ctl
open build/rust/PS5Captures.app
./install-cli.sh  # puts ps5ctl on your PATH
./install-launchagent.sh  # background updater: syncs every 3h, even when closed
```

The build writes both executables under `build/rust`. To package prebuilt macOS executables, use `./build.sh --package /absolute/path/to/binaries`. Signing is ad hoc unless you set `PS5_SIGN_IDENTITY` or `PS5CTL_SIGN_IDENTITY`. The two installers are optional and replace their respective installed commands or agent.

## Gallery controls

Use ⌘F to search games, Return to leave search, arrows to select a capture, Space for Quick Look, and Return or double-click to open. Right-click for Finder and copy actions. ⌘R syncs and retries failed downloads. ⇧⌘O opens the library folder. Signing out cancels the app's sync and keeps your local files.

## The CLI

```sh
ps5ctl sync                # pull new captures into the local library
ps5ctl latest              # newest capture (any type)
ps5ctl latest --type video --game "Elden Ring"
ps5ctl list -n 20 --json   # machine-readable library
ps5ctl copy latest         # copy the newest screenshot to ~/Downloads, print the path
ps5ctl open psnafa96       # open a capture by id prefix or unique id substring
ps5ctl whoami              # account and session status
```

`--json` output is stable and scriptable; IDs match by unique prefix or substring.

## Verification

Run `cargo test --locked` for the shared library, CLI and desktop tests. Run `cargo test --locked --no-default-features` for the CLI and core without GPUI. Tests use disposable libraries. For manual checks set `PS5CAPTURES_ROOT` to an isolated directory. The macOS app only migrates legacy Keychain data into the default library. Set `PS5CAPTURES_FFMPEG` to an executable path to override ffmpeg discovery or `PS5CAPTURES_NO_FFMPEG=1` to disable it.

## Notes

- Requires macOS 14+.
- PlayStation, PS5 and PSN are trademarks of Sony Interactive Entertainment Inc. This is an independent client, not official Sony software.
