//! The document canvas: a custom `gtk::Scrollable` widget that lays pages out
//! vertically, draws pre-rendered GPU textures for visible pages only, and
//! handles smooth scrolling, zoom, selection, links and overlays.

use crate::highlights::ViewHighlight;
use crate::pdf::{self, Dest, Link, LinkTarget, RectF};
use crate::render::{Job, RenderPool, Rendered};
use crate::store::LayoutMode;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub mod color;
pub mod crop;
mod draw;
mod history;
mod input;
pub mod jumps;
mod layout;
mod motion;

pub use color::EffectiveTheme;

const GAP: f64 = 12.0;
const MARGIN: f64 = 16.0;
pub const MIN_ZOOM: f64 = 0.1;
pub const MAX_ZOOM: f64 = 8.0;
const KEY_STEP: f64 = 70.0;
/// 100% zoom = 96 dpi.
pub const DPI_SCALE: f64 = 96.0 / 72.0;

fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("PDFV_DEBUG").is_some())
}

fn dbg_t() -> f64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Debug helper: logs sections slower than 4 ms when PDFV_DEBUG is set.
struct Timer(&'static str, std::time::Instant);
impl Timer {
    fn new(n: &'static str) -> Self {
        Timer(n, std::time::Instant::now())
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        let e = self.1.elapsed().as_secs_f64() * 1000.0;
        if e > 4.0 && debug() {
            eprintln!("[pdfv] {} took {:.1} ms", self.0, e);
        }
    }
}

pub struct Selection {
    pub page: i32,
    pub rects: Vec<RectF>,
    pub text: String,
}

#[derive(Default)]
pub struct Callbacks {
    pub page_changed: Option<Rc<dyn Fn(i32)>>,
    pub zoom_changed: Option<Rc<dyn Fn(f64)>>,
    pub selection_changed: Option<Rc<dyn Fn(bool)>>,
    pub history_changed: Option<Rc<dyn Fn(bool, bool)>>,
    pub open_uri: Option<Rc<dyn Fn(String)>>,
    pub context_menu: Option<Rc<dyn Fn(f64, f64)>>,
}

/// Pointer drag: (start x, start y, start point on a page, moved past threshold).
type Drag = (f64, f64, Option<(i32, f64, f64)>, bool);

pub struct State {
    doc: Option<poppler::Document>,
    doc_uri: Option<String>,
    doc_password: Option<String>,
    sizes: Vec<(f64, f64)>,
    crops: Vec<Option<RectF>>,
    crop_margins: bool,
    crop_cancel: Option<Arc<AtomicBool>>,
    crop_gen: u64,
    rotation: u16,
    layout_mode: LayoutMode,
    cover_page: bool,
    single_page: i32,
    xs: Vec<f64>,
    ys: Vec<f64>,
    rows: Vec<layout::LayoutRow>,
    content_w: f64,
    content_h: f64,
    zoom: f64,
    fit_width: bool,
    cache: HashMap<i32, (f64, gdk::Texture)>,
    pool: Option<RenderPool>,
    pool_gen: u64,
    theme: EffectiveTheme,
    brightness: f64,
    contrast: f64,
    jumps: jumps::JumpHistory,
    hits: Rc<Vec<(i32, RectF)>>,
    cur_hit: Option<usize>,
    highlights: Vec<ViewHighlight>,
    selection: Option<Selection>,
    tts: Vec<(i32, RectF)>,
    /// The word being spoken, drawn on top of `tts` (the sentence).
    tts_word: Vec<(i32, RectF)>,
    links: HashMap<i32, Rc<Vec<Link>>>,
    restore: Option<(i32, f64)>,
    cur_page: i32,
    target: Option<(f64, f64)>,
    /// Kinetic momentum in px/s.
    velocity: (f64, f64),
    /// Animated zoom: (target zoom, anchor in widget coords, fit-width when done).
    zoom_target: Option<(f64, (f64, f64), bool)>,
    zoom_label_timer: Option<glib::SourceId>,
    ticking: bool,
    last_frame: i64,
    render_timer: Option<glib::SourceId>,
    drag: Option<Drag>,
    pointer: (f64, f64),
    pointer_in: bool,
    pinch_at: i64,
    pinch_dir: i8,
    native_pinch: bool,
    native_pinch_end: i64,
    /// Recent touchpad scrolling (undone when it turns out to be a pinch).
    scroll_history: history::ScrollHistory,
    zoom0: f64,
    wheel_unit: bool,
    alloc: (i32, i32),
    cursor: &'static str,
}

impl Default for State {
    fn default() -> Self {
        Self {
            doc: None,
            doc_uri: None,
            doc_password: None,
            sizes: vec![],
            crops: vec![],
            crop_margins: false,
            crop_cancel: None,
            crop_gen: 0,
            rotation: 0,
            layout_mode: LayoutMode::Continuous,
            cover_page: true,
            single_page: 0,
            xs: vec![],
            ys: vec![],
            rows: vec![],
            content_w: 0.0,
            content_h: 0.0,
            zoom: 1.0,
            fit_width: true,
            cache: HashMap::new(),
            pool: None,
            pool_gen: 0,
            theme: EffectiveTheme::Light,
            brightness: 0.0,
            contrast: 1.0,
            jumps: jumps::JumpHistory::default(),
            hits: Rc::new(vec![]),
            cur_hit: None,
            highlights: vec![],
            selection: None,
            tts: vec![],
            tts_word: vec![],
            links: HashMap::new(),
            restore: None,
            cur_page: -1,
            target: None,
            velocity: (0.0, 0.0),
            zoom_target: None,
            zoom_label_timer: None,
            ticking: false,
            last_frame: 0,
            render_timer: None,
            drag: None,
            pointer: (0.0, 0.0),
            pointer_in: false,
            pinch_at: 0,
            pinch_dir: 0,
            native_pinch: false,
            native_pinch_end: 0,
            scroll_history: Default::default(),
            zoom0: 1.0,
            wheel_unit: true,
            alloc: (0, 0),
            cursor: "default",
        }
    }
}


mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PdfView {
        pub hadj: RefCell<Option<gtk::Adjustment>>,
        pub vadj: RefCell<Option<gtk::Adjustment>>,
        pub hhandler: RefCell<Option<glib::SignalHandlerId>>,
        pub vhandler: RefCell<Option<glib::SignalHandlerId>>,
        pub hpol: Cell<Option<gtk::ScrollablePolicy>>,
        pub vpol: Cell<Option<gtk::ScrollablePolicy>>,
        pub st: RefCell<State>,
        pub cb: RefCell<Callbacks>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PdfView {
        const NAME: &'static str = "PdfvView";
        type Type = super::PdfView;
        type ParentType = gtk::Widget;
        type Interfaces = (gtk::Scrollable,);
        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("pdfview");
        }
    }

    impl ObjectImpl for PdfView {
        fn properties() -> &'static [glib::ParamSpec] {
            static P: std::sync::OnceLock<Vec<glib::ParamSpec>> = std::sync::OnceLock::new();
            P.get_or_init(|| {
                vec![
                    glib::ParamSpecOverride::for_interface::<gtk::Scrollable>("hadjustment"),
                    glib::ParamSpecOverride::for_interface::<gtk::Scrollable>("vadjustment"),
                    glib::ParamSpecOverride::for_interface::<gtk::Scrollable>("hscroll-policy"),
                    glib::ParamSpecOverride::for_interface::<gtk::Scrollable>("vscroll-policy"),
                ]
            })
        }
        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "hadjustment" => self.set_adj(false, value.get().ok().flatten()),
                "vadjustment" => self.set_adj(true, value.get().ok().flatten()),
                "hscroll-policy" => self.hpol.set(value.get().ok()),
                "vscroll-policy" => self.vpol.set(value.get().ok()),
                _ => {}
            }
        }
        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "hadjustment" => self.hadj.borrow().to_value(),
                "vadjustment" => self.vadj.borrow().to_value(),
                "hscroll-policy" => self.hpol.get().unwrap_or(gtk::ScrollablePolicy::Minimum).to_value(),
                _ => self.vpol.get().unwrap_or(gtk::ScrollablePolicy::Minimum).to_value(),
            }
        }
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.setup_controllers();
        }
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
            if let Some(p) = self.st.borrow_mut().pool.take() {
                p.stop();
            }
        }
    }

    impl WidgetImpl for PdfView {
        fn measure(&self, _o: gtk::Orientation, _for: i32) -> (i32, i32, i32, i32) {
            (50, 400, -1, -1)
        }
        fn size_allocate(&self, w: i32, h: i32, _b: i32) {
            self.obj().on_allocate(w, h);
        }
        fn snapshot(&self, sn: &gtk::Snapshot) {
            self.obj().draw(sn);
        }
    }

    impl ScrollableImpl for PdfView {}

    impl PdfView {
        fn set_adj(&self, vertical: bool, adj: Option<gtk::Adjustment>) {
            let (slot, hslot) = if vertical { (&self.vadj, &self.vhandler) } else { (&self.hadj, &self.hhandler) };
            if let (Some(old), Some(id)) = (slot.borrow().as_ref(), hslot.take()) {
                old.disconnect(id);
            }
            if let Some(a) = &adj {
                let w = self.obj().downgrade();
                let id = a.connect_value_changed(move |_| {
                    if let Some(v) = w.upgrade() {
                        v.on_scrolled();
                    }
                });
                hslot.replace(Some(id));
            }
            slot.replace(adj);
            self.obj().queue_allocate();
        }
    }
}

