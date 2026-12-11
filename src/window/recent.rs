//! Folders and files opened lately, kept in GTK's list of recently used
//! files, which the main menu offers in a submenu, Open Recent.

use std::cell::Cell;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::ui::display_name;
use crate::window::Window;

/// The application the list records folders and files as opened by.
const APP: &str = "Craft";

/// The content type of folders.
const FOLDER: &str = "inode/directory";

/// How many folders and files a window offers.
const SHOWN: usize = 8;

/// The window's action opening the folder or file whose URI it is given, as
/// a project or in a tab.
pub const OPEN: &str = "win.open-recent";

/// The window's action forgetting every folder and file opened lately.
pub const CLEAR: &str = "win.clear-recent";

/// Forgets every folder and file Craft opened lately, leaving those other
/// applications opened.
pub fn clear() {
    let manager = gtk::RecentManager::default();
    for info in manager.items() {
        if info.has_application(APP) {
            // Gone already, if removed elsewhere meanwhile.
            let _ = manager.remove_item(&info.uri());
        }
    }
}

/// Notes that `folder` was opened as a project.
pub fn add_folder(folder: &gio::File) {
    add(folder, FOLDER);
}

/// Notes that `file` was opened on its own, outside any project.
pub fn add_file(file: &gio::File) {
    let name = file.basename();
    let (kind, _) = gio::content_type_guess(name.as_deref(), None);
    let mime = gio::content_type_get_mime_type(&kind);
    add(file, mime.as_deref().unwrap_or("text/plain"));
}

fn add(file: &gio::File, mime: &str) {
    let exec = format!("{} %u", glib::prgname().unwrap_or_default());
    let data = gtk::RecentData::new(None, None, mime, APP, &exec, &[], false);
    gtk::RecentManager::default().add_full(&file.uri(), &data);
}

/// Whether the recently opened `uri` is of a folder, not a file.
pub fn is_folder(uri: &str) -> bool {
    (gtk::RecentManager::default()
        .lookup_item(uri)
        .ok()
        .flatten())
    .is_some_and(|info| info.mime_type() == FOLDER)
}

/// Keeps `update` in step with the folders and files opened lately, until
/// `owner` is gone.
fn follow(owner: &impl IsA<glib::Object>, update: impl Fn(&[glib::GString]) + 'static) {
    let manager = gtk::RecentManager::default();
    update(&recent(&manager));
    let changed = manager.connect_changed(move |manager| update(&recent(manager)));
    let changed = Cell::new(Some(changed));
    owner.add_weak_ref_notify_local(move || {
        if let Some(changed) = changed.take() {
            manager.disconnect(changed);
        }
    });
}

/// A menu of the folders and files opened lately, latest first, each
/// opening as [`OPEN`] does, which keeps up as others are opened.
pub fn menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let weak = menu.downgrade();
    follow(&menu, move |recent| {
        let Some(menu) = weak.upgrade() else { return };
        menu.remove_all();
        if recent.is_empty() {
            // With an action the window lacks, it cannot be chosen.
            menu.append(Some("No Recent Items"), Some("win.nothing"));
            return;
        }
        let items = gio::Menu::new();
        for uri in recent {
            // Underscores in names would be taken as mnemonics.
            let label = display_name(&gio::File::for_uri(uri)).replace('_', "__");
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some(OPEN), Some(&uri.to_variant()));
            items.append_item(&item);
        }
        menu.append_section(None, &items);
        let clearing = gio::Menu::new();
        clearing.append(Some("_Clear Recents"), Some(CLEAR));
        menu.append_section(None, &clearing);
    });
    menu
}

/// The URIs of the folders and files opened lately that are still there,
/// latest first.
fn recent(manager: &gtk::RecentManager) -> Vec<glib::GString> {
    let mut recent: Vec<gtk::RecentInfo> = (manager.items().into_iter())
        .filter(|info| info.has_application(APP) && info.exists())
        .collect();
    recent.sort_by_key(|info| std::cmp::Reverse(info.modified()));
    (recent.into_iter())
        .take(SHOWN)
        .map(|info| info.uri())
        .collect()
}

/// Opens the folder or file at `uri` from `win`: a folder as a project, as
/// Open Folder would, and a file in a tab.
pub fn open(win: &Window, uri: &str) {
    let file = gio::File::for_uri(uri);
    if is_folder(uri) {
        win.open_project(&file);
    } else {
        win.open_files(vec![file]);
        win.present();
    }
}
