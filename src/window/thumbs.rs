//! Page thumbnail strip (4th sidebar tab).
//! Renders thumbnails lazily off the UI thread on a single lightweight worker,
//! keeps texture memory bounded, highlights the current page, and jumps on click.

use gtk::{gdk, glib, prelude::*};
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

/// Display width of each thumbnail in logical pixels.
const THUMB_W: i32 = 148;
/// Maximum number of decoded thumbnail textures kept in memory (~6 MB upper bound).
const MAX_CACHED: usize = 60;
/// Extra pages to pre-render above and below the visible thumbnail viewport.
const PREFETCH: i32 = 4;

#[derive(Clone, Copy)]
struct ThumbJob {
    page: i32,
    rotation: u16,
    scale_factor: i32,
}

struct RenderedThumb {
    page: i32,
    rotation: u16,
    width: i32,
    height: i32,
    stride: usize,
    data: Vec<u8>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<ThumbJob>,
    in_flight: HashSet<i32>,
    stop: bool,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
}

struct ThumbPool {
    shared: Arc<Shared>,
    rx: async_channel::Receiver<RenderedThumb>,
}

impl ThumbPool {
    fn new(uri: String, password: Option<String>) -> Self {
        let shared = Arc::new(Shared { q: Mutex::new(Queue::default()), cv: Condvar::new() });
        let (tx, rx) = async_channel::unbounded();
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("thumbs".into())
            .spawn(move || worker(uri, password, sh, tx))
            .ok();
        Self { shared, rx }
    }

    fn set_jobs(&self, jobs: Vec<ThumbJob>) {
        let mut q = self.shared.q.lock().unwrap();
        q.jobs.clear();
        q.jobs.extend(jobs);
        drop(q);
        self.shared.cv.notify_all();
    }

    fn stop(&self) {
        let mut q = self.shared.q.lock().unwrap();
        q.stop = true;
        q.jobs.clear();
        drop(q);
        self.shared.cv.notify_all();
        self.rx.close();
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker(uri: String, password: Option<String>, shared: Arc<Shared>, tx: async_channel::Sender<RenderedThumb>) {
    let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) else {
        return;
    };
    loop {
        let job = {
            let mut q = shared.q.lock().unwrap();
            loop {
                if q.stop {
                    return;
                }
                match q.jobs.pop_front() {
                    Some(j) if q.in_flight.contains(&j.page) => continue,
                    Some(j) => {
                        q.in_flight.insert(j.page);
                        break j;
                    }
                    None => q = shared.cv.wait(q).unwrap(),
                }
            }
        };
        let out = render_thumb(&doc, job);
        shared.q.lock().unwrap().in_flight.remove(&job.page);
        if let Some(out) = out
            && tx.send_blocking(out).is_err()
        {
            return;
        }
    }
}

fn render_thumb(doc: &poppler::Document, job: ThumbJob) -> Option<RenderedThumb> {
    let page = doc.page(job.page)?;
    let (pw, ph) = page.size();
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let rot = job.rotation % 360;
    let (dw, dh) = if rot == 90 || rot == 270 { (ph, pw) } else { (pw, ph) };
    let target_w = (THUMB_W * job.scale_factor.clamp(1, 3)) as f64;
    let s = (target_w / dw).clamp(0.05, 1.5);
    let w = (dw * s).ceil().max(1.0) as i32;
    let h = (dh * s).ceil().max(1.0) as i32;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().ok()?;
        match rot {
            90 => {
                cr.translate(w as f64, 0.0);
                cr.rotate(std::f64::consts::FRAC_PI_2);
            }
            180 => {
                cr.translate(w as f64, h as f64);
                cr.rotate(std::f64::consts::PI);
            }
            270 => {
                cr.translate(0.0, h as f64);
                cr.rotate(3.0 * std::f64::consts::FRAC_PI_2);
            }
            _ => {}
        }
        cr.scale(s, s);
        page.render(&cr);
    }
    surf.flush();
    let stride = surf.stride() as usize;
    let data = surf.data().ok()?.to_vec();
    Some(RenderedThumb { page: job.page, rotation: rot, width: w, height: h, stride, data })
}

