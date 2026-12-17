//! Recent documents list: empty-window screen list + header menu submenu,
//! backed by `store::Store::docs` (`last_opened`, `name`, URI key).

use super::*;
use std::collections::HashMap;
use std::path::Path;

pub(super) const RECENT_LIMIT: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentEntry {
    pub uri: String,
    pub name: String,
    pub subtitle: String,
    pub last_opened: u64,
}

/// Extract a local filesystem path ONLY for `file://` URIs.
/// Network URIs (`google-drive://`, `smb://`, `sftp://`, etc.) return `None`
/// so we never block the UI checking remote mounts.
pub(super) fn local_path_for_uri(uri: &str) -> Option<PathBuf> {
    if !uri.starts_with("file://") {
        return None;
    }
    glib::filename_from_uri(uri).ok().map(|(p, _)| p)
}

pub(super) fn display_name_for(uri: &str, stored_name: &str) -> String {
    let trimmed = stored_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Some(p) = local_path_for_uri(uri)
        && let Some(f) = p.file_name().and_then(|s| s.to_str())
        && !f.is_empty()
    {
        return f.to_string();
    }
    let tail = uri.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(uri);
    glib::Uri::unescape_string(tail, None).map(|s| s.to_string()).unwrap_or_else(|| tail.to_string())
}

pub(super) fn format_recent_menu_label(name: &str, max_chars: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    let truncated = if chars.len() <= max_chars || max_chars < 5 {
        name.to_string()
    } else {
        let keep_end = ((max_chars - 1) / 3).max(4);
        let keep_start = max_chars - 1 - keep_end;
        let head: String = chars[..keep_start].iter().collect();
        let tail: String = chars[chars.len() - keep_end..].iter().collect();
        format!("{head}…{tail}")
    };
    truncated.replace('_', "__")
}

pub(super) fn subtitle_for(uri: &str) -> String {
    if let Some(p) = local_path_for_uri(uri) {
        let dir = p.parent().unwrap_or(&p);
        let home = glib::home_dir();
        if let Ok(rel) = dir.strip_prefix(&home) {
            return if rel.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rel.display()) };
        }
        return dir.display().to_string();
    }
    uri.to_string()
}

/// Collect up to `limit` most recently opened documents, skipping missing local
/// files while keeping network URIs without touching the filesystem.
pub(super) fn collect_recent(docs: &HashMap<String, store::DocState>, limit: usize, exists: impl Fn(&Path) -> bool) -> Vec<RecentEntry> {
    let mut items: Vec<(&String, &store::DocState)> = docs.iter().filter(|(_, d)| d.last_opened > 0).collect();
    items.sort_by(|a, b| b.1.last_opened.cmp(&a.1.last_opened).then_with(|| a.0.cmp(b.0)));

    let mut out = Vec::with_capacity(limit.min(items.len()));
    for (uri, d) in items {
        if out.len() >= limit {
            break;
        }
        if let Some(path) = local_path_for_uri(uri)
            && !exists(&path)
        {
            continue;
        }
        out.push(RecentEntry {
            uri: uri.clone(),
            name: display_name_for(uri, &d.name),
            subtitle: subtitle_for(uri),
            last_opened: d.last_opened,
        });
    }
    out
}

pub(super) fn build_recent_widget() -> (gtk::Box, gtk::ListBox) {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(16)
        .width_request(380)
        .visible(false)
        .build();
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let lbl = gtk::Label::builder().label("Recent Documents").xalign(0.0).hexpand(true).css_classes(["heading"]).build();
    let clear_btn = gtk::Button::builder().label("Clear").css_classes(["flat"]).tooltip_text("Clear recent documents").build();
    clear_btn.set_action_name(Some("win.clear-recent"));
    hdr.append(&lbl);
    hdr.append(&clear_btn);
    container.append(&hdr);

    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list", "recent-list"]).build();
    let sw = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(260)
        .propagate_natural_height(true)
        .build();
    container.append(&sw);
    (container, list)
}

