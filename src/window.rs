//! Main window: header bar, sidebar (contents / bookmarks / highlights),
//! find bar, read-aloud bar, loading overlay and all actions.

use crate::pdf::{self, RectF};
use crate::store::{self, Bookmark, Highlight};
use crate::tts::{self, Status, Tts};
use crate::view::{PdfView, DPI_SCALE};
use crate::loader::{self, LoadMsg};
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct Search {
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
    hits: Vec<(i32, RectF)>,
    cur: Option<usize>,
    done: bool,
}

#[derive(Default)]
struct WinSt {
    key: Option<String>,
    local: Option<PathBuf>,
    password: Option<String>,
    outline: Vec<Option<pdf::Dest>>,
    load_cancel: Option<gio::Cancellable>,
    load_gen: u64,
    search: Search,
    ctx: Option<(i32, f64, f64)>,
    ctx_hl: Option<usize>,
    toast_timer: Option<glib::SourceId>,
}

pub struct Window {
    pub win: gtk::ApplicationWindow,
    view: PdfView,
    title: gtk::Label,
    page_entry: gtk::Entry,
    page_total: gtk::Label,
    zoom_btn: gtk::Button,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_count: gtk::Label,
    case_btn: gtk::ToggleButton,
    word_btn: gtk::ToggleButton,
    sidebar: gtk::Box,
    sidebar_btn: gtk::ToggleButton,
    outline_list: gtk::ListBox,
    bm_list: gtk::ListBox,
    hl_list: gtk::ListBox,
    loading: gtk::Box,
    loading_label: gtk::Label,
    loading_bar: gtk::ProgressBar,
    empty: gtk::Box,
    toast: gtk::Revealer,
    toast_label: gtk::Label,
    tts_btn: gtk::ToggleButton,
    tts_play: gtk::Button,
    tts_status: gtk::Label,
    follow_btn: gtk::ToggleButton,
    ctx_menu: gtk::PopoverMenu,
    tts: Rc<Tts>,
    st: RefCell<WinSt>,
}

