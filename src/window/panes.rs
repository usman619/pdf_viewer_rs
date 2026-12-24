//! Split view: showing two or three tabs side by side, duplicating tabs,
//! dragging tabs around, and the menus for all of that.
//!
//! The active tab is the focused pane. Toolbar, sidebar, find bar and
//! shortcuts always act on it; the other panes only scroll and zoom under
//! the pointer until they are clicked.

use super::*;

const FULL: &str = "Split view holds up to 3 documents";

impl Window {
    /// Tabs on screen, left to right, with their widths.
    fn panes_on_screen(&self) -> (Vec<u64>, Vec<f64>) {
        let st = self.st.borrow();
        st.splits.panes(st.active_tab)
    }

    pub(super) fn is_on_screen(&self, id: u64) -> bool {
        self.panes_on_screen().0.contains(&id)
    }

    /// Apply the tab order and the active tab's split to the widgets. Tabs
    /// that go off screen stop rendering and reading aloud.
    pub(super) fn show_panes(self: &Rc<Self>) {
        let (ids, widths) = self.panes_on_screen();
        let reader = self.st.borrow().tts_tab;
        if self.tts.is_active() && reader.is_none_or(|t| !ids.contains(&t)) {
            self.tts.stop();
        }
        let (active, shown, hidden) = {
            let st = self.st.borrow();
            let shown: Vec<_> = ids.iter().filter_map(|&id| st.tab(id)).map(|t| (t.id, t.pane.clone(), t.pane_bar.clone(), t.view.clone())).collect();
            let hidden: Vec<PdfView> = st.tabs.iter().filter(|t| !ids.contains(&t.id)).map(|t| t.view.clone()).collect();
            (st.active_tab, shown, hidden)
        };
        for v in hidden {
            v.suspend_rendering();
        }
        let n = shown.len();
        for (id, _, bar, view) in &shown {
            bar.set_visible(n > 1);
            set_class(bar, "active-pane", *id == active);
            view.set_pane(*id == active, n);
        }
        self.panes.show(shown.iter().map(|s| s.1.clone().upcast()).collect(), widths);
        for (_, _, _, view) in &shown {
            view.resume_rendering();
        }
        self.sync_overlays();
        self.sync_tab_strip();
        self.sync_split_actions();
        self.limit_sidebar();
    }

