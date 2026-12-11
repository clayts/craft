//! Growing and shrinking the selection by what the file's server says makes
//! sense to select around the cursor, such as a word, then the expression it
//! is in, then the statement, then the block, and back.

use adw::subclass::prelude::*;
use gtk::glib;
use gtk::prelude::*;

use crate::editor::Editor;
use crate::lsp::Document;

/// Selects the smallest of what the first of `editor`'s servers that can
/// say makes sense to select around the cursor that holds more than the
/// selection, if there is one, remembering the selection to go back to.
pub fn grow(editor: &Editor) {
    let Some(document) = editor.serving(Document::selects) else {
        return;
    };
    let buffer = editor.buffer();
    let (start, end) = bounds(&buffer);
    let request = document.selection_ranges(&editor.cursor());
    let encoding = document.encoding();
    let editor = editor.downgrade();
    glib::spawn_future_local(async move {
        let ranges = request.await;
        let Some(editor) = editor.upgrade() else {
            return;
        };
        let buffer = editor.buffer();
        // Moot once the selection has changed meanwhile.
        if bounds(&buffer) != (start, end) {
            return;
        }
        let larger = (ranges.into_iter())
            .map(|range| {
                let from = encoding.iter_at(&buffer, range.start).offset();
                (from, encoding.iter_at(&buffer, range.end).offset())
            })
            .find(|&(from, to)| from <= start && to >= end && (from, to) != (start, end));
        let Some((from, to)) = larger else {
            return;
        };
        let mut grown = editor.imp().grown.borrow_mut();
        // Shrinking goes back only through what growing selected.
        if grown.last() != Some(&(start, end)) {
            grown.clear();
            grown.push((start, end));
        }
        grown.push((from, to));
        drop(grown);
        select(&editor, from, to);
    });
}

/// Selects what was selected before the selection last grew, if it has not
/// changed since.
pub fn shrink(editor: &Editor) {
    let buffer = editor.buffer();
    let mut grown = editor.imp().grown.borrow_mut();
    if grown.last() != Some(&bounds(&buffer)) {
        grown.clear();
        return;
    }
    grown.pop();
    let Some(&(from, to)) = grown.last() else {
        return;
    };
    if grown.len() == 1 {
        grown.clear();
    }
    drop(grown);
    select(editor, from, to);
}

/// The offsets of the selection's bounds, or of the cursor twice.
fn bounds(buffer: &impl IsA<gtk::TextBuffer>) -> (i32, i32) {
    let (start, end) = (buffer.selection_bounds()).unwrap_or_else(|| {
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        (cursor, cursor)
    });
    (start.offset(), end.offset())
}

/// Selects from offset `from` to `to`, with the cursor at the end, in view.
fn select(editor: &Editor, from: i32, to: i32) {
    let buffer = editor.buffer();
    let (start, end) = (buffer.iter_at_offset(from), buffer.iter_at_offset(to));
    buffer.select_range(&end, &start);
    let view = editor.view();
    view.scroll_mark_onscreen(&buffer.get_insert());
}
