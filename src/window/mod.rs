//! Main window: header bar, tab bar, sidebar (contents / bookmarks / highlights),
//! find bar, read-aloud bar, loading overlay and all actions.

use crate::debug::Timer;
use crate::loader::{self, LoadMsg};
use crate::pdf::{self, RectF};
use crate::store::{self, Bookmark, Highlight, LayoutMode, Theme};
use crate::tts::{self, Status, Tts};
use crate::view::{EffectiveTheme, Hits, PdfView, DPI_SCALE};
use gtk::{gdk, gio, glib, prelude::*};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

mod comfort;
mod highlights;
mod open;
mod panes;
mod recent;
mod results;
mod search;
mod sidebar;
mod split;
mod splitview;
mod tabs;
mod theme;
mod thumbs;

use sidebar::reveal_row;
use tabs::Tab;

#[derive(Default)]
struct Search {
    query: String,
    case: bool,
    word: bool,
    regex: bool,
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
    hits: Hits,
    /// Sidebar rows, one per hit.
    rows: gtk::StringList,
    cur: Option<usize>,
    done: bool,
    error: Option<String>,
    /// Restarted by focusing the tab: don't scroll to the first match.
    quiet: bool,
}

#[derive(Default)]
struct WinSt {
    /// In tab bar order; members of a split are adjacent.
    tabs: Vec<Tab>,
    /// Also the focused pane of a split view.
    active_tab: u64,
    next_tab_id: u64,
    splits: split::Splits,
    /// Tab being dragged.
    dragging: Option<u64>,
    /// Counts tab switches, to know which copy of a document was used last.
    used: u64,
    /// Document (key) the sidebar lists were built for.
    sidebar_doc: Option<String>,
    suppress_search: bool,
    /// Tab read-aloud is bound to (reading or not).
    tts_tab: Option<u64>,
    recent_uris: Vec<String>,
    toast_timer: Option<glib::SourceId>,
    /// Targets of the contents rows (active tab; empty until the pane is shown).
    outline: Vec<Option<pdf::Dest>>,
    outline_stale: bool,
}

impl WinSt {
    fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == self.active_tab)
    }

    fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active_tab;
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Tab showing this document; of several copies the one used last.
    fn find_by_key(&self, key: &str) -> Option<u64> {
        self.tabs.iter().filter(|t| t.key.as_deref() == Some(key)).max_by_key(|t| t.used).map(|t| t.id)
    }
}

pub struct Window {
    pub win: gtk::ApplicationWindow,
    tab_bar: gtk::Box,
    tab_strip: gtk::Box,
    panes: splitview::SplitView,
    split_menu: gio::Menu,
    tab_menu: gtk::PopoverMenu,
    title: gtk::Label,
    page_entry: gtk::Entry,
    page_total: gtk::Label,
    zoom_btn: gtk::Button,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_count: gtk::Label,
    case_btn: gtk::ToggleButton,
    word_btn: gtk::ToggleButton,
    regex_btn: gtk::ToggleButton,
    paned: gtk::Paned,
    sidebar: gtk::Box,
    sidebar_btn: gtk::ToggleButton,
    sidebar_stack: gtk::Stack,
    outline_list: gtk::ListBox,
    bm_list: gtk::ListBox,
    hl_list: gtk::ListBox,
    results: results::ResultsList,
    thumbs: Rc<thumbs::ThumbStrip>,
    sys_theme: Rc<theme::SystemTheme>,
    loading: gtk::Box,
    loading_label: gtk::Label,
    loading_bar: gtk::ProgressBar,
    empty: gtk::Box,
    recent_box: gtk::Box,
    recent_list: gtk::ListBox,
    recent_menu: gio::Menu,
    toast: gtk::Revealer,
    toast_label: gtk::Label,
    tts_btn: gtk::ToggleButton,
    tts_play: gtk::Button,
    tts_resume_btn: gtk::Button,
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
.sidebar-list row:selected, .thumb-list row.thumb-current { background-color: alpha(@theme_selected_bg_color, 0.28); color: @theme_fg_color; border-radius: 6px; }
.sidebar-list .toc-top { font-weight: 600; }
.sidebar-switcher button { min-height: 26px; padding: 2px 10px; }
.thumb-page { background: white; box-shadow: 0 1px 3px alpha(black, 0.25); }
.empty-title { font-size: 20px; font-weight: bold; }
.tts-bar { padding: 6px 10px; border-top: 1px solid alpha(currentColor, 0.15); }
.page-entry { min-width: 0; }
headerbar box.start, headerbar box.end { border-spacing: 3px; }
/* Two panes; the icon theme's "dual view" looks like an open book. */
.split-icon box { min-width: 5px; min-height: 10px; border: 1.5px solid currentColor; }
.split-icon box:first-child { border-radius: 2px 0 0 2px; border-right-width: 0; }
.split-icon box:last-child { border-radius: 0 2px 2px 0; background-color: alpha(currentColor, 0.35); }
.split-divider { background-color: @theme_bg_color; border-left: 1px solid alpha(currentColor, 0.18); border-right: 1px solid alpha(currentColor, 0.18); }
.split-divider:hover, .split-divider:active { background-color: @theme_selected_bg_color; }
.split-drop { background-color: alpha(@theme_selected_bg_color, 0.30); border: 2px solid @theme_selected_bg_color; border-radius: 6px; }
.pane-bar { padding: 1px 4px 1px 10px; border-top: 2px solid transparent; border-bottom: 1px solid alpha(currentColor, 0.15); }
.pane-bar button { min-width: 22px; min-height: 22px; padding: 0; }
.pane-bar.active-pane { background-color: alpha(@theme_selected_bg_color, 0.16); border-top-color: @theme_selected_bg_color; }
.pane-bar.active-pane .pane-title { font-weight: 600; }
.pane-bar:not(.active-pane) .pane-title { opacity: 0.7; }
.tab-bar { padding: 3px 6px; border-bottom: 1px solid alpha(currentColor, 0.15); }
.tab-item { min-width: 140px; margin-right: 4px; padding: 3px 6px 3px 10px; border-radius: 6px; border: 1px solid transparent; }
.tab-item:hover { background-color: alpha(currentColor, 0.06); }
.tab-item.active-tab { background-color: alpha(currentColor, 0.12); border-color: alpha(currentColor, 0.15); font-weight: 600; }
.tab-item.split { margin-right: 0; border-color: alpha(currentColor, 0.22); border-radius: 0; border-left-width: 0; }
.tab-item.split-first { border-left-width: 1px; border-top-left-radius: 6px; border-bottom-left-radius: 6px; }
.tab-item.split-last { margin-right: 4px; border-top-right-radius: 6px; border-bottom-right-radius: 6px; }
.tab-item.split-shown { background-color: alpha(@theme_selected_bg_color, 0.10); border-color: alpha(@theme_selected_bg_color, 0.55); }
.tab-item.split-shown.active-tab { background-color: alpha(@theme_selected_bg_color, 0.30); }
.tab-item.drop-before { box-shadow: inset 3px 0 @theme_selected_bg_color; }
.tab-item.drop-after { box-shadow: inset -3px 0 @theme_selected_bg_color; }
.tab-close { min-width: 18px; min-height: 18px; padding: 0; }
.comfort-popover .linked togglebutton { padding: 4px 8px; min-width: 0; }
popover.menu > contents { min-width: 345px; }
"#;

pub fn load_css() {
    let p = gtk::CssProvider::new();
    p.load_from_string(CSS);
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &p, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    highlights::load_highlight_css();
}

fn icon_btn(icon: &str, tip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tip).build()
}

