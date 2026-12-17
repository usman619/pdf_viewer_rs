//! Find in document: background search, hit list and navigation.

use super::*;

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
            tab.search.generation += 1;
            tab.search.hits.clear();
            tab.search.cur = None;
            tab.search.done = false;
            (tab.view.clone(), is_active)
        };
        view.set_hits(Rc::new(vec![]), None);
        if is_active {
            self.search_count.set_text("");
        }
    }

    pub(super) fn start_search(self: &Rc<Self>) {
        if self.st.borrow().suppress_search {
            return;
        }
        let tab_id = self.active_tab_id();
        self.clear_search_for(tab_id);
        let query = self.search_entry.text().to_string();
        let case = self.case_btn.is_active();
        let word = self.word_btn.is_active();
        let (local, password, start_page) = {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            tab.search.query = query.clone();
            tab.search.case = case;
            tab.search.word = word;
            (tab.local.clone(), tab.password.clone(), tab.view.current_page())
        };
        let Some(local) = local else { return };
        if query.trim().is_empty() {
            return;
        }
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
        self.search_count.set_text("Searching…");
        let (tx, rx) = async_channel::unbounded::<Option<(i32, Vec<RectF>)>>();
        std::thread::spawn(move || {
            let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) else {
                let _ = tx.send_blocking(None);
                return;
            };
            let flags = poppler::FindFlags::from_bits_truncate(flag_bits);
            let n = doc.n_pages();
            // Start at the current page so nearby results show up first.
            for k in 0..n {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = (start_page + k) % n;
                let Some(page) = doc.page(i) else { continue };
                let h = page.size().1;
                let mut rects: Vec<RectF> = page.find_text_with_options(&query, flags).iter().map(|r| RectF::from_bottom_left(r, h)).collect();
                if !rects.is_empty() {
                    rects.sort_by(|a, b| (a.y1, a.x1).partial_cmp(&(b.y1, b.x1)).unwrap_or(std::cmp::Ordering::Equal));
                    if tx.send_blocking(Some((i, rects))).is_err() {
                        return;
                    }
                }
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
                    Some((page, rects)) => t.add_hits(tab_id, page, rects),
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

    pub(super) fn add_hits(self: &Rc<Self>, tab_id: u64, page: i32, rects: Vec<RectF>) {
        let jump;
        let is_active;
        {
            let mut st = self.st.borrow_mut();
            is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab_mut(tab_id) else { return };
            let s = &mut tab.search;
            let pos = s.hits.partition_point(|h| h.0 < page);
            let n = rects.len();
            s.hits.splice(pos..pos, rects.into_iter().map(|r| (page, r)));
            match s.cur {
                Some(c) if c >= pos => s.cur = Some(c + n),
                None => s.cur = Some(pos),
                _ => {}
            }
            jump = s.hits.len() == n; // first batch
        }
        self.push_hits_for(tab_id);
        if jump && is_active {
            self.focus_hit();
        }
    }

    pub(super) fn push_hits_for(&self, tab_id: u64) {
        let (view, hits, cur, is_active) = {
            let st = self.st.borrow();
            let is_active = st.active_tab == tab_id;
            let Some(tab) = st.tab(tab_id) else { return };
            (tab.view.clone(), Rc::new(tab.search.hits.clone()), tab.search.cur, is_active)
        };
        view.set_hits(hits, cur);
        if is_active {
            self.update_count();
        }
    }

    pub(super) fn update_count(&self) {
        let text = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else {
                self.search_count.set_text("");
                return;
            };
            let s = &tab.search;
            if s.query.trim().is_empty() {
                String::new()
            } else if s.hits.is_empty() {
                if s.done { "No matches".to_string() } else { "Searching…".to_string() }
            } else {
                format!("{} of {}{}", s.cur.map(|c| c + 1).unwrap_or(0), s.hits.len(), if s.done { "" } else { "+" })
            }
        };
        self.search_count.set_text(&text);
    }

    pub(super) fn step_hit(self: &Rc<Self>, d: i64) {
        let tab_id = self.active_tab_id();
        {
            let mut st = self.st.borrow_mut();
            let Some(tab) = st.tab_mut(tab_id) else { return };
            let n = tab.search.hits.len() as i64;
            if n == 0 {
                return;
            }
            let c = tab.search.cur.map(|c| c as i64).unwrap_or(-1);
            tab.search.cur = Some(((c + d).rem_euclid(n)) as usize);
        }
        self.push_hits_for(tab_id);
        self.focus_hit();
    }

    pub(super) fn focus_hit(&self) {
        let (view, hit) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            (tab.view.clone(), tab.search.cur.and_then(|c| tab.search.hits.get(c).copied()))
        };
        if let Some((p, r)) = hit {
            view.ensure_visible(p, r);
        }
    }
}
