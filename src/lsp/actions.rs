//! Code actions: what a language server offers to do with some code, such as
//! fixing what it finds wrong there, or reworking it, and doing it: making its
//! edits, then having the server run its command, if it has one.

use std::rc::{Rc, Weak};

use gtk::prelude::*;
use lsp_types::request::{CodeActionRequest, CodeActionResolveRequest, ExecuteCommand};
use lsp_types::{
    CodeActionContext, CodeActionOrCommand, CodeActionParams, CodeActionProviderCapability,
    CodeActionTriggerKind, Diagnostic, ExecuteCommandParams, PartialResultParams, Position, Range,
    TextDocumentIdentifier, TextEdit, WorkDoneProgressParams,
};

use super::Encoding;
use super::client::Client;
use super::position::Cursor;
use crate::editor::{Editor, line_end};

/// Something a server offers to do.
pub struct Action {
    client: Rc<Client>,
    offer: CodeActionOrCommand,
}

/// The server an edit comes from, whose encoding its positions are in, and
/// whose versions of documents those it names are.
#[derive(Clone)]
pub struct Origin {
    client: Weak<Client>,
    encoding: Encoding,
}

impl Origin {
    pub(super) fn new(client: &Rc<Client>) -> Self {
        Self {
            client: Rc::downgrade(client),
            encoding: client.encoding(),
        }
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// Whether `editor`'s text may still be the server's `version` of it:
    /// unless the editor's document is with the server, and at another
    /// version, as the text has changed since the server made the edit.
    pub fn is_current(&self, editor: &Editor, version: i32) -> bool {
        let Some(document) = editor.document() else {
            return true;
        };
        let theirs =
            (self.client.upgrade()).is_some_and(|client| Rc::ptr_eq(&client, document.client()));
        !theirs || document.version() == version
    }
}

/// What `client` offers to do with `range` of `document`, where it found
/// `diagnostics`, but for what it says cannot be done now.
pub(super) async fn request(
    client: Rc<Client>,
    document: TextDocumentIdentifier,
    range: Range,
    diagnostics: Vec<Diagnostic>,
) -> Vec<Action> {
    let params = CodeActionParams {
        text_document: document,
        range,
        context: CodeActionContext {
            diagnostics,
            only: None,
            trigger_kind: Some(CodeActionTriggerKind::INVOKED),
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    let Ok(Some(offers)) = client.request::<CodeActionRequest>(params).await else {
        return Vec::new();
    };
    (offers.into_iter())
        .filter(|offer| {
            !matches!(offer, CodeActionOrCommand::CodeAction(action) if action.disabled.is_some())
        })
        .map(|offer| Action {
            client: Rc::clone(&client),
            offer,
        })
        .collect()
}

impl Action {
    /// What the action does, as the server puts it.
    pub fn title(&self) -> &str {
        match &self.offer {
            CodeActionOrCommand::Command(command) => &command.title,
            CodeActionOrCommand::CodeAction(action) => &action.title,
        }
    }

    /// Whether it fixes what the server finds wrong, rather than reworking
    /// code.
    pub fn is_quick_fix(&self) -> bool {
        matches!(&self.offer, CodeActionOrCommand::CodeAction(action)
        if action.kind.as_ref().is_some_and(|kind| {
            kind.as_str() == "quickfix" || kind.as_str().starts_with("quickfix.")
        }))
    }

    /// Whether the server takes it for the one to do, of several fixes.
    pub fn is_preferred(&self) -> bool {
        matches!(&self.offer, CodeActionOrCommand::CodeAction(action) if action.is_preferred == Some(true))
    }

    /// Does it: has the window make its edits, asking the server for them
    /// first if it left them out, then, once they are made, has the server
    /// run its command, as that may count on them.
    pub async fn perform(self) {
        let resolvable = self.resolvable();
        let (edit, command) = match self.offer {
            CodeActionOrCommand::Command(command) => (None, Some(command)),
            CodeActionOrCommand::CodeAction(action) => {
                let action = if action.edit.is_none() && resolvable {
                    (self.client)
                        .request::<CodeActionResolveRequest>(action.clone())
                        .await
                        .unwrap_or(action)
                } else {
                    action
                };
                (action.edit, action.command)
            }
        };
        if let Some(edit) = edit
            && self.client.edit(edit).await.is_err()
        {
            return;
        }
        if let Some(command) = command {
            let params = ExecuteCommandParams {
                command: command.command,
                arguments: command.arguments.unwrap_or_default(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            };
            // Whatever it does, it does by asking Craft to make edits, or
            // by itself.
            let _ = self.client.request::<ExecuteCommand>(params).await;
        }
    }

    /// Whether the server fills in actions' edits only once asked to.
    fn resolvable(&self) -> bool {
        self.client.capabilities().is_some_and(|capabilities| {
            matches!(
                &capabilities.code_action_provider,
                Some(CodeActionProviderCapability::Options(options))
                    if options.resolve_provider == Some(true)
            )
        })
    }
}

/// Makes `edits`, whose positions are in `encoding`, to `buffer`, together, as
/// one action to undo. Each is where it was before any was made, as servers
/// give them, and of several at one place, each goes after those before it.
/// Should one replace the text the cursor is in, the cursor stays as many
/// lines and columns into the new text as it was into the old, as far as the
/// new text goes, rather than going to an end of it.
pub fn apply_edits(buffer: &gtk::TextBuffer, encoding: Encoding, edits: &[TextEdit]) {
    let insert = buffer.get_insert();
    let mut cursor: Option<gtk::TextMark> = None;
    buffer.begin_user_action();
    for (start, end, text) in mark(buffer, encoding, edits) {
        let (mut from, mut to) = (buffer.iter_at_mark(&start), buffer.iter_at_mark(&end));
        buffer.delete_mark(&start);
        buffer.delete_mark(&end);
        let at = buffer.iter_at_mark(&insert);
        let into = (cursor.is_none() && from <= at && at < to).then(|| {
            let lines = at.line() - from.line();
            let column = if lines == 0 {
                at.line_offset() - from.line_offset()
            } else {
                at.line_offset()
            };
            (lines, column)
        });
        buffer.delete(&mut from, &mut to);
        let new = buffer.create_mark(None, &from, true);
        buffer.insert(&mut from, text);
        if let Some((lines, column)) = into {
            let place = within(&buffer.iter_at_mark(&new), &from, lines, column);
            // Moving on with whatever is inserted before it.
            cursor = Some(buffer.create_mark(None, &place, false));
        }
        buffer.delete_mark(&new);
    }
    buffer.end_user_action();
    if let Some(cursor) = cursor {
        buffer.place_cursor(&buffer.iter_at_mark(&cursor));
        buffer.delete_mark(&cursor);
    }
}

/// Replaces the whole of `buffer`'s text with `text`, as [`apply_edits`]
/// does.
pub fn replace_all(buffer: &gtk::TextBuffer, text: &str) {
    let end = Position::new(u32::try_from(buffer.line_count()).unwrap_or(u32::MAX), 0);
    let edit = TextEdit::new(Range::new(Position::new(0, 0), end), text.to_owned());
    apply_edits(buffer, Encoding::Utf8, &[edit]);
}

/// Marks the text that each of `edits`, in `encoding`, replaces, with the
/// edit's new text, in the order to make them in: from the last to the
/// first, so that making one moves none yet to be made, and of several at
/// one place, from the last given, as each goes in before those made there
/// already. The marks keep left of what is inserted at them, so that what
/// goes in at an edit's start or end before it is made goes after its text.
/// An edit of many lines is marked as the lines it changes, as one replacing
/// a whole file to format it would take the cursor and the view from their
/// places.
pub(super) fn mark<'a>(
    buffer: &gtk::TextBuffer,
    encoding: Encoding,
    edits: &'a [TextEdit],
) -> Vec<(gtk::TextMark, gtk::TextMark, &'a str)> {
    let mut order: Vec<&TextEdit> = edits.iter().collect();
    // Stably, keeping the order given of those at one place.
    order.sort_by_key(|edit| edit.range.start);
    let mut cursor = Cursor::new(buffer, encoding);
    let mut marked = Vec::new();
    for edit in order {
        let start = cursor.iter_at(edit.range.start);
        let end = cursor.iter_at(edit.range.end);
        let mark = |iter: &gtk::TextIter| buffer.create_mark(None, iter, true);
        if start.line() == end.line() {
            marked.push((mark(&start), mark(&end), edit.new_text.as_str()));
            continue;
        }
        for (range, text) in super::diff::hunks(&start.slice(&end), &edit.new_text) {
            let at = |offset: usize| {
                let mut iter = start;
                iter.forward_chars(i32::try_from(offset).unwrap_or(i32::MAX));
                iter
            };
            marked.push((mark(&at(range.start)), mark(&at(range.end)), text));
        }
    }
    marked.reverse();
    marked
}

/// Replaces the text between the marks `start` and `end` with `text`, and
/// deletes the marks.
pub(super) fn replace(
    buffer: &gtk::TextBuffer,
    start: &gtk::TextMark,
    end: &gtk::TextMark,
    text: &str,
) {
    let (mut from, mut to) = (buffer.iter_at_mark(start), buffer.iter_at_mark(end));
    buffer.delete_mark(start);
    buffer.delete_mark(end);
    buffer.delete(&mut from, &mut to);
    buffer.insert(&mut from, text);
}

/// The place `lines` lines and `column` characters into the text from
/// `start` to `end`, or the end of that line, or of the text, if sooner.
fn within(start: &gtk::TextIter, end: &gtk::TextIter, lines: i32, column: i32) -> gtk::TextIter {
    let mut place = *start;
    if lines > 0 && (!place.forward_lines(lines) || place > *end) {
        return *end;
    }
    let line_end = line_end(&place);
    place.forward_chars(column);
    place.min(line_end).min(*end)
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use lsp_types::{Position, Range, TextEdit};

    use super::{Encoding, apply_edits};

    /// Runs `test` on GTK's thread, unless there is no display for GTK, as
    /// in a build's sandbox.
    fn with_gtk(test: impl FnOnce() + Send + std::panic::UnwindSafe + 'static) {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            eprintln!("skipped, as GTK has no display");
            return;
        }
        gtk::test_synced(test);
    }

    fn edit(start: (u32, u32), end: (u32, u32), text: &str) -> TextEdit {
        TextEdit::new(
            Range::new(Position::new(start.0, start.1), Position::new(end.0, end.1)),
            text.to_owned(),
        )
    }

    /// `text` after `edits`, with the cursor shown as `|`, where it was
    /// before them as `|` shows in `text`.
    fn edited(text: &str, edits: &[TextEdit]) -> String {
        let buffer = gtk::TextBuffer::new(None);
        let at = text.find('|').expect("the text shows the cursor");
        buffer.set_text(&text.replace('|', ""));
        let offset = i32::try_from(text[..at].chars().count()).expect("the text is short");
        buffer.place_cursor(&buffer.iter_at_offset(offset));
        apply_edits(&buffer, Encoding::Utf16, edits);
        let mut result = (buffer.text(&buffer.start_iter(), &buffer.end_iter(), true)).to_string();
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset();
        let at =
            (result.char_indices()).nth(usize::try_from(cursor).expect("offsets are positive"));
        result.insert(at.map_or(result.len(), |(at, _)| at), '|');
        result
    }

    #[test]
    fn edits_at_one_place_go_in_the_order_given() {
        with_gtk(|| {
            let inserts = [edit((0, 0), (0, 0), "a"), edit((0, 0), (0, 0), "b")];
            assert_eq!(edited("|x", &inserts), "ab|x");
            // Inserts, then a replacement, as servers add imports.
            let mixed = [
                edit((0, 0), (0, 0), "use a;\n"),
                edit((0, 0), (0, 3), "bar"),
            ];
            assert_eq!(edited("foo|();", &mixed), "use a;\nbar|();");
            // What goes in at the end of a replacement goes after it.
            let adjacent = [edit((0, 0), (0, 3), "bar"), edit((0, 3), (0, 3), "!")];
            assert_eq!(edited("foo|", &adjacent), "bar!|");
        });
    }

    #[test]
    fn edits_apply_where_they_were() {
        with_gtk(|| {
            let edits = [
                edit((2, 0), (2, 1), "C"),
                edit((0, 0), (0, 1), "AA\nA"),
                edit((1, 1), (1, 1), "b"),
            ];
            assert_eq!(edited("a\nb|\nc", &edits), "AA\nA\nbb|\nC");
        });
    }

    #[test]
    fn the_cursor_keeps_its_place_in_replaced_text() {
        with_gtk(|| {
            // As a formatter that replaces the whole text would leave it.
            let whole = [edit((0, 0), (2, 0), "fn  main()\n{\n")];
            assert_eq!(edited("fn main()\n{|\n", &whole), "fn  main()\n{|\n");
            // Only as far as the new text goes.
            let shorter = [edit((0, 0), (0, 6), "ab")];
            assert_eq!(edited("abcd|ef", &shorter), "ab|");
            // A minimal edit before it moves it along with the text.
            let before = [edit((0, 0), (0, 0), "\n")];
            assert_eq!(edited("a|b", &before), "\na|b");
        });
    }
}
