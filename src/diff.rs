//! A tab showing how a file has changed, as git says: from HEAD to the
//! work tree, in hunks, the lines added and removed each on a colour of
//! its own, faded while they are not staged. Its menu stages, unstages or
//! discards, once asked, the changes of the hunk clicked, or of the lines
//! selected, or goes to them in their file.

mod model;
mod view;

use std::path::{Path, PathBuf};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use sourceview::prelude::*;

use self::model::{Action, Check, Content, Row, Shown, Writes};
use crate::git;
use crate::ui::{confirm, display_name, pop_up};
use crate::window::Window;

/// Which work tree a diff is in, and where its file was before.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// The top of the work tree.
    pub top: PathBuf,
    /// The path the file had, from the top, if renamed in the index.
    pub from: Option<PathBuf>,
}

/// What the menu acts on: the changes of the hunk clicked, or of the lines
/// selected, by their place in the model's lines, and the line of the work
/// tree's version to go to, counted from 0, as of the text shown.
#[derive(Clone, Debug, Default)]
struct Pick {
    text: String,
    changes: Vec<usize>,
    line: usize,
}

mod imp {
    use std::cell::{Cell, RefCell};
    use std::marker::PhantomData;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use super::model::Shown;
    use super::view::View;
    use super::{Pick, Target};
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
        /// What the menu last shown acts on.
        pub(super) pick: RefCell<Option<Pick>>,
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
/// their text, in the light style and the dark, and behind them, if any,
/// where the configuration does not set them. Each has a tag of its own, and
/// one, named with `-unstaged` after, for lines not staged, faded.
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

/// The tag for lines unchanged, around changes, faded as those not staged
/// are, in the text's colour.
const CONTEXT: &str = "context";

/// How opaque what is not staged is, as a dimmed label is in Adwaita.
const FADED: f32 = 0.55;

/// The name of the tag for lines of `name`, faded if `faded`.
fn tag_name(name: &str, faded: bool) -> String {
    if faded {
        format!("{name}-unstaged")
    } else {
        name.to_owned()
    }
}

/// `color`, faded if `faded`.
fn fade(mut color: gdk::RGBA, faded: bool) -> gdk::RGBA {
    if faded {
        color.set_alpha(color.alpha() * FADED);
    }
    color
}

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
        for (name, ..) in COLORS {
            for faded in [false, true] {
                let tag = gtk::TextTag::new(Some(&tag_name(name, faded)));
                if name == "hunk" {
                    // Apart from the hunk before.
                    tag.set_pixels_above_lines(6);
                }
                buffer.tag_table().add(&tag);
            }
        }
        buffer.tag_table().add(&gtk::TextTag::new(Some(CONTEXT)));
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
        view.set_left_margin(8);
        view.set_right_margin(6);
        // Its own menu, in place of a text view's, by the pointer, and
        // none from the keyboard.
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = diff)]
            self,
            move |click, _, x, y| {
                click.set_state(gtk::EventSequenceState::Claimed);
                diff.pop_menu(x, y);
            }
        ));
        view.add_controller(click);
        view.action_set_enabled("menu.popup", false);
        self.add_actions();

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

    /// Adds the menu's actions, under `diff`, which act on what it was
    /// shown for.
    fn add_actions(&self) {
        let actions = gio::SimpleActionGroup::new();
        let all: [(&str, Option<Action>); 4] = [
            ("stage", Some(Action::Stage)),
            ("unstage", Some(Action::Unstage)),
            ("discard", Some(Action::Discard)),
            ("view", None),
        ];
        for (name, action) in all {
            let simple = gio::SimpleAction::new(name, None);
            simple.connect_activate(glib::clone!(
                #[weak(rename_to = diff)]
                self,
                move |_, _| {
                    let Some(pick) = diff.imp().pick.take() else {
                        return;
                    };
                    match action {
                        Some(action) => diff.act(pick, action),
                        None => diff.go_to(pick.line),
                    }
                }
            ));
            actions.add_action(&simple);
        }
        self.insert_action_group("diff", Some(&actions));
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
        }
        buffer.remove_all_tags(&buffer.start_iter(), &buffer.end_iter());
        for (line, row) in (0..).zip(&shown.rows) {
            let tag = match (*row, &shown.model) {
                (Row::Header(_), Some(model)) => {
                    Some(tag_name("hunk", model.check(*row) == Some(Check::Off)))
                }
                (Row::Header(_), None) => Some(tag_name("hunk", false)),
                (Row::Line(at), Some(model)) => {
                    let line = &model.lines[at];
                    let name = if line.head { "removed" } else { "added" };
                    Some(if line.changed() {
                        tag_name(name, !line.staged())
                    } else {
                        CONTEXT.to_owned()
                    })
                }
                (Row::Line(_), None) | (Row::Other(None), _) => Some(CONTEXT.to_owned()),
                (Row::Other(Some(tag)), _) => Some(tag_name(tag, false)),
            };
            let (Some(tag), Some(start), Some(mut end)) =
                (tag, buffer.iter_at_line(line), buffer.iter_at_line(line))
            else {
                continue;
            };
            end.forward_line();
            buffer.apply_tag_by_name(&tag, &start, &end);
        }
        imp.shown.replace(Some(shown));
        imp.stack.set_visible_child_name("diff");
        if let (Some(value), Some(adjustment)) = (scrolled, imp.view.vadjustment()) {
            // Once laid out, for the height it scrolls through.
            glib::idle_add_local_once(move || adjustment.set_value(value));
        }
    }

    /// Shows the menu at `x` and `y` over the view, for the lines selected,
    /// if any are, or else the hunk there: to stage their changes, if any
    /// are not, to unstage them, if any are, to discard them, and to go to
    /// them in the file.
    #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
    fn pop_menu(&self, x: f64, y: f64) {
        let imp = self.imp();
        let view = &imp.view;
        let (_, at) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, 0, y as i32);
        let clicked = view.line_at_y(at).0.line();
        let Some(pick) = self.pick(clicked) else {
            return;
        };
        let (staged, unstaged) = {
            let shown = imp.shown.borrow();
            let model = shown.as_ref().and_then(|shown| shown.model.as_ref());
            let staged = |staged: bool| {
                model.is_some_and(|model| {
                    (pick.changes.iter()).any(|&at| model.lines[at].staged() == staged)
                })
            };
            (staged(true), staged(false))
        };
        let menu = gio::Menu::new();
        let changes = gio::Menu::new();
        if unstaged {
            changes.append(Some("_Stage"), Some("diff.stage"));
        }
        if staged {
            changes.append(Some("_Unstage"), Some("diff.unstage"));
        }
        if staged || unstaged {
            changes.append(Some("_Discard Changes"), Some("diff.discard"));
        }
        menu.append_section(None, &changes);
        menu.append(Some("_View in File"), Some("diff.view"));
        imp.pick.replace(Some(pick));
        let point = view
            .compute_point(self, &gtk::graphene::Point::new(x as f32, y as f32))
            .unwrap_or_else(|| gtk::graphene::Point::new(x as f32, y as f32));
        let popover = gtk::PopoverMenu::builder()
            .menu_model(&menu)
            .has_arrow(false)
            .halign(gtk::Align::Start)
            .pointing_to(&gdk::Rectangle::new(
                point.x() as i32,
                point.y() as i32,
                1,
                1,
            ))
            .build();
        pop_up(&popover, self);
    }

    /// What the menu acts on, shown by `clicked`, a line of the view: the
    /// lines selected, if any are, or else the hunk that `clicked` is in.
    fn pick(&self, clicked: i32) -> Option<Pick> {
        let imp = self.imp();
        let shown = imp.shown.borrow();
        let shown = shown.as_ref()?;
        let last = shown.rows.len().checked_sub(1)?;
        let row = |line: i32| usize::try_from(line).unwrap_or_default().min(last);
        let header = |row: &Row| matches!(row, Row::Header(_) | Row::Other(Some("hunk")));
        let lines = if let Some((start, end)) = imp.buffer.selection_bounds() {
            // Not the line the selection ends at the start of.
            let to = if end.starts_line() && end.line() > start.line() {
                end.line() - 1
            } else {
                end.line()
            };
            row(start.line())..row(to) + 1
        } else {
            let clicked = row(clicked);
            let start = (shown.rows[..=clicked].iter())
                .rposition(header)
                .unwrap_or_default();
            let end = (shown.rows[start + 1..].iter())
                .position(header)
                .map_or(shown.rows.len(), |at| start + 1 + at);
            start..end
        };
        let rows = &shown.rows[lines.clone()];
        let line = match &shown.model {
            Some(model) => {
                let changes: Vec<usize> = (rows.iter())
                    .filter_map(|row| match row {
                        Row::Line(at) if model.lines[*at].changed() => Some(*at),
                        _ => None,
                    })
                    .collect();
                // The first change, or else the first line.
                let first = (changes.first().map(|&at| Row::Line(at)))
                    .into_iter()
                    .chain(rows.iter().copied())
                    .find_map(|row| model.worktree_line(row));
                return Some(Pick {
                    text: shown.text.clone(),
                    changes,
                    line: first.unwrap_or_default(),
                });
            }
            // The line its hunk's header says it starts at.
            None => (shown.rows[..=lines.start].iter())
                .rposition(header)
                .and_then(|at| shown.text.lines().nth(at))
                .and_then(|header| header.split_whitespace().next()?.parse::<usize>().ok())
                .map_or(0, |line| line.saturating_sub(1)),
        };
        Some(Pick {
            text: shown.text.clone(),
            changes: Vec::new(),
            line,
        })
    }

    /// Does `action` with the changes `pick` is of, unless the tab shows
    /// others now, discarding them only once asked.
    fn act(&self, pick: Pick, action: Action) {
        let same =
            (self.imp().shown.borrow().as_ref()).is_some_and(|shown| shown.text == pick.text);
        if !same || pick.changes.is_empty() {
            return;
        }
        let diff = self.clone();
        glib::spawn_future_local(async move {
            let Some(window) = diff.root().and_downcast::<Window>() else {
                return;
            };
            if action == Action::Discard {
                let body = format!(
                    "These changes to “{}” will be lost, staged or not.",
                    display_name(&diff.file())
                );
                if !confirm(&window, "Discard Changes?", &body, "_Discard").await {
                    return;
                }
            }
            if diff.imp().writing.replace(true) {
                return;
            }
            let hold = (action == Action::Discard).then(|| window.hold_changes());
            let result = diff.write(&pick.changes, action).await;
            diff.imp().writing.set(false);
            if action == Action::Discard
                && let Some(path) = diff.file().path()
            {
                window.files_changed(&[path]);
            }
            drop(hold);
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

    /// Shows the file in a tab, with the cursor at `line` of it, counted
    /// from 0.
    fn go_to(&self, line: usize) {
        let Some(window) = self.root().and_downcast::<Window>() else {
            return;
        };
        let file = self.file();
        glib::spawn_future_local(async move {
            let Some(editor) = Window::visit(&window.downgrade(), file).await else {
                return;
            };
            let buffer = editor.buffer();
            let line = i32::try_from(line).unwrap_or(i32::MAX);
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

/// Colours `buffer`'s lines added and removed, and hunks' headers, and what
/// is behind them, for the `dark` style, or the light, as the configuration
/// sets them, or else as [`COLORS`] does, faded where not staged.
fn color_tags(buffer: &sourceview::Buffer, dark: bool) {
    let table = buffer.tag_table();
    let set = &crate::config::get().colors;
    for (name, light, dark_color, background) in COLORS {
        let (text, behind) = match name {
            "added" => (&set.diff_added, &set.diff_added_background),
            "removed" => (&set.diff_removed, &set.diff_removed_background),
            _ => (&set.diff_hunk, &None),
        };
        let own = if dark { dark_color } else { light };
        let text = crate::config::color(text.as_ref(), dark).or_else(|| gdk::RGBA::parse(own).ok());
        let behind = crate::config::color(behind.as_ref(), dark)
            .or_else(|| background.and_then(|color| gdk::RGBA::parse(color).ok()));
        for faded in [false, true] {
            if let Some(tag) = table.lookup(&tag_name(name, faded)) {
                tag.set_foreground_rgba(text.map(|color| fade(color, faded)).as_ref());
                tag.set_paragraph_background_rgba(behind.map(|color| fade(color, faded)).as_ref());
            }
        }
    }
    // The scheme's text colour, or else Adwaita's, faded.
    let text = (buffer.style_scheme())
        .and_then(|scheme| scheme.style("text"))
        .and_then(|style| style.foreground())
        .and_then(|color| gdk::RGBA::parse(color.as_str()).ok())
        .unwrap_or(if dark {
            gdk::RGBA::WHITE
        } else {
            gdk::RGBA::new(0.0, 0.0, 0.0, 0.8)
        });
    if let Some(tag) = table.lookup(CONTEXT) {
        tag.set_foreground_rgba(Some(&fade(text, true)));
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
