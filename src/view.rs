//! The document canvas: a custom `gtk::Scrollable` widget that lays pages out
//! vertically, draws pre-rendered GPU textures for visible pages only, and
//! handles smooth scrolling, zoom, selection, links and overlays.

use crate::pdf::{self, Dest, Link, LinkTarget, RectF};
use crate::render::{Job, RenderPool, Rendered};
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, prelude::*};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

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
    pub open_uri: Option<Rc<dyn Fn(String)>>,
    pub context_menu: Option<Rc<dyn Fn(f64, f64)>>,
}

pub struct State {
    doc: Option<poppler::Document>,
    sizes: Vec<(f64, f64)>,
    max_w: f64,
    ys: Vec<f64>,
    content_w: f64,
    content_h: f64,
    zoom: f64,
    fit_width: bool,
    cache: HashMap<i32, (f64, gdk::Texture)>,
    pool: Option<RenderPool>,
    pool_gen: u64,
    dark: bool,
    hits: Rc<Vec<(i32, RectF)>>,
    cur_hit: Option<usize>,
    highlights: Vec<(i32, Vec<RectF>)>,
    selection: Option<Selection>,
    tts: Vec<(i32, RectF)>,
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
    drag: Option<(f64, f64, Option<(i32, f64, f64)>, bool)>,
    pointer: (f64, f64),
    pointer_in: bool,
    pinch_at: i64,
    pinch_dir: i8,
    zoom0: f64,
    wheel_unit: bool,
    alloc: (i32, i32),
    cursor: &'static str,
}

impl Default for State {
    fn default() -> Self {
        Self {
            doc: None,
            sizes: vec![],
            max_w: 1.0,
            ys: vec![],
            content_w: 0.0,
            content_h: 0.0,
            zoom: 1.0,
            fit_width: true,
            cache: HashMap::new(),
            pool: None,
            pool_gen: 0,
            dark: false,
            hits: Rc::new(vec![]),
            cur_hit: None,
            highlights: vec![],
            selection: None,
            tts: vec![],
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
            zoom0: 1.0,
            wheel_unit: true,
            alloc: (0, 0),
            cursor: "default",
        }
    }
}

