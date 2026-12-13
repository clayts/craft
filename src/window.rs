//! A project window: the sidebar beside tabs of editors and images, under a
//! header bar.

pub mod edits;
pub mod goto;
pub mod history;
pub mod moving;
pub mod quick_open;
pub mod recent;
pub mod references;
pub mod rename;

use std::path::PathBuf;

use adw::prelude::*;
use adw::subclass::prelude::*;
use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, OptionFuture};
use gtk::{gio, glib};
use lsp_types::{Diagnostic, WorkspaceEdit};

use crate::diff::{self, Diff};
use crate::editor::Editor;
use crate::lsp::{self, Document, Encoding, Origin};
use crate::sidebar::file_tree;
use crate::sidebar::notices::Notices;
use crate::sidebar::{self, Sidebar};
use crate::ui::{details, display_name, location};
use crate::viewer::Viewer;

mod imp {
    use std::cell::{Cell, OnceCell, RefCell};

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gio, glib};

    use super::{
        ACTIONS, CAPTURED, Listener, Tab, main_menu, open_recent, shortcuts, wrap_lines, wrap_mode,
    };
    use crate::editor::Editor;
    use crate::lsp;
    use crate::sidebar::Sidebar;
    use crate::sidebar::diagnostics::Diagnostics;
    use crate::sidebar::git::Git;
    use crate::sidebar::search::Search;
    use crate::sidebar::steady::Steady;
    use crate::ui::calls;

    #[derive(Default)]
    pub struct Window {
        pub(super) project: RefCell<Option<gio::File>>,
        pub(super) toasts: adw::ToastOverlay,
        /// The file tree, finding and replacing, and what is found wrong.
        pub(super) sidebar: OnceCell<Sidebar>,
        pub(super) search: Search,
        pub(super) git: Git,
        /// The selected tab's name and folder, or the window's title.
        pub(super) title: adw::WindowTitle,
        /// The button showing or hiding the sidebar, in the header bar.
        pub(super) sidebar_button: gtk::ToggleButton,
        /// Where the window has been, to go back and forward to, by these
        /// buttons in the header bar.
        pub(super) history: super::history::History,
        pub(super) back_button: gtk::Button,
        pub(super) forward_button: gtk::Button,
        pub(super) tabs: adw::TabView,
        pub(super) servers: lsp::Servers,
        pub(super) diagnostics: Diagnostics,
        /// Whether any language server is running.
        pub(super) running: Cell<bool>,
        /// How many of git's tasks are at work on files, while which editors
        /// hold off saying that their files changed.
        pub(super) holds: Cell<u32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "CraftWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            for &(name, activate, _) in ACTIONS {
                klass.install_action(name, None, move |win, _, _| activate(win));
            }
            klass.install_property_action("win.fullscreen", "fullscreened");
            for (name, accel) in shortcuts() {
                let (key, modifiers) = gtk::accelerator_parse(accel).expect("shortcuts parse");
                klass.add_binding_action(key, modifiers, name);
            }
        }
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_title(Some("Craft"));
            obj.set_default_size(1000, 700);

            // The tab bar shows only while there are several tabs, as in
            // GNOME's text editor.
            let tab_bar = adw::TabBar::builder()
                .view(&self.tabs)
                .css_classes(["inline"])
                .build();
            self.tabs.set_vexpand(true);
            let tabs = gtk::Box::new(gtk::Orientation::Vertical, 0);
            tabs.append(&tab_bar);
            tabs.append(&self.tabs);

            // The header bar is over the tabs alone, the sidebar taking the
            // window's whole height beside them. The tabs keep their width
            // as the sidebar slides, rather than laying out their text anew
            // at every step.
            let content = adw::ToolbarView::builder()
                .content(&Steady::new(&tabs))
                .css_classes(["editors"])
                .build();
            let sidebar = Sidebar::new(
                &content,
                &self.search,
                self.git.widget(),
                self.diagnostics.widget(),
                glib::clone!(
                    #[weak]
                    obj,
                    move |page| obj.choose_page(page)
                ),
            );
            content.add_top_bar(&self.header(&sidebar));
            self.toasts.set_child(Some(sidebar.widget()));
            self.sidebar
                .set(sidebar)
                .unwrap_or_else(|_| unreachable!("the sidebar is made once"));
            obj.set_content(Some(&self.toasts));

            obj.add_action(&wrap_lines(&obj));
            obj.add_action(&open_recent(&obj));
            self.connect_tabs();
            super::history::connect(&obj);
            // Shortcuts that text views would take for themselves, as they
            // take Ctrl+Enter to start a line, are the window's first.
            let captured = gtk::ShortcutController::new();
            captured.set_propagation_phase(gtk::PropagationPhase::Capture);
            for (name, accel) in shortcuts().filter(|(name, _)| CAPTURED.contains(name)) {
                captured.add_shortcut(gtk::Shortcut::new(
                    gtk::ShortcutTrigger::parse_string(accel),
                    Some(gtk::NamedAction::new(name)),
                ));
            }
            obj.add_controller(captured);
            for error in crate::take_config_errors() {
                obj.failed("config.toml", &error);
            }
            let notices = self.diagnostics.notices();
            notices.rows().connect_items_changed(glib::clone!(
                #[weak]
                obj,
                move |_, _, _, _| obj.update_diagnostics()
            ));
            self.servers.listen(Listener {
                window: obj.downgrade(),
                notices: notices.clone(),
            });
            // Files may have changed elsewhere, such as in a terminal, while
            // the window was not active.
            obj.connect_is_active_notify(|obj| {
                if obj.is_active() {
                    obj.refresh_changes();
                }
            });
            obj.update_state();
            obj.update_title();
        }

        fn dispose(&self) {
            self.servers.shutdown();
        }
    }

    impl Window {
        /// Keeps the window in step with its tabs: their editors join its
        /// servers, unsaved changes are asked about before closing, and the
        /// page, the title and the actions follow them.
        fn connect_tabs(&self) {
            let obj = self.obj();
            // These would take Ctrl+Home/End, with or without Shift, from text.
            self.tabs.remove_shortcuts(
                adw::TabViewShortcuts::CONTROL_HOME
                    | adw::TabViewShortcuts::CONTROL_END
                    | adw::TabViewShortcuts::CONTROL_SHIFT_HOME
                    | adw::TabViewShortcuts::CONTROL_SHIFT_END,
            );

            self.tabs.connect_page_attached(glib::clone!(
                #[weak]
                obj,
                // Editors dragged in from another window join this one's
                // servers too.
                move |_, page, _| {
                    if let Some(editor) = Tab::of(page).editor() {
                        obj.imp().servers.attach(editor);
                        editor.view().set_wrap_mode(wrap_mode(obj.wraps_lines()));
                        // What it held off saying in another window, it says
                        // now, unless git is at work for this one too.
                        if !obj.holds_changes() {
                            editor.release_changes();
                        }
                    }
                }
            ));
            self.tabs.connect_close_page(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |tabs, page| {
                    let Some(editor) = Tab::of(page).into_editor().filter(Editor::is_modified)
                    else {
                        return glib::Propagation::Proceed;
                    };
                    let (tabs, page) = (tabs.clone(), page.clone());
                    glib::spawn_future_local(async move {
                        tabs.close_page_finish(&page, obj.confirm_close(&[editor]).await);
                    });
                    glib::Propagation::Stop
                }
            ));
            self.tabs.connect_selected_page_notify(glib::clone!(
                #[weak]
                obj,
                move |_| {
                    obj.imp().search.set_editor(obj.current_editor());
                    obj.update_title();
                    obj.update_actions();
                }
            ));
            self.tabs
                .connect_n_pages_notify(calls(&*obj, super::Window::update_state));
        }

        /// The header bar: a button showing or hiding the sidebar of
        /// `split_view`, a new-file button, buttons to go back and forward,
        /// the title and the main menu.
        fn header(&self, sidebar: &Sidebar) -> adw::HeaderBar {
            let split_view = sidebar.widget();
            let button = &self.sidebar_button;
            button.set_icon_name("sidebar-show-symbolic");
            button.set_tooltip_text(Some("Toggle Sidebar"));
            button.set_action_name(Some("win.toggle-sidebar"));
            // Pressed while the sidebar shows, however it came to.
            split_view
                .bind_property("show-sidebar", button, "active")
                .sync_create()
                .build();
            let new_file = gtk::Button::builder()
                .icon_name("tab-new-symbolic")
                .tooltip_text("New File")
                .action_name("win.new-file")
                .build();
            let menu = gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .tooltip_text("Main Menu")
                .menu_model(&main_menu())
                .primary(true)
                .build();
            // With the most pressing of the sidebar's badges over its corner,
            // shown as the button is.
            let badged = gtk::Overlay::builder().child(button).build();
            badged.add_overlay(sidebar.summary());
            button
                .bind_property("visible", &badged, "visible")
                .sync_create()
                .build();
            let header = adw::HeaderBar::builder().title_widget(&self.title).build();
            super::history::set_up_buttons(&self.back_button, &self.forward_button);
            header.pack_start(&badged);
            header.pack_start(&new_file);
            header.pack_start(&self.back_button);
            header.pack_start(&self.forward_button);
            header.pack_end(&menu);
            header
        }
    }

    impl WidgetImpl for Window {}

    impl WindowImpl for Window {
        fn close_request(&self) -> glib::Propagation {
            let obj = self.obj();
            let modified: Vec<Editor> = obj.editors().filter(Editor::is_modified).collect();
            if modified.is_empty() {
                return self.parent_close_request();
            }
            if obj.visible_dialog().is_none() {
                let obj = obj.clone();
                glib::spawn_future_local(async move {
                    if obj.confirm_close(&modified).await {
                        obj.destroy();
                    }
                });
            }
            glib::Propagation::Stop
        }
    }

    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

