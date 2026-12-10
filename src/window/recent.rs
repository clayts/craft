//! Folders and files opened lately, kept in GTK's list of recently used
//! files, which a window offers while it has nothing open, where each can be
//! removed from the list, and in a submenu of the main menu, Open Recent.

use std::cell::Cell;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::ui::{display_name, menu_on_click};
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

/// A list of the folders and files opened lately that are still there,
/// latest first, which calls `open` with the URI of the one chosen and keeps
/// up as others are opened. Each can be removed from it by right-clicking.
/// It hides while there are none.
pub fn list(open: impl Fn(&str) + 'static) -> gtk::ListBox {
    let uris = gtk::StringList::new(&[]);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.bind_model(Some(&uris), row);
    list.connect_row_activated(glib::clone!(
        #[weak]
        uris,
        move |_, row| {
            let index = u32::try_from(row.index()).expect("rows are in the list");
            if let Some(uri) = uris.string(index) {
                open(&uri);
            }
        }
    ));
    let remove = gio::ActionEntry::builder("remove")
        .parameter_type(Some(glib::VariantTy::STRING))
        .activate(|_: &gio::SimpleActionGroup, _, uri| {
            if let Some(uri) = uri.and_then(glib::Variant::str) {
                // Gone already, if removed elsewhere meanwhile.
                let _ = gtk::RecentManager::default().remove_item(uri);
            }
        })
        .build();
    let actions = gio::SimpleActionGroup::new();
    actions.add_action_entries([remove]);
    list.insert_action_group("recent", Some(&actions));
    follow(
        &list,
        glib::clone!(
            #[weak]
            list,
            #[weak]
            uris,
            move |recent| {
                let shown: Vec<&str> = recent.iter().map(glib::GString::as_str).collect();
                uris.splice(0, uris.n_items(), &shown);
                list.set_visible(!shown.is_empty());
            }
        ),
    );
    list
}

/// A menu of the folders and files opened lately, latest first, each
/// opening as [`OPEN`] does, which keeps up as others are opened.
pub fn menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let weak = menu.downgrade();
    follow(&menu, move |recent| {
        let Some(menu) = weak.upgrade() else { return };
        menu.remove_all();
        for uri in recent {
            // Underscores in names would be taken as mnemonics.
            let label = display_name(&gio::File::for_uri(uri)).replace('_', "__");
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some(OPEN), Some(&uri.to_variant()));
            menu.append_item(&item);
        }
        if recent.is_empty() {
            // With an action the window lacks, it cannot be chosen.
            menu.append(Some("No Recent Items"), Some("win.nothing"));
        }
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

/// A row for the folder or file at `uri`: its name, and where it is, with a
/// menu to remove it from the list.
fn row(uri: &glib::Object) -> gtk::Widget {
    let uri = (uri.downcast_ref::<gtk::StringObject>())
        .expect("the list holds URIs")
        .string();
    let file = gio::File::for_uri(&uri);
    let row = adw::ActionRow::builder()
        .title(display_name(&file))
        .subtitle(crate::ui::location(&file))
        .use_markup(false)
        .activatable(true)
        .build();
    let icon = if is_folder(&uri) {
        "folder-symbolic"
    } else {
        "text-x-generic-symbolic"
    };
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    row.add_controller(menu_on_click(move |_| {
        let menu = gio::Menu::new();
        let remove = gio::MenuItem::new(Some("_Remove"), None);
        remove.set_action_and_target_value(Some("recent.remove"), Some(&uri.to_variant()));
        menu.append_item(&remove);
        Some(menu)
    }));
    row.upcast()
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
