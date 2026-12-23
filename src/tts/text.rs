//! Page text → speakable chunks: cleaning, sentence / paragraph splitting,
//! header & footer detection, and mapping spoken ranges back to page boxes.

use crate::pdf::RectF;
use std::collections::HashSet;

const FIRST_CHUNK: usize = 90;
const CHUNK: usize = 260;
const MAX_CHUNK: usize = 420;

pub struct PageText {
    pub chars: Vec<char>,
    pub rects: Vec<RectF>,
    pub height: f64,
}

pub struct Chunk {
    pub page: i32,
    pub text: String,
    /// chunk char index → page char index
    pub map: Vec<usize>,
    /// Chunk ends a paragraph / heading → longer pause after it.
    pub para_end: bool,
}

pub fn nearest_char(pt: &PageText, x: f64, y: f64) -> usize {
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

pub fn chunk_page(pt: &PageText, page: i32, start: usize, first: bool, skip: Option<&[bool]>) -> Vec<Chunk> {
    let chars = &pt.chars;
    let has_rects = pt.rects.len() == chars.len();
    // Right edge of the text block: lines ending well before it are the last
    // line of a paragraph or a heading.
    let right = if has_rects {
        let mut xs: Vec<f64> = (0..chars.len()).filter(|&i| chars[i] == '\n' && i > 0).map(|i| pt.rects[i - 1].x2).collect();
        xs.sort_by(f64::total_cmp);
        xs.get(xs.len() * 9 / 10).copied().unwrap_or(0.0)
    } else {
        0.0
    };

    // 1. Clean text, keeping a map back to page char indices, and record hard
    //    breaks (paragraph ends / headings) as positions in the cleaned text.
    let mut cv: Vec<char> = Vec::with_capacity(chars.len());
    let mut map: Vec<usize> = Vec::with_capacity(chars.len());
    let mut hard: HashSet<usize> = Default::default();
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
            // Table cells / diagram labels often follow each other in the
            // text with no separator ("1Reasoning and actingReAct"): split
            // where the glyphs are far apart or on another line.
            if !space && has_rects && i > start && !chars[i - 1].is_whitespace() && glyph_gap(&pt.rects[i - 1], &pt.rects[i]) {
                cv.push(' ');
                map.push(i);
            }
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

/// Clean and split a user-selected text snippet into speakable chunks.
pub fn chunk_selection(page: i32, text: &str) -> Vec<Chunk> {
    let pt = PageText { chars: text.chars().collect(), rects: vec![], height: 0.0 };
    chunk_page(&pt, page, 0, true, None)
}

/// Text lines in the top / bottom 10 % of a page as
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

/// Two consecutive glyphs that are visibly separate words: a horizontal gap
/// wider than ~0.6 em, a jump backwards, or a different line.
fn glyph_gap(a: &RectF, b: &RectF) -> bool {
    let h = (a.y2 - a.y1).max(b.y2 - b.y1);
    if h <= 0.0 {
        return false;
    }
    let other_line = (a.y1 - b.y1).abs() > h * 0.6;
    other_line || b.x1 - a.x2 > h * 0.6 || b.x2 < a.x1 - h * 0.3
}

/// The sentence(s) of `text` covering the char range `r` (a spoken word, or a
/// whole cue when only sentence timing is available). A sentence ends at
/// . ! ? followed by a space and an upper-case letter, digit, bullet or quote,
/// so "et al., 2023" and "e.g. this" do not split.
pub fn sentence_around(text: &str, r: (usize, usize)) -> (usize, usize) {
    let cv: Vec<char> = text.chars().collect();
    let n = cv.len();
    let is_end = |i: usize| {
        ".!?".contains(cv[i])
            && cv.get(i + 1).is_some_and(|c| c.is_whitespace())
            && cv[i + 1..].iter().find(|c| !c.is_whitespace()).is_some_and(|c| c.is_uppercase() || c.is_ascii_digit() || "•\"“‘(".contains(*c))
    };
    let (a, b) = (r.0.min(n), r.1.max(r.0).min(n));
    let mut start = a;
    while start > 0 && !is_end(start - 1) {
        start -= 1;
    }
    while start < n && cv[start].is_whitespace() {
        start += 1;
    }
    let mut end = b.max(start);
    while end < n && !is_end(end) {
        end += 1;
    }
    (start.min(n), (end + 1).min(n))
}

/// Merge per-character boxes of a chunk range into line boxes.
pub fn rects_for(ch: &Chunk, pt: &PageText, a: usize, b: usize) -> Vec<RectF> {
    let mut out: Vec<RectF> = vec![];
    for &pi in ch.map.iter().take(b).skip(a) {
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

/// Characters of a page that belong to running headers / footers / page
/// numbers, plus the text of each skipped line (for debug logging).
/// `near` holds the margin-line signatures of the neighbouring pages.
pub fn mask_margins(pt: &PageText, near: &HashSet<String>) -> (Vec<bool>, Vec<String>) {
    let mut mask = vec![false; pt.chars.len()];
    let mut skipped = vec![];
    for (a, b, sig) in margin_lines(pt) {
        let text: String = pt.chars[a..b].iter().collect();
        if is_page_number(&text) || (sig.len() >= 3 && near.contains(&sig)) {
            mask[a..b].iter_mut().for_each(|m| *m = true);
            skipped.push(text.trim().to_string());
        }
    }
    (mask, skipped)
}

/// Margin-line signatures of a page that are long enough to compare.
pub fn margin_signatures(pt: &PageText) -> impl Iterator<Item = String> {
    margin_lines(pt).into_iter().map(|l| l.2).filter(|s| s.len() >= 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_around_finds_the_spoken_sentence() {
        let t = "First one here. Yao et al., 2023 says e.g. this works. Third? 4 items follow.";
        let sent = |w: &str| {
            let a = t.find(w).unwrap();
            let r = sentence_around(t, (a, a + w.len()));
            t[r.0..r.1].to_string()
        };
        assert_eq!(sent("one"), "First one here.");
        // "et al., 2023" and "e.g. this" do not end the sentence.
        assert_eq!(sent("works"), "Yao et al., 2023 says e.g. this works.");
        assert_eq!(sent("Yao"), "Yao et al., 2023 says e.g. this works.");
        assert_eq!(sent("Third"), "Third?");
        assert_eq!(sent("follow"), "4 items follow.");
        // Before the first word: the first sentence.
        assert_eq!(sentence_around(t, (0, 0)), (0, 15));
        // A cue spanning two sentences covers both.
        let a = t.find("here").unwrap();
        let b = t.find("Yao").unwrap() + 3;
        assert_eq!(&t[sentence_around(t, (a, b)).0..sentence_around(t, (a, b)).1], "First one here. Yao et al., 2023 says e.g. this works.");
    }

    /// Lay `lines` out on a fake 600-pt-high page, 10 pt per char, `y0` = first line top.
    fn page(lines: &[(&str, f64)]) -> PageText {
        let (mut chars, mut rects) = (vec![], vec![]);
        for (text, y) in lines {
            for (i, c) in text.chars().enumerate() {
                chars.push(c);
                rects.push(RectF { x1: i as f64 * 10.0, y1: *y, x2: i as f64 * 10.0 + 10.0, y2: *y + 10.0 });
            }
            chars.push('\n');
            rects.push(RectF { x1: 0.0, y1: *y, x2: 0.0, y2: *y + 10.0 });
        }
        PageText { chars, rects, height: 600.0 }
    }

    fn plain(text: &str) -> PageText {
        let chars: Vec<char> = text.chars().collect();
        PageText { rects: vec![], chars, height: 0.0 }
    }

    fn texts(chunks: &[Chunk]) -> Vec<&str> {
        chunks.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn page_numbers() {
        for ok in ["12", "iv", "Page 3", "page 3 of 9", "3 / 9", "- 7 -", "  42  "] {
            assert!(is_page_number(ok), "{ok:?} should be a page number");
        }
        for no in ["", "Chapter 1", "Introduction", "The year 2020 was", "1.2.3", "12345678901234567890"] {
            assert!(!is_page_number(no), "{no:?} should not be a page number");
        }
    }

    #[test]
    fn splits_sentences_and_dehyphenates() {
        let pt = plain("This is the first sentence. This is the second one.\nA long exam-\nple word follows here. And more.");
        let chunks = chunk_page(&pt, 0, 0, false, None);
        let all: String = texts(&chunks).join(" ");
        assert!(all.contains("example word"), "{all}");
        assert!(all.contains("first sentence."));
        assert!(chunks.iter().all(|c| !c.text.is_empty() && c.map.len() >= c.text.chars().count()));
    }

    #[test]
    fn first_chunk_is_short() {
        let sentence = "Hello there my friend, how are you doing today. ";
        let pt = plain(&sentence.repeat(20));
        let first = chunk_page(&pt, 0, 0, true, None);
        let later = chunk_page(&pt, 0, 0, false, None);
        assert!(first[0].text.len() < later[0].text.len());
        assert!(first.iter().chain(&later).all(|c| c.text.len() <= MAX_CHUNK));
    }

    #[test]
    fn abbreviations_do_not_split() {
        let pt = plain("We use fruit e.g. apples and pears in the pie. Then we bake it.");
        let all: Vec<_> = chunk_page(&pt, 0, 0, false, None);
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn skip_mask_drops_text() {
        let pt = plain("Header line\nBody text here.");
        let mut mask = vec![false; pt.chars.len()];
        mask[..11].iter_mut().for_each(|m| *m = true);
        let chunks = chunk_page(&pt, 0, 0, false, Some(&mask));
        assert_eq!(texts(&chunks), ["Body text here."]);
    }

    #[test]
    fn chunk_map_points_back_to_page() {
        let pt = plain("Alpha beta. Gamma delta.");
        let chunks = chunk_page(&pt, 0, 12, false, None);
        let ch = &chunks[0];
        assert_eq!(ch.text, "Gamma delta.");
        assert_eq!(pt.chars[ch.map[0]], 'G');
    }

    #[test]
    fn detects_repeating_headers_and_page_numbers() {
        let mk = |n: u32| page(&[("Journal of Tests", 10.0), ("Body text of the page.", 300.0), (&format!("Page {n}"), 580.0)]);
        let (p1, p2) = (mk(1), mk(2));
        let near: HashSet<String> = margin_signatures(&p2).collect();
        let (mask, skipped) = mask_margins(&p1, &near);
        assert_eq!(skipped, ["Journal of Tests", "Page 1"]);
        let header_len = "Journal of Tests".len();
        let body_start = header_len + 1;
        assert!(mask[..header_len].iter().all(|m| *m));
        assert!(!mask[body_start..body_start + 22].iter().any(|m| *m));
    }

    #[test]
    fn body_text_near_edge_is_kept_without_repeats() {
        let pt = page(&[("Unique opening line", 10.0), ("Body", 300.0)]);
        let (mask, skipped) = mask_margins(&pt, &HashSet::new());
        assert!(skipped.is_empty());
        assert!(mask.iter().all(|m| !m));
    }

    #[test]
    fn nearest_char_snaps_to_word_start() {
        let pt = page(&[("hello world", 100.0)]);
        // x=75 is inside "world" (chars 6..11 at 60..110) → start of the word.
        assert_eq!(nearest_char(&pt, 75.0, 105.0), 6);
    }

    #[test]
    fn rects_merge_per_line() {
        let pt = page(&[("hello", 100.0), ("again", 120.0)]);
        let ch = Chunk { page: 0, text: "hello again".into(), map: (0..11).collect(), para_end: false };
        let r = rects_for(&ch, &pt, 0, 11);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].x1, r[0].x2), (0.0, 50.0));
    }

    #[test]
    fn chunk_selection_cleans_and_splits() {
        let chunks = chunk_selection(3, "Hello exam-\nple world. Second sentence here.");
        assert!(!chunks.is_empty());
        assert!(chunks.iter().all(|c| c.page == 3));
        let joined: String = chunks.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" ");
        assert!(joined.contains("example world."));
        assert!(joined.contains("Second sentence here."));
    }
}

#[cfg(test)]
mod gap_probe {
    use super::*;
    /// `PDFV_TRACK_PDF=file.pdf cargo test --release gap_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn gap_probe() {
        let Some(path) = std::env::var_os("PDFV_TRACK_PDF") else { return };
        let uri = gtk::glib::filename_to_uri(std::path::Path::new(&path), None).unwrap();
        let doc = poppler::Document::from_file(&uri, None).unwrap();
        for page in 0..doc.n_pages() {
            let pg = doc.page(page).unwrap();
            let chars: Vec<char> = pg.text().map(|t| t.chars().collect()).unwrap_or_default();
            let pt = PageText { chars, rects: crate::pdf::text_layout(&pg), height: pg.size().1 };
            for ch in chunk_page(&pt, page, 0, false, None) {
                println!("p{} {}", page + 1, ch.text);
            }
        }
    }
}
