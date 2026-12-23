//! Find in document: background search (plain or regex), hit list, snippets and navigation.

use super::*;
use std::time::Instant;

/// A match: page, box and context snippet.
type Found = (i32, RectF, String);

/// How often the search thread hands new matches to the UI.
const BATCH_EVERY: Duration = Duration::from_millis(60);

impl Window {
    // ------------------------------------------------------------ search

    pub(super) fn clear_search(&self) {
        self.clear_search_for(self.active_tab_id());
    }

    pub(super) fn clear_search_for(&self, tab_id: u64) {
        let (view, is_active) = {
            let mut st = self.st.borrow_mut();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            if let Some(c) = tab.search.cancel.take() {
                c.store(true, Ordering::Relaxed);
            }
            let s = &mut tab.search;
            s.generation += 1;
            s.hits = Hits::default();
            s.rows = Default::default();
            s.cur = None;
            s.done = false;
            s.error = None;
            (tab.view.clone(), is_active)
        };
        view.set_hits(Hits::default(), None);
        if is_active {
            self.show_results();
        }
    }

    pub(super) fn start_search(self: &Rc<Self>) {
        if self.st.borrow().suppress_search {
            return;
        }
        let tab_id = self.active_tab_id();
        let query = self.search_entry.text().to_string();
        let case = self.case_btn.is_active();
        let word = self.word_btn.is_active();
        let regex = self.regex_btn.is_active();
        // Switching tabs restores the entry's text, which is reported here a
        // moment later: keep the tab's results and current match.
        let same = self.st.borrow().active().is_some_and(|t| {
            let s = &t.search;
            s.cancel.is_some() && s.query == query && (s.case, s.word, s.regex) == (case, word, regex)
        });
        if same {
            return;
        }
        self.clear_search_for(tab_id);
        let (local, password, start_page) = {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.search.query = query.clone();
            tab.search.case = case;
            tab.search.word = word;
            tab.search.regex = regex;
            (tab.local.clone(), tab.password.clone(), tab.view.current_page())
        };
        let Some(local) = local else { return };
        if query.trim().is_empty() {
            return;
        }
        let compiled_re = if regex {
            match results::compile_regex(&query, case, word) {
                Ok(re) => Some(re),
                Err(err) => {
                    if let Some(tab) = self.st.borrow_mut().tab_mut(tab_id) {
                        tab.search.error = Some(err);
                        tab.search.done = true;
                    }
                    self.show_results();
                    return;
                }
            }
        } else {
            None
        };
        let Ok(uri) = glib::filename_to_uri(&local, None) else { return };
        let uri = uri.to_string();
        let mut flags = poppler::FindFlags::MULTILINE;
        if case {
            flags |= poppler::FindFlags::CASE_SENSITIVE;
        }
        if word {
            flags |= poppler::FindFlags::WHOLE_WORDS_ONLY;
        }
        let flag_bits = flags.bits();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.search.cancel = Some(cancel.clone());
            tab.search.done = false;
            tab.search.generation
        };
        self.show_results();
        let (tx, rx) = async_channel::unbounded::<Option<Vec<Found>>>();
        std::thread::spawn(move || {
            let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) else {
                let _ = tx.send_blocking(None);
                return;
            };
            let flags = poppler::FindFlags::from_bits_truncate(flag_bits);
            let n = doc.n_pages();
            // Start at the current page so nearby results show up first. Hits
            // are sent in batches of consecutive pages to keep the UI free.
            let mut batch: Vec<Found> = vec![];
            let mut sent: Option<Instant> = None;
            for k in 0..n {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = (start_page + k) % n;
                let Some(page) = doc.page(i) else { continue };
                if i == 0 && !batch.is_empty() && tx.send_blocking(Some(std::mem::take(&mut batch))).is_err() {
                    return; // wrapped around to the first page
                }
                let found: Vec<(RectF, String)> = if let Some(re) = &compiled_re {
                    let text = page.text().map(|t| t.to_string()).unwrap_or_default();
                    let rects = pdf::text_layout(&page);
                    results::find_regex_on_page(&text, &rects, re)
                } else {
                    let h = page.size().1;
                    let mut rects: Vec<RectF> = page.find_text_with_options(&query, flags).iter().map(|r| RectF::from_bottom_left(r, h)).collect();
                    rects.sort_by(|a, b| (a.y1, a.x1).partial_cmp(&(b.y1, b.x1)).unwrap_or(std::cmp::Ordering::Equal));
                    rects.into_iter().map(|r| (r, results::snippet_for_rect(&page, r))).collect()
                };
                batch.extend(found.into_iter().map(|(r, snippet)| (i, r, snippet)));
                if !batch.is_empty() && sent.is_none_or(|t| t.elapsed() > BATCH_EVERY) {
                    if tx.send_blocking(Some(std::mem::take(&mut batch))).is_err() {
                        return;
                    }
                    sent = Some(Instant::now());
                }
            }
            if !batch.is_empty() {
                let _ = tx.send_blocking(Some(batch));
            }
            let _ = tx.send_blocking(None);
        });
        let w = self.weak();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(t) = w.upgrade() else { return };
                let valid = t.st.borrow().tab(tab_id).is_some_and(|tab| tab.search.generation == generation);
                if !valid {
                    return;
                }
                match msg {
                    Some(found) => t.add_hits(tab_id, found),
                    None => {
                        if let Some(tab) = t.st.borrow_mut().tab_mut(tab_id) {
                            tab.search.done = true;
                        }
                        if t.active_tab_id() == tab_id {
                            t.update_count();
                        }
                        return;
                    }
                }
            }
        });
    }

    /// Merge a batch of hits from consecutive pages.
    fn add_hits(self: &Rc<Self>, tab_id: u64, found: Vec<Found>) {
        let _t = Timer::new("add search hits");
        let Some(page) = found.first().map(|f| f.0) else { return };
        let (first_batch, model, pos, rows) = {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            let s = &mut tab.search;
            let mut hits = s.hits.borrow_mut();
            let pos = hits.partition_point(|h| h.0 < page);
            let n = found.len();
            let rows: Vec<String> = found.iter().map(|(p, _, snippet)| results::row_text(*p, snippet)).collect();
            hits.splice(pos..pos, found.into_iter().map(|(p, r, _)| (p, r)));
            s.cur = match s.cur {
                Some(c) if c >= pos => Some(c + n),
                None => Some(pos),
                c => c,
            };
            (hits.len() == n, s.rows.clone(), pos, rows)
        };
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        model.splice(pos as u32, 0, &rows);
        self.push_hits_for(tab_id);
        if first_batch && self.active_tab_id() == tab_id {
            self.focus_hit();
        }
    }

    fn push_hits_for(&self, tab_id: u64) {
        let (view, hits, cur, is_active) = {
            let st = self.st.borrow();
            let Some(tab) = st.tab(tab_id) else { return };
            (tab.view.clone(), tab.search.hits.clone(), tab.search.cur, st.active_tab == tab_id)
        };
        view.set_hits(hits, cur);
        if is_active {
            self.update_count();
        }
    }

    /// Refresh the match counter, the entry's error state and the selected result.
    pub(super) fn update_count(&self) {
        let (text, note, err, cur) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            let s = &tab.search;
            let n = s.hits.borrow().len();
            if let Some(e) = &s.error {
                ("Invalid regex".to_string(), format!("Invalid regex: {e}"), Some(e.clone()), None)
            } else if s.query.trim().is_empty() {
                (String::new(), "Find in document (Ctrl+F) to list results".into(), None, None)
            } else if n == 0 {
                let t = if s.done { "No matches" } else { "Searching…" };
                (t.to_string(), t.to_string(), None, None)
            } else {
                let more = if s.done { "" } else { "+" };
                (format!("{} of {n}{more}", s.cur.map_or(0, |c| c + 1)), String::new(), None, s.cur)
            }
        };
        if err.is_some() {
            self.search_entry.add_css_class("error");
        } else {
            self.search_entry.remove_css_class("error");
        }
        self.search_count.set_tooltip_text(err.as_deref());
        self.search_count.set_text(&text);
        self.results.set_note(&note);
        self.results.select(cur);
    }

    /// Point the sidebar list at the active tab's results.
    pub(super) fn show_results(&self) {
        let rows = self.st.borrow().active().map(|t| t.search.rows.clone());
        if let Some(rows) = rows {
            self.results.set_rows(&rows);
            self.update_count();
        }
    }

    pub(super) fn step_hit(self: &Rc<Self>, d: i64) {
        let tab_id = self.active_tab_id();
        {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            let n = tab.search.hits.borrow().len() as i64;
            if n == 0 {
                return;
            }
            let c = tab.search.cur.map(|c| c as i64).unwrap_or(-1);
            tab.search.cur = Some(((c + d).rem_euclid(n)) as usize);
        }
        self.push_hits_for(tab_id);
        self.focus_hit();
    }

    pub(super) fn jump_to_hit(self: &Rc<Self>, idx: usize) {
        let tab_id = self.active_tab_id();
        {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            if idx >= tab.search.hits.borrow().len() {
                return;
            }
            tab.search.cur = Some(idx);
        }
        self.push_hits_for(tab_id);
        self.focus_hit();
    }

    pub(super) fn focus_hit(&self) {
        let (view, cur, hit) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            let cur = tab.search.cur;
            (tab.view.clone(), cur, cur.and_then(|c| tab.search.hits.borrow().get(c).copied()))
        };
        self.results.reveal(cur);
        if let Some((p, r)) = hit {
            if p != view.current_page() {
                view.record_jump();
            }
            view.ensure_visible(p, r);
        }
    }
}
