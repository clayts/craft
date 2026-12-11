//! Renaming a symbol: a popover at the cursor asks for the new name, and the
//! language server's edits rename it everywhere.

use std::future::Future;

use adw::prelude::*;
use gtk::glib;

use crate::editor::Editor;
use crate::lsp::Document;
use crate::ui::prompt;
use crate::window::Window;

/// Asks for a new name for what is at the selected tab's cursor, if its
/// server can rename it, then renames it, or says why not.
pub fn rename(win: &Window) {
    let Some(editor) = win.current_editor() else {
        return;
    };
    let Some(document) = editor.serving(Document::renames) else {
        win.toast("No language server to rename with");
        return;
    };
    let prepare = document.prepare_rename(&editor.cursor());
    let encoding = document.encoding();
    let generation = editor.generation();
    let (win, editor) = (win.downgrade(), editor.downgrade());
    glib::spawn_future_local(async move {
        let prepared = prepare.await;
        let (Some(win), Some(editor)) = (win.upgrade(), editor.upgrade()) else {
            return;
        };
        // Moot once the text has changed, or another tab is selected.
        if editor.generation() != generation || win.current_editor().as_ref() != Some(&editor) {
            return;
        }
        let Some((range, name)) = prepared else {
            win.toast("Nothing to rename here");
            return;
        };
        let buffer = editor.buffer();
        let (start, end) = (
            encoding.iter_at(&buffer, range.start),
            encoding.iter_at(&buffer, range.end),
        );
        ask(&editor, (&start, &end), &name);
    });
}

/// Asks, in a popover pointing to the text from `start` to `end` in
/// `editor`, for a new name in place of `name`, then renames what is at the
/// cursor to it.
fn ask(editor: &Editor, (start, end): (&gtk::TextIter, &gtk::TextIter), name: &str) {
    let entry = gtk::Entry::builder().text(name).width_chars(24).build();
    let (popover, _, button) = prompt(&entry, "_Rename");
    let name = name.to_owned();
    entry.connect_changed(glib::clone!(
        #[weak]
        button,
        move |entry| {
            let text = entry.text();
            button.set_sensitive(!text.trim().is_empty() && text.trim() != name);
        }
    ));
    button.connect_clicked(glib::clone!(
        #[weak]
        entry,
        #[weak]
        popover,
        #[weak]
        editor,
        move |_| {
            let new_name = entry.text().trim().to_owned();
            popover.popdown();
            editor.grab_focus();
            glib::spawn_future_local(rename_at(&editor, &editor.cursor(), &new_name));
        }
    ));
    editor.pop_up(&popover, start, end);
    entry.grab_focus();
}

/// Renames what is at `at` in `editor` to `name` everywhere, with its
/// server's edits, saying why not if it cannot. Returns whether it did.
/// Nothing is renamed if the text changes while the server works, as its
/// edits are for the text as it was.
pub fn rename_at(
    editor: &Editor,
    at: &gtk::TextIter,
    name: &str,
) -> impl Future<Output = bool> + use<> {
    let request = (editor.serving(Document::renames))
        .map(|document| (document.rename(at, name), document.origin()));
    let generation = editor.generation();
    let editor = editor.downgrade();
    async move {
        let result = match request {
            Some((rename, origin)) => Some((rename.await, origin)),
            None => None,
        };
        let Some(editor) = editor.upgrade() else {
            return false;
        };
        let Some(win) = editor.root().and_downcast::<Window>() else {
            return false;
        };
        let Some((result, origin)) = result else {
            win.toast("No language server to rename with");
            return false;
        };
        if editor.generation() != generation {
            win.toast("The text changed while renaming, so nothing was renamed");
            return false;
        }
        match result {
            Ok(Some(edit)) => crate::window::edits::apply(&win, edit, origin)
                .await
                .is_ok(),
            Ok(None) => {
                win.toast("Nothing was renamed");
                false
            }
            Err(Some(reason)) => {
                win.toast(&format!("Could not rename: {reason}"));
                false
            }
            Err(None) => false,
        }
    }
}