    /// Order, grouping and page tags of the tab bar.
    pub(super) fn sync_tab_strip(&self) {
        let (visible, _) = self.panes_on_screen();
        let mut st = self.st.borrow_mut();
        let order = st.splits.arrange(&st.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        st.tabs.sort_by_key(|t| order.iter().position(|&o| o == t.id));
        let mut prev: Option<&gtk::Box> = None;
        for t in &st.tabs {
            if t.tab_widget.prev_sibling().as_ref() != prev.map(|p| p.upcast_ref()) {
                self.tab_strip.reorder_child_after(&t.tab_widget, prev);
            }
            prev = Some(&t.tab_widget);
            let group = st.splits.of(t.id).map(|s| &s.ids);
            let (first, last) = group.map_or((false, false), |g| (g.first() == Some(&t.id), g.last() == Some(&t.id)));
            let w = &t.tab_widget;
            set_class(w, "active-tab", t.id == st.active_tab);
            set_class(w, "split", group.is_some());
            set_class(w, "split-first", first);
            set_class(w, "split-last", last);
            set_class(w, "split-shown", group.is_some() && visible.contains(&t.id));
            // Copies of one document are told apart by their page.
            let copies = st.tabs.iter().filter(|o| o.key.is_some() && o.key == t.key).count();
            t.page_tag.set_visible(copies > 1);
        }
        // With a single document the bar is what one right-clicks or drags.
        self.tab_bar.set_visible(st.tabs.len() > 1 || st.tabs.iter().any(Tab::has_doc));
    }

    /// Show a tab's page number in its pane header and tab.
    pub(super) fn sync_page_labels(&self, id: u64, page: i32) {
        let st = self.st.borrow();
        if let Some(t) = st.tab(id) {
            t.pane_page.set_text(&format!("{} / {}", page + 1, t.view.n_pages()));
            t.page_tag.set_text(&format!("p. {}", page + 1));
        }
    }

    /// The start screen and the progress card belong to the active pane; the
    /// other panes get a short note instead.
    pub(super) fn sync_overlays(&self) {
        let ids = self.panes_on_screen().0;
        let st = self.st.borrow();
        for t in ids.iter().filter_map(|&id| st.tab(id)) {
            let active = t.id == st.active_tab;
            if active {
                for w in [&self.empty, &self.loading] {
                    let parent = w.parent().and_downcast::<gtk::Overlay>();
                    if parent.as_ref() != Some(&t.overlay) {
                        if let Some(old) = parent {
                            old.remove_overlay(w);
                        }
                        t.overlay.add_overlay(w);
                    }
                }
                self.empty.set_visible(t.is_empty());
                self.loading.set_visible(t.loading_visible);
                self.loading_label.set_text(&t.loading_text);
                self.loading_bar.set_visible(t.loading_frac.is_some());
                self.loading_bar.set_fraction(t.loading_frac.unwrap_or(0.0));
            }
            t.note.set_visible(!active && (t.is_empty() || t.loading_visible));
            t.note.set_text(if t.loading_visible { &t.loading_text } else { "No document open" });
        }
    }

    // ------------------------------------------------------------ commands

    /// Open another copy of a tab's document, on the page it shows, as a tab
    /// or in the pane to its right. Copies share bookmarks and highlights but
    /// have their own page, zoom, selection and search.
    pub(super) fn duplicate_tab(self: &Rc<Self>, id: u64, side_by_side: bool) {
        let source = {
            let st = self.st.borrow();
            st.tab(id).and_then(|t| Some((t.local.clone()?, t.name.clone(), t.key.clone()?, t.password.clone(), t.view.clone())))
        };
        let Some((local, name, key, password, view)) = source else { return };
        if side_by_side && !self.st.borrow().splits.has_room(id) {
            self.toast(FULL);
            return;
        }
        self.save_position_for(id);
        let copy = self.add_tab(Some(id));
        if side_by_side {
            self.st.borrow_mut().splits.join(copy, id, false);
        }
        self.finish_open(copy, local, name, key.clone(), password);
        let opened = {
            let mut st = self.st.borrow_mut();
            let embedded = st.tab(id).map(|t| t.pdf_highlights.clone()).unwrap_or_default();
            st.tab_mut(copy).filter(|t| t.has_doc()).map(|t| {
                t.pdf_highlights = embedded; // until they are read again
                t.view.clone()
            })
        };
        if let Some(new_view) = opened {
            // The stored values may come from yet another copy.
            new_view.set_rotation(view.rotation());
            new_view.set_crop_margins(view.crop_margins());
            self.refresh_page_highlights(&key);
            self.switch_tab(copy);
        } else {
            self.close_tab(copy); // the file is gone; a message was shown
        }
    }

    /// Tab to put next to `id` when none was named: the one used last,
    /// preferring tabs that are not in a split already.
    fn partner(&self, id: u64) -> Option<u64> {
        let st = self.st.borrow();
        st.tabs
            .iter()
            .filter(|t| t.id != id && t.has_doc() && !st.splits.together(t.id, id) && st.splits.has_room(t.id))
            .max_by_key(|t| (st.splits.of(t.id).is_none(), t.used))
            .map(|t| t.id)
    }

    /// Show tab `id` next to `target`, which becomes or stays visible.
    fn split_with(self: &Rc<Self>, id: u64, target: u64, before: bool) {
        {
            let mut st = self.st.borrow_mut();
            if !st.splits.join(id, target, before) {
                drop(st);
                self.toast(FULL);
                return;
            }
            // The split keeps the target's place in the tab bar.
            if let Some(from) = st.tabs.iter().position(|t| t.id == id) {
                let tab = st.tabs.remove(from);
                let at = st.tabs.iter().position(|t| t.id == target).map_or(st.tabs.len(), |p| p + 1);
                st.tabs.insert(at, tab);
            }
        }
        self.activate_pane(id);
    }

    /// Make `id` active and refresh the panes, even if it was active before.
    fn activate_pane(self: &Rc<Self>, id: u64) {
        if self.active_tab_id() == id {
            self.show_panes();
        } else {
            self.switch_tab(id);
        }
    }

    /// Move a tab out of its split; whoever was active stays active.
    fn take_out(self: &Rc<Self>, id: u64) {
        self.st.borrow_mut().splits.leave(id);
        self.show_panes();
        self.keep_focus();
    }

    /// After panes went away: keyboard input goes to the active document,
    /// unless the user is typing in an entry.
    pub(super) fn keep_focus(&self) {
        let typing = gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|f| f.is::<gtk::Text>());
        if !typing && self.has_doc() {
            self.active_view().grab_focus();
        }
    }

