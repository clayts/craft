//! Moving files and folders in the tree by dragging them: each row can be
//! dragged, and dropped on a folder's row, or on a file's for its folder, or
//! below the rows for the project's own, to move it there. A folder dragged
//! over opens after a moment, as GTK has it, and the tree scrolls as the
//! pointer nears its top or bottom edge.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::{file, icon, info};
use crate::window::{Window, moving};

/// The style class of the row of the folder that a drop would move files
/// into, or of the tree, should that be the project's, which `style.css`
/// shades.
const INTO: &str = "drop-into";

/// The style class of what follows the pointer as a file is dragged: its
/// icon and name, which `style.css` puts on a card.
const DRAGGED: &str = "file-dragged";

/// How far below and beside the pointer, in pixels, that card is.
const HOTSPOT: i32 = 8;

/// How near the tree's top or bottom edge, in pixels, the pointer scrolls it
/// while dragging, and how far it scrolls in a frame at the edge itself.
const EDGE: f64 = 32.0;
const SPEED: f64 = 12.0;

/// A source of drags for a row of the tree, `row` being its expander, with
/// the file it shows, as a list of files, which other apps take too: to move
/// it within the tree, or to copy or move it to them. Its icon and name
/// follow the pointer.
pub fn source(row: &gtk::TreeExpander) -> gtk::DragSource {
    let drag = gtk::DragSource::builder()
        .actions(gdk::DragAction::MOVE | gdk::DragAction::COPY)
        .build();
    drag.connect_prepare(glib::clone!(
        #[weak]
        row,
        #[upgrade_or]
        None,
        move |_, _, _| {
            let item = row.item()?;
            let files = gdk::FileList::from_array(&[file(info(&item))]);
            Some(gdk::ContentProvider::for_value(&files.to_value()))
        }
    ));
    drag.connect_drag_begin(glib::clone!(
        #[weak]
        row,
        move |_, drag| {
            let Some(item) = row.item() else {
                return;
            };
            let info = info(&item);
            let content = gtk::Box::builder()
                .spacing(6)
                .css_classes([DRAGGED])
                .build();
            content.append(&gtk::Image::from_gicon(&icon(info)));
            content.append(&gtk::Label::new(Some(&info.display_name())));
            gtk::DragIcon::for_drag(drag).set_child(Some(&content));
            // Below and beside the pointer, leaving the row under it to be
            // seen.
            drag.set_hotspot(-HOTSPOT, -HOTSPOT);
        }
    ));
    drag
}

/// Where a drop at a point in the tree would move files to: the folder, and
/// the widget to shade, the row of a folder, should it be shown, or else the
/// tree, for the project's.
struct Place {
    folder: gio::File,
    shaded: Option<gtk::Widget>,
}

/// Where files are being dragged over the tree, and what that has shaded.
#[derive(Default)]
struct Hover {
    over: Cell<bool>,
    /// Whether the tree is following the pointer each frame.
    following: Cell<bool>,
    /// Where the pointer is, in the tree.
    at: Cell<(f64, f64)>,
    shaded: RefCell<Option<gtk::Widget>>,
}

impl Hover {
    /// Shades `place`'s widget, should the drop be `allowed` there, unshading
    /// what it shaded before.
    fn show(&self, place: Option<&Place>, allowed: bool) {
        let shaded = (place.filter(|_| allowed)).and_then(|place| place.shaded.clone());
        if *self.shaded.borrow() != shaded {
            if let Some(old) = self.shaded.replace(shaded.clone()) {
                old.remove_css_class(INTO);
            }
            if let Some(new) = shaded {
                new.add_css_class(INTO);
            }
        }
    }

    fn clear(&self) {
        self.over.set(false);
        self.show(None, false);
    }
}

