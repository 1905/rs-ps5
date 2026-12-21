use super::*;
use grid::Filter;

const BG: u32 = 0x080d18;
const SURFACE: u32 = 0x151f32;
const WHITE: u32 = 0xf2f6ff;
const MUTED: u32 = 0x9caec9;
const BLUE: u32 = 0x3677ee;
const AMBER: u32 = 0xffb451;

fn row() -> Div {
    div().flex().flex_row().items_center()
}
fn column() -> Div {
    div().flex().flex_col()
}
fn center() -> Div {
    column().size_full().items_center().justify_center()
}

impl Desktop {
    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        primary: bool,
        action: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        row()
            .id(id)
            .justify_center()
            .flex_none()
            .px_3()
            .h(px(32.))
            .rounded(px(8.))
            .cursor_pointer()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .bg(rgb(if primary { BLUE } else { SURFACE }))
            .text_color(rgb(WHITE))
            .hover(move |s| s.bg(rgb(if primary { 0x498cff } else { 0x233555 })))
            .active(|s| s.opacity(0.75))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                action(this);
                cx.notify()
            }))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let mut tabs = row()
            .flex_none()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(10.))
            .bg(rgb(SURFACE));
        for filter in [Filter::All, Filter::Screenshots, Filter::Videos] {
            let selected = self.grid.filter == filter;
            tabs = tabs.child(
                row()
                    .id(filter.label())
                    .h(px(28.))
                    .px_3()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if selected { WHITE } else { MUTED }))
                    .when(selected, |s| s.bg(rgb(0x314565)))
                    .hover(|s| s.text_color(rgb(WHITE)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.search = false;
                        this.grid.filter = filter;
                        this.regroup(false);
                        cx.notify();
                    }))
                    .child(filter.label()),
            );
        }
        let search = row()
            .id("search")
            .flex_1()
            .min_w_0()
            .max_w(px(280.))
            .gap_2()
            .px_3()
            .h(px(34.))
            .bg(rgb(0x0b1322))
            .border_1()
            .rounded(px(9.))
            .cursor_text()
            .border_color(rgb(if self.search { BLUE } else { 0x26344c }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::focus_query))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.search = false;
                cx.notify()
            }))
            .child(self.query_field(cx))
            .when(!self.grid.query.is_empty(), |s| {
                s.child(
                    div()
                        .id("clear-search")
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(WHITE)))
                        .child("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clear_query();
                            cx.notify()
                        })),
                )
            });
        row()
            .w_full()
            .h(px(74.))
            .flex_none()
            .px(px(24.))
            .gap_3()
            .child(tabs)
            .child(search)
            .child(div().flex_1())
            .child(
                self.button(
                    "header-sync",
                    if self.busy { "Syncing…" } else { "Sync now" },
                    true,
                    Self::sync_now,
                    cx,
                )
                .when(self.busy, |s| s.opacity(0.6)),
            )
            .child(self.button(
                "header-folder",
                "Open folder",
                false,
                |s| s.action(Action::Folder),
                cx,
            ))
            .child(
                self.button(
                    "header-sign-out",
                    "Sign out",
                    false,
                    |s| {
                        if !s.signing_out {
                            s.confirm = true
                        }
                    },
                    cx,
                )
                .when(self.signing_out, |s| s.opacity(0.5)),
            )
    }
    fn light(&self) -> Div {
        let color = if self.fault {
            AMBER
        } else if self.busy {
            0x57c4ff
        } else {
            0x31507a
        };
        row()
            .w_full()
            .flex_none()
            .h(px(2.))
            .children([90., 270.].map(|angle| {
                div().h_full().flex_1().bg(linear_gradient(
                    angle,
                    linear_color_stop(rgba(0x00000000), 0.),
                    linear_color_stop(rgb(color), 1.),
                ))
            }))
    }
    fn status(&self) -> Div {
        row()
            .h(px(36.))
            .w_full()
            .flex_none()
            .px(px(24.))
            .gap_3()
            .border_t_1()
            .border_color(rgb(SURFACE))
            .text_size(px(12.))
            .text_color(rgb(MUTED))
            .child(div().size(px(7.)).rounded_full().bg(rgb(if self.fault {
                AMBER
            } else if self.busy {
                BLUE
            } else {
                0x51d4ab
            })))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .when(self.fault, |s| s.text_color(rgb(AMBER)))
                    .child(if self.status.is_empty() {
                        "Local library".to_string()
                    } else {
                        self.status.clone()
                    }),
            )
            .child(format!(
                "{} capture{}",
                self.grid.count,
                if self.grid.count == 1 { "" } else { "s" }
            ))
    }
    fn tile(&mut self, i: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &self.captures[i];
        let key = (c.path.clone(), c.modified);
        let width = self.grid.tile_width();
        let selected = self.grid.selected == Some(i);
        let thumb = self.cache.get(&key).cloned();
        if thumb.is_none()
            && !self.pending.contains(&key)
            && self.thumbnails.try_send(c.clone()).is_ok()
        {
            self.pending.insert(key);
        }
        let date = c
            .date
            .map(|d| d.format("%b %-d  ·  %H:%M").to_string())
            .unwrap_or_default();
        let res = c.field("resolution").unwrap_or("");
        let resolution = match res.rsplit(['x', 'X']).next().unwrap_or("") {
            "2160" => "4K",
            "1080" => "1080p",
            "1440" => "1440p",
            "720" => "720p",
            _ => res,
        };
        let mut picture = row()
            .relative()
            .w_full()
            .h(px(width * 9. / 16.))
            .overflow_hidden()
            .justify_center()
            .rounded(px(10.))
            .bg(rgb(SURFACE));
        if let Some(thumb) = &thumb {
            if let Some(pixels) = &thumb.pixels {
                picture = picture.child(
                    img(pixels.clone())
                        .size_full()
                        .rounded(px(10.))
                        .object_fit(ObjectFit::Cover),
                )
            } else {
                picture = picture.child(div().text_color(rgb(MUTED)).child("Preview unavailable"))
            }
        }
        if c.video() {
            let duration = thumb
                .and_then(|t| t.duration)
                .unwrap_or_else(|| "Clip".into());
            picture = picture.child(
                div()
                    .absolute()
                    .bottom(px(9.))
                    .left(px(10.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgba(0x040714d9))
                    .px_2()
                    .py(px(3.))
                    .rounded_full()
                    .child(format!("▶  {duration}")),
            );
        }
        column()
            .id(("capture", i))
            .w(px(width))
            .flex_none()
            .gap(px(7.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.grid.selected = Some(i);
                    this.search = false;
                    this.drag = Some(event.position);
                    cx.notify()
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.grid.selected = Some(i);
                if event.click_count() == 2 {
                    this.action(Action::Open)
                }
                cx.notify()
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.grid.selected = Some(i);
                    this.menu = Some(event.position);
                    this.search = false;
                    cx.notify()
                }),
            )
            .child(
                picture.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(10.))
                        .border_2()
                        .border_color(if selected {
                            rgb(0x65adff)
                        } else {
                            rgba(0xffffff0c)
                        })
                        .hover(move |s| {
                            s.border_color(if selected {
                                rgb(0x65adff)
                            } else {
                                rgba(0xffffff65)
                            })
                        }),
                ),
            )
            .child(
                column()
                    .w_full()
                    .px(px(2.))
                    .gap(px(3.))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(c.title().to_string()),
                    )
                    .child(
                        row()
                            .justify_between()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(date)
                            .child(resolution.to_string()),
                    ),
            )
    }
    fn render_row(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.grid.rows[index];
        let mut block = column().w_full().px(px(24.)).pb(px(20.));
        if let Some((month, n)) = &entry.heading {
            block = block.child(
                row()
                    .w_full()
                    .h(px(52.))
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(month.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(n.to_string()),
                    )
                    .child(div().flex_1().h(px(1.)).bg(rgb(0x1d2b40))),
            );
        }
        let mut tiles = div().flex().gap(px(18.));
        for i in entry.indices.clone() {
            tiles = tiles.child(self.tile(i, cx))
        }
        block.child(tiles).into_any_element()
    }

    fn gallery(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let width = f32::from(window.viewport_size().width) as usize;
        if self.grid.width != width {
            self.grid.width = width;
            self.regroup(true);
        }
        let capacity = self
            .grid
            .cache_capacity(f32::from(window.viewport_size().height));
        if capacity != self.cache.cap().get() {
            while self.cache.len() > capacity {
                if let Some((
                    _,
                    Thumbnail {
                        pixels: Some(image),
                        ..
                    },
                )) = self.cache.pop_lru()
                {
                    cx.drop_image(image, None);
                }
            }
            self.cache.resize(capacity.try_into().unwrap());
        }
        let body = if self.grid.rows.is_empty() {
            let text = if !self.grid.query.is_empty() {
                "No matching games"
            } else if self.busy {
                "Syncing captures…"
            } else if self.captures.is_empty() {
                "No captures yet"
            } else if self.grid.filter == Filter::Screenshots {
                "No screenshots"
            } else {
                "No videos"
            };
            center()
                .id("empty")
                .gap_4()
                .child(div().text_size(px(22.)).child(text))
                .when(!self.busy && self.captures.is_empty(), |s| {
                    s.child(self.button("empty-sync", "Sync now", true, Self::sync_now, cx))
                })
                .into_any_element()
        } else {
            list(self.list.clone(), cx.processor(Self::render_row))
                .size_full()
                .into_any_element()
        };
        column()
            .size_full()
            .child(self.header(cx))
            .child(self.light())
            .child(div().flex_1().min_h_0().child(body))
            .child(self.status())
    }
    fn menu(&self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>) -> Div {
        let size = window.viewport_size();
        let mut menu = column()
            .absolute()
            .left(pos.x.min((size.width - px(206.)).max(px(8.))).max(px(8.)))
            .top(pos.y.min((size.height - px(156.)).max(px(8.))).max(px(8.)))
            .occlude()
            .bg(rgb(0x1b273d))
            .w(px(196.))
            .p_1()
            .rounded_lg()
            .shadow_lg()
            .border_1()
            .border_color(rgb(0x334663))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify()
            }));
        for (label, action) in [
            ("Open", Action::Open),
            ("Quick Look", Action::Preview),
            ("Reveal in Finder", Action::Reveal),
            ("Copy to Downloads", Action::Copy),
        ] {
            menu = menu.child(
                row()
                    .id(label)
                    .w_full()
                    .h(px(34.))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(BLUE)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action(action);
                        cx.notify()
                    })),
            );
        }
        menu
    }
    fn confirmation(&self, cx: &mut Context<Self>) -> Div {
        center()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x030611bb))
            .child(
                column()
                    .id("dialog")
                    .p_6()
                    .gap_5()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .shadow_lg()
                    .child(
                        div()
                            .text_size(px(18.))
                            .child("Sign out of PlayStation Network?"),
                    )
                    .child(
                        row()
                            .justify_end()
                            .gap_2()
                            .child(self.button(
                                "confirm-cancel",
                                "Cancel",
                                false,
                                |s| s.confirm = false,
                                cx,
                            ))
                            .child(
                                self.button("confirm-sign-out", "Sign out", true, Self::logout, cx)
                                    .bg(rgb(0xc34151)),
                            ),
                    ),
            )
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.mode {
            Mode::Ready => self.gallery(window, cx),
            Mode::Login | Mode::Loading => center()
                .gap_5()
                .child(img(self.icon.clone()).size(px(96.)))
                .child(
                    div()
                        .text_size(px(38.))
                        .font_weight(FontWeight::LIGHT)
                        .child("PS5 Captures"),
                )
                .child(div().w(px(320.)).child(self.light()))
                .when(self.mode == Mode::Login, |s| {
                    s.child(
                        self.button(
                            "login-sign-in",
                            "Sign in with PlayStation Network",
                            true,
                            Self::login,
                            cx,
                        )
                        .h(px(44.))
                        .px_5()
                        .rounded_full()
                        .text_size(px(15.))
                        .when(self.busy, |s| s.opacity(0.6)),
                    )
                })
                .child(
                    div()
                        .text_center()
                        .max_w(px(480.))
                        .text_color(rgb(if self.fault { AMBER } else { MUTED }))
                        .child(self.status.clone()),
                ),
        };
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .track_focus(&self.focus)
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(0x101d35), 0.),
                linear_color_stop(rgb(BG), 0.85),
            ))
            .text_color(rgb(WHITE))
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(Self::paste_query))
            .on_action(cx.listener(Self::copy_query))
            .on_action(cx.listener(Self::cut_query))
            .on_action(cx.listener(Self::select_all))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                if !event.dragging() {
                    this.drag = None;
                    return;
                }
                if let Some(origin) = this.drag
                    && ((origin.x - event.position.x).abs() + (origin.y - event.position.y).abs())
                        > px(6.)
                {
                    this.drag = None;
                    if let Some(c) = this.selected()
                        && c.ensure_file().is_ok()
                    {
                        ps5_captures::platform::drag(&c.path)
                    }
                }
            }))
            .child(body)
            .when_some(self.menu, |s, pos| s.child(self.menu(pos, window, cx)))
            .when(self.confirm, |s| s.child(self.confirmation(cx)))
    }
}
