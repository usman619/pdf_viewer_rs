//! Multi-tab document management: per-tab PdfView and state, tab bar UI,
//! switching (with background render suspension), and tab keyboard shortcuts.

use super::*;

pub(super) struct Tab {
    pub id: u64,
    /// Header, document and messages; a child of the split container.
    pub pane: gtk::Box,
    /// Shown in split view: name, page and buttons.
    pub pane_bar: gtk::Box,
    pub pane_title: gtk::Label,
    pub pane_page: gtk::Label,
    pub overlay: gtk::Overlay,
    /// Stands in for the start screen and progress card in unfocused panes.
    pub note: gtk::Label,
    pub view: PdfView,
    /// Value of `WinSt::used` when this tab was last active.
    pub used: u64,
    pub key: Option<String>,
    pub name: String,
    pub doc_title: Option<String>,
    pub local: Option<PathBuf>,
    pub password: Option<String>,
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
    /// Current page, shown while the document is open more than once.
    pub page_tag: gtk::Label,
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

    pub(super) fn set_tab_title(&self, tab_id: u64, name: &str, tooltip: Option<&str>) {
        let (label, widget, pane_title, is_active) = {
            let mut st = self.st.borrow_mut();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.name = name.to_string();
            tab.doc_title = tooltip.map(str::to_string);
            (tab.tab_label.clone(), tab.tab_widget.clone(), tab.pane_title.clone(), is_active)
        };
        label.set_text(name);
        pane_title.set_text(name);
        pane_title.set_tooltip_text(tooltip.or(Some(name)));
        widget.set_tooltip_text(tooltip.or(Some(name)));
        if is_active {
            self.title.set_text(name);
            self.title.set_tooltip_text(tooltip);
            self.win.set_title(Some(&format!("{name} — PDF Viewer")));
        }
    }

    /// Create a new empty tab and make it active.
    pub(super) fn new_tab(self: &Rc<Self>) -> u64 {
        let id = self.add_tab(None);
        self.switch_tab(id);
        id
    }

