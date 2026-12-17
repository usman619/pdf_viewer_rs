//! Main window: header bar, sidebar (contents / bookmarks / highlights),
//! find bar, read-aloud bar, loading overlay and all actions.

use crate::pdf::{self, RectF};
use crate::store::{self, Bookmark, Highlight, LayoutMode, Theme};
use crate::tts::{self, Status, Tts};
use crate::view::{EffectiveTheme, PdfView, DPI_SCALE};
use crate::loader::{self, LoadMsg};
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

mod comfort;
mod open;
mod search;
mod sidebar;
mod theme;
mod thumbs;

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
    sidebar_stack: gtk::Stack,
    outline_list: gtk::ListBox,
    bm_list: gtk::ListBox,
    hl_list: gtk::ListBox,
    thumbs: Rc<thumbs::ThumbStrip>,
    sys_theme: Rc<theme::SystemTheme>,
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
pdfview.sepia { background-color: #d8ccb8; }
.loading-card { padding: 18px 24px; border-radius: 12px; }
.toast { padding: 8px 16px; border-radius: 99px; margin-bottom: 16px; }
.sidebar-list { background: transparent; }
.sidebar-list row { padding: 3px 6px; min-height: 0; }
.sidebar-list label { font-size: 0.85em; }
.sidebar-list .toc-top { font-weight: 600; }
.sidebar-switcher button { min-height: 26px; padding: 2px 10px; }
.thumb-page { background: white; box-shadow: 0 1px 3px alpha(black, 0.25); }
.thumb-list row.thumb-current { background-color: alpha(@theme_selected_bg_color, 0.28); border-radius: 6px; }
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
        let hist_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hist_box.add_css_class("linked");
        let back_btn = icon_btn("go-previous-symbolic", "Back (Alt+Left)");
        back_btn.set_action_name(Some("win.nav-back"));
        let fwd_btn = icon_btn("go-next-symbolic", "Forward (Alt+Right)");
        fwd_btn.set_action_name(Some("win.nav-forward"));
        hist_box.append(&back_btn);
        hist_box.append(&fwd_btn);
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
        header.pack_start(&hist_box);
        header.pack_start(&prev_btn);
        header.pack_start(&next_btn);
        header.pack_start(&page_box);

        let title = gtk::Label::builder().label("PDF Viewer").ellipsize(gtk::pango::EllipsizeMode::Middle).css_classes(["title"]).build();
        header.set_title_widget(Some(&title));

        let menu = gio::Menu::new();
        let m1 = gio::Menu::new();
        let theme_menu = gio::Menu::new();
        theme_menu.append(Some("Auto (System)"), Some("win.theme::auto"));
        theme_menu.append(Some("Light"), Some("win.theme::light"));
        theme_menu.append(Some("Sepia"), Some("win.theme::sepia"));
        theme_menu.append(Some("Dark"), Some("win.theme::dark"));
        m1.append_submenu(Some("Theme"), &theme_menu);
        let layout_menu = gio::Menu::new();
        layout_menu.append(Some("Continuous"), Some("win.layout::continuous"));
        layout_menu.append(Some("Two-Page Spread"), Some("win.layout::twopage"));
        layout_menu.append(Some("Single Page"), Some("win.layout::singlepage"));
        layout_menu.append(Some("Cover Page Alone"), Some("win.cover-page"));
        m1.append_submenu(Some("Page Layout"), &layout_menu);
        m1.append(Some("Crop Blank Margins"), Some("win.crop-margins"));
        m1.append(Some("Rotate Clockwise"), Some("win.rotate-cw"));
        m1.append(Some("Rotate Counterclockwise"), Some("win.rotate-ccw"));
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

        let comfort_pop = comfort::ComfortPopover::new(settings.brightness, settings.contrast);
        let comfort_btn = gtk::MenuButton::builder()
            .icon_name("preferences-desktop-display-symbolic")
            .popover(&comfort_pop.popover)
            .tooltip_text("View & reading comfort")
            .build();
        header.pack_end(&comfort_btn);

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
        let thumbs = thumbs::ThumbStrip::new();
        // Icon-only tabs (the title becomes the tooltip).
        stack.add_titled(&scrolled(&outline_list), Some("outline"), "Contents").set_icon_name("view-list-symbolic");
        stack.add_titled(&scrolled(&bm_list), Some("bookmarks"), "Bookmarks").set_icon_name("user-bookmarks-symbolic");
        stack.add_titled(&scrolled(&hl_list), Some("highlights"), "Highlights").set_icon_name("document-edit-symbolic");
        stack.add_titled(&thumbs.widget, Some("thumbs"), "Pages").set_icon_name("view-grid-symbolic");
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
        let sys_theme = theme::SystemTheme::new();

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
            sidebar_stack: stack,
            outline_list,
            bm_list,
            hl_list,
            thumbs,
            sys_theme,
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
        this.view.set_layout_mode(settings.layout);
        this.view.set_cover_page(settings.cover_page);
        this.setup_actions(app);
        this.connect_signals(&voice_dd, &rate_spin, &comfort_pop);
        this.apply_theme();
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
        for a in [
            "zoom-in", "zoom-out", "zoom-fit", "zoom-reset", "bookmark-add", "find",
            "prev-page", "next-page", "goto-page", "tts-toggle",
            "rotate-cw", "rotate-ccw", "crop-margins",
        ] {
            self.set_enabled(a, has);
        }
        self.set_enabled("nav-back", has && self.view.can_go_back());
        self.set_enabled("nav-forward", has && self.view.can_go_forward());
        let sel = self.view.selection().is_some();
        for a in ["copy", "highlight"] {
            self.set_enabled(a, sel);
        }
    }

    pub(super) fn sync_thumbs_active(&self) {
        let active = self.sidebar.is_visible()
            && self.sidebar_stack.visible_child_name().as_deref() == Some("thumbs");
        self.thumbs.set_active(active);
    }

    fn apply_theme(&self) {
        let s = store::settings();
        let choice = s.theme_choice();
        let eff = match choice {
            Theme::Auto => {
                if self.sys_theme.is_dark() { EffectiveTheme::Dark } else { EffectiveTheme::Light }
            }
            Theme::Light => EffectiveTheme::Light,
            Theme::Dark => EffectiveTheme::Dark,
            Theme::Sepia => EffectiveTheme::Sepia,
        };
        if let Some(gs) = gtk::Settings::default() {
            if choice == Theme::Auto {
                gs.reset_property("gtk-application-prefer-dark-theme");
                if eff == EffectiveTheme::Dark {
                    gs.set_gtk_application_prefer_dark_theme(true);
                }
            } else {
                gs.set_gtk_application_prefer_dark_theme(eff == EffectiveTheme::Dark);
            }
        }
        self.view.set_visual_theme(eff, s.brightness, s.contrast);
    }

    fn rotate_by(self: &Rc<Self>, delta: i32) {
        let rot = ((self.view.rotation() as i32 + delta).rem_euclid(360)) as u16;
        self.view.set_rotation(rot);
        self.thumbs.set_rotation(rot);
        if let Some(key) = self.st.borrow().key.clone() {
            store::update_doc(&key, |d| d.rotation = rot);
        }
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
        self.action("nav-back", |t| {
            t.view.jump_back();
        });
        self.action("nav-forward", |t| {
            t.view.jump_forward();
        });
        self.action("rotate-cw", |t| t.rotate_by(90));
        self.action("rotate-ccw", |t| t.rotate_by(-90));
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
        // Stateful radio action for theme (auto / light / sepia / dark).
        let init_theme = match s.theme_choice() {
            Theme::Auto => "auto",
            Theme::Light => "light",
            Theme::Sepia => "sepia",
            Theme::Dark => "dark",
        };
        let theme_act = gio::SimpleAction::new_stateful(
            "theme",
            Some(glib::VariantTy::STRING),
            &init_theme.to_variant(),
        );
        let w = self.weak();
        theme_act.connect_change_state(move |a, v| {
            let Some(name) = v.and_then(|v| v.get::<String>()) else { return };
            let th = match name.as_str() {
                "auto" => Theme::Auto,
                "light" => Theme::Light,
                "sepia" => Theme::Sepia,
                "dark" => Theme::Dark,
                _ => return,
            };
            a.set_state(&name.to_variant());
            store::update_settings(|s| {
                s.theme = Some(th);
                s.dark = th == Theme::Dark;
            });
            if let Some(t) = w.upgrade() {
                t.apply_theme();
            }
        });
        self.win.add_action(&theme_act);

        self.action("cycle-theme", |t| {
            let next = match store::settings().theme_choice() {
                Theme::Light => ("sepia", "Sepia theme"),
                Theme::Sepia => ("dark", "Dark theme"),
                Theme::Dark => ("light", "Light theme"),
                Theme::Auto => {
                    if t.sys_theme.is_dark() { ("light", "Light theme") } else { ("dark", "Dark theme") }
                }
            };
            if let Some(a) = t.win.lookup_action("theme") {
                a.change_state(&next.0.to_variant());
            }
            t.toast(next.1);
        });

        // Stateful radio action for layout mode.
        let init_layout = match s.layout {
            LayoutMode::Continuous => "continuous",
            LayoutMode::TwoPage => "twopage",
            LayoutMode::SinglePage => "singlepage",
        };
        let layout_act = gio::SimpleAction::new_stateful(
            "layout",
            Some(glib::VariantTy::STRING),
            &init_layout.to_variant(),
        );
        let w = self.weak();
        layout_act.connect_change_state(move |a, v| {
            let Some(name) = v.and_then(|v| v.get::<String>()) else { return };
            let mode = match name.as_str() {
                "continuous" => LayoutMode::Continuous,
                "twopage" => LayoutMode::TwoPage,
                "singlepage" => LayoutMode::SinglePage,
                _ => return,
            };
            a.set_state(&name.to_variant());
            store::update_settings(|s| s.layout = mode);
            if let Some(t) = w.upgrade() {
                t.view.set_layout_mode(mode);
            }
        });
        self.win.add_action(&layout_act);

        self.toggle_action("cover-page", s.cover_page, |t, v| {
            t.view.set_cover_page(v);
            store::update_settings(|s| s.cover_page = v);
        });
        self.toggle_action("crop-margins", false, |t, v| {
            t.view.set_crop_margins(v);
            if let Some(key) = t.st.borrow().key.clone() {
                store::update_doc(&key, |d| d.crop_margins = v);
            }
        });
        self.toggle_action("sidebar", s.sidebar, |t, v| {
            t.sidebar.set_visible(v);
            t.sidebar_btn.set_active(v);
            t.sync_thumbs_active();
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
            if let Some(f) = gtk::prelude::GtkWindowExt::focus(&t.win)
                && f.is::<gtk::Text>() {
                    let _ = f.activate_action("clipboard.copy", None);
                    return;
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
            ("win.cycle-theme", &["<Ctrl>i"]),
            ("win.nav-back", &["<Alt>Left"]),
            ("win.nav-forward", &["<Alt>Right"]),
            ("win.rotate-cw", &["<Ctrl>r"]),
            ("win.rotate-ccw", &["<Ctrl><Shift>r"]),
            ("win.crop-margins", &["<Ctrl><Shift>m"]),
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

    fn connect_signals(
        self: &Rc<Self>,
        voice_dd: &gtk::DropDown,
        rate_spin: &gtk::SpinButton,
        comfort_pop: &comfort::ComfortPopover,
    ) {
        let w = self.weak();
        self.sidebar_btn.connect_toggled(move |b| {
            if let Some(t) = w.upgrade() {
                t.set_toggle("sidebar", b.is_active());
            }
        });
        let w = self.weak();
        self.sidebar_stack.connect_visible_child_name_notify(move |_| {
            if let Some(t) = w.upgrade() {
                t.sync_thumbs_active();
            }
        });
        let w = self.weak();
        self.thumbs.connect_select(move |page| {
            if let Some(t) = w.upgrade() {
                t.view.record_jump();
                t.view.scroll_to_page(page, None, false);
                t.view.grab_focus();
            }
        });
        let w = self.weak();
        self.sys_theme.connect_changed(move |_| {
            if let Some(t) = w.upgrade()
                && store::settings().theme_choice() == Theme::Auto
            {
                t.apply_theme();
            }
        });
        let w = self.weak();
        comfort_pop.brightness.connect_value_changed(move |sc| {
            let v = sc.value();
            store::update_settings(|s| s.brightness = v);
            if let Some(t) = w.upgrade() {
                t.apply_theme();
            }
        });
        let w = self.weak();
        comfort_pop.contrast.connect_value_changed(move |sc| {
            let v = sc.value();
            store::update_settings(|s| s.contrast = v);
            if let Some(t) = w.upgrade() {
                t.apply_theme();
            }
        });
        let b_sc = comfort_pop.brightness.clone();
        let c_sc = comfort_pop.contrast.clone();
        comfort_pop.reset_btn.connect_clicked(move |_| {
            b_sc.set_value(0.0);
            c_sc.set_value(1.0);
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
                    t.thumbs.set_current_page(p);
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
            cb.history_changed = Some(Rc::new(move |back, fwd| {
                if let Some(t) = w.upgrade() {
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
                if let Some(t) = w.upgrade() {
                    t.show_context_menu(x, y);
                }
            }));
        }

        let w = self.weak();
        self.page_entry.connect_activate(move |e| {
            let Some(t) = w.upgrade() else { return };
            if let Ok(n) = e.text().trim().parse::<i32>() {
                t.view.record_jump();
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
                t.view.record_jump();
                t.view.scroll_to_page(b.page, Some(b.y + 20.0), false);
            }
        });
        let w = self.weak();
        self.hl_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let Some(key) = t.st.borrow().key.clone() else { return };
            if let Some(h) = store::doc(&key).highlights.get(row.index() as usize) {
                let y = h.rects.first().map(|r| r[1]).unwrap_or(0.0);
                t.view.record_jump();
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
                t.thumbs.shutdown();
                if let Some(c) = t.st.borrow_mut().search.cancel.take() {
                    c.store(true, Ordering::Relaxed);
                }
                store::save_now();
                let _ = unsafe { t.win.steal_data::<Rc<Window>>("pdfv-ctrl") };
            }
            glib::Propagation::Proceed
        });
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
            ("Ctrl+I", "Cycle theme (Light / Sepia / Dark)"),
            ("Ctrl+R / Ctrl+Shift+R", "Rotate clockwise / counterclockwise"),
            ("Ctrl+Shift+M", "Toggle crop blank margins"),
            ("Alt+Left / Alt+Right", "Back / forward jump history"),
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
