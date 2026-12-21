use super::*;
use std::ops::Range;

actions!(captures, [Quit, Close, Cut, CopyText, Paste, SelectAll]);

pub fn install_menus(cx: &mut App) {
    let cmd = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.bind_keys([
        KeyBinding::new(&format!("{cmd}-q"), Quit, None),
        KeyBinding::new(&format!("{cmd}-w"), Close, None),
        KeyBinding::new(&format!("{cmd}-x"), Cut, None),
        KeyBinding::new(&format!("{cmd}-c"), CopyText, None),
        KeyBinding::new(&format!("{cmd}-v"), Paste, None),
        KeyBinding::new(&format!("{cmd}-a"), SelectAll, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Close, _cx| {
        #[cfg(target_os = "macos")]
        ps5_captures::platform::close_window();
        #[cfg(not(target_os = "macos"))]
        _cx.quit();
    });
    cx.set_menus(vec![
        Menu {
            name: "PS5 Captures".into(),
            items: vec![MenuItem::action("Quit PS5 Captures", Quit)],
        },
        Menu {
            name: "File".into(),
            items: vec![MenuItem::action("Close Window", Close)],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", CopyText, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
            ],
        },
    ]);
}

#[derive(Default)]
pub struct Edit {
    // All internal indices are UTF-8 byte boundaries. GPUI exchanges UTF-16.
    selected: Range<usize>,
    marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Point<Pixels>)>,
}

fn bytes(text: &str, range: Range<usize>) -> Range<usize> {
    let offset = |n| {
        let mut units = 0;
        for (i, ch) in text.char_indices() {
            units += ch.len_utf16();
            if units > n {
                return i;
            }
        }
        text.len()
    };
    offset(range.start)..offset(range.end.max(range.start))
}

