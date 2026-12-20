//! Multi-tab document management: per-tab PdfView and state, tab bar UI,
//! switching (with background render suspension), and tab keyboard shortcuts.

use super::*;

pub(super) struct Tab {
    pub id: u64,
    pub stack_name: String,
    pub sw: gtk::ScrolledWindow,
    pub view: PdfView,
    pub key: Option<String>,
    pub name: String,
    pub doc_title: Option<String>,
    pub local: Option<PathBuf>,
    pub password: Option<String>,
    pub outline: Vec<Option<pdf::Dest>>,
    pub pdf_highlights: Vec<pdf::PdfHighlight>,
    pub hl_entries: Vec<crate::highlights::HighlightEntry>,
    pub load_cancel: Option<gio::Cancellable>,
    pub load_gen: u64,
    pub loading_visible: bool,
    pub loading_text: String,
    pub loading_frac: Option<f64>,
    pub search: Search,
    pub ctx: Option<(i32, f64, f64)>,
    pub ctx_hl: Option<usize>,
    pub ctx_link: Option<String>,
    pub tts_prompted: bool,
    pub tab_widget: gtk::Box,
    pub tab_label: gtk::Label,
}

impl Tab {
    pub fn has_doc(&self) -> bool {
        self.key.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.key.is_none() && self.load_cancel.is_none()
    }
}

pub(super) fn make_scrolled_view(view: &PdfView) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::builder().child(view).hexpand(true).vexpand(true).kinetic_scrolling(false).build();
    // GTK4's `kinetic-scrolling` property only disables touchscreen
    // deceleration, not touchpad kinetic scrolling. Disable ScrolledWindow's
    // own scroll controllers so GTK never runs a hidden kinetic animation
    // that overwrites our scroll offset during zoom; `PdfView` owns all
    // scroll input and momentum.
    for c in sw.observe_controllers().into_iter().flatten() {
        if let Ok(sc) = c.downcast::<gtk::EventControllerScroll>() {
            sc.set_propagation_phase(gtk::PropagationPhase::None);
            sc.set_flags(gtk::EventControllerScrollFlags::NONE);
        }
    }
    sw
}

impl Window {
    pub(super) fn active_tab_id(&self) -> u64 {
        self.st.borrow().active_tab
    }

    pub(super) fn active_view(&self) -> PdfView {
        let st = self.st.borrow();
        st.active().map(|t| t.view.clone()).unwrap_or_default()
    }

    pub(super) fn has_doc(&self) -> bool {
        self.st.borrow().active().is_some_and(Tab::has_doc)
    }

    pub(super) fn update_tab_bar_visibility(&self) {
        let show = self.st.borrow().tabs.len() > 1;
        self.tab_bar.set_visible(show);
    }

    pub(super) fn set_tab_title(&self, tab_id: u64, name: &str, tooltip: Option<&str>) {
        let (label, widget, is_active) = {
            let mut st = self.st.borrow_mut();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.name = name.to_string();
            tab.doc_title = tooltip.map(str::to_string);
            (tab.tab_label.clone(), tab.tab_widget.clone(), is_active)
        };
        label.set_text(name);
        widget.set_tooltip_text(tooltip.or(Some(name)));
        if is_active {
            self.title.set_text(name);
            self.title.set_tooltip_text(tooltip);
            self.win.set_title(Some(&format!("{name} — PDF Viewer")));
        }
    }