/// Holds off the editors of the windows open as it was made saying that
/// their files changed on disk, while git is at work on files, until it is
/// dropped, whatever becomes of git's work.
#[must_use]
pub struct Hold(Vec<glib::WeakRef<Window>>);

impl Drop for Hold {
    fn drop(&mut self) {
        for win in self.0.iter().filter_map(glib::WeakRef::upgrade) {
            win.release_changes();
        }
    }
}

impl Window {
    pub fn new(app: &impl IsA<gtk::Application>) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    /// The project folder, if there is one.
    pub fn project(&self) -> Option<gio::File> {
        self.imp().project.borrow().clone()
    }

    pub fn set_project(&self, root: &gio::File) {
        let imp = self.imp();
        imp.project.replace(Some(root.clone()));
        recent::add_folder(root);
        imp.servers.set_root(root, self.editors());
        let tree = file_tree::new(
            root,
            glib::clone!(
                #[weak(rename_to = win)]
                self,
                move |file| win.visit_file(file)
            ),
            // Files moved, made or removed elsewhere, such as by a script,
            // change what git says, though the window stays active.
            glib::clone!(
                #[weak(rename_to = win)]
                self,
                move || win.imp().git.refresh_soon()
            ),
        );
        imp.search.set_root(root);
        imp.git.set_root(root);
        self.set_title(Some(&display_name(root)));
        self.update_title();
        self.update_state();
        self.sidebar().set_files(&tree);
    }