    /// Create an empty tab at the end, or right after another one, without
    /// switching to it.
    pub(super) fn add_tab(self: &Rc<Self>, after: Option<u64>) -> u64 {
        let id = {
            let mut st = self.st.borrow_mut();
            st.next_tab_id += 1;
            st.next_tab_id
        };
        let s = store::settings();
        let view = PdfView::default();
        view.set_layout_mode(s.layout);
        view.set_cover_page(s.cover_page);
        view.set_visual_theme(self.effective_theme(), s.brightness, s.contrast);
        self.attach_view_callbacks(&view, id);
        let sw = make_scrolled_view(&view);
        let (pane, pane_bar, pane_title, pane_page) = self.build_pane(id);
        let overlay = gtk::Overlay::builder().child(&sw).vexpand(true).build();
        let note = gtk::Label::builder().halign(gtk::Align::Center).valign(gtk::Align::Center).wrap(true).css_classes(["dim-label"]).visible(false).build();
        overlay.add_overlay(&note);
        pane.append(&overlay);
        self.panes.add(&pane);
        self.focus_follows(&overlay, &view, id);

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
            .focus_on_click(false)
            .tooltip_text("Close tab (Ctrl+W)")
            .valign(gtk::Align::Center)
            .build();
        let page_tag = gtk::Label::builder().css_classes(["dim-label", "caption"]).visible(false).build();
        tab_widget.append(&tab_label);
        tab_widget.append(&page_tag);
        tab_widget.append(&close_btn);

        self.attach_tab_input(&tab_widget, id);
        let w = self.weak();
        close_btn.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.close_tab(id);
            }
        });

        self.tab_strip.append(&tab_widget);

        let tab = Tab {
            id,
            pane,
            pane_bar,
            pane_title,
            pane_page,
            overlay,
            note,
            view,
            used: 0,
            key: None,
            name: "New Tab".into(),
            doc_title: None,
            local: None,
            password: None,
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
            page_tag,
        };
        {
            let mut st = self.st.borrow_mut();
            let at = after.and_then(|a| st.tabs.iter().position(|t| t.id == a)).map_or(st.tabs.len(), |p| p + 1);
            st.tabs.insert(at, tab);
        }
        self.sync_tab_strip(); // a tab next to a split member moves behind the split
        id
    }

    /// Pane with its header: name, page, "own tab" and close buttons.
    fn build_pane(self: &Rc<Self>, id: u64) -> (gtk::Box, gtk::Box, gtk::Label, gtk::Label) {
        let title = gtk::Label::builder().label("New Tab").ellipsize(gtk::pango::EllipsizeMode::Middle).xalign(0.0).hexpand(true).css_classes(["pane-title"]).build();
        let page = gtk::Label::builder().css_classes(["dim-label", "numeric"]).build();
        let bar = gtk::Box::builder().spacing(4).css_classes(["pane-bar"]).visible(false).build();
        bar.append(&title);
        bar.append(&page);
        for (icon, tip, action) in [
            ("view-restore-symbolic", "Move to its own tab", "win.split-out-of"),
            ("window-close-symbolic", "Close (Ctrl+W)", "win.close-tab-of"),
        ] {
            let b = icon_btn(icon, tip);
            b.add_css_class("flat");
            b.set_valign(gtk::Align::Center);
            b.set_focus_on_click(false);
            b.set_action_target_value(Some(&id.to_variant()));
            b.set_action_name(Some(action));
            bar.append(&b);
        }
        self.attach_tab_input(&bar, id);
        let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pane.append(&bar);
        (pane, bar, title, page)
    }

    /// Any click in a pane, or moving the keyboard focus into it, makes it the
    /// active one before the click itself is handled.
    fn focus_follows(self: &Rc<Self>, content: &gtk::Overlay, view: &PdfView, id: u64) {
        let click = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        let w = self.weak();
        click.connect_pressed(move |_, _, _, _| {
            if let Some(t) = w.upgrade() {
                t.switch_tab(id);
            }
        });
        content.add_controller(click);
        let focus = gtk::EventControllerFocus::new();
        let (w, v) = (self.weak(), view.downgrade());
        focus.connect_enter(move |_| {
            // Wait until GTK is done moving the focus; it may pass through.
            let (w, v) = (w.clone(), v.clone());
            glib::idle_add_local_once(move || {
                if let (Some(t), Some(v)) = (w.upgrade(), v.upgrade())
                    && v.has_focus()
                    && t.is_on_screen(id)
                {
                    t.switch_tab(id);
                }
            });
        });
        view.add_controller(focus);
    }

    fn attach_view_callbacks(self: &Rc<Self>, view: &PdfView, tab_id: u64) {
        let mut cb = view.callbacks();
        let w = self.weak();
        cb.page_changed = Some(Rc::new(move |p| {
            let Some(t) = w.upgrade() else { return };
            t.sync_page_labels(tab_id, p);
            if t.active_tab_id() == tab_id {
                if !t.page_entry.has_focus() {
                    t.page_entry.set_text(&(p + 1).to_string());
                }
                t.thumbs.set_current_page(p);
                t.mark_current_section();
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
        let _t = Timer::new("switch tab");
        let old_id = self.active_tab_id();
        let Some(new_view) = self.st.borrow().tab(id).map(|t| t.view.clone()) else { return };
        if old_id == id {
            return;
        }
        self.save_position_for(old_id);
        {
            let mut st = self.st.borrow_mut();
            st.used += 1;
            let used = st.used;
            st.active_tab = id;
            if let Some(tab) = st.tab_mut(id) {
                tab.used = used;
            }
        }
        self.ctx_menu.popdown();
        if self.ctx_menu.parent().is_some() {
            self.ctx_menu.unparent();
        }
        self.ctx_menu.set_parent(&new_view);

        self.show_panes();
        self.sync_chrome_to_active_tab();
    }

    pub(super) fn sync_chrome_to_active_tab(self: &Rc<Self>) {
        let (key, name, doc_title, view, query, case, word, regex, searched) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            (
                tab.key.clone(),
                tab.name.clone(),
                tab.doc_title.clone(),
                tab.view.clone(),
                tab.search.query.clone(),
                tab.search.case,
                tab.search.word,
                tab.search.regex,
                tab.search.cancel.is_some() || tab.search.error.is_some(),
            )
        };
        let has_doc = key.is_some();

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

        // Restore search bar state without triggering a new search.
        self.st.borrow_mut().suppress_search = true;
        if self.search_entry.text().as_str() != query {
            self.search_entry.set_text(&query);
        }
        self.case_btn.set_active(case);
        self.word_btn.set_active(word);
        self.regex_btn.set_active(regex);
        self.st.borrow_mut().suppress_search = false;
        self.show_results();
        if !searched && !query.is_empty() {
            // The find bar was closed and opened again meanwhile.
            self.start_search();
            if let Some(tab) = self.st.borrow_mut().active_mut() {
                tab.search.quiet = true;
            }
        }

        self.set_state("crop-margins", view.crop_margins());
        self.sync_sidebar_doc();
        self.update_doc_actions();
        self.update_tts_resume_button();
        view.grab_focus();
        if self.empty.is_visible() {
            self.empty.child_focus(gtk::DirectionType::TabForward);
        }
    }

    /// Fill the sidebar for the active tab. Its lists stay when the previous
    /// tab showed the same document.
    fn sync_sidebar_doc(self: &Rc<Self>) {
        let (key, local, password, view) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            (tab.key.clone(), tab.local.clone(), tab.password.clone(), tab.view.clone())
        };
        let same = std::mem::replace(&mut self.st.borrow_mut().sidebar_doc, key.clone()) == key;
        if same && key.is_some() {
            self.thumbs.set_rotation(view.rotation());
            self.mark_current_section();
        } else {
            match local.filter(|_| key.is_some()) {
                Some(l) => self.thumbs.load(gio::File::for_path(&l).uri().as_str(), password, view.page_sizes(), view.rotation()),
                None => self.thumbs.clear(),
            }
            self.invalidate_outline();
            self.sync_sidebar();
            self.refresh_bookmarks();
            self.refresh_highlights();
        }
        self.thumbs.set_current_page(view.current_page());
    }

    /// The active tab got a new document: rebuild the sidebar in any case.
    pub(super) fn reload_sidebar(self: &Rc<Self>) {
        self.st.borrow_mut().sidebar_doc = None;
        self.sync_sidebar_doc();
    }

    pub(super) fn close_tab(self: &Rc<Self>, id: u64) {
        let count = self.st.borrow().tabs.len();
        if count <= 1 {
            self.win.close();
            return;
        }
        // Another copy that stays open decides which page is remembered.
        let has_copy = {
            let st = self.st.borrow();
            let key = st.tab(id).and_then(|t| t.key.as_ref());
            key.is_some() && st.tabs.iter().any(|t| t.id != id && t.key.as_ref() == key)
        };
        if !has_copy {
            self.save_position_for(id);
        }
        self.cancel_loading_for(id);
        self.unbind_tts(id);
        let is_active = self.active_tab_id() == id;
        if is_active {
            let neighbor = {
                let st = self.st.borrow();
                let pos = st.tabs.iter().position(|t| t.id == id).unwrap_or(0);
                let around = [pos.checked_sub(1), Some(pos + 1)].into_iter().flatten().filter_map(|p| st.tabs.get(p)).map(|t| t.id);
                // Stay in the split view if there is one.
                let mut around: Vec<u64> = around.collect();
                around.sort_by_key(|&n| !st.splits.together(id, n));
                around[0]
            };
            self.st.borrow_mut().splits.leave(id);
            self.switch_tab(neighbor);
        } else {
            self.st.borrow_mut().splits.leave(id);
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
            self.panes.remove(&tab.pane);
            self.tab_strip.remove(&tab.tab_widget);
        }
        self.show_panes();
        self.keep_focus();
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

    /// Open a file handed over by the system (local path, file:// or gvfs URI
    /// like google-drive://). If it is open already, show that tab.
    pub fn open(self: &Rc<Self>, file: gio::File) {
        let existing = self.st.borrow().find_by_key(&file.uri());
        match existing {
            Some(id) => {
                self.switch_tab(id);
                self.toast("Already open. Ctrl+Shift+K opens it a second time.");
            }
            None => self.open_again(file),
        }
    }

    /// Open a file chosen inside the application, in the current tab if that
    /// is empty. A document that is open already gets a second tab.
    pub(super) fn open_again(self: &Rc<Self>, file: gio::File) {
        self.save_copies(&file.uri());
        let reuse = self.st.borrow().active().is_some_and(Tab::is_empty);
        let tab_id = if reuse { self.active_tab_id() } else { self.new_tab() };
        self.open_in_specific_tab(tab_id, file);
    }

    /// Remember the page of an open copy of this document, so that the next
    /// copy starts there.
    pub(super) fn save_copies(&self, key: &str) {
        let open = self.st.borrow().find_by_key(key);
        if let Some(id) = open {
            self.save_position_for(id);
        }
    }

    pub(super) fn shutdown_all_tabs(&self) {
        let tabs: Vec<_> = {
            let mut st = self.st.borrow_mut();
            // Of several copies of a document, the one used last is remembered.
            let mut tabs: Vec<&mut Tab> = st.tabs.iter_mut().collect();
            tabs.sort_by_key(|t| t.used);
            tabs.into_iter()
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
