//! View & reading comfort popover: layout mode, cover page, rotation,
//! auto-crop margins, theme (Auto/Light/Sepia/Dark), brightness and contrast.

use gtk::prelude::*;

pub struct ComfortPopover {
    pub popover: gtk::Popover,
    pub brightness: gtk::Scale,
    pub contrast: gtk::Scale,
    pub reset_btn: gtk::Button,
}

impl ComfortPopover {
    pub fn new(init_brightness: f64, init_contrast: f64) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(14)
            .margin_bottom(14)
            .margin_start(14)
            .margin_end(14)
            .width_request(296)
            .build();

        let heading = |text: &str| {
            gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .css_classes(["heading"])
                .build()
        };

        // ---- Page layout
        root.append(&heading("Page Layout"));
        let layout_box = gtk::Box::builder().css_classes(["linked"]).homogeneous(true).build();
        for (label, target, tip) in [
            ("Scroll", "continuous", "Continuous single column"),
            ("Book", "twopage", "Two-page spread"),
            ("Single", "singlepage", "One page at a time"),
        ] {
            let b = gtk::ToggleButton::builder().label(label).tooltip_text(tip).build();
            b.set_action_name(Some("win.layout"));
            b.set_action_target_value(Some(&target.to_variant()));
            layout_box.append(&b);
        }
        root.append(&layout_box);

        let cover_chk = gtk::CheckButton::builder()
            .label("Cover page alone")
            .tooltip_text("Show page 1 alone in two-page spread")
            .build();
        cover_chk.set_action_name(Some("win.cover-page"));
        root.append(&cover_chk);

        let crop_chk = gtk::CheckButton::builder()
            .label("Crop blank margins")
            .tooltip_text("Auto-trim page margins (Ctrl+Shift+M)")
            .build();
        crop_chk.set_action_name(Some("win.crop-margins"));
        root.append(&crop_chk);

        let rot_row = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        rot_row.append(&gtk::Label::builder().label("Rotate").xalign(0.0).hexpand(true).build());
        let rot_box = gtk::Box::builder().css_classes(["linked"]).build();
        let rot_ccw = gtk::Button::builder()
            .icon_name("object-rotate-left-symbolic")
            .tooltip_text("Rotate counterclockwise (Ctrl+Shift+R)")
            .build();
        rot_ccw.set_action_name(Some("win.rotate-ccw"));
        let rot_cw = gtk::Button::builder()
            .icon_name("object-rotate-right-symbolic")
            .tooltip_text("Rotate clockwise (Ctrl+R)")
            .build();
        rot_cw.set_action_name(Some("win.rotate-cw"));
        rot_box.append(&rot_ccw);
        rot_box.append(&rot_cw);
        rot_row.append(&rot_box);
        root.append(&rot_row);

        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        // ---- Theme & comfort
        root.append(&heading("Theme"));
        let theme_box = gtk::Box::builder().css_classes(["linked"]).homogeneous(true).build();
        for (label, target) in [
            ("Auto", "auto"),
            ("Light", "light"),
            ("Sepia", "sepia"),
            ("Dark", "dark"),
        ] {
            let b = gtk::ToggleButton::builder().label(label).build();
            b.set_action_name(Some("win.theme"));
            b.set_action_target_value(Some(&target.to_variant()));
            theme_box.append(&b);
        }
        root.append(&theme_box);

        let fmt_brightness = |v: f64| {
            let p = (v * 100.0).round() as i32;
            if p > 0 { format!("+{p}%") } else { format!("{p}%") }
        };
        let b_init = init_brightness.clamp(-0.30, 0.30);
        let b_hdr = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        b_hdr.append(&gtk::Label::builder().label("Brightness").xalign(0.0).hexpand(true).build());
        let b_val = gtk::Label::builder()
            .label(fmt_brightness(b_init))
            .xalign(1.0)
            .css_classes(["dim-label", "numeric"])
            .build();
        b_hdr.append(&b_val);
        root.append(&b_hdr);
        let brightness = gtk::Scale::with_range(gtk::Orientation::Horizontal, -0.30, 0.30, 0.01);
        brightness.set_increments(0.01, 0.05);
        brightness.set_round_digits(2);
        brightness.set_value(b_init);
        brightness.set_hexpand(true);
        brightness.set_draw_value(false);
        brightness.add_mark(0.0, gtk::PositionType::Bottom, None);
        brightness.connect_value_changed(move |sc| b_val.set_text(&fmt_brightness(sc.value())));
        root.append(&brightness);

        let fmt_contrast = |v: f64| format!("{:.0}%", (v * 100.0).round());
        let c_init = init_contrast.clamp(0.50, 1.50);
        let c_hdr = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        c_hdr.append(&gtk::Label::builder().label("Contrast").xalign(0.0).hexpand(true).build());
        let c_val = gtk::Label::builder()
            .label(fmt_contrast(c_init))
            .xalign(1.0)
            .css_classes(["dim-label", "numeric"])
            .build();
        c_hdr.append(&c_val);
        root.append(&c_hdr);
        let contrast = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.50, 1.50, 0.02);
        contrast.set_increments(0.02, 0.10);
        contrast.set_round_digits(2);
        contrast.set_value(c_init);
        contrast.set_hexpand(true);
        contrast.set_draw_value(false);
        contrast.add_mark(1.0, gtk::PositionType::Bottom, None);
        contrast.connect_value_changed(move |sc| c_val.set_text(&fmt_contrast(sc.value())));
        root.append(&contrast);

        let reset_btn = gtk::Button::builder()
            .label("Reset Brightness & Contrast")
            .halign(gtk::Align::End)
            .css_classes(["flat"])
            .build();
        root.append(&reset_btn);

        let popover = gtk::Popover::builder().child(&root).build();
        popover.add_css_class("comfort-popover");
        Self { popover, brightness, contrast, reset_btn }
    }
}