    /// Opens `files` in order, however long each takes to read, focusing
    /// each in turn.
    pub fn open_files(&self, files: Vec<gio::File>) {
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            for file in files {
                if let Some(tab) = Self::open_tab(&win, file, false).await {
                    tab.widget().grab_focus();
                }
            }
        });
    }

    /// Shows `file`, as [`Self::visit`] does, and focuses it.
    pub fn visit_file(&self, file: gio::File) {
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            if let Some(tab) = Self::open_tab(&win, file, true).await {
                tab.widget().grab_focus();
            }
        });
    }

    /// Selects the tab editing `file`, reading the file into a new tab first
    /// if need be. Returns its editor, unless it is an image, which is shown,
    /// not edited.
    pub async fn open(win: &glib::WeakRef<Self>, file: gio::File) -> Option<Editor> {
        Self::open_tab(win, file, false).await?.into_editor()
    }

    /// As [`Self::open`], but a new tab takes the place of the selected one
    /// if that is untouched: never changed or saved.
    pub async fn visit(win: &glib::WeakRef<Self>, file: gio::File) -> Option<Editor> {
        Self::open_tab(win, file, true).await?.into_editor()
    }

    async fn open_tab(win: &glib::WeakRef<Self>, file: gio::File, visiting: bool) -> Option<Tab> {
        let selected = win.upgrade()?.current_tab();
        if let Some(tab) = win.upgrade()?.select(&file) {
            return Some(tab);
        }
        // An image by its name, unless it cannot be decoded, as an SVG file
        // cannot without librsvg, or any file that is not text but is one.
        let viewed = if Viewer::shows(&file) {
            Viewer::open(file.clone()).await.ok()
        } else {
            None
        };
        let result = if let Some(viewer) = viewed {
            Ok(Tab::Viewer(viewer))
        } else {
            match Editor::open(file.clone()).await {
                Err(err) if err.matches(gio::IOErrorEnum::InvalidData) => {
                    (Viewer::open(file.clone()).await.map(Tab::Viewer)).map_err(|_| err)
                }
                result => result.map(Tab::Editor),
            }
        };
        let win = win.upgrade()?;
        match result {
            // The same file may have been opened while this one was read.
            Ok(tab) => Some(win.select(&file).unwrap_or_else(|| {
                // Files opened outside any project are offered again later.
                if win.project().is_none() {
                    recent::add_file(&file);
                }
                // Unless another tab has been selected meanwhile.
                // A new document, never typed in, gives way whenever.
                let replaced = win.current_tab().filter(|current| {
                    current.is_blank()
                        || (visiting
                            && selected.as_ref() == Some(current)
                            && current.is_untouched())
                });
                history::leave(&win);
                win.add(&tab);
                if let Some(replaced) = replaced {
                    let tabs = &win.imp().tabs;
                    let page = tabs.page(replaced.widget());
                    tabs.reorder_page(&tabs.page(tab.widget()), tabs.page_position(&page));
                    tabs.close_page(&page);
                }
                tab
            })),
            Err(err) => {
                win.report("open", &file, &err);
                None
            }
        }
    }

    fn add(&self, tab: &Tab) {
        let tabs = &self.imp().tabs;
        let widget = tab.widget();
        let page = tabs.append(widget);
        widget
            .bind_property("title", &page, "title")
            .sync_create()
            .build();
        page.set_tooltip(&tooltip(tab));
        // Its title changes as it is edited or saved, in whichever window it
        // is by then.
        widget.connect_notify_local(Some("title"), |widget, _| {
            if let Some(win) = widget.root().and_downcast::<Self>() {
                win.update_title();
            }
        });
        // Moved, or saved as another file, which may be in another language,
        // for another server.
        widget.connect_notify_local(Some("file"), |widget, _| {
            let Some(win) = widget.root().and_downcast::<Self>() else {
                return;
            };
            let imp = win.imp();
            let tab = Tab::of_widget(widget);
            imp.tabs.page(widget).set_tooltip(&tooltip(&tab));
            if let Some(editor) = tab.editor() {
                imp.servers.attach(editor);
                imp.search.set_editor(win.current_editor());
            }
        });
        tabs.set_selected_page(&page);
    }

    /// Shows the selected tab's name in the header bar, with the folder its
    /// file is in, or while there is no tab, the window's title.
    fn update_title(&self) {
        let title = &self.imp().title;
        if let Some(tab) = self.current_tab() {
            title.set_title(&tab.title());
            title.set_subtitle(&folder(&tab));
        } else {
            title.set_title(&self.title().unwrap_or_default());
            title.set_subtitle("");
        }
    }

    /// Opens a new document in a tab of its own, named Untitled, or while
    /// another is, Untitled 2, and so on.
    fn new_file(&self) {
        let taken: Vec<String> = (self.editors())
            .filter(Editor::is_untitled)
            .map(|editor| display_name(&editor.file()))
            .collect();
        // One of as many names as there are taken, and one more, is free.
        let name = (1..=taken.len() + 1)
            .map(|n| match n {
                1 => "Untitled".to_owned(),
                n => format!("Untitled {n}"),
            })
            .find(|name| !taken.contains(name))
            .expect("there are names to spare");
        let editor = Editor::untitled(&name);
        self.add(&Tab::Editor(editor.clone()));
        editor.grab_focus();
    }

    /// Selects the tab showing `file`, if there is one, but for its changes.
    fn select(&self, file: &gio::File) -> Option<Tab> {
        let tabs = &self.imp().tabs;
        let tab =
            (self.tabs()).find(|tab| !matches!(tab, Tab::Diff(_)) && tab.file().equal(file))?;
        tabs.set_selected_page(&tabs.page(tab.widget()));
        Some(tab)
    }

    /// Shows the changes to `file` that `target` picks: in the tab showing
    /// them, if there is one, or else in the selected tab, if it shows other
    /// changes, or else in a new tab.
    pub fn show_diff(&self, file: &gio::File, target: diff::Target) {
        let tabs = &self.imp().tabs;
        let shown = self.tabs().find_map(|tab| match tab {
            Tab::Diff(diff) if diff.shows(file) => Some(diff),
            _ => None,
        });
        if let Some(diff) = shown {
            tabs.set_selected_page(&tabs.page(&diff));
            diff.retarget(file, target);
        } else if let Some(Tab::Diff(diff)) = self.current_tab() {
            diff.retarget(file, target);
        } else {
            self.add(&Tab::Diff(Diff::new(file, target)));
        }
    }

    /// Has the editors of every window hold off saying that their files
    /// changed on disk, as git is about to change them, until the hold is
    /// dropped, once [`Self::files_changed`] has said what it changed.
    pub fn hold_changes(&self) -> Hold {
        let windows = self.siblings();
        for win in &windows {
            let holds = &win.imp().holds;
            holds.set(holds.get() + 1);
        }
        Hold(windows.iter().map(ObjectExt::downgrade).collect())
    }

    /// Whether git is at work on files, so that this window's editors hold
    /// off saying that their files changed.
    pub fn holds_changes(&self) -> bool {
        self.imp().holds.get() > 0
    }

    /// Ends a hold on the editors' saying that their files changed: once no
    /// hold is left, they say so of the files that changed meanwhile and
    /// were not read anew.
    fn release_changes(&self) {
        let holds = &self.imp().holds;
        holds.set(holds.get().saturating_sub(1));
        if holds.get() == 0 {
            for editor in self.editors() {
                editor.release_changes();
            }
        }
    }

    /// Takes up git's changing the files at `paths` on disk, in every window:
    /// the editors holding them as they were read them anew, unless that
    /// would lose edits, and the language servers hear of them, for what they
    /// find wrong to be found anew: this window's, and another's of those in
    /// its project or open in it.
    pub fn files_changed(&self, paths: &[PathBuf]) {
        for win in self.siblings() {
            if win == *self {
                win.take_up_changes(paths, true);
                continue;
            }
            let open: Vec<PathBuf> = (win.editors())
                .filter_map(|editor| editor.file().path())
                .collect();
            let root = win.project().and_then(|project| project.path());
            let theirs: Vec<PathBuf> = (paths.iter())
                .filter(|path| {
                    root.as_ref().is_some_and(|root| path.starts_with(root)) || open.contains(path)
                })
                .cloned()
                .collect();
            win.take_up_changes(&theirs, false);
        }
    }

    /// Takes up git's changing the files at `paths` on disk in this window,
    /// as [`Self::files_changed`] does, telling the servers even of no files
    /// if `told`, for them to check anew what they check on save.
    fn take_up_changes(&self, paths: &[PathBuf], told: bool) {
        for editor in self.editors() {
            if editor
                .file()
                .path()
                .is_some_and(|path| paths.contains(&path))
            {
                editor.reload_if_clean();
            }
        }
        if told || !paths.is_empty() {
            self.imp().servers.files_changed(paths);
        }
    }

    /// Has git's page in the sidebar and the tabs showing changes ask git
    /// again what has changed, as it may have.
    pub fn refresh_changes(&self) {
        self.imp().git.refresh();
        self.refresh_diffs();
    }

    /// Has the tabs showing changes ask git for them again, as they may have
    /// changed.
    pub fn refresh_diffs(&self) {
        for tab in self.tabs() {
            if let Tab::Diff(diff) = tab {
                diff.reload();
            }
        }
    }

    /// Whether the window's editors wrap long lines.
    fn wraps_lines(&self) -> bool {
        (self.lookup_action("wrap-lines"))
            .and_then(|action| action.state())
            .and_then(|state| state.get())
            .unwrap_or(crate::config::get().editor.wrap_lines)
    }

    /// The tab editing `file`, if there is one.
    pub fn editor_for(&self, file: &gio::File) -> Option<Editor> {
        self.editors().find(|editor| editor.file().equal(file))
    }

    /// The selected tab's editor, unless it shows an image.
    pub fn current_editor(&self) -> Option<Editor> {
        self.current_tab()?.into_editor()
    }

    fn current_tab(&self) -> Option<Tab> {
        self.imp().tabs.selected_page().map(|page| Tab::of(&page))
    }

    /// The tabs' editors, leaving out those of images.
    pub fn editors(&self) -> impl Iterator<Item = Editor> + '_ {
        self.tabs().filter_map(Tab::into_editor)
    }

    fn tabs(&self) -> impl Iterator<Item = Tab> + '_ {
        let tabs = &self.imp().tabs;
        (0..tabs.n_pages()).map(|i| Tab::of(&tabs.nth_page(i)))
    }

    /// Asks for files to open, opening those chosen in tabs.
    fn open_file(&self) {
        let win = self.downgrade();
        gtk::FileDialog::builder()
            .title("Open File")
            .build()
            .open_multiple(Some(self), gio::Cancellable::NONE, move |result| {
                let Some(win) = win.upgrade() else { return };
                match result {
                    Ok(files) => {
                        win.open_files(
                            (files.iter::<gio::File>()).filter_map(Result::ok).collect(),
                        );
                    }
                    Err(err) if !err.matches(gtk::DialogError::Dismissed) => {
                        win.toast(&format!("Could not open file: {}", err.message()));
                    }
                    Err(_) => {}
                }
            });
    }

    fn open_folder(&self) {
        let win = self.downgrade();
        gtk::FileDialog::builder()
            .title("Open Folder")
            .build()
            .select_folder(Some(self), gio::Cancellable::NONE, move |result| {
                let Some(win) = win.upgrade() else { return };
                match result {
                    Ok(folder) => win.open_project(&folder),
                    Err(err) if !err.matches(gtk::DialogError::Dismissed) => {
                        win.toast(&format!("Could not open folder: {}", err.message()));
                    }
                    Err(_) => {}
                }
            });
    }

    /// Opens `folder` as the project in this window, in place of any other,
    /// unless it is the project already. The tabs open stay, but for new
    /// documents never changed.
    pub fn open_project(&self, folder: &gio::File) {
        if self.project().is_some_and(|project| project.equal(folder)) {
            // Still the latest opened.
            recent::add_folder(folder);
        } else {
            self.set_project(folder);
        }
        let tabs = &self.imp().tabs;
        for tab in self.tabs().filter(Tab::is_blank).collect::<Vec<_>>() {
            tabs.close_page(&tabs.page(tab.widget()));
        }
        self.present();
    }

    /// Saves the selected tab, asking where if `choose` says so or it is new.
    fn save(&self, choose: bool) {
        let Some(editor) = self.current_editor() else {
            return;
        };
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            if let Some(win) = win.upgrade() {
                win.save_editor(&editor, choose).await;
            }
        });
    }

    /// Saves every tab with unsaved changes, one after another, asking where
    /// for each new document.
    fn save_all(&self) {
        let editors: Vec<Editor> = self.editors().filter(Editor::is_modified).collect();
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            for editor in editors {
                let Some(win) = win.upgrade() else {
                    return;
                };
                win.save_editor(&editor, false).await;
            }
        });
    }

    /// Saves `editor`, asking where if `choose` says so or it is new, and
    /// says why if it cannot. Returns whether it saved.
    async fn save_editor(&self, editor: &Editor, choose: bool) -> bool {
        let (file, result) = if choose || editor.is_untitled() {
            let Some(file) = self.choose_file(editor).await else {
                return false;
            };
            let result = editor.save_as(&file).await;
            if result.is_ok() {
                self.close_others(editor);
            }
            (file, result)
        } else {
            (editor.file(), editor.save().await)
        };
        if let Err(err) = &result {
            self.report("save", &file, err);
        }
        // What git says has changed, as it may have.
        self.refresh_changes();
        result.is_ok()
    }

    /// Asks where to save `editor`, beside its file, or for a new document,
    /// in the project. Returns the file chosen, if any.
    async fn choose_file(&self, editor: &Editor) -> Option<gio::File> {
        let dialog = gtk::FileDialog::builder().title("Save As").build();
        if editor.is_untitled() {
            dialog.set_initial_name(Some(&display_name(&editor.file())));
            dialog.set_initial_folder(self.project().as_ref());
        } else {
            dialog.set_initial_file(Some(&editor.file()));
        }
        match dialog.save_future(Some(self)).await {
            Ok(file) => Some(file),
            Err(err) => {
                if !err.matches(gtk::DialogError::Dismissed) {
                    self.toast(&format!("Could not save: {}", err.message()));
                }
                None
            }
        }
    }

    /// Goes to the definition of what is at the cursor, if the file's server
    /// finds definitions.
    fn go_to_definition(&self) {
        let Some(editor) = self.current_editor().filter(Editor::finds_definitions) else {
            return;
        };
        let document = editor.serving(Document::finds_definitions);
        let request = (document.as_ref()).map(|document| document.definition(&editor.cursor()));
        let encoding = document.map_or(Encoding::Utf16, |document| document.encoding());
        self.go_to(request, encoding, "No definition found");
    }

    /// Goes to where the type of what is at the cursor is defined.
    fn go_to_type_definition(&self) {
        let Some(editor) = self.current_editor() else {
            return;
        };
        let Some(document) = editor.serving(Document::finds_type_definitions) else {
            self.toast("No language server to find types with");
            return;
        };
        let request = document.type_definitions(&editor.cursor());
        let request = async move {
            let location = request.await.into_iter().next()?;
            Some((
                gio::File::for_uri(location.uri.as_str()),
                location.range.start,
            ))
        };
        self.go_to(
            Some(request),
            document.encoding(),
            "No type definition found",
        );
    }

    /// Goes to the file and position that `request` finds, or says `none`
    /// if it finds none.
    fn go_to(
        &self,
        request: Option<impl Future<Output = Option<(gio::File, lsp_types::Position)>> + 'static>,
        encoding: Encoding,
        none: &'static str,
    ) {
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            match OptionFuture::from(request).await.flatten() {
                Some((file, position)) => {
                    if let Some(win) = win.upgrade() {
                        history::leave(&win);
                    }
                    if let Some(editor) = Self::visit(&win, file).await {
                        editor.goto(position, encoding);
                    }
                }
                None => {
                    if let Some(win) = win.upgrade() {
                        win.toast(none);
                    }
                }
            }
        });
    }

    /// Has the selected tab's server format its file.
    fn format(&self) {
        if let Some(editor) = self.current_editor() {
            glib::spawn_future_local(async move { editor.format().await });
        }
    }

    /// Has the selected tab's server format the text selected in it.
    fn format_selection(&self) {
        if let Some(editor) = self.current_editor() {
            glib::spawn_future_local(async move { editor.format_selection().await });
        }
    }

    /// Closes the selected tab, or the window, asking first about unsaved
    /// changes, if it is the last tab or there are none.
    fn close_tab(&self) {
        let tabs = &self.imp().tabs;
        match tabs.selected_page() {
            Some(page) if tabs.n_pages() > 1 => tabs.close_page(&page),
            _ => self.close(),
        }
    }

    fn sidebar(&self) -> &Sidebar {
        self.imp().sidebar.get().expect("windows have sidebars")
    }

    /// Shows on the Git toggle how many files have `changed`.
    pub fn show_changes(&self, changed: usize) {
        self.sidebar().set_changes(changed);
    }

    /// Shows or hides the sidebar, with the page it showed last.
    fn toggle_sidebar(&self) {
        let sidebar = self.sidebar();
        if sidebar.shown().is_some() {
            self.hide_sidebar();
        } else {
            sidebar.set_visible(true);
        }
    }

    /// Shows the sidebar's `page`, as its button was pressed, or hides the
    /// sidebar if the page shows already. The find page takes the focus.
    fn choose_page(&self, page: &str) {
        let sidebar = self.sidebar();
        if sidebar.shown().as_deref() == Some(page) {
            self.hide_sidebar();
            return;
        }
        sidebar.show(page);
        if page == sidebar::SEARCH {
            self.imp().search.focus_entry();
        }
    }

    /// Hides the sidebar, giving its focus to the selected tab, rather than
    /// to the header bar's first button, as GTK would.
    fn hide_sidebar(&self) {
        let sidebar = self.sidebar();
        if sidebar.has_focus(self)
            && let Some(tab) = self.current_tab()
        {
            tab.widget().grab_focus();
        }
        sidebar.set_visible(false);
    }

    /// Shows the find page, and the sidebar, to be hidden again as the page
    /// closes, if it was hidden.
    pub fn show_search(&self) {
        self.sidebar().show_search();
    }

    /// Closes the find page for the file tree, hiding the sidebar again if
    /// only the page showed it, or there is no file tree.
    pub fn close_search(&self) {
        self.sidebar().close_search();
    }

    /// Asks whether to save `editors` before closing them, saving them if so.
    /// Returns whether to go ahead and close.
    async fn confirm_close(&self, editors: &[Editor]) -> bool {
        let body = match editors {
            [editor] => format!("“{}” has unsaved changes.", display_name(&editor.file())),
            _ => format!("{} files have unsaved changes.", editors.len()),
        };
        let dialog = adw::AlertDialog::new(Some("Save Changes?"), Some(&body));
        dialog.add_responses(&[
            ("cancel", "_Cancel"),
            ("discard", "_Discard"),
            ("save", "_Save"),
        ]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        match dialog.choose_future(Some(self)).await.as_str() {
            "discard" => true,
            "save" => {
                for editor in editors {
                    if !self.save_editor(editor, false).await {
                        return false;
                    }
                }
                editors.iter().all(|editor| !editor.is_modified())
            }
            _ => false,
        }
    }

    /// Enables the actions that apply, and opens a new document while there
    /// is nothing else to show.
    fn update_state(&self) {
        let imp = self.imp();
        let has_tabs = imp.tabs.n_pages() > 0;
        let has_project = imp.project.borrow().is_some();
        self.action_set_enabled("win.save-all", has_tabs);
        self.update_actions();
        self.action_set_enabled("win.find-in-project", has_project);
        self.action_set_enabled("win.quick-open", has_project);
        self.action_set_enabled("win.replace-in-project", has_project);
        // Without tabs or a project, the sidebar has nothing to show.
        let has_sidebar = has_tabs || has_project;
        self.action_set_enabled("win.toggle-sidebar", has_sidebar);
        imp.sidebar_button.set_visible(has_sidebar);
        self.sidebar().set_pages(has_sidebar, has_project);
        if !has_sidebar {
            // Later, as the last tab may be closing still, unless something
            // has been opened meanwhile, or the window has been closed.
            let win = self.downgrade();
            glib::idle_add_local_once(move || {
                let Some(win) = win.upgrade() else { return };
                let imp = win.imp();
                if imp.tabs.n_pages() == 0
                    && imp.project.borrow().is_none()
                    && win.application().is_some()
                {
                    win.new_file();
                }
            });
        }
    }

    /// Enables the actions on text while the selected tab edits text, rather
    /// than showing an image.
    fn update_actions(&self) {
        let editing = self.current_editor().is_some();
        for action in [
            "win.save",
            "win.save-as",
            "win.go-to-definition",
            "win.go-to-type-definition",
            "win.find-implementations",
            "win.format",
            "win.format-selection",
            "win.grow-selection",
            "win.shrink-selection",
            "win.go-to-line",
            "win.rename",
            "win.find-references",
            "win.find",
            "win.replace",
            "win.find-next",
            "win.find-previous",
        ] {
            self.action_set_enabled(action, editing);
        }
    }

    /// Has the tabs in every window that show `old`, or a file in it, follow
    /// it to `new`, and git's pages say what that changed.
    pub fn moved(&self, old: &gio::File, new: &gio::File) {
        for win in self.siblings() {
            history::moved(&win, old, new);
            for tab in win.tabs() {
                let file = tab.file();
                if file.equal(old) {
                    tab.set_file(new);
                } else if let Some(path) = old.relative_path(&file) {
                    tab.set_file(&new.resolve_relative_path(path));
                }
            }
        }
        self.files_came_or_went();
    }

    /// Has git's page in every window, and the tabs showing changes, ask git
    /// again what has changed, as a file was made, moved or trashed.
    pub fn files_came_or_went(&self) {
        for win in self.siblings() {
            win.refresh_changes();
        }
    }

    /// Moves `file` to the trash, closing the tabs in every window that edit
    /// it, or a file in it, but for those with unsaved changes, which saving
    /// puts back, and has git's pages say what that changed.
    pub async fn trash(&self, file: &gio::File) -> Result<(), glib::Error> {
        file.trash_future(glib::Priority::DEFAULT).await?;
        self.close_where(|tab| {
            let own = tab.file();
            own.equal(file) || own.has_prefix(file)
        });
        self.files_came_or_went();
        Ok(())
    }

    /// Closes the other tabs, in every window, editing the file that `editor`
    /// was just saved as.
    fn close_others(&self, editor: &Editor) {
        let file = editor.file();
        self.close_where(|other| other.editor() != Some(editor) && other.file().equal(&file));
    }

    /// Closes the tabs in every window that `closes` picks, but for those with
    /// unsaved changes.
    fn close_where(&self, closes: impl Fn(&Tab) -> bool) {
        for win in self.siblings() {
            let tabs = &win.imp().tabs;
            let closing: Vec<Tab> = (win.tabs())
                .filter(|tab| closes(tab) && !tab.is_modified())
                .collect();
            for tab in closing {
                tabs.close_page(&tabs.page(tab.widget()));
            }
        }
    }

    /// The application's windows, this one among them.
    pub fn siblings(&self) -> Vec<Self> {
        (self.application().map(|app| app.windows()))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|win| win.downcast().ok())
            .collect()
    }

    /// Says that `action` failed on `file`, unless the user cancelled it.
    pub fn report(&self, action: &str, file: &gio::File, err: &glib::Error) {
        if !err.matches(gio::IOErrorEnum::Cancelled) {
            self.toast(&format!(
                "Could not {action} “{}”: {}",
                display_name(file),
                err.message()
            ));
        }
    }

    /// Opens the first of [`TERMINALS`] found in the project's folder, or the
    /// selected tab's, or else the home folder.
    fn launch_terminal(&self) {
        let folder = (self.project())
            .or_else(|| {
                (self.current_tab())
                    .filter(|tab| !tab.is_untitled())
                    .and_then(|tab| tab.file().parent())
            })
            .and_then(|folder| folder.path())
            .unwrap_or_else(glib::home_dir);
        let Some((program, command)) = TERMINALS.iter().find_map(|command| {
            glib::find_program_in_path(command[0]).map(|program| (program, command))
        }) else {
            self.toast("No terminal found");
            return;
        };
        let place = folder.to_string_lossy();
        let args: Vec<std::ffi::OsString> = std::iter::once(program.into_os_string())
            .chain(
                command[1..]
                    .iter()
                    .map(|arg| arg.replace("{}", &place).into()),
            )
            .collect();
        let args: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsString::as_os_str).collect();
        let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
        launcher.set_cwd(&folder);
        match launcher.spawn(&args) {
            // Reaped once it exits.
            Ok(terminal) => terminal.wait_async(gio::Cancellable::NONE, |_| {}),
            Err(err) => self.toast(&format!(
                "Could not launch {}: {}",
                command[0],
                err.message()
            )),
        }
    }

    fn about(&self) {
        let about = adw::AboutDialog::builder()
            .application_name("Craft")
            .application_icon(crate::APP_ID)
            .version(env!("CARGO_PKG_VERSION"))
            .comments(env!("CARGO_PKG_DESCRIPTION"))
            .website(env!("CARGO_PKG_REPOSITORY"))
            .license_type(gtk::License::Gpl30)
            .build();
        // As their licence asks.
        about.add_legal_section(
            "Icons for kinds of files",
            Some("From GNOME Builder, by its contributors"),
            gtk::License::Custom,
            Some(
                "Licensed under <a href=\"https://creativecommons.org/licenses/by-sa/3.0/\">\
                 CC BY-SA 3.0</a>",
            ),
        );
        about.add_legal_section(
            "Icon for Nix files",
            Some("The Nix snowflake, by Simon Frankau and Tim Cuthbertson, from NixOS's artwork"),
            gtk::License::Custom,
            Some(
                "Licensed under <a href=\"https://creativecommons.org/licenses/by/4.0/\">\
                 CC BY 4.0</a>",
            ),
        );
        about.add_legal_section(
            "Icons for other kinds of files",
            Some("From Seti, © 2014 Jesse Weed"),
            gtk::License::MitX11,
            None,
        );
        about.add_legal_section(
            "Icons for yet other kinds of files",
            Some("From Simple Icons, by its contributors"),
            gtk::License::Custom,
            Some(
                "Dedicated to the public domain under \
                 <a href=\"https://creativecommons.org/publicdomain/zero/1.0/\">CC0 1.0</a>; \
                 the logos they show may be their owners' trademarks",
            ),
        );
        about.present(Some(self));
    }

    /// Lists what `server` finds wrong in `file` now, in place of what it
    /// found before.
    pub fn diagnosed(
        &self,
        server: &str,
        file: &gio::File,
        diagnostics: &[Diagnostic],
        encoding: Encoding,
    ) {
        let imp = self.imp();
        if imp.diagnostics.update(server, file, diagnostics, encoding) {
            self.update_diagnostics();
        }
    }

    /// Shows whether any language server is running, as that changes.
    fn set_running(&self, any: bool) {
        self.imp().running.set(any);
        self.update_diagnostics();
    }

    /// Shows how many problems are found on the Diagnostics toggle, and a
    /// spinner on it while its page lists servers at work, and the toggle
    /// only while a server runs or its page lists what servers say of
    /// themselves.
    fn update_diagnostics(&self) {
        let imp = self.imp();
        let sidebar = self.sidebar();
        sidebar.set_problems(imp.diagnostics.severities());
        sidebar.set_busy(imp.diagnostics.notices().busy());
        sidebar.set_diagnosable(imp.running.get() || !imp.diagnostics.notices().is_empty());
    }

    /// Shows in a toast that `what` failed: the first line of `error`, with
    /// Details for all of it if more than that.
    pub fn failed(&self, what: &str, error: &str) {
        let first = error.lines().next().unwrap_or_default();
        let toast = adw::Toast::builder()
            .title(format!("{what}: {first}"))
            .use_markup(false)
            .priority(adw::ToastPriority::High)
            .build();
        if first.len() < error.len() || first.chars().count() > ERROR_CHARS {
            toast.set_button_label(Some("Details"));
            let (window, what, error) = (self.downgrade(), what.to_owned(), error.to_owned());
            toast.connect_button_clicked(move |_| {
                if let Some(window) = window.upgrade() {
                    details(&window, &what, &error);
                }
            });
        }
        self.imp().toasts.add_toast(toast);
    }

    pub fn toast(&self, message: &str) {
        self.imp().toasts.add_toast(
            adw::Toast::builder()
                .title(message)
                .use_markup(false)
                .build(),
        );
    }
}

