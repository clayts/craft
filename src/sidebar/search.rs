//! Finding and replacing: a page of the sidebar that lists, and highlights,
//! the matches of what is typed into it, in the selected tab or, with Whole
//! Project on, in every file of the project but those git ignores, and
//! replaces them, one or all. Or, for a symbol picked by clicking it in the
//! editor, it lists the symbol's references, or its implementations, and
//! renames it.

pub mod scan;
mod symbol;

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use futures_util::StreamExt;
use gtk::{gdk, gio, glib, pango};
use sourceview::prelude::*;

use crate::editor::{Editor, iter_at, iter_at_point};
use crate::sidebar::listing::{self, list_item};
use crate::ui::calls;
use crate::window::Window;
use scan::{Found, Hit, Query};
use symbol::show_picking;

/// The style class of an editor being searched, whose selection `style.css`
/// shows as if the editor had the focus, for the selected match to stand out
/// while the page has it.
const SEARCHED: &str = "searched";

/// How long the selected tab's matches wait to be listed anew after an edit,
/// for typing to go on.
const SETTLE: Duration = Duration::from_millis(150);

mod imp {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::path::PathBuf;

    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use super::Target;
    use super::symbol::Symbol;
    use crate::editor::Editor;
    use crate::ui::{Latest, Timer};

    #[derive(Default)]
    pub struct Search {
        pub(super) root: RefCell<Option<gio::File>>,
        pub(super) entry: gtk::SearchEntry,
        /// Picks a symbol, whose references are listed in place of matches.
        pub(super) pick: gtk::ToggleButton,
        pub(super) replacement: gtk::Entry,
        pub(super) replace: gtk::Button,
        /// Whether Replace replaces every match, rather than the selected.
        pub(super) all: gtk::CheckButton,
        /// How to find: the options, and Whole Project.
        pub(super) options: gtk::Box,
        /// What to list of a symbol, in place of the options while one is
        /// picked: its references or its implementations.
        pub(super) kinds: adw::ToggleGroup,
        /// Whether to search every file of the project, rather than the
        /// selected tab's.
        pub(super) whole: gtk::ToggleButton,
        /// How many matches there are, and in how many files, or which is
        /// selected.
        pub(super) status: gtk::Label,
        /// What to find and how.
        pub(super) settings: sourceview::SearchSettings,
        /// The selected tab's editor.
        pub(super) editor: RefCell<Option<Editor>>,
        /// The search in it, while the page shows.
        pub(super) target: RefCell<Option<Target>>,
        /// The files with matches, each followed by its matches.
        pub(super) results: OnceCell<gio::ListStore>,
        /// How many matches and files are listed.
        pub(super) counts: Cell<(usize, usize)>,
        /// The project's files, in the order of their paths, once the last
        /// search of the project has gone through them all.
        pub(super) files: RefCell<Vec<PathBuf>>,
        /// The search of the project under way, to cancel.
        pub(super) scan: RefCell<Option<glib::JoinHandle<()>>>,
        /// The wait to list the selected tab's matches anew after an edit.
        pub(super) settling: Timer,
        /// Whether a click in the editor picks the symbol there.
        pub(super) picking: Cell<bool>,
        /// What the page says while picking.
        pub(super) note: Cell<&'static str>,
        /// The symbol whose references are listed, once one is picked.
        pub(super) symbol: RefCell<Option<Symbol>>,
        /// Looks up the symbol clicked, or the symbol's references.
        pub(super) lookup: Latest,
        /// Whether that is under way.
        pub(super) looking: Cell<bool>,
        /// Whether the symbol is being renamed.
        pub(super) renaming: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Search {
        const NAME: &'static str = "CraftSearch";
        type Type = super::Search;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for Search {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_up();
        }

        fn dispose(&self) {
            self.obj().stop();
            self.target.take();
        }
    }

    impl WidgetImpl for Search {
        // Edits go unheeded while the page is hidden, so the matches of
        // every tab are listed anew as it shows.
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            obj.retarget();
            obj.relist_tabs();
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.settling.stop();
            self.obj().retarget();
        }
    }

    impl BinImpl for Search {}
}

