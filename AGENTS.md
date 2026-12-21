# PS5 Captures

## Capture requests

Use the `ps5-captures` skill at `~/.claude/skills/ps5-captures/SKILL.md` when the user asks to find, list, sync, copy or open PS5 screenshots or clips. Read the local library first. If a recent capture is missing, sync once and repeat the lookup.

## Rust CLI

From the project root, use `./build/rust/ps5ctl`. A bare `ps5ctl` may still resolve to the Swift build. Check `command -v ps5ctl` and `ps5ctl --version` before relying on it. The optional `./install-cli.sh` replaces the installed link.

| Task | Command |
| --- | --- |
| Check PSN sign-in | `rtk proxy ./build/rust/ps5ctl whoami --json` |
| List recent captures, newest first | `rtk proxy ./build/rust/ps5ctl list -n 20 --json` |
| Find the newest capture of either type | `rtk proxy ./build/rust/ps5ctl latest --json` |
| Find clips for a game | `rtk proxy ./build/rust/ps5ctl list --type video --game "Astro Bot" --json` |
| Get the latest screenshot path | `rtk proxy ./build/rust/ps5ctl path latest` |
| Copy the newest clip to Downloads | `rtk proxy ./build/rust/ps5ctl copy latest --type video` |
| Open a capture when the user asks to see it | `rtk proxy ./build/rust/ps5ctl open ID` |
| Download available captures from PSN | `rtk proxy ./build/rust/ps5ctl sync` |

- `list --json` and `latest --json` return arrays. An empty result is `[]`. Use the returned `id` and `path` directly. A clip awaiting conversion may still be a transport stream.
- `path`, `copy` and `open` default to the newest **screenshot**. Pass `--type video` for a clip or replace `latest` with a unique ID prefix or substring. IDs and `--game` match case-insensitively. `copy -o DIR` prints the destination and avoids overwriting existing files.
- Only `sync` fetches captures from PSN. Exit code 2 means some downloads failed. Report those failures. Use `sync --force-retry` to retry skipped or previously failed items.

## Library and sign-in

The app and CLI share `~/Library/Application Support/PS5Captures/`. Leave `meta.json` and `media/` under app control. Set `PS5CAPTURES_ROOT` to a disposable directory for tests.

Use `whoami --json` for session status. Never inspect, print, copy or edit `auth.json`, or ask for passwords, NPSSO cookies or tokens. If sign-in is missing, expired or damaged, direct the user to sign in through PS5 Captures. Opening the app once handles legacy Keychain migration. `auth-grant` is obsolete.
