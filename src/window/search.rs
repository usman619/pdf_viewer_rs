//! Find in document: background search, hit list and navigation.

use super::*;

impl Window {
    // ------------------------------------------------------------ search

    pub(super) fn clear_search(&self) {
        let mut st = self.st.borrow_mut();
        if let Some(c) = st.search.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        st.search.generation += 1;
        st.search.hits.clear();
        st.search.cur = None;
        drop(st);
        self.view.set_hits(Rc::new(vec![]), None);
        self.search_count.set_text("");
    }

    pub(super) fn start_search(self: &Rc<Self>) {
        self.clear_search();
        let query = self.search_entry.text().to_string();
        let (local, password) = {
            let st = self.st.borrow();
            (st.local.clone(), st.password.clone())
        };
        let Some(local) = local else { return };
        if query.trim().is_empty() {
            return;
        }
        let Ok(uri) = glib::filename_to_uri(&local, None) else { return };
        let uri = uri.to_string();
        let mut flags = poppler::FindFlags::MULTILINE;
        if self.case_btn.is_active() {
            flags |= poppler::FindFlags::CASE_SENSITIVE;
        }
        if self.word_btn.is_active() {
            flags |= poppler::FindFlags::WHOLE_WORDS_ONLY;
        }
        let flag_bits = flags.bits();
        let start_page = self.view.current_page();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = {
            let mut st = self.st.borrow_mut();
            st.search.cancel = Some(cancel.clone());
            st.search.done = false;
            st.search.generation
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
                if t.st.borrow().search.generation != generation {
                    return;
                }
                match msg {
                    Some((page, rects)) => t.add_hits(page, rects),
                    None => {
                        t.st.borrow_mut().search.done = true;
                        t.update_count();
                        return;
                    }
                }
            }
        });
    }

    pub(super) fn add_hits(self: &Rc<Self>, page: i32, rects: Vec<RectF>) {
        let jump;
        {
            let mut st = self.st.borrow_mut();
            let s = &mut st.search;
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
        self.push_hits();
        if jump {
            self.focus_hit();
        }
    }

    pub(super) fn push_hits(&self) {
        let (hits, cur) = {
            let st = self.st.borrow();
            (Rc::new(st.search.hits.clone()), st.search.cur)
        };
        self.view.set_hits(hits, cur);
        self.update_count();
    }

    pub(super) fn update_count(&self) {
        let st = self.st.borrow();
        let s = &st.search;
        let text = if s.hits.is_empty() {
            if s.done { "No matches".to_string() } else { "Searching…".to_string() }
        } else {
            format!("{} of {}{}", s.cur.map(|c| c + 1).unwrap_or(0), s.hits.len(), if s.done { "" } else { "+" })
        };
        self.search_count.set_text(&text);
    }

    pub(super) fn step_hit(self: &Rc<Self>, d: i64) {
        {
            let mut st = self.st.borrow_mut();
            let n = st.search.hits.len() as i64;
            if n == 0 {
                return;
            }
            let c = st.search.cur.map(|c| c as i64).unwrap_or(-1);
            st.search.cur = Some(((c + d).rem_euclid(n)) as usize);
        }
        self.push_hits();
        self.focus_hit();
    }

    pub(super) fn focus_hit(&self) {
        let hit = {
            let st = self.st.borrow();
            st.search.cur.and_then(|c| st.search.hits.get(c).copied())
        };
        if let Some((p, r)) = hit {
            if p != self.view.current_page() {
                self.view.record_jump();
            }
            self.view.ensure_visible(p, r);
        }
    }
}