struct ThumbItem {
    row: gtk::ListBoxRow,
    pic: gtk::Picture,
    has_texture: bool,
    aspect: f64, // raw h / w
}

#[derive(Default)]
struct ThumbSt {
    uri: Option<String>,
    password: Option<String>,
    rotation: u16,
    active: bool,
    current_page: i32,
    items: Vec<ThumbItem>,
    /// LRU order of pages that currently hold a decoded GPU texture.
    cached_lru: VecDeque<i32>,
    pool: Option<ThumbPool>,
    generation: u64,
}

type SelectCb = Rc<dyn Fn(i32)>;

pub struct ThumbStrip {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListBox,
    st: RefCell<ThumbSt>,
    on_select: RefCell<Option<SelectCb>>,
}

impl ThumbStrip {
    pub fn new() -> Rc<Self> {
        let list = gtk::ListBox::new();
        list.add_css_class("sidebar-list");
        list.add_css_class("thumb-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);

        let widget = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        let this = Rc::new(Self {
            widget,
            list,
            st: RefCell::new(ThumbSt::default()),
            on_select: RefCell::new(None),
        });

        let w = Rc::downgrade(&this);
        this.list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let idx = row.index();
            if idx >= 0
                && let Some(cb) = t.on_select.borrow().clone()
            {
                cb(idx);
            }
        });

        let w = Rc::downgrade(&this);
        this.widget.vadjustment().connect_value_changed(move |_| {
            if let Some(t) = w.upgrade() {
                t.schedule_visible();
            }
        });
        let w = Rc::downgrade(&this);
        this.widget.vadjustment().connect_page_size_notify(move |_| {
            if let Some(t) = w.upgrade() {
                t.schedule_visible();
            }
        });

