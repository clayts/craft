//! Links: web and mail addresses anywhere in the text, paths to files that
//! are there, as Markdown and HTML name them or as words such as
//! `src/main.rs:12`, and the links the file's servers find, such as C's
//! includes, show underlined in the link colour where the text is in view.
//! With Ctrl held, the link under the pointer shows in that colour, and
//! Ctrl+click follows it: a file opens in a tab, at the line given, if any,
//! and anything else, such as a web page or a folder, in the app the system
//! has for it.

mod anchor;
mod scan;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use lsp_types::DocumentLink;

use crate::config;
use crate::editor::{Editor, iter_at, iter_at_point, line_end};
use crate::lsp::Document;
use crate::ui::{Latest, Timer};
use crate::window::{Window, history};
use scan::{Place, Target};

/// How long the text stays put, unchanged and unscrolled, before the links in
/// view are found anew.
const SCAN_DELAY: Duration = Duration::from_millis(100);

/// How long typing pauses before the servers are asked for links anew.
const ASK_DELAY: Duration = Duration::from_millis(500);

/// How many lines beyond those in view are searched for links, above and
/// below, to have them as the text scrolls.
const MARGIN_LINES: i32 = 20;

/// How long a line can be, in bytes, for paths to be looked for in it, as
/// each may be looked up on disk, and for links to be looked for at all.
const MAX_PATH_LINE: usize = 4096;
const MAX_LINE: usize = 100_000;

/// A link a server found, its marks keeping to it as the text changes.
struct Served {
    start: gtk::TextMark,
    end: gtk::TextMark,
    link: DocumentLink,
    document: Weak<Document>,
}

/// Where a link goes, as followed.
enum Destination {
    /// An address for the system to open.
    Uri(String),
    /// A file or folder, with the place in it to go to.
    Path(PathBuf, Place),
    /// A place in the same file, by its fragment.
    Here(String),
    /// Where a server's link goes, once it says.
    Served(DocumentLink, Weak<Document>),
}

/// A link in the text: from where to where, and where it goes.
pub struct Link {
    start: gtk::TextIter,
    end: gtk::TextIter,
    destination: Destination,
}

/// An editor's links.
pub struct Links {
    editor: glib::WeakRef<Editor>,
    /// Under every link found in view.
    tag: gtk::TextTag,
    /// Over the link under the pointer, while Ctrl is held.
    active: gtk::TextTag,
    /// The links the file's servers last found.
    served: RefCell<Vec<Served>>,
    /// Waits for the text to stay put before finding links in view.
    scanning: Timer,
    /// Waits for typing to pause before asking the servers.
    asking: Timer,
    /// The servers' answer awaited, which a later question makes moot.
    request: Latest,
    /// Where the pointer is over the view, while it is.
    pointer: Cell<Option<(f64, f64)>>,
    /// Whether Ctrl is held.
    control: Cell<bool>,
    /// Where the link shown as the one to follow is, by its offsets.
    shown: Cell<Option<(i32, i32)>>,
    /// Whether the pointer shows as a hand, over a link with Ctrl held.
    pointing: Cell<bool>,
}

