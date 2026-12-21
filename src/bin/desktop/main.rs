mod grid;
mod input;
mod thumbnail;
mod view;
mod worker;

use gpui::{prelude::*, *};
use grid::Grid;
use ps5_captures::{Capture, SignedOut, Store, watchdog};
use std::{
    collections::HashSet,
    env,
    process::ExitCode,
    sync::{Arc, mpsc},
};
use thumbnail::{Key, Thumbnail};
use worker::{Action, Event, Request};

fn main() -> ExitCode {
    let store = match Store::resolve() {
        Ok(store) => store,
        Err(e) => {
            eprintln!("{e:#}");
            return ExitCode::FAILURE;
        }
    };
    if env::args().any(|a| a == "--sync") {
        watchdog();
        return match store.sync(env::args().any(|a| a == "--force-retry"), |s| {
            println!("{s}")
        }) {
            Ok(report) => {
                for (title, error) in &report.failed {
                    eprintln!("Failed to download {title}: {error}")
                }
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Sync failed: {e:#}");
                ExitCode::from(if e.is::<SignedOut>() { 2 } else { 1 })
            }
        };
    }
    Application::new().run(move |cx: &mut App| {
        input::install_menus(cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1140.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(620.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("PS5 Captures".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| Desktop::new(store, window, cx)),
        )
        .expect("Cannot open PS5 Captures");
        cx.activate(true);
    });
    ExitCode::SUCCESS
}

#[derive(PartialEq)]
enum Mode {
    Loading,
    Login,
    Ready,
}

struct Desktop {
    store: Store,
    focus: FocusHandle,
    mode: Mode,
    captures: Vec<Capture>,
    grid: Grid,
    list: ListState,
    search: bool,
    edit: input::Edit,
    menu: Option<Point<Pixels>>,
    confirm: bool,
    drag: Option<Point<Pixels>>,
    busy: bool,
    signing_out: bool,
    fault: bool,
    status: String,
    requests: mpsc::Sender<Request>,
    events: async_channel::Sender<Event>,
    thumbnails: async_channel::Sender<Capture>,
    pending: HashSet<Key>,
    cache: lru::LruCache<Key, Thumbnail>,
    icon: Arc<RenderImage>,
}

impl Desktop {
    fn new(store: Store, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let (events, rx) = async_channel::unbounded();
        let (requests, work) = mpsc::channel();
        let (thumbnails, images) = async_channel::bounded(32);
        worker::thumbnails(images, events.clone());
        worker::library(store.clone(), work, events.clone());
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update(cx, |app, cx| {
                        app.receive(event, cx);
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let icon = thumbnail::render(
            image::load_from_memory(include_bytes!(
                "../../../Resources/AppIcon.iconset/icon_128x128.png"
            ))
            .unwrap(),
        );
        Self {
            store,
            focus,
            mode: Mode::Loading,
            captures: vec![],
            grid: Grid::default(),
            list: ListState::new(0, ListAlignment::Top, px(360.)),
            search: false,
            edit: input::Edit::default(),
            menu: None,
            confirm: false,
            drag: None,
            busy: true,
            signing_out: false,
            fault: false,
            status: String::new(),
            requests,
            events,
            thumbnails,
            pending: HashSet::new(),
            cache: lru::LruCache::new(128.try_into().unwrap()),
            icon,
        }
    }
    fn receive(&mut self, event: Event, cx: &mut Context<Self>) {
        // A cancelled sync may already have queued messages ahead of Logout.
        if self.signing_out && !matches!(event, Event::Logout(_) | Event::Thumbnail(..)) {
            return;
        }
        match event {
            Event::Library(entries) => {
                let id = self.selected().map(|c| &c.id);
                self.grid.selected = id.and_then(|id| entries.iter().position(|c| &c.id == id));
                self.captures = entries;
                self.mode = Mode::Ready;
                self.regroup(true);
            }
            Event::Progress(s) => {
                self.busy = true;
                self.fault = false;
                self.status = s
            }
            Event::Done(s, fault) => {
                self.busy = false;
                self.fault = fault;
                self.status = s;
                // Only an authenticated worker emits Done, including when
                // the first library read failed after a successful login.
                self.mode = Mode::Ready;
            }
            Event::Logout(result) => {
                self.signing_out = false;
                let event = match result {
                    Ok(()) => Event::SignedOut(String::new()),
                    Err(e) => Event::Done(format!("Sign out failed: {e:#}"), true),
                };
                self.receive(event, cx);
            }
            Event::SignedOut(s) => {
                self.busy = false;
                self.fault = !s.is_empty();
                self.status = s;
                self.mode = Mode::Login;
                self.captures.clear();
                self.grid = Grid::default();
                self.list.reset(0);
                self.confirm = false;
                self.menu = None;
                self.search = false;
                self.edit = input::Edit::default();
                self.drag = None;
                while let Some((_, thumb)) = self.cache.pop_lru() {
                    if let Some(pixels) = thumb.pixels {
                        cx.drop_image(pixels, None)
                    }
                }
            }
            Event::Thumbnail(key, thumb) => {
                self.pending.remove(&key);
                if self.mode == Mode::Ready
                    && let Some((_, old)) = self.cache.push(key, thumb)
                    && let Some(pixels) = old.pixels
                {
                    cx.drop_image(pixels, None)
                }
            }
            Event::Message(s, fault) => {
                self.status = s;
                self.fault = fault
            }
        }
    }
    fn selected(&self) -> Option<&Capture> {
        self.captures.get(self.grid.selected?)
    }
    fn regroup(&mut self, preserve: bool) {
        let offset = self.list.logical_scroll_top();
        self.grid.regroup(&self.captures);
        self.list.reset(self.grid.rows.len());
        if preserve && offset.item_ix < self.grid.rows.len() {
            self.list.scroll_to(offset)
        }
        if !preserve || self.grid.selected.is_none() {
            self.menu = None;
        }
    }
    fn logout(&mut self) {
        self.confirm = false;
        if self.signing_out {
            return;
        }
        self.signing_out = true;
        self.busy = true;
        self.fault = false;
        self.status = "Signing out…".into();
        worker::logout(
            self.store.clone(),
            self.requests.clone(),
            self.events.clone(),
        );
    }
    fn sync_now(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.fault = false;
        self.status = "Syncing…".into();
        if self.requests.send(Request::Sync(true)).is_err() {
            self.busy = false;
            self.fault = true;
            self.status = "Background worker stopped".into();
        }
    }
    fn login(&mut self) {
        if self.busy {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.busy = true;
            self.status = "Waiting for PlayStation Network…".into();
            let requests = self.requests.clone();
            let events = self.events.clone();
            ps5_captures::platform::login(move |cookie| {
                if let Some(s) = cookie {
                    let _ = requests.send(Request::Login(s));
                } else {
                    let _ = events.send_blocking(Event::SignedOut(String::new()));
                }
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.status = "Sign in on macOS to create your shared session.".into();
        }
    }
    fn action(&mut self, action: Action) {
        self.menu = None;
        action.spawn(
            self.store.clone(),
            self.selected().cloned(),
            self.events.clone(),
        );
    }
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let key = k.key.as_str();
        let cmd = k.modifiers.platform || (!cfg!(target_os = "macos") && k.modifiers.control);
        cx.notify();
        if cmd && matches!(key, "w" | "q") {
            window.remove_window();
            return;
        }
        if self.mode == Mode::Login && key == "enter" {
            self.login();
            return;
        }
        if self.mode != Mode::Ready {
            return;
        }
        if self.confirm {
            match key {
                "escape" => self.confirm = false,
                "enter" => self.logout(),
                _ => {}
            }
            return;
        }
        if self.menu.take().is_some() && key == "escape" {
            return;
        }
        if cmd {
            match key {
                "f" => self.select_query(),
                "r" => self.sync_now(),
                "o" if k.modifiers.shift => self.action(Action::Folder),
                "backspace" if self.search => {
                    self.clear_query();
                }
                _ => {}
            }
        } else if self.search {
            self.edit_key(key, cx);
        } else {
            match key {
                "left" | "right" | "up" | "down" => {
                    if let Some(row) = self.grid.navigate(key) {
                        self.list.scroll_to_reveal_item(row)
                    }
                }
                "enter" => self.action(Action::Open),
                "space" => self.action(Action::Preview),
                "escape" => self.grid.selected = None,
                _ => {}
            }
        }
    }
}
