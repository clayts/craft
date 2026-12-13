//! Making the workspace edits of code actions and servers: to files' text,
//! opening those not open, and creating, renaming and trashing files.

use std::future::Future;

use adw::prelude::*;
use gtk::{gio, glib};
use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, ResourceOp, TextDocumentEdit, TextEdit, Uri,
    WorkspaceEdit,
};

use crate::lsp::{self, Origin};
use crate::ui::display_name;
use crate::window::Window;

/// A change that an edit makes, in order.
enum Step {
    /// Edits to the text of the file at a URI, each placed as before any is
    /// made, for the version of the text that the server had, if it says.
    Text(Uri, Option<i32>, Vec<TextEdit>),
    /// Creating, renaming or deleting a file.
    File(ResourceOp),
}

/// The changes `edit` makes, in order.
fn steps(edit: WorkspaceEdit) -> Vec<Step> {
    let text = |edit: TextDocumentEdit| {
        let edits = (edit.edits.into_iter())
            .map(|edit| match edit {
                OneOf::Left(edit) => edit,
                OneOf::Right(annotated) => annotated.text_edit,
            })
            .collect();
        let document = edit.text_document;
        Step::Text(document.uri, document.version, edits)
    };
    match (edit.document_changes, edit.changes) {
        (Some(DocumentChanges::Edits(edits)), _) => edits.into_iter().map(text).collect(),
        (Some(DocumentChanges::Operations(operations)), _) => (operations.into_iter())
            .map(|operation| match operation {
                DocumentChangeOperation::Edit(edit) => text(edit),
                DocumentChangeOperation::Op(operation) => Step::File(operation),
            })
            .collect(),
        (None, Some(changes)) => (changes.into_iter())
            .map(|(uri, edits)| Step::Text(uri, None, edits))
            .collect(),
        (None, None) => Vec::new(),
    }
}

/// Makes `edit`, from `origin`, a change at a time: to files open in any
/// window, or else opened in `win`, and to files themselves, a deleted one
/// going to the trash. Stops at a change it cannot make, saying why in `win`,
/// and fails with the reason.
pub fn apply(
    win: &Window,
    edit: WorkspaceEdit,
    origin: Origin,
) -> impl Future<Output = Result<(), String>> + use<> {
    let steps = steps(edit);
    let win = win.downgrade();
    async move {
        let result = make(&win, steps, &origin).await;
        if let (Err(reason), Some(win)) = (&result, win.upgrade()) {
            win.toast(&format!("Could not make the edit: {reason}"));
        }
        result
    }
}

async fn make(
    win: &glib::WeakRef<Window>,
    steps: Vec<Step>,
    origin: &Origin,
) -> Result<(), String> {
    let closed = || "the window was closed".to_owned();
    for step in steps {
        match step {
            Step::Text(uri, version, edits) => {
                let file = gio::File::for_uri(uri.as_str());
                let open = win.upgrade().ok_or_else(closed)?;
                let editor = (open.siblings().iter()).find_map(|window| window.editor_for(&file));
                let editor = match editor {
                    Some(editor) => {
                        if let Some(version) = version
                            && !origin.is_current(&editor, version)
                        {
                            return Err(format!("“{}” changed meanwhile", display_name(&file)));
                        }
                        editor
                    }
                    None => (Window::open(win, file.clone()).await)
                        .ok_or_else(|| format!("“{}” could not be opened", display_name(&file)))?,
                };
                lsp::apply_edits(editor.buffer().upcast_ref(), origin.encoding(), &edits);
            }
            Step::File(operation) => {
                let win = win.upgrade().ok_or_else(closed)?;
                change_file(&win, operation).await?;
            }
        }
    }
    Ok(())
}

/// Creates, renames or deletes a file, as `operation` says, and if it cannot,
/// says why.
async fn change_file(win: &Window, operation: ResourceOp) -> Result<(), String> {
    let uri = |uri: &Uri| gio::File::for_uri(uri.as_str());
    let failed = |action: &str, file: &gio::File, err: glib::Error| {
        format!(
            "could not {action} “{}”: {}",
            display_name(file),
            err.message()
        )
    };
    match operation {
        ResourceOp::Create(create) => {
            let file = uri(&create.uri);
            let (overwrite, ignore) = (create.options).map_or((None, None), |options| {
                (options.overwrite, options.ignore_if_exists)
            });
            if file.query_exists(gio::Cancellable::NONE) && overwrite != Some(true) {
                // A file in the way is an error, unless it is to be left be.
                return if ignore == Some(true) {
                    Ok(())
                } else {
                    Err(format!("“{}” exists already", display_name(&file)))
                };
            }
            (file.replace_contents_future(
                Vec::<u8>::new(),
                None,
                false,
                gio::FileCreateFlags::NONE,
            ))
            .await
            .map_err(|(_, err)| failed("create", &file, err))?;
            win.files_came_or_went();
            Ok(())
        }
        ResourceOp::Rename(rename) => {
            let (old, new) = (uri(&rename.old_uri), uri(&rename.new_uri));
            let (overwrite, ignore) = (rename.options).map_or((None, None), |options| {
                (options.overwrite, options.ignore_if_exists)
            });
            let overwrite = overwrite == Some(true);
            if !overwrite && ignore == Some(true) && new.query_exists(gio::Cancellable::NONE) {
                return Ok(());
            }
            let flags = if overwrite {
                gio::FileCopyFlags::OVERWRITE
            } else {
                gio::FileCopyFlags::NONE
            };
            // Moving a folder between file systems copies it, which can
            // take a while.
            let (from, to) = (old.clone(), new.clone());
            let moved =
                gio::spawn_blocking(move || from.move_(&to, flags, gio::Cancellable::NONE, None))
                    .await
                    .unwrap_or_else(|_| {
                        Err(glib::Error::new(
                            gio::IOErrorEnum::Failed,
                            "the move failed",
                        ))
                    });
            moved.map_err(|err| failed("rename", &old, err))?;
            win.moved(&old, &new);
            Ok(())
        }
        ResourceOp::Delete(delete) => {
            let file = uri(&delete.uri);
            let ignore_missing =
                (delete.options).and_then(|options| options.ignore_if_not_exists) == Some(true);
            match win.trash(&file).await {
                Err(err) if !(ignore_missing && err.matches(gio::IOErrorEnum::NotFound)) => {
                    Err(failed("move to the trash", &file, err))
                }
                _ => Ok(()),
            }
        }
    }
}