impl State {
    fn n(&self) -> i32 {
        self.sizes.len() as i32
    }
    fn page_rect(&self, i: i32) -> (f64, f64, f64, f64) {
        let (w, h) = self.sizes[i as usize];
        let pw = w * self.zoom;
        ((self.content_w - pw) / 2.0, self.ys[i as usize], pw, h * self.zoom)
    }
    fn relayout(&mut self, viewport_w: f64) {
        let z = self.zoom;
        self.ys.clear();
        let mut y = MARGIN;
        for &(_, h) in &self.sizes {
            self.ys.push(y);
            y += h * z + GAP;
        }
        self.content_h = y - GAP + MARGIN;
        self.content_w = viewport_w.max(self.max_w * z + 2.0 * MARGIN);
    }
    fn fit_zoom(&self, viewport_w: f64) -> f64 {
        ((viewport_w - 2.0 * MARGIN) / self.max_w).clamp(MIN_ZOOM, MAX_ZOOM)
    }
    /// Page index containing layout y (clamped).
    fn page_at_y(&self, y: f64) -> i32 {
        if self.ys.is_empty() {
            return 0;
        }
        (self.ys.partition_point(|&py| py <= y) as i32 - 1).clamp(0, self.n() - 1)
    }
    fn visible_range(&self, sy: f64, vh: f64) -> (i32, i32) {
        if self.ys.is_empty() || self.ys.len() != self.sizes.len() {
            return (0, -1);
        }
        let mut first = self.page_at_y(sy);
        let (_, y, _, h) = self.page_rect(first);
        if y + h < sy && first < self.n() - 1 {
            first += 1;
        }
        let last = self.page_at_y(sy + vh);
        (first, last)
    }
    /// Layout point → (page, x pt, y pt) (unclamped within the page).
    fn doc_point(&self, lx: f64, ly: f64) -> (i32, f64, f64) {
        let i = self.page_at_y(ly);
        let (px, py, _, _) = self.page_rect(i);
        (i, (lx - px) / self.zoom, (ly - py) / self.zoom)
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
        let pool = RenderPool::new(uri, password, threads);
        let rx = pool.rx.clone();
        let generation = {
            let mut st = self.st_mut();
            if let Some(old) = st.pool.take() {
                old.stop();
            }
            let sizes: Vec<(f64, f64)> =
                (0..doc.n_pages()).map(|i| doc.page(i).map(|p| p.size()).unwrap_or((612.0, 792.0))).collect();
            st.max_w = sizes.iter().map(|s| s.0).fold(1.0, f64::max);
            st.sizes = sizes;
            st.doc = Some(doc);
            st.cache.clear();
            st.links.clear();
            st.hits = Rc::new(vec![]);
            st.cur_hit = None;
            st.highlights.clear();
            st.selection = None;
            st.tts.clear();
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
    }

    pub fn document(&self) -> Option<poppler::Document> {
        self.st().doc.clone()
    }
    pub fn n_pages(&self) -> i32 {
        self.st().n()
    }
    pub fn shutdown(&self) {
        if let Some(p) = self.st_mut().pool.take() {
            p.stop();
        }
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
                st.ys.get(p as usize).map(|y| y + frac * st.sizes[p as usize].1 * st.zoom).unwrap_or(0.0)
            };
            self.set_scroll(0.0, y);
        } else if let Some(a) = anchor {
            if old_alloc.0 != w || (old_zoom - zoom).abs() > 1e-9 {
                self.apply_anchor(a, w as f64 / 2.0, 0.0);
            }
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
            let (px, py, _, _) = st.page_rect(a.0.clamp(0, st.n() - 1));
            (px + a.1 * st.zoom - ax, py + a.2 * st.zoom - ay)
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
        let (w, h) = st.sizes[p as usize];
        (px >= 0.0 && px <= w && py >= 0.0 && py <= h).then_some((p, px, py))
    }

    // ---------------------------------------------------------------- navigation

