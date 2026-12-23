#![allow(unsafe_op_in_unsafe_fn)]
//! Thin helpers over poppler-glib for things the safe bindings don't expose
//! (outline actions, link targets, per-character text layout).

use crate::highlights::{self, HighlightColor};
use glib::translate::ToGlibPtr;
use poppler::ffi;
use std::ffi::{CStr, CString};
use std::path::Path;

/// Rectangle in PDF points, origin at the top-left of the page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

impl RectF {
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self { x1: x1.min(x2), y1: y1.min(y2), x2: x1.max(x2), y2: y1.max(y2) }
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x1 && x <= self.x2 && y >= self.y1 && y <= self.y2
    }
    pub fn union(&self, o: &RectF) -> RectF {
        RectF { x1: self.x1.min(o.x1), y1: self.y1.min(o.y1), x2: self.x2.max(o.x2), y2: self.y2.max(o.y2) }
    }
    pub fn to_poppler(self) -> poppler::Rectangle {
        let mut r = poppler::Rectangle::new();
        r.set_x1(self.x1);
        r.set_y1(self.y1);
        r.set_x2(self.x2);
        r.set_y2(self.y2);
        r
    }
    /// Convert a poppler rectangle with bottom-left origin.
    pub fn from_bottom_left(r: &poppler::Rectangle, page_h: f64) -> Self {
        RectF::new(r.x1(), page_h - r.y2(), r.x2(), page_h - r.y1())
    }
}

/// Collapse every run of whitespace to one space.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Single-line text of a page area.
pub fn text_in(page: &poppler::Page, area: RectF, style: poppler::SelectionStyle) -> String {
    page.selected_text(style, &mut area.to_poppler()).map(|s| squash(&s)).unwrap_or_default()
}

/// A destination inside the document: page index (0-based) and optional y (points from top).
#[derive(Clone, Copy, Debug)]
pub struct Dest {
    pub page: i32,
    pub y: Option<f64>,
}

#[derive(Clone, Debug)]
pub enum LinkTarget {
    Dest(Dest),
    Uri(String),
}

#[derive(Clone, Debug)]
pub struct Link {
    pub rect: RectF,
    pub target: LinkTarget,
}

pub struct OutlineItem {
    pub title: String,
    pub depth: u32,
    pub dest: Option<Dest>,
}

/// A highlight annotation read directly from a PDF document.
#[derive(Clone, Debug)]
pub struct PdfHighlight {
    pub page: i32,
    pub rects: Vec<RectF>,
    pub text: String,
    pub color: HighlightColor,
    pub note: String,
}

fn doc_ptr(doc: &poppler::Document) -> *mut ffi::PopplerDocument {
    doc.to_glib_none().0
}

