//! Container for the document panes: shows one tab, or up to three side by
//! side with draggable dividers. Hidden tabs stay children but are not laid out.

use super::split::{self, DIVIDER, MIN_PANE};
use gtk::subclass::prelude::*;
use gtk::{glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type ResizedCb = Rc<dyn Fn(&[f64])>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SplitView {
        /// Panes on screen, left to right.
        pub shown: RefCell<Vec<gtk::Widget>>,
        pub widths: RefCell<Vec<f64>>,
        pub dividers: RefCell<Vec<gtk::Box>>,
        /// Marks where a dragged tab would go.
        pub hint: gtk::Box,
        pub hint_at: Cell<Option<(usize, bool)>>,
        /// Divider being dragged and the widths when that started.
        pub drag: RefCell<Option<(usize, Vec<f64>)>>,
        pub on_resized: RefCell<Option<ResizedCb>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SplitView {
        const NAME: &'static str = "PdfvSplitView";
        type Type = super::SplitView;
        type ParentType = gtk::Widget;
        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("splitview");
        }
    }

    impl ObjectImpl for SplitView {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for SplitView {
        fn measure(&self, o: gtk::Orientation, _for: i32) -> (i32, i32, i32, i32) {
            // Every visible child has to be measured before it is allocated.
            for c in self.dividers.borrow().iter().chain([&self.hint]).filter(|c| c.is_visible()) {
                c.measure(o, -1);
            }
            let sizes: Vec<(i32, i32)> = self.shown.borrow().iter().map(|p| p.measure(o, -1)).map(|m| (m.0, m.1)).collect();
            if o == gtk::Orientation::Vertical {
                let (min, nat) = sizes.iter().fold((0, 0), |a, s| (a.0.max(s.0), a.1.max(s.1)));
                return (min, nat, -1, -1);
            }
            let gaps = DIVIDER * (sizes.len() as i32 - 1).max(0);
            let min = sizes.iter().map(|s| if sizes.len() > 1 { s.0.max(MIN_PANE) } else { s.0 }).sum::<i32>() + gaps;
            let nat = sizes.iter().map(|s| s.1).sum::<i32>() + gaps;
            (min, nat.max(min), -1, -1)
        }

        fn size_allocate(&self, w: i32, h: i32, _b: i32) {
            let spans = self.obj().spans(w);
            for (p, &(x, pw)) in self.shown.borrow().iter().zip(&spans) {
                p.size_allocate(&gtk::Allocation::new(x, 0, pw, h), -1);
            }
            for (d, &(x, pw)) in self.dividers.borrow().iter().zip(&spans).filter(|(d, _)| d.is_visible()) {
                d.size_allocate(&gtk::Allocation::new(x + pw, 0, DIVIDER, h), -1);
            }
            if let Some((i, before)) = self.hint_at.get()
                && let Some(&(x, pw)) = spans.get(i)
            {
                let half = pw / 2;
                self.hint.size_allocate(&gtk::Allocation::new(if before { x } else { x + pw - half }, 0, half, h), -1);
            }
        }
    }
}

glib::wrapper! {
    pub struct SplitView(ObjectSubclass<imp::SplitView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for SplitView {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl SplitView {
    fn setup(&self) {
        self.set_hexpand(true);
        self.set_vexpand(true);
        self.set_overflow(gtk::Overflow::Hidden);
        let imp = self.imp();
        for _ in 1..split::MAX_PANES {
            let d = gtk::Box::builder().css_classes(["split-divider"]).visible(false).tooltip_text("Drag to resize, double-click for equal widths").build();
            d.set_cursor_from_name(Some("col-resize"));
            let click = gtk::GestureClick::new();
            let w = self.downgrade();
            click.connect_pressed(move |_, n, _, _| {
                if let Some(v) = w.upgrade().filter(|_| n == 2) {
                    v.imp().drag.take(); // this press is no drag
                    v.equalize();
                }
            });
            d.add_controller(click);
            d.set_parent(self);
            imp.dividers.borrow_mut().push(d);
        }
        imp.hint.add_css_class("split-drop");
        imp.hint.set_visible(false);
        imp.hint.set_can_target(false);
        imp.hint.set_parent(self);

        // The gesture sits here and not on the divider, so that its
        // coordinates don't move along with the divider.
        let drag = gtk::GestureDrag::builder().button(1).propagation_phase(gtk::PropagationPhase::Capture).build();
        let w = self.downgrade();
        drag.connect_drag_begin(move |g, x, _| {
            let Some(v) = w.upgrade() else { return };
            let x = x as i32;
            let spans = v.spans(v.width());
            match (1..spans.len()).find(|&i| (spans[i].0 - DIVIDER..spans[i].0).contains(&x)) {
                Some(i) => *v.imp().drag.borrow_mut() = Some((i - 1, v.imp().widths.borrow().clone())),
                None => {
                    g.set_state(gtk::EventSequenceState::Denied);
                }
            }
        });
        let w = self.downgrade();
        drag.connect_drag_update(move |g, dx, _| {
            let Some(v) = w.upgrade() else { return };
            let Some((i, start)) = v.imp().drag.borrow().clone() else { return };
            if dx.abs() <= 2.0 && *v.imp().widths.borrow() == start {
                return; // maybe a double click
            }
            g.set_state(gtk::EventSequenceState::Claimed);
            let avail = (v.width() - DIVIDER * (start.len() as i32 - 1)).max(1) as f64;
            v.resized(split::drag_divider(&start, i, dx / avail, MIN_PANE as f64 / avail));
        });
        let w = self.downgrade();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(v) = w.upgrade() {
                v.imp().drag.take();
            }
        });
        self.add_controller(drag);
    }

    /// Called with the new widths whenever the user resizes panes.
    pub fn connect_resized(&self, f: impl Fn(&[f64]) + 'static) {
        *self.imp().on_resized.borrow_mut() = Some(Rc::new(f));
    }

    fn resized(&self, widths: Vec<f64>) {
        *self.imp().widths.borrow_mut() = widths.clone();
        self.queue_allocate();
        let cb = self.imp().on_resized.borrow().clone();
        if let Some(cb) = cb {
            cb(&widths);
        }
    }

    pub fn equalize(&self) {
        let n = self.imp().shown.borrow().len();
        self.resized(vec![1.0 / n.max(1) as f64; n]);
    }

    fn spans(&self, total: i32) -> Vec<(i32, i32)> {
        let shown = self.imp().shown.borrow();
        let mins: Vec<i32> = shown.iter().map(|p| p.measure(gtk::Orientation::Horizontal, -1).0.max(MIN_PANE)).collect();
        split::spans(total, &self.imp().widths.borrow(), &mins)
    }

    pub fn add(&self, pane: &impl IsA<gtk::Widget>) {
        pane.set_visible(false);
        pane.insert_before(self, self.imp().dividers.borrow().first()); // below the drop hint
    }

    pub fn remove(&self, pane: &impl IsA<gtk::Widget>) {
        self.imp().shown.borrow_mut().retain(|p| p != pane.upcast_ref::<gtk::Widget>());
        pane.unparent();
    }

    /// Show exactly these panes, left to right.
    pub fn show(&self, panes: Vec<gtk::Widget>, widths: Vec<f64>) {
        let imp = self.imp();
        let old = imp.shown.replace(panes.clone());
        *imp.widths.borrow_mut() = widths;
        for p in old.iter().filter(|p| !panes.contains(p)) {
            p.set_visible(false);
        }
        for p in &panes {
            p.set_visible(true);
        }
        for (i, d) in imp.dividers.borrow().iter().enumerate() {
            d.set_visible(i + 1 < panes.len());
        }
        self.queue_resize();
    }

    /// Pane under `x` and whether that is its left half.
    pub fn pane_at(&self, x: f64) -> Option<(usize, bool)> {
        let spans = self.spans(self.width());
        let i = spans.iter().rposition(|s| s.0 as f64 <= x)?;
        Some((i, x < spans[i].0 as f64 + spans[i].1 as f64 / 2.0))
    }

    /// Mark the half of a pane a dragged tab would take.
    pub fn set_hint(&self, at: Option<(usize, bool)>) {
        if self.imp().hint_at.replace(at) != at {
            self.imp().hint.set_visible(at.is_some());
            self.queue_allocate();
        }
    }
}
