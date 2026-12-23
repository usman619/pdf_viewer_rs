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
    let body = pdf::squash(&chars[lo..hi].iter().collect::<String>());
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
    let line = RectF::new(0.0, rect.y1, page.size().0, rect.y2);
    let text = pdf::text_in(page, line, poppler::SelectionStyle::Line);
    let mut s: String = text.chars().take(72).collect();
    if text.chars().count() > 72 {
        s.push('…');
    }
    s
}

/// Model string of a result: the page label and the snippet, tab-separated.
pub(super) fn row_text(page: i32, snippet: &str) -> String {
    format!("p. {}\t{}", page + 1, if snippet.is_empty() { "(match)" } else { snippet })
}

/// The sidebar's Search Results list. Only the rows on screen have widgets, so
/// it stays fast with tens of thousands of matches.
pub(super) struct ResultsList {
    pub widget: gtk::Box,
    note: gtk::Label,
    list: gtk::ListView,
    selection: gtk::SingleSelection,
}

impl ResultsList {
    /// `picked(position, clicked)` runs when a result is chosen: by click, or
    /// by moving the selection with the keyboard (also after `select`).
    pub fn new(picked: impl Fn(usize, bool) + 'static) -> Self {
        let picked = Rc::new(picked);
        let factory = gtk::SignalListItemFactory::new();
        let f = picked.clone();
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&gtk::Label::builder().css_classes(["dim-label"]).xalign(1.0).width_chars(5).build());
            row.append(&gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).hexpand(true).build());
            // Clicking the selected result again must jump back to it.
            let click = gtk::GestureClick::new();
            let (f, it) = (f.clone(), item.downgrade());
            click.connect_released(move |_, _, _, _| {
                if let Some(it) = it.upgrade().filter(|it| it.position() != gtk::INVALID_LIST_POSITION) {
                    f(it.position() as usize, true);
                }
            });
            row.add_controller(click);
            item.set_child(Some(&row));
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let text = item.item().and_downcast::<gtk::StringObject>().map(|s| s.string()).unwrap_or_default();
            let (page, snippet) = text.split_once('\t').unwrap_or(("", &text));
            let first = item.child().and_then(|c| c.first_child());
            let second = first.as_ref().and_then(|c| c.next_sibling());
            if let (Some(p), Some(s)) = (first.and_downcast::<gtk::Label>(), second.and_downcast::<gtk::Label>()) {
                p.set_text(page);
                s.set_text(snippet);
                s.set_tooltip_text(Some(snippet));
            }
        });
        let selection = gtk::SingleSelection::builder().autoselect(false).can_unselect(true).build();
        let f = picked.clone();
        selection.connect_selected_notify(move |s| {
            if s.selected() != gtk::INVALID_LIST_POSITION {
                f(s.selected() as usize, false);
            }
        });
        let list = gtk::ListView::builder().model(&selection).factory(&factory).css_classes(["sidebar-list"]).build();
        list.connect_activate(move |_, pos| picked(pos as usize, true));
        let note = gtk::Label::builder().wrap(true).css_classes(["dim-label"]).margin_top(12).build();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&note);
        widget.append(&scrolled(&list));
        Self { widget, note, list, selection }
    }

    pub fn set_note(&self, text: &str) {
        self.note.set_text(text);
        self.note.set_visible(!text.is_empty());
    }

    pub fn set_rows(&self, rows: &gtk::StringList) {
        if self.selection.model().as_ref() != Some(rows.upcast_ref()) {
            self.selection.set_model(Some(rows));
        }
    }

    pub fn select(&self, pos: Option<usize>) {
        self.selection.set_selected(pos.map_or(gtk::INVALID_LIST_POSITION, |p| p as u32));
    }

    /// Scroll a result into view.
    pub fn reveal(&self, pos: Option<usize>) {
        if let Some(p) = pos.filter(|&p| (p as u32) < self.selection.n_items()) {
            self.list.scroll_to(p as u32, gtk::ListScrollFlags::NONE, None);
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