fn split_icon() -> gtk::Box {
    let icon = gtk::Box::builder().css_classes(["split-icon"]).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    icon.append(&gtk::Box::default());
    icon.append(&gtk::Box::default());
    icon
}

/// Let Escape dismiss a dialog window.
fn close_on_escape(dlg: &gtk::Window) {
    let keys = gtk::EventControllerKey::new();
    let d = dlg.downgrade();
    keys.connect_key_pressed(move |_, k, _, _| match d.upgrade() {
        Some(d) if k == gdk::Key::Escape => {
            d.close();
            glib::Propagation::Stop
        }
        _ => glib::Propagation::Proceed,
    });
    dlg.add_controller(keys);
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(child).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build()
}

/// Let a bar be narrower than its contents (scrolled sideways then), so that
/// it doesn't dictate the width of the document area, even while hidden.
fn narrowable(bar: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(bar).hscrollbar_policy(gtk::PolicyType::External).vscrollbar_policy(gtk::PolicyType::Never).build()
}

impl Window {
    /// Return an existing Window owned by `app` (active window preferred), if any.
    pub fn existing(app: &gtk::Application) -> Option<Rc<Self>> {
        let candidate = app.active_window().or_else(|| app.windows().into_iter().next())?;
        let app_win = candidate.downcast::<gtk::ApplicationWindow>().ok()?;
        unsafe { app_win.data::<Rc<Window>>("pdfv-ctrl").map(|p| p.as_ref().clone()) }
    }

