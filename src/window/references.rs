//! Finding references and implementations, which the find page lists, every
//! one, by file and line, with each line's text.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::gio;
use lsp_types::Location;

use crate::editor::line_end;
use crate::lsp::Document;
use crate::sidebar::search::Kind;
use crate::window::Window;

/// Lists in the find page every place where what is at the selected tab's
/// cursor is used, as its server finds them.
pub fn find(win: &Window) {
    list(win, Kind::References);
}

/// Lists in the find page every place where what is at the selected tab's
/// cursor, such as an interface or one of its methods, is implemented.
pub fn find_implementations(win: &Window) {
    list(win, Kind::Implementations);
}

/// Lists in the find page the places of `kind` of what is at the selected
/// tab's cursor, should a server of its file find them.
fn list(win: &Window, kind: Kind) {
    let Some(editor) = win.current_editor() else {
        return;
    };
    let (finds, many): (fn(&Document) -> bool, _) = match kind {
        Kind::References => (Document::finds_references, "references"),
        Kind::Implementations => (Document::finds_implementations, "implementations"),
    };
    if editor.serving(finds).is_none() {
        win.toast(&format!("No language server to find {many} with"));
        return;
    }
    win.imp().search.list_places(&editor, kind);
}

/// The text of the lines of `found`, by file URI and line number: from the
/// tabs of `win` for files open there, or else as on disk, read on another
/// thread.
pub fn lines(
    win: &Window,
    found: &[Location],
) -> impl Future<Output = HashMap<(String, u32), String>> + use<> {
    let open: HashMap<String, sourceview::Buffer> = (win.editors())
        .map(|editor| (editor.file().uri().to_string(), editor.buffer()))
        .collect();
    let mut lines = HashMap::new();
    // Files to read, by path, with their URI and the lines wanted of them.
    let mut unread: HashMap<PathBuf, (String, Vec<u32>)> = HashMap::new();
    for location in found {
        let uri = location.uri.as_str().to_owned();
        let number = location.range.start.line;
        // As GIO writes URIs, as the keys of `open` are.
        let file = gio::File::for_uri(&uri);
        if let Some(buffer) = open.get(file.uri().as_str()) {
            lines.insert((uri, number), line_of(buffer, number));
        } else if let Some(path) = file.path() {
            unread
                .entry(path)
                .or_insert_with(|| (uri, Vec::new()))
                .1
                .push(number);
        }
    }
    async move {
        let read = gio::spawn_blocking(move || {
            let mut lines = HashMap::new();
            for (path, (uri, numbers)) in unread {
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let text = String::from_utf8_lossy(&bytes);
                let all: Vec<&str> = text.lines().collect();
                for number in numbers {
                    if let Some(line) = all.get(number as usize) {
                        lines.insert((uri.clone(), number), (*line).to_owned());
                    }
                }
            }
            lines
        })
        .await
        .unwrap_or_default();
        lines.extend(read);
        lines
    }
}

/// The text of line `number`, from zero, of `buffer`, or nothing.
fn line_of(buffer: &sourceview::Buffer, number: u32) -> String {
    let start = i32::try_from(number)
        .ok()
        .and_then(|number| buffer.iter_at_line(number));
    start.map_or_else(String::new, |start| start.text(&line_end(&start)).into())
}
