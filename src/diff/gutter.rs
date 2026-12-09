//! The diff tab's gutter: beside each hunk's header, and beside a changed
//! line as the pointer is over it, a box ticked if its changes are staged,
//! to tick, to stage them, or untick, to unstage them, and a button to
//! discard them.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use sourceview::prelude::*;

use super::Diff;
use super::model::Check;

/// Which of the controls a renderer draws.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Check,
    Discard,
}

/// How wide the gutter is for each control, and how big the box is.
const WIDTH: i32 = 24;
const BOX: f32 = 14.0;
const ICON: f32 = 16.0;
const ICON_PIXELS: i32 = 16;

mod imp {
    use std::cell::Cell;

    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib};
    use sourceview::subclass::prelude::*;

    use super::super::Diff;
    use super::{Kind, WIDTH};

    #[derive(Default)]
    pub struct Control {
        pub(super) kind: Cell<Kind>,
        pub(super) diff: glib::WeakRef<Diff>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Control {
        const NAME: &'static str = "CraftDiffControl";
        type Type = super::Control;
        type ParentType = sourceview::GutterRenderer;
    }

    impl ObjectImpl for Control {}

    impl WidgetImpl for Control {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (WIDTH, WIDTH, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }
    }

    impl GutterRendererImpl for Control {
        fn query_activatable(&self, iter: &gtk::TextIter, _: &gdk::Rectangle) -> bool {
            (self.diff.upgrade()).is_some_and(|diff| diff.control(iter.line()).is_some())
        }

        fn activate(
            &self,
            iter: &gtk::TextIter,
            _: &gdk::Rectangle,
            button: u32,
            _: gdk::ModifierType,
            _: i32,
        ) {
            if let Some(diff) = self
                .diff
                .upgrade()
                .filter(|_| button == gdk::BUTTON_PRIMARY)
            {
                diff.activate(iter.line(), self.kind.get());
            }
        }

        fn snapshot_line(&self, snapshot: &gtk::Snapshot, _: &sourceview::GutterLines, line: u32) {
            let Some(diff) = self.diff.upgrade() else {
                return;
            };
            let Ok(at) = i32::try_from(line) else {
                return;
            };
            let Some(check) = diff.control(at) else {
                return;
            };
            let obj = self.obj();
            match self.kind.get() {
                Kind::Check => obj.draw_check(snapshot, line, check),
                Kind::Discard => obj.draw_discard(snapshot, line, diff.is_pointer_over(&*obj, at)),
            }
        }
    }
}

glib::wrapper! {
    pub struct Control(ObjectSubclass<imp::Control>)
        @extends sourceview::GutterRenderer, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Control {
    /// A renderer of `kind`'s controls, for `diff`'s lines.
    pub fn new(diff: &Diff, kind: Kind) -> Self {
        let control: Self = glib::Object::builder()
            .property("xalign", 0.5f32)
            .property("yalign", 0.5f32)
            .build();
        control.imp().kind.set(kind);
        control.imp().diff.set(Some(diff));
        if kind == Kind::Discard {
            // Its colour, as the pointer is over it.
            control.add_css_class("error");
        }
        control
    }

    /// Draws a box like a check button's, by `line`, ticked as `check` is.
    fn draw_check(&self, snapshot: &gtk::Snapshot, line: u32, check: Check) {
        let (x, y) = self.align_cell(line, BOX, BOX);
        let rect = graphene::Rect::new(x, y, BOX, BOX);
        let rounded = gsk::RoundedRect::from_rect(rect, 3.0);
        if check == Check::Off {
            let mut color = self.color();
            color.set_alpha(color.alpha() * 0.45);
            snapshot.append_border(&rounded, &[1.5; 4], &[color; 4]);
            return;
        }
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&adw::StyleManager::default().accent_color_rgba(), &rect);
        snapshot.pop();
        let white = gdk::RGBA::WHITE;
        if check == Check::Mixed {
            let bar = graphene::Rect::new(x + 3.5, y + 6.25, BOX - 7.0, 1.5);
            snapshot.append_color(&white, &bar);
            return;
        }
        let tick = gsk::PathBuilder::new();
        tick.move_to(x + 3.5, y + 7.25);
        tick.line_to(x + 6.0, y + 9.75);
        tick.line_to(x + 10.5, y + 4.5);
        let stroke = gsk::Stroke::new(2.0);
        stroke.set_line_cap(gsk::LineCap::Round);
        stroke.set_line_join(gsk::LineJoin::Round);
        snapshot.append_stroke(&tick.to_path(), &stroke, &white);
    }

    /// Draws a bin by `line`, in the colour of an error if the pointer is
    /// `over` it, or else faintly.
    fn draw_discard(&self, snapshot: &gtk::Snapshot, line: u32, over: bool) {
        let icon = gtk::IconTheme::for_display(&self.display()).lookup_icon(
            "user-trash-symbolic",
            &[],
            ICON_PIXELS,
            self.scale_factor(),
            self.direction(),
            gtk::IconLookupFlags::empty(),
        );
        let color = if over {
            self.color()
        } else {
            let mut color = self.parent().map_or(self.color(), |parent| parent.color());
            color.set_alpha(color.alpha() * 0.6);
            color
        };
        let (x, y) = self.align_cell(line, ICON, ICON);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x, y));
        icon.snapshot_symbolic(snapshot, ICON.into(), ICON.into(), &[color]);
        snapshot.restore();
    }
}