/// A target for drops of files in the project on `view`, the tree of the
/// folder `project`, moving them to the folder dropped on, after the language
/// servers update what refers to them, such as imports, where they would.
pub fn target(view: &gtk::ListView, project: &gio::File) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::MOVE);
    target.set_preload(true);
    let hover = Rc::new(Hover::default());
    target.connect_enter(glib::clone!(
        #[weak]
        view,
        #[strong]
        project,
        #[strong]
        hover,
        #[upgrade_or]
        gdk::DragAction::empty(),
        move |target, x, y| {
            hover.over.set(true);
            follow(target, &view, &project, &hover);
            judge(target, &view, &project, &hover, x, y)
        }
    ));
    target.connect_motion(glib::clone!(
        #[weak]
        view,
        #[strong]
        project,
        #[strong]
        hover,
        #[upgrade_or]
        gdk::DragAction::empty(),
        move |target, x, y| judge(target, &view, &project, &hover, x, y)
    ));
    target.connect_leave(glib::clone!(
        #[strong]
        hover,
        move |_| hover.clear()
    ));
    target.connect_drop(glib::clone!(
        #[weak]
        view,
        #[strong]
        project,
        #[upgrade_or]
        false,
        move |_, value, x, y| {
            hover.clear();
            let Ok(files) = value.get::<gdk::FileList>() else {
                return false;
            };
            let files = files.files();
            let folder = place(&view, &project, x, y).folder;
            if !movable(&project, &files, &folder) {
                return false;
            }
            let Some(win) = view.root().and_downcast::<Window>() else {
                return false;
            };
            glib::spawn_future_local(async move {
                for file in files {
                    move_into(&win, &file, &folder).await;
                }
            });
            true
        }
    ));
    target
}

/// Whether files dragged over `target` at `x`, `y` in `view`, the tree of the
/// folder `project`, can be dropped there, shading where they would go once
/// they are known to be movable there. Until they are known, they can be, to
/// be checked once dropped.
fn judge(
    target: &gtk::DropTarget,
    view: &gtk::ListView,
    project: &gio::File,
    hover: &Hover,
    x: f64,
    y: f64,
) -> gdk::DragAction {
    hover.at.set((x, y));
    let place = place(view, project, x, y);
    let files = dragged(target);
    let known = files.is_some();
    let allowed = files.is_none_or(|files| movable(project, &files, &place.folder));
    hover.show(Some(&place), known && allowed);
    if allowed {
        gdk::DragAction::MOVE
    } else {
        gdk::DragAction::empty()
    }
}

