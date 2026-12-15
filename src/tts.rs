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

use crate::audio::{self, Pcm, Player};
use crate::pdf::{self, RectF};
use crate::view::PdfView;
use gtk::glib;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PREFETCH: usize = 4;
const MAX_PARALLEL: usize = 3;
const FIRST_CHUNK: usize = 90;
const CHUNK: usize = 260;
const MAX_CHUNK: usize = 420;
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
    "en-US-AndrewMultilingualNeural",
    "en-US-AvaMultilingualNeural",
    "en-US-EmmaMultilingualNeural",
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
    Playing(i32),
    Paused,
    Error(String),
}

struct PageText {
    chars: Vec<char>,
    rects: Vec<RectF>,
    height: f64,
}

struct Chunk {
    page: i32,
    text: String,
    /// chunk char index → page char index
    map: Vec<usize>,
    /// Chunk ends a paragraph / heading → longer pause after it.
    para_end: bool,
}

struct Cue {
    start: f64,
    end: f64,
    range: (usize, usize),
}

struct Audio {
    pcm: Arc<Pcm>,
    cues: Vec<Cue>,
}

/// Worker result: decoded clip + raw subtitle text.
type SynthResult = (u64, usize, Result<(Arc<Pcm>, String), String>);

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
}

pub struct Tts {
    view: PdfView,
    st: RefCell<St>,
    player: RefCell<Option<Player>>,
    tx: async_channel::Sender<SynthResult>,
    on_status: RefCell<Option<Rc<dyn Fn(Status)>>>,
}

