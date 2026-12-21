use crate::thumbnail::{self, Key, Thumbnail};
use anyhow::Result;
use async_channel::Sender;
use ps5_captures::{Capture, SignedOut, Store, home, open};
use std::{
    cell::Cell,
    process::Command,
    sync::mpsc::{Receiver, RecvTimeoutError},
    thread,
    time::{Duration, SystemTime},
};

pub enum Request {
    #[cfg(target_os = "macos")]
    Login(String),
    LogoutFinished(bool),
    Sync(bool),
}
pub enum Event {
    Library(Vec<Capture>),
    Progress(String),
    Done(String, bool),
    Logout(Result<()>),
    SignedOut(String),
    Thumbnail(Key, Thumbnail),
    Message(String, bool),
}
#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Preview,
    Reveal,
    Copy,
    Folder,
}
impl Action {
    fn run(self, store: &Store, c: Option<&Capture>) -> Result<String> {
        if matches!(self, Self::Folder) {
            open(&store.media, false)?;
            return Ok(String::new());
        }
        let Some(c) = c else { return Ok(String::new()) };
        c.ensure_file()?;
        match self {
            Self::Preview if cfg!(target_os = "macos") => {
                let status = Command::new("/usr/bin/qlmanage")
                    .arg("-p")
                    .arg(&c.path)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()?;
                anyhow::ensure!(status.success(), "Could not preview file");
            }
            Self::Copy => {
                let dest = c.copy_to(&home()?.join("Downloads"), false)?;
                open(&dest, true)?;
                return Ok("Copied to Downloads".into());
            }
            Self::Reveal => open(&c.path, true)?,
            _ => open(&c.path, false)?,
        }
        Ok(String::new())
    }
    pub fn spawn(self, store: Store, c: Option<Capture>, events: Sender<Event>) {
        thread::spawn(move || {
            let event = match self.run(&store, c.as_ref()) {
                Ok(message) if message.is_empty() => return,
                Ok(message) => Event::Message(message, false),
                Err(e) => Event::Message(format!("{e:#}"), true),
            };
            let _ = events.send_blocking(event);
        });
    }
}
pub fn thumbnails(requests: async_channel::Receiver<Capture>, events: Sender<Event>) {
    for _ in 0..3 {
        let requests = requests.clone();
        let events = events.clone();
        thread::spawn(move || {
            while let Ok(c) = requests.recv_blocking() {
                let thumb = thumbnail::decode(&c);
                if events
                    .send_blocking(Event::Thumbnail((c.path, c.modified), thumb))
                    .is_err()
                {
                    break;
                }
            }
        });
    }
}

// Clear the session under its own lock, without waiting behind a slow network
// read or converter. The sync worker stays cancelled until it reaches the
// LogoutFinished message, which also precedes any subsequent login request.
pub fn logout(store: Store, requests: std::sync::mpsc::Sender<Request>, events: Sender<Event>) {
    store.cancel_sync();
    thread::spawn(move || {
        let result = store.sign_out();
        let _ = requests.send(Request::LogoutFinished(result.is_ok()));
        let _ = events.send_blocking(Event::Logout(result));
    });
}

pub fn library(store: Store, requests: Receiver<Request>, events: Sender<Event>) {
    thread::spawn(move || {
        let send = |event| {
            if !store.sync_cancelled() {
                let _ = events.send_blocking(event);
            }
        };
        let progress = |s| send(Event::Progress(s));
        let stamp = || store.meta().metadata().and_then(|m| m.modified()).ok();
        let modified = Cell::new(stamp());
        let load = || -> Result<bool> {
            // Sample before the read so a concurrent write is picked up by
            // the next poll. Our own refreshes don't invalidate the menu.
            modified.set(stamp());
            let entries = store.captures()?;
            let empty = entries.is_empty();
            send(Event::Library(entries));
            Ok(empty)
        };
        let sync = |force| -> Result<()> {
            progress("Syncing…".into());
            let result = store.sync(force, progress);
            load()?;
            let report = result?;
            if let Some((_, e)) = report.failed.first() {
                send(Event::Done(format!("{report} · {e}"), true))
            } else {
                send(Event::Done(report.to_string(), false))
            }
            Ok(())
        };
        let start = || -> Result<()> {
            let empty = load()?;
            let repaired = store.repair(progress)?;
            if repaired > 0 {
                load()?;
            }
            if empty {
                sync(false)?
            } else {
                send(Event::Done(String::new(), false));
            }
            Ok(())
        };
        let mut active = false;
        let next_sync = || SystemTime::now() + Duration::from_secs(3 * 3600);
        let mut deadline = next_sync();
        match store.session(true) {
            Ok(Some(s)) if s.active() => {
                active = true;
                if let Err(e) = start() {
                    if e.is::<SignedOut>() {
                        active = false;
                        send(Event::SignedOut(e.to_string()));
                    } else {
                        send(Event::Done(format!("{e:#}"), true))
                    }
                }
            }
            Ok(_) => send(Event::SignedOut(String::new())),
            Err(e) => send(Event::SignedOut(format!("{e:#}"))),
        }
        loop {
            let result = match requests.recv_timeout(Duration::from_secs(2)) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if !active => continue,
                Err(RecvTimeoutError::Timeout) if SystemTime::now() >= deadline => {
                    deadline = next_sync();
                    sync(false)
                }
                Err(RecvTimeoutError::Timeout) => {
                    if stamp() == modified.get() {
                        continue;
                    }
                    load().map(|_| ())
                }
                #[cfg(target_os = "macos")]
                Ok(Request::Login(cookie)) => store.sign_in(&cookie).and_then(|_| {
                    active = true;
                    deadline = next_sync();
                    start()
                }),
                Ok(Request::LogoutFinished(success)) => {
                    if success {
                        active = false;
                    }
                    store.resume_sync();
                    continue;
                }
                Ok(Request::Sync(force)) if active => sync(force),
                Ok(Request::Sync(_)) => Err(SignedOut.into()),
            };
            if let Err(e) = result {
                if e.is::<SignedOut>() || !active {
                    active = false;
                    send(Event::SignedOut(format!("{e:#}")));
                } else {
                    send(Event::Done(format!("{e:#}"), true))
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Event, Request, logout};
    use ps5_captures::Store;
    use std::{fs, sync::mpsc, time::Duration};

    #[test]
    fn logout_clears_session_even_when_the_sync_worker_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().into()).unwrap();
        let auth = dir.path().join("auth.json");
        fs::write(&auth, r#"{"version":1,"accessToken":"x","refreshToken":"y","expiresAt":"2099-01-01T00:00:00Z","refreshExpiresAt":"2099-02-01T00:00:00Z"}"#).unwrap();
        let (requests, queue) = mpsc::channel();
        let (events, rx) = async_channel::unbounded();
        logout(store.clone(), requests, events);
        assert!(store.sync_cancelled());
        // No library worker is consuming the command queue.
        assert!(matches!(
            queue.recv_timeout(Duration::from_secs(5)),
            Ok(Request::LogoutFinished(true))
        ));
        assert!(matches!(rx.recv_blocking(), Ok(Event::Logout(Ok(())))));
        assert!(!auth.exists());
        assert!(store.sync_cancelled());
    }
}
