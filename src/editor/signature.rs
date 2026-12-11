//! Signature help: while a call is typed, a bubble over the cursor shows the
//! signature of what is called, the parameter being typed in bold. The
//! server's trigger characters, such as `(`, ask for it, and it follows the
//! typing until the server says the cursor left the call, Escape is pressed,
//! or the editor loses the focus.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, pango};
use lsp_types::{Documentation, ParameterLabel, SignatureHelp};

use crate::config;
use crate::editor::Editor;
use crate::lsp::Document;
use crate::ui::Latest;

struct State {
    editor: glib::WeakRef<Editor>,
    popover: gtk::Popover,
    label: gtk::Label,
    /// The latest request, which a later one makes moot.
    request: Latest,
    /// The character just typed, if one was, for the change it makes.
    typed: Cell<Option<char>>,
    /// Whether asking is due, once the server has heard of the change at
    /// hand, as typing both changes the text and moves the cursor.
    due: Cell<bool>,
}

/// Gives `editor` signature help, unless the configuration turns it off.
pub fn attach(editor: &Editor) {
    if !config::get().editor.signature_help {
        return;
    }
    let view = editor.view();
    let buffer = editor.buffer();
    let label = gtk::Label::builder()
        .use_markup(true)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .max_width_chars(80)
        .xalign(0.0)
        .margin_top(4)
        .margin_bottom(4)
        .margin_start(6)
        .margin_end(6)
        .build();
    // Centred over the cursor, as GTK centres popovers aligned to fill, and
    // the editor's, which unparents it in going, as the view would not.
    let popover = gtk::Popover::builder()
        .child(&label)
        .autohide(false)
        .has_arrow(false)
        .can_focus(false)
        .position(gtk::PositionType::Top)
        .build();
    popover.set_parent(editor);
    let state = Rc::new(State {
        editor: editor.downgrade(),
        popover,
        label,
        request: Latest::default(),
        typed: Cell::default(),
        due: Cell::default(),
    });
    // A character inserted at the cursor on its own is typed, unlike text
    // pasted, or reloaded, or a formatter's.
    buffer.connect_insert_text(glib::clone!(
        #[weak]
        state,
        move |buffer, at, text| {
            let mut chars = text.chars();
            let typed = chars.next().filter(|_| chars.next().is_none());
            let at_cursor = *at == buffer.iter_at_mark(&buffer.get_insert());
            state.typed.set(typed.filter(|_| at_cursor));
        }
    ));
    // Typing a trigger asks, as does any change or move while it shows. This
    // handler owns the state, the others holding it weakly.
    buffer.connect_changed(glib::clone!(
        #[strong]
        state,
        move |_| {
            let typed = state.typed.take();
            let showing = state.popover.is_visible();
            let editor = state.editor.upgrade();
            let Some(document) = editor.and_then(|editor| editor.serving(Document::helps_sign))
            else {
                return;
            };
            if typed.is_some_and(|c| document.is_signature_trigger(c, showing)) || showing {
                ask(&state);
            }
        }
    ));
    buffer.connect_mark_set(glib::clone!(
        #[weak]
        state,
        move |buffer, _, mark| {
            if *mark == buffer.get_insert() && state.popover.is_visible() {
                ask(&state);
            }
        }
    ));
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        state,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gdk::Key::Escape {
                hide(&state);
            }
            glib::Propagation::Proceed
        }
    ));
    view.add_controller(keys);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(glib::clone!(
        #[weak]
        state,
        move |_| hide(&state)
    ));
    view.add_controller(focus);
}

/// Asks for the signature at the cursor once idle, by when the document's
/// handler, connected later, has sent the server the change at hand. Shows
/// it, or hides the bubble if there is none.
fn ask(state: &Rc<State>) {
    if state.due.replace(true) {
        return;
    }
    let retrigger = state.popover.is_visible();
    let state = Rc::downgrade(state);
    glib::idle_add_local_once(move || {
        if let Some(state) = state.upgrade() {
            state.due.set(false);
            ask_now(&state, retrigger || state.popover.is_visible());
        }
    });
}

fn ask_now(state: &Rc<State>, retrigger: bool) {
    let Some(editor) = state.editor.upgrade() else {
        return;
    };
    let Some(document) = editor.serving(Document::helps_sign) else {
        return;
    };
    let help = document.signature_help(&editor.cursor(), retrigger);
    state.request.run(glib::clone!(
        #[weak]
        state,
        async move {
            match help.await.as_ref().and_then(markup) {
                Some(markup) => show(&state, &markup),
                None => hide(&state),
            }
        }
    ));
}

