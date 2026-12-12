//! Going to a line, or a line and column, as `12` or `12:5`, in the selected
//! tab, from a popover under the header bar's title.

use adw::prelude::*;
use gtk::glib;

use crate::editor::iter_at;
use crate::ui::{pop_up, prompt};
use crate::window::Window;

/// Asks which line of the selected tab's file to go to, then goes there.
pub fn go_to_line(win: &Window, title: &impl IsA<gtk::Widget>) {
    let Some(editor) = win.current_editor() else {
        return;
    };
    let buffer = editor.buffer();
    let lines = buffer.line_count();
    let entry = gtk::Entry::builder()
        .placeholder_text(format!("Line, 1 to {lines}, or line:column"))
        .width_chars(28)
        .input_purpose(gtk::InputPurpose::Digits)
        .build();
    let (popover, _, button) = prompt(&entry, "_Go");
    // The text takes the focus back, which would otherwise go to the header
    // bar the popover is in.
    popover.connect_closed(glib::clone!(
        #[weak]
        editor,
        move |_| {
            editor.grab_focus();
        }
    ));
    entry.connect_changed(glib::clone!(
        #[weak]
        button,
        move |entry| {
            let place = place(&entry.text());
            button.set_sensitive(place.is_some());
            if place.is_some() || entry.text().is_empty() {
                entry.remove_css_class("error");
            } else {
                entry.add_css_class("error");
            }
        }
    ));
    button.connect_clicked(glib::clone!(
        #[weak]
        entry,
        #[weak]
        popover,
        move |_| {
            let Some((line, column)) = place(&entry.text()) else {
                return;
            };
            popover.popdown();
            // Clamped to the last line, and to the line's end.
            let iter = iter_at(&buffer, line.min(lines) - 1, column - 1);
            if let Some(win) = editor
                .ancestor(Window::static_type())
                .and_downcast::<Window>()
            {
                super::history::leave(&win);
            }
            editor.reveal(&iter, &iter);
            editor.grab_focus();
        }
    ));
    pop_up(&popover, title);
    entry.grab_focus();
}

/// The line and column, from one, that `text` names, as `12` or `12:5`, if
/// it names one.
fn place(text: &str) -> Option<(i32, i32)> {
    let (line, column) = match text.trim().split_once(':') {
        Some((line, column)) => (line, Some(column)),
        None => (text.trim(), None),
    };
    let positive = |text: &str| text.trim().parse::<i32>().ok().filter(|&n| n > 0);
    let line = positive(line)?;
    let column = match column {
        Some(column) => positive(column)?,
        None => 1,
    };
    Some((line, column))
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn places_are_lines_and_columns() {
        assert_eq!(place("12"), Some((12, 1)));
        assert_eq!(place(" 12:5 "), Some((12, 5)));
        assert_eq!(place("0"), None);
        assert_eq!(place("12:"), None);
        assert_eq!(place("x"), None);
        assert_eq!(place(""), None);
    }
}