    pub fn new(app: &gtk::Application) -> Rc<Self> {
        let settings = store::settings();
        let win = gtk::ApplicationWindow::builder().application(app).title("PDF Viewer").default_width(settings.window.0.max(400)).default_height(settings.window.1.max(300)).maximized(settings.maximized).build();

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
        let page_nav_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        page_nav_box.add_css_class("linked");
        page_nav_box.append(&prev_btn);
        page_nav_box.append(&next_btn);
        let page_entry = gtk::Entry::builder().width_chars(4).max_width_chars(5).xalign(1.0).input_purpose(gtk::InputPurpose::Digits).css_classes(["page-entry"]).build();
        let page_total = gtk::Label::new(Some("/ 0"));
        let page_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        page_box.append(&page_entry);
        page_box.append(&page_total);
        header.pack_start(&open_btn);
        header.pack_start(&sidebar_btn);
        header.pack_start(&hist_box);
        header.pack_start(&page_nav_box);
        header.pack_start(&page_box);

        let title = gtk::Label::builder().label("PDF Viewer").ellipsize(gtk::pango::EllipsizeMode::Middle).css_classes(["title"]).build();
        header.set_title_widget(Some(&title));

        let menu = gio::Menu::new();
        let m0 = gio::Menu::new();
        m0.append(Some("New Tab"), Some("win.new-tab"));
        m0.append(Some("Duplicate Tab"), Some("win.duplicate-tab"));
        let split_menu = gio::Menu::new();
        m0.append_submenu(Some("Split View"), &split_menu);
        let recent_menu = gio::Menu::new();
        m0.append_submenu(Some("Recent Documents"), &recent_menu);
        menu.append_section(None, &m0);
        let m1 = gio::Menu::new();
        m1.append(Some("Save Copy with Highlights…"), Some("win.save-highlights"));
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
        m2.append(Some("Resume Reading"), Some("win.tts-resume"));
        m2.append(Some("Read Selection"), Some("win.tts-selection"));
        m2.append(Some("Follow Read-Aloud"), Some("win.tts-follow"));
        m2.append(Some("Skip Header & Footer"), Some("win.tts-skip-margins"));
        menu.append_section(None, &m2);
        let m3 = gio::Menu::new();
        m3.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        m3.append(Some("About"), Some("win.about"));
        menu.append_section(None, &m3);
        let menu_btn = gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Menu").build();
        header.pack_end(&menu_btn);
        let split_btn = gtk::MenuButton::builder().child(&split_icon()).menu_model(&split_menu).tooltip_text("Split view (Ctrl+\\ shows this document side by side)").build();
        header.pack_end(&split_btn);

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

        // ---------------- tab bar (hidden until a document is open)
        let tab_strip = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).hexpand(true).build();
        let tab_scroll = gtk::ScrolledWindow::builder()
            .child(&tab_strip)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .build();
        let new_tab_btn = icon_btn("tab-new-symbolic", "New tab (Ctrl+T)");
        new_tab_btn.add_css_class("flat");
        new_tab_btn.set_action_name(Some("win.new-tab"));
        let tab_bar = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(4).css_classes(["tab-bar"]).visible(false).build();
        tab_bar.append(&tab_scroll);
        tab_bar.append(&new_tab_btn);