const CSS: &str = r#"
pdfview { background-color: shade(@theme_bg_color, 0.90); }
pdfview.dark { background-color: #161616; }
.loading-card { padding: 18px 24px; border-radius: 12px; }
.toast { padding: 8px 16px; border-radius: 99px; margin-bottom: 16px; }
.sidebar-list { background: transparent; }
.sidebar-list row { padding: 3px 6px; min-height: 0; }
.sidebar-list label { font-size: 0.85em; }
.sidebar-list .toc-top { font-weight: 600; }
.sidebar-switcher button { min-height: 26px; padding: 2px 14px; }
.empty-title { font-size: 20px; font-weight: bold; }
.tts-bar { padding: 6px 10px; border-top: 1px solid alpha(currentColor, 0.15); }
.page-entry { min-width: 0; }
"#;

pub fn load_css() {
    let p = gtk::CssProvider::new();
    p.load_from_string(CSS);
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

fn icon_btn(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).build()
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(child).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build()
}

impl Window {
    pub fn new(app: &gtk::Application) -> Rc<Self> {
        let settings = store::settings();
        let win = gtk::ApplicationWindow::builder().application(app).title("PDF Viewer").default_width(1100).default_height(850).build();

        // ---------------- header
        let header = gtk::HeaderBar::new();
        let open_btn = icon_btn("document-open-symbolic", "Open (Ctrl+O)");
        open_btn.set_action_name(Some("win.open"));
        let sidebar_btn = gtk::ToggleButton::builder().icon_name("sidebar-show-symbolic").tooltip_text("Sidebar (F9)").build();
        let prev_btn = icon_btn("go-up-symbolic", "Previous page");
        prev_btn.set_action_name(Some("win.prev-page"));
        let next_btn = icon_btn("go-down-symbolic", "Next page");
        next_btn.set_action_name(Some("win.next-page"));
        let page_entry = gtk::Entry::builder().width_chars(4).max_width_chars(5).xalign(1.0).input_purpose(gtk::InputPurpose::Digits).css_classes(["page-entry"]).build();
        let page_total = gtk::Label::new(Some("/ 0"));
        let page_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        page_box.append(&page_entry);
        page_box.append(&page_total);
        header.pack_start(&open_btn);
        header.pack_start(&sidebar_btn);
        header.pack_start(&prev_btn);
        header.pack_start(&next_btn);
        header.pack_start(&page_box);

        let title = gtk::Label::builder().label("PDF Viewer").ellipsize(gtk::pango::EllipsizeMode::Middle).css_classes(["title"]).build();
        header.set_title_widget(Some(&title));

        let menu = gio::Menu::new();
        let m1 = gio::Menu::new();
        m1.append(Some("Dark Mode"), Some("win.dark"));
        m1.append(Some("Fit Width"), Some("win.zoom-fit"));
        m1.append(Some("Actual Size"), Some("win.zoom-reset"));
        m1.append(Some("Fullscreen"), Some("win.fullscreen"));
        menu.append_section(None, &m1);
        let m2 = gio::Menu::new();
        m2.append(Some("Read Aloud"), Some("win.tts-toggle"));
        m2.append(Some("Follow Read-Aloud"), Some("win.tts-follow"));
        m2.append(Some("Skip Header & Footer"), Some("win.tts-skip-margins"));
        menu.append_section(None, &m2);
        let m3 = gio::Menu::new();
        m3.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        m3.append(Some("About"), Some("win.about"));
        menu.append_section(None, &m3);
        let menu_btn = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Menu").build();
        header.pack_end(&menu_btn);

        let tts_btn = gtk::ToggleButton::builder().icon_name("audio-speakers-symbolic").tooltip_text("Read aloud bar").build();
        header.pack_end(&tts_btn);
        let search_btn = gtk::ToggleButton::builder().icon_name("system-search-symbolic").tooltip_text("Find (Ctrl+F)").build();
        header.pack_end(&search_btn);
        let bm_btn = icon_btn("bookmark-new-symbolic", "Add bookmark (Ctrl+D)");
        bm_btn.set_action_name(Some("win.bookmark-add"));
        header.pack_end(&bm_btn);
        let zoom_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        zoom_box.add_css_class("linked");
        let zoom_out = icon_btn("zoom-out-symbolic", "Zoom out (Ctrl+-)");
        zoom_out.set_action_name(Some("win.zoom-out"));
        let zoom_btn = gtk::Button::builder().label("100%").tooltip_text("Fit width (Ctrl+0)").width_request(64).build();
        zoom_btn.set_action_name(Some("win.zoom-fit"));
        let zoom_in = icon_btn("zoom-in-symbolic", "Zoom in (Ctrl++)");
        zoom_in.set_action_name(Some("win.zoom-in"));
        zoom_box.append(&zoom_out);
        zoom_box.append(&zoom_btn);
        zoom_box.append(&zoom_in);
        header.pack_end(&zoom_box);
        win.set_titlebar(Some(&header));

        // ---------------- find bar
        let search_entry = gtk::SearchEntry::builder().placeholder_text("Find in document").width_chars(30).build();
        let s_prev = icon_btn("go-up-symbolic", "Previous match (Shift+Enter)");
        s_prev.set_action_name(Some("win.find-prev"));
        let s_next = icon_btn("go-down-symbolic", "Next match (Enter)");
        s_next.set_action_name(Some("win.find-next"));
        let case_btn = gtk::ToggleButton::builder().label("Aa").tooltip_text("Match case").build();
        let word_btn = gtk::ToggleButton::builder().label("W").tooltip_text("Whole words").build();
        let search_count = gtk::Label::builder().width_chars(12).css_classes(["dim-label"]).build();
        let web_btn = icon_btn("web-browser-symbolic", "Search the web (Ctrl+E)");
        web_btn.set_action_name(Some("win.web-search"));
        let sbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        nav.add_css_class("linked");
        nav.append(&s_prev);
        nav.append(&s_next);
        for w in [search_entry.upcast_ref::<gtk::Widget>(), nav.upcast_ref(), case_btn.upcast_ref(), word_btn.upcast_ref(), search_count.upcast_ref(), web_btn.upcast_ref()] {
            sbox.append(w);
        }
        let search_bar = gtk::SearchBar::builder().child(&sbox).show_close_button(true).build();
        search_bar.connect_entry(&search_entry);
        search_btn.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().build();

        // ---------------- sidebar
        let stack = gtk::Stack::new();
        let mk_list = || {
            let l = gtk::ListBox::new();
            l.add_css_class("sidebar-list");
            l
        };
        let outline_list = mk_list();
        let bm_list = mk_list();
        let hl_list = mk_list();
        // Icon-only tabs (the title becomes the tooltip).
        stack.add_titled(&scrolled(&outline_list), Some("outline"), "Contents").set_icon_name("view-list-symbolic");
        stack.add_titled(&scrolled(&bm_list), Some("bookmarks"), "Bookmarks").set_icon_name("user-bookmarks-symbolic");
        stack.add_titled(&scrolled(&hl_list), Some("highlights"), "Highlights").set_icon_name("document-edit-symbolic");
        let switcher = gtk::StackSwitcher::builder().stack(&stack).halign(gtk::Align::Center).margin_top(6).margin_bottom(6).css_classes(["sidebar-switcher"]).build();
        let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar.append(&switcher);
        sidebar.append(&stack);
        sidebar.set_size_request(240, -1);
        sidebar.set_visible(settings.sidebar);
        sidebar_btn.set_active(settings.sidebar);

        // ---------------- canvas + overlays
        let view = PdfView::default();
        let sw = gtk::ScrolledWindow::builder().child(&view).hexpand(true).vexpand(true).kinetic_scrolling(false).build();
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&sw));

        let empty = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
        let icon = gtk::Image::from_icon_name("x-office-document-symbolic");
        icon.set_pixel_size(72);
        icon.add_css_class("dim-label");
        empty.append(&icon);
        empty.append(&gtk::Label::builder().label("No document open").css_classes(["empty-title"]).build());
        empty.append(&gtk::Label::builder().label("Press Ctrl+O or drop a PDF here").css_classes(["dim-label"]).build());
        let open2 = gtk::Button::builder().label("Open…").halign(gtk::Align::Center).css_classes(["suggested-action", "pill"]).build();
        open2.set_action_name(Some("win.open"));
        empty.append(&open2);
        overlay.add_overlay(&empty);

        let loading = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).halign(gtk::Align::Center).valign(gtk::Align::Center).css_classes(["osd", "loading-card"]).visible(false).width_request(320).build();
        let spinner = gtk::Spinner::builder().spinning(true).width_request(24).height_request(24).build();
        let loading_label = gtk::Label::builder().label("Opening…").wrap(true).max_width_chars(40).build();
        let loading_bar = gtk::ProgressBar::builder().show_text(true).build();
        let cancel_btn = gtk::Button::builder().label("Cancel").halign(gtk::Align::Center).build();
        cancel_btn.set_action_name(Some("win.cancel-load"));
        loading.append(&spinner);
        loading.append(&loading_label);
        loading.append(&loading_bar);
        loading.append(&cancel_btn);
        overlay.add_overlay(&loading);

        let toast_label = gtk::Label::builder().wrap(true).max_width_chars(60).build();
        let toast_box = gtk::Box::builder().css_classes(["osd", "toast"]).build();
        toast_box.append(&toast_label);
        let toast = gtk::Revealer::builder().child(&toast_box).halign(gtk::Align::Center).valign(gtk::Align::End).transition_type(gtk::RevealerTransitionType::Crossfade).can_target(false).build();
        overlay.add_overlay(&toast);

        // ---------------- read-aloud bar
        let tts_play = icon_btn("media-playback-start-symbolic", "Play / pause (F5)");
        tts_play.set_action_name(Some("win.tts-toggle"));
        let tts_stop = icon_btn("media-playback-stop-symbolic", "Stop (Shift+F5)");
        tts_stop.set_action_name(Some("win.tts-stop"));
        let tts_prev = icon_btn("media-skip-backward-symbolic", "Previous sentence");
        tts_prev.set_action_name(Some("win.tts-prev"));
        let tts_next = icon_btn("media-skip-forward-symbolic", "Next sentence");
        tts_next.set_action_name(Some("win.tts-next"));
        let follow_btn = gtk::ToggleButton::builder().label("Follow").tooltip_text("Auto-scroll to the spoken text (Ctrl+Shift+L)").active(settings.follow).build();
        follow_btn.set_action_name(Some("win.tts-follow"));
        let skip_btn = gtk::CheckButton::builder()
            .label("Skip header/footer")
            .tooltip_text("Don't read running headers, footers and page numbers")
            .active(settings.skip_margins)
            .build();
        skip_btn.set_action_name(Some("win.tts-skip-margins"));
        let voice_dd = gtk::DropDown::from_strings(tts::VOICES);
        voice_dd.set_tooltip_text(Some("Voice"));
        if let Some(i) = tts::VOICES.iter().position(|v| *v == settings.voice) {
            voice_dd.set_selected(i as u32);
        }
        let rate_spin = gtk::SpinButton::with_range(-50.0, 150.0, 10.0);
        rate_spin.set_value(settings.rate as f64);
        rate_spin.set_tooltip_text(Some("Speed (%)"));
        let tts_status = gtk::Label::builder().hexpand(true).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim-label"]).build();
        let tbox = gtk::Box::builder().spacing(6).css_classes(["tts-bar"]).build();
        let controls = gtk::Box::builder().css_classes(["linked"]).build();
        for b in [&tts_prev, &tts_play, &tts_next, &tts_stop] {
            controls.append(b);
        }
        tbox.append(&controls);
        tbox.append(&follow_btn);
        tbox.append(&skip_btn);
        tbox.append(&tts_status);
        tbox.append(&gtk::Label::new(Some("Speed")));
        tbox.append(&rate_spin);
        tbox.append(&voice_dd);
        let tts_bar = gtk::Revealer::builder().child(&tbox).transition_type(gtk::RevealerTransitionType::SlideUp).build();
        tts_btn.bind_property("active", &tts_bar, "reveal-child").build();

        // ---------------- layout
        let right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        right.append(&search_bar);
        right.append(&overlay);
        right.append(&tts_bar);
        let paned = gtk::Paned::builder().orientation(gtk::Orientation::Horizontal).start_child(&sidebar).end_child(&right).resize_start_child(false).shrink_start_child(false).position(260).build();
        win.set_child(Some(&paned));

        let ctx_model = gio::Menu::new();
        let c1 = gio::Menu::new();
        c1.append(Some("Copy"), Some("win.copy"));
        c1.append(Some("Highlight"), Some("win.highlight"));
        c1.append(Some("Search the Web"), Some("win.web-search"));
        ctx_model.append_section(None, &c1);
        let c2 = gio::Menu::new();
        c2.append(Some("Remove Highlight"), Some("win.remove-highlight"));
        ctx_model.append_section(None, &c2);
        let c3 = gio::Menu::new();
        c3.append(Some("Read Aloud From Here"), Some("win.tts-here"));
        c3.append(Some("Bookmark This Spot"), Some("win.bookmark-here"));
        ctx_model.append_section(None, &c3);
        let ctx_menu = gtk::PopoverMenu::from_model(Some(&ctx_model));
        ctx_menu.set_parent(&view);
        ctx_menu.set_has_arrow(false);
        ctx_menu.set_halign(gtk::Align::Start);

        let tts = Tts::new(&view, settings.voice.clone(), settings.rate, settings.follow, settings.skip_margins);

        let this = Rc::new(Self {
            win,
            view,
            title,
            page_entry,
            page_total,
            zoom_btn,
            search_bar,
            search_entry,
            search_count,
            case_btn,
            word_btn,
            sidebar,
            sidebar_btn,
            outline_list,
            bm_list,
            hl_list,
            loading,
            loading_label,
            loading_bar,
            empty,
            toast,
            toast_label,
            tts_btn,
            tts_play,
            tts_status,
            follow_btn,
            ctx_menu,
            tts,
            st: RefCell::new(WinSt::default()),
        });
        this.setup_actions(app);
        this.connect_signals(&voice_dd, &rate_spin);
        this.apply_dark(settings.dark);
        this.update_doc_actions();
        // The GTK window owns its controller; released again on close.
        unsafe { this.win.set_data("pdfv-ctrl", this.clone()) };
        this
    }

    // ------------------------------------------------------------ helpers

    fn weak(self: &Rc<Self>) -> std::rc::Weak<Self> {
        Rc::downgrade(self)
    }

    fn action(self: &Rc<Self>, name: &str, f: impl Fn(&Rc<Self>) + 'static) {
        let a = gio::SimpleAction::new(name, None);
        let w = self.weak();
        a.connect_activate(move |_, _| {
            if let Some(t) = w.upgrade() {
                f(&t);
            }
        });
        self.win.add_action(&a);
    }

    fn toggle_action(self: &Rc<Self>, name: &str, init: bool, f: impl Fn(&Rc<Self>, bool) + 'static) {
        let a = gio::SimpleAction::new_stateful(name, None, &init.to_variant());
        let w = self.weak();
        a.connect_change_state(move |a, v| {
            let Some(v) = v.and_then(|v| v.get::<bool>()) else { return };
            a.set_state(&v.to_variant());
            if let Some(t) = w.upgrade() {
                f(&t, v);
            }
        });
        self.win.add_action(&a);
    }

    fn set_enabled(&self, name: &str, on: bool) {
        if let Some(a) = self.win.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
            a.set_enabled(on);
        }
    }

    fn set_toggle(&self, name: &str, v: bool) {
        if let Some(a) = self.win.lookup_action(name) {
            a.change_state(&v.to_variant());
        }
    }

    pub fn toast(self: &Rc<Self>, msg: &str) {
        self.toast_label.set_text(msg);
        self.toast.set_reveal_child(true);
        if let Some(id) = self.st.borrow_mut().toast_timer.take() {
            id.remove();
        }
        let w = self.weak();
        let id = glib::timeout_add_local_once(Duration::from_millis(3200), move || {
            if let Some(t) = w.upgrade() {
                t.st.borrow_mut().toast_timer = None;
                t.toast.set_reveal_child(false);
            }
        });
        self.st.borrow_mut().toast_timer = Some(id);
    }

    fn has_doc(&self) -> bool {
        self.st.borrow().key.is_some()
    }

    fn update_doc_actions(&self) {
        let has = self.has_doc();
        for a in ["zoom-in", "zoom-out", "zoom-fit", "zoom-reset", "bookmark-add", "find", "prev-page", "next-page", "goto-page", "tts-toggle"] {
            self.set_enabled(a, has);
        }
        let sel = self.view.selection().is_some();
        for a in ["copy", "highlight"] {
            self.set_enabled(a, sel);
        }
    }

    fn apply_dark(&self, dark: bool) {
        if let Some(s) = gtk::Settings::default() {
            s.set_gtk_application_prefer_dark_theme(dark);
        }
        self.view.set_dark(dark);
    }

    // ------------------------------------------------------------ actions

    fn setup_actions(self: &Rc<Self>, app: &gtk::Application) {
        let s = store::settings();
        self.action("open", |t| t.open_dialog());
        self.action("cancel-load", |t| t.cancel_loading());
        self.action("close", |t| t.win.close());
        self.action("zoom-in", |t| t.view.zoom_step(true));
        self.action("zoom-out", |t| t.view.zoom_step(false));
        self.action("zoom-in-fine", |t| t.view.zoom_fine(true));
        self.action("zoom-out-fine", |t| t.view.zoom_fine(false));
        self.action("zoom-fit", |t| t.view.set_fit_width());
        self.action("zoom-reset", |t| t.view.zoom_to(DPI_SCALE, None, false));
        self.action("prev-page", |t| t.view.scroll_to_page(t.view.current_page() - 1, None, true));
        self.action("next-page", |t| t.view.scroll_to_page(t.view.current_page() + 1, None, true));
        self.action("goto-page", |t| {
            t.page_entry.grab_focus();
        });
        self.action("fullscreen", |t| {
            if t.win.is_fullscreen() {
                t.win.unfullscreen()
            } else {
                t.win.fullscreen()
            }
        });
        self.toggle_action("dark", s.dark, |t, v| {
            t.apply_dark(v);
            store::update_settings(|s| s.dark = v);
        });
        self.toggle_action("sidebar", s.sidebar, |t, v| {
            t.sidebar.set_visible(v);
            t.sidebar_btn.set_active(v);
            store::update_settings(|s| s.sidebar = v);
        });
        self.action("find", |t| {
            t.search_bar.set_search_mode(true);
            t.search_entry.grab_focus();
            if let Some((_, _, text)) = t.view.selection() {
                let text = text.trim();
                if !text.is_empty() && text.len() < 100 {
                    t.search_entry.set_text(text);
                }
            }
        });
        self.action("find-next", |t| t.step_hit(1));
        self.action("find-prev", |t| t.step_hit(-1));
        self.action("copy", |t| {
            // Let text entries keep their own Ctrl+C.
            if let Some(f) = gtk::prelude::GtkWindowExt::focus(&t.win) {
                if f.is::<gtk::Text>() {
                    let _ = f.activate_action("clipboard.copy", None);
                    return;
                }
            }
            if let Some((_, _, text)) = t.view.selection() {
                t.win.clipboard().set_text(&text);
                t.toast("Copied");
            }
        });
        self.action("highlight", |t| t.add_highlight());
        self.action("remove-highlight", |t| {
            if let Some(i) = t.st.borrow_mut().ctx_hl.take() {
                t.remove_highlight(i);
            }
        });
        self.action("web-search", |t| t.web_search());
        self.action("bookmark-add", |t| {
            let (p, _, y) = t.view.top_point();
            t.add_bookmark(p, y);
        });
        self.action("bookmark-here", |t| {
            let ctx = t.st.borrow().ctx;
            if let Some((p, _, y)) = ctx {
                t.add_bookmark(p, (y - 10.0).max(0.0));
            }
        });
        self.action("tts-toggle", |t| t.tts_toggle());
        self.action("tts-stop", |t| t.tts.stop());
        self.action("tts-next", |t| t.tts.skip(1));
        self.action("tts-prev", |t| t.tts.skip(-1));
        self.action("tts-here", |t| {
            let ctx = t.st.borrow().ctx;
            if let Some((p, x, y)) = ctx {
                t.tts_btn.set_active(true);
                t.tts.start_at(p, x, y);
            }
        });
        self.toggle_action("tts-follow", s.follow, |t, v| {
            t.tts.set_follow(v);
            if t.follow_btn.is_active() != v {
                t.follow_btn.set_active(v);
            }
            store::update_settings(|s| s.follow = v);
        });
        self.toggle_action("tts-skip-margins", s.skip_margins, |t, v| {
            t.tts.set_skip_margins(v);
            store::update_settings(|s| s.skip_margins = v);
        });
        self.action("shortcuts", |t| t.show_shortcuts());
        self.action("about", |t| {
            gtk::AboutDialog::builder()
                .transient_for(&t.win)
                .modal(true)
                .program_name("PDF Viewer")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("A small, fast PDF viewer for Linux (GTK4 + Poppler) with read-aloud.")
                .logo_icon_name("x-office-document")
                .build()
                .present();
        });

        let accels: &[(&str, &[&str])] = &[
            ("win.open", &["<Ctrl>o"]),
            ("win.close", &["<Ctrl>w"]),
            ("win.find", &["<Ctrl>f", "slash"]),
            ("win.find-next", &["<Ctrl>g", "F3"]),
            ("win.find-prev", &["<Ctrl><Shift>g", "<Shift>F3"]),
            ("win.zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "plus"]),
            ("win.zoom-in-fine", &["<Ctrl>KP_Add"]),
            ("win.zoom-out", &["<Ctrl>minus", "minus"]),
            ("win.zoom-out-fine", &["<Ctrl>KP_Subtract"]),
            ("win.zoom-fit", &["<Ctrl>0"]),
            ("win.zoom-reset", &["<Ctrl>1"]),
            ("win.sidebar", &["F9"]),
            ("win.dark", &["<Ctrl>i"]),
            ("win.bookmark-add", &["<Ctrl>d"]),
            ("win.copy", &["<Ctrl>c"]),
            ("win.highlight", &["<Ctrl>h"]),
            ("win.web-search", &["<Ctrl>e"]),
            ("win.tts-toggle", &["F5"]),
            ("win.tts-stop", &["<Shift>F5"]),
            ("win.tts-follow", &["<Ctrl><Shift>l"]),
            ("win.goto-page", &["<Ctrl>l"]),
            ("win.fullscreen", &["F11"]),
            ("win.shortcuts", &["<Ctrl>question"]),
        ];
        for (a, k) in accels {
            app.set_accels_for_action(a, k);
        }
    }

    fn connect_signals(self: &Rc<Self>, voice_dd: &gtk::DropDown, rate_spin: &gtk::SpinButton) {
        let w = self.weak();
        self.sidebar_btn.connect_toggled(move |b| {
            if let Some(t) = w.upgrade() {
                t.set_toggle("sidebar", b.is_active());
            }
        });

        // View callbacks.
        {
            let mut cb = self.view.callbacks();
            let w = self.weak();
            cb.page_changed = Some(Rc::new(move |p| {
                if let Some(t) = w.upgrade() {
                    if !t.page_entry.has_focus() {
                        t.page_entry.set_text(&(p + 1).to_string());
                    }
                }
            }));
            let w = self.weak();
            cb.zoom_changed = Some(Rc::new(move |z| {
                if let Some(t) = w.upgrade() {
                    t.zoom_btn.set_label(&format!("{:.0}%", z / DPI_SCALE * 100.0));
                }
            }));
            let w = self.weak();
            cb.selection_changed = Some(Rc::new(move |_| {
                if let Some(t) = w.upgrade() {
                    t.update_doc_actions();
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
                if let Some(t) = w.upgrade() {
                    t.show_context_menu(x, y);
                }
            }));
        }

        let w = self.weak();
        self.page_entry.connect_activate(move |e| {
            let Some(t) = w.upgrade() else { return };
            if let Ok(n) = e.text().trim().parse::<i32>() {
                t.view.scroll_to_page(n - 1, None, false);
            }
            t.view.grab_focus();
        });

        // Find.
        let w = self.weak();
        self.search_entry.connect_search_changed(move |_| {
            if let Some(t) = w.upgrade() {
                t.start_search();
            }
        });
        let w = self.weak();
        self.search_entry.connect_activate(move |_| {
            if let Some(t) = w.upgrade() {
                t.step_hit(1);
            }
        });
        let w = self.weak();
        self.search_entry.connect_stop_search(move |_| {
            if let Some(t) = w.upgrade() {
                t.search_bar.set_search_mode(false);
            }
        });
        let keys = gtk::EventControllerKey::new();
        let w = self.weak();
        keys.connect_key_pressed(move |_, k, _, m| {
            let Some(t) = w.upgrade() else { return glib::Propagation::Proceed };
            if (k == gdk::Key::Return || k == gdk::Key::KP_Enter) && m.contains(gdk::ModifierType::SHIFT_MASK) {
                t.step_hit(-1);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.search_entry.add_controller(keys);
        for b in [&self.case_btn, &self.word_btn] {
            let w = self.weak();
            b.connect_toggled(move |_| {
                if let Some(t) = w.upgrade() {
                    t.start_search();
                }
            });
        }
        let w = self.weak();
        self.search_bar.connect_search_mode_enabled_notify(move |b| {
            let Some(t) = w.upgrade() else { return };
            if !b.is_search_mode() {
                t.clear_search();
                t.view.grab_focus();
            } else if !t.search_entry.text().is_empty() {
                t.start_search();
            }
        });

        // Outline / bookmarks / highlights navigation.
        let w = self.weak();
        self.outline_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let d = t.st.borrow().outline.get(row.index() as usize).copied().flatten();
            if let Some(d) = d {
                t.view.goto_dest(d);
            }
        });
        let w = self.weak();
        self.bm_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let Some(key) = t.st.borrow().key.clone() else { return };
            if let Some(b) = store::doc(&key).bookmarks.get(row.index() as usize) {
                t.view.scroll_to_page(b.page, Some(b.y + 20.0), false);
            }
        });
        let w = self.weak();
        self.hl_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let Some(key) = t.st.borrow().key.clone() else { return };
            if let Some(h) = store::doc(&key).highlights.get(row.index() as usize) {
                let y = h.rects.first().map(|r| r[1]).unwrap_or(0.0);
                t.view.scroll_to_page(h.page, Some(y), false);
            }
        });

        // Read aloud.
        let w = self.weak();
        self.tts.connect_status(move |s| {
            let Some(t) = w.upgrade() else { return };
            let (icon, text) = match &s {
                Status::Idle => ("media-playback-start-symbolic", String::new()),
                Status::Buffering => ("media-playback-pause-symbolic", "Buffering…".into()),
                Status::Playing(p) => ("media-playback-pause-symbolic", format!("Reading page {}", p + 1)),
                Status::Paused => ("media-playback-start-symbolic", "Paused".into()),
                Status::Error(e) => {
                    t.toast(e);
                    ("media-playback-start-symbolic", e.clone())
                }
            };
            t.tts_play.set_icon_name(icon);
            t.tts_status.set_text(&text);
        });
        let w = self.weak();
        voice_dd.connect_selected_notify(move |dd| {
            let Some(t) = w.upgrade() else { return };
            if let Some(v) = tts::VOICES.get(dd.selected() as usize) {
                t.tts.set_voice(v);
                store::update_settings(|s| s.voice = v.to_string());
            }
        });
        let w = self.weak();
        rate_spin.connect_value_changed(move |s| {
            let Some(t) = w.upgrade() else { return };
            let r = s.value() as i32;
            t.tts.set_rate(r);
            store::update_settings(|s| s.rate = r);
        });

        // Drag & drop a file onto the window.
        let drop = gtk::DropTarget::new(gio::File::static_type(), gdk::DragAction::COPY);
        let w = self.weak();
        drop.connect_drop(move |_, v, _, _| {
            let (Some(t), Ok(f)) = (w.upgrade(), v.get::<gio::File>()) else { return false };
            t.open(f);
            true
        });
        self.win.add_controller(drop);

        // Escape clears selection.
        let keys = gtk::EventControllerKey::new();
        let w = self.weak();
        keys.connect_key_pressed(move |_, k, _, _| {
            let Some(t) = w.upgrade() else { return glib::Propagation::Proceed };
            if k == gdk::Key::Escape {
                if t.win.is_fullscreen() {
                    t.win.unfullscreen();
                }
                t.view.clear_selection();
            }
            glib::Propagation::Proceed
        });
        self.win.add_controller(keys);

        let w = self.weak();
        self.win.connect_close_request(move |_| {
            if let Some(t) = w.upgrade() {
                t.save_position();
                t.tts.stop();
                t.cancel_loading();
                t.view.shutdown();
                if let Some(c) = t.st.borrow_mut().search.cancel.take() {
                    c.store(true, Ordering::Relaxed);
                }
                store::save_now();
                let _ = unsafe { t.win.steal_data::<Rc<Window>>("pdfv-ctrl") };
            }
            glib::Propagation::Proceed
        });
    }

    // ------------------------------------------------------------ opening

    fn open_dialog(self: &Rc<Self>) {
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

    fn cancel_loading(&self) {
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

    fn finish_open(self: &Rc<Self>, local: PathBuf, name: String, key: String, password: Option<String>) {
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

    fn ask_password(self: &Rc<Self>, retry: bool, done: impl Fn(String) + 'static) {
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

    fn save_position(&self) {
        let Some(key) = self.st.borrow().key.clone() else { return };
        let (page, frac) = self.view.position();
        let zoom = (!self.view.is_fit_width()).then(|| self.view.zoom());
        store::update_doc(&key, |d| {
            d.page = page;
            d.frac = frac;
            d.zoom = zoom;
        });
    }

    // ------------------------------------------------------------ sidebar

    fn row_label(text: &str, indent: u32) -> gtk::Label {
        gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .margin_start(4 + indent as i32 * 14)
            .tooltip_text(text)
            .hexpand(true)
            .build()
    }

    fn build_outline(&self, doc: &poppler::Document) {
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
        self.st.borrow_mut().outline = dests;
    }

    fn list_row(self: &Rc<Self>, text: &str, on_delete: impl Fn(&Rc<Self>) + 'static) -> gtk::Box {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        b.append(&Self::row_label(text, 0));
        let del = gtk::Button::builder().icon_name("user-trash-symbolic").css_classes(["flat"]).tooltip_text("Remove").valign(gtk::Align::Center).build();
        let w = self.weak();
        del.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                on_delete(&t);
            }
        });
        b.append(&del);
        b
    }

    fn refresh_bookmarks(self: &Rc<Self>) {
        self.bm_list.remove_all();
        let Some(key) = self.st.borrow().key.clone() else { return };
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

    fn add_bookmark(self: &Rc<Self>, page: i32, y: f64) {
        let Some(key) = self.st.borrow().key.clone() else { return };
        let snippet = self
            .view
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

    fn refresh_highlights(self: &Rc<Self>) {
        self.hl_list.remove_all();
        let Some(key) = self.st.borrow().key.clone() else { return };
        let hls = store::doc(&key).highlights;
        self.view.set_highlights(
            hls.iter().map(|h| (h.page, h.rects.iter().map(|r| RectF::new(r[0], r[1], r[2], r[3])).collect())).collect(),
        );
        if hls.is_empty() {
            self.hl_list.append(&gtk::Label::builder().label("Select text and press Ctrl+H").css_classes(["dim-label"]).margin_top(12).build());
        }
        for (i, h) in hls.iter().enumerate() {
            let text: String = h.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
            let row = self.list_row(&format!("p. {} · {}", h.page + 1, text), move |t| t.remove_highlight(i));
            self.hl_list.append(&row);
        }
    }

    fn add_highlight(self: &Rc<Self>) {
        let Some(key) = self.st.borrow().key.clone() else { return };
        let Some((page, rects, text)) = self.view.selection() else { return };
        store::update_doc(&key, |d| {
            d.highlights.push(Highlight { page, rects: rects.iter().map(|r| [r.x1, r.y1, r.x2, r.y2]).collect(), text });
            d.highlights.sort_by(|a, b| {
                let ya = a.rects.first().map(|r| r[1]).unwrap_or(0.0);
                let yb = b.rects.first().map(|r| r[1]).unwrap_or(0.0);
                (a.page, ya).partial_cmp(&(b.page, yb)).unwrap_or(std::cmp::Ordering::Equal)
            });
        });
        self.view.clear_selection();
        self.refresh_highlights();
    }

    fn remove_highlight(self: &Rc<Self>, i: usize) {
        let Some(key) = self.st.borrow().key.clone() else { return };
        store::update_doc(&key, |d| {
            if i < d.highlights.len() {
                d.highlights.remove(i);
            }
        });
        self.refresh_highlights();
    }

    // ------------------------------------------------------------ context menu / web

    fn show_context_menu(self: &Rc<Self>, x: f64, y: f64) {
        if !self.has_doc() {
            return;
        }
        let ctx = self.view.point_at(x, y);
        let hl = self.view.highlight_at(x, y);
        {
            let mut st = self.st.borrow_mut();
            st.ctx = ctx;
            st.ctx_hl = hl;
        }
        let sel = self.view.selection().is_some();
        self.set_enabled("remove-highlight", hl.is_some());
        self.set_enabled("tts-here", ctx.is_some());
        self.set_enabled("bookmark-here", ctx.is_some());
        self.set_enabled("copy", sel);
        self.set_enabled("highlight", sel);
        self.ctx_menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        self.ctx_menu.popup();
    }

    fn web_search(self: &Rc<Self>) {
        let text = self
            .view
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

    // ------------------------------------------------------------ read aloud

    fn tts_toggle(self: &Rc<Self>) {
        if !self.has_doc() {
            return;
        }
        self.tts_btn.set_active(true);
        if self.tts.is_active() {
            self.tts.toggle_pause();
            return;
        }
        let (p, x, y) = match self.view.selection() {
            Some((p, rects, _)) => {
                let r = rects.first().copied().unwrap_or_default();
                (p, r.x1, r.y1 + 1.0)
            }
            None => self.view.top_point(),
        };
        self.tts.start_at(p, x, y);
    }

    // ------------------------------------------------------------ search

    fn clear_search(&self) {
        let mut st = self.st.borrow_mut();
        if let Some(c) = st.search.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        st.search.generation += 1;
        st.search.hits.clear();
        st.search.cur = None;
        drop(st);
        self.view.set_hits(Rc::new(vec![]), None);
        self.search_count.set_text("");
    }

    fn start_search(self: &Rc<Self>) {
        self.clear_search();
        let query = self.search_entry.text().to_string();
        let (local, password) = {
            let st = self.st.borrow();
            (st.local.clone(), st.password.clone())
        };
        let Some(local) = local else { return };
        if query.trim().is_empty() {
            return;
        }
        let Ok(uri) = glib::filename_to_uri(&local, None) else { return };
        let uri = uri.to_string();
        let mut flags = poppler::FindFlags::MULTILINE;
        if self.case_btn.is_active() {
            flags |= poppler::FindFlags::CASE_SENSITIVE;
        }
        if self.word_btn.is_active() {
            flags |= poppler::FindFlags::WHOLE_WORDS_ONLY;
        }
        let flag_bits = flags.bits();
        let start_page = self.view.current_page();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = {
            let mut st = self.st.borrow_mut();
            st.search.cancel = Some(cancel.clone());
            st.search.done = false;
            st.search.generation
        };
        self.search_count.set_text("Searching…");
        let (tx, rx) = async_channel::unbounded::<Option<(i32, Vec<RectF>)>>();
        std::thread::spawn(move || {
            let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) else {
                let _ = tx.send_blocking(None);
                return;
            };
            let flags = poppler::FindFlags::from_bits_truncate(flag_bits);
            let n = doc.n_pages();
            // Start at the current page so nearby results show up first.
            for k in 0..n {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = (start_page + k) % n;
                let Some(page) = doc.page(i) else { continue };
                let h = page.size().1;
                let mut rects: Vec<RectF> = page.find_text_with_options(&query, flags).iter().map(|r| RectF::from_bottom_left(r, h)).collect();
                if !rects.is_empty() {
                    rects.sort_by(|a, b| (a.y1, a.x1).partial_cmp(&(b.y1, b.x1)).unwrap_or(std::cmp::Ordering::Equal));
                    if tx.send_blocking(Some((i, rects))).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send_blocking(None);
        });
        let w = self.weak();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(t) = w.upgrade() else { return };
                if t.st.borrow().search.generation != generation {
                    return;
                }
                match msg {
                    Some((page, rects)) => t.add_hits(page, rects),
                    None => {
                        t.st.borrow_mut().search.done = true;
                        t.update_count();
                        return;
                    }
                }
            }
        });
    }

    fn add_hits(self: &Rc<Self>, page: i32, rects: Vec<RectF>) {
        let jump;
        {
            let mut st = self.st.borrow_mut();
            let s = &mut st.search;
            let pos = s.hits.partition_point(|h| h.0 < page);
            let n = rects.len();
            s.hits.splice(pos..pos, rects.into_iter().map(|r| (page, r)));
            match s.cur {
                Some(c) if c >= pos => s.cur = Some(c + n),
                None => s.cur = Some(pos),
                _ => {}
            }
            jump = s.hits.len() == n; // first batch
        }
        self.push_hits();
        if jump {
            self.focus_hit();
        }
    }

    fn push_hits(&self) {
        let (hits, cur) = {
            let st = self.st.borrow();
            (Rc::new(st.search.hits.clone()), st.search.cur)
        };
        self.view.set_hits(hits, cur);
        self.update_count();
    }

    fn update_count(&self) {
        let st = self.st.borrow();
        let s = &st.search;
        let text = if s.hits.is_empty() {
            if s.done { "No matches".to_string() } else { "Searching…".to_string() }
        } else {
            format!("{} of {}{}", s.cur.map(|c| c + 1).unwrap_or(0), s.hits.len(), if s.done { "" } else { "+" })
        };
        self.search_count.set_text(&text);
    }

    fn step_hit(self: &Rc<Self>, d: i64) {
        {
            let mut st = self.st.borrow_mut();
            let n = st.search.hits.len() as i64;
            if n == 0 {
                return;
            }
            let c = st.search.cur.map(|c| c as i64).unwrap_or(-1);
            st.search.cur = Some(((c + d).rem_euclid(n)) as usize);
        }
        self.push_hits();
        self.focus_hit();
    }

    fn focus_hit(&self) {
        let hit = {
            let st = self.st.borrow();
            st.search.cur.and_then(|c| st.search.hits.get(c).copied())
        };
        if let Some((p, r)) = hit {
            self.view.ensure_visible(p, r);
        }
    }

    // ------------------------------------------------------------ shortcuts

    fn show_shortcuts(&self) {
        let rows = [
            ("Ctrl+O", "Open document"),
            ("Ctrl+F  /  /", "Find"),
            ("Enter / Shift+Enter, F3", "Next / previous match"),
            ("Ctrl+E", "Search selection on the web"),
            ("Ctrl+C", "Copy selection"),
            ("Ctrl+H", "Highlight selection"),
            ("Ctrl+D", "Bookmark current position"),
            ("Ctrl + wheel, pinch, Ctrl +/-", "Zoom"),
            ("Ctrl+0 / Ctrl+1", "Fit width / actual size"),
            ("F9", "Toggle sidebar"),
            ("Ctrl+I", "Dark mode"),
            ("F5 / Shift+F5", "Read aloud: play-pause / stop"),
            ("Ctrl+Shift+L", "Follow read-aloud on/off"),
            ("Ctrl+L", "Go to page"),
            ("Space, PgUp/PgDn, arrows, j/k", "Scroll"),
            ("F11", "Fullscreen"),
        ];
        let grid = gtk::Grid::builder().row_spacing(8).column_spacing(24).margin_top(18).margin_bottom(18).margin_start(18).margin_end(18).build();
        for (i, (k, d)) in rows.iter().enumerate() {
            grid.attach(&gtk::Label::builder().label(*k).xalign(0.0).css_classes(["monospace"]).build(), 0, i as i32, 1, 1);
            grid.attach(&gtk::Label::builder().label(*d).xalign(0.0).build(), 1, i as i32, 1, 1);
        }
        gtk::Window::builder().transient_for(&self.win).modal(true).title("Keyboard Shortcuts").child(&grid).resizable(false).build().present();
    }
}