    /// Don't let the sidebar push panes out of the window.
    pub(super) fn limit_sidebar(&self) {
        let most = self.paned.width() - self.panes.measure(gtk::Orientation::Horizontal, -1).0.max(split::MIN_PANE);
        if self.sidebar.is_visible() && most >= 240 && self.paned.position() > most {
            self.paned.set_position(most);
        }
    }

    /// Ask for a file and show it next to the active tab.
    fn open_beside_dialog(self: &Rc<Self>) {
        let w = self.weak();
        self.pick_file(move |f| {
            let Some(t) = w.upgrade() else { return };
            let target = t.active_tab_id();
            if t.st.borrow().active().is_some_and(Tab::is_empty) {
                t.open_in_specific_tab(target, f);
                return;
            }
            if !t.st.borrow().splits.has_room(target) {
                t.toast(FULL);
                return;
            }
            t.save_copies(f.uri().as_str());
            let id = t.add_tab(Some(target));
            t.split_with(id, target, false);
            t.open_in_specific_tab(id, f);
        });
    }

    /// Move the focus to the next (+1) or previous (-1) pane.
    fn focus_pane(self: &Rc<Self>, delta: isize) {
        let (ids, _) = self.panes_on_screen();
        let cur = ids.iter().position(|&i| i == self.active_tab_id()).unwrap_or(0) as isize;
        self.switch_tab(ids[(cur + delta).rem_euclid(ids.len() as isize) as usize]);
    }

    pub(super) fn setup_pane_actions(self: &Rc<Self>) {
        // Each command exists for the active tab and, with a tab id as its
        // parameter, for the tab menu.
        let both = |name: &str, f: fn(&Rc<Self>, u64)| {
            self.action(name, move |t| f(t, t.active_tab_id()));
            let a = gio::SimpleAction::new(&format!("{name}-of"), Some(glib::VariantTy::UINT64));
            let w = self.weak();
            a.connect_activate(move |_, id| {
                if let (Some(t), Some(id)) = (w.upgrade(), id.and_then(|v| v.get::<u64>())) {
                    f(&t, id);
                }
            });
            self.win.add_action(&a);
        };
        both("duplicate-tab", |t, id| t.duplicate_tab(id, false));
        both("split-same", |t, id| t.duplicate_tab(id, true));
        both("split-out", |t, id| t.take_out(id));
        both("close-tab", |t, id| t.close_tab(id));
        both("split-left", |t, id| {
            t.st.borrow_mut().splits.shift(id, -1);
            t.show_panes();
        });
        both("split-right", |t, id| {
            t.st.borrow_mut().splits.shift(id, 1);
            t.show_panes();
        });
        both("split-with", |t, id| t.split_with(id, t.active_tab_id(), false));
        self.action("split-open", |t| t.open_beside_dialog());
        self.action("split-equal", |t| t.panes.equalize());
        self.action("split-separate", |t| {
            let id = t.active_tab_id();
            t.st.borrow_mut().splits.separate(id);
            t.show_panes();
        });
        self.action("pane-next", |t| t.focus_pane(1));
        self.action("pane-prev", |t| t.focus_pane(-1));

        let w = self.weak();
        self.panes.connect_resized(move |widths| {
            if let Some(t) = w.upgrade() {
                let mut st = t.st.borrow_mut();
                let id = st.active_tab;
                st.splits.set_widths(id, widths);
            }
        });
        let w = self.weak();
        self.paned.connect_position_notify(move |_| {
            if let Some(t) = w.upgrade() {
                t.limit_sidebar();
            }
        });
        // The window got narrower; this is reported during layout.
        let w = self.weak();
        self.paned.connect_max_position_notify(move |_| {
            let w = w.clone();
            glib::idle_add_local_once(move || {
                if let Some(t) = w.upgrade() {
                    t.limit_sidebar();
                }
            });
        });
        self.setup_tab_drops();
    }