/// Each frame while files are dragged over `view`, the tree of the folder
/// `project`, scrolls it should the pointer be near its top or bottom edge,
/// faster the nearer it is, and shades where they would go anew, as rows
/// move under the pointer while it rests, as the tree scrolls, a folder
/// opens or the files become known.
fn follow(target: &gtk::DropTarget, view: &gtk::ListView, project: &gio::File, hover: &Rc<Hover>) {
    if hover.following.replace(true) {
        return;
    }
    let (target, hover, project) = (target.downgrade(), Rc::downgrade(hover), project.clone());
    view.add_tick_callback(move |view, _| {
        let (Some(target), Some(hover)) = (target.upgrade(), hover.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        if !hover.over.get() {
            hover.following.set(false);
            return glib::ControlFlow::Break;
        }
        let (x, y) = hover.at.get();
        let height = f64::from(view.height());
        let speed = if y < EDGE {
            -SPEED * (1.0 - y / EDGE)
        } else if y > height - EDGE {
            SPEED * (1.0 - (height - y) / EDGE)
        } else {
            0.0
        };
        if speed != 0.0
            && let Some(adjustment) = view.vadjustment()
        {
            adjustment.set_value(adjustment.value() + speed);
        }
        judge(&target, view, &project, &hover, x, y);
        glib::ControlFlow::Continue
    });
}

/// The files being dragged over `target`, once known.
fn dragged(target: &gtk::DropTarget) -> Option<Vec<gio::File>> {
    let value = target.value()?;
    Some(value.get::<gdk::FileList>().ok()?.files())
}

/// Where a drop at `x`, `y` in `view`, the tree of the folder `project`,
/// would move files to.
fn place(view: &gtk::ListView, project: &gio::File, x: f64, y: f64) -> Place {
    let row = view
        .pick(x, y, gtk::PickFlags::DEFAULT)
        .and_then(|picked| {
            std::iter::successors(Some(picked), gtk::Widget::parent)
                .take_while(|widget| widget != view.upcast_ref::<gtk::Widget>())
                .find_map(|widget| widget.downcast::<gtk::TreeExpander>().ok())
        })
        .and_then(|expander| expander.list_row());
    // A file's row stands for its folder.
    let folder_row = row.and_then(|row| {
        let item = row.item()?;
        if info(&item).file_type() == gio::FileType::Directory {
            Some(row)
        } else {
            row.parent()
        }
    });
    let Some(folder_row) = folder_row else {
        return Place {
            folder: project.clone(),
            shaded: Some(view.clone().upcast()),
        };
    };
    let item = folder_row.item().expect("rows hold items");
    Place {
        folder: file(info(&item)),
        shaded: shown_row(view, &folder_row),
    }
}

/// The widget that `view` shows `row` in, should it be shown.
fn shown_row(view: &gtk::ListView, row: &gtk::TreeListRow) -> Option<gtk::Widget> {
    std::iter::successors(view.first_child(), gtk::Widget::next_sibling).find(|widget| {
        (widget.first_child())
            .and_downcast::<gtk::TreeExpander>()
            .and_then(|expander| expander.list_row())
            .is_some_and(|shown| shown == *row)
    })
}

/// Whether each of `files` is in the folder `project`, and can be moved into
/// `folder`, rather than being there already, or a folder it is in.
fn movable(project: &gio::File, files: &[gio::File], folder: &gio::File) -> bool {
    !files.is_empty()
        && files.iter().all(|file| {
            file.has_prefix(project)
                && !file.parent().is_some_and(|parent| parent.equal(folder))
                && !folder.equal(file)
                && !folder.has_prefix(file)
        })
}

/// Moves `file` into `folder`, keeping its name, unless a file has it there,
/// after the language servers running for `win`'s project update what refers
/// to it, where they would.
async fn move_into(win: &Window, file: &gio::File, folder: &gio::File) {
    let Some(name) = file.basename() else {
        return;
    };
    let target = folder.child(&name);
    if target.query_exists(gio::Cancellable::NONE) {
        win.toast(&format!(
            "There is already a file named “{}” in “{}”",
            name.to_string_lossy(),
            crate::ui::display_name(folder)
        ));
        return;
    }
    let is_folder = file.query_file_type(
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        gio::Cancellable::NONE,
    ) == gio::FileType::Directory;
    let update = moving::updates_imports(win, file, is_folder);
    moving::relocate(win, file, &target, is_folder, update).await;
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::movable;

    #[test]
    fn files_move_only_within_the_project_and_not_into_themselves() {
        let project = gio::File::for_path("/project");
        let at = |path: &str| gio::File::for_path(format!("/project/{path}"));
        let can = |files: &[&str], folder: &gio::File| {
            let files: Vec<_> = files.iter().map(|path| at(path)).collect();
            movable(&project, &files, folder)
        };
        assert!(can(&["src/main.rs"], &project));
        assert!(can(&["src/main.rs"], &at("lib")));
        assert!(can(&["src"], &at("lib")));
        // Where it is already.
        assert!(!can(&["src/main.rs"], &at("src")));
        assert!(!can(&["README.md"], &project));
        // Into itself, or a folder within it.
        assert!(!can(&["src"], &at("src")));
        assert!(!can(&["src"], &at("src/sub")));
        // From outside the project.
        assert!(!movable(
            &project,
            &[gio::File::for_path("/elsewhere/file")],
            &project
        ));
        assert!(!movable(&project, &[], &project));
    }
}
