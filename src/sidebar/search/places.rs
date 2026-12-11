//! The find page's list of places: every reference to what is at an
//! editor's cursor, or every implementation of it, as its language server
//! finds them, listed in place of matches until something else is typed into
//! the field, or Escape lets them go.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gio, glib};
use lsp_types::{Location, Range};
use sourceview::prelude::*;

use super::scan::Hit;
use super::{Search, show_error};
use crate::editor::Editor;
use crate::lsp::{Document, Encoding};
use crate::sidebar::listing;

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
    /// Its name, which the field shows.
    pub(super) name: String,
    kind: Kind,
    /// What the field had, to have again as the places go.
    text: glib::GString,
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
    /// cursor, every one its server finds, the field showing the name there.
    pub fn list_places(&self, editor: &Editor, kind: Kind) {
        let imp = self.imp();
        // What the field had before any places were listed.
        let text =
            (imp.places.take()).map_or_else(|| imp.entry.text(), |places| places.text.clone());
        self.reveal();
        let (start, end) = name_at(&editor.cursor());
        let name = start.text(&end).to_string();
        // Nothing to highlight in the text, as places are not matches.
        imp.settings.set_search_text(None);
        self.stop();
        show_error(&imp.entry, None);
        // Before the field shows the name, for it to be taken as such.
        imp.places.replace(Some(Places {
            editor: editor.downgrade(),
            mark: editor.buffer().create_mark(None, &start, true),
            name: name.clone(),
            kind,
            text,
        }));
        imp.naming.set(true);
        imp.entry.set_text(&name);
        imp.naming.set(false);
        imp.options.set_visible(false);
        imp.replacing.set_visible(false);
        self.relist_places();
    }

    /// Lets the places go, the page finding what the field had before them
    /// again, if `restore`, or else what it has now.
    pub(super) fn drop_places(&self, restore: bool) {
        let imp = self.imp();
        imp.lookup.cancel();
        imp.looking.set(false);
        let Some(places) = imp.places.take() else {
            return;
        };
        imp.options.set_visible(true);
        imp.replacing.set_visible(true);
        if restore {
            imp.entry.set_text(&places.text);
        }
        drop(places);
        if !self.update() {
            self.rescan();
        }
    }

    /// Lists the places anew, as the server finds them, with their lines'
    /// text: references with where what they refer to is defined and where
    /// the cursor was, should the server leave those out, as servers leave
    /// out a definition asked about there. Lets the places go, should their
    /// tab have closed.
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
                            let mut end = at;
                            end.forward_chars(
                                i32::try_from(places.name.chars().count()).unwrap_or(0),
                            );
                            (references(&document, &at, &end), document.encoding())
                        })
                    }
                }
            })
        };
        let (Some(lookup), Some(window)) = (lookup, self.window()) else {
            self.drop_places(true);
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

/// Where `document`'s server finds what is from `start` to `end` used, and
/// where it is defined, and that place itself, should the server leave those
/// out.
fn references(document: &Document, start: &gtk::TextIter, end: &gtk::TextIter) -> Finding {
    let (references, definitions) = (document.references(start), document.definitions(start));
    let encoding = document.encoding();
    let asked = Location {
        uri: document.uri().clone(),
        range: Range::new(encoding.position(start), encoding.position(end)),
    };
    Box::pin(async move {
        let (references, mut definitions) =
            futures_util::future::join(references, definitions).await;
        definitions.push(asked);
        with_definitions(references.unwrap_or_default(), definitions)
    })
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

/// The `references` and the `definitions` among them, but for those of the
/// definitions that are references already: where a reference starts in one,
/// should it span more than the name, as some servers have it.
fn with_definitions(mut references: Vec<Location>, definitions: Vec<Location>) -> Vec<Location> {
    let has = |definition: &Location, references: &[Location]| {
        references.iter().any(|reference| {
            let start = reference.range.start;
            reference.uri == definition.uri
                && definition.range.start <= start
                && start <= definition.range.end
        })
    };
    for definition in definitions {
        if !has(&definition, &references) {
            references.push(definition);
        }
    }
    references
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

#[cfg(test)]
mod tests {
    use lsp_types::{Location, Position, Range, Uri};

    use super::with_definitions;

    fn at(file: &str, (line, from): (u32, u32), (end_line, to): (u32, u32)) -> Location {
        Location {
            uri: format!("file:///{file}").parse::<Uri>().unwrap(),
            range: Range::new(Position::new(line, from), Position::new(end_line, to)),
        }
    }

    #[test]
    fn definitions_are_added_unless_listed() {
        let used = at("a.rs", (9, 4), (9, 7));
        // Listed already, by its name or within the whole of it.
        let named = at("a.rs", (1, 3), (1, 6));
        let whole = at("a.rs", (1, 0), (4, 1));
        assert_eq!(
            with_definitions(vec![used.clone(), named.clone()], vec![named.clone()]),
            [used.clone(), named.clone()]
        );
        assert_eq!(
            with_definitions(vec![used.clone(), named.clone()], vec![whole]),
            [used.clone(), named.clone()]
        );
        // Left out, as some servers leave it.
        let elsewhere = at("b.rs", (1, 3), (1, 6));
        assert_eq!(
            with_definitions(vec![used.clone()], vec![elsewhere.clone()]),
            [used, elsewhere]
        );
    }
}
