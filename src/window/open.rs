//! Opening documents: file dialog, background loading, passwords, saved position.

use super::*;

impl Window {
    // ------------------------------------------------------------ opening

    pub(super) fn open_dialog(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF documents"));
        filter.add_mime_type("application/pdf");
        filter.add_suffix("pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder().title("Open PDF").modal(true).filters(&filters).build();
        let w = self.weak();
        dialog.open(Some(&self.win), gio::Cancellable::NONE, move |res| {
            if let (Some(t), Ok(f)) = (w.upgrade(), res) {
                t.open(f);
            }
        });
    }

    pub(super) fn cancel_loading(&self) {
        let mut st = self.st.borrow_mut();
        if let Some(c) = st.load_cancel.take() {
            c.cancel();
        }
        st.load_gen += 1;
        drop(st);
        self.loading.set_visible(false);
        self.empty.set_visible(!self.has_doc());
    }

    /// Open any gio::File (local path, file:// or gvfs URI like google-drive://).
    /// All I/O happens off the UI thread; slow mounts are cached locally.
    pub fn open(self: &Rc<Self>, file: gio::File) {
        self.cancel_loading();
        let handle = loader::start(file.uri().to_string());
        let key = file.uri().to_string();
        let generation = {
            let mut st = self.st.borrow_mut();
            st.load_gen += 1;
            st.load_cancel = Some(handle.cancellable.clone());
            st.load_gen
        };
        self.empty.set_visible(false);
        self.loading_label.set_text("Opening…");
        self.loading_bar.set_visible(false);
        // Only show the overlay if opening takes a noticeable time.
        let w = self.weak();
        glib::timeout_add_local_once(Duration::from_millis(150), move || {
            if let Some(t) = w.upgrade() {
                let st = t.st.borrow();
                if st.load_gen == generation && st.load_cancel.is_some() {
                    t.loading.set_visible(true);
                }
            }
        });
        let w = self.weak();
        let rx = handle.rx;
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(t) = w.upgrade() else { return };
                if t.st.borrow().load_gen != generation {
                    return;
                }
                match msg {
                    LoadMsg::Status(s) => t.loading_label.set_text(&s),
                    LoadMsg::Progress { done, total } => {
                        t.loading_bar.set_visible(true);
                        let mb = |b: u64| b as f64 / 1048576.0;
                        if total > 0 {
                            t.loading_bar.set_fraction(done as f64 / total as f64);
                            t.loading_bar.set_text(Some(&format!("{:.1} / {:.1} MB", mb(done), mb(total))));
                        } else {
                            t.loading_bar.pulse();
                            t.loading_bar.set_text(Some(&format!("{:.1} MB", mb(done))));
                        }
                    }
                    LoadMsg::Ready { local, name } => {
                        t.st.borrow_mut().load_cancel = None;
                        t.loading.set_visible(false);
                        t.finish_open(local, name, key.clone(), None);
                        return;
                    }
                    LoadMsg::Failed(e) => {
                        t.st.borrow_mut().load_cancel = None;
                        t.loading.set_visible(false);
                        t.empty.set_visible(!t.has_doc());
                        if e != "Cancelled" {
                            t.toast(&e);
                        }
                        return;
                    }
                }
            }
        });
    }

    pub(super) fn finish_open(self: &Rc<Self>, local: PathBuf, name: String, key: String, password: Option<String>) {
        let Ok(uri) = glib::filename_to_uri(&local, None) else { return };
        let doc = match crate::render::open_doc(&uri, password.as_deref()) {
            Ok(d) => d,
            Err(e) if e.matches(poppler::Error::Encrypted) => {
                let w = self.weak();
                self.ask_password(password.is_some(), move |pw| {
                    if let Some(t) = w.upgrade() {
                        t.finish_open(local.clone(), name.clone(), key.clone(), Some(pw));
                    }
                });
                return;
            }
            Err(e) => {
                self.toast(&format!("Cannot open “{name}”: {e}"));
                return;
            }
        };
        self.save_position();
        self.tts.set_document(Some(doc.clone()));
        self.clear_search();
        let ds = store::doc(&key);
        let restore = (ds.last_opened > 0).then_some((ds.page, ds.frac));
        self.view.load(uri.as_str(), password.clone(), doc.clone(), restore, ds.zoom);
        self.view.set_rotation(ds.rotation);
        if let Some(a) = self.win.lookup_action("crop-margins").and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
            a.set_state(&ds.crop_margins.to_variant());
        }
        self.view.set_crop_margins(ds.crop_margins);
        self.thumbs.load(uri.as_str(), password.clone(), &doc, ds.rotation);
        self.sync_thumbs_active();
        {
            let mut st = self.st.borrow_mut();
            st.key = Some(key.clone());
            st.local = Some(local);
            st.password = password;
        }
        store::update_doc(&key, |d| d.last_opened = store::now());
        let doc_title = doc.title().map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
        // Drive files mounted via gvfs/FUSE are often named by their ID; prefer the PDF title.
        let looks_like_id = !name.contains('.') && !name.contains(' ') && name.len() >= 20;
        let name = match (&doc_title, looks_like_id) {
            (Some(t), true) => t.clone(),
            _ => name,
        };
        self.title.set_text(&name);
        self.title.set_tooltip_text(doc_title.as_deref());
        self.win.set_title(Some(&format!("{name} — PDF Viewer")));
        self.page_total.set_text(&format!("/ {}", doc.n_pages()));
        self.page_entry.set_text("1");
        self.empty.set_visible(false);
        self.build_outline(&doc);
        self.refresh_bookmarks();
        self.refresh_highlights();
        self.update_doc_actions();
        self.view.grab_focus();
        if self.search_bar.is_search_mode() && !self.search_entry.text().is_empty() {
            self.start_search();
        }
    }

    pub(super) fn ask_password(self: &Rc<Self>, retry: bool, done: impl Fn(String) + 'static) {
        let dlg = gtk::Window::builder().transient_for(&self.win).modal(true).title("Password Required").resizable(false).build();
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(18).margin_bottom(18).margin_start(18).margin_end(18).build();
        b.append(&gtk::Label::new(Some(if retry { "Wrong password, try again:" } else { "This document is password protected:" })));
        let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
        b.append(&entry);
        let ok = gtk::Button::builder().label("Unlock").css_classes(["suggested-action"]).halign(gtk::Align::End).build();
        b.append(&ok);
        dlg.set_child(Some(&b));
        dlg.set_default_widget(Some(&ok));
        let done = Rc::new(done);
        let (d2, e2) = (dlg.clone(), entry.clone());
        ok.connect_clicked(move |_| {
            let pw = e2.text().to_string();
            d2.close();
            done(pw);
        });
        let ok2 = ok.clone();
        entry.connect_activate(move |_| ok2.emit_clicked());
        dlg.present();
    }

    pub(super) fn save_position(&self) {
        let Some(key) = self.st.borrow().key.clone() else { return };
        let (page, frac) = self.view.position();
        let zoom = (!self.view.is_fit_width()).then(|| self.view.zoom());
        store::update_doc(&key, |d| {
            d.page = page;
            d.frac = frac;
            d.zoom = zoom;
        });
    }
}