/// Has `editor` show and follow its links.
pub fn attach(editor: &Editor) -> Rc<Links> {
    let buffer = editor.buffer();
    let view = editor.view();
    let tag = gtk::TextTag::new(None);
    let active = gtk::TextTag::new(None);
    buffer.tag_table().add(&tag);
    buffer.tag_table().add(&active);
    let links = Rc::new(Links {
        editor: editor.downgrade(),
        tag,
        active,
        served: RefCell::default(),
        scanning: Timer::default(),
        asking: Timer::default(),
        request: Latest::default(),
        pointer: Cell::default(),
        control: Cell::default(),
        shown: Cell::default(),
        pointing: Cell::default(),
    });
    links.color();
    let style = adw::StyleManager::default();
    for property in ["dark", "accent-color"] {
        style.connect_notify_local(
            Some(property),
            glib::clone!(
                #[weak]
                links,
                move |_, _| links.color()
            ),
        );
    }
    buffer.connect_changed(glib::clone!(
        #[weak]
        links,
        move |buffer| {
            // What was shown to follow may have moved.
            if links.shown.take().is_some() {
                buffer.remove_tag(&links.active, &buffer.start_iter(), &buffer.end_iter());
            }
            links.schedule_scan();
            links.schedule_ask();
        }
    ));
    // As the text scrolls, or the view's size changes.
    let scrolled = glib::clone!(
        #[weak]
        links,
        move |_: &gtk::Adjustment| links.schedule_scan()
    );
    if let Some(adjustment) = view.vadjustment() {
        adjustment.connect_value_changed(scrolled.clone());
        adjustment.connect_changed(scrolled);
    }
    // A file moved has other files beside it.
    editor.connect_file_notify(glib::clone!(
        #[weak]
        links,
        move |_| links.schedule_scan()
    ));
    let motion = gtk::EventControllerMotion::new();
    motion.connect_motion(glib::clone!(
        #[weak]
        links,
        move |motion, x, y| {
            links.pointer.set(Some((x, y)));
            let state = motion.current_event_state();
            links
                .control
                .set(state.contains(gdk::ModifierType::CONTROL_MASK));
            links.update_active();
        }
    ));
    motion.connect_leave(glib::clone!(
        #[weak]
        links,
        move |_| {
            links.pointer.set(None);
            links.update_active();
        }
    ));
    view.add_controller(motion);
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        links,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            links.control_changed(key, true);
            glib::Propagation::Proceed
        }
    ));
    keys.connect_key_released(glib::clone!(
        #[weak]
        links,
        move |_, key, _, _| links.control_changed(key, false)
    ));
    view.add_controller(keys);
    links.schedule_scan();
    links
}

impl Links {
    /// Colours links as the configuration has it, or else in the style's
    /// accent colour, which is blue unless the system says otherwise.
    fn color(&self) {
        let style = adw::StyleManager::default();
        let dark = style.is_dark();
        let color = config::color(config::get().theme.colors.link.as_ref(), dark)
            .unwrap_or_else(|| style.accent_color().to_standalone_rgba(dark));
        self.tag.set_underline(gtk::pango::Underline::Single);
        self.tag.set_underline_rgba(Some(&color));
        self.active.set_underline(gtk::pango::Underline::Single);
        self.active.set_underline_rgba(Some(&color));
        self.active.set_foreground_rgba(Some(&color));
    }

    /// Finds the links in view once the text stays put.
    fn schedule_scan(self: &Rc<Self>) {
        let links = Rc::downgrade(self);
        self.scanning.start(SCAN_DELAY, move || {
            if let Some(links) = links.upgrade() {
                links.scan();
            }
        });
    }

    /// Asks the file's servers for its links once typing pauses.
    fn schedule_ask(self: &Rc<Self>) {
        let links = Rc::downgrade(self);
        self.asking.start(ASK_DELAY, move || {
            if let Some(links) = links.upgrade() {
                links.ask();
            }
        });
    }

    /// Asks the file's servers for its links now, as one has started.
    pub fn refresh(self: &Rc<Self>) {
        self.asking.stop();
        self.ask();
    }