glib::wrapper! {
    pub struct PdfView(ObjectSubclass<imp::PdfView>)
        @extends gtk::Widget,
        @implements gtk::Scrollable, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for PdfView {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl PdfView {
    fn st(&self) -> std::cell::Ref<'_, State> {
        self.imp().st.borrow()
    }
    fn st_mut(&self) -> std::cell::RefMut<'_, State> {
        self.imp().st.borrow_mut()
    }
    pub fn callbacks(&self) -> std::cell::RefMut<'_, Callbacks> {
        self.imp().cb.borrow_mut()
    }

    fn scroll_pos(&self) -> (f64, f64) {
        let imp = self.imp();
        (
            imp.hadj.borrow().as_ref().map(|a| a.value()).unwrap_or(0.0),
            imp.vadj.borrow().as_ref().map(|a| a.value()).unwrap_or(0.0),
        )
    }
    fn set_scroll(&self, x: f64, y: f64) {
        let h = self.imp().hadj.borrow().clone();
        let v = self.imp().vadj.borrow().clone();
        if let Some(h) = h {
            h.set_value(x);
        }
        if let Some(v) = v {
            v.set_value(y);
        }
    }
    fn max_scroll(&self) -> (f64, f64) {
        let st = self.st();
        let (w, h) = st.alloc;
        ((st.content_w - w as f64).max(0.0), (st.content_h - h as f64).max(0.0))
    }

    // ---------------------------------------------------------------- document

    pub fn load(&self, uri: &str, password: Option<String>, doc: poppler::Document, restore: Option<(i32, f64)>, zoom: Option<f64>) {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 2);
        let pool = RenderPool::new(uri, password.clone(), threads);
        let rx = pool.rx.clone();
        let generation = {
            let mut st = self.st_mut();
            if let Some(old) = st.pool.take() {
                old.stop();
            }
            if let Some(c) = st.crop_cancel.take() {
                c.store(true, Ordering::Relaxed);
            }
            let sizes: Vec<(f64, f64)> =
                (0..doc.n_pages()).map(|i| doc.page(i).map(|p| p.size()).unwrap_or((612.0, 792.0))).collect();
            let n = sizes.len();
            st.sizes = sizes;
            st.crops = vec![None; n];
            st.crop_margins = false;
            st.crop_gen += 1;
            st.rotation = 0;
            st.single_page = restore.map(|r| r.0).unwrap_or(0).clamp(0, (n as i32 - 1).max(0));
            st.doc = Some(doc);
            st.doc_uri = Some(uri.to_string());
            st.doc_password = password;
            st.jumps.clear();
            st.cache.clear();
            st.links.clear();
            st.hits = Rc::new(vec![]);
            st.cur_hit = None;
            st.highlights.clear();
            st.selection = None;
            st.tts.clear();
            st.tts_word.clear();
            st.cur_page = -1;
            st.target = None;
            st.restore = restore;
            match zoom {
                Some(z) => {
                    st.zoom = z.clamp(MIN_ZOOM, MAX_ZOOM);
                    st.fit_width = false;
                }
                None => st.fit_width = true,
            }
            let w = st.alloc.0 as f64;
            if st.fit_width && w > 0.0 {
                st.zoom = st.fit_zoom(w);
            }
            st.relayout(w);
            st.pool = Some(pool);
            st.pool_gen += 1;
            st.pool_gen
        };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(r) = rx.recv().await {
                let Some(v) = weak.upgrade() else { break };
                if v.st().pool_gen != generation {
                    break;
                }
                v.on_rendered(r);
            }
        });
        self.queue_allocate();
        self.queue_draw();
        self.emit_zoom();
        self.emit_history();
    }

    pub fn document(&self) -> Option<poppler::Document> {
        self.st().doc.clone()
    }
    pub fn n_pages(&self) -> i32 {
        self.st().n()
    }
    pub fn shutdown(&self) {
        let mut st = self.st_mut();
        if let Some(p) = st.pool.take() {
            p.stop();
        }
        if let Some(c) = st.crop_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    /// Release GPU textures and stop worker threads for a hidden/background tab.
    pub fn suspend_rendering(&self) {
        let mut st = self.st_mut();
        st.cache.clear();
        if let Some(p) = st.pool.take() {
            p.stop();
        }
        st.pool_gen += 1;
        if let Some(id) = st.render_timer.take() {
            id.remove();
        }
    }

    /// Restart worker threads and render visible pages when a tab becomes active again.
    pub fn resume_rendering(&self) {
        let (rx, generation) = {
            let mut st = self.st_mut();
            if st.pool.is_some() || st.doc.is_none() {
                return;
            }
            let Some(uri) = st.doc_uri.clone() else { return };
            let password = st.doc_password.clone();
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 2);
            let pool = RenderPool::new(&uri, password, threads);
            let rx = pool.rx.clone();
            st.pool = Some(pool);
            st.pool_gen += 1;
            (rx, st.pool_gen)
        };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(r) = rx.recv().await {
                let Some(v) = weak.upgrade() else { break };
                if v.st().pool_gen != generation {
                    break;
                }
                v.on_rendered(r);
            }
        });
        self.schedule_renders();
        self.queue_draw();
    }

    fn on_rendered(&self, r: Rendered) {
        let _t = Timer::new("on_rendered");
        {
            let mut st = self.st_mut();
            let (sy, vh) = (self.scroll_pos().1, st.alloc.1 as f64);
            let (first, last) = st.visible_range(sy, vh);
            if r.page < first - 4 || r.page > last + 4 {
                return;
            }
            let bytes = glib::Bytes::from_owned(r.data);
            let tex = gdk::MemoryTexture::new(
                r.width,
                r.height,
                gdk::MemoryFormat::B8g8r8a8Premultiplied,
                &bytes,
                r.stride,
            );
            st.cache.insert(r.page, (r.scale, tex.upcast()));
        }
        self.queue_draw();
    }

    fn schedule_renders(&self) {
        self.schedule_renders_mode(false);
    }

    /// `missing_only`: while zooming, only render pages that have no texture
    /// at all; existing textures are scaled until the zoom settles.
    fn schedule_renders_mode(&self, missing_only: bool) {
        let sf = self.scale_factor() as f64;
        let sy = self.scroll_pos().1;
        let mut st = self.st_mut();
        if st.pool.is_none() || st.sizes.is_empty() {
            return;
        }
        let target = st.zoom * sf;
        let (first, last) = st.visible_range(sy, st.alloc.1 as f64);
        let n = st.n();
        let order = (first..=last).chain([first - 1, last + 1, last + 2]).filter(|&i| i >= 0 && i < n);
        let jobs: Vec<Job> = order
            .filter(|i| match st.cache.get(i) {
                Some(_) if missing_only => false,
                Some((s, _)) => (s / target - 1.0).abs() > 0.02,
                None => true,
            })
            .map(|page| Job { page, scale: target })
            .collect();
        st.cache.retain(|&p, _| p >= first - 3 && p <= last + 3);
        if let Some(pool) = &st.pool {
            pool.set_jobs(jobs);
        }
    }

    /// Re-render sharp after zooming settles; meanwhile old textures are scaled.
    fn schedule_renders_debounced(&self) {
        self.schedule_renders_mode(true);
        if let Some(id) = self.st_mut().render_timer.take() {
            id.remove();
        }
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(120), move || {
            if let Some(v) = weak.upgrade() {
                v.st_mut().render_timer = None;
                if v.st().zoom_target.is_none() {
                    v.schedule_renders();
                } else {
                    v.schedule_renders_debounced();
                }
            }
        });
        self.st_mut().render_timer = Some(id);
    }

    // ---------------------------------------------------------------- layout

    fn on_allocate(&self, w: i32, h: i32) {
        let _t = Timer::new("allocate");
        let (old_alloc, old_zoom, anchor) = {
            let st = self.st();
            let (sx, sy) = self.scroll_pos();
            let cx = st.alloc.0 as f64 / 2.0;
            let anchor = (!st.sizes.is_empty() && st.alloc.0 > 0).then(|| st.doc_point(sx + cx, sy));
            (st.alloc, st.zoom, anchor)
        };
        {
            let mut st = self.st_mut();
            st.alloc = (w, h);
            if st.fit_width && !st.sizes.is_empty() {
                st.zoom = st.fit_zoom(w as f64);
            }
            st.relayout(w as f64);
        }
        self.configure_adjustments();
        let restore = if w > 0 && h > 0 { self.st_mut().restore.take() } else { None };
        let zoom = self.st().zoom;
        if let Some((p, frac)) = restore {
            let y = {
                let st = self.st();
                let p = p.clamp(0, (st.n() - 1).max(0));
                let (_, py, _, ph) = st.page_rect(p);
                py + frac * ph
            };
            self.set_scroll(0.0, y);
        } else if let Some(a) = anchor
            && (old_alloc.0 != w || (old_zoom - zoom).abs() > 1e-9) {
                if debug() {
                    eprintln!(
                        "[pdfv {:7.3}] allocate {old_alloc:?} -> ({w},{h}) zoom {old_zoom:.3} -> {zoom:.3} anchor page {} ({:.0},{:.0})",
                        dbg_t(), a.0, a.1, a.2
                    );
                }
                self.apply_anchor(a, w as f64 / 2.0, 0.0);
            }
        let mut c = self.first_child();
        while let Some(child) = c {
            if let Some(p) = child.downcast_ref::<gtk::Popover>() {
                p.present();
            }
            c = child.next_sibling();
        }
        self.schedule_renders();
        self.update_page();
        if (old_zoom - zoom).abs() > 1e-9 {
            self.emit_zoom();
        }
    }

    fn configure_adjustments(&self) {
        let (cw, ch, w, h) = {
            let st = self.st();
            (st.content_w, st.content_h, st.alloc.0 as f64, st.alloc.1 as f64)
        };
        let v = self.imp().vadj.borrow().clone();
        let hz = self.imp().hadj.borrow().clone();
        if let Some(v) = v {
            v.configure(v.value().clamp(0.0, (ch - h).max(0.0)), 0.0, ch.max(h), KEY_STEP, h * 0.9, h);
        }
        if let Some(a) = hz {
            a.configure(a.value().clamp(0.0, (cw - w).max(0.0)), 0.0, cw.max(w), KEY_STEP, w * 0.9, w);
        }
    }

    fn apply_anchor(&self, a: (i32, f64, f64), ax: f64, ay: f64) {
        let (x, y) = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let p = a.0.clamp(0, st.n() - 1);
            let (px, py, _, _) = st.page_rect(p);
            let (dx, dy) = st.pdf_to_display(p, a.1, a.2);
            (px + dx * st.zoom - ax, py + dy * st.zoom - ay)
        };
        self.set_scroll(x, y);
    }

    fn on_scrolled(&self) {
        self.queue_draw();
        self.schedule_renders();
        self.update_page();
    }

    fn update_page(&self) {
        let (sy, _) = (self.scroll_pos().1, 0);
        let page = {
            let mut st = self.st_mut();
            if st.sizes.is_empty() {
                return;
            }
            let p = st.page_at_y(sy + st.alloc.1 as f64 * 0.35);
            if p == st.cur_page {
                return;
            }
            st.cur_page = p;
            p
        };
        let cb = self.imp().cb.borrow().page_changed.clone();
        if let Some(cb) = cb {
            let _t = Timer::new("page_changed");
            cb(page);
        }
    }

    pub fn current_page(&self) -> i32 {
        self.st().cur_page.max(0)
    }

    /// Top of the viewport as (page, fraction of page height) for persistence.
    pub fn position(&self) -> (i32, f64) {
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return (0, 0.0);
        }
        let (p, _, y) = st.doc_point(sx, sy);
        (p, (y / st.sizes[p as usize].1).clamp(0.0, 1.0))
    }

    /// Doc point at the top-left of the viewport (clamped into the page).
    pub fn top_point(&self) -> (i32, f64, f64) {
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return (0, 0.0, 0.0);
        }
        let (p, _, y) = st.doc_point(sx, sy);
        (p, 0.0, y.max(0.0))
    }

    /// Widget coordinates → (page, x pt, y pt) if over a page.
    pub fn point_at(&self, x: f64, y: f64) -> Option<(i32, f64, f64)> {
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return None;
        }
        let (p, px, py) = st.doc_point(sx + x, sy + y);
        st.page_crop(p).contains(px, py).then_some((p, px, py))
    }

    // ---------------------------------------------------------------- navigation

    pub fn scroll_to_page(&self, page: i32, y_pt: Option<f64>, smooth: bool) {
        self.scroll_to_page_impl(page, y_pt, smooth, 24.0);
    }

    pub fn step_page(&self, delta: i32) {
        let next = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let base = if st.layout_mode != LayoutMode::SinglePage
                && let Some((_, ty)) = st.target
            {
                st.page_at_y(ty + st.alloc.1 as f64 * 0.35)
            } else {
                st.cur_page.max(0)
            };
            st.step_page_from(base, delta)
        };
        self.scroll_to_page(next, None, true);
    }

    fn scroll_to_page_impl(&self, page: i32, y_pt: Option<f64>, smooth: bool, top_margin: f64) {
        let (switched, y) = {
            let mut st = self.st_mut();
            if st.sizes.is_empty() {
                return;
            }
            let p = page.clamp(0, st.n() - 1);
            let mut switched = false;
            if st.layout_mode == LayoutMode::SinglePage && st.single_page != p {
                st.single_page = p;
                let w = st.alloc.0 as f64;
                if st.fit_width && w > 0.0 {
                    st.zoom = st.fit_zoom(w);
                }
                st.relayout(w);
                switched = true;
            }
            let (_, py, _, _) = st.page_rect(p);
            let target_y = match y_pt {
                Some(y) => {
                    let (_, dy) = st.pdf_to_display(p, st.page_crop(p).x1, y);
                    py + dy * st.zoom - top_margin
                }
                None => {
                    if st.layout_mode == LayoutMode::SinglePage {
                        0.0
                    } else {
                        py - GAP / 2.0
                    }
                }
            };
            (switched, target_y)
        };
        if switched {
            self.configure_adjustments();
            self.st_mut().target = None;
            self.set_scroll(0.0, y);
            self.queue_draw();
            self.schedule_renders();
            self.update_page();
            self.emit_zoom();
            return;
        }
        let x = self.scroll_pos().0;
        if smooth {
            self.animate_to(x, y);
        } else {
            self.st_mut().target = None;
            self.set_scroll(x, y);
        }
    }

    pub fn goto_dest(&self, d: Dest) {
        self.record_jump();
        self.scroll_to_page(d.page, d.y, false);
    }

    pub fn record_jump(&self) {
        let (page, _, y) = self.top_point();
        {
            let mut st = self.st_mut();
            if st.sizes.is_empty() {
                return;
            }
            st.jumps.record(jumps::JumpPos { page, y });
        }
        self.emit_history();
    }

    pub fn jump_back(&self) -> bool {
        let (page, _, y) = self.top_point();
        let dest = self.st_mut().jumps.back(jumps::JumpPos { page, y });
        self.emit_history();
        if let Some(d) = dest {
            self.scroll_to_page_impl(d.page, Some(d.y), false, 0.0);
            true
        } else {
            false
        }
    }

    pub fn jump_forward(&self) -> bool {
        let (page, _, y) = self.top_point();
        let dest = self.st_mut().jumps.forward(jumps::JumpPos { page, y });
        self.emit_history();
        if let Some(d) = dest {
            self.scroll_to_page_impl(d.page, Some(d.y), false, 0.0);
            true
        } else {
            false
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.st().jumps.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.st().jumps.can_go_forward()
    }

    fn emit_history(&self) {
        let (back, fwd) = {
            let st = self.st();
            (st.jumps.can_go_back(), st.jumps.can_go_forward())
        };
        let cb = self.imp().cb.borrow().history_changed.clone();
        if let Some(cb) = cb {
            cb(back, fwd);
        }
    }

    /// Scroll (smoothly) so a page rectangle is comfortably visible.
    pub fn ensure_visible(&self, page: i32, r: RectF) {
        let switched = {
            let mut st = self.st_mut();
            if page < 0 || page >= st.n() {
                return;
            }
            if st.layout_mode == LayoutMode::SinglePage && st.single_page != page {
                st.single_page = page;
                let w = st.alloc.0 as f64;
                if st.fit_width && w > 0.0 {
                    st.zoom = st.fit_zoom(w);
                }
                st.relayout(w);
                true
            } else {
                false
            }
        };
        if switched {
            self.configure_adjustments();
            self.queue_draw();
            self.schedule_renders();
            self.update_page();
            self.emit_zoom();
        }
        let (sx, sy) = self.scroll_pos();
        let (tx, ty) = {
            let st = self.st();
            let (px, py, _, _) = st.page_rect(page);
            let dr = st.pdf_rect_to_display(page, r);
            let (vw, vh) = (st.alloc.0 as f64, st.alloc.1 as f64);
            let top = py + dr.y1 * st.zoom;
            let bot = py + dr.y2 * st.zoom;
            let ty = if top < sy + vh * 0.12 || bot > sy + vh * 0.8 { top - vh * 0.3 } else { sy };
            let left = px + dr.x1 * st.zoom;
            let right = px + dr.x2 * st.zoom;
            let tx = if left < sx || right > sx + vw { left - 40.0 } else { sx };
            (tx, ty)
        };
        if (tx - sx).abs() > 0.5 || (ty - sy).abs() > 0.5 {
            self.animate_to(tx, ty);
        }
    }

    // ---------------------------------------------------------------- layout & comfort controls

    fn relayout_keeping_anchor(&self) {
        let (sx, sy) = self.scroll_pos();
        let (anchor, cx, cy) = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let cx = st.alloc.0 as f64 / 2.0;
            let cy = st.alloc.1 as f64 * 0.2;
            (st.doc_point(sx + cx, sy + cy), cx, cy)
        };
        let zoom_changed = {
            let mut st = self.st_mut();
            let old_z = st.zoom;
            let w = st.alloc.0 as f64;
            if st.fit_width && w > 0.0 {
                st.zoom = st.fit_zoom(w);
            }
            st.relayout(w);
            (st.zoom - old_z).abs() > 1e-9
        };
        self.configure_adjustments();
        self.apply_anchor(anchor, cx, cy);
        self.queue_draw();
        self.schedule_renders();
        self.update_page();
        if zoom_changed {
            self.emit_zoom();
        }
    }

    pub fn set_layout_mode(&self, mode: LayoutMode) {
        let cur = self.current_page();
        {
            let mut st = self.st_mut();
            if st.layout_mode == mode {
                return;
            }
            st.layout_mode = mode;
            if mode == LayoutMode::SinglePage {
                st.single_page = cur.clamp(0, (st.n() - 1).max(0));
            }
        }
        self.relayout_keeping_anchor();
    }

    pub fn layout_mode(&self) -> LayoutMode {
        self.st().layout_mode
    }

    pub fn set_cover_page(&self, cover: bool) {
        {
            let mut st = self.st_mut();
            if st.cover_page == cover {
                return;
            }
            st.cover_page = cover;
        }
        if self.st().layout_mode == LayoutMode::TwoPage {
            self.relayout_keeping_anchor();
        }
    }

    pub fn set_rotation(&self, rot: u16) {
        let rot = (rot % 360) / 90 * 90;
        {
            let mut st = self.st_mut();
            if st.rotation == rot {
                return;
            }
            st.rotation = rot;
        }
        self.relayout_keeping_anchor();
    }

    pub fn rotation(&self) -> u16 {
        self.st().rotation
    }

    pub fn set_crop_margins(&self, enabled: bool) {
        let need_scan = {
            let mut st = self.st_mut();
            if st.crop_margins == enabled {
                return;
            }
            st.crop_margins = enabled;
            if !enabled {
                if let Some(c) = st.crop_cancel.take() {
                    c.store(true, Ordering::Relaxed);
                }
                false
            } else {
                st.crops.iter().any(|c| c.is_none())
            }
        };
        self.relayout_keeping_anchor();
        if need_scan {
            self.start_crop_scan();
        }
    }

    pub fn crop_margins(&self) -> bool {
        self.st().crop_margins
    }

    fn start_crop_scan(&self) {
        let (uri, password, start_page, generation) = {
            let mut st = self.st_mut();
            let Some(uri) = st.doc_uri.clone() else { return };
            if let Some(c) = st.crop_cancel.take() {
                c.store(true, Ordering::Relaxed);
            }
            st.crop_gen += 1;
            let cur = st.cur_page.max(0);
            (uri, st.doc_password.clone(), cur, st.crop_gen)
        };
        let (cancel, rx) = crop::start_crop_scan(uri, password, start_page);
        self.st_mut().crop_cancel = Some(cancel);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(batch) = rx.recv().await {
                let Some(v) = weak.upgrade() else { break };
                let apply = {
                    let mut st = v.st_mut();
                    if st.crop_gen != generation || !st.crop_margins {
                        break;
                    }
                    let mut changed = false;
                    for (p, r) in batch {
                        if let Some(slot) = st.crops.get_mut(p as usize) {
                            *slot = Some(r);
                            changed = true;
                        }
                    }
                    changed
                };
                if apply {
                    v.relayout_keeping_anchor();
                }
            }
        });
    }

    // ---------------------------------------------------------------- overlays

    pub fn set_visual_theme(&self, theme: EffectiveTheme, brightness: f64, contrast: f64) {
        let changed = {
            let mut st = self.st_mut();
            let old = st.theme;
            st.theme = theme;
            st.brightness = brightness;
            st.contrast = contrast;
            old != theme
        };
        if changed {
            match theme {
                EffectiveTheme::Dark => {
                    self.add_css_class("dark");
                    self.remove_css_class("sepia");
                }
                EffectiveTheme::Sepia => {
                    self.remove_css_class("dark");
                    self.add_css_class("sepia");
                }
                EffectiveTheme::Light => {
                    self.remove_css_class("dark");
                    self.remove_css_class("sepia");
                }
            }
        }
        self.queue_draw();
    }

    pub fn set_hits(&self, hits: Rc<Vec<(i32, RectF)>>, cur: Option<usize>) {
        let mut st = self.st_mut();
        st.hits = hits;
        st.cur_hit = cur;
        drop(st);
        self.queue_draw();
    }

    pub fn set_highlights(&self, h: Vec<ViewHighlight>) {
        self.st_mut().highlights = h;
        self.queue_draw();
    }

    pub fn highlight_at(&self, x: f64, y: f64) -> Option<usize> {
        let (p, px, py) = self.point_at(x, y)?;
        let st = self.st();
        st.highlights.iter().rposition(|h| h.page == p && h.rects.iter().any(|r| r.contains(px, py)))
    }

    pub fn set_tts(&self, rects: Vec<(i32, RectF)>) {
        let mut st = self.st_mut();
        st.tts = rects;
        st.tts_word.clear();
        drop(st);
        self.queue_draw();
    }

    /// Read-aloud highlight: the current sentence (light) and word (strong).
    pub fn set_tts_word(&self, sentence: Vec<(i32, RectF)>, word: Vec<(i32, RectF)>) {
        let mut st = self.st_mut();
        if st.tts == sentence && st.tts_word == word {
            return;
        }
        st.tts = sentence;
        st.tts_word = word;
        drop(st);
        self.queue_draw();
    }

    pub fn selection(&self) -> Option<(i32, Vec<RectF>, String)> {
        self.st().selection.as_ref().map(|s| (s.page, s.rects.clone(), s.text.clone()))
    }

    pub fn clear_selection(&self) {
        let had = self.st_mut().selection.take().is_some();
        if had {
            self.queue_draw();
            self.emit_selection();
        }
    }

    fn emit_selection(&self) {
        let has = self.st().selection.is_some();
        let cb = self.imp().cb.borrow().selection_changed.clone();
        if let Some(cb) = cb {
            cb(has);
        }
    }
}
