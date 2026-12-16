//! An open document: a file and the source view editing it, or, for a new
//! document, a stand-in for the file until it is saved as one.

pub mod code_actions;
pub mod comment;
pub mod hover;
pub mod linked;
pub mod links;
pub mod selection;
pub mod signature;
pub mod uses;

use std::borrow::Cow;
use std::future::Future;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use sourceview::prelude::*;

use crate::config;
use crate::lsp::{self, Document, Encoding};
use crate::ui::display_name;
use crate::window::menu_item;

/// How many leading characters of a file are used to guess its content type.
const SNIFF_LEN: i32 = 8192;

/// How large a file can be, in bytes, to be opened or searched, as a larger
/// one, such as a log, would take long to read and much memory.
pub const MAX_SIZE: u64 = 64 << 20;

/// How long saving waits for the server to format the file, saving it as it
/// is if the server is slower.
const FORMAT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The URI scheme of the stand-ins for the files of new documents.
const UNTITLED: &str = "untitled";

mod imp {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::marker::PhantomData;
    use std::rc::Rc;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gdk, gio, glib};
    use sourceview::prelude::*;

    use crate::editor::hover::Hover;
    use crate::lsp::Document;
    use crate::ui::display_name;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::Editor)]
    pub struct Editor {
        /// The file edited, or a stand-in for a new document's.
        #[property(get = Self::file, set = Self::set_file, type = gio::File)]
        file: RefCell<Option<gio::File>>,
        /// The file's name, marked while it has unsaved changes.
        #[property(get = Self::title, type = String)]
        title: PhantomData<String>,
        pub(super) buffer: sourceview::Buffer,
        pub(super) view: sourceview::View,
        /// The file's entity tag as last read or written, which reveals
        /// changes made by other programs.
        pub(super) etag: RefCell<Option<glib::GString>>,
        /// Whether the file's lines end in `\r\n`. The buffer holds `\n`, so
        /// new lines match old ones, and saving restores `\r\n`.
        pub(super) crlf: Cell<bool>,
        /// Counts buffer changes, so a save can tell whether the buffer still
        /// holds what it wrote.
        pub(super) generation: Cell<u64>,
        pub(super) saving: Cell<bool>,
        /// Whether it has been saved since it was opened.
        pub(super) saved: Cell<bool>,
        /// The text the file holds, as the buffer would, and how many
        /// characters long it is, while that is known: the buffer has no
        /// unsaved changes whenever it holds it again.
        pub(super) on_disk: RefCell<Option<(i32, glib::GString)>>,
        /// Saves waiting for the one under way, to be told once it is done.
        pub(super) waiting: RefCell<Vec<futures_channel::oneshot::Sender<()>>>,
        /// The file as its language's servers have it, the first to be
        /// asked first.
        pub(super) documents: RefCell<Vec<Rc<Document>>>,
        /// The spellchecker, off until turned on in the menu.
        pub(super) spelling: OnceCell<libspelling::TextBufferAdapter>,
        /// The right-click menu's code actions.
        pub(super) code_actions: OnceCell<crate::editor::code_actions::Offered>,
        /// The right-click menu's section of what the file's language server
        /// can do.
        pub(super) server_section: OnceCell<gio::Menu>,
        /// The view's children, among them its menu once made, watched to
        /// have the menu's submenus open beside it.
        children: OnceCell<gio::ListModel>,
        /// Watches the file for changes made by other programs.
        pub(super) monitor: RefCell<Option<gio::FileMonitor>>,
        /// Says that the file changed on disk, offering to reload it, or was
        /// removed, offering to dismiss the banner.
        pub(super) banner: adw::Banner,
        /// Whether the banner says that the file was removed.
        pub(super) removed: Cell<bool>,
        /// Whether the text was as on disk when the banner first said the
        /// file had changed, so that nothing would be lost in reloading it.
        pub(super) clean: Cell<bool>,
        /// Whether the file changed while git was at work on files, to be
        /// taken up once it is done, unless it is read anew.
        pub(super) held: Cell<bool>,
        /// Hides the cursor's position a moment after it last moved.
        position_timer: crate::ui::Timer,
        /// The selections that growing the selection went through, the
        /// first as it was before, the last as it is, for shrinking it back.
        pub(super) grown: RefCell<Vec<(i32, i32)>>,
        /// The links in the text, shown and followed.
        pub(super) links: OnceCell<Rc<crate::editor::links::Links>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Editor {
        const NAME: &'static str = "CraftEditor";
        type Type = super::Editor;
        type ParentType = adw::Bin;
    }

    #[glib::derived_properties]
    impl ObjectImpl for Editor {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.buffer.connect_changed(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    let generation = &obj.imp().generation;
                    generation.set(generation.get().wrapping_add(1));
                }
            ));
            // After the buffer has marked itself modified, as every change
            // does.
            self.buffer.connect_local(
                "changed",
                true,
                glib::clone!(
                    #[weak]
                    obj,
                    #[upgrade_or_default]
                    move |_| {
                        obj.unmark_if_unchanged();
                        None
                    }
                ),
            );
            self.buffer
                .connect_modified_changed(crate::ui::calls(&*obj, super::Editor::notify_title));
            adw::StyleManager::default()
                .bind_property("dark", &self.buffer, "style-scheme")
                .transform_to(|_, dark| crate::scheme::for_style(dark))
                .sync_create()
                .build();

            let view = &self.view;
            view.set_buffer(Some(&self.buffer));
            view.set_monospace(true);
            view.set_show_line_numbers(crate::config::get().editor.line_numbers);
            // The text starts 12 pixels in, past any line numbers, as GNOME
            // Text Editor's does, and a diff's.
            view.set_left_margin(12);
            view.set_highlight_current_line(true);
            view.set_auto_indent(true);
            view.set_smart_backspace(true);
            view.set_smart_home_end(sourceview::SmartHomeEndType::Before);
            // A line at the configuration's margin, its width of text, if it
            // gives one, shading the text beyond, in the scheme's colours.
            if let Some(width) = crate::config::get().editor.margin {
                view.set_right_margin_position(width.clamp(1, 1000));
                view.set_show_right_margin(true);
            }
            if crate::config::get().editor.grid {
                view.set_background_pattern(sourceview::BackgroundPatternType::Grid);
            }
            // Tab moves through the fields of a completion's snippet.
            view.set_enable_snippets(true);
            // Enter or Tab takes the best completion.
            let completion = view.completion();
            completion.set_show_icons(false);
            completion.set_select_on_show(true);
            // Ten proposals at once, scrolling past that.
            completion.set_page_size(10);
            self.set_up_menu();
            self.banner.add_css_class("changed");
            self.banner.connect_button_clicked(glib::clone!(
                #[weak]
                obj,
                move |banner| {
                    if obj.imp().removed.get() {
                        banner.set_revealed(false);
                    } else {
                        glib::spawn_future_local(async move { obj.reload().await });
                    }
                }
            ));
            let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
            column.append(&self.banner);
            let scrolled = gtk::ScrolledWindow::builder()
                .vexpand(true)
                .child(view)
                .build();
            let overlay = gtk::Overlay::builder().child(&scrolled).build();
            if crate::config::get().editor.cursor_position {
                overlay.add_overlay(&self.position_indicator());
            }
            column.append(&overlay);
            obj.set_child(Some(&column));
            crate::editor::signature::attach(&obj);
            crate::editor::uses::attach(&obj);
            crate::editor::linked::attach(&obj);
            let links = crate::editor::links::attach(&obj);
            self.links
                .set(links)
                .unwrap_or_else(|_| unreachable!("links are attached once"));
            // Once the view is in its scrolled window, whose scrolling the
            // hover watches.
            Hover::new(&obj);
        }

        fn dispose(&self) {
            // While the view is intact for the document to detach from it.
            self.documents.take();
            // The editor's popovers, such as the hover's, as a bin unparents
            // only its child.
            let mut child = self.obj().first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if widget.is::<gtk::Popover>() {
                    widget.unparent();
                }
            }
        }
    }

    impl WidgetImpl for Editor {
        fn grab_focus(&self) -> bool {
            self.view.grab_focus()
        }
    }

    impl BinImpl for Editor {}

    impl Editor {
        /// A small label in the editor's bottom right corner, showing the
        /// cursor's line and character as it moves while the view has the
        /// focus, and fading a moment after it stops. It takes no clicks,
        /// which reach the text beneath.
        fn position_indicator(&self) -> gtk::Revealer {
            let label = gtk::Label::builder()
                .css_classes(["cursor-position"])
                .build();
            let revealer = gtk::Revealer::builder()
                .transition_type(gtk::RevealerTransitionType::Crossfade)
                .transition_duration(150)
                .halign(gtk::Align::End)
                .valign(gtk::Align::End)
                .margin_end(6)
                .margin_bottom(6)
                .can_target(false)
                .child(&label)
                .build();
            let obj = self.obj();
            self.buffer.connect_cursor_position_notify(glib::clone!(
                #[weak]
                obj,
                #[weak]
                label,
                #[weak]
                revealer,
                move |buffer| {
                    let imp = obj.imp();
                    if !imp.view.has_focus() {
                        return;
                    }
                    let cursor = buffer.iter_at_offset(buffer.cursor_position());
                    label.set_label(&format!(
                        "{}:{}",
                        cursor.line() + 1,
                        cursor.line_offset() + 1
                    ));
                    revealer.set_reveal_child(true);
                    imp.position_timer.start(
                        std::time::Duration::from_millis(1500),
                        glib::clone!(
                            #[weak]
                            revealer,
                            move || revealer.set_reveal_child(false)
                        ),
                    );
                }
            ));
            revealer
        }

        /// Sets up the view's menu, with spelling, Go to Definition and Code
        /// Actions, and Ctrl+click to go to a definition.
        fn set_up_menu(&self) {
            let obj = self.obj();
            let view = &self.view;
            let click = gtk::GestureClick::builder()
                .button(0)
                .propagation_phase(gtk::PropagationPhase::Capture)
                .build();
            click.connect_pressed(glib::clone!(
                #[weak]
                view,
                move |click, _, x, y| super::clicked(&view, click, x, y)
            ));
            view.add_controller(click);
            // The keys that open the menu, for it to offer what can be done at
            // the cursor.
            let keys = gtk::EventControllerKey::builder()
                .propagation_phase(gtk::PropagationPhase::Capture)
                .build();
            keys.connect_key_pressed(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, state| {
                    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                    if key == gdk::Key::Menu || (key == gdk::Key::F10 && shift) {
                        obj.menu_opening(&obj.cursor());
                    }
                    glib::Propagation::Proceed
                }
            ));
            view.add_controller(keys);
            // Filled with what the file's server does as the menu opens.
            let section = gio::Menu::new();
            let offered = crate::editor::code_actions::Offered::new(view);
            self.code_actions
                .set(offered)
                .unwrap_or_else(|_| unreachable!("the code actions are set once"));
            // Spelling first: corrections, turning checking on and off, and
            // the language.
            let spelling =
                libspelling::TextBufferAdapter::new(&self.buffer, &libspelling::Checker::default());
            spelling.set_enabled(false);
            // Turned on, it checks the text there, not only what is typed.
            spelling.connect_enabled_notify(|spelling| {
                if spelling.is_enabled() {
                    spelling.invalidate_all();
                }
            });
            view.insert_action_group("spelling", Some(&spelling));
            crate::editor::links::add_follow_action(&obj);
            let menu = gio::Menu::new();
            menu.append_section(None, &spelling.menu_model());
            menu.append_section(None, &section);
            view.set_extra_menu(Some(&menu));
            self.server_section
                .set(section)
                .unwrap_or_else(|_| unreachable!("the menu is made once"));
            self.spelling
                .set(spelling)
                .unwrap_or_else(|_| unreachable!("the spelling is checked once"));
            // The view makes its menu as it first opens, sliding submenus in
            // where the menu begins, far from the pointer for Code Actions at
            // its end. Nested, a submenu opens beside its item.
            let children = view.observe_children();
            children.connect_items_changed(|children, position, _, added| {
                for index in position..position + added {
                    if let Some(menu) = children.item(index).and_downcast::<gtk::PopoverMenu>()
                        && menu.flags() != gtk::PopoverMenuFlags::NESTED
                    {
                        menu.set_flags(gtk::PopoverMenuFlags::NESTED);
                        super::show_emoji_shortcut(&menu);
                    }
                }
            });
            self.children
                .set(children)
                .unwrap_or_else(|_| unreachable!("the children are watched once"));
            // With nothing selected, copying or cutting takes the line.
            view.connect_copy_clipboard(|view| super::copy_line(view, false));
            view.connect_cut_clipboard(|view| super::copy_line(view, true));
            // Ctrl+. inserts an emoji, as GTK binds it besides Ctrl+;, should
            // this version of GTK not.
            let emoji = gtk::ShortcutController::new();
            emoji.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string("<Control>period"),
                Some(gtk::NamedAction::new("misc.insert-emoji")),
            ));
            view.add_controller(emoji);
            // Ctrl+/ comments lines, before the view takes it to select all.
            let comment = gtk::ShortcutController::new();
            comment.set_propagation_phase(gtk::PropagationPhase::Capture);
            comment.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string("<Control>slash"),
                Some(gtk::CallbackAction::new(glib::clone!(
                    #[weak(rename_to = buffer)]
                    self.buffer,
                    #[upgrade_or]
                    glib::Propagation::Proceed,
                    move |_, _| {
                        crate::editor::comment::toggle(&buffer);
                        glib::Propagation::Stop
                    }
                ))),
            ));
            view.add_controller(comment);
        }

        fn file(&self) -> gio::File {
            (self.file.borrow().clone()).expect("editors are made with a file")
        }

        /// Edits `file` from now on, in its language.
        fn set_file(&self, file: gio::File) {
            let obj = self.obj();
            self.file.replace(Some(file));
            obj.watch();
            obj.update_language();
            obj.notify_title();
        }

        fn title(&self) -> String {
            let name = display_name(&self.file());
            if self.buffer.is_modified() {
                format!("• {name}")
            } else {
                name
            }
        }
    }
}