impl Tts {
    pub fn new(view: &PdfView, voice: String, rate: i32, follow: bool, skip_margins: bool) -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded::<SynthResult>();
        let this = Rc::new(Self {
            view: view.clone(),
            st: RefCell::new(St { voice, rate, follow, skip_margins, ..Default::default() }),
            player: RefCell::new(None),
            tx,
            on_status: RefCell::new(None),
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
    fn status(&self, s: Status) {
        let cb = self.on_status.borrow().clone();
        if let Some(cb) = cb {
            cb(s);
        }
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
            self.start_from(page, ch);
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
                near.extend(margin_lines(&qt).into_iter().map(|l| l.2).filter(|s| s.len() >= 3));
            }
        }
        let mut mask = vec![false; pt.chars.len()];
        for (a, b, sig, text) in margin_lines(&pt).into_iter().map(|(a, b, sig)| {
            let text: String = pt.chars[a..b].iter().collect();
            (a, b, sig, text)
        }) {
            if is_page_number(&text) || (sig.len() >= 3 && near.contains(&sig)) {
                dbg(|| format!("p{} skip margin line {:?}", page + 1, text.trim()));
                mask[a..b].iter_mut().for_each(|m| *m = true);
            }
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

    /// Start reading at a point on a page (PDF points, top-left origin).
    pub fn start_at(self: &Rc<Self>, page: i32, x: f64, y: f64) {
        if edge_tts_bin().is_none() {
            self.status(Status::Error("edge-tts not found — install it with: pip install edge-tts".into()));
            return;
        }
        let Some(pt) = self.page_text(page) else { return };
        let start = nearest_char(&pt, x, y);
        self.start_from(page, start);
    }

    fn start_from(self: &Rc<Self>, page: i32, start: usize) {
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

    pub fn toggle_pause(&self) {
        let (paused, page) = {
            let mut st = self.st.borrow_mut();
            if !st.active {
                return;
            }
            st.paused = !st.paused;
            (st.paused, st.chunks.get(st.cur).map(|c| c.page).unwrap_or(0))
        };
        if let Some(p) = self.player.borrow().as_ref() {
            p.set_paused(paused);
        }
        self.status(if paused { Status::Paused } else { Status::Playing(page) });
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
            if let Some(id) = st.poll.take() {
                id.remove();
            }
        }
        if let Some(p) = self.player.borrow().as_ref() {
            p.suspend();
        }
        self.view.set_tts(vec![]);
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
            if !st.active {
                return;
            }
            let end = (st.cur + PREFETCH).min(st.chunks.len());
            let (voice, rate, generation) = (st.voice.clone(), st.rate, st.generation);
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
                    let r = synth(&voice, rate, &text, &mp3, &srt).and_then(|_| {
                        let pcm = audio::load_clip(&mp3, out_rate)?;
                        let subs = std::fs::read_to_string(&srt).unwrap_or_default();
                        Ok((Arc::new(pcm), subs))
                    });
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

    fn on_synth(self: &Rc<Self>, generation: u64, idx: usize, res: Result<(Arc<Pcm>, String), String>) {
        let mut err = None;
        {
            let mut st = self.st.borrow_mut();
            if generation != st.generation {
                return;
            }
            st.inflight.remove(&idx);
            dbg(|| format!("ready #{idx} ok={}", res.is_ok()));
            match res {
                Ok((pcm, subs)) => {
                    if let Some(ch) = st.chunks.get(idx) {
                        let cues = map_cues(ch, &parse_srt(&subs));
                        st.audio.insert(idx, Rc::new(Audio { pcm, cues }));
                    }
                }
                Err(e) => {
                    let n = st.failures.entry(idx).or_insert(0);
                    *n += 1;
                    if *n >= 2 {
                        err = Some(e);
                        st.skipped.insert(idx); // give up on this chunk, keep reading
                    }
                }
            }
        }
        if let Some(e) = err {
            self.status(Status::Error(e));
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
        let mut show: Option<(i32, Vec<RectF>)> = None;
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
                        if !st.paused {
                            status = Some(Status::Playing(st.chunks.get(id).map(|c| c.page).unwrap_or(0)));
                        }
                    }
                    // Highlight the sentence being spoken (or the whole chunk).
                    if let (Some(a), Some(ch)) = (st.audio.get(&id).cloned(), st.chunks.get(id)) {
                        let page = ch.page;
                        let cue = a.cues.iter().position(|c| t >= c.start && t < c.end);
                        let key = (id, cue.map(|c| c + 1).unwrap_or(0));
                        if st.last_cue != Some(key) && (cue.is_some() || st.shown_chunk != Some(id)) {
                            let (s, e) = cue.map(|c| a.cues[c].range).unwrap_or((0, ch.map.len()));
                            if let Some(pt) = st.pages.get(&page).cloned() {
                                show = Some((page, rects_for(ch, &pt, s, e)));
                            }
                            st.last_cue = Some(key);
                            st.shown_chunk = Some(id);
                        }
                    }
                }
                None => {
                    // Queue ran dry: either buffering or finished.
                    let next = st.feed;
                    let more_pages = st.doc.as_ref().is_some_and(|d| st.next_page < d.n_pages());
                    if next >= st.chunks.len() && !more_pages && st.inflight.is_empty() {
                        finished = true;
                    } else if !st.buffering {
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
        if let Some(s) = status {
            self.status(s);
        }
        if let Some((page, rects)) = show {
            if !rects.is_empty() {
                self.show(page, rects);
            }
        }
        self.ensure_chunks();
        self.pump();
    }

    fn show(&self, page: i32, rects: Vec<RectF>) {
        let follow = self.st.borrow().follow;
        if follow {
            if let Some(first) = rects.iter().copied().reduce(|a, b| a.union(&b)) {
                self.view.ensure_visible(page, first);
            }
        }
        self.view.set_tts(rects.into_iter().map(|r| (page, r)).collect());
    }
}

// ------------------------------------------------------------------ text

fn nearest_char(pt: &PageText, x: f64, y: f64) -> usize {
    let n = pt.rects.len().min(pt.chars.len());
    let mut i = (0..n)
        .find(|&i| {
            let r = pt.rects[i];
            r.y2 > y && (r.y1 > y + 2.0 || r.x2 > x)
        })
        .unwrap_or(0);
    while i > 0 && !pt.chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

fn chunk_page(pt: &PageText, page: i32, start: usize, first: bool, skip: Option<&[bool]>) -> Vec<Chunk> {
    let chars = &pt.chars;
    let has_rects = pt.rects.len() == chars.len();
    // Right edge of the text block: lines ending well before it are the last
    // line of a paragraph or a heading.
    let right = if has_rects {
        let mut xs: Vec<f64> = (0..chars.len()).filter(|&i| chars[i] == '\n' && i > 0).map(|i| pt.rects[i - 1].x2).collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        xs.get(xs.len() * 9 / 10).copied().unwrap_or(0.0)
    } else {
        0.0
    };

    // 1. Clean text, keeping a map back to page char indices, and record hard
    //    breaks (paragraph ends / headings) as positions in the cleaned text.
    let mut cv: Vec<char> = Vec::with_capacity(chars.len());
    let mut map: Vec<usize> = Vec::with_capacity(chars.len());
    let mut hard: std::collections::HashSet<usize> = Default::default();
    let mut space = true;
    for i in start..chars.len() {
        let c = chars[i];
        if skip.is_some_and(|m| m.get(i) == Some(&true)) {
            // Header/footer text: drop it, keep words around it separated.
            if !space {
                cv.push(' ');
                map.push(i);
                space = true;
            }
            continue;
        }
        if c.is_whitespace() {
            if c == '\n' && !cv.is_empty() {
                let next = chars[i + 1..].iter().copied().find(|c| !c.is_whitespace());
                // "exam-\nple" → "example"
                if cv.last() == Some(&'-')
                    && cv.len() >= 2
                    && cv[cv.len() - 2].is_alphabetic()
                    && next.is_some_and(|n| n.is_lowercase())
                {
                    cv.pop();
                    map.pop();
                    continue;
                }
                let short_line = has_rects && i > 0 && pt.rects[i - 1].x2 < right - 30.0;
                let starts_new = next.is_none_or(|n| n.is_uppercase() || n.is_numeric() || "•–-*([\"“".contains(n));
                if short_line && starts_new {
                    let end = if space { cv.len().saturating_sub(1) } else { cv.len() };
                    hard.insert(end);
                }
            }
            if !space {
                cv.push(' ');
                map.push(i);
                space = true;
            }
        } else if !c.is_control() && c != '\u{fffd}' {
            cv.push(c);
            map.push(i);
            space = false;
        }
    }
    // 2. Boundaries: sentence ends (soft) and paragraph/heading ends (hard).
    let mut ends: Vec<(usize, bool)> = vec![];
    for k in 0..cv.len() {
        if hard.contains(&(k + 1)) {
            ends.push((k + 1, true));
            continue;
        }
        if matches!(cv[k], '.' | '!' | '?' | '。' | '؟') && (k + 1 == cv.len() || cv[k + 1] == ' ') {
            let next = cv.get(k + 2).copied().unwrap_or('A');
            let prev_short = k >= 2 && cv[k - 2] == ' ' || k == 1; // "e.g." / initials
            if !next.is_lowercase() && !(cv[k] == '.' && prev_short) {
                ends.push((k + 1, false));
            }
        }
    }
    // End of page: a paragraph end only if the text ends a sentence there.
    ends.push((cv.len(), cv.iter().rev().find(|c| **c != ' ').is_some_and(|c| ".!?:。".contains(*c))));
    // 3. Group sentences into chunks; always break at paragraph ends.
    let mut out = vec![];
    let mut s = 0;
    let mut target = if first { FIRST_CHUNK } else { CHUNK };
    let push = |a: usize, b: usize, para: bool, out: &mut Vec<Chunk>| {
        let mut a = a;
        while a < b && cv[a] == ' ' {
            a += 1;
        }
        if a >= b || !cv[a..b].iter().any(|c| c.is_alphanumeric()) {
            return;
        }
        out.push(Chunk {
            page,
            text: cv[a..b].iter().collect::<String>().trim_end().to_string(),
            map: map[a..b].to_vec(),
            para_end: para,
        });
    };
    for &(e, para) in &ends {
        if e <= s || (e - s < target && !para && e != cv.len()) {
            continue;
        }
        let mut a = s;
        while e - a > MAX_CHUNK {
            let lim = a + MAX_CHUNK;
            let cut = (a + CHUNK / 2..lim)
                .rev()
                .find(|&k| cv[k] == ',' || cv[k] == ';')
                .map(|k| k + 1)
                .or_else(|| (a + CHUNK / 2..lim).rev().find(|&k| cv[k] == ' '))
                .unwrap_or(lim);
            push(a, cut, false, &mut out);
            a = cut;
        }
        push(a, e, para, &mut out);
        s = e;
        target = CHUNK;
    }
    out
}

/// Text lines lying in the top/bottom 10% of the page:
/// (char start, char end, signature). The signature ignores digits, case and
/// punctuation so "Page 547" and "Page 548" compare equal.
fn margin_lines(pt: &PageText) -> Vec<(usize, usize, String)> {
    if pt.rects.len() != pt.chars.len() || pt.height <= 0.0 {
        return vec![];
    }
    let (top, bottom) = (pt.height * 0.10, pt.height * 0.90);
    let mut out = vec![];
    let mut a = 0;
    for b in 0..=pt.chars.len() {
        if b < pt.chars.len() && pt.chars[b] != '\n' {
            continue;
        }
        let ink: Vec<usize> = (a..b).filter(|&i| !pt.chars[i].is_whitespace()).collect();
        if let (Some(&f), Some(&l)) = (ink.first(), ink.last()) {
            let y1 = ink.iter().map(|&i| pt.rects[i].y1).fold(f64::MAX, f64::min);
            let y2 = ink.iter().map(|&i| pt.rects[i].y2).fold(f64::MIN, f64::max);
            if y2 <= top || y1 >= bottom {
                let sig: String = pt.chars[f..=l].iter().filter(|c| c.is_alphabetic()).flat_map(|c| c.to_lowercase()).collect();
                out.push((a, b, sig));
            }
        }
        a = b + 1;
    }
    out
}

/// "12", "iv", "Page 3", "Page 3 of 9", "3 / 9", "- 7 -".
fn is_page_number(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| c == '-' || c == '–' || c == '—' || c.is_whitespace()).to_lowercase();
    let t = t.strip_prefix("page").map(str::trim).unwrap_or(&t);
    if t.is_empty() || t.len() > 16 {
        return false;
    }
    let roman = |w: &str| !w.is_empty() && w.chars().all(|c| "ivxlcdm".contains(c));
    let words: Vec<&str> = t.split(|c: char| c.is_whitespace() || c == '/').filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        [a] => a.chars().all(|c| c.is_ascii_digit()) || roman(a),
        [a, b] => a.chars().all(|c| c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()),
        [a, "of", b] => a.chars().all(|c| c.is_ascii_digit()) && b.chars().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}

/// Merge per-character boxes of a chunk range into line boxes.
fn rects_for(ch: &Chunk, pt: &PageText, a: usize, b: usize) -> Vec<RectF> {
    let mut out: Vec<RectF> = vec![];
    for k in a..b.min(ch.map.len()) {
        let pi = ch.map[k];
        if pt.chars.get(pi).is_none_or(|c| c.is_whitespace()) {
            continue;
        }
        let Some(r) = pt.rects.get(pi).copied() else { continue };
        if let Some(l) = out.last_mut() {
            let same_line = (l.y1 - r.y1).abs() < 3.0 && (l.y2 - r.y2).abs() < 4.0;
            if same_line && r.x1 >= l.x1 - 1.0 && r.x1 - l.x2 < 25.0 {
                *l = l.union(&r);
                continue;
            }
        }
        out.push(r);
    }
    out
}

// ------------------------------------------------------------------ synthesis

pub fn edge_tts_bin() -> Option<&'static PathBuf> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("PDFV_EDGE_TTS") {
            return Some(PathBuf::from(p));
        }
        if let Some(path) = std::env::var_os("PATH") {
            for d in std::env::split_paths(&path) {
                let p = d.join("edge-tts");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        let home = glib::home_dir();
        ["anaconda3/bin", "miniconda3/bin", "miniforge3/bin", ".local/bin", ".venv/bin"]
            .iter()
            .map(|d| home.join(d).join("edge-tts"))
            .find(|p| p.is_file())
    })
    .as_ref()
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("pdfv").join("tts")
}

fn cache_paths(voice: &str, rate: i32, text: &str) -> (PathBuf, PathBuf) {
    let key = format!("{voice}|{rate}|{text}");
    let name = format!("{:08x}{:04x}", crc32fast::hash(key.as_bytes()), text.len() & 0xffff);
    let d = cache_dir();
    (d.join(format!("{name}.mp3")), d.join(format!("{name}.srt")))
}

fn synth(voice: &str, rate: i32, text: &str, mp3: &Path, srt: &Path) -> Result<(), String> {
    if mp3.exists() {
        return Ok(()); // CRC cache hit
    }
    synth_edge(voice, rate, text, mp3, srt)
}

fn synth_edge(voice: &str, rate: i32, text: &str, mp3: &Path, srt: &Path) -> Result<(), String> {
    let bin = edge_tts_bin().ok_or("edge-tts not found")?;
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let tmp_mp3 = mp3.with_extension("mp3.part");
    let tmp_srt = srt.with_extension("srt.part");
    let mut child = Command::new(bin)
        .arg(format!("--voice={voice}"))
        .arg(format!("--rate={rate:+}%"))
        .arg(format!("--text={text}"))
        .arg("--write-media")
        .arg(&tmp_mp3)
        .arg("--write-subtitles")
        .arg(&tmp_srt)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run edge-tts: {e}"))?;
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if t0.elapsed() > Duration::from_secs(40) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Edge TTS timed out (network?)".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let ok = status.success() && tmp_mp3.metadata().map(|m| m.len() > 0).unwrap_or(false);
    if !ok {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        let _ = std::fs::remove_file(&tmp_mp3);
        let _ = std::fs::remove_file(&tmp_srt);
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error").to_string();
        return Err(format!("Edge TTS failed: {line}"));
    }
    let _ = std::fs::rename(&tmp_srt, srt);
    std::fs::rename(&tmp_mp3, mp3).map_err(|e| e.to_string())
}

fn parse_time(s: &str) -> Option<i64> {
    // 00:00:01,200
    let s = s.trim().replace(',', ".");
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    Some(((h * 3600.0 + m * 60.0 + sec) * 1e6) as i64)
}

fn parse_srt(s: &str) -> Vec<(i64, i64, String)> {
    let mut out = vec![];
    for block in s.replace("\r\n", "\n").split("\n\n") {
        let mut lines = block.lines().filter(|l| !l.trim().is_empty());
        let Some(mut l) = lines.next() else { continue };
        if !l.contains("-->") {
            match lines.next() {
                Some(n) => l = n,
                None => continue,
            }
        }
        let Some((a, b)) = l.split_once("-->") else { continue };
        let (Some(a), Some(b)) = (parse_time(a), parse_time(b)) else { continue };
        out.push((a, b, lines.collect::<Vec<_>>().join(" ")));
    }
    out
}

/// Map spoken subtitle cues back to chunk character ranges (alnum matching).
fn map_cues(ch: &Chunk, cues: &[(i64, i64, String)]) -> Vec<Cue> {
    let tchars: Vec<char> = ch.text.chars().collect();
    let alnum: Vec<(char, usize)> = tchars
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_alphanumeric())
        .flat_map(|(i, c)| c.to_lowercase().map(move |l| (l, i)))
        .collect();
    let mut out = vec![];
    let mut cursor = 0;
    for (a, b, text) in cues {
        let q: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
        if q.is_empty() || q.len() > alnum.len() {
            continue;
        }
        let found = (cursor..=alnum.len() - q.len()).find(|&s| q.iter().enumerate().all(|(k, c)| alnum[s + k].0 == *c));
        if let Some(s) = found {
            let e = s + q.len() - 1;
            out.push(Cue { start: *a as f64 / 1e6, end: *b as f64 / 1e6, range: (alnum[s].1, alnum[e].1 + 1) });
            cursor = e + 1;
        }
    }
    out
}

/// Keep the TTS cache bounded (called at startup, off the UI thread).
pub fn prune_cache() {
    std::thread::spawn(|| {
        let Ok(rd) = std::fs::read_dir(cache_dir()) else { return };
        let rd: Vec<_> = rd
            .flatten()
            .filter(|e| {
                // Leftovers from older versions.
                let stale = e.path().extension().is_some_and(|x| x == "trim" || x == "part");
                if stale {
                    let _ = std::fs::remove_file(e.path());
                }
                !stale
            })
            .collect();
        let mut files: Vec<_> = rd
            .into_iter()
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((m.modified().ok()?, m.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort();
        for (_, len, p) in files {
            if total < 300 << 20 {
                break;
            }
            let _ = std::fs::remove_file(p);
            total -= len;
        }
    });
}
