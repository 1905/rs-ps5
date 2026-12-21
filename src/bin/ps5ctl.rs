use anyhow::{Context, Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use ps5_captures::{Capture, Store, home, open, watchdog};
use serde_json::{Value, json};
use std::{env, path::PathBuf, process::ExitCode};

const HELP: &str = "PS5 Captures library CLI

Usage:
  ps5ctl sync [--force-retry]
  ps5ctl list|latest [-n N] [--game GAME] [--type screenshot|video] [--json]
  ps5ctl open|path|copy [ID|latest] [-o DIR] [--type TYPE] [--game GAME]
  ps5ctl whoami [--json]

ID matches a unique prefix or substring. File commands default to the newest screenshot.
Sign in through PS5 Captures. The CLI never prompts.";

#[derive(Default)]
struct Options {
    cmd: String,
    key: Option<String>,
    limit: Option<usize>,
    query: String,
    kind: Option<&'static str>,
    json: bool,
    force: bool,
    output: Option<String>,
}
impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opts = Self::default();
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "-h" | "--help" | "help" | "-V" | "--version" => {
                    opts.cmd = arg;
                    break;
                }
                "-n" | "--limit" => {
                    let n = value()?
                        .parse::<usize>()
                        .context("-n expects a positive integer")?;
                    ensure!(n > 0, "-n expects a positive integer");
                    opts.limit = Some(n)
                }
                "-g" | "--game" => opts.query = value()?,
                "-t" | "--type" => {
                    opts.kind = Some(match value()?.to_ascii_lowercase().as_str() {
                        "screenshot" | "screenshots" | "image" | "photo" | "jpg" => "screenshot",
                        "video" | "videos" | "clip" | "clips" | "mp4" => "video",
                        _ => bail!("--type must be screenshot or video"),
                    })
                }
                "-o" | "--out" | "--output" => opts.output = Some(value()?),
                "--json" => opts.json = true,
                "--force-retry" => opts.force = true,
                a if a.starts_with('-') => bail!("Unknown option {a}"),
                _ if opts.cmd.is_empty() => opts.cmd = arg,
                _ if opts.key.is_none() => opts.key = Some(arg),
                _ => bail!("Expected a single capture ID"),
            }
        }
        Ok(opts)
    }
    fn select<'a>(&self, entries: &'a [Capture]) -> Result<&'a Capture> {
        let key = self.key.as_deref().unwrap_or("latest").to_lowercase();
        if key == "latest" {
            return entries
                .iter()
                .find(|c| c.kind() == self.kind.unwrap_or("screenshot"))
                .context("No matching captures in library");
        }
        let mut matches: Vec<_> = entries
            .iter()
            .filter(|c| c.id.to_lowercase().starts_with(&key))
            .collect();
        if matches.is_empty() {
            matches = entries
                .iter()
                .filter(|c| c.id.to_lowercase().contains(&key))
                .collect();
        }
        match matches.as_slice() {
            [only] => Ok(*only),
            [] => bail!("No capture ID matches '{key}'"),
            many => bail!("'{key}' is ambiguous ({} matches)", many.len()),
        }
    }
}

fn object(c: &Capture) -> Value {
    json!({"id":c.id,"type":c.kind(),"game":c.field("sceTitleName"),"title":c.field("title"),
        "platform":c.field("scePlatform"),"date":c.field("uploadDate"),"resolution":c.field("resolution"),
        "fileSize":c.file_size(),"path":c.path})
}