    /// Underlines the links in view and near it, in place of those there.
    fn scan(&self) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let buffer = editor.buffer();
        let (start, end) = in_view(&editor.view());
        buffer.remove_tag(&self.tag, &start, &end);
        let mut finder = Finder::new(&editor);
        let mut line = start;
        while line < end {
            for link in finder.line(&line) {
                buffer.apply_tag(&self.tag, &link.start, &link.end);
            }
            if !line.forward_line() {
                break;
            }
        }
        for served in self.served.borrow().iter() {
            let (start, end) = (
                buffer.iter_at_mark(&served.start),
                buffer.iter_at_mark(&served.end),
            );
            buffer.apply_tag(&self.tag, &start, &end);
        }
    }

    /// Asks each of the file's servers that finds links for them, and
    /// underlines them, in place of those they found before.
    fn ask(self: &Rc<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let documents: Vec<_> = (editor.documents().into_iter())
            .filter(|document| document.finds_links())
            .collect();
        if documents.is_empty() && self.served.borrow().is_empty() {
            return;
        }
        let generation = editor.generation();
        let requests: Vec<_> = (documents.iter())
            .map(|document| {
                (
                    Rc::downgrade(document),
                    document.encoding(),
                    document.document_links(),
                )
            })
            .collect();
        let links = Rc::downgrade(self);
        self.request.run(async move {
            let mut found = Vec::new();
            for (document, encoding, request) in requests {
                found.push((document, encoding, request.await));
            }
            let Some(links) = links.upgrade() else {
                return;
            };
            let Some(editor) = links.editor.upgrade() else {
                return;
            };
            // Moot once the text has changed, as another question is asked.
            if editor.generation() != generation {
                return;
            }
            let buffer = editor.buffer();
            for served in links.served.take() {
                let (start, end) = (
                    buffer.iter_at_mark(&served.start),
                    buffer.iter_at_mark(&served.end),
                );
                buffer.remove_tag(&links.tag, &start, &end);
                buffer.delete_mark(&served.start);
                buffer.delete_mark(&served.end);
            }
            let mut served = Vec::new();
            for (document, encoding, found) in found {
                for link in found {
                    let start = encoding.iter_at(&buffer, link.range.start);
                    let end = encoding.iter_at(&buffer, link.range.end);
                    if start >= end {
                        continue;
                    }
                    served.push(Served {
                        start: buffer.create_mark(None, &start, true),
                        end: buffer.create_mark(None, &end, false),
                        link,
                        document: document.clone(),
                    });
                }
            }
            links.served.replace(served);
            links.scan();
        });
    }

    /// The link at `iter`, if any: one a server found there, or else one
    /// found in its line.
    pub fn at(&self, iter: &gtk::TextIter) -> Option<Link> {
        let editor = self.editor.upgrade()?;
        let buffer = editor.buffer();
        let served = self.served.borrow();
        let found = served.iter().find(|served| {
            let start = buffer.iter_at_mark(&served.start);
            let end = buffer.iter_at_mark(&served.end);
            start <= *iter && *iter < end
        });
        if let Some(served) = found {
            return Some(Link {
                start: buffer.iter_at_mark(&served.start),
                end: buffer.iter_at_mark(&served.end),
                destination: Destination::Served(served.link.clone(), served.document.clone()),
            });
        }
        let mut line = *iter;
        line.set_line_offset(0);
        (Finder::new(&editor).line(&line).into_iter())
            .find(|link| link.start <= *iter && *iter < link.end)
    }

    /// Notes Ctrl's being pressed or released, if `key` is Ctrl.
    fn control_changed(&self, key: gdk::Key, pressed: bool) {
        if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
            self.control.set(pressed);
            self.update_active();
        }
    }

    /// Shows the link under the pointer as one to follow while Ctrl is held,
    /// with the pointer as a hand, or else none.
    fn update_active(&self) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let view = editor.view();
        let buffer = editor.buffer();
        let link = (self.pointer.get())
            .filter(|_| self.control.get())
            .and_then(|(x, y)| iter_at_point(&view, x, y))
            .and_then(|iter| self.at(&iter));
        let range = (link.as_ref()).map(|link| (link.start.offset(), link.end.offset()));
        let shown = self.shown.replace(range);
        if shown != range {
            if let Some((start, end)) = shown {
                let (start, end) = (buffer.iter_at_offset(start), buffer.iter_at_offset(end));
                buffer.remove_tag(&self.active, &start, &end);
            }
            if let Some(link) = &link {
                // Over the scheme's colours, and the servers' and problems'.
                self.active.set_priority(buffer.tag_table().size() - 1);
                buffer.apply_tag(&self.active, &link.start, &link.end);
            }
        }
        if self.pointing.replace(link.is_some()) != link.is_some() {
            view.set_cursor_from_name(Some(if link.is_some() { "pointer" } else { "text" }));
        }
    }
}

/// From the start of the first line to the end of the last near what of
/// `view` is in view.
fn in_view(view: &sourceview::View) -> (gtk::TextIter, gtk::TextIter) {
    let visible = view.visible_rect();
    let (mut start, _) = view.line_at_y(visible.y());
    let (mut end, _) = view.line_at_y(visible.y() + visible.height());
    start.backward_lines(MARGIN_LINES);
    start.set_line_offset(0);
    end.forward_lines(MARGIN_LINES);
    let end = line_end(&end);
    (start, end)
}

/// Finds links in an editor's lines, looking each path up on disk once.
struct Finder {
    /// The folders that relative paths may be in: the file's, then the
    /// project's.
    folders: Vec<PathBuf>,
    /// The project's folder, for absolute paths given from it.
    root: Option<PathBuf>,
    /// What is at each path looked up: a file, a folder, or nothing.
    looked_up: HashMap<PathBuf, Option<bool>>,
}