    pub fn scroll_to_page(&self, page: i32, y_pt: Option<f64>, smooth: bool) {
        let y = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let p = page.clamp(0, st.n() - 1);
            match y_pt {
                Some(y) => st.ys[p as usize] + y * st.zoom - 24.0,
                None => st.ys[p as usize] - GAP / 2.0,
            }
        };
        let x = self.scroll_pos().0;
        if smooth {
            self.animate_to(x, y);
        } else {
            self.st_mut().target = None;
            self.set_scroll(x, y);
        }
    }

    pub fn goto_dest(&self, d: Dest) {
        self.scroll_to_page(d.page, d.y, false);
    }

    /// Scroll (smoothly) so a page rectangle is comfortably visible.
    pub fn ensure_visible(&self, page: i32, r: RectF) {
        let (sx, sy) = self.scroll_pos();
        let (tx, ty) = {
            let st = self.st();
            if page < 0 || page >= st.n() {
                return;
            }
            let (px, py, _, _) = st.page_rect(page);
            let (vw, vh) = (st.alloc.0 as f64, st.alloc.1 as f64);
            let top = py + r.y1 * st.zoom;
            let bot = py + r.y2 * st.zoom;
            let ty = if top < sy + vh * 0.12 || bot > sy + vh * 0.8 { top - vh * 0.3 } else { sy };
            let left = px + r.x1 * st.zoom;
            let right = px + r.x2 * st.zoom;
            let tx = if left < sx || right > sx + vw { left - 40.0 } else { sx };
            (tx, ty)
        };
        if (tx - sx).abs() > 0.5 || (ty - sy).abs() > 0.5 {
            self.animate_to(tx, ty);
        }
    }

    /// Scroll distance for one mouse-wheel notch (same curve GTK uses).
    fn wheel_step(&self) -> f64 {
        let vh = (self.st().alloc.1 as f64).max(200.0);
        vh.powf(2.0 / 3.0) * 1.3
    }

    /// Animated scroll by a delta (mouse wheel, keys). Consecutive notches in
    /// the same direction accumulate; a direction change starts from the
    /// current position so the view never keeps moving the old way.
    pub fn scroll_by_smooth(&self, dx: f64, dy: f64) {
        let cur = self.scroll_pos();
        let (vw, vh) = {
            let st = self.st();
            (st.alloc.0 as f64, st.alloc.1 as f64)
        };
        let t = self.st().target.unwrap_or(cur);
        let base = |t: f64, c: f64, d: f64, lim: f64| {
            if d == 0.0 {
                t
            } else if (t - c) * d > 0.0 {
                // same direction: accumulate, but never run too far ahead
                c + (t - c).clamp(-lim, lim)
            } else {
                c
            }
        };
        let bx = base(t.0, cur.0, dx, vw * 1.5);
        let by = base(t.1, cur.1, dy, vh * 1.5);
        self.st_mut().velocity = (0.0, 0.0);
        self.animate_to(bx + dx, by + dy);
    }

    /// Immediate scroll (touchpads, high-resolution wheels): follows the fingers 1:1.
    fn scroll_direct(&self, dx: f64, dy: f64) {
        {
            let mut st = self.st_mut();
            st.target = None;
            st.velocity = (0.0, 0.0);
        }
        let (x, y) = self.scroll_pos();
        self.set_scroll(x + dx, y + dy);
    }

    fn start_momentum(&self, vx: f64, vy: f64) {
        {
            let mut st = self.st_mut();
            st.target = None;
            st.velocity = (vx.clamp(-8000.0, 8000.0), vy.clamp(-8000.0, 8000.0));
        }
        self.ensure_ticking();
    }

    fn animate_to(&self, x: f64, y: f64) {
        let (mx, my) = self.max_scroll();
        self.st_mut().target = Some((x.clamp(0.0, mx), y.clamp(0.0, my)));
        self.ensure_ticking();
    }

    fn ensure_ticking(&self) {
        let start = {
            let mut st = self.st_mut();
            if st.ticking {
                false
            } else {
                st.ticking = true;
                st.last_frame = 0;
                true
            }
        };
        if start {
            self.add_tick_callback(|v, clock| v.on_tick(clock.frame_time()));
        }
    }

    /// One animation frame: zoom, scroll target and momentum.
    fn on_tick(&self, now: i64) -> glib::ControlFlow {
        let (target, velocity, zoom_target, last) = {
            let mut st = self.st_mut();
            let l = st.last_frame;
            st.last_frame = now;
            (st.target, st.velocity, st.zoom_target, l)
        };
        let dt = if last == 0 { 1.0 / 60.0 } else { ((now - last) as f64 / 1e6).clamp(0.001, 0.05) };
        if last != 0 && now - last > 25_000 && debug() {
            eprintln!("[pdfv] slow frame: {:.1} ms", (now - last) as f64 / 1000.0);
        }
        let mut active = false;

        if let Some((zt, anchor, fit)) = zoom_target {
            let z = self.zoom();
            let k = 1.0 - (-dt / 0.055).exp();
            let nz = (z.ln() + (zt.ln() - z.ln()) * k).exp();
            if (nz / zt - 1.0).abs() < 0.003 {
                self.st_mut().zoom_target = None;
                self.set_zoom_impl(zt, Some(anchor), fit);
            } else {
                self.set_zoom_impl(nz, Some(anchor), false);
                active = true;
            }
        }

        if let Some((tx, ty)) = target {
            let k = 1.0 - (-dt / 0.06).exp();
            let (cx, cy) = self.scroll_pos();
            let (nx, ny) = (cx + (tx - cx) * k, cy + (ty - cy) * k);
            if (tx - nx).abs() < 0.5 && (ty - ny).abs() < 0.5 {
                self.set_scroll(tx, ty);
                self.st_mut().target = None;
            } else {
                self.set_scroll(nx, ny);
                let (ax, ay) = self.scroll_pos();
                if (ax - cx).abs() < 0.01 && (ay - cy).abs() < 0.01 {
                    self.st_mut().target = None; // hit an edge
                } else {
                    active = true;
                }
            }
        } else if velocity != (0.0, 0.0) {
            let (cx, cy) = self.scroll_pos();
            self.set_scroll(cx + velocity.0 * dt, cy + velocity.1 * dt);
            let (ax, ay) = self.scroll_pos();
            let decay = (-dt / 0.32).exp();
            let v = (velocity.0 * decay, velocity.1 * decay);
            let blocked = (ax - cx).abs() < 0.01 && (ay - cy).abs() < 0.01;
            if blocked || v.0.hypot(v.1) < 12.0 {
                self.st_mut().velocity = (0.0, 0.0);
            } else {
                self.st_mut().velocity = v;
                active = true;
            }
        }

        if !active {
            self.st_mut().ticking = false;
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    fn cancel_anim(&self) {
        let mut st = self.st_mut();
        st.target = None;
        st.velocity = (0.0, 0.0);
    }

    // ---------------------------------------------------------------- zoom

    pub fn zoom(&self) -> f64 {
        self.st().zoom
    }
    pub fn is_fit_width(&self) -> bool {
        self.st().fit_width
    }

    /// The zoom label is updated at most every ~100 ms: changing a header
    /// label re-lays out the whole window, which must not happen every frame.
    fn emit_zoom(&self) {
        if self.st().zoom_label_timer.is_some() {
            return;
        }
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || {
            let Some(v) = weak.upgrade() else { return };
            v.st_mut().zoom_label_timer = None;
            let z = v.st().zoom;
            let cb = v.imp().cb.borrow().zoom_changed.clone();
            if let Some(cb) = cb {
                cb(z);
            }
        });
        self.st_mut().zoom_label_timer = Some(id);
    }

    /// Immediate zoom (pinch, touchpad). Anchored at `anchor` (widget coords).
    pub fn set_zoom(&self, z: f64, anchor: Option<(f64, f64)>) {
        self.st_mut().zoom_target = None;
        self.set_zoom_impl(z, anchor, false);
    }

    /// Smoothly animate to a zoom level.
    pub fn zoom_to(&self, z: f64, anchor: Option<(f64, f64)>, fit: bool) {
        let anchor = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            anchor.unwrap_or((st.alloc.0 as f64 / 2.0, st.alloc.1 as f64 / 2.0))
        };
        {
            let mut st = self.st_mut();
            st.zoom_target = Some((z.clamp(MIN_ZOOM, MAX_ZOOM), anchor, fit));
            st.target = None;
            st.velocity = (0.0, 0.0);
        }
        self.ensure_ticking();
    }

    /// Multiply the (target) zoom, animated — used for Ctrl+wheel notches.
    fn zoom_by_animated(&self, factor: f64, anchor: (f64, f64)) {
        let base = self.st().zoom_target.map(|t| t.0).unwrap_or_else(|| self.zoom());
        self.zoom_to(base * factor, Some(anchor), false);
    }

    /// One tick of a touchpad pinch. touchegg turns a pinch into a stream of
    /// Ctrl+KP_Add / Ctrl+KP_Subtract key presses (and flips direction when the
    /// fingers jitter), so each tick is a small multiplicative step about the
    /// pointer, the target may only run a little ahead of what is on screen,
    /// and an immediate reversal is treated as jitter and ignored.
    pub fn zoom_fine(&self, zoom_in: bool) {
        let now = glib::monotonic_time();
        let dir: i8 = if zoom_in { 1 } else { -1 };
        {
            let mut st = self.st_mut();
            if st.pinch_dir != 0 && st.pinch_dir != dir && now - st.pinch_at < 90_000 {
                if debug() {
                    eprintln!("[pdfv] pinch: ignored jitter reversal");
                }
                return;
            }
            st.pinch_dir = dir;
            st.pinch_at = now;
        }
        let actual = self.zoom();
        let cur = self.st().zoom_target.map(|t| t.0).unwrap_or(actual);
        let f = if zoom_in { 1.05 } else { 1.0 / 1.05 };
        let next = (cur * f).clamp(actual / 1.1, actual * 1.1);
        if debug() {
            eprintln!("[pdfv] pinch {} actual {:.3} target {:.3} -> {:.3}", if zoom_in { "+" } else { "-" }, actual, cur, next);
        }
        let anchor = {
            let st = self.st();
            st.pointer_in.then_some(st.pointer)
        };
        self.zoom_to(next, anchor, false);
    }

    /// True while a pinch is in progress or has only just ended.
    fn pinching(&self) -> bool {
        let at = self.st().pinch_at;
        at != 0 && glib::monotonic_time() - at < 400_000
    }

    pub fn set_fit_width(&self) {
        let z = {
            let st = self.st();
            if st.sizes.is_empty() {
                drop(st);
                self.st_mut().fit_width = true;
                return;
            }
            st.fit_zoom(st.alloc.0 as f64)
        };
        self.zoom_to(z, None, true);
    }

    pub fn zoom_step(&self, zoom_in: bool) {
        // Snap to pleasant percentages.
        const STEPS: [f64; 17] =
            [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0];
        let cur = self.st().zoom_target.map(|t| t.0).unwrap_or_else(|| self.zoom());
        let pct = cur / DPI_SCALE;
        let next = if zoom_in {
            STEPS.iter().copied().find(|&s| s > pct + 0.01).unwrap_or(pct * 1.2)
        } else {
            STEPS.iter().rev().copied().find(|&s| s < pct - 0.01).unwrap_or(pct / 1.2)
        } * DPI_SCALE;
        // Keyboard / pinch (touchegg sends Ctrl+KP_Add/Subtract) zoom keeps the
        // content under the mouse pointer fixed; with the pointer outside the
        // view (toolbar buttons) it zooms about the viewport centre.
        let anchor = {
            let st = self.st();
            st.pointer_in.then_some(st.pointer)
        };
        self.zoom_to(next, anchor, false);
    }

    fn set_zoom_impl(&self, z: f64, anchor: Option<(f64, f64)>, fit: bool) {
        let z = z.clamp(MIN_ZOOM, MAX_ZOOM);
        let (sx, sy) = self.scroll_pos();
        let (a, ax, ay) = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let (ax, ay) = anchor.unwrap_or((st.alloc.0 as f64 / 2.0, st.alloc.1 as f64 / 2.0));
            (st.doc_point(sx + ax, sy + ay), ax, ay)
        };
        {
            let mut st = self.st_mut();
            st.fit_width = fit;
            if (st.zoom - z).abs() < 1e-6 {
                return;
            }
            st.zoom = z;
            let w = st.alloc.0 as f64;
            st.relayout(w);
        }
        self.configure_adjustments();
        let before = self.scroll_pos();
        self.apply_anchor(a, ax, ay);
        if debug() {
            eprintln!(
                "[pdfv] zoom {:.3} anchor page {} ({:.0},{:.0}) at ({:.0},{:.0}) scroll {:.0},{:.0} -> {:?}",
                z, a.0, a.1, a.2, ax, ay, sx, sy, (before, self.scroll_pos())
            );
        }
        self.queue_draw();
        self.schedule_renders_debounced();
        self.emit_zoom();
    }

    // ---------------------------------------------------------------- overlays

    pub fn set_dark(&self, dark: bool) {
        self.st_mut().dark = dark;
        if dark {
            self.add_css_class("dark");
        } else {
            self.remove_css_class("dark");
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

    pub fn set_highlights(&self, h: Vec<(i32, Vec<RectF>)>) {
        self.st_mut().highlights = h;
        self.queue_draw();
    }

    pub fn highlight_at(&self, x: f64, y: f64) -> Option<usize> {
        let (p, px, py) = self.point_at(x, y)?;
        let st = self.st();
        st.highlights.iter().rposition(|(hp, rs)| *hp == p && rs.iter().any(|r| r.contains(px, py)))
    }

    pub fn set_tts(&self, rects: Vec<(i32, RectF)>) {
        self.st_mut().tts = rects;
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

    // ---------------------------------------------------------------- drawing

    fn draw(&self, sn: &gtk::Snapshot) {
        let _t = Timer::new("draw");
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return;
        }
        let z = st.zoom;
        let (first, last) = st.visible_range(sy, st.alloc.1 as f64);
        let grect = |x: f64, y: f64, w: f64, h: f64| graphene::Rect::new(x as f32, y as f32, w as f32, h as f32);

        if st.dark {
            // Soft "invert + hue rotate 180°": keeps image hues, dark grey paper.
            const H: [[f32; 3]; 3] = [[-0.574, 1.43, 0.144], [0.426, 0.43, 0.144], [0.426, 1.43, -0.856]];
            let mut m = [0f32; 16];
            for i in 0..3 {
                for j in 0..3 {
                    m[i * 4 + j] = -0.80 * H[j][i];
                }
            }
            m[15] = 1.0;
            sn.push_color_matrix(&graphene::Matrix::from_float(m), &graphene::Vec4::new(0.92, 0.92, 0.92, 0.0));
        }
        for i in first..=last {
            let (x, y, w, h) = st.page_rect(i);
            let r = grect(x - sx, y - sy, w, h);
            if !st.dark {
                sn.append_outset_shadow(
                    &gsk::RoundedRect::from_rect(r, 0.0),
                    &gdk::RGBA::new(0.0, 0.0, 0.0, 0.18),
                    0.0,
                    1.0,
                    1.0,
                    3.0,
                );
            }
            sn.append_color(&gdk::RGBA::WHITE, &r);
            if let Some((_, tex)) = st.cache.get(&i) {
                sn.append_texture(tex, &r);
            }
        }
        if st.dark {
            sn.pop();
        }

        let fill = |page: i32, rr: &RectF, c: &gdk::RGBA| {
            if page < first || page > last {
                return;
            }
            let (px, py, _, _) = st.page_rect(page);
            sn.append_color(
                c,
                &grect(px - sx + rr.x1 * z, py - sy + rr.y1 * z, (rr.x2 - rr.x1) * z, (rr.y2 - rr.y1) * z),
            );
        };
        let yellow = gdk::RGBA::new(1.0, 0.85, 0.0, if st.dark { 0.30 } else { 0.40 });
        for (p, rs) in &st.highlights {
            for r in rs {
                fill(*p, r, &yellow);
            }
        }
        let hit = gdk::RGBA::new(1.0, 0.55, 0.0, 0.30);
        let cur = gdk::RGBA::new(1.0, 0.3, 0.0, 0.55);
        // Hits are sorted by page; only scan the visible slice.
        let lo = st.hits.partition_point(|h| h.0 < first);
        for (k, (p, r)) in st.hits.iter().enumerate().skip(lo) {
            if *p > last {
                break;
            }
            fill(*p, r, if Some(k) == st.cur_hit { &cur } else { &hit });
        }
        let tts = gdk::RGBA::new(0.15, 0.75, 0.4, 0.28);
        for (p, r) in &st.tts {
            fill(*p, r, &tts);
        }
        if let Some(sel) = &st.selection {
            let c = gdk::RGBA::new(0.2, 0.45, 0.95, 0.35);
            for r in &sel.rects {
                fill(sel.page, r, &c);
            }
        }
    }

    // ---------------------------------------------------------------- input

    fn links_for(&self, page: i32) -> Rc<Vec<Link>> {
        if let Some(l) = self.st().links.get(&page) {
            return l.clone();
        }
        let links = {
            let st = self.st();
            let Some(doc) = &st.doc else { return Rc::new(vec![]) };
            Rc::new(doc.page(page).map(|p| pdf::links(doc, &p)).unwrap_or_default())
        };
        self.st_mut().links.insert(page, links.clone());
        links
    }

    fn link_at(&self, x: f64, y: f64) -> Option<LinkTarget> {
        let (p, px, py) = self.point_at(x, y)?;
        self.links_for(p).iter().find(|l| l.rect.contains(px, py)).map(|l| l.target.clone())
    }

    fn set_cursor_name(&self, name: &'static str) {
        if self.st().cursor != name {
            self.st_mut().cursor = name;
            self.set_cursor_from_name(Some(name));
        }
    }

    fn setup_controllers(&self) {
        // Scroll input. All scrolling is handled here (nothing is passed on to
        // the ScrolledWindow), so there is exactly one source of motion:
        //  * classic wheel notches (integer deltas)  → eased animation
        //  * touchpads / hi-res wheels (fractional)  → direct 1:1 movement
        //  * Wayland touchpad lift-off ("decelerate") → momentum
        //  * Ctrl + any of the above                 → zoom at the pointer
        let sc = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::KINETIC,
        );
        let w = self.downgrade();
        sc.connect_scroll(move |c, dx, dy| {
            let Some(v) = w.upgrade() else { return glib::Propagation::Proceed };
            let mods = c.current_event_state();
            let wheel = c.unit() == gdk::ScrollUnit::Wheel;
            let discrete = wheel && dx.fract() == 0.0 && dy.fract() == 0.0;
            v.st_mut().wheel_unit = wheel;
            // Two-finger motion during a pinch also arrives as scroll events.
            if !wheel && v.pinching() {
                return glib::Propagation::Stop;
            }
            // Drop absurd spikes some X11 drivers emit after device switches.
            if wheel && !discrete && (dx.abs() > 12.0 || dy.abs() > 12.0) {
                return glib::Propagation::Stop;
            }
            if mods.contains(gdk::ModifierType::CONTROL_MASK) {
                let p = v.st().pointer;
                if discrete {
                    v.zoom_by_animated(1.15f64.powf(-dy), p);
                } else {
                    let f = if wheel { 1.15f64.powf(-dy) } else { (-dy * 0.006).exp() };
                    let z = v.zoom();
                    v.set_zoom(z * f, Some(p));
                }
                return glib::Propagation::Stop;
            }
            let (dx, dy) = if mods.contains(gdk::ModifierType::SHIFT_MASK) && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
            if !wheel {
                v.scroll_direct(dx, dy);
            } else if discrete {
                let step = v.wheel_step();
                v.scroll_by_smooth(dx * step, dy * step);
            } else {
                let step = v.wheel_step() / 1.3;
                v.scroll_direct(dx * step, dy * step);
            }
            glib::Propagation::Stop
        });
        let w = self.downgrade();
        sc.connect_decelerate(move |_, vx, vy| {
            let Some(v) = w.upgrade() else { return };
            let k = if v.st().wheel_unit { v.wheel_step() / 1.3 } else { 1.0 };
            v.start_momentum(vx * k, vy * k);
        });
        self.add_controller(sc);

        // Pinch zoom (follows the fingers directly).
        let gz = gtk::GestureZoom::new();
        let w = self.downgrade();
        gz.connect_begin(move |_, _| {
            if let Some(v) = w.upgrade() {
                v.cancel_anim();
                v.st_mut().zoom_target = None;
                let z = v.zoom();
                v.st_mut().zoom0 = z;
            }
        });
        let w = self.downgrade();
        gz.connect_scale_changed(move |g, s| {
            if let Some(v) = w.upgrade() {
                let z0 = v.st().zoom0;
                v.set_zoom(z0 * s, g.bounding_box_center());
            }
        });
        self.add_controller(gz);

        // Primary button: select text / follow links.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let w = self.downgrade();
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(v) = w.upgrade() {
                v.grab_focus();
                v.cancel_anim();
                let start = v.point_at(x, y).or_else(|| v.nearest_point(x, y));
                v.st_mut().drag = Some((x, y, start, false));
            }
        });
        let w = self.downgrade();
        drag.connect_drag_update(move |_, ox, oy| {
            if let Some(v) = w.upgrade() {
                v.drag_update(ox, oy);
            }
        });
        let w = self.downgrade();
        drag.connect_drag_end(move |_, ox, oy| {
            let Some(v) = w.upgrade() else { return };
            let Some((x, y, _, moved)) = v.st_mut().drag.take() else { return };
            if moved {
                return;
            }
            match v.link_at(x + ox, y + oy) {
                Some(LinkTarget::Dest(d)) => v.goto_dest(d),
                Some(LinkTarget::Uri(u)) => {
                    let cb = v.imp().cb.borrow().open_uri.clone();
                    if let Some(cb) = cb {
                        cb(u);
                    }
                }
                None => v.clear_selection(),
            }
        });
        self.add_controller(drag);

        // Context menu.
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        let w = self.downgrade();
        rc.connect_pressed(move |_, _, x, y| {
            if let Some(v) = w.upgrade() {
                let cb = v.imp().cb.borrow().context_menu.clone();
                if let Some(cb) = cb {
                    cb(x, y);
                }
            }
        });
        self.add_controller(rc);

        let motion = gtk::EventControllerMotion::new();
        let w = self.downgrade();
        motion.connect_enter(move |_, x, y| {
            if let Some(v) = w.upgrade() {
                let mut st = v.st_mut();
                st.pointer = (x, y);
                st.pointer_in = true;
            }
        });
        let w = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(v) = w.upgrade() {
                v.st_mut().pointer_in = false;
            }
        });
        let w = self.downgrade();
        motion.connect_motion(move |_, x, y| {
            let Some(v) = w.upgrade() else { return };
            {
                let mut st = v.st_mut();
                st.pointer = (x, y);
                st.pointer_in = true;
            }
            let name = if v.st().drag.is_some() {
                "text"
            } else if v.link_at(x, y).is_some() {
                "pointer"
            } else if v.point_at(x, y).is_some() {
                "text"
            } else {
                "default"
            };
            v.set_cursor_name(name);
        });
        self.add_controller(motion);

        let keys = gtk::EventControllerKey::new();
        let w = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(v) = w.upgrade() else { return glib::Propagation::Proceed };
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            let vh = v.st().alloc.1 as f64;
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            use gdk::Key;
            match key {
                Key::Down | Key::j => v.scroll_by_smooth(0.0, KEY_STEP),
                Key::Up | Key::k => v.scroll_by_smooth(0.0, -KEY_STEP),
                Key::Left | Key::h => v.scroll_by_smooth(-KEY_STEP, 0.0),
                Key::Right | Key::l => v.scroll_by_smooth(KEY_STEP, 0.0),
                Key::Page_Down => v.scroll_by_smooth(0.0, vh * 0.9),
                Key::Page_Up => v.scroll_by_smooth(0.0, -vh * 0.9),
                Key::space => v.scroll_by_smooth(0.0, if shift { -vh * 0.9 } else { vh * 0.9 }),
                Key::Home => {
                    let x = v.scroll_pos().0;
                    v.animate_to(x, 0.0)
                }
                Key::End => {
                    let x = v.scroll_pos().0;
                    v.animate_to(x, f64::MAX)
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.add_controller(keys);
    }

    /// Point on the nearest page even when the pointer is in the gap/margin.
    fn nearest_point(&self, x: f64, y: f64) -> Option<(i32, f64, f64)> {
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return None;
        }
        let (p, px, py) = st.doc_point(sx + x, sy + y);
        let (w, h) = st.sizes[p as usize];
        Some((p, px.clamp(0.0, w), py.clamp(0.0, h)))
    }

    fn drag_update(&self, ox: f64, oy: f64) {
        let (x, y, start, moved) = match self.st().drag {
            Some(d) => d,
            None => return,
        };
        if !moved && ox.hypot(oy) < 4.0 {
            return;
        }
        let Some((page, ax, ay)) = start else { return };
        if let Some(d) = self.st_mut().drag.as_mut() {
            d.3 = true;
        }
        let Some((p2, bx, by)) = self.nearest_point(x + ox, y + oy) else { return };
        let (w, h) = self.st().sizes[page as usize];
        // Single-page selection: clamp the end point to the start page.
        let b = if p2 > page {
            (w, h)
        } else if p2 < page {
            (0.0, 0.0)
        } else {
            (bx, by)
        };
        let Some(doc) = self.document() else { return };
        let Some(pg) = doc.page(page) else { return };
        let (rects, text) = pdf::select(&pg, (ax, ay), b);
        self.st_mut().selection = if rects.is_empty() { None } else { Some(Selection { page, rects, text }) };
        self.queue_draw();
        self.emit_selection();
    }
}
