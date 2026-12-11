//! Linked editing: where the file's server says ranges are edited together,
//! such as the names in an HTML element's opening and closing tags, what is
//! typed in one of them, with the cursor in it, is made of the others too,
//! in the same step to undo, so long as the server's pattern for them, if
//! any, matches.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use lsp_types::LinkedEditingRanges;

use crate::editor::Editor;
use crate::lsp::{Document, Encoding};
use crate::ui::{Latest, Timer};

/// How long the cursor stays put before the ranges linked there are asked
/// for: little, to have them before typing starts.
const DELAY: Duration = Duration::from_millis(80);

/// What the text of linked ranges is to match, where the server does not
/// say: any characters but spaces and those that end names in markup and
/// code, or none.
const NAME: &str = r#"[^\s<>/\\"'=`~!@#$%^&*()+\[\]{}|;,?]*"#;

/// A range linked to others, its marks keeping to it as the text changes,
/// and taking in what is typed at either end.
struct Linked {
    start: gtk::TextMark,
    end: gtk::TextMark,
}

impl Linked {
    fn bounds(&self, buffer: &gtk::TextBuffer) -> (gtk::TextIter, gtk::TextIter) {
        (
            buffer.iter_at_mark(&self.start),
            buffer.iter_at_mark(&self.end),
        )
    }

    /// Whether it holds from `start` to `end`, at its ends too.
    fn holds(&self, buffer: &gtk::TextBuffer, start: &gtk::TextIter, end: &gtk::TextIter) -> bool {
        let (own_start, own_end) = self.bounds(buffer);
        own_start <= *start && *end <= own_end
    }
}

#[derive(Default)]
struct State {
    editor: glib::WeakRef<Editor>,
    /// The ranges linked where the cursor is, if any are.
    linked: RefCell<Vec<Linked>>,
    /// What their text must match, whole, if the server says.
    pattern: RefCell<Option<glib::Regex>>,
    /// Whether an edit of the user's is under way, which the ranges follow.
    acting: Cell<bool>,
    /// The range the user's edit is in, which the others are to match once
    /// it is done.
    edited: Cell<Option<usize>>,
    /// Whether the others are being made to match, which is no edit of the
    /// user's.
    matching: Cell<bool>,
    /// Counts changes to the text, for a late answer to be known as moot.
    changes: Cell<u64>,
    /// Asks once the cursor has stayed put.
    timer: Timer,
    /// The latest request, which a later one makes moot.
    request: Latest,
}

/// Has what is typed in `editor`, in a range its server links to others, be
/// made of them too.
pub fn attach(editor: &Editor) {
    let buffer = editor.buffer();
    let state = Rc::new(State {
        editor: editor.downgrade(),
        ..State::default()
    });
    // Before the buffer's own handlers change the text, while the place of
    // the change is known.
    buffer.connect_insert_text(glib::clone!(
        #[weak]
        state,
        move |buffer, at, _| editing(&state, buffer.upcast_ref(), at, at)
    ));
    buffer.connect_delete_range(glib::clone!(
        #[weak]
        state,
        move |buffer, start, end| editing(&state, buffer.upcast_ref(), start, end)
    ));
    buffer.connect_changed(glib::clone!(
        #[weak]
        state,
        move |_| state.changes.set(state.changes.get() + 1)
    ));
    buffer.connect_begin_user_action(glib::clone!(
        #[weak]
        state,
        move |_| state.acting.set(true)
    ));
    // Before the buffer's own handler, which ends the step to undo, for the
    // others to change in the same step. This handler owns the state, the
    // others holding it weakly.
    buffer.connect_end_user_action(glib::clone!(
        #[strong]
        state,
        move |buffer| {
            state.acting.set(false);
            if let Some(edited) = state.edited.take() {
                follow(&state, buffer.upcast_ref(), edited);
            }
        }
    ));
    buffer.connect_mark_set(glib::clone!(
        #[weak]
        state,
        move |buffer, _, mark| {
            if *mark == buffer.get_insert() || *mark == buffer.selection_bound() {
                moved(&state, buffer.upcast_ref());
            }
        }
    ));
}

/// Notes which range the change from `start` to `end` is in, should it be
/// the user's and in one, or else lets the ranges go.
fn editing(state: &State, buffer: &gtk::TextBuffer, start: &gtk::TextIter, end: &gtk::TextIter) {
    if state.matching.get() {
        return;
    }
    let within = (state.linked.borrow().iter()).position(|linked| linked.holds(buffer, start, end));
    match within {
        Some(index)
            if state.acting.get() && state.edited.get().is_none_or(|edited| edited == index) =>
        {
            state.edited.set(Some(index));
        }
        _ => unlink(state, buffer),
    }
}

