//! A tab showing how a file has changed, as git says: from HEAD to the
//! work tree, in hunks, the lines added and removed each on a colour of
//! its own, with a gutter of boxes to tick, to stage a hunk, or a line, or
//! untick, to unstage it, and buttons to discard it.

mod gutter;
mod model;
mod view;

use std::path::{Path, PathBuf};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use sourceview::prelude::*;

use self::gutter::{Control, Kind};
use self::model::{Action, Check, Content, Row, Shown, Writes};
use crate::git;
use crate::window::Window;

/// Which work tree a diff is in, and where its file was before.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// The top of the work tree.
    pub top: PathBuf,
    /// The path the file had, from the top, if renamed in the index.
    pub from: Option<PathBuf>,
}

mod imp {
    use std::cell::{Cell, RefCell};
    use std::marker::PhantomData;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use super::Target;
    use super::gutter::Control;
    use super::model::Shown;
    use super::view::View;
    use crate::ui::{Latest, display_name};

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::Diff)]
    pub struct Diff {
        /// The file whose changes it shows.
        #[property(get = Self::file, set = Self::set_file, type = gio::File)]
        file: RefCell<Option<gio::File>>,
        /// The file's name, and that it shows its changes.
        #[property(get = Self::title, type = String)]
        title: PhantomData<String>,
        pub(super) target: RefCell<Target>,
        /// The changes, or that there are none.
        pub(super) stack: gtk::Stack,
        pub(super) none: adw::StatusPage,
        pub(super) view: View,
        pub(super) buffer: sourceview::Buffer,
        pub(super) loading: Latest,
        /// What it shows, and the changes, if they can be staged by line.
        pub(super) shown: RefCell<Option<Shown>>,
        /// The line the pointer is over, and where it is across the view.
        pub(super) pointer: Cell<Option<(i32, f32)>>,
        /// The gutter's boxes and buttons.
        pub(super) controls: RefCell<Vec<Control>>,
        /// The line whose button to discard was clicked, turning it red, to
        /// discard its changes if clicked again.
        pub(super) armed: Cell<Option<i32>>,
        /// Whether git is writing changes, which others then wait for.
        pub(super) writing: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Diff {
        const NAME: &'static str = "CraftDiff";
        type Type = super::Diff;
        type ParentType = adw::Bin;
    }

    #[glib::derived_properties]
    impl ObjectImpl for Diff {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().build();
        }
    }

    impl WidgetImpl for Diff {}
    impl BinImpl for Diff {}

    impl Diff {
        fn file(&self) -> gio::File {
            (self.file.borrow().clone()).expect("diffs are made with a file")
        }

        /// Shows `file`'s changes from now on, as it is moved, or another
        /// file's are to show.
        fn set_file(&self, file: gio::File) {
            self.file.replace(Some(file));
            let obj = self.obj();
            obj.notify_title();
            obj.reload();
        }

        fn title(&self) -> String {
            let name = self.file.borrow().as_ref().map(display_name);
            format!("{} (Changes)", name.unwrap_or_default())
        }
    }
}

