//! The find page's symbol mode: a symbol picked by clicking it in the
//! editor, whose references, or implementations, as its language server
//! finds them, the page lists in place of matches, and which Replace renames.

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

/// The names of what the page can list of a symbol: where it is used, and
/// where it is implemented, such as an interface or one of its methods.
pub(super) const REFERENCES: &str = "references";
pub(super) const IMPLEMENTATIONS: &str = "implementations";

/// The places a symbol's server finds, as it finds them.
type Finding = Pin<Box<dyn Future<Output = Vec<Location>>>>;

/// A symbol whose references the page lists in place of matches, picked by
/// clicking it in an editor.
pub(super) struct Symbol {
    pub(super) editor: glib::WeakRef<Editor>,
    /// Where it starts, which keeps to it as the text changes.
    pub(super) mark: gtk::TextMark,
    pub(super) name: String,
    /// What the find field had, and whether All was ticked, to have again as
    /// the symbol goes.
    pub(super) text: glib::GString,
    pub(super) all: bool,
}

impl Drop for Symbol {
    fn drop(&mut self) {
        if let Some(buffer) = self.mark.buffer() {
            buffer.delete_mark(&self.mark);
        }
    }
}

impl Search {
    /// Whether a symbol is picked, whose references are listed.
    pub(super) fn has_symbol(&self) -> bool {
        self.imp().symbol.borrow().is_some()
    }

    /// Starts picking a symbol, as the button is pressed, or lets the symbol
    /// go, or stops picking one, as it is let go.
    pub(super) fn toggle_picking(&self) {
        let imp = self.imp();
        if imp.pick.is_active() {
            imp.note.set("Click a symbol in the editor");
            self.set_picking(true);
        } else {
            self.drop_symbol();
        }
    }

    /// Has a click in the editor pick the symbol there, or not, the pointer
    /// showing which.
    pub(super) fn set_picking(&self, picking: bool) {
        let imp = self.imp();
        imp.picking.set(picking);
        if let Some(target) = &*imp.target.borrow() {
            show_picking(target.editor.view().upcast_ref(), picking);
        }
        self.refresh();
    }

    /// Shows the page with the symbol at `editor`'s cursor picked, as if
    /// clicked, should its server say there is one there.
    pub fn find_symbol(&self, editor: &Editor) {
        let imp = self.imp();
        // Another symbol, if one is picked, goes first.
        imp.pick.set_active(false);
        self.reveal();
        imp.pick.set_active(true);
        self.pick(editor, &editor.cursor());
    }

    /// Picks the symbol at `iter`, clicked in `editor`, as its server says
    /// what it is and where it starts, or says that there is none there.
    pub(super) fn pick(&self, editor: &Editor, iter: &gtk::TextIter) {
        let imp = self.imp();
        let Some(document) = editor.serving(Document::finds_symbols) else {
            imp.note.set("No language server for this file");
            self.refresh();
            return;
        };
        let prepare = document.prepare_rename(iter);
        let encoding = document.encoding();
        let (search, editor) = (self.downgrade(), editor.downgrade());
        imp.looking.set(true);
        self.refresh();
        imp.lookup.run(async move {
            let picked = prepare.await;
            let (Some(search), Some(editor)) = (search.upgrade(), editor.upgrade()) else {
                return;
            };
            let imp = search.imp();
            imp.looking.set(false);
            if let Some((range, name)) = picked {
                let start = encoding.iter_at(&editor.buffer(), range.start);
                search.take_symbol(&editor, &start, name);
            } else {
                imp.note.set("No symbol there to find: click another");
                search.refresh();
            }
        });
    }

    /// Lists the references of the symbol `name`, starting at `start` in
    /// `editor`, in place of matches, or its implementations, where its
    /// server finds them, should they be picked instead. All is ticked, as
    /// Replace renames it everywhere, and the field shows it, for what is
    /// found, until it goes.
    pub(super) fn take_symbol(&self, editor: &Editor, start: &gtk::TextIter, name: String) {
        let imp = self.imp();
        self.set_picking(false);
        // References first, as before a symbol is picked, so as to list
        // nothing yet.
        imp.kinds.set_active_name(Some(REFERENCES));
        if let Some(implementations) = imp.kinds.toggle_by_name(IMPLEMENTATIONS) {
            implementations.set_enabled(editor.serving(Document::finds_implementations).is_some());
        }
        let (text, all) = (imp.entry.text(), imp.all.is_active());
        // Nothing to highlight in the text, as references are not matches.
        imp.settings.set_search_text(None);
        self.stop();
        show_error(&imp.entry, None);
        imp.entry.set_text(&name);
        imp.symbol.replace(Some(Symbol {
            editor: editor.downgrade(),
            mark: editor.buffer().create_mark(None, start, true),
            name,
            text,
            all,
        }));
        imp.entry.set_sensitive(false);
        imp.options.set_visible(false);
        imp.kinds.set_visible(true);
        imp.all.set_active(true);
        imp.all.set_sensitive(false);
        self.list_symbol();
        // To type its new name.
        imp.replacement.grab_focus();
        imp.replacement.select_region(0, -1);
    }

    /// Lets the symbol go, finding what the field had again, and stops
    /// picking one.
    pub(super) fn drop_symbol(&self) {
        let imp = self.imp();
        imp.lookup.cancel();
        imp.looking.set(false);
        self.set_picking(false);
        let Some(symbol) = imp.symbol.take() else {
            return;
        };
        imp.entry.set_sensitive(true);
        imp.kinds.set_visible(false);
        imp.options.set_visible(true);
        imp.all.set_active(symbol.all);
        imp.entry.set_text(&symbol.text);
        drop(symbol);
        if !self.update() {
            self.rescan();
        }
    }