    /// Enable the split commands that make sense for the active tab.
    pub(super) fn sync_split_actions(&self) {
        let (split, room) = {
            let st = self.st.borrow();
            (st.splits.of(st.active_tab).is_some(), st.splits.has_room(st.active_tab))
        };
        let has = self.has_doc();
        self.set_enabled("duplicate-tab", has);
        self.set_enabled("split-same", has && room);
        self.set_enabled("split-open", room);
        for a in ["split-out", "split-left", "split-right", "split-equal", "split-separate", "pane-next", "pane-prev"] {
            self.set_enabled(a, split);
        }
    }

    // ------------------------------------------------------------ menus

    /// Name of a tab for menus; copies of one document also get their page.
    fn menu_name(st: &WinSt, t: &Tab) -> String {
        let name = recent::format_recent_menu_label(&t.name, 34);
        let copies = st.tabs.iter().filter(|o| o.key.is_some() && o.key == t.key).count();
        if copies > 1 { format!("{name} (p. {})", t.view.current_page() + 1) } else { name }
    }

    /// Fill the "Split View" menu for the current state.
    pub(super) fn refresh_split_menu(&self) {
        let menu = &self.split_menu;
        menu.remove_all();
        let st = self.st.borrow();
        let add = gio::Menu::new();
        add.append(Some("This Document Side by Side"), Some("win.split-same"));
        add.append(Some("Open File Beside…"), Some("win.split-open"));
        menu.append_section(None, &add);
        let split = st.splits.of(st.active_tab).is_some();
        if st.splits.has_room(st.active_tab) {
            let others = gio::Menu::new();
            for t in st.tabs.iter().filter(|t| t.id != st.active_tab && !st.splits.together(t.id, st.active_tab)) {
                others.append_item(&item(&Self::menu_name(&st, t), "win.split-with-of", t.id));
            }
            if others.n_items() > 0 {
                menu.append_section(Some("Show Beside"), &others);
            }
        }
        if split {
            let m = gio::Menu::new();
            m.append(Some("Next Pane"), Some("win.pane-next"));
            m.append(Some("Move Pane Left"), Some("win.split-left"));
            m.append(Some("Move Pane Right"), Some("win.split-right"));
            m.append(Some("Equal Widths"), Some("win.split-equal"));
            menu.append_section(None, &m);
            let m = gio::Menu::new();
            m.append(Some("Move Pane to Its Own Tab"), Some("win.split-out"));
            m.append(Some("Separate All Panes"), Some("win.split-separate"));
            menu.append_section(None, &m);
        }
    }

