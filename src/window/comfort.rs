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
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .width_request(250)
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

        let b_row = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        b_row.append(&gtk::Label::builder().label("Brightness").xalign(0.0).width_chars(10).build());
        let brightness = gtk::Scale::with_range(gtk::Orientation::Horizontal, -0.30, 0.30, 0.02);
        brightness.set_value(init_brightness.clamp(-0.30, 0.30));
        brightness.set_hexpand(true);
        brightness.set_draw_value(false);
        brightness.add_mark(0.0, gtk::PositionType::Bottom, None);
        b_row.append(&brightness);
        root.append(&b_row);

        let c_row = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        c_row.append(&gtk::Label::builder().label("Contrast").xalign(0.0).width_chars(10).build());
        let contrast = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.50, 1.50, 0.05);
        contrast.set_value(init_contrast.clamp(0.50, 1.50));
        contrast.set_hexpand(true);
        contrast.set_draw_value(false);
        contrast.add_mark(1.0, gtk::PositionType::Bottom, None);
        c_row.append(&contrast);
        root.append(&c_row);

        let reset_btn = gtk::Button::builder()
            .label("Reset Brightness & Contrast")
            .halign(gtk::Align::End)
            .css_classes(["flat"])
            .build();
        root.append(&reset_btn);

        let popover = gtk::Popover::builder().child(&root).build();
        Self { popover, brightness, contrast, reset_btn }
    }
}
