//! Sidebar lists (contents, bookmarks, highlights), context menu and web search.

use super::*;

type RowAction = Rc<dyn Fn(&Rc<Window>)>;

impl Window {
    // ------------------------------------------------------------ sidebar

    pub(super) fn row_label(text: &str, indent: u32) -> gtk::Label {
        gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .margin_start(4 + indent as i32 * 14)
            .tooltip_text(text)
            .hexpand(true)
            .build()
    }

    pub(super) fn build_outline(&self, doc: &poppler::Document) {
        self.outline_list.remove_all();
        let items = pdf::outline(doc);
        if items.is_empty() {
            let l = gtk::Label::builder().label("This document has no table of contents").wrap(true).css_classes(["dim-label"]).margin_top(12).build();
            self.outline_list.append(&l);
        }
        let mut dests = Vec::with_capacity(items.len());
        for it in items {
            let label = Self::row_label(&it.title, it.depth);
            if it.depth == 0 {
                label.add_css_class("toc-top");
            }
            self.outline_list.append(&label);
            dests.push(it.dest);
        }
        if let Some(tab) = self.st.borrow_mut().active_mut() {
            tab.outline = dests;
        }
    }

    pub(super) fn list_row(self: &Rc<Self>, text: &str, on_delete: impl Fn(&Rc<Self>) + 'static) -> gtk::Box {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        b.append(&Self::row_label(text, 0));
        let del = gtk::Button::builder().icon_name("user-trash-symbolic").css_classes(["flat"]).tooltip_text("Remove").valign(gtk::Align::Center).build();
        let w = self.weak();
        let cb: RowAction = Rc::new(on_delete);
        del.connect_clicked(move |_| {
            let w2 = w.clone();
            let cb2 = cb.clone();
            glib::idle_add_local_once(move || {
                if let Some(t) = w2.upgrade() {
                    cb2(&t);
                }
            });
        });
        b.append(&del);
        b
    }

    pub(super) fn refresh_bookmarks(self: &Rc<Self>) {
        self.bm_list.remove_all();
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let bms = store::doc(&key).bookmarks;
        if bms.is_empty() {
            self.bm_list.append(&gtk::Label::builder().label("No bookmarks yet (Ctrl+D)").css_classes(["dim-label"]).margin_top(12).build());
        }
        for (i, b) in bms.iter().enumerate() {
            let k = key.clone();
            let row = self.list_row(&b.label, move |t| {
                store::update_doc(&k, |d| {
                    if i < d.bookmarks.len() {
                        d.bookmarks.remove(i);
                    }
                });
                t.refresh_bookmarks();
            });
            self.bm_list.append(&row);
        }
    }

    pub(super) fn add_bookmark(self: &Rc<Self>, page: i32, y: f64) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let snippet = self
            .active_view()
            .document()
            .and_then(|d| d.page(page))
            .and_then(|p| {
                let (w, h) = p.size();
                let mut r = poppler::Rectangle::new();
                r.set_x1(0.0);
                r.set_x2(w);
                r.set_y1(y);
                r.set_y2((y + 60.0).min(h));
                p.selected_text(poppler::SelectionStyle::Line, &mut r)
            })
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let snippet: String = snippet.chars().take(48).collect();
        let label = if snippet.is_empty() { format!("Page {}", page + 1) } else { format!("p. {} · {}", page + 1, snippet) };
        store::update_doc(&key, |d| {
            d.bookmarks.push(Bookmark { page, y, label });
            d.bookmarks.sort_by(|a, b| (a.page, a.y).partial_cmp(&(b.page, b.y)).unwrap_or(std::cmp::Ordering::Equal));
        });
        self.refresh_bookmarks();
        self.toast(&format!("Bookmarked page {}", page + 1));
    }

    pub(super) fn refresh_highlights(self: &Rc<Self>) {
        self.hl_list.remove_all();
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let store_hls = store::doc(&key).highlights;
        let entries = {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.active_mut() else { return };
            let merged = crate::highlights::merge_highlights(&store_hls, &tab.pdf_highlights);
            tab.hl_entries = merged.clone();
            merged
        };
        self.active_view().set_highlights(entries.iter().map(|e| e.to_view()).collect());
        if entries.is_empty() {
            self.hl_list.append(
                &gtk::Label::builder()
                    .label("Select text and press Ctrl+H")
                    .css_classes(["dim-label"])
                    .margin_top(12)
                    .build(),
            );
        }
        for entry in &entries {
            self.hl_list.append(&self.highlight_row(entry));
        }
    }

    pub(super) fn add_highlight(self: &Rc<Self>) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let view = self.active_view();
        let Some((page, rects, text)) = view.selection() else { return };
        let color = store::settings().highlight_color;
        store::update_doc(&key, |d| {
            d.highlights.push(Highlight {
                page,
                rects: rects.iter().map(|r| [r.x1, r.y1, r.x2, r.y2]).collect(),
                text,
                color,
                note: String::new(),
            });
            d.highlights.sort_by(|a, b| {
                let ya = a.rects.first().map(|r| r[1]).unwrap_or(0.0);
                let yb = b.rects.first().map(|r| r[1]).unwrap_or(0.0);
                (a.page, ya).partial_cmp(&(b.page, yb)).unwrap_or(std::cmp::Ordering::Equal)
            });
        });
        view.clear_selection();
        self.refresh_highlights();
    }

    pub(super) fn remove_highlight(self: &Rc<Self>, i: usize) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        store::update_doc(&key, |d| {
            if i < d.highlights.len() {
                d.highlights.remove(i);
            }
        });
        self.refresh_highlights();
    }

    // ------------------------------------------------------------ context menu / web

    pub(super) fn show_context_menu(self: &Rc<Self>, x: f64, y: f64) {
        if !self.has_doc() {
            return;
        }
        let view = self.active_view();
        let ctx = view.point_at(x, y);
        let hl = view.highlight_at(x, y);
        let link = view.uri_at(x, y);
        self.set_enabled("copy-link", link.is_some());
        if let Some(tab) = self.st.borrow_mut().active_mut() {
            tab.ctx = ctx;
            tab.ctx_hl = hl;
            tab.ctx_link = link;
        }
        let sel = view.selection().is_some();
        let editable_hl = self.ctx_store_highlight().is_some();
        self.set_enabled("remove-highlight", editable_hl);
        self.set_enabled("edit-highlight-note", editable_hl);
        self.set_enabled("recolor-highlight", editable_hl);
        self.set_enabled("tts-here", ctx.is_some());
        self.set_enabled("bookmark-here", ctx.is_some());
        self.set_enabled("copy", sel);
        self.set_enabled("highlight", sel);
        self.set_enabled("tts-selection", sel);
        self.ctx_menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.ctx_menu.popup();
    }

    pub(super) fn web_search(self: &Rc<Self>) {
        let text = self
            .active_view()
            .selection()
            .map(|s| s.2)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.search_entry.text().to_string());
        let q = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if q.is_empty() {
            self.toast("Select some text to search the web");
            return;
        }
        let q: String = q.chars().take(300).collect();
        let url = store::settings().search_url.replace("%s", &glib::Uri::escape_string(&q, None, false));
        gtk::UriLauncher::new(&url).launch(Some(&self.win), gio::Cancellable::NONE, |_| {});
    }
}