    /// Right-click menu of a tab or pane header.
    fn show_tab_menu(&self, id: u64, from: &gtk::Widget, x: f64, y: f64) {
        let menu = gio::Menu::new();
        {
            let st = self.st.borrow();
            let Some(tab) = st.tab(id) else { return };
            let active = st.active_tab;
            let m = gio::Menu::new();
            if tab.has_doc() {
                m.append_item(&item("Duplicate Tab", "win.duplicate-tab-of", id));
            }
            if tab.has_doc() && st.splits.has_room(id) {
                m.append_item(&item("Duplicate Side by Side", "win.split-same-of", id));
            }
            if id == active {
                // Bring another tab next to this one.
                if st.splits.has_room(id)
                    && let Some(p) = self.partner(id).and_then(|p| st.tab(p))
                {
                    m.append_item(&item(&format!("Show Beside {}", Self::menu_name(&st, p)), "win.split-with-of", p.id));
                }
            } else if !st.splits.together(id, active) && st.splits.has_room(active)
                && let Some(a) = st.active()
            {
                m.append_item(&item(&format!("Show Beside {}", Self::menu_name(&st, a)), "win.split-with-of", id));
            }
            menu.append_section(None, &m);
            if let Some(s) = st.splits.of(id) {
                let m = gio::Menu::new();
                if s.ids.first() != Some(&id) {
                    m.append_item(&item("Move Pane Left", "win.split-left-of", id));
                }
                if s.ids.last() != Some(&id) {
                    m.append_item(&item("Move Pane Right", "win.split-right-of", id));
                }
                m.append_item(&item("Move to Its Own Tab", "win.split-out-of", id));
                menu.append_section(None, &m);
            }
            let m = gio::Menu::new();
            m.append_item(&item("Close Tab", "win.close-tab-of", id));
            menu.append_section(None, &m);
        }
        let Some(root) = self.tab_menu.parent() else { return };
        let at = from.compute_point(&root, &gtk::graphene::Point::new(x as f32, y as f32));
        let (x, y) = at.map_or((0, 0), |p| (p.x() as i32, p.y() as i32));
        self.tab_menu.set_menu_model(Some(&menu));
        self.tab_menu.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        self.tab_menu.popup();
    }

    // ------------------------------------------------------------ pointer input