    /// Create a new empty tab and make it active.
    pub(super) fn new_tab(self: &Rc<Self>) -> u64 {
        let id = {
            let mut st = self.st.borrow_mut();
            st.next_tab_id += 1;
            st.next_tab_id
        };
        let s = store::settings();
        let stack_name = format!("tab-{id}");
        let view = PdfView::default();
        view.set_layout_mode(s.layout);
        view.set_cover_page(s.cover_page);
        view.set_visual_theme(self.effective_theme(), s.brightness, s.contrast);
        self.attach_view_callbacks(&view, id);
        let sw = make_scrolled_view(&view);
        self.tab_stack.add_named(&sw, Some(&stack_name));

        // Build tab widget for the tab bar.
        let tab_widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .hexpand(false)
            .css_classes(["tab-item"])
            .build();
        let tab_label = gtk::Label::builder()
            .label("New Tab")
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(12)
            .max_width_chars(20)
            .xalign(0.0)
            .hexpand(true)
            .build();
        let close_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .css_classes(["flat", "tab-close"])
            .tooltip_text("Close tab (Ctrl+W)")
            .valign(gtk::Align::Center)
            .build();
        tab_widget.append(&tab_label);
        tab_widget.append(&close_btn);

        // Left-click activates tab.
        let click = gtk::GestureClick::builder().button(1).build();
        let w = self.weak();
        click.connect_released(move |_, _, _, _| {
            if let Some(t) = w.upgrade() {
                t.switch_tab(id);
            }
        });
        tab_widget.add_controller(click);

        // Middle-click closes tab.
        let mid = gtk::GestureClick::builder().button(2).build();
        let w = self.weak();
        mid.connect_released(move |_, _, _, _| {
            if let Some(t) = w.upgrade() {
                t.close_tab(id);
            }
        });
        tab_widget.add_controller(mid);

        // Close button closes tab.
        let w = self.weak();
        close_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.close_tab(id);
            }
        });

        self.tab_strip.append(&tab_widget);

        let tab = Tab {
            id,
            stack_name,
            sw,
            view,
            key: None,
            name: "New Tab".into(),
            doc_title: None,
            local: None,
            password: None,
            outline: vec![],
            pdf_highlights: vec![],
            hl_entries: vec![],
            load_cancel: None,
            load_gen: 0,
            loading_visible: false,
            loading_text: "Opening…".into(),
            loading_frac: None,
            search: Search::default(),
            ctx: None,
            ctx_hl: None,
            ctx_link: None,
            tts_prompted: false,
            tab_widget,
            tab_label,
        };
        self.st.borrow_mut().tabs.push(tab);
        self.update_tab_bar_visibility();
        self.switch_tab(id);
        id
    }

    fn attach_view_callbacks(self: &Rc<Self>, view: &PdfView, tab_id: u64) {
        let mut cb = view.callbacks();
        let w = self.weak();
        cb.page_changed = Some(Rc::new(move |p| {
            if let Some(t) = w.upgrade()
                && t.active_tab_id() == tab_id
            {
                if !t.page_entry.has_focus() {
                    t.page_entry.set_text(&(p + 1).to_string());
                }
                t.thumbs.set_current_page(p);
            }
        }));
        let w = self.weak();
        cb.zoom_changed = Some(Rc::new(move |z| {
            if let Some(t) = w.upgrade()
                && t.active_tab_id() == tab_id
            {
                t.zoom_btn.set_label(&format!("{:.0}%", z / DPI_SCALE * 100.0));
            }
        }));
        let w = self.weak();
        cb.selection_changed = Some(Rc::new(move |_| {
            if let Some(t) = w.upgrade()
                && t.active_tab_id() == tab_id
            {
                t.update_doc_actions();
            }
        }));
        let w = self.weak();
        cb.history_changed = Some(Rc::new(move |back, fwd| {
            if let Some(t) = w.upgrade()
                && t.active_tab_id() == tab_id
            {
                let has = t.has_doc();
                t.set_enabled("nav-back", has && back);
                t.set_enabled("nav-forward", has && fwd);
            }
        }));
        let w = self.weak();
        cb.open_uri = Some(Rc::new(move |u| {
            if let Some(t) = w.upgrade() {
                gtk::UriLauncher::new(&u).launch(Some(&t.win), gio::Cancellable::NONE, |_| {});
            }
        }));
        let w = self.weak();
        cb.context_menu = Some(Rc::new(move |x, y| {
            if let Some(t) = w.upgrade()
                && t.active_tab_id() == tab_id
            {
                t.show_context_menu(x, y);
            }
        }));
    }

    pub(super) fn switch_tab(self: &Rc<Self>, id: u64) {
        let old_id = self.active_tab_id();
        if old_id == id {
            return;
        }
        if old_id != 0 {
            self.save_position_for(old_id);
        }
        // Only one tab may drive TTS at a time: stop TTS when switching away from it.
        if self.st.borrow().tts_tab == Some(old_id) {
            self.tts.stop();
            self.st.borrow_mut().tts_tab = None;
        }
        let old_view = self.st.borrow().tab(old_id).map(|t| t.view.clone());
        if let Some(v) = old_view {
            v.suspend_rendering();
        }

        let (stack_name, new_view, widgets) = {
            let mut st = self.st.borrow_mut();
            let Some(pos) = st.tabs.iter().position(|t| t.id == id) else { return };
            st.active_tab = id;
            let stack_name = st.tabs[pos].stack_name.clone();
            let new_view = st.tabs[pos].view.clone();
            let widgets: Vec<(u64, gtk::Box)> = st.tabs.iter().map(|t| (t.id, t.tab_widget.clone())).collect();
            (stack_name, new_view, widgets)
        };

        for (tid, w) in widgets {
            if tid == id {
                w.add_css_class("active-tab");
            } else {
                w.remove_css_class("active-tab");
            }
        }

        self.ctx_menu.popdown();
        if self.ctx_menu.parent().is_some() {
            self.ctx_menu.unparent();
        }
        self.ctx_menu.set_parent(&new_view);

        self.tab_stack.set_visible_child_name(&stack_name);
        new_view.resume_rendering();
        self.tts.set_view(&new_view);
        self.tts.set_document(new_view.document());

        self.sync_chrome_to_active_tab();
    }

    pub(super) fn sync_chrome_to_active_tab(self: &Rc<Self>) {
        let (has_doc, name, doc_title, view, loading_vis, loading_text, loading_frac, query, case, word, regex) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            (
                tab.has_doc(),
                tab.name.clone(),
                tab.doc_title.clone(),
                tab.view.clone(),
                tab.loading_visible,
                tab.loading_text.clone(),
                tab.loading_frac,
                tab.search.query.clone(),
                tab.search.case,
                tab.search.word,
                tab.search.regex,
            )
        };

        if has_doc {
            self.title.set_text(&name);
            self.title.set_tooltip_text(doc_title.as_deref());
            self.win.set_title(Some(&format!("{name} — PDF Viewer")));
            self.page_total.set_text(&format!("/ {}", view.n_pages()));
            self.page_entry.set_text(&(view.current_page() + 1).to_string());
            self.zoom_btn.set_label(&format!("{:.0}%", view.zoom() / DPI_SCALE * 100.0));
        } else {
            self.title.set_text("PDF Viewer");
            self.title.set_tooltip_text(None);
            self.win.set_title(Some("PDF Viewer"));
            self.page_total.set_text("/ 0");
            self.page_entry.set_text("");
            self.zoom_btn.set_label("100%");
        }

        self.loading.set_visible(loading_vis);
        self.loading_label.set_text(&loading_text);
        if let Some(frac) = loading_frac {
            self.loading_bar.set_visible(true);
            self.loading_bar.set_fraction(frac);
        } else {
            self.loading_bar.set_visible(false);
        }
        self.empty.set_visible(!has_doc && !loading_vis);

        // Restore search bar state without triggering a new search.
        self.st.borrow_mut().suppress_search = true;
        if self.search_entry.text().as_str() != query {
            self.search_entry.set_text(&query);
        }
        self.case_btn.set_active(case);
        self.word_btn.set_active(word);
        self.regex_btn.set_active(regex);
        self.st.borrow_mut().suppress_search = false;
        self.update_count();
        self.refresh_results_list();

        // Refresh sidebar for active tab.
        let (local, password, crop_margins) = {
            let st = self.st.borrow();
            st.active()
                .map(|tab| {
                    let crop = tab.key.as_deref().map(|k| store::doc(k).crop_margins).unwrap_or(false);
                    (tab.local.clone(), tab.password.clone(), crop)
                })
                .unwrap_or((None, None, false))
        };
        if let Some(a) = self.win.lookup_action("crop-margins").and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
            a.set_state(&crop_margins.to_variant());
        }
        if let Some(doc) = view.document() {
            self.build_outline(&doc);
            if let Some(local) = local {
                let uri = gio::File::for_path(&local).uri();
                self.thumbs.load(uri.as_str(), password, &doc, view.rotation());
                self.thumbs.set_current_page(view.current_page());
                self.sync_thumbs_active();
            }
        } else {
            self.outline_list.remove_all();
            self.thumbs.clear();
            if let Some(tab) = self.st.borrow_mut().active_mut() {
                tab.outline.clear();
            }
        }
        self.refresh_bookmarks();
        self.refresh_highlights();
        self.update_doc_actions();
        self.update_tts_resume_button();
        if has_doc {
            view.grab_focus();
        }
    }

    pub(super) fn close_tab(self: &Rc<Self>, id: u64) {
        let count = self.st.borrow().tabs.len();
        if count <= 1 {
            self.win.close();
            return;
        }
        self.save_position_for(id);
        self.cancel_loading_for(id);
        if self.st.borrow().tts_tab == Some(id) {
            self.tts.stop();
            self.st.borrow_mut().tts_tab = None;
        }
        let is_active = self.active_tab_id() == id;
        if is_active {
            let neighbor = {
                let st = self.st.borrow();
                let pos = st.tabs.iter().position(|t| t.id == id).unwrap_or(0);
                if pos > 0 { st.tabs[pos - 1].id } else { st.tabs[pos + 1].id }
            };
            self.switch_tab(neighbor);
        }
        let removed = {
            let mut st = self.st.borrow_mut();
            st.tabs.iter().position(|t| t.id == id).map(|p| st.tabs.remove(p))
        };
        if let Some(mut tab) = removed {
            if let Some(c) = tab.search.cancel.take() {
                c.store(true, Ordering::Relaxed);
            }
            tab.view.shutdown();
            self.tab_stack.remove(&tab.sw);
            self.tab_strip.remove(&tab.tab_widget);
        }
        self.update_tab_bar_visibility();
    }

    pub(super) fn switch_tab_rel(self: &Rc<Self>, delta: isize) {
        let next = {
            let st = self.st.borrow();
            let n = st.tabs.len() as isize;
            if n <= 1 {
                return;
            }
            let cur = st.tabs.iter().position(|t| t.id == st.active_tab).unwrap_or(0) as isize;
            let idx = (cur + delta).rem_euclid(n) as usize;
            st.tabs[idx].id
        };
        self.switch_tab(next);
    }

    pub(super) fn switch_tab_index(self: &Rc<Self>, idx: usize) {
        let target = self.st.borrow().tabs.get(idx).map(|t| t.id);
        if let Some(id) = target {
            self.switch_tab(id);
        }
    }

    /// Open a file: if already open in a tab, switch to it; if the current tab
    /// is empty, reuse it; otherwise open in a new tab.
    pub fn open_in_tab(self: &Rc<Self>, file: gio::File) {
        let uri = file.uri().to_string();
        if let Some(existing) = self.st.borrow().find_by_key(&uri) {
            self.switch_tab(existing);
            return;
        }
        let reuse = self.st.borrow().active().is_some_and(Tab::is_empty);
        let tab_id = if reuse { self.active_tab_id() } else { self.new_tab() };
        self.open_in_specific_tab(tab_id, file);
    }

    pub(super) fn shutdown_all_tabs(&self) {
        let tabs: Vec<_> = {
            let mut st = self.st.borrow_mut();
            st.tabs
                .iter_mut()
                .map(|t| (t.id, t.view.clone(), t.search.cancel.take(), t.load_cancel.take()))
                .collect()
        };
        for (id, view, sc, lc) in tabs {
            self.save_position_for(id);
            if let Some(c) = sc {
                c.store(true, Ordering::Relaxed);
            }
            if let Some(c) = lc {
                c.cancel();
            }
            view.shutdown();
        }
    }
}