/// What a window does with what its servers say: failures, progress and
/// diagnostics go to the sidebar, and edits are made.
struct Listener {
    window: glib::WeakRef<Window>,
    notices: Notices,
}

impl lsp::Listener for Listener {
    fn failed(&self, server: &str, error: &str) {
        self.notices.failed(server, error);
    }

    fn recovered(&self, server: Option<&str>) {
        self.notices.forget(server);
    }

    fn forgot(&self, server: &str, error: &str) {
        self.notices.forget_failure(server, error);
    }

    fn running(&self, any: bool) {
        if let Some(window) = self.window.upgrade() {
            window.set_running(any);
        }
    }

    fn progress(&self, server: &str, doing: Option<&str>) {
        self.notices.progress(server, doing);
    }

    fn diagnosed(
        &self,
        server: &str,
        file: &gio::File,
        diagnostics: &[Diagnostic],
        encoding: Encoding,
    ) {
        if let Some(window) = self.window.upgrade() {
            window.diagnosed(server, file, diagnostics, encoding);
        }
    }

    fn edit(
        &self,
        edit: WorkspaceEdit,
        origin: Origin,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        match self.window.upgrade() {
            Some(window) => edits::apply(&window, edit, origin).boxed_local(),
            None => std::future::ready(Err("the window was closed".to_owned())).boxed_local(),
        }
    }
}

