//! Regex search matching, snippet extraction, and the sidebar Search Results list.

use super::*;

pub(super) fn compile_regex(query: &str, case_sensitive: bool, whole_word: bool) -> Result<regex_lite::Regex, String> {
    let pattern = if whole_word { format!(r"\b(?:{query})\b") } else { query.to_string() };
    regex_lite::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| e.to_string().lines().next().unwrap_or("Invalid regular expression").to_string())
}

/// Extract a compact single-line context snippet around `[char_start, char_end)` in `text`.
pub(super) fn extract_snippet(text: &str, char_start: usize, char_end: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n == 0 {
        return String::new();
    }
    let s = char_start.min(n);
    let e = char_end.clamp(s, n);
    let mut lo = s.saturating_sub(24);
    let mut hi = (e + 36).min(n);
    // Nudge to word boundaries when truncated.
    if lo > 0
        && let Some(sp) = chars[lo..s].iter().position(|c| c.is_whitespace())
    {
        lo += sp + 1;
    }
    if hi < n
        && let Some(sp) = chars[e..hi].iter().rposition(|c| c.is_whitespace())
    {
        hi = e + sp;
    }
    let body: String = chars[lo..hi].iter().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    if lo > 0 {
        out.push('…');
    }
    out.push_str(&body);
    if hi < n {
        out.push('…');
    }
    out
}