fn whoami(store: &Store, json: bool) -> Result<u8> {
    let t = match store.session(false) {
        Ok(Some(t)) => t,
        Ok(None) => {
            println!(
                "{}",
                if json {
                    r#"{"signedIn":false}"#
                } else {
                    "Not signed in. Sign in once in the PS5 Captures app."
                }
            );
            return Ok(1);
        }
        Err(e) if json => {
            println!("{}", json!({"signedIn":false,"error":e.to_string()}));
            return Ok(1);
        }
        Err(e) => return Err(e),
    };
    if json {
        println!(
            "{}",
            json!({"signedIn":t.active(),"authFile":store.root.join("auth.json"),
            "accessTokenExpires":t.expires_at.to_rfc3339_opts(SecondsFormat::Secs,true),
            "refreshTokenExpires":t.refresh_expires_at.to_rfc3339_opts(SecondsFormat::Secs,true)})
        );
    } else {
        println!(
            "{}",
            if t.active() {
                "Signed in to PSN"
            } else {
                "Session expired. Sign in again in the app."
            }
        );
        for (kind, date) in [("Access", t.expires_at), ("Refresh", t.refresh_expires_at)] {
            println!(
                "{kind} token expires {date} ({} minutes from now)",
                (date - Utc::now()).num_minutes()
            );
        }
    }
    Ok(u8::from(!t.active()))
}

fn run() -> Result<u8> {
    let opts = Options::parse(env::args().skip(1))?;
    let cmd = opts.cmd.as_str();
    match cmd {
        "" | "-h" | "--help" | "help" => {
            println!("ps5ctl {} — {HELP}", env!("CARGO_PKG_VERSION"));
            return Ok(u8::from(cmd.is_empty()));
        }
        "-V" | "--version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        "sync" | "whoami" | "auth-grant" | "list" | "ls" | "latest" => {
            ensure!(opts.key.is_none(), "Unexpected capture ID")
        }
        "open" | "path" | "copy" | "cp" => {}
        _ => bail!("Unknown command '{cmd}' (see ps5ctl --help)"),
    }
    let store = Store::resolve()?;
    match cmd {
        "whoami" => return whoami(&store, opts.json),
        "auth-grant" => {
            println!("auth-grant is obsolete. The app and CLI share auth.json.");
            return Ok(0);
        }
        "sync" => {
            watchdog();
            let report = store.sync(opts.force, |_| {})?;
            for (name, error) in &report.failed {
                eprintln!("ps5ctl: failed: {name}: {error}")
            }
            println!("{report}");
            return Ok(if report.failed.is_empty() { 0 } else { 2 });
        }
        _ => {}
    }
    let mut list = store.captures()?;
    list.retain(|c| opts.kind.is_none_or(|k| c.kind() == k) && c.matches(&opts.query));
    match cmd {
        "list" | "ls" | "latest" => {
            list.truncate(
                opts.limit
                    .unwrap_or(if cmd == "latest" { 1 } else { usize::MAX }),
            );
            if opts.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list.iter().map(object).collect::<Vec<_>>())?
                );
            } else if list.is_empty() {
                println!("(no captures)");
                return Ok(u8::from(cmd == "latest"));
            } else {
                for c in list {
                    let date = c
                        .date
                        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_else(|| "????-??-?? ??:??".into());
                    println!(
                        "{}  {date}  {:10}  {:9}  {}",
                        c.id,
                        c.kind(),
                        c.field("resolution").unwrap_or("-"),
                        c.field("sceTitleName").unwrap_or("Unknown")
                    );
                }
            }
        }
        _ => {
            let c = opts.select(&list)?;
            c.ensure_file()?;
            let path = match cmd {
                "open" => {
                    open(&c.path, false)?;
                    c.path.clone()
                }
                "copy" | "cp" => {
                    let dir = match opts.output.as_deref().unwrap_or("~/Downloads") {
                        "~" => home()?,
                        s if s.starts_with("~/") => home()?.join(&s[2..]),
                        s => PathBuf::from(s),
                    };
                    c.copy_to(&std::path::absolute(dir)?, true)?
                }
                _ => c.path.clone(),
            };
            println!("{}", path.display());
        }
    }
    Ok(0)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("ps5ctl: {e:#}");
            ExitCode::FAILURE
        }
    }
}