glib::wrapper! {
    pub struct Diff(ObjectSubclass<imp::Diff>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// The colours of the lines added and removed, and of hunks' headers: of
/// their text, in the light style and the dark, and behind them, if any.
const COLORS: [(&str, &str, &str, Option<&str>); 3] = [
    (
        "added",
        "#26a269",
        "#8ff0a4",
        Some("rgba(46, 194, 126, 0.16)"),
    ),
    (
        "removed",
        "#c01c28",
        "#ff7b63",
        Some("rgba(224, 27, 36, 0.14)"),
    ),
    ("hunk", "#77767b", "#9a9996", None),
];

impl Diff {
    /// A tab showing the changes to `file` in `target`'s work tree.
    pub fn new(file: &gio::File, target: Target) -> Self {
        let diff: Self = glib::Object::new();
        diff.imp().target.replace(target);
        diff.set_file(file);
        diff
    }

    /// Shows the changes to `file` in `target`'s work tree, in place of
    /// those it showed.
    pub fn retarget(&self, file: &gio::File, target: Target) {
        self.imp().target.replace(target);
        self.set_file(file);
    }

    /// Whether it shows `file`'s changes.
    pub fn shows(&self, file: &gio::File) -> bool {
        self.file().equal(file)
    }

    fn build(&self) {
        let imp = self.imp();
        let buffer = &imp.buffer;
        adw::StyleManager::default()
            .bind_property("dark", buffer, "style-scheme")
            .transform_to(|_, dark| crate::scheme::for_style(dark))
            .sync_create()
            .build();
        for (name, _, _, background) in COLORS {
            let tag = gtk::TextTag::new(Some(name));
            if let Some(background) = background {
                let background = gdk::RGBA::parse(background).expect("the colours parse");
                tag.set_paragraph_background_rgba(Some(&background));
            }
            if name == "hunk" {
                // Apart from the hunk before.
                tag.set_pixels_above_lines(6);
            }
            buffer.tag_table().add(&tag);
        }
        let style = adw::StyleManager::default();
        style.connect_dark_notify(glib::clone!(
            #[weak]
            buffer,
            move |style| color_tags(&buffer, style.is_dark())
        ));
        color_tags(buffer, style.is_dark());

        let view = &imp.view;
        view.set_buffer(Some(buffer));
        view.set_monospace(true);
        view.set_editable(false);
        view.set_top_margin(6);
        view.set_bottom_margin(6);
        // Clear of the gutter's buttons.
        view.set_left_margin(8);
        view.set_right_margin(6);
        let gutter = ViewExt::gutter(view, gtk::TextWindowType::Left);
        for (position, kind) in (0..).zip(Kind::ALL) {
            let control = Control::new(self, kind);
            gutter.insert(&control, position);
            imp.controls.borrow_mut().push(control);
        }
        // The pointer's line, for its controls to show.
        let motion = gtk::EventControllerMotion::new();
        let point = glib::clone!(
            #[weak(rename_to = diff)]
            self,
            move |_: &gtk::EventControllerMotion, x: f64, y: f64| diff.point(Some((x, y)))
        );
        motion.connect_enter(point.clone());
        motion.connect_motion(point);
        motion.connect_leave(glib::clone!(
            #[weak(rename_to = diff)]
            self,
            move |_| diff.point(None)
        ));
        view.add_controller(motion);

        imp.none.set_title("No Changes");
        imp.none.set_icon_name(Some("object-select-symbolic"));
        imp.stack.add_named(&imp.none, Some("none"));
        imp.stack.add_named(
            &gtk::ScrolledWindow::builder().child(view).build(),
            Some("diff"),
        );
        self.set_child(Some(&imp.stack));
        self.add_css_class("view");
        // Shown anew as it shows, as it is not while hidden.
        self.connect_map(Self::reload);
    }

    /// The file's path from the top of its work tree, and the tree's top.
    fn path(&self) -> Option<(PathBuf, PathBuf)> {
        let top = self.imp().target.borrow().top.clone();
        let path = (gio::File::for_path(&top))
            .relative_path(&self.file())
            .filter(|_| !top.as_os_str().is_empty())?;
        Some((top, path))
    }

    /// Asks git again for the changes, if it shows, as it is asked whenever
    /// it comes to.
    pub fn reload(&self) {
        if !self.is_mapped() {
            return;
        }
        let Some((top, path)) = self.path() else {
            return;
        };
        let from = self.imp().target.borrow().from.clone();
        let diff = self.downgrade();
        self.imp().loading.run(async move {
            let result = git::file_diffs(&top, &path, from.as_deref()).await;
            if let Some(diff) = diff.upgrade() {
                diff.show(result.map(Shown::of));
            }
        });
    }

    /// Shows the changes that git gave, or that it failed.
    fn show(&self, result: Result<Shown, String>) {
        let imp = self.imp();
        let shown = match result {
            Ok(shown) => shown,
            Err(err) => {
                imp.none.set_title("Could Not Show Changes");
                imp.none.set_description(Some(&err));
                imp.stack.set_visible_child_name("none");
                imp.shown.take();
                return;
            }
        };
        if shown.text.is_empty() {
            imp.none.set_title("No Changes");
            imp.none.set_description(None);
            imp.stack.set_visible_child_name("none");
            imp.shown.take();
            return;
        }
        // Where it was scrolled to, kept as it is shown anew.
        let scrolled = imp.view.vadjustment().map(|adjustment| adjustment.value());
        let buffer = &imp.buffer;
        if buffer.text(&buffer.start_iter(), &buffer.end_iter(), true) != shown.text {
            buffer.set_text(&shown.text);
            imp.armed.take();
        }
        buffer.remove_all_tags(&buffer.start_iter(), &buffer.end_iter());
        for (line, row) in (0..).zip(&shown.rows) {
            let tag = match (*row, &shown.model) {
                (Row::Header(_), _) => Some("hunk"),
                (Row::Line(at), Some(model)) => {
                    let line = &model.lines[at];
                    line.changed()
                        .then_some(if line.head { "removed" } else { "added" })
                }
                (Row::Line(_), None) => None,
                (Row::Other(tag), _) => tag,
            };
            let (Some(tag), Some(start), Some(mut end)) =
                (tag, buffer.iter_at_line(line), buffer.iter_at_line(line))
            else {
                continue;
            };
            end.forward_line();
            buffer.apply_tag_by_name(tag, &start, &end);
        }
        for control in imp.controls.borrow().iter() {
            control.set_visible(shown.model.is_some());
            control.queue_draw();
        }
        imp.shown.replace(Some(shown));
        imp.stack.set_visible_child_name("diff");
        if let (Some(value), Some(adjustment)) = (scrolled, imp.view.vadjustment()) {
            // Once laid out, for the height it scrolls through.
            glib::idle_add_local_once(move || adjustment.set_value(value));
        }
    }

    /// Notes where the pointer is over the view, if it is, redrawing the
    /// gutter as its line, or where it is across, changes, and turning a
    /// button to discard back from red as the pointer leaves it.
    #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
    fn point(&self, at: Option<(f64, f64)>) {
        let imp = self.imp();
        let view = &imp.view;
        let pointer = at.map(|(x, y)| {
            let (_, y) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, 0, y as i32);
            (view.line_at_y(y).0.line(), x as f32)
        });
        if imp.pointer.replace(pointer) == pointer {
            return;
        }
        let controls = imp.controls.borrow();
        if let Some(line) = imp.armed.get()
            && !(controls.iter()).any(|control| {
                control.kind() == Kind::Discard && self.is_pointer_over(control, line)
            })
        {
            imp.armed.take();
        }
        for control in controls.iter() {
            control.queue_draw();
        }
    }

    /// Whether the button to discard by `line` has been clicked once.
    fn is_armed(&self, line: i32) -> bool {
        self.imp().armed.get() == Some(line)
    }

    /// Whether the pointer is over `widget`, of the gutter, by `line`.
    fn is_pointer_over(&self, widget: &impl IsA<gtk::Widget>, line: i32) -> bool {
        let Some((_, x)) = self.imp().pointer.get().filter(|&(at, _)| at == line) else {
            return false;
        };
        let view = &self.imp().view;
        (widget.compute_bounds(view))
            .is_some_and(|bounds| x >= bounds.x() && x < bounds.x() + bounds.width())
    }

    /// Whether the buttons show by `line`, as whether its changes are staged:
    /// by a hunk's header, and by a changed line the pointer is over.
    fn controls(&self, line: i32) -> Option<Check> {
        let imp = self.imp();
        let shown = imp.shown.borrow();
        let shown = shown.as_ref()?;
        let row = *shown.rows.get(usize::try_from(line).ok()?)?;
        let pointed = imp.pointer.get().is_some_and(|(at, _)| at == line);
        match row {
            Row::Header(_) => {}
            Row::Line(_) if pointed => {}
            _ => return None,
        }
        shown.model.as_ref()?.check(row)
    }

    /// Does what the button of `kind` by `line` does: stages its changes,
    /// unless all are staged, when it unstages them, discards them, once
    /// clicked a second time, or goes to the line in its file.
    fn activate(&self, line: i32, kind: Kind) {
        let Some(check) = self.controls(line) else {
            return;
        };
        let action = match kind {
            Kind::GoTo => return self.go_to(line),
            Kind::Stage if check == Check::On => Action::Unstage,
            Kind::Stage => Action::Stage,
            Kind::Discard if self.imp().armed.take() == Some(line) => Action::Discard,
            Kind::Discard => {
                self.imp().armed.set(Some(line));
                for control in self.imp().controls.borrow().iter() {
                    control.queue_draw();
                }
                return;
            }
        };
        let changes = {
            let shown = self.imp().shown.borrow();
            let Some(Shown {
                rows,
                model: Some(model),
                ..
            }) = shown.as_ref()
            else {
                return;
            };
            let row = rows[usize::try_from(line).unwrap_or_default()];
            model.changes(row)
        };
        let diff = self.clone();
        glib::spawn_future_local(async move {
            let Some(window) = diff.root().and_downcast::<Window>() else {
                return;
            };
            if diff.imp().writing.replace(true) {
                return;
            }
            let result = diff.write(&changes, action).await;
            diff.imp().writing.set(false);
            if let Err(err) = result {
                let what = match action {
                    Action::Stage => "Stage",
                    Action::Unstage => "Unstage",
                    Action::Discard => "Discard",
                };
                window.failed(what, &err);
            }
            window.refresh_changes();
        });
    }

    /// Shows the file in a tab, with the cursor at the line of the work
    /// tree's version that `line` is, or would be before if it were not
    /// removed, or a hunk's header's first.
    fn go_to(&self, line: i32) {
        let at = {
            let shown = self.imp().shown.borrow();
            let Some(Shown {
                rows,
                model: Some(model),
                ..
            }) = shown.as_ref()
            else {
                return;
            };
            let row = usize::try_from(line).ok().and_then(|line| rows.get(line));
            let Some(at) = row.and_then(|row| model.worktree_line(*row)) else {
                return;
            };
            at
        };
        let Some(window) = self.root().and_downcast::<Window>() else {
            return;
        };
        let file = self.file();
        glib::spawn_future_local(async move {
            let Some(editor) = Window::visit(&window.downgrade(), file).await else {
                return;
            };
            let buffer = editor.buffer();
            let line = i32::try_from(at).unwrap_or(i32::MAX);
            let iter = buffer
                .iter_at_line(line)
                .unwrap_or_else(|| buffer.end_iter());
            editor.reveal(&iter, &iter);
            editor.grab_focus();
        });
    }

    /// Does `action` with the changes at `changes`, unless git now says
    /// otherwise of the file than it did as they were shown.
    async fn write(&self, changes: &[usize], action: Action) -> Result<(), String> {
        let (Some((top, path)), from) = (self.path(), self.imp().target.borrow().from.clone())
        else {
            return Ok(());
        };
        let now = git::file_diffs(&top, &path, from.as_deref()).await?;
        let (writes, mode, in_index) = {
            let shown = self.imp().shown.borrow();
            let Some(model) = shown.as_ref().and_then(|shown| shown.model.as_ref()) else {
                return Ok(());
            };
            if model.source != now {
                return Err("The file has changed since its changes were shown".to_owned());
            }
            let in_index = model.source.index_mode.is_some();
            (model.writes(changes, action), model.mode.clone(), in_index)
        };
        write(&top, &path, writes, &mode, in_index).await
    }
}

/// Writes `writes` to the file at `path` in the work tree at `top`, of
/// `mode`, which the index has, if `in_index`.
async fn write(
    top: &Path,
    path: &Path,
    Writes { index, worktree }: Writes,
    mode: &str,
    in_index: bool,
) -> Result<(), String> {
    let bytes = |content: &Content| match content {
        Content::Bytes(bytes) => Some(bytes.clone()),
        Content::Gone => None,
    };
    // Nothing to take out of an index without the file.
    if in_index || index != Content::Gone {
        git::set_index(top, path, bytes(&index).as_deref(), mode).await?;
    }
    if let Some(worktree) = worktree {
        git::set_worktree(top, path, bytes(&worktree).as_deref(), mode).await?;
    }
    Ok(())
}

/// Colours the text of `buffer`'s lines added and removed, and hunks'
/// headers, for the `dark` style, or the light.
fn color_tags(buffer: &sourceview::Buffer, dark: bool) {
    let table = buffer.tag_table();
    for (name, light, dark_color, _) in COLORS {
        if let Some(tag) = table.lookup(name) {
            let color = if dark { dark_color } else { light };
            tag.set_foreground_rgba(gdk::RGBA::parse(color).ok().as_ref());
        }
    }
}

/// The hunks of a unified diff, `diff`, without its headers, which the tab
/// says in its own words, or for a binary file or a change of mode alone, all
/// of it, as there are no hunks.
fn hunks(diff: &str) -> String {
    match diff.find("\n@@") {
        Some(at) => diff[at + 1..].to_owned(),
        None if diff.starts_with("@@") => diff.to_owned(),
        None => diff.trim_end().to_owned(),
    }
}

/// The tag for each line of `hunks`: `hunk` for their headers, and `added`
/// or `removed` for lines added or removed, as their markers say. A file in
/// conflict has a combined diff, with a column of markers for each version
/// merged, as many as the `@` its headers start with, less one, and a line
/// counts as removed or added if any column says so.
fn tags(hunks: &str) -> Vec<Option<&'static str>> {
    let mut columns = 1;
    (hunks.lines())
        .map(|line| {
            let ats = line.bytes().take_while(|&byte| byte == b'@').count();
            if ats >= 2 {
                columns = ats - 1;
                return Some("hunk");
            }
            let markers = &line.as_bytes()[..columns.min(line.len())];
            if markers.contains(&b'-') {
                Some("removed")
            } else if markers.contains(&b'+') {
                Some("added")
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use gtk::gdk;

    use super::{COLORS, hunks, tags};

    #[test]
    fn colours_parse() {
        for (_, light, dark, background) in COLORS {
            for color in [Some(light), Some(dark), background].into_iter().flatten() {
                assert!(gdk::RGBA::parse(color).is_ok(), "{color}");
            }
        }
    }

    #[test]
    fn lines_are_marked_in_every_column() {
        let diff = "@@ -1,2 +1,2 @@\n-old\n+new\n same\n-+odd\n";
        assert_eq!(
            tags(diff),
            [
                Some("hunk"),
                Some("removed"),
                Some("added"),
                None,
                Some("removed")
            ]
        );
        let combined = "@@@ -1,1 -1,1 +1,5 @@@\n- test 2\n -test 1\n++<<<<<<< HEAD\n \
                        +ours\n+ theirs\n  both\n";
        assert_eq!(
            tags(combined),
            [
                Some("hunk"),
                Some("removed"),
                Some("removed"),
                Some("added"),
                Some("added"),
                Some("added"),
                None,
            ]
        );
    }

    #[test]
    fn hunks_leave_out_headers() {
        let diff = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
                    @@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(hunks(diff), "@@ -1 +1 @@\n-old\n+new\n");
        let binary = "diff --git a/a.png b/a.png\nBinary files a/a.png and b/a.png differ\n";
        assert_eq!(hunks(binary), binary.trim_end());
        assert_eq!(hunks(""), "");
    }
}