glib::wrapper! {
    pub struct Editor(ObjectSubclass<imp::Editor>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Editor {
    /// Reads `file` into a new editor. A file that does not exist yet opens
    /// empty and is created on save.
    pub async fn open(file: gio::File) -> Result<Self, glib::Error> {
        let size = file
            .query_info_future(
                gio::FILE_ATTRIBUTE_STANDARD_SIZE,
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await
            .map_or(0, |info| info.size());
        if u64::try_from(size).is_ok_and(|size| size > MAX_SIZE) {
            return Err(glib::Error::new(
                gio::IOErrorEnum::Failed,
                &format!("It is larger than {} MB", MAX_SIZE >> 20),
            ));
        }
        match file.load_contents_future().await {
            Ok((bytes, etag)) => match text_of(&bytes) {
                Some(text) => Ok(Self::new(&file, text, etag)),
                None => Err(glib::Error::new(
                    gio::IOErrorEnum::InvalidData,
                    "Not a UTF-8 text file",
                )),
            },
            Err(err) if err.matches(gio::IOErrorEnum::NotFound) => Ok(Self::new(&file, "", None)),
            Err(err) => Err(err),
        }
    }

    /// A new document, named `name` until it is saved as a file.
    pub fn untitled(name: &str) -> Self {
        let path = glib::Uri::escape_string(name, None, false);
        Self::new(
            &gio::File::for_uri(&format!("{UNTITLED}:///{path}")),
            "",
            None,
        )
    }

    fn new(file: &gio::File, text: &str, etag: Option<glib::GString>) -> Self {
        let editor: Self = glib::Object::new();
        let imp = editor.imp();
        let (text, crlf) = without_crlf(text);
        imp.crlf.set(crlf);
        let buffer = &imp.buffer;
        buffer.begin_irreversible_action();
        buffer.set_text(&text);
        buffer.end_irreversible_action();
        buffer.set_modified(false);
        editor.keep_on_disk();
        buffer.place_cursor(&buffer.start_iter());
        imp.etag.replace(etag);
        // Once there is text to tell its language by.
        editor.set_file(file);
        editor
    }

    /// Whether this is a new document, not yet saved as a file.
    pub fn is_untitled(&self) -> bool {
        self.file().uri_scheme().as_deref() == Some(UNTITLED)
    }

    pub fn is_modified(&self) -> bool {
        self.imp().buffer.is_modified()
    }

    /// Takes the buffer's text to be the file's, as it is just read or
    /// written.
    fn keep_on_disk(&self) {
        let buffer = &self.imp().buffer;
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        self.imp()
            .on_disk
            .replace(Some((buffer.char_count(), text)));
    }

    /// Has the buffer no unsaved changes if it holds the file's text again,
    /// as when an edit is taken back by hand.
    fn unmark_if_unchanged(&self) {
        let imp = self.imp();
        let buffer = &imp.buffer;
        if !buffer.is_modified() {
            return;
        }
        let unchanged = imp.on_disk.borrow().as_ref().is_some_and(|(chars, text)| {
            // Counting is quicker than comparing, and mostly enough.
            *chars == buffer.char_count()
                && buffer.text(&buffer.start_iter(), &buffer.end_iter(), true) == *text
        });
        if unchanged {
            buffer.set_modified(false);
        }
    }

    /// Whether it has neither unsaved changes nor been saved since it was
    /// opened, as a tab only looked at.
    pub fn is_untouched(&self) -> bool {
        !self.is_modified() && !self.imp().saved.get()
    }

    /// Sets the language, as the file's name and the start of the text
    /// suggest, and with it how Tab indents, as the configuration has it.
    fn update_language(&self) {
        let imp = self.imp();
        let buffer = &imp.buffer;
        let text = buffer.text(
            &buffer.start_iter(),
            &buffer.iter_at_offset(SNIFF_LEN),
            true,
        );
        let name = self.file().basename();
        let language = guess_language(name.as_deref(), &text);
        buffer.set_language(language.as_ref());
        let id = language.as_ref().map(sourceview::Language::id);
        // As the configuration has it for the language, by GtkSourceView's
        // identifier, then by servers'.
        let ids = id.as_deref().map(|id| [id, crate::lsp::lsp_id(id)]);
        let indent = crate::config::get().indent(ids.into_iter().flatten());
        imp.view.set_tab_width(indent.width());
        imp.view
            .set_insert_spaces_instead_of_tabs(matches!(indent, crate::config::Indent::Spaces(_)));
    }

    /// The spellchecker, while it is on.
    pub fn spelling(&self) -> Option<libspelling::TextBufferAdapter> {
        (self.imp().spelling.get())
            .filter(|spelling| spelling.is_enabled())
            .cloned()
    }

    /// Readies the menu as it opens `at` a place in the text: following the
    /// link there, if there is one, going to definitions, finding references
    /// and implementations, renaming, Format, Format Selection and Code
    /// Actions, where the file's servers do them, and spelling corrections.
    fn menu_opening(&self, at: &gtk::TextIter) {
        let imp = self.imp();
        let finding = [
            (
                Document::finds_definitions as fn(&Document) -> bool,
                "Go to _Definition",
                "win.go-to-definition",
            ),
            (
                Document::finds_type_definitions,
                "Go to _Type Definition",
                "win.go-to-type-definition",
            ),
            (
                Document::finds_references,
                "Find _References",
                "win.find-references",
            ),
            (
                Document::finds_implementations,
                "Find _Implementations",
                "win.find-implementations",
            ),
            (Document::renames, "Re_name Symbol…", "win.rename"),
        ]
        .map(|(does, label, action)| {
            self.serving(does)
                .is_some()
                .then(|| menu_item(label, action))
        });
        let formats = self.serving(Document::formats).is_some();
        let formats_selection =
            imp.buffer.has_selection() && self.serving(Document::formats_range).is_some();
        let actions = (self.documents().iter()).any(|document| document.offers_code_actions());
        if let (Some(section), Some(offered)) = (imp.server_section.get(), imp.code_actions.get()) {
            section.remove_all();
            if (self.links()).is_some_and(|links| links.at(at).is_some()) {
                let item = menu_item("Follow _Link", "link.follow");
                item.set_action_and_target_value(
                    Some("link.follow"),
                    Some(&at.offset().to_variant()),
                );
                section.append_item(&item);
            }
            for item in finding.iter().flatten() {
                section.append_item(item);
            }
            if formats {
                section.append_item(&menu_item("_Format", "win.format"));
            }
            if formats_selection {
                section.append_item(&menu_item("Format _Selection", "win.format-selection"));
            }
            if actions {
                section.append_item(&offered.item());
                offered.offer(self);
            }
        }
        if let Some(spelling) = imp.spelling.get() {
            spelling.update_corrections();
        }
    }

    pub fn buffer(&self) -> sourceview::Buffer {
        self.imp().buffer.clone()
    }

    pub fn view(&self) -> sourceview::View {
        self.imp().view.clone()
    }

    /// The identifier of the file's `GtkSourceView` language.
    pub fn language(&self) -> Option<glib::GString> {
        self.imp().buffer.language().map(|language| language.id())
    }

    /// The links in the text, once the editor is made.
    pub fn links(&self) -> Option<Rc<crate::editor::links::Links>> {
        self.imp().links.get().cloned()
    }

    /// Asks the file's servers for its links anew, as one has started or
    /// stopped.
    pub fn find_links(&self) {
        if let Some(links) = self.imp().links.get() {
            links.refresh();
        }
    }

    /// Whether one of the file's servers finds definitions.
    pub fn finds_definitions(&self) -> bool {
        self.serving(Document::finds_definitions).is_some()
    }

    /// The file as its language's servers have it, the first to be asked
    /// first.
    pub fn documents(&self) -> Vec<Rc<Document>> {
        self.imp().documents.borrow().clone()
    }

    pub fn set_documents(&self, documents: Vec<Rc<Document>>) {
        self.imp().documents.replace(documents);
    }

    /// The first of the file's servers that does what `does` says of it,
    /// unless one before it is still starting, and may yet do it. What
    /// only one server can answer, such as what completes a word or where
    /// something is defined, is asked of it.
    pub fn serving(&self, does: impl Fn(&Document) -> bool) -> Option<Rc<Document>> {
        for document in self.documents() {
            if does(&document) {
                return Some(document);
            }
            if document.is_starting() {
                return None;
            }
        }
        None
    }

    /// Puts `new` in the place of `old`, one of its documents, as their server
    /// restarts.
    pub fn replace_document(&self, old: &Rc<Document>, new: Rc<Document>) {
        let mut documents = self.imp().documents.borrow_mut();
        if let Some(document) = documents
            .iter_mut()
            .find(|document| Rc::ptr_eq(document, old))
        {
            *document = new;
        }
    }

    /// A count of the text's changes, to tell whether it has changed since.
    pub fn generation(&self) -> u64 {
        self.imp().generation.get()
    }

    pub fn cursor(&self) -> gtk::TextIter {
        let buffer = &self.imp().buffer;
        buffer.iter_at_mark(&buffer.get_insert())
    }

    /// The bounds of the selection, or the cursor twice.
    pub fn selection(&self) -> (gtk::TextIter, gtk::TextIter) {
        (self.imp().buffer.selection_bounds()).unwrap_or_else(|| {
            let cursor = self.cursor();
            (cursor, cursor)
        })
    }

    /// Where the text from `start` to `end` shows, for the editor's popovers
    /// to point to: on its first line, as far as it goes on that line.
    pub fn area(&self, start: &gtk::TextIter, end: &gtk::TextIter) -> gdk::Rectangle {
        let view = &self.imp().view;
        let (first, last) = (view.iter_location(start), view.iter_location(end));
        let width = if first.y() == last.y() {
            (last.x() - first.x()).max(1)
        } else {
            1
        };
        let (x, y) =
            view.buffer_to_window_coords(gtk::TextWindowType::Widget, first.x(), first.y());
        self.view_area(&gdk::Rectangle::new(x, y, width, first.height()))
    }

    /// Shows `popover` pointing to the text from `start` to `end`. The editor
    /// holds it, as a text view cannot unparent a child it did not add.
    pub fn pop_up(
        &self,
        popover: &impl IsA<gtk::Popover>,
        start: &gtk::TextIter,
        end: &gtk::TextIter,
    ) {
        popover.set_pointing_to(Some(&self.area(start, end)));
        crate::ui::pop_up(popover, self);
    }

    /// `area` of the view, in the editor's coordinates, for its popovers.
    pub fn view_area(&self, area: &gdk::Rectangle) -> gdk::Rectangle {
        let origin = (self.imp().view)
            .compute_point(self, &graphene::Point::zero())
            .unwrap_or_else(graphene::Point::zero);
        #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
        let (x, y) = (origin.x().round() as i32, origin.y().round() as i32);
        gdk::Rectangle::new(area.x() + x, area.y() + y, area.width(), area.height())
    }

    /// Moves the cursor to `position`, which the language server gave in
    /// `encoding`, scrolls it into view, and takes the focus.
    pub fn goto(&self, position: lsp_types::Position, encoding: Encoding) {
        let iter = encoding.iter_at(&self.imp().buffer, position);
        self.reveal(&iter, &iter);
        self.grab_focus();
    }

    /// Selects from `start` to `end`, with the cursor at `start`, and scrolls
    /// it into view if it is out of view.
    pub fn reveal(&self, start: &gtk::TextIter, end: &gtk::TextIter) {
        let imp = self.imp();
        imp.buffer.select_range(start, end);
        // GTK's scroll animation aims where the cursor is as it begins, which
        // falls short while lines above are still being measured, as in a new
        // tab. So it waits for the view to get its size, then for GTK to
        // measure lines, at a higher priority.
        imp.view.add_tick_callback(|view, _| {
            if view.height() == 0 {
                return glib::ControlFlow::Continue;
            }
            let view = view.downgrade();
            glib::idle_add_local_full(glib::Priority::LOW, move || {
                if let Some(view) = view.upgrade() {
                    scroll_to_selection(&view);
                }
                glib::ControlFlow::Break
            });
            glib::ControlFlow::Break
        });
    }

    /// Writes the buffer to the file in the file's line ending style. If the
    /// file has changed since it was read, asks before
    /// overwriting; declining fails with [`gio::IOErrorEnum::Cancelled`].
    /// While another save is under way, waits for it, then saves what has
    /// changed since, if anything has.
    pub async fn save(&self) -> Result<(), glib::Error> {
        if self.wait_for_save().await && !self.is_modified() {
            return Ok(());
        }
        let saving = Saving::new(self);
        if config::get().editor.format_on_save {
            self.format().await;
        }
        let result = self.write().await;
        drop(saving);
        if result.is_ok() {
            self.imp().saved.set(true);
            for document in self.documents() {
                document.saved();
            }
        }
        result
    }

    /// Waits until no save is under way, returning whether one was.
    async fn wait_for_save(&self) -> bool {
        let imp = self.imp();
        let mut waited = false;
        while imp.saving.get() {
            let (sender, receiver) = futures_channel::oneshot::channel();
            imp.waiting.borrow_mut().push(sender);
            let _ = receiver.await;
            waited = true;
        }
        waited
    }

    /// Watches the file for other programs' changes, unless it is a new
    /// document's.
    fn watch(&self) {
        let imp = self.imp();
        if let Some(monitor) = imp.monitor.take() {
            monitor.cancel();
        }
        if self.is_untitled() {
            return;
        }
        let Ok(monitor) =
            (self.file()).monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        else {
            return;
        };
        let editor = self.downgrade();
        monitor.connect_changed(move |_, _, _, event| {
            // Written in place, a file gets a hint once done; replaced, as in
            // an atomic save, it is created; and it may be deleted, as in
            // switching to a branch without it.
            let changed = matches!(
                event,
                gio::FileMonitorEvent::ChangesDoneHint
                    | gio::FileMonitorEvent::Created
                    | gio::FileMonitorEvent::Deleted
            );
            if let (true, Some(editor)) = (changed, editor.upgrade()) {
                glib::spawn_future_local(async move { editor.changed().await });
            }
        });
        imp.monitor.replace(Some(monitor));
    }

    /// Takes up the file's changing on disk, or going, unless in being
    /// saved: keeps the buffer's text, as unsaved, offering to reload it if
    /// it changed, or just to dismiss the banner if it went.
    async fn changed(&self) {
        let imp = self.imp();
        if imp.saving.get() {
            return;
        }
        let file = self.file();
        let info = file
            .query_info_future(
                gio::FILE_ATTRIBUTE_ETAG_VALUE,
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await;
        // Renamed meanwhile, as renaming deletes the file of its old name.
        if !self.file().equal(&file) {
            return;
        }
        let removed = match info {
            Ok(info) if info.etag() == *imp.etag.borrow() => return,
            Ok(_) => false,
            Err(err) if err.matches(gio::IOErrorEnum::NotFound) => true,
            Err(_) => return,
        };
        // Git, at work, may have the text read anew once done, unedited as it
        // is, so that saying the file changed would only flash.
        if self.holds_changes() && !imp.banner.is_revealed() && !imp.buffer.is_modified() {
            imp.held.set(true);
            return;
        }
        if !imp.banner.is_revealed() {
            imp.clean.set(!imp.buffer.is_modified());
        }
        // The text no longer matches the file's, nor is the file's known.
        imp.on_disk.take();
        imp.buffer.set_modified(true);
        let (what, button) = if removed {
            ("has been removed on disk", "_Dismiss")
        } else {
            ("has changed", "_Reload")
        };
        imp.removed.set(removed);
        imp.banner
            .set_title(&format!("“{}” {what}", display_name(&self.file())));
        imp.banner.set_button_label(Some(button));
        imp.banner.set_revealed(true);
    }

    /// Whether git is at work on files, as the window says, so that the
    /// file's changing waits to be taken up until it is done.
    fn holds_changes(&self) -> bool {
        self.window().is_some_and(|window| window.holds_changes())
    }

    /// The window the editor is in, if it is in one.
    pub fn window(&self) -> Option<crate::window::Window> {
        self.root().and_downcast()
    }

    /// Takes up the file's changing on disk while git was at work, unless it
    /// has been read anew since, as git is done.
    pub fn release_changes(&self) {
        let imp = self.imp();
        if imp.held.take() {
            let editor = self.clone();
            glib::spawn_future_local(async move { editor.changed().await });
        }
    }

    /// Reads the file anew, as git has changed it, unless that would lose
    /// edits not saved, or the file is gone.
    pub fn reload_if_clean(&self) {
        let imp = self.imp();
        let clean = if imp.banner.is_revealed() {
            imp.clean.get() && !imp.removed.get()
        } else {
            !imp.buffer.is_modified()
        };
        if clean && self.file().query_exists(gio::Cancellable::NONE) {
            // Read anew, the file's changing meanwhile needs no saying.
            imp.held.set(false);
            let editor = self.clone();
            glib::spawn_future_local(async move { editor.reload().await });
        }
    }

    /// Reads the file anew in place of the buffer's text, as one action to
    /// undo, keeping the cursor, and the view, where they were. A file that
    /// is gone meanwhile reads as empty, as one opened before it is made
    /// does.
    async fn reload(&self) {
        let imp = self.imp();
        let (text, etag) = match self.file().load_contents_future().await {
            Ok((bytes, etag)) => match text_of(&bytes) {
                Some(text) => (text.to_owned(), etag),
                None => return,
            },
            Err(err) if err.matches(gio::IOErrorEnum::NotFound) => (String::new(), None),
            Err(_) => return,
        };
        let (text, crlf) = without_crlf(&text);
        let buffer = &imp.buffer;
        // Editing only the lines that differ keeps the cursor and the view in
        // place, and unlike setting the text, can be undone.
        lsp::replace_all(buffer.upcast_ref(), &text);
        imp.crlf.set(crlf);
        imp.etag.replace(etag);
        self.keep_on_disk();
        buffer.set_modified(false);
        imp.banner.set_revealed(false);
        // As the file is as saved, its servers check it as they would then.
        for document in self.documents() {
            document.saved();
        }
    }

    /// Has the first of the file's servers that formats format it, if it
    /// answers in time and the text has not changed meanwhile. While an
    /// earlier server starts, none does, as it may format, and the file
    /// should be formatted one way.
    pub async fn format(&self) {
        let Some(document) = self.serving(Document::formats) else {
            return;
        };
        let view = &self.imp().view;
        let request = document.format(view.tab_width(), view.is_insert_spaces_instead_of_tabs());
        self.reformat(&document, request).await;
    }

    /// Has the first of the file's servers that formats part of a file
    /// format the selected text, as [`format`](Self::format) does the file.
    pub async fn format_selection(&self) {
        let imp = self.imp();
        let Some((start, end)) = imp.buffer.selection_bounds() else {
            return;
        };
        let Some(document) = self.serving(Document::formats_range) else {
            return;
        };
        let view = &imp.view;
        let request = document.format_range(
            &start,
            &end,
            view.tab_width(),
            view.is_insert_spaces_instead_of_tabs(),
        );
        self.reformat(&document, request).await;
    }

    /// Makes the edits that `request` of `document`'s server comes to, if
    /// it answers in time and the text has not changed meanwhile.
    async fn reformat(
        &self,
        document: &Document,
        request: impl Future<Output = Option<Vec<lsp_types::TextEdit>>>,
    ) {
        let imp = self.imp();
        let generation = imp.generation.get();
        let Ok(Some(edits)) = glib::future_with_timeout(FORMAT_TIMEOUT, request).await else {
            return;
        };
        if edits.is_empty() || imp.generation.get() != generation {
            return;
        }
        lsp::apply_edits(imp.buffer.upcast_ref(), document.encoding(), &edits);
    }

    /// Saves the buffer as `file`, which the editor edits from then on, or
    /// keeps its own file if saving fails.
    pub async fn save_as(&self, file: &gio::File) -> Result<(), glib::Error> {
        let imp = self.imp();
        self.wait_for_save().await;
        let (old, old_etag) = (self.file(), imp.etag.take());
        self.set_file(file);
        let result = self.save().await;
        if result.is_err() {
            imp.etag.replace(old_etag);
            self.set_file(&old);
        }
        result
    }

    async fn write(&self) -> Result<(), glib::Error> {
        let imp = self.imp();
        let buffer = &imp.buffer;
        let generation = imp.generation.get();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let chars = buffer.char_count();
        let mut contents = if imp.crlf.get() {
            with_crlf(&text).into()
        } else {
            text.clone()
        };
        let mut etag = imp.etag.borrow().clone();
        loop {
            match self
                .file()
                .replace_contents_future(
                    contents,
                    etag.as_deref(),
                    false,
                    gio::FileCreateFlags::NONE,
                )
                .await
            {
                Ok((_, new_etag)) => {
                    imp.etag.replace(new_etag);
                    imp.banner.set_revealed(false);
                    imp.on_disk.replace(Some((chars, text)));
                    // Edits made while writing are still unsaved, unless
                    // they come back to what was written.
                    if imp.generation.get() == generation {
                        buffer.set_modified(false);
                    } else {
                        self.unmark_if_unchanged();
                    }
                    return Ok(());
                }
                Err((returned, err)) if err.matches(gio::IOErrorEnum::WrongEtag) => {
                    if !self.confirm_overwrite().await {
                        return Err(glib::Error::new(
                            gio::IOErrorEnum::Cancelled,
                            "Save cancelled",
                        ));
                    }
                    contents = returned;
                    etag = None;
                }
                Err((_, err)) => return Err(err),
            }
        }
    }

    async fn confirm_overwrite(&self) -> bool {
        let dialog = adw::AlertDialog::new(
            Some("File Changed on Disk"),
            Some(&format!(
                "“{}” has changed. Saving will discard those changes.",
                display_name(&self.file())
            )),
        );
        dialog.add_responses(&[("cancel", "_Cancel"), ("overwrite", "_Overwrite")]);
        dialog.set_response_appearance("overwrite", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.choose_future(Some(self)).await == "overwrite"
    }
}

/// Marks a save under way while it lives, then wakes the saves waiting.
struct Saving<'a>(&'a Editor);

impl<'a> Saving<'a> {
    fn new(editor: &'a Editor) -> Self {
        editor.imp().saving.set(true);
        Self(editor)
    }
}

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        let imp = self.0.imp();
        imp.saving.set(false);
        for waiting in imp.waiting.take() {
            let _ = waiting.send(());
        }
    }
}

/// `bytes` as text, if they are UTF-8 without NULs, which binary files have.
fn text_of(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
}

/// Whether `text` starts as a JSON object does.
fn starts_as_object(text: &str) -> bool {
    text.trim_start().starts_with('{')
}

/// Whether a file named `name` is one of direnv's, which are Bash: an
/// `.envrc`, one beside it such as `.envrc.local`, or a `direnvrc`.
fn is_direnv(name: &std::path::Path) -> bool {
    name.to_str()
        .is_some_and(|name| name == ".envrc" || name.starts_with(".envrc.") || name == "direnvrc")
}

/// The language of a file named `name` holding `text`. Neither GIO nor
/// `GtkSourceView` knows direnv's files by name, and GIO takes any file
/// starting with `use`, as `use flake` does, for Rust, so those are shell
/// scripts. `GtkSourceView` takes every `.lock` file for TOML, as Cargo's
/// are, but those starting as JSON objects, such as Nix flakes', are JSON.
fn guess_language(name: Option<&std::path::Path>, text: &str) -> Option<sourceview::Language> {
    let languages = sourceview::LanguageManager::default();
    if name.is_some_and(is_direnv) {
        return languages.language("sh");
    }
    let (content_type, _) = gio::content_type_guess(name, text.as_bytes());
    let language = languages.guess_language(name, Some(&content_type));
    if language
        .as_ref()
        .is_some_and(|language| language.id() == "toml")
        && starts_as_object(text)
    {
        return languages.language("json");
    }
    language
}

/// `text` with its lines ended by `\n`, if they end in `\r\n`, as its
/// first line's ending decides, and whether they do.
fn without_crlf(text: &str) -> (Cow<'_, str>, bool) {
    let crlf = text
        .find('\n')
        .is_some_and(|end| text[..end].ends_with('\r'));
    if crlf {
        (Cow::Owned(text.replace("\r\n", "\n")), true)
    } else {
        (Cow::Borrowed(text), false)
    }
}

/// `text` with every line ended by `\r\n`, including lines pasted in with
/// that ending already.
fn with_crlf(text: &str) -> String {
    let mut result = String::with_capacity(text.len() + text.matches('\n').count());
    let mut rest = text;
    while let Some(end) = rest.find('\n') {
        let line = &rest[..end];
        result.push_str(line.strip_suffix('\r').unwrap_or(line));
        result.push_str("\r\n");
        rest = &rest[end + 1..];
    }
    result.push_str(rest);
    result
}

/// The place at `line` and `column`, counted from 0, in `buffer`, or as
/// near as it has: the end of the line, or of the text.
pub fn iter_at(buffer: &impl IsA<gtk::TextBuffer>, line: i32, column: i32) -> gtk::TextIter {
    let Some(mut iter) = buffer.iter_at_line(line) else {
        return buffer.end_iter();
    };
    iter.set_line_offset(column.clamp(0, line_end(&iter).line_offset()));
    iter
}

/// Where the line that `iter` is on ends, before its line break.
pub fn line_end(iter: &gtk::TextIter) -> gtk::TextIter {
    let mut end = *iter;
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    end
}

/// The text at `x`, `y` in `view`, by its own coordinates, if any is there.
pub fn iter_at_point(view: &sourceview::View, x: f64, y: f64) -> Option<gtk::TextIter> {
    #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
    let (x, y) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
    view.iter_at_location(x, y)
}

/// Acts on a click at `x`, `y` in `view`: a right-click moves the cursor
/// there, unless onto the selection, for the menu to act on; a Ctrl+click
/// follows the link there, or else goes to the definition there.
fn clicked(view: &sourceview::View, click: &gtk::GestureClick, x: f64, y: f64) {
    let button = click.current_button();
    let editor = view
        .ancestor(Editor::static_type())
        .and_downcast::<Editor>();
    let control = button == gdk::BUTTON_PRIMARY
        && (click.current_event_state()).contains(gdk::ModifierType::CONTROL_MASK);
    if control
        && let Some(editor) = &editor
        && let Some(iter) = iter_at_point(view, x, y)
        && crate::editor::links::follow_at(editor, &iter)
    {
        click.set_state(gtk::EventSequenceState::Claimed);
        view.completion().hide();
        return;
    }
    // Ctrl+click is a click as any other where its server finds no
    // definitions.
    let definition = control && editor.as_ref().is_some_and(Editor::finds_definitions);
    if button != gdk::BUTTON_SECONDARY && !definition {
        return;
    }
    let Some(iter) = iter_at_point(view, x, y) else {
        return;
    };
    let buffer = view.buffer();
    if definition {
        buffer.place_cursor(&iter);
        click.set_state(gtk::EventSequenceState::Claimed);
        view.completion().hide();
        view.grab_focus();
        view.activate_action("win.go-to-definition", None)
            .expect("views clicked in are in windows, which have it");
    } else {
        if !(buffer.selection_bounds()).is_some_and(|(start, end)| iter.in_range(&start, &end)) {
            buffer.place_cursor(&iter);
        }
        // For the menu to offer what can be done there.
        if let Some(editor) = editor {
            editor.menu_opening(&iter);
        }
    }
}

/// Copies the cursor's line to the clipboard, and if `cut`, deletes it, in
/// place of copying or cutting the selection, while there is none. The line
/// is copied with its line break, which one at the end of the text is given.
fn copy_line(view: &sourceview::View, cut: bool) {
    let buffer = view.buffer();
    if buffer.has_selection() {
        return;
    }
    let mut start = buffer.iter_at_mark(&buffer.get_insert());
    start.set_line_offset(0);
    let mut end = start;
    let text = if end.forward_line() {
        start.slice(&end).to_string()
    } else {
        let line = start.slice(&end);
        // The last line, cut with the line break before it, if any, for no
        // empty line to be left.
        if cut {
            start.backward_char();
        }
        format!("{line}\n")
    };
    view.clipboard().set_text(&text);
    if cut {
        buffer.begin_user_action();
        buffer.delete_interactive(&mut start, &mut end, view.is_editable());
        buffer.end_user_action();
    }
    let signal = if cut {
        "cut-clipboard"
    } else {
        "copy-clipboard"
    };
    view.stop_signal_emission_by_name(signal);
}

/// Has `menu`, the view's, show Ctrl+. as the shortcut to insert an emoji,
/// rather than Ctrl+;, the other that GTK takes, which it shows.
fn show_emoji_shortcut(menu: &gtk::PopoverMenu) {
    let Some(model) = menu.menu_model() else {
        return;
    };
    let sections = (0..model.n_items())
        .filter_map(|index| model.item_link(index, gio::MENU_LINK_SECTION))
        .filter_map(|section| section.downcast::<gio::Menu>().ok());
    for section in sections {
        for index in 0..section.n_items() {
            let action = section
                .item_attribute_value(
                    index,
                    gio::MENU_ATTRIBUTE_ACTION,
                    Some(glib::VariantTy::STRING),
                )
                .and_then(|action| action.get::<String>());
            if action.as_deref() == Some("misc.insert-emoji") {
                let item = gio::MenuItem::from_model(&section, index);
                item.set_attribute_value("accel", Some(&"<Control>period".to_variant()));
                section.remove(index);
                section.insert_item(index, &item);
                return;
            }
        }
    }
}

/// Scrolls `view` to show the cursor a third of the way down, and as far
/// left as it can be while still showing it, unless the selection shows
/// already.
fn scroll_to_selection(view: &sourceview::View) {
    let buffer = view.buffer();
    let visible = view.visible_rect();
    let shows = |mark: &gtk::TextMark| {
        let place = view.iter_location(&buffer.iter_at_mark(mark));
        place.x() >= visible.x()
            && place.y() >= visible.y()
            && place.x() + place.width() <= visible.x() + visible.width()
            && place.y() + place.height() <= visible.y() + visible.height()
    };
    let insert = buffer.get_insert();
    if shows(&insert) && shows(&buffer.selection_bound()) {
        return;
    }
    let cursor = view.iter_location(&buffer.iter_at_mark(&insert));
    let width = visible.width();
    // Aligning down aligns across too, here to the left edge, or else as far
    // right as the cursor is beyond the screen's width.
    let across = f64::from(cursor.x()) / f64::from((width - cursor.width()).max(1));
    view.scroll_to_mark(&insert, 0.0, true, across.min(1.0), 0.3);
}

#[cfg(test)]
mod tests {
    use adw::prelude::*;
    use gtk::{gio, glib};

    use super::{UNTITLED, is_direnv, starts_as_object, with_crlf};

    #[test]
    fn untitled_files_keep_their_names() {
        let name = "Untitled 2";
        let path = glib::Uri::escape_string(name, None, false);
        let file = gio::File::for_uri(&format!("{UNTITLED}:///{path}"));
        assert_eq!(crate::ui::display_name(&file), name);
        assert_eq!(file.uri_scheme().as_deref(), Some(UNTITLED));
        assert!(file.path().is_none());
    }

    #[test]
    fn json_lock_files_start_as_objects() {
        assert!(starts_as_object("{\n  \"nodes\": {}\n}"));
        assert!(starts_as_object("\n  {}"));
        assert!(!starts_as_object(
            "# This file is automatically @generated by Cargo.\n"
        ));
        assert!(!starts_as_object("[[package]]\nname = \"a\"\n"));
        assert!(!starts_as_object(""));
    }

    #[test]
    fn direnv_files_are_known_by_name() {
        for name in [".envrc", ".envrc.local", "direnvrc"] {
            assert!(is_direnv(std::path::Path::new(name)), "{name}");
        }
        for name in ["envrc", ".envrc~", "main.rs", ".env"] {
            assert!(!is_direnv(std::path::Path::new(name)), "{name}");
        }
    }

    #[test]
    fn crlf_endings_are_not_doubled() {
        assert_eq!(with_crlf("a\nb\r\nc"), "a\r\nb\r\nc");
        assert_eq!(with_crlf("a\n\n"), "a\r\n\r\n");
        assert_eq!(with_crlf("a\r"), "a\r");
        assert_eq!(with_crlf(""), "");
    }
}