/// How many characters of an error fit in a toast's one-line title.
const ERROR_CHARS: usize = 50;

/// Terminals, by preference, each with the arguments to open in the folder
/// `{}` where starting it there is not enough: first `xdg-terminal-exec`,
/// which starts the user's choice, then GNOME's, then others.
const TERMINALS: &[&[&str]] = &[
    &["xdg-terminal-exec"],
    &["kgx", "--working-directory={}"],
    &["ptyxis", "--new-window", "--working-directory={}"],
    &["gnome-terminal", "--working-directory={}"],
    &["konsole", "--workdir", "{}"],
    &["xfce4-terminal", "--working-directory={}"],
    &["alacritty", "--working-directory", "{}"],
    &["kitty", "--directory", "{}"],
    &["foot", "--working-directory={}"],
    &["wezterm", "start", "--cwd", "{}"],
    &["xterm"],
];

/// What a tab holds: a document to edit, or an image to view.
#[derive(Clone, PartialEq)]
enum Tab {
    Editor(Editor),
    Viewer(Viewer),
    /// How a file has changed, as git says.
    Diff(Diff),
}

impl Tab {
    fn of(page: &adw::TabPage) -> Self {
        Self::of_widget(&page.child())
    }

    fn of_widget(widget: &gtk::Widget) -> Self {
        let widget = match widget.clone().downcast() {
            Ok(editor) => return Self::Editor(editor),
            Err(widget) => widget,
        };
        match widget.downcast() {
            Ok(viewer) => Self::Viewer(viewer),
            Err(widget) => Self::Diff(
                (widget.downcast()).expect("every page holds an editor, a viewer or a diff"),
            ),
        }
    }

