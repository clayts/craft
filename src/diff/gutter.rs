//! The diff tab's gutter: beside each hunk's header, and beside a changed
//! line as the pointer is over it, a group of buttons, as linked buttons
//! are: one to stage its changes, or unstage them if all are staged, one to
//! discard them, which turns red as it is clicked, and discards them if it
//! is clicked again, and one to go to them in their file.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};
use sourceview::prelude::*;

use super::Diff;
use crate::ui::{DISCARD_ICON, GO_TO_ICON, STAGE_ICON, UNSTAGE_ICON};

/// Which of the buttons a renderer draws, in the order they show.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Stage,
    Discard,
    GoTo,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Stage, Self::Discard, Self::GoTo];
}

/// How wide each button is, how far the first is from the gutter's edge,
/// how tall they are, and how round, and their icons' size.
const WIDTH: f32 = 22.0;
const INSET: f32 = 4.0;
const HEIGHT: f32 = 18.0;
const RADIUS: f32 = 5.0;
const ICON: f32 = 16.0;
const ICON_PIXELS: i32 = 16;

mod imp {
    use std::cell::Cell;

    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib};
    use sourceview::subclass::prelude::*;

    use super::super::Diff;
    use super::super::model::Check;
    use super::{INSET, Kind, WIDTH};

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
        #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let width = if self.kind.get() == Kind::Stage {
                WIDTH + INSET
            } else {
                WIDTH
            } as i32;
            match orientation {
                gtk::Orientation::Horizontal => (width, width, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }
    }

    impl GutterRendererImpl for Control {
        fn query_activatable(&self, iter: &gtk::TextIter, _: &gdk::Rectangle) -> bool {
            (self.diff.upgrade())
                .and_then(|diff| diff.controls(iter.line()))
                .is_some()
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
            let kind = self.kind.get();
            let Some(check) = diff.controls(at) else {
                return;
            };
            let obj = self.obj();
            obj.draw(
                snapshot,
                line,
                &Look {
                    icon: match kind {
                        Kind::Stage if check == Check::On => super::UNSTAGE_ICON,
                        Kind::Stage => super::STAGE_ICON,
                        Kind::Discard => super::DISCARD_ICON,
                        Kind::GoTo => super::GO_TO_ICON,
                    },
                    over: diff.is_pointer_over(&*obj, at),
                    armed: kind == Kind::Discard && diff.is_armed(at),
                },
            );
        }
    }

    /// How a button looks: its icon, whether the pointer is over it, and
    /// whether it has been clicked once, to be clicked again.
    pub(super) struct Look {
        pub icon: &'static str,
        pub over: bool,
        pub armed: bool,
    }
}

glib::wrapper! {
    pub struct Control(ObjectSubclass<imp::Control>)
        @extends sourceview::GutterRenderer, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Control {
    /// A renderer of `kind`'s buttons, for `diff`'s lines.
    pub fn new(diff: &Diff, kind: Kind) -> Self {
        let control: Self = glib::Object::builder()
            .property("xalign", 0.0f32)
            .property("yalign", 0.5f32)
            .build();
        control.imp().kind.set(kind);
        control.imp().diff.set(Some(diff));
        if kind == Kind::Discard {
            // Its colour as it is clicked once: a destructive button's.
            control.add_css_class("diff-discard");
        }
        control
    }

    /// Which of the buttons it draws.
    pub fn kind(&self) -> Kind {
        self.imp().kind.get()
    }

    /// Draws a button by `line`, as a button in a group is, looking as
    /// `look` says: in the text's colour, faintly filled with it, more so
    /// if the pointer is over it, or if clicked once, a destructive
    /// button's colour. Each but the first overlaps the one before by a
    /// pixel, as linked buttons do, where their fills darken to a line.
    fn draw(&self, snapshot: &gtk::Snapshot, line: u32, look: &imp::Look) {
        let color = if look.armed {
            self.color()
        } else {
            // The text's, as a button's is, not the gutter's fainter one.
            self.view().color()
        };
        let mut fill = color;
        fill.set_alpha(match (look.armed, look.over) {
            (true, true) => 0.2,
            (false, false) => 0.1,
            _ => 0.15,
        });
        let (x, y) = self.align_cell(line, WIDTH, HEIGHT);
        let (x, width) = if self.kind() == Kind::Stage {
            (x + INSET, WIDTH)
        } else {
            (x - 1.0, WIDTH + 1.0)
        };
        let rect = graphene::Rect::new(x, y, width, HEIGHT);
        let round = graphene::Size::new(RADIUS, RADIUS);
        let square = graphene::Size::zero();
        // Rounded at the group's ends.
        let (left, right) = (
            if self.kind() == Kind::Stage {
                round
            } else {
                square
            },
            if self.kind() == Kind::GoTo {
                round
            } else {
                square
            },
        );
        let corners = gsk::RoundedRect::new(rect, left, right, right, left);
        snapshot.push_rounded_clip(&corners);
        snapshot.append_color(&fill, &rect);
        snapshot.pop();
        let icon = gtk::IconTheme::for_display(&self.display()).lookup_icon(
            look.icon,
            &[],
            ICON_PIXELS,
            self.scale_factor(),
            self.direction(),
            gtk::IconLookupFlags::empty(),
        );
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            x + (width - ICON) / 2.0,
            y + (HEIGHT - ICON) / 2.0,
        ));
        icon.snapshot_symbolic(snapshot, ICON.into(), ICON.into(), &[color]);
        snapshot.restore();
    }
}