    /// Clicks and dragging, shared by a tab and its pane header.
    pub(super) fn attach_tab_input(self: &Rc<Self>, widget: &gtk::Box, id: u64) {
        let on_click = |button: u32, f: fn(&Rc<Self>, u64)| {
            let g = gtk::GestureClick::builder().button(button).build();
            let w = self.weak();
            g.connect_released(move |_, _, _, _| {
                if let Some(t) = w.upgrade() {
                    f(&t, id);
                }
            });
            widget.add_controller(g);
        };
        on_click(1, |t, id| t.switch_tab(id));
        on_click(2, |t, id| t.close_tab(id));

        let right = gtk::GestureClick::builder().button(3).build();
        let w = self.weak();
        right.connect_pressed(move |g, _, x, y| {
            if let (Some(t), Some(from)) = (w.upgrade(), g.widget()) {
                t.show_tab_menu(id, &from, x, y);
            }
        });
        widget.add_controller(right);

        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&id.to_value())));
        let w = self.weak();
        drag.connect_drag_begin(move |s, _| {
            if let Some(t) = w.upgrade() {
                t.st.borrow_mut().dragging = Some(id);
            }
            s.set_icon(Some(&gtk::WidgetPaintable::new(s.widget().as_ref())), 0, 0);
        });
        let w = self.weak();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(t) = w.upgrade() {
                t.end_tab_drag();
            }
        });
        widget.add_controller(drag);
    }

    fn end_tab_drag(&self) {
        self.st.borrow_mut().dragging = None;
        self.panes.set_hint(None);
        self.mark_drop_place(None);
    }

    /// Where a tab dragged over the pages would go: the hint for the split
    /// container, and the pane to join. That is the dragged tab itself when it
    /// fills the window: it then shares it with another tab or its own copy.
    fn drop_target(&self, x: f64) -> Option<((usize, bool), u64)> {
        let at = self.panes.pane_at(x)?;
        let st = self.st.borrow();
        let dragged = st.dragging?;
        let target = *st.splits.panes(st.active_tab).0.get(at.0)?;
        let ok = if target == dragged {
            st.splits.of(dragged).is_none() && st.tab(dragged).is_some_and(Tab::has_doc)
        } else {
            st.splits.together(target, dragged) || st.splits.has_room(target)
        };
        ok.then_some((at, target))
    }

    /// Tab the dragged one would be inserted before (`None`: after the last).
    fn strip_place(&self, x: f64) -> Option<u64> {
        let st = self.st.borrow();
        st.tabs
            .iter()
            .find(|t| t.tab_widget.compute_bounds(&self.tab_strip).is_some_and(|b| x < (b.x() + b.width() / 2.0) as f64))
            .map(|t| t.id)
    }

    fn mark_drop_place(&self, place: Option<Option<u64>>) {
        let st = self.st.borrow();
        let last = st.tabs.last().map(|t| t.id);
        for t in &st.tabs {
            set_class(&t.tab_widget, "drop-before", place == Some(Some(t.id)));
            set_class(&t.tab_widget, "drop-after", place == Some(None) && last == Some(t.id));
        }
    }

    fn setup_tab_drops(self: &Rc<Self>) {
        // Onto the pages: show side by side.
        let drop = gtk::DropTarget::new(glib::Type::U64, gdk::DragAction::MOVE);
        let w = self.weak();
        drop.connect_motion(move |_, x, _| {
            let Some(t) = w.upgrade() else { return gdk::DragAction::empty() };
            let at = t.drop_target(x).map(|d| d.0);
            t.panes.set_hint(at);
            if at.is_some() { gdk::DragAction::MOVE } else { gdk::DragAction::empty() }
        });
        let w = self.weak();
        drop.connect_leave(move |_| {
            if let Some(t) = w.upgrade() {
                t.panes.set_hint(None);
            }
        });
        let w = self.weak();
        drop.connect_drop(move |_, _, x, _| {
            let Some(t) = w.upgrade() else { return false };
            let (place, id) = (t.drop_target(x), t.st.borrow().dragging);
            t.end_tab_drag();
            let (Some(((_, before), target)), Some(id)) = (place, id) else { return false };
            match t.partner(id).filter(|_| target == id) {
                Some(other) => t.split_with(id, other, before),
                None if target == id => t.duplicate_tab(id, true),
                None => t.split_with(id, target, before),
            }
            true
        });
        self.panes.add_controller(drop);

        // Onto the tab bar: reorder, or take out of a split.
        let drop = gtk::DropTarget::new(glib::Type::U64, gdk::DragAction::MOVE);
        let w = self.weak();
        drop.connect_motion(move |_, x, _| {
            if let Some(t) = w.upgrade() {
                t.mark_drop_place(Some(t.strip_place(x)));
            }
            gdk::DragAction::MOVE
        });
        let w = self.weak();
        drop.connect_leave(move |_| {
            if let Some(t) = w.upgrade() {
                t.mark_drop_place(None);
            }
        });
        let w = self.weak();
        drop.connect_drop(move |_, _, x, _| {
            let Some(t) = w.upgrade() else { return false };
            let (place, id) = (t.strip_place(x), t.st.borrow().dragging);
            t.end_tab_drag();
            let Some(id) = id else { return false };
            {
                let mut st = t.st.borrow_mut();
                let tabs: Vec<u64> = st.tabs.iter().map(|t| t.id).collect();
                let order = st.splits.drop_tab(&tabs, id, place);
                st.tabs.sort_by_key(|t| order.iter().position(|&o| o == t.id));
            }
            t.show_panes();
            true
        });
        self.tab_strip.add_controller(drop);
    }
}

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

/// Menu entry whose action takes a tab id.
fn item(label: &str, action: &str, id: u64) -> gio::MenuItem {
    let it = gio::MenuItem::new(Some(label), None);
    it.set_action_and_target_value(Some(action), Some(&id.to_variant()));
    it
}
