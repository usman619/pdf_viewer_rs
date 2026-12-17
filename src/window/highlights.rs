//! Highlight UI: color pickers, note editor, sidebar rows, and "Save Copy with Highlights…".

use super::*;
use crate::highlights::{self, HighlightColor, HighlightEntry, HighlightSource};

pub(super) const HIGHLIGHT_CSS: &str = r#"
.hl-bar { padding: 4px 8px; }
.hl-dot { min-width: 12px; min-height: 12px; border-radius: 99px; border: 1px solid alpha(currentColor, 0.25); }
.hl-swatch { min-width: 18px; min-height: 18px; padding: 0; border-radius: 99px; border: 2px solid transparent; }
.hl-swatch:checked { border-color: @theme_fg_color; }
.hl-color-btn { min-width: 0; min-height: 0; padding: 4px; }
.hl-note { font-style: italic; font-size: 0.8em; }
.hl-badge { font-size: 0.72em; padding: 1px 4px; }
.hl-yellow { background-color: #f5d000; }
.hl-green { background-color: #4cd964; }
.hl-blue { background-color: #4da6ff; }
.hl-pink { background-color: #ff69b4; }
.hl-orange { background-color: #ff9500; }
"#;

pub(super) fn load_highlight_css() {
    let p = gtk::CssProvider::new();
    p.load_from_string(HIGHLIGHT_CSS);
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

fn color_dot(color: HighlightColor) -> gtk::Box {
    gtk::Box::builder()
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .css_classes(["hl-dot", color.css_class()])
        .build()
}

/// Build the Highlights sidebar tab: active color swatch bar + Save Copy button + list.
pub(super) fn build_highlights_pane(hl_list: &gtk::ListBox) -> gtk::Box {
    let bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(5)
        .css_classes(["hl-bar"])
        .build();
    for c in HighlightColor::ALL {
        let btn = gtk::ToggleButton::builder()
            .tooltip_text(format!("Highlight color: {}", c.label()))
            .valign(gtk::Align::Center)
            .css_classes(["hl-swatch", c.css_class()])
            .build();
        btn.set_action_name(Some("win.highlight-color"));
        btn.set_action_target_value(Some(&c.id().to_variant()));
        bar.append(&btn);
    }
    let spacer = gtk::Box::builder().hexpand(true).build();
    bar.append(&spacer);
    let save_btn = gtk::Button::builder()
        .icon_name("document-save-as-symbolic")
        .tooltip_text("Save Copy with Highlights… (Ctrl+Shift+S)")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    save_btn.set_action_name(Some("win.save-highlights"));
    bar.append(&save_btn);

    let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
    pane.append(&bar);
    pane.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    pane.append(&scrolled(hl_list));
    pane
}

/// Build a submenu with the 5 highlight colors bound to `action_name`.
pub(super) fn color_submenu(action_name: &str) -> gio::Menu {
    let sub = gio::Menu::new();
    for c in HighlightColor::ALL {
        let item = gio::MenuItem::new(Some(c.label()), None);
        item.set_action_and_target_value(Some(action_name), Some(&c.id().to_variant()));
        sub.append_item(&item);
    }
    sub
}

impl Window {
    pub(super) fn setup_highlight_actions(self: &Rc<Self>, init_color: HighlightColor) {
        let color_action = gio::SimpleAction::new_stateful(
            "highlight-color",
            Some(glib::VariantTy::STRING),
            &init_color.id().to_variant(),
        );
        color_action.connect_activate(|a, param| {
            if let Some(id) = param.and_then(|v| v.str())
                && let Some(c) = HighlightColor::from_id(id)
            {
                a.set_state(&c.id().to_variant());
                store::update_settings(|s| s.highlight_color = c);
            }
        });
        self.win.add_action(&color_action);

        let recolor = gio::SimpleAction::new("recolor-highlight", Some(glib::VariantTy::STRING));
        let w = self.weak();
        recolor.connect_activate(move |_, param| {
            let Some(t) = w.upgrade() else { return };
            let Some(color) = param.and_then(|v| v.str()).and_then(HighlightColor::from_id) else { return };
            let store_idx = t.ctx_store_highlight();
            if let Some(i) = store_idx {
                t.set_highlight_color(i, color);
            }
        });
        self.win.add_action(&recolor);

        self.action("edit-highlight-note", |t| {
            if let Some(i) = t.ctx_store_highlight() {
                t.edit_highlight_note_dialog(i);
            }
        });

        self.action("save-highlights", |t| t.save_highlights_dialog());
    }

    pub(super) fn ctx_store_highlight(&self) -> Option<usize> {
        let st = self.st.borrow();
        let tab = st.active()?;
        let idx = tab.ctx_hl?;
        match tab.hl_entries.get(idx)?.source {
            HighlightSource::Store(i) => Some(i),
            HighlightSource::Embedded => None,
        }
    }

    pub(super) fn set_highlight_color(self: &Rc<Self>, store_idx: usize, color: HighlightColor) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        store::update_doc(&key, |d| {
            if let Some(h) = d.highlights.get_mut(store_idx) {
                h.color = color;
            }
        });
        self.refresh_highlights();
    }

    pub(super) fn set_highlight_note(self: &Rc<Self>, store_idx: usize, note: String) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        store::update_doc(&key, |d| {
            if let Some(h) = d.highlights.get_mut(store_idx) {
                h.note = note;
            }
        });
        self.refresh_highlights();
    }

    pub(super) fn edit_highlight_note_dialog(self: &Rc<Self>, store_idx: usize) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let Some(hl) = store::doc(&key).highlights.get(store_idx).cloned() else { return };

        let dlg = gtk::Window::builder()
            .transient_for(&self.win)
            .modal(true)
            .title("Highlight Note")
            .resizable(false)
            .default_width(360)
            .build();
        let box_v = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let snippet: String = hl.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72).collect();
        if !snippet.is_empty() {
            box_v.append(
                &gtk::Label::builder()
                    .label(format!("“{snippet}”"))
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["dim-label"])
                    .build(),
            );
        }

        let entry = gtk::Entry::builder()
            .text(&hl.note)
            .placeholder_text("Add a short note…")
            .activates_default(true)
            .build();
        box_v.append(&entry);

        let buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        let save = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).build();
        buttons.append(&cancel);
        buttons.append(&save);
        box_v.append(&buttons);

        dlg.set_child(Some(&box_v));
        dlg.set_default_widget(Some(&save));

        let d_cancel = dlg.clone();
        cancel.connect_clicked(move |_| d_cancel.close());

        let w = self.weak();
        let d_save = dlg.clone();
        let e_save = entry.clone();
        save.connect_clicked(move |_| {
            let note = e_save.text().trim().to_string();
            d_save.close();
            if let Some(t) = w.upgrade() {
                t.set_highlight_note(store_idx, note);
            }
        });
        let save_act = save.clone();
        entry.connect_activate(move |_| save_act.emit_clicked());

        let keys = gtk::EventControllerKey::new();
        let d_esc = dlg.clone();
        keys.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                d_esc.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        dlg.add_controller(keys);

        dlg.present();
        entry.grab_focus();
    }

    /// Build a single sidebar row for either a `store` highlight or an embedded PDF highlight.
    pub(super) fn highlight_row(self: &Rc<Self>, entry: &HighlightEntry) -> gtk::Box {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();

        let clean_text: String = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let snippet: String = clean_text.chars().take(64).collect();
        let title = if snippet.is_empty() {
            format!("p. {} · Highlight", entry.page + 1)
        } else {
            format!("p. {} · {snippet}", entry.page + 1)
        };
        let note = entry.note.trim();

        let mut tip = if clean_text.is_empty() {
            format!("Page {}", entry.page + 1)
        } else {
            format!("Page {}: {clean_text}", entry.page + 1)
        };
        if !note.is_empty() {
            tip.push_str(&format!("\n\nNote: {note}"));
        }
        if matches!(entry.source, HighlightSource::Embedded) {
            tip.push_str("\n(Embedded in PDF)");
        }
        row.set_tooltip_text(Some(&tip));

        match entry.source {
            HighlightSource::Store(store_idx) => {
                let pop = gtk::Popover::new();
                let swatches = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .build();
                for c in HighlightColor::ALL {
                    let b = gtk::Button::builder()
                        .tooltip_text(c.label())
                        .css_classes(["hl-swatch", c.css_class()])
                        .build();
                    let w = self.weak();
                    let p2 = pop.clone();
                    b.connect_clicked(move |_| {
                        p2.popdown();
                        let w2 = w.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(t) = w2.upgrade() {
                                t.set_highlight_color(store_idx, c);
                            }
                        });
                    });
                    swatches.append(&b);
                }
                pop.set_child(Some(&swatches));
                let col_btn = gtk::MenuButton::builder()
                    .child(&color_dot(entry.color))
                    .popover(&pop)
                    .tooltip_text("Change highlight color")
                    .css_classes(["flat", "hl-color-btn"])
                    .valign(gtk::Align::Center)
                    .build();
                row.append(&col_btn);
            }
            HighlightSource::Embedded => {
                let dot = color_dot(entry.color);
                dot.set_margin_start(4);
                dot.set_margin_end(4);
                row.append(&dot);
            }
        }

        let text_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text_box.append(
            &gtk::Label::builder()
                .label(&title)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        if !note.is_empty() {
            text_box.append(
                &gtk::Label::builder()
                    .label(note)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["dim-label", "hl-note"])
                    .build(),
            );
        }
        row.append(&text_box);

        match entry.source {
            HighlightSource::Store(store_idx) => {
                let note_btn = gtk::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .css_classes(["flat"])
                    .tooltip_text(if note.is_empty() { "Add note" } else { "Edit note" })
                    .valign(gtk::Align::Center)
                    .build();
                let w = self.weak();
                note_btn.connect_clicked(move |_| {
                    if let Some(t) = w.upgrade() {
                        t.edit_highlight_note_dialog(store_idx);
                    }
                });
                row.append(&note_btn);

                let del = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .css_classes(["flat"])
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .build();
                let w = self.weak();
                del.connect_clicked(move |_| {
                    let w2 = w.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(t) = w2.upgrade() {
                            t.remove_highlight(store_idx);
                        }
                    });
                });
                row.append(&del);
            }
            HighlightSource::Embedded => {
                row.append(
                    &gtk::Label::builder()
                        .label("PDF")
                        .css_classes(["dim-label", "hl-badge"])
                        .valign(gtk::Align::Center)
                        .build(),
                );
            }
        }

        row
    }

    pub(super) fn save_highlights_dialog(self: &Rc<Self>) {
        let (local, key, password, display_name) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            let (Some(local), Some(key)) = (tab.local.clone(), tab.key.clone()) else { return };
            (local, key, tab.password.clone(), tab.name.clone())
        };

        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF documents"));
        filter.add_mime_type("application/pdf");
        filter.add_suffix("pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);

        let initial_name = highlights::suggested_export_name(&display_name);
        let mut builder = gtk::FileDialog::builder()
            .title("Save Copy with Highlights")
            .modal(true)
            .initial_name(&initial_name)
            .filters(&filters);
        let cache_dir = glib::user_cache_dir().join("pdfv").join("docs");
        if !local.starts_with(&cache_dir)
            && let Some(parent) = local.parent()
        {
            builder = builder.initial_folder(&gio::File::for_path(parent));
        }
        let dialog = builder.build();

        let w = self.weak();
        dialog.save(Some(&self.win), gio::Cancellable::NONE, move |res| {
            let (Some(t), Ok(file)) = (w.upgrade(), res) else { return };
            let dest_uri = file.uri().to_string();
            let user_hls = store::doc(&key).highlights;
            let local = local.clone();
            let password = password.clone();
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let r = pdf::save_copy_with_highlights(&local, password.as_deref(), &dest_uri, &user_hls);
                let _ = tx.send_blocking(r);
            });
            let w2 = t.weak();
            glib::spawn_future_local(async move {
                if let (Some(t), Ok(res)) = (w2.upgrade(), rx.recv().await) {
                    match res {
                        Ok(0) => t.toast("Saved copy"),
                        Ok(1) => t.toast("Saved copy with 1 highlight"),
                        Ok(n) => t.toast(&format!("Saved copy with {n} highlights")),
                        Err(e) => t.toast(&e),
                    }
                }
            });
        });
    }
}
