//! Opening documents: file dialog, background loading, passwords, saved position.

use super::*;

pub(super) fn pdf_filters() -> gio::ListStore {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("PDF documents"));
    filter.add_mime_type("application/pdf");
    filter.add_suffix("pdf");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    filters
}

impl Window {
    // ------------------------------------------------------------ opening

    pub(super) fn open_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("Open PDF").modal(true).filters(&pdf_filters()).build();
        let w = self.weak();
        dialog.open(Some(&self.win), gio::Cancellable::NONE, move |res| {
            if let (Some(t), Ok(f)) = (w.upgrade(), res) {
                t.open(f);
            }
        });
    }

    pub(super) fn cancel_loading(&self) {
        self.cancel_loading_for(self.active_tab_id());
    }

    pub(super) fn cancel_loading_for(&self, tab_id: u64) {
        let (is_active, has_doc) = {
            let mut st = self.st.borrow_mut();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            if let Some(c) = tab.load_cancel.take() {
                c.cancel();
            }
            tab.load_gen += 1;
            tab.loading_visible = false;
            tab.loading_frac = None;
            (is_active, tab.has_doc())
        };
        if is_active {
            self.loading.set_visible(false);
            self.empty.set_visible(!has_doc);
        }
    }

    /// All I/O happens off the UI thread; slow mounts are cached locally.
    pub(super) fn open_in_specific_tab(self: &Rc<Self>, tab_id: u64, file: gio::File) {
        self.cancel_loading_for(tab_id);
        let handle = loader::start(file.uri().to_string());
        let key = file.uri().to_string();
        let (generation, is_active) = {
            let mut st = self.st.borrow_mut();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.load_gen += 1;
            tab.load_cancel = Some(handle.cancellable.clone());
            tab.loading_text = "Opening…".into();
            tab.loading_frac = None;
            (tab.load_gen, is_active)
        };
        if is_active {
            self.empty.set_visible(false);
            self.loading_label.set_text("Opening…");
            self.loading_bar.set_visible(false);
        }
        // Only show the overlay if opening takes a noticeable time.
        let w = self.weak();
        glib::timeout_add_local_once(Duration::from_millis(150), move || {
            if let Some(t) = w.upgrade() {
                let show = {
                    let mut st = t.st.borrow_mut();
                    let is_active = st.active_tab == tab_id;
                    if let Some(tab) = st.tab_mut(tab_id)
                        && tab.load_gen == generation
                        && tab.load_cancel.is_some()
                    {
                        tab.loading_visible = true;
                        is_active
                    } else {
                        false
                    }
                };
                if show {
                    t.loading.set_visible(true);
                }
            }
        });
        let w = self.weak();
        let rx = handle.rx;
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(t) = w.upgrade() else { return };
                let (valid, is_active) = {
                    let st = t.st.borrow();
                    let valid = st.tab(tab_id).is_some_and(|tab| tab.load_gen == generation);
                    (valid, st.active_tab == tab_id)
                };
                if !valid {
                    return;
                }
                match msg {
                    LoadMsg::Status(s) => {
                        if let Some(tab) = t.st.borrow_mut().tab_mut(tab_id) {
                            tab.loading_text = s.clone();
                        }
                        if is_active {
                            t.loading_label.set_text(&s);
                        }
                    }
                    LoadMsg::Progress { done, total } => {
                        let mb = |b: u64| b as f64 / 1048576.0;
                        let frac = (total > 0).then(|| done as f64 / total as f64);
                        if let Some(tab) = t.st.borrow_mut().tab_mut(tab_id) {
                            tab.loading_frac = frac;
                        }
                        if is_active {
                            t.loading_bar.set_visible(true);
                            if let Some(f) = frac {
                                t.loading_bar.set_fraction(f);
                                t.loading_bar.set_text(Some(&format!("{:.1} / {:.1} MB", mb(done), mb(total))));
                            } else {
                                t.loading_bar.pulse();
                                t.loading_bar.set_text(Some(&format!("{:.1} MB", mb(done))));
                            }
                        }
                    }
                    LoadMsg::Ready { local, name } => {
                        if let Some(tab) = t.st.borrow_mut().tab_mut(tab_id) {
                            tab.load_cancel = None;
                            tab.loading_visible = false;
                            tab.loading_frac = None;
                        }
                        if is_active {
                            t.loading.set_visible(false);
                        }
                        t.finish_open(tab_id, local, name, key.clone(), None);
                        return;
                    }
                    LoadMsg::Failed(e) => {
                        let has_doc = {
                            let mut st = t.st.borrow_mut();
                            let Some(tab) = st.tab_mut(tab_id) else { return };
                            tab.load_cancel = None;
                            tab.loading_visible = false;
                            tab.loading_frac = None;
                            tab.has_doc()
                        };
                        if is_active {
                            t.loading.set_visible(false);
                            t.empty.set_visible(!has_doc);
                        }
                        if e != "Cancelled" {
                            t.toast(&e);
                        }
                        return;
                    }
                }
            }
        });
    }

    pub(super) fn finish_open(self: &Rc<Self>, tab_id: u64, local: PathBuf, name: String, key: String, password: Option<String>) {
        let _t = Timer::new("finish_open");
        let Ok(uri) = glib::filename_to_uri(&local, None) else { return };
        let doc = match crate::render::open_doc(&uri, password.as_deref()) {
            Ok(d) => d,
            Err(e) if e.matches(poppler::Error::Encrypted) => {
                let w = self.weak();
                self.ask_password(password.is_some(), move |pw| {
                    let Some(t) = w.upgrade() else { return };
                    match pw {
                        Some(pw) => t.finish_open(tab_id, local.clone(), name.clone(), key.clone(), Some(pw)),
                        None => t.sync_empty_screen(),
                    }
                });
                return;
            }
            Err(e) => {
                self.toast(&format!("Cannot open “{name}”: {e}"));
                self.sync_empty_screen();
                return;
            }
        };
        self.save_position_for(tab_id);
        let (view, is_active) = {
            let st = self.st.borrow();
            let Some(tab) = st.tab(tab_id) else { return };
            (tab.view.clone(), st.active_tab == tab_id)
        };
        if is_active {
            self.tts.set_document(Some(doc.clone()));
        }
        self.clear_search_for(tab_id);
        let ds = store::doc(&key);
        let restore = (ds.last_opened > 0).then_some((ds.page, ds.frac));
        view.load(uri.as_str(), password.clone(), doc.clone(), restore, ds.zoom);
        view.set_rotation(ds.rotation);
        view.set_crop_margins(ds.crop_margins);
        if !is_active {
            view.suspend_rendering();
        } else {
            self.set_state("crop-margins", ds.crop_margins);
            self.thumbs.load(uri.as_str(), password.clone(), view.page_sizes(), ds.rotation);
        }
        {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.key = Some(key.clone());
            tab.local = Some(local);
            tab.password = password.clone();
            tab.pdf_highlights.clear();
            tab.tts_prompted = false;
        }
        self.read_pdf_highlights(tab_id, uri.to_string(), password);
        let doc_title = doc.title().map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
        // Drive files mounted via gvfs/FUSE are often named by their ID; prefer the PDF title.
        let looks_like_id = !name.contains('.') && !name.contains(' ') && name.len() >= 20;
        let name = match (&doc_title, looks_like_id) {
            (Some(t), true) => t.clone(),
            _ => name,
        };
        store::update_doc(&key, |d| {
            d.last_opened = store::now();
            d.name = name.clone();
        });
        self.refresh_recent();
        self.set_tab_title(tab_id, &name, doc_title.as_deref());
        if is_active {
            self.page_total.set_text(&format!("/ {}", doc.n_pages()));
            self.page_entry.set_text("1");
            self.empty.set_visible(false);
            self.invalidate_outline();
            self.sync_sidebar();
            self.refresh_bookmarks();
            self.refresh_highlights();
            self.update_doc_actions();
            self.update_tts_resume_button();
            view.grab_focus();
            if self.search_bar.is_search_mode() && !self.search_entry.text().is_empty() {
                self.start_search();
            }
        }
    }

    /// Read highlights stored in the PDF itself. This visits every page, so it
    /// runs on a background thread and the list is completed when it is done.
    fn read_pdf_highlights(self: &Rc<Self>, tab_id: u64, uri: String, password: Option<String>) {
        let Some(load_gen) = self.st.borrow().tab(tab_id).map(|t| t.load_gen) else { return };
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            if let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) {
                let _ = tx.send_blocking(pdf::document_highlights(&doc));
            }
        });
        let w = self.weak();
        glib::spawn_future_local(async move {
            let Ok(found) = rx.recv().await else { return };
            let Some(t) = w.upgrade().filter(|_| !found.is_empty()) else { return };
            let is_active = {
                let mut st = t.st.borrow_mut();
                let is_active = st.active_tab == tab_id;
                let Some(tab) = st.tab_mut(tab_id).filter(|t| t.load_gen == load_gen) else { return };
                tab.pdf_highlights = found;
                tab.ctx_hl = None; // indexes into the old list
                is_active
            };
            if is_active {
                t.refresh_highlights(); // other tabs refresh when switched to
            }
        });
    }

    /// Show the start screen unless the active tab has or is loading a document.
    fn sync_empty_screen(&self) {
        let empty = self.st.borrow().active().is_some_and(tabs::Tab::is_empty);
        self.empty.set_visible(empty);
    }

    pub(super) fn ask_password(self: &Rc<Self>, retry: bool, done: impl Fn(Option<String>) + 'static) {
        let dlg = gtk::Window::builder().transient_for(&self.win).modal(true).title("Password Required").resizable(false).build();
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(18).margin_bottom(18).margin_start(18).margin_end(18).build();
        b.append(&gtk::Label::new(Some(if retry { "Wrong password, try again:" } else { "This document is password protected:" })));
        let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
        b.append(&entry);
        let ok = gtk::Button::builder().label("Unlock").css_classes(["suggested-action"]).halign(gtk::Align::End).build();
        b.append(&ok);
        dlg.set_child(Some(&b));
        dlg.set_default_widget(Some(&ok));
        // `done` runs once, when the dialog closes: with the password after
        // Unlock, with None when it was dismissed.
        let answer: Rc<RefCell<Option<String>>> = Rc::default();
        let (d2, e2, a2) = (dlg.clone(), entry.clone(), answer.clone());
        ok.connect_clicked(move |_| {
            *a2.borrow_mut() = Some(e2.text().to_string());
            d2.close();
        });
        dlg.connect_close_request(move |_| {
            done(answer.take());
            glib::Propagation::Proceed
        });
        close_on_escape(&dlg);
        let ok2 = ok.clone();
        entry.connect_activate(move |_| ok2.emit_clicked());
        dlg.present();
    }

    pub(super) fn save_position_for(&self, tab_id: u64) {
        let (key, view) = {
            let st = self.st.borrow();
            let Some(tab) = st.tab(tab_id) else { return };
            let Some(key) = tab.key.clone() else { return };
            (key, tab.view.clone())
        };
        let (page, frac) = view.position();
        let zoom = (!view.is_fit_width()).then(|| view.zoom());
        store::update_doc(&key, |d| {
            d.page = page;
            d.frac = frac;
            d.zoom = zoom;
        });
    }
}