    /// Lists the symbol's references, as its server finds them, and where it
    /// is defined and where it was picked, should the server leave those out
    /// of them, as servers leave out a definition picked there, or else its
    /// implementations, as the page says, with their lines' text, or lets it
    /// go, should its tab have closed.
    pub(super) fn list_symbol(&self) {
        let imp = self.imp();
        let implementations = imp.kinds.active_name().as_deref() == Some(IMPLEMENTATIONS);
        let lookup = {
            let symbol = imp.symbol.borrow();
            let Some(symbol) = symbol.as_ref() else {
                return;
            };
            symbol.editor.upgrade().map(|editor| {
                if implementations {
                    return (editor.serving(Document::finds_implementations)).map(|document| {
                        let at = editor.buffer().iter_at_mark(&symbol.mark);
                        let request: Finding = Box::pin(document.implementations(&at));
                        (request, document.encoding())
                    });
                }
                (editor.serving(Document::finds_symbols)).map(|document| {
                    let at = editor.buffer().iter_at_mark(&symbol.mark);
                    let (references, definitions) =
                        (document.references(&at), document.definitions(&at));
                    // Where it was picked, which is where it is defined
                    // should servers find no definition, as there.
                    let mut end = at;
                    end.forward_chars(i32::try_from(symbol.name.chars().count()).unwrap_or(0));
                    let encoding = document.encoding();
                    let picked = Location {
                        uri: document.uri().clone(),
                        range: Range::new(encoding.position(&at), encoding.position(&end)),
                    };
                    let request: Finding = Box::pin(async move {
                        let (references, mut definitions) =
                            futures_util::future::join(references, definitions).await;
                        definitions.push(picked);
                        with_definitions(references.unwrap_or_default(), definitions)
                    });
                    (request, document.encoding())
                })
            })
        };
        let (Some(lookup), Some(window)) = (lookup, self.window()) else {
            imp.pick.set_active(false);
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
            let rows = reference_rows(found, &lines, encoding);
            search.splice(0, search.results().n_items(), &rows);
        });
    }

    /// Renames the symbol to what Replace says, everywhere, as its server
    /// does, then lists its references anew.
    pub(super) fn rename_symbol(&self) {
        let imp = self.imp();
        let name = imp.replacement.text().trim().to_owned();
        let picked = (imp.symbol.borrow().as_ref()).and_then(|symbol| {
            Some((
                symbol.editor.upgrade()?,
                symbol.mark.clone(),
                symbol.name.clone(),
            ))
        });
        let Some((editor, mark, old)) = picked else {
            return;
        };
        if name.is_empty() || name == old || imp.renaming.get() {
            return;
        }
        let renaming =
            crate::window::rename::rename_at(&editor, &editor.buffer().iter_at_mark(&mark), &name);
        imp.renaming.set(true);
        self.refresh();
        let search = self.downgrade();
        // Not cut short, as stopping halfway would rename it only in some
        // files.
        glib::spawn_future_local(async move {
            let renamed = renaming.await;
            let Some(search) = search.upgrade() else {
                return;
            };
            let imp = search.imp();
            imp.renaming.set(false);
            // Unless it has since gone.
            let still = if let Some(symbol) =
                (imp.symbol.borrow_mut().as_mut()).filter(|symbol| symbol.mark == mark)
            {
                if renamed {
                    symbol.name.clone_from(&name);
                }
                true
            } else {
                false
            };
            if !still {
                search.refresh();
                return;
            }
            if renamed {
                imp.entry.set_text(&name);
            }
            search.list_symbol();
        });
    }

    /// Shows how the search for the symbol `name`'s references, or
    /// implementations, stands: how many there are, which is selected, and
    /// whether Replace can rename it.
    pub(super) fn refresh_symbol(&self, name: &str) {
        let imp = self.imp();
        let (found, files) = imp.counts.get();
        let (one, many) = if imp.kinds.active_name().as_deref() == Some(IMPLEMENTATIONS) {
            ("implementation", "implementations")
        } else {
            ("reference", "references")
        };
        let new = imp.replacement.text();
        let new = new.trim();
        show_error(&imp.replacement, None);
        let busy = imp.looking.get() || imp.renaming.get();
        // A symbol with no references found, not even where it was picked,
        // has no server to rename it, while one may have no implementations.
        let renames = found > 0 || one == "implementation";
        imp.replace
            .set_sensitive(!busy && renames && !new.is_empty() && new != name);
        let label = match (found, files) {
            _ if imp.renaming.get() => "Renaming…".to_owned(),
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

/// The rows listing the references `found`, their positions in `encoding`,
/// with their lines' text from `lines`: under each file's own, in the order
/// of the files' paths, and in each, in the order they come in it.
fn reference_rows(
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

/// Shows the pointer over `view` as a crosshair, while `picking`, or else
/// as the text's, unless the view has it otherwise, as while typing.
pub(super) fn show_picking(view: &gtk::Widget, picking: bool) {
    let shown = view.cursor().and_then(|cursor| cursor.name());
    let crosshair = shown.as_deref() == Some("crosshair");
    if picking && !crosshair {
        view.set_cursor_from_name(Some("crosshair"));
    } else if !picking && crosshair {
        view.set_cursor_from_name(Some("text"));
    }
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