fn utf16(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

impl Desktop {
    pub fn clear_query(&mut self) {
        self.grid.query.clear();
        self.edit = Edit::default();
        self.regroup(false);
    }

    pub fn select_query(&mut self) {
        self.search = true;
        self.edit.marked = None;
        self.edit.selected = 0..self.grid.query.len();
    }

    pub fn focus_query(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.search = true;
        if event.click_count > 1 {
            self.select_query();
        } else {
            let at = self
                .position(event.position)
                .unwrap_or(self.grid.query.len());
            self.edit.selected = at..at;
            self.edit.marked = None;
        }
        cx.notify();
    }

    fn position(&self, point: Point<Pixels>) -> Option<usize> {
        let (line, origin) = self.edit.layout.as_ref()?;
        if line.text.as_ref() != self.grid.query {
            return None;
        }
        Some(line.closest_index_for_x(point.x - origin.x))
    }

    pub fn query_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let focus = self.focus.clone();
        let active = self.search && !self.confirm;
        let placeholder = self.grid.query.is_empty();
        let text: SharedString = if placeholder {
            "Search games".into()
        } else {
            self.grid.query.clone().into()
        };
        let selection = self.edit.selected.clone();
        let mark = self.edit.marked.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                if active {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
                let style = window.text_style();
                let run = TextRun {
                    len: text.len(),
                    font: style.font(),
                    color: if placeholder {
                        rgb(0x9caec9).into()
                    } else {
                        style.color
                    },
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    text,
                    style.font_size.to_pixels(window.rem_size()),
                    &[run],
                    None,
                );
                let caret = line.x_for_index(selection.end);
                let scroll = if active {
                    (caret - bounds.size.width + px(2.)).max(px(0.))
                } else {
                    px(0.)
                };
                let origin = bounds.origin - point(scroll, px(0.));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    if active {
                        let x = line.x_for_index(selection.start);
                        let width = (caret - x).max(px(1.));
                        let color = if selection.is_empty() {
                            0x78afff
                        } else {
                            0x294e86
                        };
                        window.paint_quad(fill(
                            Bounds::new(origin + point(x, px(0.)), size(width, bounds.size.height)),
                            rgb(color),
                        ));
                        if let Some(range) = mark {
                            let start = line.x_for_index(range.start);
                            let width = line.x_for_index(range.end) - start;
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(origin.x + start, bounds.bottom() - px(1.)),
                                    size(width, px(1.)),
                                ),
                                rgb(0x78afff),
                            ));
                        }
                    }
                    let _ = line.paint(origin, bounds.size.height, window, cx);
                });
                entity.update(cx, |this, _| this.edit.layout = Some((line, origin)));
            },
        )
        .flex_1()
        .min_w_0()
        .h(px(18.))
    }

    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        mark: bool,
        selected: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if !self.search || self.confirm {
            return;
        }
        let range = range
            .map(|r| bytes(&self.grid.query, r))
            .or(self.edit.marked.take())
            .unwrap_or(self.edit.selected.clone());
        let insert: String = text.chars().filter(|ch| !ch.is_control()).collect();
        let end = range.start + insert.len();
        self.edit.selected = selected
            .map(|s| {
                let s = bytes(&insert, s);
                range.start + s.start..range.start + s.end
            })
            .unwrap_or(end..end);
        self.edit.marked = (mark && !insert.is_empty()).then_some(range.start..end);
        self.grid.query.replace_range(range, &insert);
        self.regroup(false);
        cx.notify();
    }

    pub fn edit_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.edit.marked.is_some() {
            return;
        }
        let sel = &mut self.edit.selected;
        let prev = self.grid.query[..sel.start]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = sel.end
            + self.grid.query[sel.end..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match key {
            "enter" => self.search = false,
            "escape" => {
                self.search = false;
                self.clear_query();
            }
            "backspace" | "delete" => {
                if sel.start == sel.end {
                    if key == "backspace" {
                        sel.start = prev
                    } else {
                        sel.end = next
                    }
                }
                self.replace(None, "", false, None, cx);
            }
            "left" | "right" => {
                let pos = match (key, sel.start == sel.end) {
                    ("left", true) => prev,
                    ("left", false) => sel.start,
                    (_, true) => next,
                    (_, false) => sel.end,
                };
                *sel = pos..pos;
            }
            _ => return, // Ordinary text and IME composition arrive via EntityInputHandler.
        }
        cx.stop_propagation();
    }

    pub fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.search {
            self.select_query();
            cx.notify();
        }
    }
    pub fn copy_query(&mut self, _: &CopyText, _: &mut Window, cx: &mut Context<Self>) {
        if self.search && !self.edit.selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.grid.query[self.edit.selected.clone()].to_owned(),
            ));
        }
    }
    pub fn cut_query(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_query(&CopyText, window, cx);
        self.replace(None, "", false, None, cx);
    }
    pub fn paste_query(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if self.search
            && let Some(s) = cx.read_from_clipboard().and_then(|c| c.text())
        {
            self.replace(None, s.trim(), false, None, cx);
        }
    }
}

impl EntityInputHandler for Desktop {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = bytes(&self.grid.query, range);
        *actual = Some(utf16(&self.grid.query, r.clone()));
        Some(self.grid.query[r].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.search.then(|| UTF16Selection {
            range: utf16(&self.grid.query, self.edit.selected.clone()),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.edit.marked.clone().map(|r| utf16(&self.grid.query, r))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.edit.marked = None;
        cx.notify()
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, false, None, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, true, selected, cx);
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin) = self.edit.layout.as_ref()?;
        let r = bytes(&self.grid.query, range);
        Some(Bounds::from_corners(
            point(origin.x + line.x_for_index(r.start), bounds.top()),
            point(origin.x + line.x_for_index(r.end), bounds.bottom()),
        ))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(
            self.grid.query[..self.position(point)?]
                .encode_utf16()
                .count(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{bytes, utf16};
    #[test]
    fn search_offsets_handle_surrogates_and_composition() {
        let query = "雪🎮e\u{301}";
        assert_eq!(&query[bytes(query, 1..3)], "🎮");
        assert_eq!(utf16(query, bytes(query, 3..100)), 3..5);
        assert_eq!(&query[bytes(query, 2..3)], "🎮");
    }
}
