//! The find page's list of places: every reference to what is at an
//! editor's cursor, or every implementation of it, as its language server
//! finds them, listed in place of matches, under its name and where it was,
//! in place of the fields, until closed, or Escape lets them go.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gio, glib};
use lsp_types::Location;
use sourceview::prelude::*;

use super::Search;
use super::scan::Hit;
use crate::editor::Editor;
use crate::lsp::{Document, Encoding};
use crate::sidebar::listing;
use crate::ui::display_name;

/// What places the page lists.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Where what is at the cursor is used, and defined.
    References,
    /// Where what is at the cursor, such as an interface or one of its
    /// methods, is implemented.
    Implementations,
}

impl Kind {
    /// What one of them is called, and many.
    fn nouns(self) -> (&'static str, &'static str) {
        match self {
            Self::References => ("reference", "references"),
            Self::Implementations => ("implementation", "implementations"),
        }
    }
}

/// The places a server finds, as it finds them.
type Finding = Pin<Box<dyn Future<Output = Vec<Location>>>>;

/// What the page lists the places of, in place of matches.
pub(super) struct Places {
    editor: glib::WeakRef<Editor>,
    /// Where it starts, which keeps to it as the text changes.
    mark: gtk::TextMark,
    kind: Kind,
}

impl Drop for Places {
    fn drop(&mut self) {
        if let Some(buffer) = self.mark.buffer() {
            buffer.delete_mark(&self.mark);
        }
    }
}

impl Search {
    /// Whether the page lists places, rather than matches.
    pub(super) fn has_places(&self) -> bool {
        self.imp().places.borrow().is_some()
    }

    /// Shows the page listing the places of `kind` of what is at `editor`'s
    /// cursor, every one its server finds, under the name there and where it
    /// is, in place of the fields.
    pub fn list_places(&self, editor: &Editor, kind: Kind) {
        let imp = self.imp();
        self.reveal();
        let (start, end) = name_at(&editor.cursor());
        let file = editor.file();
        let path = (imp.root.borrow().as_ref())
            .and_then(|root| root.relative_path(&file))
            .map_or_else(
                || display_name(&file),
                |path| path.to_string_lossy().into_owned(),
            );
        imp.subject.set_label(&start.text(&end));
        imp.whence.set_label(&format!(
            "{path}:{}:{}",
            start.line() + 1,
            start.line_offset() + 1
        ));
        // Nothing to highlight in the text, as places are not matches.
        imp.settings.set_search_text(None);
        self.stop();
        imp.places.replace(Some(Places {
            editor: editor.downgrade(),
            mark: editor.buffer().create_mark(None, &start, true),
            kind,
        }));
        imp.heading.set_visible(true);
        for fields in [
            imp.entry.upcast_ref::<gtk::Widget>(),
            imp.options.upcast_ref(),
            imp.replacing.upcast_ref(),
        ] {
            fields.set_visible(false);
        }
        self.relist_places();
    }

    /// Lets the places go, the page finding what its field has again.
    pub(super) fn drop_places(&self) {
        let imp = self.imp();
        imp.lookup.cancel();
        imp.looking.set(false);
        if imp.places.take().is_none() {
            return;
        }
        imp.heading.set_visible(false);
        for fields in [
            imp.entry.upcast_ref::<gtk::Widget>(),
            imp.options.upcast_ref(),
            imp.replacing.upcast_ref(),
        ] {
            fields.set_visible(true);
        }
        if !self.update() {
            self.rescan();
        }
    }