glib::wrapper! {
    pub struct Search(ObjectSubclass<imp::Search>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Search {
    fn default() -> Self {
        glib::Object::new()
    }
}

/// The search in the selected tab's editor, while the page shows.
struct Target {
    editor: Editor,
    context: sourceview::SearchContext,
    /// Keep the status up to date as the selection moves or goes, and the
    /// list as the text changes.
    handlers: Vec<glib::SignalHandlerId>,
    /// Pick the symbol clicked, while picking, the pointer showing that it
    /// would.
    controllers: Vec<gtk::EventController>,
}

impl Target {
    fn new(search: &Search, editor: Editor) -> Self {
        let view = editor.view();
        view.add_css_class(SEARCHED);
        let buffer = editor.buffer();
        let context = sourceview::SearchContext::new(&buffer, Some(&search.imp().settings));
        let handlers = vec![
            buffer.connect_cursor_position_notify(calls(search, Search::refresh)),
            // As when another text takes the selection, leaving the cursor.
            buffer.connect_has_selection_notify(calls(search, Search::refresh)),
            buffer.connect_changed(calls(search, Search::relist_soon)),
        ];
        // Before the view's own, which would move the cursor.
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_PRIMARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        click.connect_pressed(glib::clone!(
            #[weak]
            search,
            #[weak]
            editor,
            move |click, _, x, y| {
                if !search.imp().picking.get() {
                    return;
                }
                click.set_state(gtk::EventSequenceState::Claimed);
                if let Some(iter) = iter_at_point(&editor.view(), x, y) {
                    search.pick(&editor, &iter);
                }
            }
        ));
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(
            #[weak]
            search,
            move |motion, _, _| {
                if let Some(view) = motion.widget() {
                    show_picking(&view, search.imp().picking.get());
                }
            }
        ));
        let controllers: Vec<gtk::EventController> = vec![click.upcast(), motion.upcast()];
        for controller in &controllers {
            view.add_controller(controller.clone());
        }
        Self {
            editor,
            context,
            handlers,
            controllers,
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let buffer = self.editor.buffer();
        for handler in self.handlers.drain(..) {
            buffer.disconnect(handler);
        }
        let view = self.editor.view();
        for controller in self.controllers.drain(..) {
            view.remove_controller(&controller);
        }
        show_picking(view.upcast_ref(), false);
        view.remove_css_class(SEARCHED);
    }
}

/// A row of the results: a file, and how many matches it has, or a match.
type Row = listing::Row<Hit>;

impl Search {
    /// Searches every file under `root` too, with Whole Project on.
    pub fn set_root(&self, root: &gio::File) {
        self.imp().root.replace(Some(root.clone()));
        self.imp().whole.set_sensitive(true);
        self.rescan();
    }

    /// Searches in `editor`, the selected tab's, if any.
    pub fn set_editor(&self, editor: Option<Editor>) {
        let imp = self.imp();
        // Picking needs an editor to click in, as a symbol does to be in.
        if editor.is_none() {
            imp.pick.set_active(false);
        }
        imp.pick.set_sensitive(editor.is_some());
        imp.editor.replace(editor);
        self.retarget();
        // The page lists the matches anew as it shows.
        if self.is_mapped() && !imp.whole.is_active() && !self.has_symbol() {
            self.relist();
        }
    }

    /// Shows the page to find, and if `replacing` to replace, in the whole
    /// project if `whole`, or else in the selected tab, what is selected
    /// there, if on one line and not a match already, or else what the page
    /// had. Its field takes the focus with its text selected, to type over.
    pub fn open(&self, whole: bool, replacing: bool) {
        let imp = self.imp();
        // Finding text, rather than a symbol.
        imp.pick.set_active(false);
        self.reveal();
        self.freshen();
        let editor = imp.editor.borrow().clone();
        let selected = editor.and_then(|editor| {
            let (start, end) = editor.buffer().selection_bounds()?;
            (start.line() == end.line() && self.selected().is_none()).then(|| start.text(&end))
        });
        imp.whole.set_active(whole && imp.root.borrow().is_some());
        if let Some(text) = selected {
            imp.entry.set_text(&if imp.settings.is_regex_enabled() {
                glib::Regex::escape_string(&text)
            } else {
                text
            });
        }
        let field: &gtk::Editable = if replacing && !imp.entry.text().is_empty() {
            imp.replacement.upcast_ref()
        } else {
            imp.entry.upcast_ref()
        };
        field.grab_focus();
        field.select_region(0, -1);
        self.update();
    }

    /// Selects the next match listed after the selection, wrapping around,
    /// showing the page if need be, or asking what to find if nothing is
    /// given yet.
    pub fn find_next(&self) {
        self.find(true);
    }

    /// As [`Self::find_next`], but the previous match before the selection.
    pub fn find_previous(&self) {
        self.find(false);
    }

    /// Gives the find field the focus, its text selected to type over.
    pub fn focus_entry(&self) {
        let entry = &self.imp().entry;
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    /// Lays the page out and connects it up.
    fn set_up(&self) {
        let imp = self.imp();
        let entry = &imp.entry;
        entry.set_placeholder_text(Some("Find"));
        entry.set_hexpand(true);
        entry.connect_search_changed(calls(self, Self::search_changed));
        entry.connect_activate(calls(self, Self::find_next));
        entry.connect_next_match(calls(self, Self::find_next));
        entry.connect_previous_match(calls(self, Self::find_previous));
        entry.connect_stop_search(calls(self, Self::close));
        entry.add_controller(shortcut(self, "<Shift>Return", Self::find_previous));
        let rescan = calls(self, Self::rescan);
        imp.settings
            .connect_notify_local(None, move |settings, _| rescan(settings));

        let pick = &imp.pick;
        pick.set_icon_name("find-location-symbolic");
        pick.set_tooltip_text(Some("Find Symbol"));
        pick.set_sensitive(false);
        pick.connect_toggled(calls(self, Self::toggle_picking));
        let find = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        find.append(entry);
        find.append(pick);

        let replacement = &imp.replacement;
        replacement.set_placeholder_text(Some("Replace"));
        replacement.connect_activate(calls(self, Self::replace));
        replacement.connect_changed(calls(self, Self::refresh));
        // A button to clear it, while there is anything to clear, as the find
        // field has.
        replacement.connect_changed(|replacement| {
            let icon = (!replacement.text().is_empty()).then_some("edit-clear-symbolic");
            replacement.set_secondary_icon_name(icon);
            replacement.set_secondary_icon_tooltip_text(icon.and(Some("Clear")));
        });
        replacement.connect_icon_release(|replacement, _| replacement.set_text(""));
        imp.replace.set_label("_Replace");
        imp.replace.set_use_underline(true);
        imp.replace.set_hexpand(true);
        imp.replace.connect_clicked(calls(self, Self::replace));
        imp.all.set_label(Some("_All"));
        imp.all.set_use_underline(true);
        imp.all.set_tooltip_text(Some("Replace Every Match"));
        imp.all.connect_toggled(calls(self, Self::refresh));
        let replaces = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        replaces.append(&imp.replace);
        replaces.append(&imp.all);

        imp.whole.set_icon_name("folder-symbolic");
        imp.whole.set_tooltip_text(Some("Whole Project"));
        imp.whole.add_css_class("flat");
        imp.whole.set_focus_on_click(false);
        imp.whole.set_sensitive(false);
        imp.whole.connect_active_notify(calls(self, Self::rescan));
        // Spread evenly across the page.
        let options = &imp.options;
        let buttons = options_for(&imp.settings).into_iter();
        for (index, option) in buttons.chain([imp.whole.clone()]).enumerate() {
            if index > 0 {
                options.append(&gtk::Box::builder().hexpand(true).build());
            }
            options.append(&option);
        }
        let kinds = &imp.kinds;
        kinds.set_hexpand(true);
        kinds.set_visible(false);
        for (name, label) in [
            (symbol::REFERENCES, "References"),
            (symbol::IMPLEMENTATIONS, "Implementations"),
        ] {
            kinds.add(adw::Toggle::builder().name(name).label(label).build());
        }
        kinds.set_active_name(Some(symbol::REFERENCES));
        kinds.connect_active_name_notify(calls(self, Self::list_symbol));
        // In a line of its own, lined up with the matches, which it counts.
        imp.status.set_xalign(0.0);
        imp.status.set_margin_start(8);
        imp.status.set_ellipsize(pango::EllipsizeMode::End);
        for class in ["caption", "dim-label", "numeric"] {
            imp.status.add_css_class(class);
        }

        let fields = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_start(6)
            .margin_end(6)
            .margin_bottom(6)
            .build();
        fields.append(&find);
        fields.append(&imp.replacement);
        fields.append(&replaces);
        fields.append(options);
        fields.append(kinds);
        fields.append(&imp.status);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&fields);
        page.append(&self.results_view());
        self.set_child(Some(&page));
        // Escape leaves the page from anywhere in it, or first the symbol,
        // or picking one. In the editor, it is the editor's, to dismiss
        // completions and the like.
        self.add_controller(shortcut(self, "Escape", Self::close));
    }

    /// The list of matches, which shows a match on clicking it.
    fn results_view(&self) -> gtk::ScrolledWindow {
        let results = gio::ListStore::new::<glib::BoxedAnyObject>();
        self.imp()
            .results
            .set(results.clone())
            .unwrap_or_else(|_| unreachable!("the results are set once"));
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let line = gtk::Label::builder()
                .width_chars(4)
                .xalign(1.0)
                .css_classes(["dim-label", "numeric"])
                .build();
            let text = gtk::Label::builder()
                .hexpand(true)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            let count = gtk::Label::builder()
                .css_classes(["dim-label", "numeric"])
                .build();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&line);
            row.append(&text);
            row.append(&count);
            list_item(item).set_child(Some(&row));
        });
        factory.connect_bind(glib::clone!(
            #[weak(rename_to = search)]
            self,
            move |_, item| {
                let item = list_item(item);
                let label = |widget: Option<gtk::Widget>| -> gtk::Label {
                    widget.and_downcast().expect("rows hold labels")
                };
                let row = item.child().expect("rows are set up");
                let line = label(row.first_child());
                let text = label(line.next_sibling());
                let count = label(row.last_child());
                let object = item.item().and_downcast::<glib::BoxedAnyObject>();
                match &*object.expect("results hold rows").borrow::<Row>() {
                    Row::File {
                        file,
                        count: matches,
                    } => {
                        line.set_visible(false);
                        text.set_markup(&listing::heading(
                            search.imp().root.borrow().as_ref(),
                            file,
                        ));
                        count.set_label(&matches.to_string());
                        count.set_visible(true);
                    }
                    Row::Found { found: hit, .. } => {
                        line.set_label(&(hit.start.0 + 1).to_string());
                        line.set_visible(true);
                        text.set_markup(&hit.markup);
                        count.set_visible(false);
                    }
                }
            }
        ));
        let view = listing::view(&results, &factory);
        view.connect_activate(glib::clone!(
            #[weak(rename_to = search)]
            self,
            move |_, position| search.show(position, true)
        ));
        gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&view)
            .build()
    }

    /// Shows the page in the sidebar, and the sidebar if it is hidden.
    fn reveal(&self) {
        if let Some(window) = self.window() {
            window.show_search();
        }
    }

    /// Stops picking a symbol, or else leaves the page, giving the editor
    /// back the focus.
    fn close(&self) {
        let imp = self.imp();
        if imp.pick.is_active() {
            imp.pick.set_active(false);
            return;
        }
        let editor = imp.editor.borrow().clone();
        if self.focus_child().is_some()
            && let Some(editor) = editor
        {
            editor.grab_focus();
        }
        if let Some(window) = self.window() {
            window.close_search();
        }
    }

    /// Searches for what the entry has, if that is new, and says whether it
    /// was.
    fn update(&self) -> bool {
        let imp = self.imp();
        // The field shows the symbol, not what to find.
        if self.has_symbol() {
            return false;
        }
        let text = imp.entry.text();
        let new = imp.settings.search_text().unwrap_or_default() != text;
        if new {
            imp.settings.set_search_text(Some(&text));
        }
        new
    }

    /// Searches for what is typed into the entry. In the selected tab, the
    /// first match from the start of the selection on is selected, so that
    /// each letter typed narrows the match selected.
    fn search_changed(&self) {
        let imp = self.imp();
        if !self.update() {
            return;
        }
        let editor = imp.editor.borrow().clone();
        if !imp.whole.is_active()
            && let Some(editor) = editor
        {
            let (start, _) = editor.selection();
            if let Some(index) = self.neighbour(Some((editor.file(), position(&start))), true) {
                self.show(index, false);
            }
        }
    }

    /// Selects the next match listed after the selection, or if not
    /// `forward`, the previous one before it, as [`Self::find_next`] says.
    fn find(&self, forward: bool) {
        let imp = self.imp();
        if imp.entry.text().is_empty() {
            self.open(imp.whole.is_active(), false);
            return;
        }
        self.reveal();
        self.freshen();
        self.update();
        let editor = imp.editor.borrow().clone();
        let place = editor.map(|editor| {
            let (start, end) = editor.selection();
            (editor.file(), position(if forward { &end } else { &start }))
        });
        if let Some(index) = self.neighbour(place, forward) {
            self.show(index, false);
        }
    }

    /// Replaces the selected match in the selected tab, if the selection is
    /// one, then selects the next, or with All ticked, replaces every match.
    /// Renames the symbol, if one is picked.
    fn replace(&self) {
        if self.has_symbol() {
            self.rename_symbol();
            return;
        }
        if self.imp().all.is_active() {
            self.replace_all();
            return;
        }
        self.update();
        let Some((editor, context)) = self.target() else {
            return;
        };
        let (mut start, mut end) = editor.selection();
        if is_match(&context, &start, &end) {
            let replacement = self.imp().replacement.text();
            // A replacement that will not do shows as such already.
            if (context.replace(&mut start, &mut end, &replacement)).is_err() {
                return;
            }
            editor.buffer().place_cursor(&end);
        }
        self.find_next();
    }

    /// Replaces every match: in the selected tab in one edit to undo, or
    /// with Whole Project on, in every file listed, opening each, in one edit
    /// to undo per file, and leaving the files unsaved. Then searches anew.
    fn replace_all(&self) {
        let imp = self.imp();
        self.update();
        let replacement = imp.replacement.text();
        if !imp.whole.is_active() {
            if let Some((_, context)) = self.target() {
                // A replacement that will not do shows as such already.
                context.replace_all(&replacement).ok();
            }
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        let files: Vec<gio::File> = (self.results().iter::<glib::BoxedAnyObject>())
            .flatten()
            .filter_map(|object| match &*object.borrow::<Row>() {
                Row::File { file, .. } => Some(file.clone()),
                Row::Found { .. } => None,
            })
            .collect();
        let settings = Query::new(&imp.settings).settings();
        let search = self.downgrade();
        glib::spawn_future_local(async move {
            let window = window.downgrade();
            for file in files {
                if let Some(editor) = Window::open(&window, file).await {
                    let context = sourceview::SearchContext::new(&editor.buffer(), Some(&settings));
                    context.set_highlight(false);
                    context.replace_all(&replacement).ok();
                }
            }
            if let Some(search) = search.upgrade() {
                search.rescan();
            }
        });
    }

    /// Lists the matches anew, for what the page says now: in the selected
    /// tab, or with Whole Project on, in the project, searched on another
    /// thread.
    fn rescan(&self) {
        let imp = self.imp();
        if self.has_symbol() {
            self.list_symbol();
            return;
        }
        self.stop();
        self.results().remove_all();
        imp.counts.set((0, 0));
        imp.files.take();
        let query = Query::new(&imp.settings);
        let regex = (!query.text.is_empty()).then(|| query.regex());
        show_error(
            &imp.entry,
            regex.as_ref().and_then(|regex| regex.as_ref().err()),
        );
        if let Some(Ok(regex)) = regex {
            if imp.whole.is_active() {
                self.scan(query, regex);
            } else {
                self.relist();
            }
        }
        self.refresh();
    }

    /// Searches every file of the project for `query`, which is `regex`, on
    /// another thread, listing each file's matches as they are found. Files
    /// open in tabs are searched as they stand there, saved or not.
    fn scan(&self, query: Query, regex: glib::Regex) {
        let imp = self.imp();
        let root = (imp.root.borrow().as_ref()).and_then(gio::File::path);
        let (Some(root), Some(window)) = (root, self.window()) else {
            return;
        };
        let open: HashSet<PathBuf> = (window.editors())
            .filter_map(|editor| editor.file().path())
            .collect();
        let mut found = scan::scan(root, query, open);
        let search = self.downgrade();
        let task = glib::spawn_future_local(async move {
            while let Some(found) = found.next().await {
                let Some(search) = search.upgrade() else {
                    return;
                };
                match found {
                    Found::File { path, hits } => search.add(&path, hits, &regex),
                    Found::All(files) => {
                        search.imp().files.replace(files);
                    }
                }
            }
            if let Some(search) = search.upgrade() {
                search.imp().scan.take();
                search.refresh();
            }
        });
        imp.scan.replace(Some(task));
    }

    /// Stops the search of the project under way, if any, whose thread stops
    /// once its task drops what it hears from.
    fn stop(&self) {
        if let Some(task) = self.imp().scan.take() {
            task.abort();
        }
    }

    /// Lists the matches of the file at `path`, after those listed, finding
    /// those of a file open in a tab, or since closed, as it stands now.
    fn add(&self, path: &Path, hits: Option<Vec<Hit>>, regex: &glib::Regex) {
        let file = gio::File::for_path(path);
        let hits = hits.unwrap_or_else(|| {
            let tab = self.window().and_then(|window| window.editor_for(&file));
            let text = (tab.as_ref().map(text)).or_else(|| scan::read(path));
            text.map_or_else(Vec::new, |text| {
                scan::hits(regex, text.as_gstr(), scan::LIMIT + 1)
            })
        });
        self.splice(self.results().n_items(), 0, &listing::rows(&file, hits));
    }

    /// Lists the selected tab's matches anew once typing pauses.
    fn relist_soon(&self) {
        let relist = glib::clone!(
            #[weak(rename_to = search)]
            self,
            move || search.relist()
        );
        self.imp().settling.start(SETTLE, relist);
    }

    /// Lists matches anew where the text may have changed since they were
    /// listed: in every tab while the page is hidden, as edits go unheeded
    /// then, or else in the selected tab if its last edit is yet to be.
    fn freshen(&self) {
        if self.has_symbol() {
            return;
        }
        if !self.is_mapped() {
            self.relist_tabs();
        } else if self.imp().settling.is_waiting() {
            self.relist();
        }
    }

    /// Lists the selected tab's matches anew, as its text may have changed:
    /// in place of those listed for its file with Whole Project on, if any
    /// are, or else as all there is.
    fn relist(&self) {
        let imp = self.imp();
        imp.settling.stop();
        if self.has_symbol() {
            self.list_symbol();
            return;
        }
        let editor = imp.editor.borrow().clone();
        let Some(regex) = self.regex() else {
            return;
        };
        if imp.whole.is_active() {
            if let Some(editor) = editor {
                self.relist_in_project(&editor, &regex);
            }
            return;
        }
        let rows = editor.map_or_else(Vec::new, |editor| {
            listing::rows(
                &editor.file(),
                scan::hits(&regex, text(&editor).as_gstr(), scan::LIMIT + 1),
            )
        });
        self.splice(0, self.results().n_items(), &rows);
    }

    /// As [`Self::relist`], but for every tab, as any may have changed.
    fn relist_tabs(&self) {
        let imp = self.imp();
        if !imp.whole.is_active() || self.has_symbol() {
            self.relist();
            return;
        }
        imp.settling.stop();
        if let (Some(regex), Some(window)) = (self.regex(), self.window()) {
            for editor in window.editors() {
                self.relist_in_project(&editor, &regex);
            }
        }
    }

    /// Lists the matches of `regex` in `editor`'s text in place of those
    /// listed for its file, if any are, or else where they go, if its file is
    /// one of the project's as the search found them.
    fn relist_in_project(&self, editor: &Editor, regex: &glib::Regex) {
        let file = editor.file();
        let Some(path) = file.path() else {
            return;
        };
        let (index, removed) = self.place(&path);
        if removed > 0 || self.imp().files.borrow().binary_search(&path).is_ok() {
            let hits = scan::hits(regex, text(editor).as_gstr(), scan::LIMIT + 1);
            self.splice(index, removed, &listing::rows(&file, hits));
        }
    }

    /// Where the matches of the file at `path` are listed, and how many rows
    /// they take, its own included, or where they would go, in the order of
    /// paths, and none.
    fn place(&self, path: &Path) -> (u32, u32) {
        let results = self.results();
        for (index, object) in results.iter::<glib::BoxedAnyObject>().flatten().enumerate() {
            let Row::File { file, count } = &*object.borrow::<Row>() else {
                continue;
            };
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            match file.path().as_deref().cmp(&Some(path)) {
                Ordering::Less => {}
                Ordering::Equal => return (index, u32::try_from(count + 1).unwrap_or(0)),
                Ordering::Greater => return (index, 0),
            }
        }
        (results.n_items(), 0)
    }

    /// Lists `rows`, of files and their matches, in place of the `removed`
    /// rows at `index`, keeping count.
    fn splice(&self, index: u32, removed: u32, rows: &[glib::BoxedAnyObject]) {
        let imp = self.imp();
        let results = self.results();
        let gone = (index..index.saturating_add(removed))
            .filter_map(|index| results.item(index).and_downcast::<glib::BoxedAnyObject>());
        let (gone_matches, gone_files) = count(gone);
        let (new_matches, new_files) = count(rows.iter().cloned());
        let (matches, files) = imp.counts.get();
        imp.counts.set((
            matches.saturating_sub(gone_matches) + new_matches,
            files.saturating_sub(gone_files) + new_files,
        ));
        results.splice(index, removed, rows);
        self.refresh();
    }

    /// Shows how the search stands: whether what it is given will do, how
    /// many matches there are, which is selected, and what can be done.
    fn refresh(&self) {
        let imp = self.imp();
        let name = (imp.symbol.borrow().as_ref()).map(|symbol| symbol.name.clone());
        if let Some(name) = name {
            self.refresh_symbol(&name);
            return;
        }
        let searching = imp.scan.borrow().is_some();
        let whole = imp.whole.is_active();
        let (matches, files) = imp.counts.get();
        let replacement_error = (imp.settings.is_regex_enabled())
            .then(|| glib::Regex::check_replacement(imp.replacement.text()).err())
            .flatten();
        show_error(&imp.replacement, replacement_error.as_ref());
        // Only so many matches are found in the project, which would be all
        // that are replaced.
        let too_many = imp.all.is_active() && whole && matches > scan::LIMIT;
        let replaces = !searching && matches > 0 && replacement_error.is_none();
        imp.replace.set_sensitive(replaces && !too_many);
        // All is greyed out with Replace, but for too many matches to replace
        // them all, when unticking it is the way to replace one.
        imp.all.set_sensitive(replaces);
        let label = match (matches, files) {
            _ if imp.picking.get() && imp.looking.get() => "Looking…".to_owned(),
            _ if imp.picking.get() => imp.note.get().to_owned(),
            (0, _) if searching => "Searching…".to_owned(),
            // Nothing to find, or a pattern that will not do, as it shows.
            (0, _) if imp.entry.text().is_empty() || imp.entry.has_css_class("error") => {
                String::new()
            }
            (0, _) => "No matches".to_owned(),
            // The search stopped there.
            _ if matches > scan::LIMIT => format!("More than {} matches", scan::LIMIT),
            _ if whole && files > 1 => format!("{matches} matches in {files} files"),
            _ => match (!whole).then(|| self.selected()).flatten() {
                Some(selected) => format!("{selected} of {matches}"),
                None if matches == 1 => "1 match".to_owned(),
                None => format!("{matches} matches"),
            },
        };
        imp.status.set_label(&label);
    }

    /// Which match listed, counted from 1, is selected in the selected tab,
    /// if one is.
    fn selected(&self) -> Option<usize> {
        let editor = self.imp().editor.borrow().clone()?;
        let (start, end) = editor.buffer().selection_bounds()?;
        let (file, start, end) = (editor.file(), position(&start), position(&end));
        (self.results().iter::<glib::BoxedAnyObject>())
            .flatten()
            .filter_map(|object| match &*object.borrow::<Row>() {
                Row::Found {
                    file: listed,
                    found,
                } => Some((found.start, found.end) == (start, end) && listed.equal(&file)),
                Row::File { .. } => None,
            })
            .position(|selected| selected)
            .map(|index| index + 1)
    }

    /// Where in the list the match after `place`, a file and a position in
    /// it, is, or if not `forward`, the match before it, in the order the
    /// list has them, wrapping around. With no place, the first or last.
    fn neighbour(&self, place: Option<(gio::File, (i32, i32))>, forward: bool) -> Option<u32> {
        let results = self.results();
        // Every file's row comes before its matches'.
        let wrapped = if forward {
            1
        } else {
            results.n_items().checked_sub(1)?
        };
        let Some((file, at)) = place else {
            return (results.n_items() > 0).then_some(wrapped);
        };
        let path = file.path();
        let (mut listed, mut before) = (None, None);
        for (index, object) in results.iter::<glib::BoxedAnyObject>().flatten().enumerate() {
            let (start, end) = match &*object.borrow::<Row>() {
                Row::File { file, .. } => {
                    listed = file.path();
                    continue;
                }
                Row::Found { found, .. } => (found.start, found.end),
            };
            let index = u32::try_from(index).ok()?;
            if forward && (&listed, start) >= (&path, at) {
                return Some(index);
            }
            if !forward {
                if (&listed, end) > (&path, at) {
                    break;
                }
                before = Some(index);
            }
        }
        (results.n_items() > 0).then(|| before.unwrap_or(wrapped))
    }

    /// Selects the match at `index` in the list, or the first of the file
    /// there, in its file's tab, opened if need be, in place of the selected
    /// tab if that is only looked at and not the symbol's. The tab takes the
    /// focus if `focus` says so.
    fn show(&self, index: u32, focus: bool) {
        let results = self.results();
        let Some((file, hit)) = [index, index + 1]
            .into_iter()
            .filter_map(|index| results.item(index).and_downcast::<glib::BoxedAnyObject>())
            .find_map(|object| match &*object.borrow::<Row>() {
                Row::Found { file, found } => Some((file.clone(), found.clone())),
                Row::File { .. } => None,
            })
        else {
            return;
        };
        let Some(window) = self.window() else {
            return;
        };
        // Keeping the tab the symbol is in, should it be only looked at, as
        // renaming the symbol starts from it.
        let keep = self.has_symbol();
        glib::spawn_future_local(async move {
            let window = window.downgrade();
            let editor = if keep {
                Window::open(&window, file).await
            } else {
                Window::visit(&window, file).await
            };
            let Some(editor) = editor else {
                return;
            };
            let buffer = editor.buffer();
            let at = |(line, column)| iter_at(&buffer, line, column);
            editor.reveal(&at(hit.start), &at(hit.end));
            if focus {
                editor.grab_focus();
            }
        });
    }

    /// Searches in the selected tab's editor while the page shows, and in
    /// none while it is hidden.
    fn retarget(&self) {
        let imp = self.imp();
        let editor = (imp.editor.borrow().clone()).filter(|_| self.is_mapped());
        let current = (imp.target.borrow().as_ref()).map(|target| target.editor.clone());
        if editor != current {
            // The old one goes, taking its highlighting with it.
            imp.target
                .replace(editor.map(|editor| Target::new(self, editor)));
            self.refresh();
        }
    }

    /// The editor searched in, and its search, while the page shows.
    fn target(&self) -> Option<(Editor, sourceview::SearchContext)> {
        let target = self.imp().target.borrow();
        (target.as_ref()).map(|target| (target.editor.clone(), target.context.clone()))
    }

    /// What the page finds, as a regular expression, unless it has nothing
    /// to find or what it has will not do.
    fn regex(&self) -> Option<glib::Regex> {
        let query = Query::new(&self.imp().settings);
        (!query.text.is_empty())
            .then(|| query.regex().ok())
            .flatten()
    }

    fn results(&self) -> &gio::ListStore {
        self.imp().results.get().expect("the results are set up")
    }

    fn window(&self) -> Option<Window> {
        self.root().and_downcast()
    }
}

