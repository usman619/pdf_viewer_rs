//! Page thumbnail strip (4th sidebar tab).
//! Rows are built when the strip is first shown, thumbnails are rendered lazily
//! off the UI thread, and texture memory is bounded. Clicking a page jumps to it.

use crate::render::{Bitmap, Job, Pool};
use gtk::{gdk, glib, prelude::*};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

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

impl Job for ThumbJob {
    type Key = (i32, u16);

    fn page(&self) -> i32 {
        self.page
    }

    fn key(&self) -> Self::Key {
        (self.page, self.rotation)
    }

    fn render(&self, page: &poppler::Page) -> Option<Bitmap> {
        use std::f64::consts::{FRAC_PI_2, PI};
        let (pw, ph) = page.size();
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let (dw, dh) = if self.rotation % 180 == 90 { (ph, pw) } else { (pw, ph) };
        let target_w = (THUMB_W * self.scale_factor.clamp(1, 3)) as f64;
        let s = (target_w / dw).clamp(0.05, 1.5);
        let (w, h) = ((dw * s).ceil().max(1.0), (dh * s).ceil().max(1.0));
        Bitmap::paint(w as i32, h as i32, |cr| {
            match self.rotation {
                90 => {
                    cr.translate(w, 0.0);
                    cr.rotate(FRAC_PI_2);
                }
                180 => {
                    cr.translate(w, h);
                    cr.rotate(PI);
                }
                270 => {
                    cr.translate(0.0, h);
                    cr.rotate(3.0 * FRAC_PI_2);
                }
                _ => {}
            }
            cr.scale(s, s);
            page.render(cr);
        })
    }
}

/// Row height for a page of `size` shown at `rotation`.
fn thumb_height((pw, ph): (f64, f64), rotation: u16) -> i32 {
    let aspect = (ph / pw.max(1.0)).clamp(0.3, 3.0);
    let aspect = if rotation % 180 == 90 { 1.0 / aspect } else { aspect };
    (THUMB_W as f64 * aspect).round().clamp(48.0, 260.0) as i32
}

struct ThumbItem {
    row: gtk::ListBoxRow,
    pic: gtk::Picture,
    has_texture: bool,
}

#[derive(Default)]
struct ThumbSt {
    uri: Option<String>,
    password: Option<String>,
    rotation: u16,
    active: bool,
    current_page: i32,
    sizes: Vec<(f64, f64)>,
    /// One per page once the strip has been shown, empty before that.
    items: Vec<ThumbItem>,
    /// Bring the current page into view once new rows have been laid out.
    reveal: bool,
    /// LRU order of pages that currently hold a decoded GPU texture.
    cached_lru: VecDeque<i32>,
    pool: Option<Pool<ThumbJob>>,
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

        let adj = this.widget.vadjustment();
        let w = Rc::downgrade(&this);
        let update = move || {
            if let Some(t) = w.upgrade() {
                t.schedule_visible();
            }
        };
        let u = update.clone();
        adj.connect_value_changed(move |_| u());
        adj.connect_page_size_notify(move |_| update());
        // Rows have (new) positions: scroll outside of the layout pass.
        let w = Rc::downgrade(&this);
        adj.connect_upper_notify(move |_| {
            let w = w.clone();
            glib::idle_add_local_once(move || {
                let Some(t) = w.upgrade() else { return };
                if std::mem::take(&mut t.st.borrow_mut().reveal) {
                    t.reveal_current();
                }
                t.schedule_visible();
            });
        });

        this
    }

    pub fn connect_select(&self, f: impl Fn(i32) + 'static) {
        *self.on_select.borrow_mut() = Some(Rc::new(f));
    }

    /// Show another document. Rows are created only when the strip is visible.
    pub fn load(self: &Rc<Self>, uri: &str, password: Option<String>, sizes: Vec<(f64, f64)>, rotation: u16) {
        self.clear();
        {
            let mut st = self.st.borrow_mut();
            st.uri = Some(uri.to_string());
            st.password = password;
            st.rotation = rotation % 360;
            st.sizes = sizes;
        }
        if self.st.borrow().active {
            self.build_rows();
        }
    }

    fn build_rows(self: &Rc<Self>) {
        let _t = crate::debug::Timer::new("build thumbnails");
        let (sizes, rotation, current) = {
            let st = self.st.borrow();
            if !st.items.is_empty() || st.sizes.is_empty() {
                return;
            }
            (st.sizes.clone(), st.rotation, st.current_page)
        };
        let mut items = Vec::with_capacity(sizes.len());
        for (i, size) in sizes.into_iter().enumerate() {
            let pic = gtk::Picture::builder()
                .width_request(THUMB_W)
                .height_request(thumb_height(size, rotation))
                .can_shrink(true)
                .content_fit(gtk::ContentFit::Contain)
                .css_classes(["thumb-page"])
                .build();
            let label = gtk::Label::builder().label((i + 1).to_string()).css_classes(["dim-label"]).build();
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
            items.push(ThumbItem { row, pic, has_texture: false });
        }
        {
            let mut st = self.st.borrow_mut();
            st.items = items;
            st.reveal = true;
            st.current_page = -1;
        }
        self.set_current_page(current);
    }

    pub fn set_active(self: &Rc<Self>, active: bool) {
        let changed = {
            let mut st = self.st.borrow_mut();
            let c = st.active != active;
            st.active = active;
            c
        };
        if active && changed {
            self.build_rows();
            self.reveal_current();
            self.schedule_visible();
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
            let st = &mut *st;
            st.items
                .iter_mut()
                .zip(&st.sizes)
                .map(|(it, size)| {
                    it.has_texture = false;
                    (it.pic.clone(), thumb_height(*size, rot))
                })
                .collect()
        };
        for (pic, h) in updates {
            pic.set_paintable(Option::<&gdk::Texture>::None);
            pic.set_size_request(THUMB_W, h);
        }
        self.schedule_visible();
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
                self.reveal_current();
            }
        }
    }

    fn reveal_current(&self) {
        let row = {
            let st = self.st.borrow();
            usize::try_from(st.current_page).ok().and_then(|i| st.items.get(i)).map(|it| it.row.clone())
        };
        if let Some(row) = row {
            super::reveal_row(&self.list, &row);
        }
    }

    /// Forget the document.
    pub fn clear(&self) {
        {
            let mut st = self.st.borrow_mut();
            *st = ThumbSt { active: st.active, current_page: -1, ..Default::default() };
        }
        self.list.remove_all();
    }

    fn ensure_pool(self: &Rc<Self>) {
        let rx = {
            let mut st = self.st.borrow_mut();
            if st.pool.is_some() || st.items.is_empty() {
                return;
            }
            let Some(uri) = st.uri.clone() else { return };
            let pool = Pool::new(&uri, st.password.clone(), 1);
            let rx = pool.rx.clone();
            st.pool = Some(pool);
            rx
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok((job, bitmap)) = rx.recv().await {
                let Some(t) = weak.upgrade() else { break };
                if rx.is_closed() {
                    break; // the strip shows another document by now
                }
                t.on_rendered(job, bitmap);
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

    fn on_rendered(&self, r: ThumbJob, bitmap: Bitmap) {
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
        target_pic.set_paintable(Some(&bitmap.into_texture()));
        for pic in evicted {
            pic.set_paintable(Option::<&gdk::Texture>::None);
        }
    }
}
