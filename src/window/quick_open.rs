//! Quick open: a dialog to find a file of the project by typing letters of
//! its name or path, in order, and open it. Matches of names rank above
//! matches of paths alone.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::sidebar::file_tree::icon_for;
use crate::sidebar::search::scan;
use crate::window::Window;

/// How many matches show at the most.
const SHOWN: usize = 50;

/// What matching only a file's path, not its name, costs it in ranking.
const PATH_ONLY: u32 = 1 << 20;

/// Shows the dialog for `win`'s project, if it has one.
pub fn show(win: &Window) {
    let Some(root) = win.project().and_then(|root| root.path()) else {
        return;
    };
    let entry = gtk::SearchEntry::builder()
        .placeholder_text("Open a file of the project")
        .hexpand(true)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Browse)
        .css_classes(["navigation-sidebar"])
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let bar = adw::HeaderBar::builder()
        .title_widget(&entry)
        .show_end_title_buttons(false)
        .build();
    content.append(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build(),
    );
    let view = adw::ToolbarView::builder().content(&content).build();
    view.add_top_bar(&bar);
    let dialog = adw::Dialog::builder()
        .title("Go to File")
        .content_width(560)
        .content_height(460)
        .child(&view)
        .build();
    let files: Rc<RefCell<Vec<File>>> = Rc::default();
    // The files the list shows, in its order.
    let shown: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let refresh = Rc::new(glib::clone!(
        #[strong]
        files,
        #[strong]
        shown,
        #[weak]
        list,
        #[weak]
        entry,
        move || {
            shown.replace(fill(&list, &files.borrow(), &entry.text()));
        }
    ));
    entry.connect_search_changed(glib::clone!(
        #[strong]
        refresh,
        move |_| refresh()
    ));
    // Escape closes, though the entry takes it for itself, to clear its text.
    entry.connect_stop_search(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    // The arrow keys choose while the text keeps the focus, and Enter opens.
    entry.add_controller(arrows(&list, &entry));
    entry.connect_activate(glib::clone!(
        #[weak]
        list,
        move |_| {
            if let Some(row) = list.selected_row() {
                row.activate();
            }
        }
    ));
    list.connect_row_activated(glib::clone!(
        #[weak]
        win,
        #[weak]
        dialog,
        move |_, row| {
            let index = usize::try_from(row.index()).ok();
            if let Some(path) = index.and_then(|index| shown.borrow().get(index).cloned()) {
                dialog.close();
                win.visit_file(gio::File::for_path(path));
            }
        }
    ));
    dialog.present(Some(win));
    entry.grab_focus();
    // Listed on another thread, by git or from the disk.
    glib::spawn_future_local(async move {
        let listing = move || {
            (scan::project_files(&root).into_iter())
                .map(|path| File::new(&root, path))
                .collect()
        };
        let Ok(found) = gio::spawn_blocking(listing).await else {
            return;
        };
        files.replace(found);
        refresh();
    });
}

/// A file of the project, with its path from the project's folder as text,
/// to match what is typed against.
struct File {
    path: PathBuf,
    relative: String,
    /// Where its name starts in `relative`.
    name: usize,
}

impl File {
    fn new(root: &Path, path: PathBuf) -> Self {
        let relative = (path.strip_prefix(root).unwrap_or(&path).to_string_lossy()).into_owned();
        let name = relative.rfind('/').map_or(0, |slash| slash + 1);
        Self {
            path,
            relative,
            name,
        }
    }

    fn name(&self) -> &str {
        &self.relative[self.name..]
    }

    /// The folder it is in, from the project's.
    fn folder(&self) -> &str {
        &self.relative[..self.name.saturating_sub(1)]
    }
}

/// Has the arrow keys choose a file of `list` while `entry` keeps the focus.
fn arrows(list: &gtk::ListBox, entry: &gtk::SearchEntry) -> gtk::EventControllerKey {
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        list,
        #[weak]
        entry,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            let step = match key {
                gdk::Key::Down => 1,
                gdk::Key::Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            let index = list.selected_row().map_or(-1, |row| row.index());
            if let Some(row) = list.row_at_index(index + step) {
                list.select_row(Some(&row));
                // Focusing the row scrolls to it; the focus then goes back.
                row.grab_focus();
                entry.grab_focus();
                entry.set_position(-1);
            }
            glib::Propagation::Stop
        }
    ));
    keys
}

/// Lists the best matches of `typed` among `files`, best first, selecting
/// the first. Returns the paths listed, in order.
fn fill(list: &gtk::ListBox, files: &[File], typed: &str) -> Vec<PathBuf> {
    list.remove_all();
    let typed: String = glib::casefold(typed.trim()).into();
    let fuzzy = |text: &str| sourceview::Completion::fuzzy_match(Some(text), &typed);
    // Better matches first, then shorter paths, then in the order of paths.
    let mut found: Vec<(u32, usize, usize)> = (files.iter().enumerate())
        .filter_map(|(index, file)| {
            let score = if typed.is_empty() {
                0
            } else {
                fuzzy(file.name()).or_else(|| {
                    fuzzy(&file.relative).map(|score| score.saturating_add(PATH_ONLY))
                })?
            };
            Some((score, file.relative.len(), index))
        })
        .collect();
    if found.len() > SHOWN {
        found.select_nth_unstable(SHOWN);
        found.truncate(SHOWN);
    }
    found.sort_unstable();
    let shown: Vec<&File> = (found.into_iter())
        .map(|(_, _, index)| &files[index])
        .collect();
    for file in &shown {
        list.append(&row(file, &typed));
    }
    list.select_row(list.row_at_index(0).as_ref());
    shown.iter().map(|file| file.path.clone()).collect()
}

/// A row for `file`: its icon, its name, with what `typed` matches in bold,
/// and its folder.
fn row(file: &File, typed: &str) -> gtk::ListBoxRow {
    let name = file.name();
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    if let Some(attributes) = sourceview::Completion::fuzzy_highlight(name, typed) {
        label.set_attributes(Some(&attributes));
    }
    let place = gtk::Label::builder()
        .label(file.folder())
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::Start)
        .css_classes(["dim-label", "caption"])
        .build();
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.append(&gtk::Image::from_gicon(&icon_for(name)));
    line.append(&label);
    line.append(&place);
    let row = gtk::ListBoxRow::builder().child(&line).build();
    row.set_tooltip_text(Some(&file.path.to_string_lossy()));
    row
}
