//! Renaming and moving files and folders, the language servers running for
//! the project first updating what refers to them, such as imports, where
//! they would and are asked to.

use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gio, glib};

use crate::window::{Window, edits};

/// How long the servers have to say what to update, before the file is
/// moved without.
const WAIT: Duration = Duration::from_secs(10);

/// Whether a language server running for `win`'s project would update what
/// refers to `file`, or folder if `folder`, such as imports, were it renamed
/// or moved.
pub fn updates_imports(win: &Window, file: &gio::File, folder: bool) -> bool {
    win.imp().servers.update_imports(file, folder)
}

/// Renames or moves `old`, a file, or folder if `folder`, to `new`, making
/// the folders it goes into, and has the tabs editing it, or files in it,
/// edit them there. If `update`, the servers running for `win`'s project
/// first make the edits they would to what refers to it, such as imports,
/// leaving the files they change unsaved. Says in `win` what it could not
/// do.
pub async fn relocate(win: &Window, old: &gio::File, new: &gio::File, folder: bool, update: bool) {
    if update {
        let asking = win.imp().servers.will_rename(old, new, folder);
        match glib::future_with_timeout(WAIT, asking).await {
            Ok(edits) => {
                for (edit, origin) in edits {
                    // An edit that fails says why, and the file moves all
                    // the same.
                    edits::apply(win, edit, origin).await.ok();
                }
            }
            Err(_) => win.toast("The language servers took too long to say what to update"),
        }
    }
    if let Err(err) = shift(old, new).await {
        win.report("move", old, &err);
        return;
    }
    win.moved(old, new);
    win.imp().servers.did_rename(old, new, folder);
}

/// Moves `old` to `new`, making the folders it goes into, on another thread,
/// as moving a folder between file systems copies it, which can take a while.
async fn shift(old: &gio::File, new: &gio::File) -> Result<(), glib::Error> {
    let (old, new) = (old.clone(), new.clone());
    gio::spawn_blocking(move || {
        if let Some(parent) = new.parent()
            && let Err(err) = parent.make_directory_with_parents(gio::Cancellable::NONE)
            && !err.matches(gio::IOErrorEnum::Exists)
        {
            return Err(err);
        }
        old.move_(
            &new,
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
            None,
        )
    })
    .await
    .unwrap_or_else(|_| {
        Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            "the move failed",
        ))
    })
}
