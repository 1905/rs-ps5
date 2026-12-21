# Changelog

## 2.0.0 — 2026-12-21

- Rewrote the gallery with GPUI and moved the app, background updater and `ps5ctl` to a shared Rust library.
- Retained library paths, version 1 session files, CLI JSON fields and launchd sync. No reimport is needed.
- Added virtualized gallery rows, bounded thumbnail loading and collision-safe exports. Repair backs up metadata and archives converted clips after saving.
- The macOS bundle and CLI now build under `build/rust`. Existing installations keep working until you run the installers.
- Added Rust conversion for supported MPEG-TS clips up to 256 MiB without ffmpeg. AVFoundation handles compatible fragmented MP4 files. Complete clips that need ffmpeg stay in the library for later conversion.
- Sign-out cancels sync even during conversion. Interrupted downloads are cleaned up under the sync lock. Network interruptions no longer put individual captures on a 24-hour delay.
- Preserved whole-second session timestamps for older clients and existing CDN query parameters. Damaged retry history is backed up and rebuilt.
- Restored macOS edit shortcuts during sign-in, added composed text input to search and kept the selected capture's menu open during background refreshes.
- Fixed an Apple Silicon cross-compilation crash in the macOS Objective-C bridge (`AArch64CollectLOH` miscompilation with Clang 14 + LLD), deduplicated modal/empty-state button IDs, clamped tile and menu layout bounds, and hardened native Keychain/preview/remux cleanup and nil checks.
- Added tests for authentication, local library compatibility, CLI behavior, sync retries, HLS and MP4 conversion.

## 1.2 — 2026-12-21

### Changed
- Shared sign-in: the app, its background `--sync` and `ps5ctl` use one session file, `auth.json` in the library folder (owner-only `0600`, atomic writes). A token refresh by any of them is seen by the others. Rebuilt or re-signed binaries keep working; no Keychain "Always Allow" is needed.
- The existing Keychain sign-in is moved to `auth.json` once (the app may ask for Keychain access the first time; the background sync and `ps5ctl` never prompt). The Keychain item is kept as a rollback copy and no longer used.
- Refreshes are serialized across processes (`.auth.lock`); a process that waited uses the tokens the other one already refreshed.
- A damaged `auth.json` is moved aside (`auth.json.corrupt-*`) and reported as "not signed in"; it is never overwritten.
- `ps5ctl auth-grant` is obsolete and does nothing. `ps5ctl whoami --json` reports `authFile` instead of `keychainAccess`.
- Version numbers now match this changelog (app 1.2, `ps5ctl` 1.2.0).

### Fixed
- A token refresh keeps the known refresh-token expiry (and the refresh token itself) when PSN's response omits them, instead of assuming a new 60-day lifetime.
- README: `ps5ctl open` matches capture IDs, not dates; `copy latest` copies the newest screenshot.

## 1.1 — 2026-12-21

### Fixed
- Library repair: entries whose file is missing, empty or still a raw `.ts` are reconciled by capture id at every sync (and when the app opens). `.ts` clips are converted to `.mp4`; the originals move to `originals/` and are never deleted. `meta.json` is backed up before a repair.
- All file lookups (open, Quick Look, drag, thumbnails, durations) use the stored file name; empty files no longer count as present.
- Media URLs are signed once. New downloads record the file actually written.
- Failed downloads are reported ("Synced N, M failed") and retried after 24 h; permanent failures (encrypted or empty streams) are not retried until you press Sync now.
- Sync is serialized across the app and the background updater (`.sync.lock`); the app has one window and one auto-sync loop.
- An expired or revoked session returns to the sign-in screen.
- The background `--sync` can no longer hang: it never shows a Keychain dialog, network and ffmpeg have timeouts, and a 45-minute watchdog applies.
- A damaged `meta.json` is kept and copied aside instead of being overwritten.
- The open window picks up captures added by the background sync.
- Thumbnail, remux and process work no longer blocks the shared thread pool; short clips get thumbnails; tiles refresh when their file changes.
- Without ffmpeg, fMP4 clips convert again; ffmpeg is also found in MacPorts and on `PATH`.
- Smaller fixes: HLS parsing (CRLF, best variant, byte ranges, discontinuities), Keychain writes, sign-in error messages, lenient gallery decoding, keyboard navigation, empty-state wording, "Copy to Downloads".

### Notes
- (Superseded in 1.2 by the shared `auth.json`.) Each rebuild with ad-hoc signing changed the app's identity, so the background sync needed Keychain access approved again.
- Test switches: `PS5CAPTURES_ROOT`, `PS5CAPTURES_NO_FFMPEG=1`, `PS5CAPTURES_FFMPEG`, `--force-retry`.