impl Finder {
    fn new(editor: &Editor) -> Self {
        let root = (editor.ancestor(Window::static_type()))
            .and_downcast::<Window>()
            .and_then(|win| win.project())
            .and_then(|project| project.path());
        let own = (!editor.is_untitled())
            .then(|| editor.file().parent())
            .flatten()
            .and_then(|folder| folder.path());
        let mut folders: Vec<PathBuf> = own.into_iter().collect();
        if let Some(root) = &root
            && !folders.contains(root)
        {
            folders.push(root.clone());
        }
        Self {
            folders,
            root,
            looked_up: HashMap::new(),
        }
    }

    /// The links in the line that starts at `line`.
    fn line(&mut self, line: &gtk::TextIter) -> Vec<Link> {
        let end = line_end(line);
        let text = line.slice(&end);
        if text.len() > MAX_LINE {
            return Vec::new();
        }
        let mut links = Vec::new();
        for found in scan::find(&text, text.len() <= MAX_PATH_LINE) {
            let destination = match found.target {
                Target::Uri(uri) => Destination::Uri(uri),
                Target::Path { path, place, named } => match self.resolve(&path, named) {
                    Some(path) => Destination::Path(path, place),
                    None => continue,
                },
                Target::Here(fragment) => Destination::Here(fragment),
            };
            let at = |byte: usize| {
                let mut iter = *line;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "lines are short"
                )]
                iter.forward_chars(text[..byte].chars().count() as i32);
                iter
            };
            links.push(Link {
                start: at(found.range.start),
                end: at(found.range.end),
                destination,
            });
        }
        links
    }

    /// Where `path` is on disk, if a file is there, or a folder, if it is
    /// `named` as a link's target or has a `/` in it, looked for from the
    /// file's folder, then the project's.
    fn resolve(&mut self, path: &str, named: bool) -> Option<PathBuf> {
        let folders_too = named || path.contains('/');
        let candidates: Vec<PathBuf> = if let Some(rest) = path.strip_prefix("~/") {
            vec![glib::home_dir().join(rest)]
        } else if Path::new(path).is_absolute() {
            let mut candidates = vec![PathBuf::from(path)];
            if let Some(root) = &self.root {
                candidates.push(root.join(path.trim_start_matches('/')));
            }
            candidates
        } else {
            self.folders
                .iter()
                .map(|folder| folder.join(path))
                .collect()
        };
        candidates.into_iter().find(|candidate| {
            let is_file = *self.looked_up.entry(candidate.clone()).or_insert_with(|| {
                std::fs::metadata(candidate)
                    .ok()
                    .map(|metadata| metadata.is_file())
            });
            is_file.is_some_and(|is_file| is_file || folders_too)
        })
    }
}

/// Gives `editor`'s view the action `link.follow`, which follows the link
/// at the character offset it is given, as the view's menu offers it.
pub fn add_follow_action(editor: &Editor) {
    let follow = gio::SimpleAction::new("follow", Some(glib::VariantTy::INT32));
    follow.connect_activate(glib::clone!(
        #[weak]
        editor,
        move |_, offset| {
            if let Some(offset) = offset.and_then(glib::Variant::get::<i32>) {
                follow_at(&editor, &editor.buffer().iter_at_offset(offset));
            }
        }
    ));
    let group = gio::SimpleActionGroup::new();
    group.add_action(&follow);
    editor.view().insert_action_group("link", Some(&group));
}

/// Follows the link at `iter` in `editor`, if there is one. Returns whether
/// there is.
pub fn follow_at(editor: &Editor, iter: &gtk::TextIter) -> bool {
    let Some(link) = editor.links().and_then(|links| links.at(iter)) else {
        return false;
    };
    if let Destination::Here(fragment) = &link.destination {
        if let Some(win) = editor
            .ancestor(Window::static_type())
            .and_downcast::<Window>()
        {
            history::leave(&win);
        }
        go_to(editor, &Place::from_fragment(fragment));
        return true;
    }
    let Some(win) = editor
        .ancestor(Window::static_type())
        .and_downcast::<Window>()
    else {
        return false;
    };
    let win = win.downgrade();
    glib::spawn_future_local(async move {
        let destination = match link.destination {
            Destination::Served(link, document) => {
                let Some(target) = (document.upgrade()).map(|document| document.link_target(link))
                else {
                    return;
                };
                let Some(uri) = target.await else {
                    if let Some(win) = win.upgrade() {
                        win.toast("The link goes nowhere");
                    }
                    return;
                };
                served_destination(uri.as_str())
            }
            destination => destination,
        };
        follow(&win, destination).await;
    });
    true
}