        this
    }

    pub fn connect_select(&self, f: impl Fn(i32) + 'static) {
        *self.on_select.borrow_mut() = Some(Rc::new(f));
    }

    pub fn load(self: &Rc<Self>, uri: &str, password: Option<String>, doc: &poppler::Document, rotation: u16) {
        self.shutdown();
        {
            let mut st = self.st.borrow_mut();
            st.uri = None;
            st.password = None;
            st.items.clear();
            st.current_page = -1;
        }
        self.list.remove_all();
        let n = doc.n_pages();
        let mut items = Vec::with_capacity(n as usize);
        let rot = rotation % 360;
        for i in 0..n {
            let (pw, ph) = doc.page(i).map(|p| p.size()).unwrap_or((612.0, 792.0));
            let aspect = (ph / pw.max(1.0)).clamp(0.3, 3.0);
            let eff_aspect = if rot == 90 || rot == 270 { 1.0 / aspect } else { aspect };
            let h = ((THUMB_W as f64) * eff_aspect).round().clamp(48.0, 260.0) as i32;

            let pic = gtk::Picture::new();
            pic.set_size_request(THUMB_W, h);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Contain);
            pic.add_css_class("thumb-page");

            let label = gtk::Label::builder()
                .label(format!("{}", i + 1))
                .css_classes(["dim-label", "thumb-num"])
                .build();

            let vbox = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .halign(gtk::Align::Center)
                .margin_top(4)
                .margin_bottom(4)
                .build();
            vbox.append(&pic);
            vbox.append(&label);

            let row = gtk::ListBoxRow::builder().child(&vbox).build();
            self.list.append(&row);
            items.push(ThumbItem { row, pic, has_texture: false, aspect });
        }
        {
            let mut st = self.st.borrow_mut();
            st.uri = Some(uri.to_string());
            st.password = password;
            st.rotation = rot;
            st.items = items;
            st.cached_lru.clear();
            st.current_page = -1;
            st.generation += 1;
        }
        if self.st.borrow().active {
            self.ensure_pool();
            self.schedule_visible();
        }
    }

    pub fn set_active(self: &Rc<Self>, active: bool) {
        let changed = {
            let mut st = self.st.borrow_mut();
            let c = st.active != active;
            st.active = active;
            c
        };
        if active && changed {
            self.ensure_pool();
            self.schedule_visible();
            let cur = self.st.borrow().current_page;
            if cur >= 0 {
                self.scroll_row_into_view(cur);
            }
        }
    }

    pub fn set_rotation(self: &Rc<Self>, rotation: u16) {
        let rot = rotation % 360;
        let updates: Vec<(gtk::Picture, i32)> = {
            let mut st = self.st.borrow_mut();
            if st.rotation == rot {
                return;
            }
            st.rotation = rot;
            st.cached_lru.clear();
            st.items
                .iter_mut()
                .map(|it| {
                    it.has_texture = false;
                    let eff_aspect = if rot == 90 || rot == 270 { 1.0 / it.aspect } else { it.aspect };
                    let h = ((THUMB_W as f64) * eff_aspect).round().clamp(48.0, 260.0) as i32;
                    (it.pic.clone(), h)
                })
                .collect()
        };
        for (pic, h) in updates {
            pic.set_paintable(Option::<&gdk::Texture>::None);
            pic.set_size_request(THUMB_W, h);
        }
        if self.st.borrow().active {
            self.schedule_visible();
        }
    }

    pub fn set_current_page(&self, page: i32) {
        let (prev_row, active, next_row) = {
            let mut st = self.st.borrow_mut();
            if st.current_page == page {
                return;
            }
            let prev = st.current_page;
            st.current_page = page;
            let prev_row = usize::try_from(prev).ok().and_then(|i| st.items.get(i)).map(|it| it.row.clone());
            let next_row = usize::try_from(page).ok().and_then(|i| st.items.get(i)).map(|it| it.row.clone());
            (prev_row, st.active, next_row)
        };
        if let Some(row) = prev_row {
            row.remove_css_class("thumb-current");
        }
        if let Some(row) = next_row {
            row.add_css_class("thumb-current");
            self.list.select_row(Some(&row));
            if active {
                self.scroll_row_into_view(page);
            }
        }
    }

    fn scroll_row_into_view(&self, page: i32) {
        let bounds = {
            let st = self.st.borrow();
            let Ok(idx) = usize::try_from(page) else { return };
            let Some(it) = st.items.get(idx) else { return };
            let Some(bounds) = it.row.compute_bounds(&self.list) else { return };
            bounds
        };
        let adj = self.widget.vadjustment();
        let top = bounds.y() as f64;
        let bot = top + bounds.height() as f64;
        let sy = adj.value();
        let vh = adj.page_size();
        if vh <= 0.0 {
            return;
        }
        if top < sy {
            adj.set_value((top - 8.0).max(0.0));
        } else if bot > sy + vh {
            adj.set_value((bot - vh + 8.0).max(0.0));
        }
    }

    pub fn clear(&self) {
        self.shutdown();
        {
            let mut st = self.st.borrow_mut();
            st.uri = None;
            st.password = None;
            st.items.clear();
            st.current_page = -1;
        }
        self.list.remove_all();
    }

    pub fn shutdown(&self) {
        let mut st = self.st.borrow_mut();
        if let Some(p) = st.pool.take() {
            p.stop();
        }
        st.cached_lru.clear();
        st.generation += 1;
    }

    fn ensure_pool(self: &Rc<Self>) {
        let (rx, generation) = {
            let mut st = self.st.borrow_mut();
            if st.pool.is_some() || st.items.is_empty() {
                return;
            }
            let Some(uri) = st.uri.clone() else { return };
            let pool = ThumbPool::new(uri, st.password.clone());
            let rx = pool.rx.clone();
            st.pool = Some(pool);
            (rx, st.generation)
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(r) = rx.recv().await {
                let Some(t) = weak.upgrade() else { break };
                if t.st.borrow().generation != generation {
                    break;
                }
                t.on_rendered(r);
            }
        });
    }

    fn visible_page_range(&self) -> (i32, i32) {
        let st = self.st.borrow();
        let n = st.items.len() as i32;
        if n == 0 {
            return (0, -1);
        }
        let adj = self.widget.vadjustment();
        let sy = adj.value();
        let vh = adj.page_size().max(400.0);
        let upper = adj.upper().max(1.0);
        // Estimate average row height; refine using actual widget bounds when laid out.
        let est_h = (upper / n as f64).max(60.0);
        let mut first = ((sy / est_h).floor() as i32 - 1).clamp(0, n - 1);
        let mut last = (((sy + vh) / est_h).ceil() as i32 + 1).clamp(0, n - 1);
        if let Some(b) = st.items[first as usize].row.compute_bounds(&self.list) {
            if (b.y() + b.height()) as f64 > sy + vh {
                // Scrolled higher than estimate; walk backward.
                while first > 0 {
                    if let Some(pb) = st.items[(first - 1) as usize].row.compute_bounds(&self.list)
                        && (pb.y() + pb.height()) as f64 >= sy
                    {
                        first -= 1;
                        continue;
                    }
                    break;
                }
            }
            while last + 1 < n {
                if let Some(nb) = st.items[(last + 1) as usize].row.compute_bounds(&self.list)
                    && (nb.y() as f64) <= sy + vh
                {
                    last += 1;
                    continue;
                }
                break;
            }
        }
        ((first - PREFETCH).max(0), (last + PREFETCH).min(n - 1))
    }

    fn schedule_visible(self: &Rc<Self>) {
        if !self.st.borrow().active {
            return;
        }
        self.ensure_pool();
        let (first, last) = self.visible_page_range();
        if first > last {
            return;
        }
        let sf = self.widget.scale_factor().max(1);
        let st = self.st.borrow();
        let rot = st.rotation;
        let jobs: Vec<ThumbJob> = (first..=last)
            .filter(|&p| st.items.get(p as usize).is_some_and(|it| !it.has_texture))
            .map(|page| ThumbJob { page, rotation: rot, scale_factor: sf })
            .collect();
        if let Some(pool) = &st.pool {
            pool.set_jobs(jobs);
        }
    }

    fn on_rendered(&self, r: RenderedThumb) {
        let bytes = glib::Bytes::from_owned(r.data);
        let tex = gdk::MemoryTexture::new(
            r.width,
            r.height,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            r.stride,
        );
        let (target_pic, evicted) = {
            let mut st = self.st.borrow_mut();
            if r.rotation != st.rotation {
                return;
            }
            let Ok(idx) = usize::try_from(r.page) else { return };
            let Some(it) = st.items.get_mut(idx) else { return };
            it.has_texture = true;
            let target_pic = it.pic.clone();

            if let Some(pos) = st.cached_lru.iter().position(|&p| p == r.page) {
                st.cached_lru.remove(pos);
            }
            st.cached_lru.push_back(r.page);

            // Evict oldest textures beyond MAX_CACHED to keep memory bounded.
            let mut evicted = Vec::new();
            while st.cached_lru.len() > MAX_CACHED {
                if let Some(old) = st.cached_lru.pop_front()
                    && let Ok(old_idx) = usize::try_from(old)
                    && let Some(old_it) = st.items.get_mut(old_idx)
                {
                    old_it.has_texture = false;
                    evicted.push(old_it.pic.clone());
                }
            }
            (target_pic, evicted)
        };
        target_pic.set_paintable(Some(&tex));
        for pic in evicted {
            pic.set_paintable(Option::<&gdk::Texture>::None);
        }
    }
}
