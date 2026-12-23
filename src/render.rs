//! Background rasterizers. Each worker thread owns its own poppler Document,
//! so rendering never blocks the UI thread. Used for pages and thumbnails.

use gtk::{gdk, prelude::*};
use std::collections::{HashSet, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex};

/// Something a [`Pool`] can render.
pub trait Job: Copy + Send + 'static {
    /// Identifies identical work, so it is never rendered twice at once.
    type Key: Eq + Hash + Send;
    fn page(&self) -> i32;
    fn key(&self) -> Self::Key;
    fn render(&self, page: &poppler::Page) -> Option<Bitmap>;
}

/// Opaque BGRA pixels on a white background.
pub struct Bitmap {
    width: i32,
    height: i32,
    pub stride: usize,
    pub data: Vec<u8>,
}

impl Bitmap {
    /// Paint a white `width`×`height` surface with `draw`.
    pub fn paint(width: i32, height: i32, draw: impl FnOnce(&cairo::Context)) -> Option<Self> {
        let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok()?;
        {
            let cr = cairo::Context::new(&surf).ok()?;
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().ok()?;
            draw(&cr);
        }
        surf.flush();
        let stride = surf.stride() as usize;
        let data = surf.data().ok()?.to_vec();
        Some(Self { width, height, stride, data })
    }

    pub fn into_texture(self) -> gdk::Texture {
        let bytes = glib::Bytes::from_owned(self.data);
        gdk::MemoryTexture::new(self.width, self.height, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, self.stride).upcast()
    }
}

struct Queue<J: Job> {
    jobs: VecDeque<J>,
    in_flight: HashSet<J::Key>,
    stop: bool,
}

type Shared<J> = Arc<(Mutex<Queue<J>>, Condvar)>;

pub struct Pool<J: Job> {
    shared: Shared<J>,
    pub rx: async_channel::Receiver<(J, Bitmap)>,
}

static OPEN_LOCK: Mutex<()> = Mutex::new(());

/// Open a document. Poppler's document construction touches process-global
/// state (font engine / FreeType setup), so it is serialized across threads.
pub fn open_doc(uri: &str, password: Option<&str>) -> Result<poppler::Document, glib::Error> {
    let _g = OPEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    poppler::Document::from_file(uri, password)
}

impl<J: Job> Pool<J> {
    pub fn new(uri: &str, password: Option<String>, threads: usize) -> Self {
        let queue = Queue { jobs: VecDeque::new(), in_flight: HashSet::new(), stop: false };
        let shared: Shared<J> = Arc::new((Mutex::new(queue), Condvar::new()));
        let (tx, rx) = async_channel::unbounded();
        for i in 0..threads.max(1) {
            let shared = shared.clone();
            let tx = tx.clone();
            let uri = uri.to_string();
            let password = password.clone();
            std::thread::Builder::new()
                .name(format!("render-{i}"))
                .spawn(move || worker(uri, password, shared, tx))
                .ok();
        }
        Self { shared, rx }
    }

    /// Replace the pending queue with a new prioritized list.
    pub fn set_jobs(&self, jobs: Vec<J>) {
        let (q, cv) = &*self.shared;
        q.lock().unwrap().jobs = jobs.into();
        cv.notify_all();
    }
}

impl<J: Job> Drop for Pool<J> {
    fn drop(&mut self) {
        let (q, cv) = &*self.shared;
        let mut q = q.lock().unwrap();
        q.stop = true;
        q.jobs.clear();
        drop(q);
        cv.notify_all();
        self.rx.close();
    }
}

fn worker<J: Job>(uri: String, password: Option<String>, shared: Shared<J>, tx: async_channel::Sender<(J, Bitmap)>) {
    let Ok(doc) = open_doc(&uri, password.as_deref()) else { return };
    let (queue, cv) = &*shared;
    loop {
        let job = {
            let mut q = queue.lock().unwrap();
            loop {
                if q.stop {
                    return;
                }
                match q.jobs.pop_front() {
                    Some(j) if !q.in_flight.insert(j.key()) => continue,
                    Some(j) => break j,
                    None => q = cv.wait(q).unwrap(),
                }
            }
        };
        let out = doc.page(job.page()).and_then(|p| job.render(&p));
        queue.lock().unwrap().in_flight.remove(&job.key());
        if let Some(out) = out
            && tx.send_blocking((job, out)).is_err()
        {
            return;
        }
    }
}

/// Upper bound for a single page bitmap (~96 MB at 4 bytes/px).
pub const MAX_PIXELS: f64 = 24.0e6;

/// Render a whole page for the document canvas.
#[derive(Clone, Copy)]
pub struct PageJob {
    pub page: i32,
    /// Device pixels per PDF point (the effective scale is capped for huge pages).
    pub scale: f64,
}

impl Job for PageJob {
    type Key = (i32, u64);

    fn page(&self) -> i32 {
        self.page
    }

    fn key(&self) -> Self::Key {
        (self.page, self.scale.to_bits())
    }

    fn render(&self, page: &poppler::Page) -> Option<Bitmap> {
        let t0 = std::time::Instant::now();
        let (pw, ph) = page.size();
        let s = self.scale.min((MAX_PIXELS / (pw * ph)).sqrt());
        let out = Bitmap::paint((pw * s).ceil().max(1.0) as i32, (ph * s).ceil().max(1.0) as i32, |cr| {
            cr.scale(s, s);
            page.render(cr);
        });
        crate::debug::log("render", || {
            format!("page {} scale {:.3} in {:.1} ms", self.page + 1, self.scale, t0.elapsed().as_secs_f64() * 1000.0)
        });
        out
    }
}