    fn widget(&self) -> &gtk::Widget {
        match self {
            Self::Editor(editor) => editor.upcast_ref(),
            Self::Viewer(viewer) => viewer.upcast_ref(),
            Self::Diff(diff) => diff.upcast_ref(),
        }
    }

    fn editor(&self) -> Option<&Editor> {
        match self {
            Self::Editor(editor) => Some(editor),
            Self::Viewer(_) | Self::Diff(_) => None,
        }
    }

    fn into_editor(self) -> Option<Editor> {
        match self {
            Self::Editor(editor) => Some(editor),
            Self::Viewer(_) | Self::Diff(_) => None,
        }
    }

    fn file(&self) -> gio::File {
        match self {
            Self::Editor(editor) => editor.file(),
            Self::Viewer(viewer) => viewer.file(),
            Self::Diff(diff) => diff.file(),
        }
    }

    fn set_file(&self, file: &gio::File) {
        match self {
            Self::Editor(editor) => editor.set_file(file),
            Self::Viewer(viewer) => viewer.set_file(file),
            Self::Diff(diff) => diff.set_file(file),
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Editor(editor) => editor.title(),
            Self::Viewer(viewer) => viewer.title(),
            Self::Diff(diff) => diff.title(),
        }
    }

    /// Whether it is a new document, not yet saved as a file.
    fn is_untitled(&self) -> bool {
        self.editor().is_some_and(Editor::is_untitled)
    }