impl Window {
    pub(super) fn refresh_recent(self: &Rc<Self>) {
        let entries = store::with(|s| collect_recent(&s.docs, RECENT_LIMIT, |p| p.exists()));

        // Update empty-window recent list.
        self.recent_list.remove_all();
        self.st.borrow_mut().recent_uris = entries.iter().map(|e| e.uri.clone()).collect();
        self.recent_box.set_visible(!entries.is_empty());
        for e in &entries {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(10)
                .margin_end(10)
                .build();
            let title = gtk::Label::builder()
                .label(&e.name)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .tooltip_text(&e.uri)
                .build();
            let sub = gtk::Label::builder()
                .label(&e.subtitle)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .css_classes(["dim-label", "caption"])
                .build();
            row.append(&title);
            row.append(&sub);
            self.recent_list.append(&row);
        }

        // Update header menu "Recent Documents" submenu.
        self.recent_menu.remove_all();
        if entries.is_empty() {
            let item = gio::MenuItem::new(Some("No Recent Documents"), None);
            self.recent_menu.append_item(&item);
        } else {
            let files_sec = gio::Menu::new();
            for e in &entries {
                let lbl = format_recent_menu_label(&e.name, 34);
                let item = gio::MenuItem::new(Some(&lbl), None);
                item.set_action_and_target_value(Some("win.open-recent"), Some(&e.uri.to_variant()));
                files_sec.append_item(&item);
            }
            self.recent_menu.append_section(None, &files_sec);
            let clear_sec = gio::Menu::new();
            clear_sec.append(Some("Clear Recent"), Some("win.clear-recent"));
            self.recent_menu.append_section(None, &clear_sec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn doc(last_opened: u64, name: &str) -> store::DocState {
        store::DocState { last_opened, name: name.into(), ..Default::default() }
    }

    #[test]
    fn collect_recent_sorts_caps_and_skips_missing_local_files() {
        let mut docs = HashMap::new();
        for i in 1..=25u64 {
            docs.insert(format!("file:///tmp/doc-{i}.pdf"), doc(i * 10, &format!("Doc {i}")));
        }
        docs.insert("file:///tmp/missing.pdf".into(), doc(999, "Missing"));
        docs.insert("file:///tmp/never.pdf".into(), doc(0, "Never"));

        let res = collect_recent(&docs, RECENT_LIMIT, |p| !p.ends_with("missing.pdf"));
        assert_eq!(res.len(), RECENT_LIMIT);
        assert_eq!(res[0].name, "Doc 25");
        assert_eq!(res[19].name, "Doc 6");
        assert!(!res.iter().any(|e| e.name == "Missing"));
        assert!(!res.iter().any(|e| e.name == "Never"));
    }

    #[test]
    fn collect_recent_keeps_network_uris_without_checking_disk() {
        let mut docs = HashMap::new();
        docs.insert("google-drive://user@gmail.com/abc123".into(), doc(50, "Cloud Paper"));
        docs.insert("smb://server/share/manual.pdf".into(), doc(40, ""));
        let checks = Cell::new(0usize);
        let res = collect_recent(&docs, 20, |_| {
            checks.set(checks.get() + 1);
            false
        });
        assert_eq!(checks.get(), 0, "must never stat network URIs");
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].name, "Cloud Paper");
        assert_eq!(res[1].name, "manual.pdf");
    }

    #[test]
    fn display_name_falls_back_to_uri_basename() {
        assert_eq!(display_name_for("file:///home/u/My%20Book.pdf", ""), "My Book.pdf");
        assert_eq!(display_name_for("file:///home/u/a.pdf", "Custom Title"), "Custom Title");
    }

    #[test]
    fn format_recent_menu_label_truncates_and_escapes() {
        assert_eq!(format_recent_menu_label("short.pdf", 34), "short.pdf");
        assert_eq!(format_recent_menu_label("my_file_name.pdf", 34), "my__file__name.pdf");
        let long = "Very Long Academic Paper About Autonomous Agents (2026).pdf";
        let got = format_recent_menu_label(long, 34);
        assert_eq!(got.chars().count(), 34);
        assert!(got.contains('…'));
        assert!(got.ends_with(".pdf"));
        let unicode = "αβγδεζηθικλμνξοπρστυφχψω_document_title.pdf";
        let u_got = format_recent_menu_label(unicode, 20);
        assert!(u_got.contains('…'));
        assert!(u_got.contains("__") || u_got.ends_with(".pdf"));
    }
}