/// Where a server's link to `uri` goes: a file's path, with the line and
/// column its fragment gives, if any, or else the address.
fn served_destination(uri: &str) -> Destination {
    let (address, fragment) = uri.split_once('#').unwrap_or((uri, ""));
    let file = gio::File::for_uri(address);
    match file.path().filter(|_| file.has_uri_scheme("file")) {
        Some(path) => Destination::Path(path, Place::from_fragment(fragment)),
        None => Destination::Uri(uri.to_owned()),
    }
}

/// Goes to `destination` from the window `win`: a file that Craft shows in a
/// tab, at the line given, if any, or else in the app the system has for it.
async fn follow(win: &glib::WeakRef<Window>, destination: Destination) {
    // A file's address goes to the file.
    let destination = match destination {
        Destination::Uri(uri) => {
            let file = gio::File::for_uri(&uri);
            match file.path().filter(|_| file.has_uri_scheme("file")) {
                Some(path) => Destination::Path(path, Place::default()),
                None => Destination::Uri(uri),
            }
        }
        destination => destination,
    };
    let (uri, file) = match destination {
        Destination::Path(path, place) if !path.is_dir() && shows(&path) => {
            let file = gio::File::for_path(&path);
            if let Some(win) = win.upgrade() {
                history::leave(&win);
            }
            if let Some(editor) = Window::visit(win, file).await {
                go_to(&editor, &place);
            }
            return;
        }
        Destination::Path(path, ..) => {
            let file = gio::File::for_path(&path);
            (file.uri().into(), Some(file))
        }
        Destination::Uri(uri) => (uri, None),
        Destination::Served(..) | Destination::Here(_) => {
            unreachable!("served links are given their destination first, and here is no further")
        }
    };
    let Some(window) = win.upgrade() else {
        return;
    };
    let result = gtk::UriLauncher::new(&uri)
        .launch_future(Some(&window))
        .await;
    if let Err(err) = result
        && !err.matches(gtk::DialogError::Dismissed)
        && !err.matches(gtk::DialogError::Cancelled)
    {
        let what = file.map_or(uri, |file| crate::ui::display_name(&file));
        window.toast(&format!("Could not open “{what}”: {}", err.message()));
    }
}

/// Goes to `place` in `editor`: its line and column, or the line its anchor
/// names, such as a Markdown heading's, saying so if none does.
fn go_to(editor: &Editor, place: &Place) {
    let buffer = editor.buffer();
    let line = if let Some(line) = place.line {
        line.saturating_sub(1)
    } else if let Some(anchor) = &place.anchor {
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let markdown = editor.language().as_deref() == Some("markdown");
        let found = anchor::line_of(&text, anchor, markdown);
        let Some(line) = found.and_then(|line| u32::try_from(line).ok()) else {
            if let Some(win) = editor
                .ancestor(Window::static_type())
                .and_downcast::<Window>()
            {
                win.toast(&format!("No heading “{anchor}” found"));
            }
            return;
        };
        line
    } else {
        return;
    };
    #[expect(clippy::cast_possible_wrap, reason = "lines fit")]
    let (line, column) = (
        line as i32,
        place.column.map_or(0, |column| column as i32 - 1),
    );
    let iter = iter_at(&buffer, line, column);
    editor.reveal(&iter, &iter);
    editor.grab_focus();
}

/// Whether Craft shows the file at `path` itself: text, or an image, or what
/// it cannot tell from the name, rather than, say, a PDF or an archive.
fn shows(path: &Path) -> bool {
    let (kind, uncertain) = gio::content_type_guess(Some(path), None::<&[u8]>);
    uncertain
        || gio::content_type_is_a(&kind, "text/plain")
        || gio::content_type_get_mime_type(&kind).is_some_and(|mime| mime.starts_with("image/"))
        || kind == "application/x-zerosize"
}