unsafe fn cstr(p: *const std::os::raw::c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        Some(CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}

unsafe fn dest_basic(doc: &poppler::Document, d: *mut ffi::PopplerDest) -> Option<Dest> {
    let page = (*d).page_num - 1;
    if page < 0 || page >= doc.n_pages() {
        return None;
    }
    let t = (*d).type_;
    let y = if matches!(t, ffi::POPPLER_DEST_XYZ | ffi::POPPLER_DEST_FITH | ffi::POPPLER_DEST_FITBH | ffi::POPPLER_DEST_FITR)
        && (*d).top > 0.0
    {
        doc.page(page).map(|p| (p.size().1 - (*d).top).max(0.0))
    } else {
        None
    };
    Some(Dest { page, y })
}

unsafe fn resolve_dest(doc: &poppler::Document, d: *mut ffi::PopplerDest) -> Option<Dest> {
    if d.is_null() {
        return None;
    }
    if (*d).type_ == ffi::POPPLER_DEST_NAMED {
        if (*d).named_dest.is_null() {
            return None;
        }
        let nd = ffi::poppler_document_find_dest(doc_ptr(doc), (*d).named_dest);
        if nd.is_null() {
            return None;
        }
        let r = dest_basic(doc, nd);
        ffi::poppler_dest_free(nd);
        r
    } else {
        dest_basic(doc, d)
    }
}

unsafe fn action_target(doc: &poppler::Document, a: *mut ffi::PopplerAction) -> Option<LinkTarget> {
    if a.is_null() {
        return None;
    }
    match (*a).type_ {
        ffi::POPPLER_ACTION_GOTO_DEST => resolve_dest(doc, (*a).goto_dest.dest).map(LinkTarget::Dest),
        ffi::POPPLER_ACTION_URI => cstr((*a).uri.uri).map(LinkTarget::Uri),
        _ => None,
    }
}

/// Flattened document outline (table of contents).
pub fn outline(doc: &poppler::Document) -> Vec<OutlineItem> {
    const MAX_ITEMS: usize = 5000;
    unsafe fn walk(doc: &poppler::Document, it: *mut ffi::PopplerIndexIter, depth: u32, out: &mut Vec<OutlineItem>) {
        loop {
            if out.len() >= MAX_ITEMS {
                return;
            }
            let a = ffi::poppler_index_iter_get_action(it);
            if !a.is_null() {
                let title = cstr((*a).any.title).unwrap_or_default();
                let dest = match action_target(doc, a) {
                    Some(LinkTarget::Dest(d)) => Some(d),
                    _ => None,
                };
                out.push(OutlineItem { title: squash(&title), depth, dest });
                ffi::poppler_action_free(a);
            }
            let child = ffi::poppler_index_iter_get_child(it);
            if !child.is_null() {
                walk(doc, child, depth + 1, out);
                ffi::poppler_index_iter_free(child);
            }
            if ffi::poppler_index_iter_next(it) == 0 {
                return;
            }
        }
    }
    let mut out = Vec::new();
    unsafe {
        let it = ffi::poppler_index_iter_new(doc_ptr(doc));
        if !it.is_null() {
            walk(doc, it, 0, &mut out);
            ffi::poppler_index_iter_free(it);
        }
    }
    out
}

/// Clickable links on a page (top-left coordinates).
pub fn links(doc: &poppler::Document, page: &poppler::Page) -> Vec<Link> {
    let h = page.size().1;
    let mut out = Vec::new();
    unsafe {
        let list = ffi::poppler_page_get_link_mapping(page.to_glib_none().0);
        let mut l = list;
        while !l.is_null() {
            let m = (*l).data as *mut ffi::PopplerLinkMapping;
            if !m.is_null() {
                let a = (*m).area;
                if let Some(target) = action_target(doc, (*m).action) {
                    out.push(Link { rect: RectF::new(a.x1, h - a.y2, a.x2, h - a.y1), target });
                }
            }
            l = (*l).next;
        }
        if !list.is_null() {
            ffi::poppler_page_free_link_mapping(list);
        }
    }
    out
}

/// One rectangle per character of `page.text()` (top-left coordinates).
pub fn text_layout(page: &poppler::Page) -> Vec<RectF> {
    let mut out = Vec::new();
    unsafe {
        let mut rects: *mut ffi::PopplerRectangle = std::ptr::null_mut();
        let mut n: u32 = 0;
        if ffi::poppler_page_get_text_layout(page.to_glib_none().0, &mut rects, &mut n) != 0 && !rects.is_null() {
            let s = std::slice::from_raw_parts(rects, n as usize);
            out.extend(s.iter().map(|r| RectF::new(r.x1, r.y1, r.x2, r.y2)));
            glib::ffi::g_free(rects as *mut _);
        }
    }
    out
}

/// Text selection between two points on one page. Returns rects + text.
pub fn select(page: &poppler::Page, a: (f64, f64), b: (f64, f64), style: poppler::SelectionStyle) -> (Vec<RectF>, String) {
    const S: f64 = 4.0; // region is integer based, sample at 4x for precision
    let mut r = poppler::Rectangle::new();
    r.set_x1(a.0);
    r.set_y1(a.1);
    r.set_x2(b.0);
    r.set_y2(b.1);
    let text = page
        .selected_text(style, &mut r)
        .map(|s| s.to_string())
        .unwrap_or_default();
    let mut rects = Vec::new();
    if let Some(region) = page.selected_region(S, style, &mut r) {
        for i in 0..region.num_rectangles() {
            let rr = region.rectangle(i);
            rects.push(RectF::new(
                rr.x() as f64 / S,
                rr.y() as f64 / S,
                (rr.x() + rr.width()) as f64 / S,
                (rr.y() + rr.height()) as f64 / S,
            ));
        }
    }
    (rects, text)
}

/// Extract text covered by a list of top-left rectangles on a page.
fn extract_rects_text(page: &poppler::Page, rects: &[RectF]) -> String {
    let parts: Vec<String> = rects
        .iter()
        .map(|r| text_in(page, *r, poppler::SelectionStyle::Glyph))
        .filter(|t| !t.is_empty())
        .collect();
    parts.join(" ")
}

/// Read existing PDF highlight annotations on a single page (top-left coordinates).
pub fn page_highlights(page: &poppler::Page, page_idx: i32) -> Vec<PdfHighlight> {
    let h = page.size().1;
    let mut out = Vec::new();
    unsafe {
        let list = ffi::poppler_page_get_annot_mapping(page.to_glib_none().0);
        let mut l = list;
        while !l.is_null() {
            let m = (*l).data as *mut ffi::PopplerAnnotMapping;
            if !m.is_null() && !(*m).annot.is_null() {
                let annot = (*m).annot;
                if ffi::poppler_annot_get_annot_type(annot) == ffi::POPPLER_ANNOT_HIGHLIGHT {
                    let mut rects = Vec::new();
                    let quads = ffi::poppler_annot_text_markup_get_quadrilaterals(
                        annot as *mut ffi::PopplerAnnotTextMarkup,
                    );
                    if !quads.is_null() {
                        let len = (*quads).len as usize;
                        let data = (*quads).data as *const ffi::PopplerQuadrilateral;
                        if !data.is_null() && len > 0 {
                            let slice = std::slice::from_raw_parts(data, len);
                            for q in slice {
                                let pts = [
                                    (q.p1.x, q.p1.y),
                                    (q.p2.x, q.p2.y),
                                    (q.p3.x, q.p3.y),
                                    (q.p4.x, q.p4.y),
                                ];
                                rects.push(highlights::quad_to_rect_top_left(pts, h));
                            }
                        }
                        glib::ffi::g_array_unref(quads);
                    }
                    if rects.is_empty() {
                        let a = (*m).area;
                        rects.push(RectF::new(a.x1, h - a.y2, a.x2, h - a.y1));
                    }

                    let col_ptr = ffi::poppler_annot_get_color(annot);
                    let color = if !col_ptr.is_null() {
                        let c = HighlightColor::from_rgb16((*col_ptr).red, (*col_ptr).green, (*col_ptr).blue);
                        ffi::poppler_color_free(col_ptr);
                        c
                    } else {
                        HighlightColor::Yellow
                    };

                    let note_ptr = ffi::poppler_annot_get_contents(annot);
                    let note = if !note_ptr.is_null() {
                        let s = cstr(note_ptr).unwrap_or_default();
                        glib::ffi::g_free(note_ptr as *mut _);
                        s
                    } else {
                        String::new()
                    };

                    let text = extract_rects_text(page, &rects);
                    out.push(PdfHighlight { page: page_idx, rects, text, color, note });
                }
            }
            l = (*l).next;
        }
        if !list.is_null() {
            ffi::poppler_page_free_annot_mapping(list);
        }
    }
    out
}

/// Read all existing highlight annotations across the document.
pub fn document_highlights(doc: &poppler::Document) -> Vec<PdfHighlight> {
    let mut out = Vec::new();
    for i in 0..doc.n_pages() {
        if let Some(page) = doc.page(i) {
            out.extend(page_highlights(&page, i));
        }
    }
    out
}

/// Add a standard PDF highlight annotation to `page` (expects top-left `rects`).
pub fn add_highlight_annot(
    doc: &poppler::Document,
    page: &poppler::Page,
    rects: &[RectF],
    color: HighlightColor,
    note: &str,
) {
    if rects.is_empty() {
        return;
    }
    let h = page.size().1;
    let mut bbox = rects[0];
    for r in &rects[1..] {
        bbox = bbox.union(r);
    }
    let (bx1, by1, bx2, by2) = highlights::rect_to_pdf_bottom_left(bbox, h);
    let mut poppler_rect = ffi::PopplerRectangle { x1: bx1, y1: by1, x2: bx2, y2: by2 };

    let mut quads: Vec<ffi::PopplerQuadrilateral> = rects
        .iter()
        .map(|r| {
            let p = highlights::rect_to_quad_points(*r, h);
            ffi::PopplerQuadrilateral {
                p1: ffi::PopplerPoint { x: p[0].0, y: p[0].1 },
                p2: ffi::PopplerPoint { x: p[1].0, y: p[1].1 },
                p3: ffi::PopplerPoint { x: p[2].0, y: p[2].1 },
                p4: ffi::PopplerPoint { x: p[3].0, y: p[3].1 },
            }
        })
        .collect();

    unsafe {
        let g_quads = glib::ffi::g_array_sized_new(
            0,
            0,
            std::mem::size_of::<ffi::PopplerQuadrilateral>() as u32,
            quads.len() as u32,
        );
        glib::ffi::g_array_append_vals(g_quads, quads.as_mut_ptr() as *const _, quads.len() as u32);
        let annot = ffi::poppler_annot_text_markup_new_highlight(doc_ptr(doc), &mut poppler_rect, g_quads);
        glib::ffi::g_array_unref(g_quads);
        if annot.is_null() {
            return;
        }
        let (r, g, b) = color.to_rgb16();
        let mut col = ffi::PopplerColor { red: r, green: g, blue: b };
        ffi::poppler_annot_set_color(annot, &mut col);
        if !note.trim().is_empty()
            && let Ok(c_note) = CString::new(note)
        {
            ffi::poppler_annot_set_contents(annot, c_note.as_ptr());
        }
        ffi::poppler_page_add_annot(page.to_glib_none().0, annot);
        glib::gobject_ffi::g_object_unref(annot as *mut _);
    }
}

/// Open a fresh copy of `src_local`, embed any non-duplicate highlights as standard
/// PDF highlight annotations, and save to `dest_uri`. Returns how many new highlights were added.
pub fn save_copy_with_highlights(
    src_local: &Path,
    password: Option<&str>,
    dest_uri: &str,
    user_highlights: &[crate::store::Highlight],
) -> Result<usize, String> {
    let src_uri = glib::filename_to_uri(src_local, None).map_err(|e| format!("Invalid source path: {e}"))?;
    let doc = crate::render::open_doc(src_uri.as_str(), password).map_err(|e| format!("Cannot open source PDF: {e}"))?;

    type HighlightKey = (i32, Vec<[f64; 4]>);
    let mut existing_by_page: std::collections::HashMap<i32, Vec<HighlightKey>> =
        std::collections::HashMap::new();
    let mut added = 0usize;

    for hl in user_highlights {
        if hl.page < 0 || hl.page >= doc.n_pages() || hl.rects.is_empty() {
            continue;
        }
        let Some(page) = doc.page(hl.page) else { continue };
        let existing = existing_by_page.entry(hl.page).or_insert_with(|| {
            page_highlights(&page, hl.page)
                .into_iter()
                .map(|ph| (ph.page, ph.rects.into_iter().map(|r| [r.x1, r.y1, r.x2, r.y2]).collect()))
                .collect()
        });
        if highlights::is_duplicate_highlight(hl.page, &hl.rects, existing) {
            continue;
        }
        let rects: Vec<RectF> = hl.rects.iter().map(|r| RectF::new(r[0], r[1], r[2], r[3])).collect();
        add_highlight_annot(&doc, &page, &rects, hl.color, &hl.note);
        existing.push((hl.page, hl.rects.clone()));
        added += 1;
    }

    doc.save(dest_uri).map_err(|e| format!("Cannot save PDF: {e}"))?;
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Highlight;

    /// Minimal valid 1-page PDF (612x792 pt) with the text "Hello world".
    fn minimal_pdf_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        let mut offsets = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let objs: &[&[u8]] = &[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
            b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
            b"5 0 obj\n<< /Length 44 >>\nstream\nBT /F1 18 Tf 72 700 Td (Hello world) Tj ET\nendstream\nendobj\n",
        ];
        for o in objs {
            offsets.push(out.len());
            out.extend_from_slice(o);
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        out
    }

    #[test]
    fn save_and_read_back_highlight_annotations_without_duplication() {
        let dir = std::env::temp_dir().join(format!("pdfv-hl-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("orig.pdf");
        let dst1 = dir.join("copy1.pdf");
        let dst2 = dir.join("copy2.pdf");
        std::fs::write(&src, minimal_pdf_bytes()).unwrap();

        let hls = vec![
            Highlight {
                page: 0,
                rects: vec![[72.0, 74.0, 165.0, 94.0]],
                text: "Hello world".into(),
                color: HighlightColor::Green,
                note: "Key greeting".into(),
            },
            Highlight {
                page: 0,
                rects: vec![[72.0, 120.0, 200.0, 136.0]],
                text: "Second".into(),
                color: HighlightColor::Pink,
                note: String::new(),
            },
        ];

        let uri1 = glib::filename_to_uri(&dst1, None).unwrap();
        let added1 = save_copy_with_highlights(&src, None, uri1.as_str(), &hls).unwrap();
        assert_eq!(added1, 2);

        let doc1 = crate::render::open_doc(uri1.as_str(), None).unwrap();
        let read_back = document_highlights(&doc1);
        assert_eq!(read_back.len(), 2);
        assert_eq!(read_back[0].color, HighlightColor::Green);
        assert_eq!(read_back[0].note, "Key greeting");
        assert!((read_back[0].rects[0].x1 - 72.0).abs() < 0.5);
        assert!((read_back[0].rects[0].y1 - 74.0).abs() < 0.5);
        assert_eq!(read_back[1].color, HighlightColor::Pink);
        assert_eq!(read_back[1].note, "");

        // Saving a copy of copy1 with the same highlights should add 0 duplicates.
        let uri2 = glib::filename_to_uri(&dst2, None).unwrap();
        let added2 = save_copy_with_highlights(&dst1, None, uri2.as_str(), &hls).unwrap();
        assert_eq!(added2, 0);

        let doc2 = crate::render::open_doc(uri2.as_str(), None).unwrap();
        assert_eq!(document_highlights(&doc2).len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