/// Toggles for how `settings` finds: matching case, whole words, and
/// regular expressions. Like the toggle for the whole project, they leave
/// the focus where it is, to go on typing.
fn options_for(settings: &sourceview::SearchSettings) -> [gtk::ToggleButton; 3] {
    [
        ("Aa", "Match Case", "case-sensitive"),
        ("<u>ab</u>", "Match Whole Words", "at-word-boundaries"),
        (".*", "Regular Expressions", "regex-enabled"),
    ]
    .map(|(label, tooltip, setting)| {
        let option = gtk::ToggleButton::builder()
            .child(&gtk::Label::builder().label(label).use_markup(true).build())
            .tooltip_text(tooltip)
            .css_classes(["flat"])
            .focus_on_click(false)
            .build();
        settings
            .bind_property(setting, &option, "active")
            .bidirectional()
            .sync_create()
            .build();
        option
    })
}

/// How many matches, and how many files, `rows` list.
fn count(rows: impl Iterator<Item = glib::BoxedAnyObject>) -> (usize, usize) {
    rows.fold((0, 0), |(matches, files), row| {
        match &*row.borrow::<Row>() {
            Row::File { .. } => (matches, files + 1),
            Row::Found { .. } => (matches + 1, files),
        }
    })
}

fn text(editor: &Editor) -> glib::GString {
    let buffer = editor.buffer();
    buffer.text(&buffer.start_iter(), &buffer.end_iter(), false)
}

