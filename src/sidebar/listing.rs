//! Lists in the sidebar of what is found in files, such as matches or
//! problems: a row for each file, then one for each thing found in it.

use adw::prelude::*;
use gtk::{gio, glib};

/// A row of such a list: a file, and how many things are found in it, or
/// one of them.
pub enum Row<T> {
    File { file: gio::File, count: usize },
    Found { file: gio::File, found: T },
}

/// The rows listing `found` in `file`, under the file's own, if anything is.
pub fn rows<T: 'static>(file: &gio::File, found: Vec<T>) -> Vec<glib::BoxedAnyObject> {
    if found.is_empty() {
        return Vec::new();
    }
    let heading = Row::File {
        file: file.clone(),
        count: found.len(),
    };
    std::iter::once(heading)
        .chain(found.into_iter().map(|found| Row::Found {
            file: file.clone(),
            found,
        }))
        .map(glib::BoxedAnyObject::new)
        .collect()
}

/// A heading for what is listed of `file`: its name in bold, then the folder
/// it is in under `root`, dimmed.
pub fn heading(root: Option<&gio::File>, file: &gio::File) -> String {
    let name = file.basename().unwrap_or_default();
    let folder = (file.parent().zip(root))
        .and_then(|(parent, root)| root.relative_path(&parent))
        .unwrap_or_default();
    format!(
        "<b>{}</b>  <span alpha=\"55%\">{}</span>",
        glib::markup_escape_text(&name.to_string_lossy()),
        glib::markup_escape_text(&folder.to_string_lossy())
    )
}

/// A list of `model`'s rows, made by `factory`, in the sidebar's style. A
/// click activates a row at once. Nothing is selected, as rows would
/// otherwise be as the pointer passes over them.
pub fn view(
    model: &impl IsA<gio::ListModel>,
    factory: &gtk::SignalListItemFactory,
) -> gtk::ListView {
    gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(model.clone())))
        .factory(factory)
        .single_click_activate(true)
        .css_classes(["navigation-sidebar"])
        .build()
}

/// The list item that a list view's factory is handed as `item`.
pub fn list_item(item: &glib::Object) -> &gtk::ListItem {
    item.downcast_ref().expect("list views use list items")
}