    /// Lists the places anew, as the server finds them, with their lines'
    /// text: references but for the declaration. Lets the places go, should
    /// their tab have closed.
    pub(super) fn relist_places(&self) {
        let imp = self.imp();
        let lookup = {
            let places = imp.places.borrow();
            let Some(places) = places.as_ref() else {
                return;
            };
            (places.editor.upgrade()).map(|editor| {
                let at = editor.buffer().iter_at_mark(&places.mark);
                match places.kind {
                    Kind::Implementations => {
                        (editor.serving(Document::finds_implementations)).map(|document| {
                            let request: Finding = Box::pin(document.implementations(&at));
                            (request, document.encoding())
                        })
                    }
                    Kind::References => {
                        (editor.serving(Document::finds_references)).map(|document| {
                            let references = document.references(&at);
                            let request: Finding =
                                Box::pin(async move { references.await.unwrap_or_default() });
                            (request, document.encoding())
                        })
                    }
                }
            })
        };
        let (Some(lookup), Some(window)) = (lookup, self.window()) else {
            self.drop_places();
            return;
        };
        let Some((request, encoding)) = lookup else {
            imp.lookup.cancel();
            imp.looking.set(false);
            self.splice(0, self.results().n_items(), &[]);
            return;
        };
        imp.looking.set(true);
        self.refresh();
        let (search, window) = (self.downgrade(), window.downgrade());
        imp.lookup.run(async move {
            let found = request.await;
            let Some(lines) = window
                .upgrade()
                .map(|window| crate::window::references::lines(&window, &found))
            else {
                return;
            };
            let lines = lines.await;
            let Some(search) = search.upgrade() else {
                return;
            };
            search.imp().looking.set(false);
            let rows = place_rows(found, &lines, encoding);
            search.splice(0, search.results().n_items(), &rows);
        });
    }

    /// Shows how the search for the places stands: how many there are, and
    /// which is selected.
    pub(super) fn refresh_places(&self) {
        let imp = self.imp();
        let Some(kind) = (imp.places.borrow().as_ref()).map(|places| places.kind) else {
            return;
        };
        let (one, many) = kind.nouns();
        let (found, files) = imp.counts.get();
        let label = match (found, files) {
            _ if imp.looking.get() => format!("Finding {many}…"),
            (0, _) => format!("No {many}"),
            _ => match self.selected() {
                Some(selected) => format!("{selected} of {found}"),
                None if found == 1 => format!("1 {one}"),
                None if files > 1 => format!("{found} {many} in {files} files"),
                None => format!("{found} {many}"),
            },
        };
        imp.status.set_label(&label);
    }
}

/// The name around `iter`, or just before it, as at the end of one: its
/// letters, digits and underscores, or else nothing, where `iter` is.
fn name_at(iter: &gtk::TextIter) -> (gtk::TextIter, gtk::TextIter) {
    let named = |c: char| c.is_alphanumeric() || c == '_';
    let (mut start, mut end) = (*iter, *iter);
    while !start.starts_line() && start.backward_char() {
        if !named(start.char()) {
            start.forward_char();
            break;
        }
    }
    while !end.ends_line() && named(end.char()) {
        end.forward_char();
    }
    (start, end)
}

/// The rows listing the places `found`, their positions in `encoding`, with
/// their lines' text from `lines`: under each file's own, in the order of
/// the files' paths, and in each, in the order they come in it.
fn place_rows(
    found: Vec<Location>,
    lines: &HashMap<(String, u32), String>,
    encoding: Encoding,
) -> Vec<glib::BoxedAnyObject> {
    let mut files: BTreeMap<(Option<PathBuf>, String), Vec<Hit>> = BTreeMap::new();
    for location in found {
        let (start, end) = (location.range.start, location.range.end);
        let uri = location.uri.as_str().to_owned();
        let line = (lines.get(&(uri.clone(), start.line))).map_or("", String::as_str);
        let from = encoding.byte_index(line, start.character);
        let to = if end.line == start.line {
            encoding.byte_index(line, end.character)
        } else {
            line.len()
        };
        let path = gio::File::for_uri(&uri).path();
        (files.entry((path, uri)).or_default()).push(Hit::on_line(start.line, line, from, to));
    }
    (files.into_iter())
        .flat_map(|((_, uri), mut hits)| {
            hits.sort_by_key(|hit| (hit.start, hit.end));
            hits.dedup();
            listing::rows(&gio::File::for_uri(&uri), hits)
        })
        .collect()
}