        // ---------------- find bar
        let search_entry = gtk::SearchEntry::builder().placeholder_text("Find in document").width_chars(30).build();
        let s_prev = icon_btn("go-up-symbolic", "Previous match (Shift+Enter)");
        s_prev.set_action_name(Some("win.find-prev"));
        let s_next = icon_btn("go-down-symbolic", "Next match (Enter)");
        s_next.set_action_name(Some("win.find-next"));
        let case_btn = gtk::ToggleButton::builder().label("Aa").tooltip_text("Match case").build();
        let word_btn = gtk::ToggleButton::builder().label("W").tooltip_text("Whole words").build();
        let regex_btn = gtk::ToggleButton::builder().label(".*").tooltip_text("Regular expression").build();
        let search_count = gtk::Label::builder().width_chars(12).css_classes(["dim-label"]).build();
        let web_btn = icon_btn("web-browser-symbolic", "Search the web (Ctrl+E)");
        web_btn.set_action_name(Some("win.web-search"));
        let sbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        nav.add_css_class("linked");
        nav.append(&s_prev);
        nav.append(&s_next);
        for w in [
            search_entry.upcast_ref::<gtk::Widget>(),
            nav.upcast_ref(),
            case_btn.upcast_ref(),
            word_btn.upcast_ref(),
            regex_btn.upcast_ref(),
            search_count.upcast_ref(),
            web_btn.upcast_ref(),
        ] {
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
        // The list exists before the window controller does; it is linked below.
        let controller: Rc<RefCell<std::rc::Weak<Self>>> = Rc::default();
        let c = controller.clone();
        let results = results::ResultsList::new(move |pos, clicked| {
            let Some(t) = c.borrow().upgrade() else { return };
            let shown = t.st.borrow().active().and_then(|tab| tab.search.cur);
            if clicked || shown != Some(pos) {
                t.jump_to_hit(pos);
            }
        });
        // Icon-only tabs (the title becomes the tooltip).
        stack.add_titled(&scrolled(&outline_list), Some("outline"), "Contents").set_icon_name("view-list-symbolic");
        stack.add_titled(&scrolled(&bm_list), Some("bookmarks"), "Bookmarks").set_icon_name("user-bookmarks-symbolic");
        stack.add_titled(&highlights::build_highlights_pane(&hl_list), Some("highlights"), "Highlights").set_icon_name("document-edit-symbolic");
        stack.add_titled(&thumbs.widget, Some("thumbs"), "Pages").set_icon_name("view-grid-symbolic");
        stack.add_titled(&results.widget, Some("results"), "Search Results").set_icon_name("system-search-symbolic");
        let switcher = gtk::StackSwitcher::builder().stack(&stack).halign(gtk::Align::Center).margin_top(6).margin_bottom(6).css_classes(["sidebar-switcher"]).build();
        let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar.append(&switcher);
        sidebar.append(&stack);
        sidebar.set_size_request(240, -1);
        sidebar.set_visible(settings.sidebar);
        sidebar_btn.set_active(settings.sidebar);

        // ---------------- document panes + message overlay
        let panes = splitview::SplitView::default();
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&panes));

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
        let (recent_box, recent_list) = recent::build_recent_widget();
        empty.append(&recent_box);
        // This and the progress card are placed over the active pane by `sync_overlays`.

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
        let tts_resume_btn = gtk::Button::builder()
            .label("Resume")
            .tooltip_text("Resume reading from last spoken position")
            .css_classes(["suggested-action"])
            .visible(false)
            .build();
        tts_resume_btn.set_action_name(Some("win.tts-resume"));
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
        tbox.append(&tts_resume_btn);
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
        right.append(&narrowable(&search_bar));
        right.append(&overlay);
        right.append(&narrowable(&tts_bar));
        let paned = gtk::Paned::builder().orientation(gtk::Orientation::Horizontal).start_child(&sidebar).end_child(&right).resize_start_child(false).shrink_start_child(false).position(settings.sidebar_width.max(240)).vexpand(true).build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&tab_bar);
        root.append(&paned);
        win.set_child(Some(&root));
        let tab_menu = gtk::PopoverMenu::from_model(None::<&gio::Menu>);
        tab_menu.set_has_arrow(false);
        tab_menu.set_halign(gtk::Align::Start);
        tab_menu.set_parent(&root);

        let ctx_model = gio::Menu::new();
        let c1 = gio::Menu::new();
        c1.append(Some("Copy"), Some("win.copy"));
        c1.append(Some("Copy Link Address"), Some("win.copy-link"));
        c1.append(Some("Highlight"), Some("win.highlight"));
        c1.append_submenu(Some("Highlight Color"), &highlights::color_submenu("win.highlight-color"));
        c1.append(Some("Search the Web"), Some("win.web-search"));
        ctx_model.append_section(None, &c1);
        let c2 = gio::Menu::new();
        c2.append(Some("Edit Highlight Note…"), Some("win.edit-highlight-note"));
        c2.append_submenu(Some("Change Highlight Color"), &highlights::color_submenu("win.recolor-highlight"));
        c2.append(Some("Remove Highlight"), Some("win.remove-highlight"));
        ctx_model.append_section(None, &c2);
        let c3 = gio::Menu::new();
        c3.append(Some("Read Aloud From Here"), Some("win.tts-here"));
        c3.append(Some("Read Selection"), Some("win.tts-selection"));
        c3.append(Some("Bookmark This Spot"), Some("win.bookmark-here"));
        ctx_model.append_section(None, &c3);
        let c4 = gio::Menu::new();
        c4.append(Some("Duplicate Tab"), Some("win.duplicate-tab"));
        c4.append(Some("This Document Side by Side"), Some("win.split-same"));
        ctx_model.append_section(None, &c4);
        let ctx_menu = gtk::PopoverMenu::from_model(Some(&ctx_model));
        ctx_menu.set_has_arrow(false);
        ctx_menu.set_halign(gtk::Align::Start);

        let dummy_view = PdfView::default();
        let tts = Tts::new(&dummy_view, settings.voice.clone(), settings.rate, settings.follow, settings.skip_margins);
        let sys_theme = theme::SystemTheme::new();

        let this = Rc::new(Self {
            win,
            tab_bar,
            tab_strip,
            panes,
            split_menu,
            tab_menu,
            title,
            page_entry,
            page_total,
            zoom_btn,
            search_bar,
            search_entry,
            search_count,
            case_btn,
            word_btn,
            regex_btn,
            paned,
            sidebar,
            sidebar_btn,
            sidebar_stack: stack,
            outline_list,
            bm_list,
            hl_list,
            results,
            thumbs,
            sys_theme,
            loading,
            loading_label,
            loading_bar,
            empty,
            recent_box,
            recent_list,
            recent_menu,
            toast,
            toast_label,
            tts_btn,
            tts_play,
            tts_resume_btn,
            tts_status,
            follow_btn,
            ctx_menu,
            tts,
            st: RefCell::new(WinSt::default()),
        });
        *controller.borrow_mut() = Rc::downgrade(&this);
        this.setup_actions(app);
        this.connect_signals(&voice_dd, &rate_spin, &comfort_pop);
        // The menu lists the open tabs, so fill it whenever it is opened.
        for b in [&split_btn, &menu_btn] {
            let w = this.weak();
            b.connect_active_notify(move |b| {
                if let Some(t) = w.upgrade().filter(|_| b.is_active()) {
                    t.refresh_split_menu();
                }
            });
        }
        this.new_tab();
        this.refresh_recent();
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

    /// Set a toggle's shown state without running its handler.
    fn set_state(&self, name: &str, v: bool) {
        if let Some(a) = self.win.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
            a.set_state(&v.to_variant());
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

    fn update_doc_actions(&self) {
        let has = self.has_doc();
        for a in [
            "zoom-in", "zoom-out", "zoom-fit", "zoom-reset", "bookmark-add", "find",
            "prev-page", "next-page", "goto-page", "save-highlights",
            "rotate-cw", "rotate-ccw", "crop-margins",
        ] {
            self.set_enabled(a, has);
        }
        self.set_enabled("tts-toggle", has || self.tts.is_active()); // may be reading in another pane
        let view = self.active_view();
        self.set_enabled("nav-back", has && view.can_go_back());
        self.set_enabled("nav-forward", has && view.can_go_forward());
        let sel = view.selection().is_some();
        for a in ["copy", "highlight", "tts-selection"] {
            self.set_enabled(a, sel);
        }
    }

    pub(super) fn effective_theme(&self) -> EffectiveTheme {
        match store::settings().theme_choice() {
            Theme::Auto => {
                if self.sys_theme.is_dark() { EffectiveTheme::Dark } else { EffectiveTheme::Light }
            }
            Theme::Light => EffectiveTheme::Light,
            Theme::Dark => EffectiveTheme::Dark,
            Theme::Sepia => EffectiveTheme::Sepia,
        }
    }

    fn views(&self) -> Vec<PdfView> {
        self.st.borrow().tabs.iter().map(|t| t.view.clone()).collect()
    }

    fn apply_canvas_visuals(&self) {
        let s = store::settings();
        let eff = self.effective_theme();
        for v in self.views() {
            v.set_visual_theme(eff, s.brightness, s.contrast);
        }
    }

    fn apply_theme(&self) {
        let eff = self.effective_theme();
        let want_dark = eff == EffectiveTheme::Dark;
        if let Some(gs) = gtk::Settings::default()
            && gs.is_gtk_application_prefer_dark_theme() != want_dark
        {
            gs.set_gtk_application_prefer_dark_theme(want_dark);
        }
        self.apply_canvas_visuals();
    }

    fn rotate_by(self: &Rc<Self>, delta: i32) {
        let view = self.active_view();
        let rot = ((view.rotation() as i32 + delta).rem_euclid(360)) as u16;
        view.set_rotation(rot);
        self.thumbs.set_rotation(rot);
        if let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) {
            store::update_doc(&key, |d| d.rotation = rot);
        }
    }

    // ------------------------------------------------------------ actions

    fn setup_actions(self: &Rc<Self>, app: &gtk::Application) {
        let s = store::settings();
        self.action("open", |t| t.open_dialog());
        {
            let a = gio::SimpleAction::new("open-recent", Some(glib::VariantTy::STRING));
            let w = self.weak();
            a.connect_activate(move |_, param| {
                if let (Some(t), Some(uri)) = (w.upgrade(), param.and_then(|v| v.get::<String>())) {
                    t.open_again(gio::File::for_uri(&uri));
                }
            });
            self.win.add_action(&a);
        }
        self.action("clear-recent", |t| {
            store::clear_recent();
            t.refresh_recent();
            t.toast("Cleared recent documents");
        });
        self.action("new-tab", |t| {
            t.new_tab();
        });
        self.setup_pane_actions();
        self.action("next-tab", |t| t.switch_tab_rel(1));
        self.action("prev-tab", |t| t.switch_tab_rel(-1));
        for i in 0..9usize {
            let name = format!("tab-{}", i + 1);
            self.action(&name, move |t| t.switch_tab_index(i));
        }
        self.action("cancel-load", |t| t.cancel_loading());
        self.action("zoom-in", |t| t.active_view().zoom_step(true));
        self.action("zoom-out", |t| t.active_view().zoom_step(false));
        self.action("zoom-in-fine", |t| t.active_view().zoom_fine(true));
        self.action("zoom-out-fine", |t| t.active_view().zoom_fine(false));
        self.action("zoom-fit", |t| t.active_view().set_fit_width());
        self.action("zoom-reset", |t| t.active_view().zoom_to(DPI_SCALE, None, false));
        self.action("prev-page", |t| t.active_view().step_page(-1));
        self.action("next-page", |t| t.active_view().step_page(1));
        self.action("nav-back", |t| t.active_view().jump(true));
        self.action("nav-forward", |t| t.active_view().jump(false));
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
                for v in t.views() {
                    v.set_layout_mode(mode);
                }
            }
        });
        self.win.add_action(&layout_act);

        self.toggle_action("cover-page", s.cover_page, |t, v| {
            for view in t.views() {
                view.set_cover_page(v);
            }
            store::update_settings(|s| s.cover_page = v);
        });
        self.toggle_action("crop-margins", false, |t, v| {
            t.active_view().set_crop_margins(v);
            if let Some(key) = t.st.borrow().active().and_then(|tab| tab.key.clone()) {
                store::update_doc(&key, |d| d.crop_margins = v);
            }
        });
        self.toggle_action("sidebar", s.sidebar, |t, v| {
            t.sidebar.set_visible(v);
            if t.sidebar_btn.is_active() != v {
                t.sidebar_btn.set_active(v);
            }
            t.sync_sidebar();
            store::update_settings(|s| s.sidebar = v);
        });
        self.action("find", |t| {
            t.search_bar.set_search_mode(true);
            t.search_entry.grab_focus();
            if let Some((_, _, text)) = t.active_view().selection() {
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
                && f.is::<gtk::Text>()
            {
                let _ = f.activate_action("clipboard.copy", None);
                return;
            }
            if let Some((_, _, text)) = t.active_view().selection() {
                t.win.clipboard().set_text(&text);
                t.toast("Copied");
            }
        });
        self.action("copy-link", |t| {
            let link = t.st.borrow().active().and_then(|tab| tab.ctx_link.clone());
            if let Some(u) = link {
                t.win.clipboard().set_text(&u);
                t.toast("Link address copied");
            }
        });
        self.action("highlight", |t| t.add_highlight());
        self.setup_highlight_actions(s.highlight_color);
        self.action("remove-highlight", |t| {
            if let Some(i) = t.ctx_store_highlight() {
                if let Some(tab) = t.st.borrow_mut().active_mut() {
                    tab.ctx_hl = None;
                }
                t.remove_highlight(i);
            }
        });
        self.action("web-search", |t| t.web_search());
        self.action("bookmark-add", |t| {
            let (p, _, y) = t.active_view().top_point();
            t.add_bookmark(p, y);
        });
        self.action("bookmark-here", |t| {
            let ctx = t.st.borrow().active().and_then(|tab| tab.ctx);
            if let Some((p, _, y)) = ctx {
                t.add_bookmark(p, (y - 10.0).max(0.0));
            }
        });
        self.action("tts-toggle", |t| t.tts_toggle());
        self.action("tts-resume", |t| t.tts_resume());
        self.action("tts-selection", |t| t.tts_selection());
        self.action("tts-stop", |t| t.tts.stop());
        self.action("tts-next", |t| t.tts.skip(1));
        self.action("tts-prev", |t| t.tts.skip(-1));
        self.action("tts-here", |t| {
            let ctx = t.st.borrow().active().and_then(|tab| tab.ctx);
            if let Some((p, x, y)) = ctx {
                t.bind_tts();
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
            ("win.new-tab", &["<Ctrl>t"]),
            ("win.close-tab", &["<Ctrl>w"]),
            ("win.duplicate-tab", &["<Ctrl><Shift>k"]),
            ("win.split-same", &["<Ctrl>backslash"]),
            ("win.pane-next", &["F6"]),
            ("win.pane-prev", &["<Shift>F6"]),
            ("win.next-tab", &["<Ctrl>Page_Down"]),
            ("win.prev-tab", &["<Ctrl>Page_Up"]),
            ("win.tab-1", &["<Ctrl>1"]),
            ("win.tab-2", &["<Ctrl>2"]),
            ("win.tab-3", &["<Ctrl>3"]),
            ("win.tab-4", &["<Ctrl>4"]),
            ("win.tab-5", &["<Ctrl>5"]),
            ("win.tab-6", &["<Ctrl>6"]),
            ("win.tab-7", &["<Ctrl>7"]),
            ("win.tab-8", &["<Ctrl>8"]),
            ("win.tab-9", &["<Ctrl>9"]),
            ("win.find", &["<Ctrl>f", "slash"]),
            ("win.find-next", &["<Ctrl>g", "F3"]),
            ("win.find-prev", &["<Ctrl><Shift>g", "<Shift>F3"]),
            ("win.zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "plus"]),
            ("win.zoom-in-fine", &["<Ctrl>KP_Add"]),
            ("win.zoom-out", &["<Ctrl>minus", "minus"]),
            ("win.zoom-out-fine", &["<Ctrl>KP_Subtract"]),
            ("win.zoom-fit", &["<Ctrl>0"]),
            ("win.zoom-reset", &["<Ctrl><Alt>0"]),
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
            ("win.save-highlights", &["<Ctrl><Shift>s"]),
            ("win.web-search", &["<Ctrl>e"]),
            ("win.tts-toggle", &["F5"]),
            ("win.tts-selection", &["<Ctrl>F5"]),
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
                t.sync_sidebar();
            }
        });
        let w = self.weak();
        self.thumbs.connect_select(move |page| {
            if let Some(t) = w.upgrade() {
                let view = t.active_view();
                view.record_jump();
                view.scroll_to_page(page, None, false);
                view.grab_focus();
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
                t.apply_canvas_visuals();
            }
        });
        let w = self.weak();
        comfort_pop.contrast.connect_value_changed(move |sc| {
            let v = sc.value();
            store::update_settings(|s| s.contrast = v);
            if let Some(t) = w.upgrade() {
                t.apply_canvas_visuals();
            }
        });
        let b_sc = comfort_pop.brightness.clone();
        let c_sc = comfort_pop.contrast.clone();
        comfort_pop.reset_btn.connect_clicked(move |_| {
            b_sc.set_value(0.0);
            c_sc.set_value(1.0);
        });

        let w = self.weak();
        self.page_entry.connect_activate(move |e| {
            let Some(t) = w.upgrade() else { return };
            let view = t.active_view();
            if let Ok(n) = e.text().trim().parse::<i32>() {
                view.record_jump();
                view.scroll_to_page(n - 1, None, false);
            }
            e.set_text(&(view.current_page() + 1).to_string()); // tidy up invalid or out-of-range input
            view.grab_focus();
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
        for b in [&self.case_btn, &self.word_btn, &self.regex_btn] {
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
                // The bar serves every pane on screen.
                let ids: Vec<u64> = t.st.borrow().tabs.iter().map(|tab| tab.id).collect();
                for id in ids {
                    t.clear_search_for(id);
                }
                t.active_view().grab_focus();
            } else if !t.search_entry.text().is_empty() {
                t.start_search();
            }
        });

        // Recent documents click.
        let w = self.weak();
        self.recent_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let uri = t.st.borrow().recent_uris.get(row.index() as usize).cloned();
            if let Some(uri) = uri {
                t.open_again(gio::File::for_uri(&uri));
            }
        });

        // Outline / bookmarks / highlights navigation.
        let w = self.weak();
        self.outline_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let d = t.st.borrow().outline.get(row.index() as usize).copied().flatten();
            if let Some(d) = d {
                t.active_view().goto_dest(d);
            }
        });
        let w = self.weak();
        self.bm_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let Some(key) = t.st.borrow().active().and_then(|tab| tab.key.clone()) else { return };
            if let Some(b) = store::doc(&key).bookmarks.get(row.index() as usize) {
                let view = t.active_view();
                view.record_jump();
                view.scroll_to_page(b.page, Some(b.y + 20.0), false);
            }
        });
        let w = self.weak();
        self.hl_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let target = t.st.borrow().active().and_then(|tab| tab.hl_entries.get(row.index() as usize)).map(|h| {
                let y = h.rects.first().map(|r| r.y1).unwrap_or(0.0);
                (h.page, y)
            });
            if let Some((page, y)) = target {
                let view = t.active_view();
                view.record_jump();
                view.scroll_to_page(page, Some(y), false);
            }
        });
        // Read aloud.
        let w = self.weak();
        self.tts.connect_status(move |s| {
            let Some(t) = w.upgrade() else { return };
            let (icon, text) = match &s {
                Status::Idle => ("media-playback-start-symbolic", String::new()),
                Status::Buffering => ("media-playback-pause-symbolic", "Buffering…".into()),
                Status::Playing(p, Some(eng)) => ("media-playback-pause-symbolic", format!("Reading page {} ({eng})", p + 1)),
                Status::Playing(p, None) => ("media-playback-pause-symbolic", format!("Reading page {}", p + 1)),
                Status::Paused => ("media-playback-start-symbolic", "Paused".into()),
                Status::Error(e) => {
                    t.toast(e);
                    ("media-playback-start-symbolic", e.clone())
                }
            };
            t.tts_play.set_icon_name(icon);
            t.tts_status.set_text(&text);
            t.set_enabled("tts-toggle", t.has_doc() || t.tts.is_active());
            t.update_tts_resume_button();
        });
        let w = self.weak();
        self.tts.connect_position(move |page, ch| {
            let Some(t) = w.upgrade() else { return };
            let key = {
                let st = t.st.borrow();
                st.tts_tab.and_then(|id| st.tab(id)).and_then(|tab| tab.key.clone())
            };
            if let Some(key) = key {
                store::update_doc(&key, |d| d.tts_pos = Some((page, ch)));
            }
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

        // Drag & drop a file onto the window (opens in a new tab).
        let drop = gtk::DropTarget::new(gio::File::static_type(), gdk::DragAction::COPY);
        let w = self.weak();
        drop.connect_drop(move |_, v, _, _| {
            let (Some(t), Ok(f)) = (w.upgrade(), v.get::<gio::File>()) else { return false };
            t.open_again(f);
            true
        });
        self.win.add_controller(drop);

        // Capture-phase Ctrl+Tab / Ctrl+Shift+Tab before GTK focus traversal steals them.
        let tab_keys = gtk::EventControllerKey::new();
        tab_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = self.weak();
        tab_keys.connect_key_pressed(move |_, k, _, m| {
            let Some(t) = w.upgrade() else { return glib::Propagation::Proceed };
            if m.contains(gdk::ModifierType::CONTROL_MASK) {
                if k == gdk::Key::ISO_Left_Tab || (k == gdk::Key::Tab && m.contains(gdk::ModifierType::SHIFT_MASK)) {
                    t.switch_tab_rel(-1);
                    return glib::Propagation::Stop;
                }
                if k == gdk::Key::Tab {
                    t.switch_tab_rel(1);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.win.add_controller(tab_keys);

        // Escape clears selection / exits fullscreen.
        let keys = gtk::EventControllerKey::new();
        let w = self.weak();
        keys.connect_key_pressed(move |_, k, _, _| {
            let Some(t) = w.upgrade() else { return glib::Propagation::Proceed };
            if k == gdk::Key::Escape {
                if t.win.is_fullscreen() {
                    t.win.unfullscreen();
                }
                t.active_view().clear_selection();
            }
            glib::Propagation::Proceed
        });
        self.win.add_controller(keys);

        let w = self.weak();
        self.win.connect_close_request(move |_| {
            if let Some(t) = w.upgrade() {
                t.tts.stop();
                t.thumbs.clear();
                t.ctx_menu.popdown();
                if t.ctx_menu.parent().is_some() {
                    t.ctx_menu.unparent();
                }
                t.tab_menu.unparent();
                t.shutdown_all_tabs();
                let (w, h) = t.win.default_size();
                let (maximized, sidebar_width) = (t.win.is_maximized(), t.paned.position());
                store::update_settings(|s| {
                    s.window = (w, h);
                    s.maximized = maximized;
                    s.sidebar_width = sidebar_width;
                });
                store::save_now();
                let _ = unsafe { t.win.steal_data::<Rc<Window>>("pdfv-ctrl") };
            }
            glib::Propagation::Proceed
        });
    }

    // ------------------------------------------------------------ read aloud

    pub(super) fn update_tts_resume_button(&self) {
        let saved = self
            .st
            .borrow()
            .active()
            .and_then(|t| t.key.as_ref())
            .and_then(|k| store::doc(k).tts_pos);
        let show = saved.is_some() && !self.tts.is_active();
        if let Some((page, _)) = saved {
            self.tts_resume_btn.set_label(&format!("Resume p. {}", page + 1));
            self.tts_resume_btn.set_tooltip_text(Some(&format!("Resume reading from page {}", page + 1)));
        }
        self.tts_resume_btn.set_visible(show);
        self.set_enabled("tts-resume", saved.is_some());
    }

    /// Point read-aloud at the active tab, ending any reading elsewhere.
    fn bind_tts(&self) {
        self.tts_btn.set_active(true);
        let id = self.active_tab_id();
        if self.st.borrow().tts_tab != Some(id) {
            let view = self.active_view();
            self.tts.set_view(&view);
            self.tts.set_document(view.document());
            self.st.borrow_mut().tts_tab = Some(id);
        }
    }

    /// Forget the read-aloud document of a tab that closes or changes.
    fn unbind_tts(&self, id: u64) {
        if self.st.borrow().tts_tab == Some(id) {
            self.tts.set_view(&PdfView::default());
            self.tts.set_document(None);
            self.st.borrow_mut().tts_tab = None;
        }
    }

    fn tts_resume(self: &Rc<Self>) {
        let Some(key) = self.st.borrow().active().and_then(|t| t.key.clone()) else { return };
        let Some((page, ch)) = store::doc(&key).tts_pos else { return };
        if let Some(tab) = self.st.borrow_mut().active_mut() {
            tab.tts_prompted = true;
        }
        self.bind_tts();
        self.tts.start_from(page, ch);
    }

    fn tts_selection(self: &Rc<Self>) {
        let Some((page, rects, text)) = self.active_view().selection() else { return };
        if text.trim().is_empty() {
            return;
        }
        self.bind_tts();
        self.tts.start_selection(page, rects, &text);
    }

    fn tts_toggle(self: &Rc<Self>) {
        if self.tts.is_active() {
            self.tts_btn.set_active(true);
            self.tts.toggle_pause();
            return;
        }
        if !self.has_doc() {
            return;
        }
        self.tts_btn.set_active(true);
        let view = self.active_view();
        if let Some((p, rects, _)) = view.selection() {
            let r = rects.first().copied().unwrap_or_default();
            self.bind_tts();
            self.tts.start_at(p, r.x1, r.y1 + 1.0);
            return;
        }
        // Offer "Resume reading" once per tab if a saved spoken position exists.
        let saved = {
            let mut st = self.st.borrow_mut();
            if let Some(tab) = st.active_mut()
                && !tab.tts_prompted
                && let Some(key) = &tab.key
                && let Some((page, _)) = store::doc(key).tts_pos
            {
                tab.tts_prompted = true;
                Some(page)
            } else {
                None
            }
        };
        if let Some(page) = saved {
            self.update_tts_resume_button();
            self.tts_status.set_text(&format!("Saved position on page {} — click Resume or press F5 to start here", page + 1));
            self.tts_resume_btn.grab_focus();
            return;
        }
        let (p, x, y) = view.top_point();
        self.bind_tts();
        self.tts.start_at(p, x, y);
    }

    // ------------------------------------------------------------ shortcuts

    fn show_shortcuts(&self) {
        let rows = [
            ("Ctrl+O", "Open document"),
            ("Ctrl+T / Ctrl+W", "New tab / close tab"),
            ("Ctrl+Shift+K", "Duplicate tab (same document again)"),
            ("Ctrl+\\", "Same document side by side (up to 3 panes)"),
            ("F6 / Shift+F6", "Next / previous pane"),
            ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous tab"),
            ("Ctrl+1..9", "Switch to tab 1–9"),
            ("Ctrl+F or /", "Find"),
            ("Enter / Shift+Enter, F3", "Next / previous match"),
            ("Ctrl+E", "Search selection on the web"),
            ("Double / triple click", "Select word / line"),
            ("Ctrl+C", "Copy selection"),
            ("Ctrl+H", "Highlight selection"),
            ("Ctrl+Shift+S", "Save copy with highlights"),
            ("Ctrl+D", "Bookmark current position"),
            ("Ctrl + wheel, pinch, Ctrl +/-", "Zoom"),
            ("Ctrl+0 / Ctrl+Alt+0", "Fit width / actual size"),
            ("F9", "Toggle sidebar"),
            ("Ctrl+I", "Cycle theme (Light / Sepia / Dark)"),
            ("Ctrl+R / Ctrl+Shift+R", "Rotate clockwise / counterclockwise"),
            ("Ctrl+Shift+M", "Toggle crop blank margins"),
            ("Alt+Left / Alt+Right", "Back / forward jump history"),
            ("F5 / Shift+F5", "Read aloud: play-pause / stop"),
            ("Ctrl+F5", "Read selection only"),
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
        let dlg = gtk::Window::builder().transient_for(&self.win).modal(true).title("Keyboard Shortcuts").child(&grid).resizable(false).build();
        close_on_escape(&dlg);
        dlg.present();
    }
}
