//! The view of a diff: a source view that draws a rule after each hunk's
//! header, across to its right edge.

use gtk::prelude::*;
use gtk::{glib, graphene};

mod imp {
    use gtk::glib;
    use gtk::subclass::prelude::*;
    use sourceview::subclass::prelude::*;

    #[derive(Default)]
    pub struct View;

    #[glib::object_subclass]
    impl ObjectSubclass for View {
        const NAME: &'static str = "CraftDiffView";
        type Type = super::View;
        type ParentType = sourceview::View;
    }

    impl ObjectImpl for View {}
    impl WidgetImpl for View {}
    impl ViewImpl for View {}

    impl TextViewImpl for View {
        fn snapshot_layer(&self, layer: gtk::TextViewLayer, snapshot: gtk::Snapshot) {
            self.parent_snapshot_layer(layer, snapshot.clone());
            if layer == gtk::TextViewLayer::BelowText {
                self.obj().draw_rules(&snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct View(ObjectSubclass<imp::View>)
        @extends sourceview::View, gtk::TextView, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Scrollable;
}

impl Default for View {
    fn default() -> Self {
        glib::Object::new()
    }
}

/// How far a rule is from the header before it, and from the edge.
const GAP: f32 = 12.0;

impl View {
    /// Draws, in buffer coordinates, a faint rule from the end of each
    /// header showing, tagged `hunk` or `hunk-unstaged`, across to the
    /// right, through its middle, in the colour the configuration sets, or
    /// else the text's.
    #[expect(clippy::cast_precision_loss, reason = "pixels fit")]
    fn draw_rules(&self, snapshot: &gtk::Snapshot) {
        let buffer = self.buffer();
        let table = buffer.tag_table();
        let tags: Vec<gtk::TextTag> = ["hunk", "hunk-unstaged"]
            .into_iter()
            .filter_map(|name| table.lookup(name))
            .collect();
        let visible = self.visible_rect();
        let bottom = visible.y() + visible.height();
        let right = (visible.x() + visible.width()) as f32 - GAP;
        let dark = adw::StyleManager::default().is_dark();
        let color =
            crate::config::color(crate::config::get().theme.colors.diff.rule.as_ref(), dark)
                .unwrap_or_else(|| {
                    let mut color = self.color();
                    color.set_alpha(color.alpha() * 0.15);
                    color
                });
        let (mut line, _) = self.line_at_y(visible.y());
        loop {
            let (top, _) = self.line_yrange(&line);
            if top > bottom {
                break;
            }
            if tags.iter().any(|tag| line.has_tag(tag)) {
                let mut end = line;
                end.forward_to_line_end();
                let at = self.iter_location(&end);
                let left = at.x() as f32 + GAP;
                let middle = at.y() as f32 + at.height() as f32 / 2.0;
                if left < right {
                    let rule = graphene::Rect::new(left, middle.floor(), right - left, 1.0);
                    snapshot.append_color(&color, &rule);
                }
            }
            if !line.forward_line() {
                break;
            }
        }
    }
}
