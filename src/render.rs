//! Background page rasterizer. Each worker thread owns its own poppler
//! Document so rendering never blocks the UI thread.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Copy, Debug)]
pub struct Job {
    pub page: i32,
    /// Device pixels per PDF point.
    pub scale: f64,
}

pub struct Rendered {
    pub page: i32,
    /// The scale that was requested (the effective one may be capped for huge pages).
    pub scale: f64,
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    in_flight: HashSet<i32>,
    stop: bool,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
}

pub struct RenderPool {
    shared: Arc<Shared>,
    pub rx: async_channel::Receiver<Rendered>,
}

static OPEN_LOCK: Mutex<()> = Mutex::new(());

/// Open a document. Poppler's document construction touches process-global
/// state (font engine / FreeType setup), so it is serialized across threads.
pub fn open_doc(uri: &str, password: Option<&str>) -> Result<poppler::Document, glib::Error> {
    let _g = OPEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    poppler::Document::from_file(uri, password)
}

/// Upper bound for a single page bitmap (~96 MB at 4 bytes/px).
const MAX_PIXELS: f64 = 24.0e6;

impl RenderPool {
    pub fn new(uri: &str, password: Option<String>, threads: usize) -> Self {
        let shared = Arc::new(Shared { q: Mutex::new(Queue::default()), cv: Condvar::new() });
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
    pub fn set_jobs(&self, jobs: Vec<Job>) {
        let mut q = self.shared.q.lock().unwrap();
        q.jobs.clear();
        q.jobs.extend(jobs);
        drop(q);
        self.shared.cv.notify_all();
    }

    pub fn stop(&self) {
        let mut q = self.shared.q.lock().unwrap();
        q.stop = true;
        q.jobs.clear();
        drop(q);
        self.shared.cv.notify_all();
        self.rx.close();
    }
}

impl Drop for RenderPool {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker(uri: String, password: Option<String>, shared: Arc<Shared>, tx: async_channel::Sender<Rendered>) {
    let Ok(doc) = open_doc(&uri, password.as_deref()) else { return };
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
        let out = render(&doc, job);
        shared.q.lock().unwrap().in_flight.remove(&job.page);
        if let Some(out) = out {
            if tx.send_blocking(out).is_err() {
                return;
            }
        }
    }
}

fn render(doc: &poppler::Document, job: Job) -> Option<Rendered> {
    let page = doc.page(job.page)?;
    let (pw, ph) = page.size();
    let mut s = job.scale;
    if pw * ph * s * s > MAX_PIXELS {
        s = (MAX_PIXELS / (pw * ph)).sqrt();
    }
    let w = (pw * s).ceil().max(1.0) as i32;
    let h = (ph * s).ceil().max(1.0) as i32;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().ok()?;
        cr.scale(s, s);
        page.render(&cr);
    }
    surf.flush();
    let stride = surf.stride() as usize;
    let data = surf.data().ok()?.to_vec();
    Some(Rendered { page: job.page, scale: job.scale, width: w, height: h, stride, data })
}
