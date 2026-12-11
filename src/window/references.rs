//! Finding references and implementations: a popover at the cursor listing
//! where what is there is used and defined, or implemented, by file and
//! line, with each line's text.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;

use adw::prelude::*;
use gtk::{gio, glib, pango};
use lsp_types::Location;

use crate::editor::{Editor, line_end};
use crate::lsp::{Document, Encoding};
use crate::ui::display_name;
use crate::window::Window;

/// How tall the list is at the most, in pixels, scrolling past that.
const HEIGHT: i32 = 400;

/// How many places the list shows at the most, as a list of many more would
/// take long to make.
const SHOWN: usize = 1000;

/// How many characters of a place's line show at the most.
const LINE_CHARS: usize = 200;

/// What a list is of, singular and plural.
type Noun = (&'static str, &'static str);

/// Asks the selected tab's server where what is at its cursor is used, then
/// lists the places there, or says there are none.
pub fn find(win: &Window) {
    let Some(editor) = win.current_editor() else {
        return;
    };
    let Some(document) = editor.serving(Document::finds_references) else {
        win.toast("No language server to find references with");
        return;
    };
    let request = document.references(&editor.cursor());
    let request = async move { request.await.unwrap_or_default() };
    show(
        win,
        &editor,
        request,
        document.encoding(),
        ("reference", "references"),
    );
}

/// Asks the selected tab's server where what is at its cursor, such as an
/// interface or one of its methods, is implemented, then lists the places
/// there, or says there are none.
pub fn find_implementations(win: &Window) {
    let Some(editor) = win.current_editor() else {
        return;
    };
    let Some(document) = editor.serving(Document::finds_implementations) else {
        win.toast("No language server to find implementations with");
        return;
    };
    let request = document.implementations(&editor.cursor());
    let noun = ("implementation", "implementations");
    show(win, &editor, request, document.encoding(), noun);
}

/// Lists the places that `request` finds, of what `noun` names, in a
/// popover at `editor`'s cursor, or says there are none.
fn show(
    win: &Window,
    editor: &Editor,
    request: impl Future<Output = Vec<Location>> + 'static,
    encoding: Encoding,
    noun: Noun,
) {
    let (win, editor) = (win.downgrade(), editor.downgrade());
    glib::spawn_future_local(async move {
        let mut found = request.await;
        let Some(window) = win.upgrade() else {
            return;
        };
        if found.is_empty() {
            window.toast(&format!("No {} found", noun.1));
            return;
        }
        found.sort_by(|a, b| (a.uri.as_str(), a.range.start).cmp(&(b.uri.as_str(), b.range.start)));
        let count = found.len();
        found.truncate(SHOWN);
        let lines = lines(&window, &found);
        drop(window);
        let lines = lines.await;
        let (Some(window), Some(editor)) = (win.upgrade(), editor.upgrade()) else {
            return;
        };
        // Moot once another tab is selected.
        if window.current_editor().as_ref() == Some(&editor) {
            list(&window, &editor, found, count, &lines, encoding, noun);
        }
    });
}

/// Shows `found`, of `count` places, of what `noun` names, with their lines'
/// text, from `lines`, in a popover at `editor`'s cursor.
fn list(
    win: &Window,
    editor: &Editor,
    found: Vec<Location>,
    count: usize,
    lines: &HashMap<(String, u32), String>,
    encoding: Encoding,
    (one, many): Noun,
) {
    let root = win.project();
    let rows = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Browse)
        .css_classes(["navigation-sidebar"])
        .build();
    for location in &found {
        let file = gio::File::for_uri(location.uri.as_str());
        let line = location.range.start.line;
        let place = root
            .as_ref()
            .and_then(|root| root.relative_path(&file))
            .map_or_else(
                || display_name(&file),
                |path| path.to_string_lossy().into_owned(),
            );
        let heading = gtk::Label::builder()
            .label(format!("{place}:{}", u64::from(line) + 1))
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::Start)
            .css_classes(["caption", "dim-label"])
            .build();
        let text =
            (lines.get(&(location.uri.as_str().to_owned(), line))).map_or("", |text| text.trim());
        // Cut short, as a long line, such as minified code's, takes long to
        // lay out.
        let text: String = text.chars().take(LINE_CHARS).collect();
        let text = gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(60)
            .css_classes(["monospace"])
            .build();
        let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
        column.append(&heading);
        column.append(&text);
        rows.append(&column);
    }
    let title = gtk::Label::builder()
        .label(match count {
            1 => format!("1 {one}"),
            _ if count > found.len() => {
                format!("{count} {many}, the first {} shown", found.len())
            }
            _ => format!("{count} {many}"),
        })
        .xalign(0.0)
        .margin_start(6)
        .margin_top(4)
        .css_classes(["heading"])
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.append(&title);
    content.append(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .max_content_height(HEIGHT)
            .child(&rows)
            .build(),
    );
    let popover = gtk::Popover::builder()
        .child(&content)
        .position(gtk::PositionType::Bottom)
        .build();
    let window = win.downgrade();
    rows.connect_row_activated(glib::clone!(
        #[weak]
        popover,
        move |_, row| {
            let Some(location) = usize::try_from(row.index()).ok().and_then(|i| found.get(i))
            else {
                return;
            };
            popover.popdown();
            let file = gio::File::for_uri(location.uri.as_str());
            let position = location.range.start;
            let window = window.clone();
            glib::spawn_future_local(async move {
                if let Some(editor) = Window::visit(&window, file).await {
                    editor.goto(position, encoding);
                }
            });
        }
    ));
    let cursor = editor.cursor();
    editor.pop_up(&popover, &cursor, &cursor);
    if let Some(row) = rows.row_at_index(0) {
        rows.select_row(Some(&row));
        row.grab_focus();
    }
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
