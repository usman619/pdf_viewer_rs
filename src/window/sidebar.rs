//! Sidebar lists (contents, bookmarks, highlights), context menu and web search.

use super::*;

type RowAction = Rc<dyn Fn(&Rc<Window>)>;

/// Contents entry for `page`: the first one starting on it, else the last one
/// that starts before it.
fn current_section(outline: &[Option<pdf::Dest>], page: i32) -> Option<usize> {
    let starts = || outline.iter().enumerate().filter_map(|(i, d)| d.map(|d| (i, d.page)));
    starts().find(|&(_, p)| p == page).or_else(|| starts().filter(|&(_, p)| p < page).max_by_key(|&(i, p)| (p, i))).map(|(i, _)| i)
}

/// Scroll a list so that `row` is visible.
pub(super) fn reveal_row(list: &gtk::ListBox, row: &gtk::ListBoxRow) {
    let (Some(adj), Some(b)) = (list.adjustment(), row.compute_bounds(list)) else { return };
    let (top, bottom, view) = (b.y() as f64, (b.y() + b.height()) as f64, adj.page_size());
    if view <= 0.0 {
        return;
    }
    if top < adj.value() {
        adj.set_value(top - 8.0);
    } else if bottom > adj.value() + view {
        adj.set_value(bottom - view + 8.0);
    }
}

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

    /// Bring the visible sidebar pane up to date. Contents and thumbnails are
    /// built only when they are actually shown.
    pub(super) fn sync_sidebar(&self) {
        let pane = self.sidebar_stack.visible_child_name().filter(|_| self.sidebar.is_visible());
        self.thumbs.set_active(pane.as_deref() == Some("thumbs"));
        if pane.as_deref() == Some("outline") && std::mem::take(&mut self.st.borrow_mut().outline_stale) {
            self.build_outline();
            self.mark_current_section();
        }
    }

    /// The active document changed: rebuild the contents list when next shown.
    pub(super) fn invalidate_outline(&self) {
        self.outline_list.remove_all();
        let mut st = self.st.borrow_mut();
        st.outline.clear();
        st.outline_stale = true;
    }

    fn build_outline(&self) {
        let _t = Timer::new("build outline");
        let Some(doc) = self.active_view().document() else { return };
        let items = pdf::outline(&doc);
        if items.is_empty() {
            self.outline_list.append(&Self::placeholder("This document has no table of contents"));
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
        self.st.borrow_mut().outline = dests;
    }

    /// Select the contents entry the current page belongs to.
    pub(super) fn mark_current_section(&self) {
        let page = self.active_view().current_page();
        let chosen = self.outline_list.selected_row().map(|r| r.index() as usize);
        let best = {
            let st = self.st.borrow();
            let on = |i: usize| st.outline.get(i).copied().flatten().map(|d| d.page);
            // Several entries may start on one page: keep the one just clicked.
            if chosen.and_then(on) == Some(page) {
                return;
            }
            current_section(&st.outline, page)
        };
        match best.and_then(|i| self.outline_list.row_at_index(i as i32)) {
            Some(row) => {
                self.outline_list.select_row(Some(&row));
                reveal_row(&self.outline_list, &row);
            }
            None => self.outline_list.unselect_all(),
        }
    }

    fn placeholder(text: &str) -> gtk::ListBoxRow {
        let l = gtk::Label::builder().label(text).wrap(true).css_classes(["dim-label"]).margin_top(12).build();
        gtk::ListBoxRow::builder().child(&l).activatable(false).selectable(false).build()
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
            self.bm_list.append(&Self::placeholder("No bookmarks yet (Ctrl+D)"));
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
            .map(|p| {
                let (w, h) = p.size();
                pdf::text_in(&p, RectF::new(0.0, y, w, (y + 60.0).min(h)), poppler::SelectionStyle::Line)
            })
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
        self.refresh_page_highlights(&key);
        let entries = self.st.borrow().active().map(|t| t.hl_entries.clone()).unwrap_or_default();
        if entries.is_empty() {
            self.hl_list.append(&Self::placeholder("Select text and press Ctrl+H"));
        }
        for entry in &entries {
            self.hl_list.append(&self.highlight_row(entry));
        }
    }

    /// Update the highlights on the pages of every copy of a document.
    pub(super) fn refresh_page_highlights(&self, key: &str) {
        let store_hls = store::doc(key).highlights;
        for tab in self.st.borrow_mut().tabs.iter_mut().filter(|t| t.key.as_deref() == Some(key)) {
            tab.hl_entries = crate::highlights::merge_highlights(&store_hls, &tab.pdf_highlights);
            tab.view.set_highlights(tab.hl_entries.iter().map(|e| e.to_view()).collect());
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
        let q = pdf::squash(&text);
        if q.is_empty() {
            self.toast("Select some text to search the web");
            return;
        }
        let q: String = q.chars().take(300).collect();
        let url = store::settings().search_url.replace("%s", &glib::Uri::escape_string(&q, None, false));
        gtk::UriLauncher::new(&url).launch(Some(&self.win), gio::Cancellable::NONE, |_| {});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_section_follows_the_page() {
        let d = |page| Some(pdf::Dest { page, y: None });
        // Chapter and its first section share page 2; one entry has no target.
        let outline = [d(0), d(2), d(2), None, d(7)];
        assert_eq!(current_section(&outline, 0), Some(0));
        assert_eq!(current_section(&outline, 1), Some(0));
        assert_eq!(current_section(&outline, 2), Some(1));
        assert_eq!(current_section(&outline, 5), Some(2));
        assert_eq!(current_section(&outline, 9), Some(4));
        assert_eq!(current_section(&[d(3)], 1), None);
        assert_eq!(current_section(&[], 1), None);
    }
}
