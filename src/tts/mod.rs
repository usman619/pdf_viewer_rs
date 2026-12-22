//! Read-aloud with Microsoft Edge neural voices (via the `edge-tts` CLI).
//!
//! Smoothness comes from:
//!  * Chunking: text is cleaned (de-hyphenated, whitespace collapsed) and split
//!    at sentence / paragraph / heading boundaries; the first chunk is short so
//!    speech starts fast.
//!  * Read-ahead: upcoming chunks are synthesized in parallel while the
//!    current one plays.
//!  * CRC cache: every chunk's audio is cached on disk under a CRC32 of
//!    (voice, rate, text), so re-reading / going back is instant and offline.
//!  * Gapless output: clips are decoded, Edge's silence padding (~0.2 s
//!    before, ~0.9 s after every clip) is trimmed from the samples, and the
//!    clips are queued back-to-back into ONE continuously open audio stream
//!    with exact pauses (shorter after sentences, longer after paragraphs).
//!  * Sentence timing from Edge subtitles drives the on-page highlight and the
//!    optional auto-scroll ("follow").

mod edge;
mod offline;
mod text;

pub use self::edge::prune_cache;
use self::edge::{cache_paths, edge_tts_bin, map_cues, parse_srt, speakable, synth, Cue, NO_AUDIO};
use self::offline::{available_offline, cache_path as offline_cache_path, synth as synth_offline, synthesize_cues};
use self::text::{chunk_page, chunk_selection, margin_signatures, mask_margins, nearest_char, rects_for, sentence_around, Chunk, PageText};
use crate::audio::{self, Pcm, Player};
use crate::pdf::{self, RectF};
use crate::view::PdfView;
use gtk::glib;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PREFETCH: usize = 4;
const MAX_PARALLEL: usize = 3;
/// Pause after a chunk (Edge's own pause between sentences inside a clip is ~0.26 s).
const SENTENCE_GAP_MS: u32 = 150;
const PARAGRAPH_GAP_MS: u32 = 330;
/// Clips queued in the audio stream ahead of the one playing.
const QUEUE_AHEAD: usize = 2;

fn dbg(msg: impl FnOnce() -> String) {
    static D: OnceLock<bool> = OnceLock::new();
    if *D.get_or_init(|| std::env::var_os("PDFV_DEBUG").is_some()) {
        static T0: OnceLock<Instant> = OnceLock::new();
        let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64();
        eprintln!("[tts {t:7.3}] {}", msg());
    }
}

pub const VOICES: &[&str] = &[
    "en-US-AriaNeural",
    "en-US-JennyNeural",
    "en-US-GuyNeural",
    // Each multilingual voice next to its plain twin: same speaker, but the
    // plain one answers faster and fails far less often.
    "en-US-AndrewNeural",
    "en-US-AndrewMultilingualNeural",
    "en-US-AvaNeural",
    "en-US-AvaMultilingualNeural",
    "en-US-EmmaNeural",
    "en-US-EmmaMultilingualNeural",
    "en-US-BrianNeural",
    "en-US-BrianMultilingualNeural",
    "en-GB-SoniaNeural",
    "en-GB-RyanNeural",
    "en-AU-NatashaNeural",
    "en-IN-NeerjaNeural",
    "en-IN-PrabhatNeural",
];