/// Find regex matches on a page, returning `(bounding_rect, snippet)` sorted in reading order.
pub(super) fn find_regex_on_page(text: &str, rects: &[RectF], re: &regex_lite::Regex) -> Vec<(RectF, String)> {
    let chars: Vec<char> = text.chars().collect();
    // Map byte offsets to char indices.
    let mut byte_to_char: Vec<(usize, usize)> = text.char_indices().enumerate().map(|(ci, (bi, _))| (bi, ci)).collect();
    byte_to_char.push((text.len(), chars.len()));

    let to_char = |b: usize| -> usize {
        byte_to_char
            .binary_search_by_key(&b, |&(bi, _)| bi)
            .map(|i| byte_to_char[i].1)
            .unwrap_or_else(|i| byte_to_char.get(i).map(|x| x.1).unwrap_or(chars.len()))
    };

    let mut out = Vec::new();
    for m in re.find_iter(text) {
        if m.start() == m.end() {
            continue;
        }
        let cs = to_char(m.start());
        let ce = to_char(m.end());
        // Union character rects on the match's first line.
        let mut rect: Option<RectF> = None;
        for (i, &r) in rects.iter().enumerate().take(ce.min(rects.len())).skip(cs) {
            if chars.get(i).is_some_and(|c| c.is_whitespace()) {
                continue;
            }
            match rect {
                None => rect = Some(r),
                Some(cur) => {
                    let same_line = (cur.y1 - r.y1).abs() < 4.0 && (cur.y2 - r.y2).abs() < 6.0;
                    if same_line {
                        rect = Some(cur.union(&r));
                    } else {
                        break;
                    }
                }
            }
        }
        if let Some(r) = rect {
            out.push((r, extract_snippet(text, cs, ce)));
        }
    }
    out.sort_by(|a, b| (a.0.y1, a.0.x1).partial_cmp(&(b.0.y1, b.0.x1)).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Extract a short line snippet around a Poppler hit rectangle.
pub(super) fn snippet_for_rect(page: &poppler::Page, rect: RectF) -> String {
    let (w, _) = page.size();
    let mut r = poppler::Rectangle::new();
    r.set_x1(0.0);
    r.set_x2(w);
    r.set_y1(rect.y1);
    r.set_y2(rect.y2);
    let text = page
        .selected_text(poppler::SelectionStyle::Line, &mut r)
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let mut s: String = text.chars().take(72).collect();
    if text.chars().count() > 72 {
        s.push('…');
    }
    s
}

fn make_result_row(page: i32, snippet: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let pg = gtk::Label::builder().label(format!("p. {}", page + 1)).css_classes(["dim-label"]).xalign(1.0).width_chars(5).build();
    let txt = gtk::Label::builder()
        .label(if snippet.is_empty() { "(match)" } else { snippet })
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .tooltip_text(snippet)
        .hexpand(true)
        .build();
    b.append(&pg);
    b.append(&txt);
    b
}

impl Window {
    pub(super) fn refresh_results_list(&self) {
        self.results_list.remove_all();
        let (items, cur, query, done, err) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            let s = &tab.search;
            let items: Vec<(i32, String)> = s.hits.iter().zip(s.snippets.iter()).map(|((p, _), sn)| (*p, sn.clone())).collect();
            (items, s.cur, s.query.clone(), s.done, s.error.clone())
        };
        if let Some(e) = err {
            let l = gtk::Label::builder()
                .label(format!("Invalid regex: {e}"))
                .wrap(true)
                .css_classes(["dim-label"])
                .margin_top(12)
                .build();
            self.results_list.append(&l);
            return;
        }
        if items.is_empty() {
            let msg = if query.trim().is_empty() {
                "Find in document (Ctrl+F) to list results"
            } else if done {
                "No matches"
            } else {
                "Searching…"
            };
            self.results_list.append(&gtk::Label::builder().label(msg).wrap(true).css_classes(["dim-label"]).margin_top(12).build());
            return;
        }
        for (page, snippet) in &items {
            self.results_list.append(&make_result_row(*page, snippet));
        }
        if let Some(c) = cur
            && let Some(row) = self.results_list.row_at_index(c as i32)
        {
            self.results_list.select_row(Some(&row));
        }
    }

    /// Incrementally insert newly found hits into the sidebar results list.
    pub(super) fn insert_results_rows(&self, pos: usize, page: i32, snippets: &[String], had_placeholder: bool) {
        if had_placeholder {
            self.results_list.remove_all();
        }
        for (i, snippet) in snippets.iter().enumerate() {
            let row = make_result_row(page, snippet);
            self.results_list.insert(&row, (pos + i) as i32);
        }
        self.select_current_result();
    }

    pub(super) fn select_current_result(&self) {
        let (has_hits, cur) = {
            let st = self.st.borrow();
            let Some(tab) = st.active() else { return };
            (!tab.search.hits.is_empty(), tab.search.cur)
        };
        if has_hits
            && let Some(c) = cur
            && let Some(row) = self.results_list.row_at_index(c as i32)
        {
            self.results_list.select_row(Some(&row));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_rects(text: &str) -> Vec<RectF> {
        let mut x = 0.0;
        let mut y = 10.0;
        let mut out = Vec::new();
        for c in text.chars() {
            if c == '\n' {
                out.push(RectF::new(x, y, x, y + 10.0));
                x = 0.0;
                y += 14.0;
            } else {
                out.push(RectF::new(x, y, x + 8.0, y + 10.0));
                x += 8.0;
            }
        }
        out
    }

    #[test]
    fn compile_regex_handles_case_whole_word_and_errors() {
        let re = compile_regex("foo\\d+", false, false).unwrap();
        assert!(re.is_match("FOO42"));
        let re_cs = compile_regex("foo\\d+", true, false).unwrap();
        assert!(!re_cs.is_match("FOO42"));
        assert!(re_cs.is_match("foo42"));
        let re_ww = compile_regex("cat", false, true).unwrap();
        assert!(re_ww.is_match("the cat sat"));
        assert!(!re_ww.is_match("concatenate"));
        assert!(compile_regex("[unclosed", false, false).is_err());
    }

    #[test]
    fn find_regex_on_page_computes_rects_and_snippets() {
        let text = "Intro line.\nFigure 12 shows the results clearly.\nFigure 34 is next.";
        let rects = fake_rects(text);
        let re = compile_regex(r"Figure\s+\d+", false, false).unwrap();
        let hits = find_regex_on_page(text, &rects, &re);
        assert_eq!(hits.len(), 2);
        assert!((hits[0].0.y1 - 24.0).abs() < 1e-6);
        assert!(hits[0].1.contains("Figure 12"));
        assert!((hits[1].0.y1 - 38.0).abs() < 1e-6);
        assert!(hits[1].1.contains("Figure 34"));
    }

    #[test]
    fn extract_snippet_truncates_cleanly() {
        let text = "The quick brown fox jumps over the lazy dog in a very long sentence with extra words.";
        let pos = text.find("fox").unwrap();
        let sn = extract_snippet(text, pos, pos + 3);
        assert!(sn.contains("fox"));
        assert!(sn.ends_with('…'));
    }
}
