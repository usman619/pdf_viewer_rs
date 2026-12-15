#![allow(unsafe_op_in_unsafe_fn)]
//! Thin helpers over poppler-glib for things the safe bindings don't expose
//! (outline actions, link targets, per-character text layout).

use glib::translate::ToGlibPtr;
use poppler::ffi;
use std::ffi::CStr;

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
    /// Convert a poppler rectangle with bottom-left origin.
    pub fn from_bottom_left(r: &poppler::Rectangle, page_h: f64) -> Self {
        RectF::new(r.x1(), page_h - r.y2(), r.x2(), page_h - r.y1())
    }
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
                out.push(OutlineItem { title: title.split_whitespace().collect::<Vec<_>>().join(" "), depth, dest });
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

/// Text selection between two points on one page (glyph style). Returns rects + text.
pub fn select(page: &poppler::Page, a: (f64, f64), b: (f64, f64)) -> (Vec<RectF>, String) {
    const S: f64 = 4.0; // region is integer based, sample at 4x for precision
    let mut r = poppler::Rectangle::new();
    r.set_x1(a.0);
    r.set_y1(a.1);
    r.set_x2(b.0);
    r.set_y2(b.1);
    let text = page
        .selected_text(poppler::SelectionStyle::Glyph, &mut r)
        .map(|s| s.to_string())
        .unwrap_or_default();
    let mut rects = Vec::new();
    if let Some(region) = page.selected_region(S, poppler::SelectionStyle::Glyph, &mut r) {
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
