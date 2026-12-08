//! Projects opened lately, kept in GTK's list of recently used files, which
//! a window offers while it has none open, and in a dialog, Open Recent.

use std::cell::Cell;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::ui::display_name;
use crate::window::Window;

/// The application the list records the projects as opened by.
const APP: &str = "Craft";

/// The content type of folders.
const FOLDER: &str = "inode/directory";

/// How many projects a window offers.
const SHOWN: usize = 8;

/// Notes that `folder` was opened as a project.
pub fn add(folder: &gio::File) {
    let exec = format!("{} %u", glib::prgname().unwrap_or_default());
    let data = gtk::RecentData::new(None, None, FOLDER, APP, &exec, &[], false);
    gtk::RecentManager::default().add_full(&folder.uri(), &data);
}

/// A list of the projects opened lately that are still there, latest first,
/// which calls `open` with the one chosen and keeps up as others are opened.
/// It hides while there are none.
pub fn list(open: impl Fn(gio::File) + 'static) -> gtk::ListBox {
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
                open(gio::File::for_uri(&uri));
            }
        }
    ));
    let manager = gtk::RecentManager::default();
    let update = glib::clone!(
        #[weak]
        list,
        move |manager: &gtk::RecentManager| {
            let projects = projects(manager);
            let projects: Vec<&str> = projects.iter().map(glib::GString::as_str).collect();
            uris.splice(0, uris.n_items(), &projects);
            list.set_visible(!projects.is_empty());
        }
    );
    update(&manager);
    let changed = Cell::new(Some(manager.connect_changed(update)));
    list.connect_destroy(move |_| {
        if let Some(changed) = changed.take() {
            manager.disconnect(changed);
        }
    });
    list
}

/// Shows a dialog of the projects opened lately, opening the one chosen as
/// Open Folder would.
pub fn show(win: &Window) {
    let dialog = adw::Dialog::builder()
        .title("Open Recent")
        .content_width(440)
        .build();
    let list = list(glib::clone!(
        #[weak]
        win,
        #[weak]
        dialog,
        move |folder| {
            dialog.close();
            win.open_project(&folder);
        }
    ));
    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title("No Recent Folders")
        .css_classes(["compact"])
        .build();
    list.bind_property("visible", &empty, "visible")
        .invert_boolean()
        .sync_create()
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(6)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(&list);
    content.append(&empty);
    let view = adw::ToolbarView::builder()
        .content(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .child(&content)
                .build(),
        )
        .build();
    view.add_top_bar(&adw::HeaderBar::new());
    dialog.set_child(Some(&view));
    dialog.present(Some(win));
    if let Some(row) = list.row_at_index(0) {
        row.grab_focus();
    }
}

/// The URIs of the projects opened lately that are still there, latest first.
fn projects(manager: &gtk::RecentManager) -> Vec<glib::GString> {
    let mut projects: Vec<gtk::RecentInfo> = (manager.items().into_iter())
        .filter(|info| info.mime_type() == FOLDER && info.has_application(APP) && info.exists())
        .collect();
    projects.sort_by_key(|info| std::cmp::Reverse(info.modified()));
    (projects.into_iter())
        .take(SHOWN)
        .map(|info| info.uri())
        .collect()
}

/// A row for the project at `uri`: its name, and where it is.
fn row(uri: &glib::Object) -> gtk::Widget {
    let uri = (uri.downcast_ref::<gtk::StringObject>())
        .expect("the list holds URIs")
        .string();
    let folder = gio::File::for_uri(&uri);
    let row = adw::ActionRow::builder()
        .title(display_name(&folder))
        .subtitle(crate::ui::location(&folder))
        .use_markup(false)
        .activatable(true)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
    row.upcast()
}