    fn is_modified(&self) -> bool {
        self.editor().is_some_and(Editor::is_modified)
    }

    /// Whether it has neither unsaved changes nor been saved since it was
    /// opened, as a tab only looked at, as an image's always is.
    fn is_untouched(&self) -> bool {
        self.editor().is_none_or(Editor::is_untouched)
    }

    /// Whether this is a new document, never typed in: one that anything
    /// opened may take the place of.
    fn is_blank(&self) -> bool {
        self.is_untitled() && self.is_untouched()
    }
}

/// The tooltip of `tab`: its file's path, if it has a file yet.
fn tooltip(tab: &Tab) -> String {
    if tab.is_untitled() {
        String::new()
    } else {
        glib::markup_escape_text(&tab.file().parse_name()).into()
    }
}

/// The folder of `tab`'s file, with the home folder as `~`, if it has a
/// file yet.
fn folder(tab: &Tab) -> String {
    (!tab.is_untitled())
        .then(|| tab.file().parent())
        .flatten()
        .map_or_else(String::new, |folder| location(&folder))
}

/// An action of a window: its name, what it does, and its shortcut, if it
/// has one.
type Action = (&'static str, fn(&Window), Option<&'static str>);

/// The window's actions.
const ACTIONS: &[Action] = &[
    ("win.new-file", Window::new_file, Some("<Control>n")),
    (
        "win.new-window",
        |win| Window::new(&win.application().expect("windows belong to the app")).present(),
        Some("<Control><Shift>n"),
    ),
    ("win.open-folder", Window::open_folder, None),
    ("win.open-file", Window::open_file, None),
    (
        "win.launch-terminal",
        Window::launch_terminal,
        Some("<Control>Return"),
    ),
    ("win.save", |win| win.save(false), Some("<Control>s")),
    (
        "win.save-as",
        |win| win.save(true),
        Some("<Control><Shift>s"),
    ),
    ("win.save-all", Window::save_all, None),
    ("win.about", Window::about, None),
    ("win.close-tab", Window::close_tab, Some("<Control>w")),
    ("win.toggle-sidebar", Window::toggle_sidebar, Some("F9")),
    (
        "win.go-back",
        |win| history::go(win, true),
        Some("<Alt>Left"),
    ),
    (
        "win.go-forward",
        |win| history::go(win, false),
        Some("<Alt>Right"),
    ),
    (
        "win.go-to-definition",
        Window::go_to_definition,
        Some("<Control>d"),
    ),
    (
        "win.go-to-type-definition",
        Window::go_to_type_definition,
        Some("<Control>t"),
    ),
    (
        "win.find-implementations",
        references::find_implementations,
        Some("<Control>i"),
    ),
    (
        "win.grow-selection",
        |win| {
            if let Some(editor) = win.current_editor() {
                crate::editor::selection::grow(&editor);
            }
        },
        Some("<Alt><Shift>Right"),
    ),
    (
        "win.shrink-selection",
        |win| {
            if let Some(editor) = win.current_editor() {
                crate::editor::selection::shrink(&editor);
            }
        },
        Some("<Alt><Shift>Left"),
    ),
    ("win.format", Window::format, None),
    ("win.format-selection", Window::format_selection, None),
    ("win.quick-open", quick_open::show, Some("<Control>o")),
    (
        "win.go-to-line",
        |win| goto::go_to_line(win, &win.imp().title),
        Some("<Control>l"),
    ),
    ("win.find-references", references::find, Some("<Control>e")),
    ("win.rename", rename::rename, Some("<Control>r")),
    (
        "win.find",
        |win| win.imp().search.open(false, false),
        Some("<Control>f"),
    ),
    (
        "win.replace",
        |win| win.imp().search.open(false, true),
        Some("<Control>h"),
    ),
    (
        "win.find-next",
        |win| win.imp().search.find_next(),
        Some("<Control>g"),
    ),
    (
        "win.find-previous",
        |win| win.imp().search.find_previous(),
        Some("<Control><Shift>g"),
    ),
    (
        "win.find-in-project",
        |win| win.imp().search.open(true, false),
        Some("<Control><Shift>f"),
    ),
    (
        "win.replace-in-project",
        |win| win.imp().search.open(true, true),
        Some("<Control><Shift>h"),
    ),
];