/// Makes the other ranges' text that of the range at `edited`, unless it
/// no longer matches the server's pattern, when it lets them go.
fn follow(state: &State, buffer: &gtk::TextBuffer, edited: usize) {
    let text = {
        let linked = state.linked.borrow();
        let Some(range) = linked.get(edited) else {
            return;
        };
        let (start, end) = range.bounds(buffer);
        start.text(&end)
    };
    let fits = (state.pattern.borrow().as_ref()).is_none_or(|pattern| {
        pattern
            .match_(text.as_gstr(), glib::RegexMatchFlags::empty())
            .is_ok_and(|found| found.matches())
    });
    if !fits {
        unlink(state, buffer);
        return;
    }
    state.matching.set(true);
    for (index, range) in state.linked.borrow().iter().enumerate() {
        let (mut start, mut end) = range.bounds(buffer);
        if index != edited && start.text(&end) != text {
            buffer.delete(&mut start, &mut end);
            buffer.insert(&mut start, &text);
        }
    }
    state.matching.set(false);
}

/// Asks for the ranges linked where the cursor is once it stays put, letting
/// those there are go, unless it is in one of them still.
fn moved(state: &Rc<State>, buffer: &gtk::TextBuffer) {
    if state.matching.get() || state.acting.get() {
        return;
    }
    let cursor = buffer.iter_at_mark(&buffer.get_insert());
    let within =
        (state.linked.borrow().iter()).any(|linked| linked.holds(buffer, &cursor, &cursor));
    if within && !buffer.has_selection() {
        return;
    }
    unlink(state, buffer);
    if buffer.has_selection() {
        state.timer.stop();
        return;
    }
    let weak = Rc::downgrade(state);
    state.timer.start(DELAY, move || {
        if let Some(state) = weak.upgrade() {
            ask(&state);
        }
    });
}

/// Asks the first of the file's servers that links ranges for those linked
/// where the cursor is, and takes them up, should the text and the cursor
/// be as they were.
fn ask(state: &Rc<State>) {
    let Some(editor) = state.editor.upgrade() else {
        return;
    };
    let Some(document) = editor.serving(Document::links) else {
        return;
    };
    let cursor = editor.cursor();
    let (offset, changes) = (cursor.offset(), state.changes.get());
    let (request, encoding) = (document.linked_ranges(&cursor), document.encoding());
    state.request.run(glib::clone!(
        #[weak]
        state,
        async move {
            let Some(found) = request.await else {
                return;
            };
            let Some(editor) = state.editor.upgrade() else {
                return;
            };
            let buffer = editor.buffer();
            if buffer.cursor_position() == offset && state.changes.get() == changes {
                link(&state, buffer.upcast_ref(), &found, encoding);
            }
        }
    ));
}

/// Takes up the ranges `found`, their positions in `encoding`, should the
/// cursor be in one of them, and they be more than one.
fn link(state: &State, buffer: &gtk::TextBuffer, found: &LinkedEditingRanges, encoding: Encoding) {
    unlink(state, buffer);
    let cursor = buffer.iter_at_mark(&buffer.get_insert());
    let bounds: Vec<(gtk::TextIter, gtk::TextIter)> = (found.ranges.iter())
        .map(|range| {
            (
                encoding.iter_at(buffer, range.start),
                encoding.iter_at(buffer, range.end),
            )
        })
        .collect();
    let within = (bounds.iter()).any(|(start, end)| *start <= cursor && cursor <= *end);
    if bounds.len() < 2 || !within {
        return;
    }
    *state.linked.borrow_mut() = (bounds.iter())
        .map(|(start, end)| Linked {
            start: buffer.create_mark(None, start, true),
            end: buffer.create_mark(None, end, false),
        })
        .collect();
    // The whole of the text is to match, as JavaScript's patterns are
    // written, which GLib's mostly take. Without one, a name, as an editor
    // takes it: no spaces, quotes or the like, so that what comes after it,
    // such as an attribute, stays its own.
    let pattern = found.word_pattern.as_deref().unwrap_or(NAME);
    *state.pattern.borrow_mut() = glib::Regex::new(
        &format!("^(?:{pattern})$"),
        glib::RegexCompileFlags::empty(),
        glib::RegexMatchFlags::empty(),
    )
    .ok()
    .flatten();
}

/// Lets the ranges linked go.
fn unlink(state: &State, buffer: &gtk::TextBuffer) {
    state.edited.set(None);
    state.pattern.take();
    for linked in state.linked.take() {
        buffer.delete_mark(&linked.start);
        buffer.delete_mark(&linked.end);
    }
}
