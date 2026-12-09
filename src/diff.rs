//! A tab showing how a file has changed, as git says: what is staged, or
//! what is not, as the hunks of a unified diff, the lines added and removed
//! each on a colour of its own, and on each hunk, buttons to stage or
//! discard it, or to unstage it.

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use sourceview::prelude::*;

use crate::git;
use crate::ui::{confirm, display_name};
use crate::window::Window;

/// Which of a file's changes a diff shows, in which work tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// The top of the work tree.
    pub top: PathBuf,
    /// The path the file had, from the top, if it was renamed.
    pub from: Option<PathBuf>,
    /// Whether it shows what is staged, rather than what is not.
    pub staged: bool,
    /// Whether git does not track the file, all of which is then new.
    pub untracked: bool,
}

/// What a hunk's button does with it.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Stage,
    Unstage,
    Discard,
}

impl Action {
    /// What the actions are for the hunks of the changes that `target`
    /// picks: none for a file git does not track, which is staged whole.
    fn of(target: &Target) -> &'static [Self] {
        if target.untracked {
            &[]
        } else if target.staged {
            &[Self::Unstage]
        } else {
            &[Self::Stage, Self::Discard]
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stage => "Stage",
            Self::Unstage => "Unstage",
            Self::Discard => "Discard",
        }
    }

    /// Whether it applies the hunk to the index, rather than the work tree.
    fn cached(self) -> bool {
        self != Self::Discard
    }

    /// Whether it undoes the hunk, rather than making its change.
    fn reverse(self) -> bool {
        self != Self::Stage
    }
}

mod imp {
    use std::cell::{Cell, RefCell};
    use std::marker::PhantomData;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use super::Target;
    use crate::ui::{Latest, display_name};

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::Diff)]
    pub struct Diff {
        /// The file whose changes it shows.
        #[property(get = Self::file, set = Self::set_file, type = gio::File)]
        file: RefCell<Option<gio::File>>,
        /// The file's name, and which changes it shows.
        #[property(get = Self::title, type = String)]
        title: PhantomData<String>,
        pub(super) target: RefCell<Target>,
        /// The changes, or that there are none.
        pub(super) stack: gtk::Stack,
        pub(super) none: adw::StatusPage,
        pub(super) view: sourceview::View,
        pub(super) buffer: sourceview::Buffer,
        pub(super) loading: Latest,
        /// Whether git is applying a hunk, which another then waits for.
        pub(super) applying: Cell<bool>,
        /// The buttons on the hunks shown.
        pub(super) buttons: RefCell<Vec<gtk::Box>>,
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
            let kind = if self.target.borrow().staged {
                "Staged"
            } else {
                "Changes"
            };
            format!("{} ({kind})", name.unwrap_or_default())
        }
    }
}