/// The line `iter` is on and its character in that line, counted from 0.
fn position(iter: &gtk::TextIter) -> (i32, i32) {
    (iter.line(), iter.line_offset())
}

/// A controller that calls `method` on `search` on the keys `trigger` names.
fn shortcut(search: &Search, trigger: &str, method: fn(&Search)) -> gtk::ShortcutController {
    let call = calls(search, method);
    let action = gtk::CallbackAction::new(move |widget, _| {
        call(widget);
        glib::Propagation::Stop
    });
    let controller = gtk::ShortcutController::new();
    controller.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string(trigger),
        Some(action),
    ));
    controller
}

/// Whether `context` finds a match from `start` to `end`.
fn is_match(
    context: &sourceview::SearchContext,
    start: &gtk::TextIter,
    end: &gtk::TextIter,
) -> bool {
    context
        .forward(start)
        .is_some_and(|(found, found_end, _)| (&found, &found_end) == (start, end))
}

/// Marks `widget` as holding what will not do, saying why, or as fine.
fn show_error(widget: &impl IsA<gtk::Widget>, error: Option<&glib::Error>) {
    if error.is_some() {
        widget.add_css_class("error");
    } else {
        widget.remove_css_class("error");
    }
    widget.set_tooltip_text(error.map(glib::Error::message));
}