/// Shows `markup` over the cursor.
fn show(state: &State, markup: &str) {
    let Some(editor) = state.editor.upgrade() else {
        return;
    };
    let cursor = editor.cursor();
    state.label.set_markup(markup);
    state
        .popover
        .set_pointing_to(Some(&editor.area(&cursor, &cursor)));
    state.popover.popup();
}

fn hide(state: &State) {
    state.request.cancel();
    state.popover.popdown();
}

/// The active signature of `help` as Pango markup: in a monospace font, the
/// active parameter in bold, then what that parameter is, if the server
/// says, or none if there is no signature.
fn markup(help: &SignatureHelp) -> Option<String> {
    let index = help.active_signature.unwrap_or(0) as usize;
    let signature = help
        .signatures
        .get(index)
        .or_else(|| help.signatures.first())?;
    let label = &signature.label;
    let active = signature.active_parameter.or(help.active_parameter);
    let parameter = active.and_then(|active| signature.parameters.as_ref()?.get(active as usize));
    let span = parameter.and_then(|parameter| match &parameter.label {
        ParameterLabel::Simple(text) => {
            // After the name, which may contain the parameter's.
            let from = label.find('(').unwrap_or(0);
            let start = from + label[from..].find(text.as_str())?;
            Some((start, start + text.len()))
        }
        ParameterLabel::LabelOffsets([start, end]) => {
            Some((utf16_to_byte(label, *start)?, utf16_to_byte(label, *end)?))
        }
    });
    let escape = |text: &str| glib::markup_escape_text(text).to_string();
    let mut markup = match span {
        Some((start, end)) if start <= end => format!(
            "<tt>{}<b>{}</b>{}</tt>",
            escape(&label[..start]),
            escape(&label[start..end]),
            escape(&label[end..]),
        ),
        _ => format!("<tt>{}</tt>", escape(label)),
    };
    let documentation = (parameter.and_then(|parameter| parameter.documentation.as_ref()))
        .map(|documentation| match documentation {
            Documentation::String(text) => text.as_str(),
            Documentation::MarkupContent(content) => content.value.as_str(),
        })
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if let Some(documentation) = documentation {
        markup.push_str("\n<small>");
        markup.push_str(&escape(documentation));
        markup.push_str("</small>");
    }
    Some(markup)
}

/// The byte offset in `text` of the UTF-16 offset `offset`, as servers give
/// parameters' places in signatures.
fn utf16_to_byte(text: &str, offset: u32) -> Option<usize> {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        if units == offset as usize {
            return Some(index);
        }
        units += c.len_utf16();
    }
    (units == offset as usize).then_some(text.len())
}

#[cfg(test)]
mod tests {
    use lsp_types::{ParameterInformation, ParameterLabel, SignatureHelp, SignatureInformation};

    use super::{markup, utf16_to_byte};

    fn help(parameters: Vec<ParameterLabel>, active: u32) -> SignatureHelp {
        SignatureHelp {
            signatures: vec![SignatureInformation {
                label: "fn add(a: u8, b: u8) -> u8".to_owned(),
                documentation: None,
                parameters: Some(
                    (parameters.into_iter())
                        .map(|label| ParameterInformation {
                            label,
                            documentation: None,
                        })
                        .collect(),
                ),
                active_parameter: None,
            }],
            active_signature: Some(0),
            active_parameter: Some(active),
        }
    }

    #[test]
    fn the_active_parameter_is_bold() {
        let simple = help(
            vec![
                ParameterLabel::Simple("a: u8".to_owned()),
                ParameterLabel::Simple("b: u8".to_owned()),
            ],
            1,
        );
        assert_eq!(
            markup(&simple).unwrap(),
            "<tt>fn add(a: u8, <b>b: u8</b>) -&gt; u8</tt>"
        );
        let offsets = help(vec![ParameterLabel::LabelOffsets([7, 12])], 0);
        assert_eq!(
            markup(&offsets).unwrap(),
            "<tt>fn add(<b>a: u8</b>, b: u8) -&gt; u8</tt>"
        );
    }

    #[test]
    fn offsets_are_utf16() {
        assert_eq!(utf16_to_byte("é😀x", 1), Some(2));
        assert_eq!(utf16_to_byte("é😀x", 3), Some(6));
        assert_eq!(utf16_to_byte("é😀x", 4), Some(7));
        assert_eq!(utf16_to_byte("é😀x", 2), None);
    }
}
