//! Uses: a moment after the cursor stops, where what is there is used in the
//! file, as the file's server says, shows behind each use, until the text
//! changes, something is selected, or the cursor leaves the uses shown for
//! somewhere else.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};
use sourceview::prelude::*;

use crate::config;
use crate::editor::Editor;
use crate::lsp::Document;
use crate::ui::{Latest, Timer};

/// How long the cursor stays put before its uses are asked for.
const DELAY: Duration = Duration::from_millis(250);

/// How strongly uses are marked, by default, with the text's colour.
const STRENGTH: f32 = 0.14;

struct State {
    editor: glib::WeakRef<Editor>,
    /// Behind each use shown.
    tag: gtk::TextTag,
    /// Asks once the cursor has stayed put.
    timer: Timer,
    /// The latest request, which a change or a later one makes moot.
    request: Latest,
}

/// Has `editor` show where what is at its cursor is used.
pub fn attach(editor: &Editor) {
    let buffer = editor.buffer();
    let tag = gtk::TextTag::new(None);
    buffer.tag_table().add(&tag);
    // Below other tags, such as those that mark a diff's lines.
    tag.set_priority(0);
    let state = Rc::new(State {
        editor: editor.downgrade(),
        tag,
        timer: Timer::default(),
        request: Latest::default(),
    });
    color(&state);
    // As the scheme follows the style.
    buffer.connect_style_scheme_notify(glib::clone!(
        #[weak]
        state,
        move |_| color(&state)
    ));
    // What shows is moot once the text changes. This handler owns the
    // state, the others holding it weakly.
    buffer.connect_changed(glib::clone!(
        #[strong]
        state,
        move |buffer| {
            state.request.cancel();
            buffer.remove_tag(&state.tag, &buffer.start_iter(), &buffer.end_iter());
        }
    ));
    buffer.connect_mark_set(glib::clone!(
        #[weak]
        state,
        move |buffer, _, mark| {
            if *mark == buffer.get_insert() || *mark == buffer.selection_bound() {
                moved(&state, buffer);
            }
        }
    ));
}

/// Asks for the uses of what is at the cursor once it stays put, hiding
/// those shown unless it is among them still.
fn moved(state: &Rc<State>, buffer: &sourceview::Buffer) {
    let cursor = buffer.iter_at_mark(&buffer.get_insert());
    let among = cursor.has_tag(&state.tag) || cursor.ends_tag(Some(&state.tag));
    if buffer.has_selection() || !among {
        state.request.cancel();
        buffer.remove_tag(&state.tag, &buffer.start_iter(), &buffer.end_iter());
    }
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

/// Asks the first of the file's servers that finds uses for those of what
/// is at the cursor, and shows them, in place of any shown.
fn ask(state: &Rc<State>) {
    let Some(editor) = state.editor.upgrade() else {
        return;
    };
    let buffer = editor.buffer();
    let Some(document) = editor.serving(Document::finds_uses) else {
        buffer.remove_tag(&state.tag, &buffer.start_iter(), &buffer.end_iter());
        return;
    };
    let cursor = editor.cursor();
    let offset = cursor.offset();
    let (uses, encoding) = (document.uses(&cursor), document.encoding());
    state.request.run(glib::clone!(
        #[weak]
        state,
        async move {
            let ranges = uses.await;
            let Some(editor) = state.editor.upgrade() else {
                return;
            };
            let buffer = editor.buffer();
            // Moot once the cursor has moved on.
            if buffer.cursor_position() != offset || buffer.has_selection() {
                return;
            }
            buffer.remove_tag(&state.tag, &buffer.start_iter(), &buffer.end_iter());
            for range in ranges {
                let start = encoding.iter_at(&buffer, range.start);
                let end = encoding.iter_at(&buffer, range.end);
                buffer.apply_tag(&state.tag, &start, &end);
            }
        }
    ));
}

/// Colours what is behind uses as the configuration has it, or else as the
/// scheme's text, faintly.
fn color(state: &State) {
    let Some(editor) = state.editor.upgrade() else {
        return;
    };
    let dark = adw::StyleManager::default().is_dark();
    let set = config::color(config::get().theme.colors.symbol_uses.as_ref(), dark);
    let color = set.unwrap_or_else(|| {
        let text = (editor.buffer().style_scheme())
            .and_then(|scheme| scheme.style("text"))
            .and_then(|style| style.foreground())
            .and_then(|color| gdk::RGBA::parse(color.as_str()).ok())
            .unwrap_or(if dark {
                gdk::RGBA::WHITE
            } else {
                gdk::RGBA::BLACK
            });
        gdk::RGBA::new(text.red(), text.green(), text.blue(), STRENGTH)
    });
    state.tag.set_background_rgba(Some(&color));
}