glib::wrapper! {
    pub struct Diff(ObjectSubclass<imp::Diff>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Diff {
    /// A tab showing the changes to `file` that `target` picks.
    pub fn new(file: &gio::File, target: Target) -> Self {
        let diff: Self = glib::Object::new();
        diff.imp().target.replace(target);
        diff.set_file(file);
        diff
    }

    /// Shows the changes to `file` that `target` picks, in place of those it
    /// showed.
    pub fn retarget(&self, file: &gio::File, target: Target) {
        self.imp().target.replace(target);
        self.set_file(file);
    }

    /// Whether it shows `file`'s changes, those that are `staged`, or not.
    pub fn shows(&self, file: &gio::File, staged: bool) -> bool {
        self.file().equal(file) && self.imp().target.borrow().staged == staged
    }

    fn build(&self) {
        let imp = self.imp();
        let buffer = &imp.buffer;
        buffer.set_language(
            sourceview::LanguageManager::default()
                .language("diff")
                .as_ref(),
        );
        adw::StyleManager::default()
            .bind_property("dark", buffer, "style-scheme")
            .transform_to(|_, dark| crate::scheme::for_style(dark))
            .sync_create()
            .build();
        for (name, color) in [
            ("added", "rgba(46, 194, 126, 0.16)"),
            ("removed", "rgba(224, 27, 36, 0.14)"),
            ("hunk", "rgba(128, 128, 128, 0.12)"),
        ] {
            let color = gdk::RGBA::parse(color).expect("the colours parse");
            buffer.create_tag(Some(name), &[("paragraph-background-rgba", &color)]);
        }
        let view = &imp.view;
        view.set_buffer(Some(buffer));
        view.set_monospace(true);
        view.set_editable(false);
        view.set_top_margin(6);
        view.set_bottom_margin(6);
        // As far in as an editor's text.
        view.set_left_margin(12);
        view.set_right_margin(6);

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

    /// Asks git again for the changes, if it shows, as it is asked whenever
    /// it comes to.
    pub fn reload(&self) {
        if !self.is_mapped() {
            return;
        }
        let imp = self.imp();
        let target = imp.target.borrow().clone();
        let file = self.file();
        let Some(path) = (gio::File::for_path(&target.top))
            .relative_path(&file)
            .filter(|_| !target.top.as_os_str().is_empty())
        else {
            return;
        };
        let diff = self.downgrade();
        imp.loading.run(async move {
            let result = git::diff(
                &target.top,
                &path,
                target.from.as_deref(),
                target.staged,
                target.untracked,
            )
            .await;
            if let Some(diff) = diff.upgrade() {
                diff.show(result);
            }
        });
    }

    /// Shows the diff that git gave, or that it failed.
    fn show(&self, result: Result<String, String>) {
        let imp = self.imp();
        let (text, patches) = match result {
            Ok(diff) => (hunks(&diff), git::hunk_patches(&diff)),
            Err(err) => {
                imp.none.set_title("Could Not Show Changes");
                imp.none.set_description(Some(&err));
                imp.stack.set_visible_child_name("none");
                return;
            }
        };
        if text.is_empty() {
            imp.none.set_title("No Changes");
            imp.none.set_description(None);
            imp.stack.set_visible_child_name("none");
            return;
        }
        // Where it was scrolled to, kept as it is shown anew.
        let scrolled = imp.view.vadjustment().map(|adjustment| adjustment.value());
        let buffer = &imp.buffer;
        // Taken out before the text they are anchored in, as GTK takes one
        // out mid-edit otherwise, and crashes if the pointer is over it.
        for buttons in imp.buttons.take() {
            imp.view.remove(&buttons);
        }
        buffer.set_text(&text);
        let actions = Action::of(&imp.target.borrow());
        let mut patches = patches.into_iter();
        for (line, tag) in (0..).zip(tags(&text)) {
            let Some(tag) = tag else {
                continue;
            };
            // Each hunk's header, in the order of the patches.
            if !actions.is_empty()
                && tag == "hunk"
                && let Some(patch) = patches.next().flatten()
            {
                self.add_buttons(line, &Rc::from(patch), actions);
            }
            let (Some(start), Some(mut end)) =
                (buffer.iter_at_line(line), buffer.iter_at_line(line))
            else {
                continue;
            };
            end.forward_line();
            buffer.apply_tag_by_name(tag, &start, &end);
        }
        buffer.place_cursor(&buffer.start_iter());
        imp.stack.set_visible_child_name("diff");
        if let (Some(value), Some(adjustment)) = (scrolled, imp.view.vadjustment()) {
            // Once laid out, for the height it scrolls through.
            glib::idle_add_local_once(move || adjustment.set_value(value));
        }
    }

    /// Puts a button for each of `actions` at the end of `line`, a hunk's
    /// header, to do with the hunk, as `patch`.
    fn add_buttons(&self, line: i32, patch: &Rc<str>, actions: &[Action]) {
        let imp = self.imp();
        let Some(mut end) = imp.buffer.iter_at_line(line) else {
            return;
        };
        end.forward_to_line_end();
        let anchor = imp.buffer.create_child_anchor(&mut end);
        let buttons = gtk::Box::builder()
            .spacing(6)
            .margin_start(12)
            .valign(gtk::Align::Center)
            .sensitive(!imp.applying.get())
            .build();
        for &action in actions {
            let button = gtk::Button::builder()
                .label(action.label())
                .css_classes(["hunk-action"])
                .build();
            if action == Action::Discard {
                button.add_css_class("destructive-action");
            }
            let diff = self.downgrade();
            let patch = Rc::clone(patch);
            button.connect_clicked(move |_| {
                if let Some(diff) = diff.upgrade() {
                    diff.apply(action, Rc::clone(&patch));
                }
            });
            buttons.append(&button);
        }
        imp.view.add_child_at_anchor(&buttons, &anchor);
        imp.buttons.borrow_mut().push(buttons);
    }

    /// Does `action` with a hunk, as `patch`, once asked whether to if it
    /// discards it, then asks git again what has changed.
    fn apply(&self, action: Action, patch: Rc<str>) {
        let diff = self.clone();
        glib::spawn_future_local(async move {
            let Some(window) = diff.root().and_downcast::<Window>() else {
                return;
            };
            if action == Action::Discard {
                let body = format!(
                    "These changes to “{}” will be lost.",
                    display_name(&diff.file())
                );
                if !confirm(&window, "Discard Changes?", &body, "_Discard").await {
                    return;
                }
            }
            if diff.set_applying(true) {
                return;
            }
            let top = diff.imp().target.borrow().top.clone();
            let result = git::apply(&top, &patch, action.cached(), action.reverse()).await;
            diff.set_applying(false);
            if let Err(err) = result {
                window.failed(action.label(), &err);
            }
            window.refresh_changes();
        });
    }

    /// Marks git as applying a hunk, or not, the buttons insensitive while
    /// it is, so that one is applied at a time. Returns whether it was.
    fn set_applying(&self, applying: bool) -> bool {
        let imp = self.imp();
        for buttons in imp.buttons.borrow().iter() {
            buttons.set_sensitive(!applying);
        }
        imp.applying.replace(applying)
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
    use super::{hunks, tags};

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