#[derive(Clone, Debug)]
pub enum Status {
    Idle,
    Buffering,
    Playing(i32, Option<&'static str>),
    Paused,
    Error(String),
}

struct Audio {
    pcm: Arc<Pcm>,
    cues: Vec<Cue>,
}

/// Worker result: decoded clip, raw subtitle text, and optional offline engine label.
type SynthResult = (u64, usize, Result<(Arc<Pcm>, String, Option<&'static str>), String>);

#[derive(Default)]
struct St {
    doc: Option<poppler::Document>,
    pages: HashMap<i32, Rc<PageText>>,
    chunks: Vec<Chunk>,
    next_page: i32,
    /// Chunk being heard right now.
    cur: usize,
    /// Next chunk to hand to the audio stream.
    feed: usize,
    audio: HashMap<usize, Rc<Audio>>,
    inflight: HashSet<usize>,
    failures: HashMap<usize, u8>,
    skipped: HashSet<usize>,
    generation: u64,
    active: bool,
    paused: bool,
    buffering: bool,
    voice: String,
    rate: i32,
    follow: bool,
    /// Skip running headers / footers / page numbers.
    skip_margins: bool,
    masks: HashMap<i32, Rc<Vec<bool>>>,
    poll: Option<glib::SourceId>,
    last_cue: Option<(usize, usize)>,
    shown_chunk: Option<usize>,
    /// True when speaking only a user selection (stops automatically at end).
    selection_only: bool,
    selection_rects: Vec<(i32, RectF)>,
    /// True once Edge is unavailable or failed during this session and we fell back to offline TTS.
    use_offline: bool,
    /// Edge failed after retries: hold off further requests until play is pressed.
    edge_down: bool,
    engine_label: Option<&'static str>,
}

type StatusCallback = Rc<dyn Fn(Status)>;
type PositionCallback = Rc<dyn Fn(i32, usize)>;

pub struct Tts {
    view: RefCell<PdfView>,
    st: RefCell<St>,
    player: RefCell<Option<Player>>,
    tx: async_channel::Sender<SynthResult>,
    on_status: RefCell<Option<StatusCallback>>,
    on_position: RefCell<Option<PositionCallback>>,
}

impl Tts {
    pub fn new(view: &PdfView, voice: String, rate: i32, follow: bool, skip_margins: bool) -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded::<SynthResult>();
        let this = Rc::new(Self {
            view: RefCell::new(view.clone()),
            st: RefCell::new(St { voice, rate, follow, skip_margins, ..Default::default() }),
            player: RefCell::new(None),
            tx,
            on_status: RefCell::new(None),
            on_position: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        glib::spawn_future_local(async move {
            while let Ok((generation, idx, res)) = rx.recv().await {
                let Some(t) = weak.upgrade() else { break };
                t.on_synth(generation, idx, res);
            }
        });
        this
    }

    pub fn connect_status(&self, f: impl Fn(Status) + 'static) {
        *self.on_status.borrow_mut() = Some(Rc::new(f));
    }
    pub fn connect_position(&self, f: impl Fn(i32, usize) + 'static) {
        *self.on_position.borrow_mut() = Some(Rc::new(f));
    }
    fn status(&self, s: Status) {
        let cb = self.on_status.borrow().clone();
        if let Some(cb) = cb {
            cb(s);
        }
    }
    fn emit_position(&self, page: i32, char_idx: usize) {
        let cb = self.on_position.borrow().clone();
        if let Some(cb) = cb {
            cb(page, char_idx);
        }
    }

    pub fn set_view(&self, view: &PdfView) {
        self.stop();
        *self.view.borrow_mut() = view.clone();
    }

    pub fn set_document(&self, doc: Option<poppler::Document>) {
        self.stop();
        let mut st = self.st.borrow_mut();
        st.doc = doc;
        st.pages.clear();
        st.masks.clear();
    }

    pub fn is_active(&self) -> bool {
        self.st.borrow().active
    }
    pub fn set_follow(&self, f: bool) {
        self.st.borrow_mut().follow = f;
    }
    /// Toggle skipping of headers/footers; restarts at the current sentence if reading.
    pub fn set_skip_margins(self: &Rc<Self>, on: bool) {
        let resume = {
            let mut st = self.st.borrow_mut();
            if st.skip_margins == on {
                return;
            }
            st.skip_margins = on;
            st.masks.clear();
            if st.active { st.chunks.get(st.cur).map(|c| (c.page, c.map.first().copied().unwrap_or(0))) } else { None }
        };
        if let Some((page, ch)) = resume {
            let offline = self.st.borrow().use_offline;
            self.start_from(page, ch, offline);
        }
    }

    /// Characters of a page that belong to running headers/footers.
    fn margin_mask(&self, page: i32) -> Option<Rc<Vec<bool>>> {
        if !self.st.borrow().skip_margins {
            return None;
        }
        if let Some(m) = self.st.borrow().masks.get(&page) {
            return Some(m.clone());
        }
        let pt = self.page_text(page)?;
        let n = self.st.borrow().doc.as_ref().map(|d| d.n_pages()).unwrap_or(0);
        // Signatures of margin lines on nearby pages (±2 covers odd/even headers).
        let mut near: HashSet<String> = HashSet::new();
        for q in [page - 1, page + 1, page - 2, page + 2] {
            if q < 0 || q >= n {
                continue;
            }
            if let Some(qt) = self.page_text(q) {
                near.extend(margin_signatures(&qt));
            }
        }
        let (mask, skipped) = mask_margins(&pt, &near);
        for line in &skipped {
            dbg(|| format!("p{} skip margin line {line:?}", page + 1));
        }
        let mask = Rc::new(mask);
        let mut st = self.st.borrow_mut();
        if st.masks.len() > 64 {
            st.masks.clear();
        }
        st.masks.insert(page, mask.clone());
        Some(mask)
    }

    pub fn set_voice(self: &Rc<Self>, v: &str) {
        self.st.borrow_mut().voice = v.to_string();
        self.restart_current();
    }
    pub fn set_rate(self: &Rc<Self>, r: i32) {
        if self.st.borrow().rate == r {
            return;
        }
        self.st.borrow_mut().rate = r;
        self.restart_current();
    }

    fn out_rate(&self) -> u32 {
        self.player.borrow().as_ref().map(|p| p.rate).unwrap_or(48_000)
    }

    fn page_text(&self, page: i32) -> Option<Rc<PageText>> {
        if let Some(p) = self.st.borrow().pages.get(&page) {
            return Some(p.clone());
        }
        let pt = {
            let st = self.st.borrow();
            let pg = st.doc.as_ref()?.page(page)?;
            let chars: Vec<char> = pg.text().map(|t| t.chars().collect()).unwrap_or_default();
            let rects = pdf::text_layout(&pg);
            Rc::new(PageText { chars, rects, height: pg.size().1 })
        };
        let mut st = self.st.borrow_mut();
        if st.pages.len() > 64 {
            st.pages.clear();
        }
        st.pages.insert(page, pt.clone());
        Some(pt)
    }

    /// Verify at least one TTS engine (Edge or offline) is available.
    /// Returns `Ok(true)` if we should start directly in offline mode.
    fn check_engine(&self) -> Result<bool, String> {
        if edge_tts_bin().is_some() {
            Ok(false)
        } else if available_offline().is_some() {
            Ok(true)
        } else {
            Err("No TTS engine found — install edge-tts, piper, or espeak-ng".into())
        }
    }

    /// Start reading at a point on a page (PDF points, top-left origin).
    pub fn start_at(self: &Rc<Self>, page: i32, x: f64, y: f64) {
        let offline_only = match self.check_engine() {
            Ok(o) => o,
            Err(e) => {
                self.status(Status::Error(e));
                return;
            }
        };
        let Some(pt) = self.page_text(page) else { return };
        let start = nearest_char(&pt, x, y);
        self.start_from(page, start, offline_only);
    }

    /// Start reading from a saved `(page, char_idx)` position.
    pub fn start_from_char(self: &Rc<Self>, page: i32, char_idx: usize) {
        let offline_only = match self.check_engine() {
            Ok(o) => o,
            Err(e) => {
                self.status(Status::Error(e));
                return;
            }
        };
        let Some(pt) = self.page_text(page) else { return };
        let start = char_idx.min(pt.chars.len().saturating_sub(1));
        self.start_from(page, start, offline_only);
    }

    /// Speak only the given selected text, then stop automatically.
    pub fn start_selection(self: &Rc<Self>, page: i32, rects: Vec<RectF>, text: &str) {
        let offline_only = match self.check_engine() {
            Ok(o) => o,
            Err(e) => {
                self.status(Status::Error(e));
                return;
            }
        };
        let chunks = chunk_selection(page, text);
        if chunks.is_empty() {
            return;
        }
        self.stop();
        if self.player.borrow().is_none() {
            match Player::new() {
                Ok(p) => *self.player.borrow_mut() = Some(p),
                Err(e) => {
                    self.status(Status::Error(e));
                    return;
                }
            }
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.resume_device();
            p.set_paused(false);
        }
        let sel_rects: Vec<(i32, RectF)> = rects.into_iter().map(|r| (page, r)).collect();
        {
            let mut st = self.st.borrow_mut();
            st.generation += 1;
            st.active = true;
            st.paused = false;
            st.selection_only = true;
            st.selection_rects = sel_rects.clone();
            st.use_offline = offline_only;
            st.engine_label = if offline_only { available_offline().map(|b| b.display_label()) } else { None };
            st.chunks = chunks;
            st.next_page = page + 1;
            st.cur = 0;
            st.feed = 0;
            st.buffering = true;
        }
        self.view.borrow().set_tts(sel_rects);
        self.status(Status::Buffering);
        self.pump();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(30), move || match weak.upgrade() {
            Some(t) => {
                t.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        self.st.borrow_mut().poll = Some(id);
    }

    fn start_from(self: &Rc<Self>, page: i32, start: usize, offline_only: bool) {
        self.stop();
        // One output stream for the whole session (reused across sessions).
        if self.player.borrow().is_none() {
            match Player::new() {
                Ok(p) => *self.player.borrow_mut() = Some(p),
                Err(e) => {
                    self.status(Status::Error(e));
                    return;
                }
            }
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.resume_device();
            p.set_paused(false);
        }
        let Some(pt) = self.page_text(page) else { return };
        let mask = self.margin_mask(page);
        {
            let mut st = self.st.borrow_mut();
            st.generation += 1;
            st.active = true;
            st.paused = false;
            st.use_offline = offline_only;
            st.engine_label = if offline_only { available_offline().map(|b| b.display_label()) } else { None };
            st.chunks = chunk_page(&pt, page, start, true, mask.as_deref().map(|m| m.as_slice()));
            st.next_page = page + 1;
            st.cur = 0;
            st.feed = 0;
            st.buffering = true;
        }
        self.status(Status::Buffering);
        self.ensure_chunks();
        self.pump();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(30), move || match weak.upgrade() {
            Some(t) => {
                t.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        self.st.borrow_mut().poll = Some(id);
    }

    pub fn toggle_pause(self: &Rc<Self>) {
        let (paused, page, engine) = {
            let mut st = self.st.borrow_mut();
            if !st.active {
                return;
            }
            st.paused = !st.paused;
            if !st.paused {
                st.edge_down = false;
            }
            (st.paused, st.chunks.get(st.cur).map(|c| c.page).unwrap_or(0), st.engine_label)
        };
        if let Some(p) = self.player.borrow().as_ref() {
            p.set_paused(paused);
        }
        self.status(if paused { Status::Paused } else { Status::Playing(page, engine) });
        if !paused {
            self.pump(); // retry anything that failed while the network was down
        }
    }

    pub fn stop(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.generation += 1;
            st.active = false;
            st.paused = false;
            st.buffering = false;
            st.chunks.clear();
            st.audio.clear();
            st.inflight.clear();
            st.failures.clear();
            st.skipped.clear();
            st.last_cue = None;
            st.shown_chunk = None;
            st.selection_only = false;
            st.selection_rects.clear();
            st.use_offline = false;
            st.edge_down = false;
            st.engine_label = None;
            if let Some(id) = st.poll.take() {
                id.remove();
            }
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.suspend();
        }
        self.view.borrow().set_tts(vec![]);
        self.status(Status::Idle);
    }

    /// Jump to the previous / next chunk.
    pub fn skip(self: &Rc<Self>, delta: i64) {
        {
            let mut st = self.st.borrow_mut();
            if !st.active {
                return;
            }
            st.cur = (st.cur as i64 + delta).max(0) as usize;
            st.feed = st.cur;
            st.edge_down = false;
            st.buffering = true;
            st.shown_chunk = None;
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.clear();
        }
        self.ensure_chunks();
        self.pump();
    }

    fn restart_current(self: &Rc<Self>) {
        {
            let mut st = self.st.borrow_mut();
            if !st.active {
                return;
            }
            st.generation += 1;
            st.audio.clear();
            st.inflight.clear();
            st.feed = st.cur;
            st.edge_down = false;
            st.buffering = true;
            st.shown_chunk = None;
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.clear();
        }
        self.status(Status::Buffering);
        self.pump();
    }

    fn ensure_chunks(&self) {
        if self.st.borrow().selection_only {
            return;
        }
        loop {
            let (need, next, n) = {
                let st = self.st.borrow();
                let n = st.doc.as_ref().map(|d| d.n_pages()).unwrap_or(0);
                (st.chunks.len() < st.cur + PREFETCH + 1, st.next_page, n)
            };
            if !need || next >= n {
                return;
            }
            let pt = self.page_text(next);
            let mask = self.margin_mask(next);
            let mut st = self.st.borrow_mut();
            if let Some(pt) = pt {
                let c = chunk_page(&pt, next, 0, false, mask.as_deref().map(|m| m.as_slice()));
                st.chunks.extend(c);
            }
            st.next_page += 1;
        }
    }

    /// Start synthesis/decoding for upcoming chunks and feed the audio stream.
    fn pump(self: &Rc<Self>) {
        let out_rate = self.out_rate();
        {
            let mut st = self.st.borrow_mut();
            if !st.active || st.edge_down {
                return;
            }
            let end = (st.cur + PREFETCH).min(st.chunks.len());
            let (voice, rate, generation, use_offline) = (st.voice.clone(), st.rate, st.generation, st.use_offline);
            for i in st.cur..end {
                if st.audio.contains_key(&i) || st.inflight.contains(&i) || st.skipped.contains(&i) {
                    continue;
                }
                if st.inflight.len() >= MAX_PARALLEL {
                    break;
                }
                st.inflight.insert(i);
                let text = st.chunks[i].text.clone();
                let (mp3, srt) = cache_paths(&voice, rate, &text);
                let tx = self.tx.clone();
                let voice = voice.clone();
                std::thread::spawn(move || {
                    let run_offline = || -> Result<(Arc<Pcm>, String, Option<&'static str>), String> {
                        let backend = available_offline().ok_or("No offline TTS engine available")?;
                        let wav = offline_cache_path(backend.tag(), &backend.voice_id(), rate, &text);
                        synth_offline(&backend, rate, &text, &wav)?;
                        let pcm = audio::load_clip(&wav, out_rate)?;
                        Ok((Arc::new(pcm), String::new(), Some(backend.display_label())))
                    };
                    let r = if use_offline {
                        run_offline()
                    } else {
                        // Edge only: never switch to the offline voice behind the
                        // user's back (it is used only when edge-tts is missing).
                        synth(&voice, rate, &text, &mp3, &srt).and_then(|_| {
                            let pcm = audio::load_clip(&mp3, out_rate)?;
                            let subs = std::fs::read_to_string(&srt).unwrap_or_default();
                            Ok((Arc::new(pcm), subs, None))
                        })
                    };
                    let _ = tx.send_blocking((generation, i, r));
                });
            }
        }
        self.feed();
    }

    /// Keep QUEUE_AHEAD clips queued in the audio stream.
    fn feed(&self) {
        let player = self.player.borrow();
        let Some(p) = player.as_ref() else { return };
        let mut st = self.st.borrow_mut();
        while st.feed < st.chunks.len() && st.feed <= st.cur + QUEUE_AHEAD {
            let i = st.feed;
            if st.skipped.contains(&i) {
                st.feed += 1;
                continue;
            }
            let Some(a) = st.audio.get(&i).cloned() else { break };
            let gap = if st.chunks[i].para_end { PARAGRAPH_GAP_MS } else { SENTENCE_GAP_MS };
            p.push(i, a.pcm.clone(), gap);
            dbg(|| format!("queued #{i} p{} gap={gap}ms {:?}", st.chunks[i].page + 1, st.chunks[i].text.chars().take(70).collect::<String>()));
            st.feed += 1;
        }
    }

    fn on_synth(self: &Rc<Self>, generation: u64, idx: usize, res: Result<(Arc<Pcm>, String, Option<&'static str>), String>) {
        let out_rate = self.out_rate();
        let mut err = None;
        let mut net_err = None;
        {
            let mut st = self.st.borrow_mut();
            if generation != st.generation {
                return;
            }
            st.inflight.remove(&idx);
            dbg(|| format!("ready #{idx} ok={} {:?}", res.is_ok(), res.as_ref().err()));
            match res {
                Ok((pcm, subs, _engine_label)) => {
                    if let Some(ch) = st.chunks.get(idx) {
                        let cues = if !subs.is_empty() {
                            let raw = parse_srt(&subs);
                            let cues = map_cues(ch, &raw);
                            dbg(|| format!("cues #{idx}: {}/{} mapped", cues.len(), raw.len()));
                            cues
                        } else {
                            let dur = pcm.samples.len() as f64 / out_rate.max(1) as f64;
                            synthesize_cues(ch, dur)
                        };
                        st.audio.insert(idx, Rc::new(Audio { pcm, cues }));
                    }
                }
                Err(e) if e == NO_AUDIO && !st.chunks.get(idx).is_some_and(|c| speakable(&c.text)) => {
                    st.skipped.insert(idx); // nothing speakable: skip silently
                }
                Err(e) if st.use_offline => {
                    let n = st.failures.entry(idx).or_insert(0);
                    *n += 1;
                    if *n >= 2 {
                        err = Some(e);
                        st.skipped.insert(idx);
                    }
                }
                Err(e) => {
                    // Edge failed even after retries (network down?). Pause at
                    // this sentence instead of skipping text or changing voice;
                    // pressing play retries it.
                    dbg(|| format!("edge-tts gave up on #{idx}: {e}"));
                    if !st.edge_down {
                        st.edge_down = true;
                        st.paused = true;
                        net_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = err {
            self.status(Status::Error(e));
        }
        if let Some(e) = net_err {
            if let Some(p) = self.player.borrow().as_ref() {
                p.set_paused(true);
            }
            // The raw edge-tts error is in the PDFV_DEBUG log; keep the UI short.
            let why = if e.contains("timed out") {
                "Edge TTS timed out".to_string()
            } else if e == NO_AUDIO {
                let voice = self.st.borrow().voice.clone();
                match voice.strip_suffix("MultilingualNeural") {
                    Some(base) => format!("The {voice} voice isn't responding (try {base}Neural)"),
                    None => format!("The {voice} voice isn't responding (try another voice)"),
                }
            } else {
                "Can't reach Edge TTS".to_string()
            };
            self.status(Status::Error(format!("{why} — press play to retry")));
            return;
        }
        self.ensure_chunks();
        self.pump();
    }

    /// Runs every 30 ms while reading: tracks what is audible, updates the
    /// highlight, keeps the stream fed and detects the end.
    fn tick(self: &Rc<Self>) {
        let state = match self.player.borrow().as_ref() {
            Some(p) => p.state(),
            None => return,
        };
        let mut status = None;
        let mut pos_update: Option<(i32, usize)> = None;
        let mut show: Option<(i32, Vec<RectF>, Vec<RectF>)> = None;
        let mut finished = false;
        {
            let mut st = self.st.borrow_mut();
            if !st.active {
                return;
            }
            match state.current {
                Some((id, t, _in_gap)) => {
                    if id != st.cur || st.buffering {
                        st.cur = id;
                        st.buffering = false;
                        st.last_cue = None;
                        if let Some(ch) = st.chunks.get(id) {
                            if !st.selection_only {
                                pos_update = Some((ch.page, ch.map.first().copied().unwrap_or(0)));
                            }
                            if !st.paused {
                                status = Some(Status::Playing(ch.page, st.engine_label));
                            }
                        }
                    }
                    // Highlight the word being spoken inside its sentence. Edge
                    // gives word timings; between words the last one stays lit.
                    if !st.selection_only
                        && let (Some(a), Some(ch)) = (st.audio.get(&id).cloned(), st.chunks.get(id))
                    {
                        let page = ch.page;
                        let cue = a.cues.iter().position(|c| t >= c.start && t < c.end);
                        let key = (id, cue.map(|c| c + 1).unwrap_or(0));
                        if st.last_cue != Some(key) && (cue.is_some() || st.shown_chunk != Some(id)) {
                            let word = cue.map(|c| a.cues[c].range);
                            let sent = sentence_around(&ch.text, word.unwrap_or((0, 0)));
                            if let Some(pt) = st.pages.get(&page).cloned() {
                                let srs = rects_for(ch, &pt, sent.0, sent.1);
                                let wrs = word.map(|(s, e)| rects_for(ch, &pt, s, e)).unwrap_or_default();
                                show = Some((page, srs, wrs));
                            }
                            st.last_cue = Some(key);
                            st.shown_chunk = Some(id);
                        }
                    }
                }
                None => {
                    // Queue ran dry: either buffering or finished.
                    let next = st.feed;
                    let more_pages = !st.selection_only && st.doc.as_ref().is_some_and(|d| st.next_page < d.n_pages());
                    if next >= st.chunks.len() && !more_pages && st.inflight.is_empty() {
                        finished = true;
                    } else if !st.buffering && !st.paused {
                        st.buffering = true;
                        st.cur = next;
                        dbg(|| "buffering".into());
                        status = Some(Status::Buffering);
                    }
                }
            }
        }
        if finished {
            self.stop();
            return;
        }
        if let Some((page, ch)) = pos_update {
            self.emit_position(page, ch);
        }
        if let Some(s) = status {
            self.status(s);
        }
        if let Some((page, sent, word)) = show.filter(|(_, s, w)| !s.is_empty() || !w.is_empty()) {
            self.show(page, sent, word);
        }
        self.ensure_chunks();
        self.pump();
    }

    fn show(&self, page: i32, sentence: Vec<RectF>, word: Vec<RectF>) {
        let follow = self.st.borrow().follow;
        let view = self.view.borrow().clone();
        // Follow the word (falls back to the sentence before the first word).
        let target = if word.is_empty() { &sentence } else { &word };
        if let Some(r) = target.iter().copied().reduce(|a, b| a.union(&b)).filter(|_| follow) {
            view.ensure_visible(page, r);
        }
        let tag = |v: Vec<RectF>| v.into_iter().map(|r| (page, r)).collect();
        view.set_tts_word(tag(sentence), tag(word));
    }
}

/// Tracking probe on a real PDF (needs network + edge-tts):
/// `PDFV_TRACK_PDF=file.pdf cargo test --release track_probe -- --ignored --nocapture`
#[cfg(test)]
mod track_probe {
    use super::*;

    #[test]
    #[ignore]
    fn track_probe() {
        let Some(path) = std::env::var_os("PDFV_TRACK_PDF") else { return };
        let pages: i32 = std::env::var("PDFV_TRACK_PAGES").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
        let uri = glib::filename_to_uri(std::path::Path::new(&path), None).unwrap();
        let doc = poppler::Document::from_file(&uri, None).unwrap();
        for page in 0..pages.min(doc.n_pages()) {
            let pg = doc.page(page).unwrap();
            let chars: Vec<char> = pg.text().map(|t| t.chars().collect()).unwrap_or_default();
            let rects = pdf::text_layout(&pg);
            println!("== page {} chars={} rects={}", page + 1, chars.len(), rects.len());
            let pt = PageText { chars, rects, height: pg.size().1 };
            let chunks = chunk_page(&pt, page, 0, page == 0, None);
            let mut last_y = 0.0f64;
            for (i, ch) in chunks.iter().enumerate() {
                let voice = std::env::var("PDFV_TRACK_VOICE").unwrap_or("en-US-AndrewMultilingualNeural".into());
                let (mp3, srt) = cache_paths(&voice, 40, &ch.text);
                if let Err(e) = synth(&voice, 40, &ch.text, &mp3, &srt) {
                    println!("  #{i} synth error {e}");
                    continue;
                }
                if let Err(e) = audio::load_clip(&mp3, 48000) {
                    println!("  #{i} DECODE ERROR {e} ({} bytes) {:?}", std::fs::metadata(&mp3).map(|m| m.len()).unwrap_or(0), mp3);
                }
                let raw = parse_srt(&std::fs::read_to_string(&srt).unwrap_or_default());
                let cues = map_cues(ch, &raw);
                let flag = if cues.len() < raw.len() { "  <-- UNMAPPED" } else { "" };
                println!("  #{i} cues {}/{}{flag}  text={:?}", cues.len(), raw.len(), ch.text.chars().take(90).collect::<String>());
                if cues.len() < raw.len() {
                    for (_, _, t) in &raw {
                        println!("      srt {t:?}");
                    }
                }
                for c in &cues {
                    let rs = rects_for(ch, &pt, c.range.0, c.range.1);
                    let (y0, y1) = rs.iter().fold((f64::MAX, f64::MIN), |a, r| (a.0.min(r.y1), a.1.max(r.y2)));
                    let spoken: String = ch.text.chars().skip(c.range.0).take(c.range.1 - c.range.0).collect();
                    let tall = if y0 < last_y - 30.0 {
                        "  <-- JUMP UP"
                    } else if y0 > last_y + 150.0 {
                        "  <-- JUMP DOWN"
                    } else if y1 - y0 > 80.0 {
                        "  <-- TALL"
                    } else {
                        ""
                    };
                    last_y = y0;
                    println!("      cue {:5.2}-{:5.2}s y {:4.0}-{:4.0} boxes={}{tall} {:?}", c.start, c.end, y0, y1, rs.len(), spoken.chars().take(60).collect::<String>());
                }
            }
        }
    }
}
