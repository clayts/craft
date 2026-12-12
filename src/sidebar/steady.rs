//! A holder for what is beside the sidebar that keeps it as wide as it will
//! be, or was, while the sidebar slides in or out, rather than making it a
//! little narrower or wider at every step. Text views lay out their lines
//! anew at each width, which is too slow to keep up with the sidebar, and
//! makes wrapped lines jump about as they go.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;

mod imp {
    use std::cell::OnceCell;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{glib, graphene, gsk};

    #[derive(Default)]
    pub struct Steady {
        pub(super) child: OnceCell<gtk::Widget>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Steady {
        const NAME: &'static str = "CraftSteady";
        type Type = super::Steady;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Steady {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // What is wider than the room for it is cut off at its edge.
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }

        fn dispose(&self) {
            if let Some(child) = self.child.get() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Steady {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.child
                .get()
                .map_or(gtk::SizeRequestMode::ConstantSize, WidgetExt::request_mode)
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.child
                .get()
                .map_or((0, 0, -1, -1), |child| child.measure(orientation, for_size))
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let Some(child) = self.child.get() else {
                return;
            };
            let steady = self.obj().steady_width(width);
            // Against the sidebar, at the start, so that it moves with the
            // sidebar's edge, the far end hidden until the sidebar has gone.
            let transform = (steady > width && self.obj().direction() == gtk::TextDirection::Rtl)
                .then(|| {
                    #[expect(clippy::cast_precision_loss, reason = "widths are small")]
                    let x = (width - steady) as f32;
                    gsk::Transform::new().translate(&graphene::Point::new(x, 0.0))
                });
            child.allocate(steady, height, baseline, transform);
        }
    }
}

glib::wrapper! {
    pub struct Steady(ObjectSubclass<imp::Steady>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Steady {
    /// Holds `child`, beside the sidebar of the split view it is put in.
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let steady: Self = glib::Object::new();
        child.set_parent(&steady);
        (steady.imp().child.set(child.clone().upcast()))
            .unwrap_or_else(|_| unreachable!("a holder is made with its child"));
        steady
    }

    /// How wide to make the child, given `width` for it: as wide as with the
    /// sidebar hidden while the sidebar is between shown and hidden, or
    /// `width` once it is one or the other.
    fn steady_width(&self, width: i32) -> i32 {
        let Some(split_view) = self
            .ancestor(adw::OverlaySplitView::static_type())
            .and_downcast::<adw::OverlaySplitView>()
        else {
            return width;
        };
        // Over the content, rather than beside it, the sidebar leaves it
        // its width as it moves.
        if split_view.is_collapsed() {
            return width;
        }
        let (Some(content), Some(sidebar)) = (split_view.content(), split_view.sidebar()) else {
            return width;
        };
        // The content is as wide as the split view with the sidebar hidden,
        // and narrower by the sidebar's width with it shown, which is the
        // sidebar's width even as it slides, as the split view moves it
        // rather than narrowing it.
        let full = split_view.width();
        let shown = content.width();
        if shown >= full || shown <= full - sidebar.width() {
            return width;
        }
        width + full - shown
    }
}