/// The actions whose shortcuts the window takes before its text views: as
/// they take Ctrl+Enter to start a line, and Alt+Left and Alt+Right to move
/// words.
const CAPTURED: &[&str] = &["win.launch-terminal", "win.go-back", "win.go-forward"];

/// The window's shortcuts, by action: those of [`ACTIONS`], and F11 for
/// fullscreen.
fn shortcuts() -> impl Iterator<Item = (&'static str, &'static str)> {
    (ACTIONS.iter())
        .filter_map(|&(name, _, accel)| Some((name, accel?)))
        .chain([("win.fullscreen", "F11")])
}

/// The window's `wrap-lines` action, which turns the wrapping of long lines
/// on or off in its editors, starting as `config.toml` says.
fn wrap_lines(win: &Window) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(
        "wrap-lines",
        None,
        &crate::config::get().editor.wrap_lines.to_variant(),
    );
    action.connect_activate(glib::clone!(
        #[weak]
        win,
        move |action, _| {
            let wraps = !action
                .state()
                .and_then(|state| state.get())
                .unwrap_or(false);
            action.set_state(&wraps.to_variant());
            for editor in win.editors() {
                editor.view().set_wrap_mode(wrap_mode(wraps));
            }
        }
    ));
    action
}

/// The window's `open-recent` action, which opens the folder or file whose
/// URI it is given, as Open Recent offers them.
fn open_recent(win: &Window) -> gio::SimpleAction {
    let action = gio::SimpleAction::new("open-recent", Some(glib::VariantTy::STRING));
    action.connect_activate(glib::clone!(
        #[weak]
        win,
        move |_, uri| {
            if let Some(uri) = uri.and_then(glib::Variant::str) {
                recent::open(&win, uri);
            }
        }
    ));
    action
}

/// How text views wrap their lines, if they `wrap`.
fn wrap_mode(wrap: bool) -> gtk::WrapMode {
    if wrap {
        gtk::WrapMode::WordChar
    } else {
        gtk::WrapMode::None
    }
}

/// A menu item for the window's `action`, labelled `label`, with its
/// shortcut, if it has one, beside it.
pub fn menu_item(label: &str, action: &str) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), Some(action));
    if let Some((_, accel)) = shortcuts().find(|&(name, _)| name == action) {
        item.set_attribute_value("accel", Some(&accel.to_variant()));
    }
    item
}

/// The main menu, with the shortcut for each item beside it.
fn main_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let opening = gio::Menu::new();
    opening.append_item(&menu_item("New Window", "win.new-window"));
    opening.append_item(&menu_item("Open File…", "win.open-file"));
    opening.append_item(&menu_item("Open Folder…", "win.open-folder"));
    opening.append_submenu(Some("Open Recent"), &recent::menu());
    opening.append_item(&menu_item("Go to File…", "win.quick-open"));
    opening.append_item(&menu_item("Launch Terminal", "win.launch-terminal"));
    menu.append_section(None, &opening);
    let sections: [&[(&str, &str)]; 4] = [
        &[
            ("Save", "win.save"),
            ("Save As…", "win.save-as"),
            ("Save All", "win.save-all"),
        ],
        &[
            ("Go to Line…", "win.go-to-line"),
            ("Find…", "win.find"),
            ("Replace…", "win.replace"),
            ("Find in Project…", "win.find-in-project"),
            ("Replace in Project…", "win.replace-in-project"),
        ],
        &[
            ("Wrap Lines", "win.wrap-lines"),
            ("Fullscreen", "win.fullscreen"),
        ],
        &[("About Craft", "win.about")],
    ];
    for items in sections {
        let section = gio::Menu::new();
        for &(label, action) in items {
            section.append_item(&menu_item(label, action));
        }
        menu.append_section(None, &section);
    }
    menu
}
