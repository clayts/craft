//! The hover: once the pointer rests on text, a popover over it shows the
//! diagnostics there, or a misspelling, with fixes, and the language server's
//! description of it. It stays while the pointer is over it or what it
//! describes, to be scrolled and copied from, and goes once the pointer
//! leaves both, or the text is typed in, clicked or scrolled.

use std::cell::RefCell;
use std::future::Future;
use std::time::Duration;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, pango};
use lsp_types::DiagnosticSeverity;

use crate::editor::{Editor, iter_at_point, line_end};
use crate::lsp::{Action, Document, Encoding, code_spans};
use crate::sidebar::diagnostics::severity_icon;
use crate::ui::calls;

/// How long the pointer rests on text before the hover shows.
const DELAY: Duration = Duration::from_millis(500);

/// How long the hover stays once the pointer has left it and what it
/// describes, for the pointer to cross between the two.
const GRACE: Duration = Duration::from_millis(600);

/// How long to wait for the server's description before showing the rest.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The space around the hover's text.
const MARGIN: i32 = 8;

/// How many characters of what a server finds wrong the hover shows at the
/// most.
const MESSAGE_CHARS: usize = 10_000;

/// How many corrections of a misspelled word the hover offers at the most.
const CORRECTIONS: usize = 5;

/// The icon for a misspelled word, and its style class, for its colour.
const MISSPELLED: (&str, &str) = ("tools-check-spelling-symbolic", "error");

mod imp {
    use std::cell::Cell;

    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib};

    use crate::ui::{Latest, Timer};

    #[derive(Default)]
    pub struct Hover {
        /// Where the pointer last moved to over the view.
        pub(super) pointer: Cell<(f64, f64)>,
        /// Where what the hover shows is in the view.
        pub(super) area: Cell<Option<gdk::Rectangle>>,
        /// The wait for the pointer to rest.
        pub(super) resting: Timer,
        /// The grace before the hover goes, once the pointer has left it.
        pub(super) leaving: Timer,
        /// Whether the pointer rested on text during the grace, to be looked
        /// up once the hover goes.
        pub(super) rested_leaving: Cell<bool>,
        /// The search for what to show of what the pointer rests on.
        pub(super) lookup: Latest,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Hover {
        const NAME: &'static str = "CraftHover";
        type Type = super::Hover;
        type ParentType = gtk::Popover;
    }

    impl ObjectImpl for Hover {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_up();
        }
    }

    impl WidgetImpl for Hover {
        // The editor takes the focus back from the hover's text, which has
        // it once clicked in, as the hover goes.
        fn unmap(&self) {
            let obj = self.obj();
            let focused = (obj.root().and_then(|root| root.focus()))
                .is_some_and(|focus| focus.is_ancestor(&*obj));
            self.parent_unmap();
            if focused && let Some(editor) = obj.parent() {
                editor.grab_focus();
            }
        }
    }

    impl PopoverImpl for Hover {}
}

glib::wrapper! {
    pub struct Hover(ObjectSubclass<imp::Hover>)
        @extends gtk::Popover, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget,
            gtk::Native, gtk::ShortcutManager;
}

impl Hover {
    /// The hover over `editor`'s view. It is the editor's, which places it
    /// whenever laid out, so that it follows the text as the view moves or is
    /// resized.
    pub fn new(editor: &Editor) -> Self {
        let hover: Self = glib::Object::new();
        hover.set_parent(editor);
        hover.watch(&editor.view());
        hover
    }

    fn editor(&self) -> Option<Editor> {
        self.parent().and_downcast()
    }

    fn set_up(&self) {
        self.set_autohide(false);
        self.set_position(gtk::PositionType::Top);
        // Centred over what it describes, as GTK centres popovers aligned to
        // fill, without narrowing them within their surfaces, as it does
        // those aligned to the centre, which then show to one side.
        self.add_css_class("hover");
        // Unlimited, so that the pointer stays in the hover on the menu of
        // its text, which is the text's.
        let motion = gtk::EventControllerMotion::builder()
            .propagation_limit(gtk::PropagationLimit::None)
            .build();
        motion.connect_enter(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            move |_, _, _| hover.cancel_leaving()
        ));
        motion.connect_leave(calls(self, Self::leave));
        self.add_controller(motion);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |keys, key, _, _| hover.key_pressed(keys, key)
        ));
        self.add_controller(keys);
    }

    /// Watches `view` for the pointer resting on its text, and for what makes
    /// the hover go.
    fn watch(&self, view: &sourceview::View) {
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            move |_, x, y| hover.moved(x, y)
        ));
        motion.connect_leave(calls(self, Self::stop_looking));
        view.add_controller(motion);
        // Typing, which a modifier pressed alone is not.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |keys, _, _, _| {
                if !is_modifier(keys) {
                    hover.dismiss();
                }
                glib::Propagation::Proceed
            }
        ));
        view.add_controller(keys);
        // Clicks, right-clicks too, whose menu would show under it.
        let click = gtk::GestureClick::builder()
            .button(0)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            move |_, _, _, _| hover.dismiss()
        ));
        view.add_controller(click);
        // Edits and scrolls, which move the text from under it.
        view.buffer().connect_changed(calls(self, Self::dismiss));
        for adjustment in [view.hadjustment(), view.vadjustment()]
            .into_iter()
            .flatten()
        {
            adjustment.connect_value_changed(calls(self, Self::dismiss));
        }
        // Switching tabs, after which it would show again.
        view.connect_unmap(calls(self, Self::dismiss));
    }

    /// Follows the pointer to `x`, `y` in the view: the hover stays while it
    /// is over what the hover describes, and shows again once it rests.
    fn moved(&self, x: f64, y: f64) {
        let imp = self.imp();
        // GTK repeats where the pointer is as what is under it changes.
        if imp.pointer.replace((x, y)) == (x, y) {
            return;
        }
        imp.rested_leaving.set(false);
        if self.shows(x, y) || self.covers(x, y) {
            self.cancel_leaving();
        } else {
            self.leave();
        }
        imp.resting.start(
            DELAY,
            glib::clone!(
                #[weak(rename_to = hover)]
                self,
                move || hover.rested(x, y)
            ),
        );
    }

    /// Looks up what to show of what the pointer rests on, at `x`, `y` in
    /// the view, unless the hover shows it already.
    fn rested(&self, x: f64, y: f64) {
        // Nor the text under the hover, which the pointer is over.
        if self.shows(x, y) || self.covers(x, y) {
            return;
        }
        // Nor while the pointer may be crossing to the hover, over other
        // text on the way, but once the hover goes, if it rests there still.
        if self.imp().leaving.is_waiting() {
            self.imp().rested_leaving.set(true);
            return;
        }
        let Some(editor) = self.editor() else {
            return;
        };
        let document = editor.serving(Document::describes);
        let documents = editor.documents();
        let spelling = editor.spelling();
        if documents.is_empty() && spelling.is_none() {
            return;
        }
        let view = editor.view();
        let Some(iter) = iter_at_point(&view, x, y) else {
            return;
        };
        // Spaces have nothing to describe, but may have diagnostics, of what
        // is missing there, as the server or linters find.
        let messages: Vec<_> = (documents.iter())
            .flat_map(|document| document.diagnostics_at(&iter))
            .collect();
        let misspelled = (spelling.as_ref()).and_then(|spelling| misspelling(spelling, &iter));
        let space = iter.char().is_whitespace();
        if space && messages.is_empty() {
            return;
        }
        let description = (document.as_ref())
            .filter(|_| !space)
            .map(|document| document.hover(&iter));
        // And the fixes for what they find wrong there.
        let fixes = (!messages.is_empty()).then(|| {
            let requests: Vec<_> = (documents.iter())
                .map(|document| document.code_actions(&iter, &iter))
                .collect();
            async move {
                (futures_util::future::join_all(requests).await.into_iter())
                    .flatten()
                    .collect::<Vec<_>>()
            }
        });
        let encoding = document.map_or(Encoding::Utf16, |document| document.encoding());
        let (start, end) = word(&iter);
        let (at, start, end) = (iter.offset(), start.offset(), end.offset());
        self.imp().lookup.run(glib::clone!(
            #[weak(rename_to = hover)]
            self,
            #[weak]
            view,
            async move {
                let (description, fixes) = futures_util::join!(within(description), within(fixes));
                let description = description.flatten();
                let fixes = (fixes.unwrap_or_default().into_iter())
                    .filter(Action::is_quick_fix)
                    .map(|action| Fix::Server(Box::new(action)))
                    .collect();
                // What the server says it describes, if the pointer is on
                // it, or else the word.
                let buffer = view.buffer();
                let range = description
                    .as_ref()
                    .and_then(|description| description.range);
                let (start, end) = range
                    .map(|range| {
                        (
                            encoding.iter_at(&buffer, range.start),
                            encoding.iter_at(&buffer, range.end),
                        )
                    })
                    .filter(|(start, end)| (start.offset()..end.offset()).contains(&at))
                    .unwrap_or_else(|| (buffer.iter_at_offset(start), buffer.iter_at_offset(end)));
                let parts = description.map(|description| description.parts);
                let shown = Shown {
                    messages: &messages,
                    misspelled,
                    fixes,
                    parts: &parts.unwrap_or_default(),
                };
                hover.show(&view, shown, &start, &end);
            }
        ));
    }

    /// Shows `shown`, unless it is empty, over the text from `start` to `end`
    /// in `view`, if the pointer is still on it.
    fn show(
        &self,
        view: &sourceview::View,
        shown: Shown,
        start: &gtk::TextIter,
        end: &gtk::TextIter,
    ) {
        let imp = self.imp();
        let (x, y) = imp.pointer.get();
        let Some(area) = area(view, start, end).filter(|area| contains(area, x, y)) else {
            return;
        };
        let Some(editor) = self.editor() else {
            return;
        };
        if shown.messages.is_empty() && shown.misspelled.is_none() && shown.parts.is_empty() {
            return;
        }
        imp.area.set(Some(area));
        let content = content(view, shown);
        self.set_child(Some(&content));
        fit(&content);
        self.set_pointing_to(Some(&editor.view_area(&area)));
        self.cancel_leaving();
        self.popup();
    }

    /// Whether the hover shows what is at `x`, `y` in the view.
    fn shows(&self, x: f64, y: f64) -> bool {
        self.is_visible() && (self.imp().area.get()).is_some_and(|area| contains(&area, x, y))
    }

    /// Whether the hover is over `x`, `y` in the view, as the view hears of
    /// the pointer where the hover takes none, beside its arrow and in its
    /// shadow, which the pointer crosses to reach it.
    fn covers(&self, x: f64, y: f64) -> bool {
        if !self.is_visible() {
            return false;
        }
        let Some(editor) = self.editor() else {
            return false;
        };
        let view = editor.view();
        // The hover's surface, placed relative to the view in its window.
        let (Some(surface), Some(native)) = (self.surface(), view.native()) else {
            return false;
        };
        let Some(popup) = surface.downcast_ref::<gdk::Popup>() else {
            return false;
        };
        let Some(origin) = view.compute_point(&native, &graphene::Point::zero()) else {
            return false;
        };
        let (dx, dy) = native.surface_transform();
        let left = f64::from(popup.position_x()) - f64::from(origin.x()) - dx;
        let top = f64::from(popup.position_y()) - f64::from(origin.y()) - dy;
        (left..left + f64::from(surface.width())).contains(&x)
            && (top..top + f64::from(surface.height())).contains(&y)
    }

    /// Hides the hover once the grace is over, unless the pointer is back
    /// over it or what it describes by then.
    fn leave(&self) {
        let imp = self.imp();
        if !self.is_visible() || imp.leaving.is_waiting() {
            return;
        }
        imp.leaving.start(
            GRACE,
            glib::clone!(
                #[weak(rename_to = hover)]
                self,
                move || {
                    hover.popdown();
                    let imp = hover.imp();
                    if imp.rested_leaving.take() {
                        let (x, y) = imp.pointer.get();
                        hover.rested(x, y);
                    }
                }
            ),
        );
    }

    fn cancel_leaving(&self) {
        let imp = self.imp();
        imp.rested_leaving.set(false);
        imp.leaving.stop();
    }

    /// Gives up on showing what the pointer rests on, as it has moved on.
    fn stop_looking(&self) {
        let imp = self.imp();
        imp.rested_leaving.set(false);
        imp.resting.stop();
        imp.lookup.cancel();
    }

    /// Hides the hover until the pointer next rests.
    fn dismiss(&self) {
        self.stop_looking();
        self.cancel_leaving();
        self.popdown();
    }

    /// Hides the hover as a key other than a modifier is pressed in it, and
    /// has the view, which gets the focus back, take the key, unless it is
    /// Escape.
    fn key_pressed(&self, keys: &gtk::EventControllerKey, key: gdk::Key) -> glib::Propagation {
        if is_modifier(keys) {
            return glib::Propagation::Proceed;
        }
        self.dismiss();
        let taken = key == gdk::Key::Escape
            || (self.editor()).is_some_and(|editor| keys.forward(&editor.view()));
        glib::Propagation::from(taken)
    }
}

/// What `request` comes to, unless there is none, or it takes too long.
async fn within<T>(request: Option<impl Future<Output = T>>) -> Option<T> {
    glib::future_with_timeout(TIMEOUT, request?).await.ok()
}

/// What the hover shows, scrolling, as [`fit`] lets it, past two fifths of
/// `view`'s height, so that it fits above or below what it describes, as a
/// popover fitting on neither side does not show. A shadow marks each edge
/// with more past it.
fn content(view: &sourceview::View, shown: Shown) -> gtk::ScrolledWindow {
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 0);
    for (severity, message) in shown.messages {
        let (icon, class) = severity_icon(*severity);
        labels.append(&problem(icon, class, message));
    }
    for fix in shown.fixes {
        labels.append(&fix_button(fix, view));
    }
    if let Some(misspelled) = shown.misspelled {
        let message = format!("“{}” is not in the dictionary", misspelled.word);
        let (icon, class) = MISSPELLED;
        labels.append(&problem(icon, class, &message));
        for correction in &misspelled.corrections {
            let fix = Fix::Spelling {
                at: misspelled.at.clone(),
                word: misspelled.word.clone(),
                correction: correction.clone(),
            };
            labels.append(&fix_button(fix, view));
        }
    }
    for part in shown.parts {
        if labels.first_child().is_some() {
            labels.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        labels.append(&label(part, true));
    }
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .max_content_height(view.height() * 2 / 5)
        .css_classes(["undershoot-top", "undershoot-bottom"])
        // Clicking text in it gives the text the focus, which a viewport
        // would scroll to, as far as to the start of a long one.
        .child(
            &gtk::Viewport::builder()
                .scroll_to_focus(false)
                .child(&labels)
                .build(),
        )
        .build()
}

/// Lets `content` scroll if what it holds is taller than it may be. Only
/// then, as a scrolled window is never shorter than a scrollbar it may show,
/// even one that shows only while it scrolls. Measures in the hover's style,
/// once `content` is in it.
fn fit(content: &gtk::ScrolledWindow) {
    let Some(child) = content.child() else {
        return;
    };
    let (_, width, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
    let (_, height, _, _) = child.measure(gtk::Orientation::Vertical, width);
    if height > content.max_content_height() {
        content.set_vscrollbar_policy(gtk::PolicyType::Automatic);
    }
}

/// What a hover shows: what servers find wrong, their fixes for it, that the
/// word there is misspelled, if it is, and the server's description, in
/// parts.
struct Shown<'a> {
    messages: &'a [(DiagnosticSeverity, String)],
    misspelled: Option<Misspelled>,
    fixes: Vec<Fix>,
    parts: &'a [String],
}

/// A misspelled word, where it is, by offsets, and corrections of it.
struct Misspelled {
    word: String,
    at: std::ops::Range<i32>,
    corrections: Vec<String>,
}

/// A fix the hover offers: a server's, or a correction of a misspelled word.
enum Fix {
    Server(Box<Action>),
    Spelling {
        at: std::ops::Range<i32>,
        word: String,
        correction: String,
    },
}

impl Fix {
    fn title(&self) -> String {
        match self {
            Self::Server(action) => action.title().to_owned(),
            Self::Spelling { correction, .. } => format!("Correct to “{correction}”"),
        }
    }
}

/// The misspelled word at `iter`, as `spelling` marks it, if it is one,
/// with the dictionary's best corrections.
fn misspelling(
    spelling: &libspelling::TextBufferAdapter,
    iter: &gtk::TextIter,
) -> Option<Misspelled> {
    let tag = spelling.tag()?;
    if !iter.has_tag(&tag) {
        return None;
    }
    let (mut start, mut end) = (*iter, *iter);
    if !start.starts_tag(Some(&tag)) {
        start.backward_to_tag_toggle(Some(&tag));
    }
    end.forward_to_tag_toggle(Some(&tag));
    let word = start.text(&end).to_string();
    let corrections = (spelling.checker())
        .map(|checker| checker.list_corrections(&word))
        .unwrap_or_default()
        .into_iter()
        .take(CORRECTIONS)
        .map(String::from)
        .collect();
    Some(Misspelled {
        word,
        at: start.offset()..end.offset(),
        corrections,
    })
}

/// A button for a fix, which makes it, closing the hover: a server's, or a
/// correction of a word in `view`'s text.
fn fix_button(fix: Fix, view: &sourceview::View) -> gtk::Button {
    let label = gtk::Label::builder()
        // What it quotes in backticks, as code.
        .label(code_spans(&fix.title()))
        .use_markup(true)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .max_width_chars(80)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    // A spanner, which Craft bundles.
    content.append(&gtk::Image::from_icon_name("craft-fix-symbolic"));
    content.append(&label);
    let button = gtk::Button::builder()
        .child(&content)
        .halign(gtk::Align::Start)
        .margin_start(MARGIN - 4)
        .margin_end(MARGIN)
        .margin_bottom(4)
        .css_classes(["flat"])
        .build();
    let fix = RefCell::new(Some(fix));
    let view = view.downgrade();
    button.connect_clicked(move |button| {
        let Some(fix) = fix.take() else {
            return;
        };
        if let Some(hover) = button.ancestor(gtk::Popover::static_type()) {
            hover
                .downcast::<gtk::Popover>()
                .expect("it is a popover")
                .popdown();
        }
        match fix {
            Fix::Server(fix) => {
                glib::spawn_future_local(fix.perform());
            }
            Fix::Spelling {
                at,
                word,
                correction,
            } => {
                if let Some(view) = view.upgrade() {
                    correct(&view.buffer(), at, &word, &correction);
                }
            }
        }
    });
    button
}

/// Replaces `word`, at `at` in `buffer`, with `correction`, unless the text
/// has changed there since.
fn correct(buffer: &gtk::TextBuffer, at: std::ops::Range<i32>, word: &str, correction: &str) {
    let (mut start, mut end) = (
        buffer.iter_at_offset(at.start),
        buffer.iter_at_offset(at.end),
    );
    if start.text(&end) != word {
        return;
    }
    buffer.begin_user_action();
    buffer.delete(&mut start, &mut end);
    buffer.insert(&mut start, correction);
    buffer.end_user_action();
}

/// What is wrong, after the icon `icon`, in the colour its style class
/// `class` gives it.
fn problem(icon: &str, class: &str, message: &str) -> gtk::Box {
    let icon = gtk::Image::builder()
        .icon_name(icon)
        .css_classes([class])
        .valign(gtk::Align::Start)
        .margin_start(MARGIN)
        // In line with the text's first line.
        .margin_top(7)
        .build();
    // Cut short, as a long message takes long to lay out.
    let message: String = message.chars().take(MESSAGE_CHARS).collect();
    // What it quotes in backticks, as code.
    let text = label(&code_spans(&message), true);
    text.set_margin_start(6);
    text.set_hexpand(true);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.append(&icon);
    row.append(&text);
    row
}

/// A label showing `text`, which is Pango markup if `markup` says so.
fn label(text: &str, markup: bool) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .use_markup(markup)
        .selectable(true)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .max_width_chars(80)
        .xalign(0.0)
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .margin_top(6)
        .margin_bottom(6)
        .build()
}

/// The run of characters around `iter`, on its line, of the kind of the one
/// at it: those of identifiers, spaces, or others.
fn word(iter: &gtk::TextIter) -> (gtk::TextIter, gtk::TextIter) {
    let kind = |c: char| (c.is_whitespace(), c.is_alphanumeric() || c == '_');
    let own = kind(iter.char());
    let unlike = move |c: char| kind(c) != own;
    let mut line_start = *iter;
    line_start.set_line_offset(0);
    let line_end = line_end(iter);
    let (mut start, mut end) = (*iter, *iter);
    if start.backward_find_char(unlike, Some(&line_start)) {
        start.forward_char();
    }
    end.forward_find_char(unlike, Some(&line_end));
    (start, end)
}

/// Where the text from `start` to `end` shows in `view`, in its coordinates.
fn area(
    view: &sourceview::View,
    start: &gtk::TextIter,
    end: &gtk::TextIter,
) -> Option<gdk::Rectangle> {
    let (first, last) = (view.iter_location(start), view.iter_location(end));
    let area = if first.y() == last.y() {
        gdk::Rectangle::new(first.x(), first.y(), last.x() - first.x(), first.height())
    } else {
        first.union(&last)
    };
    let area = area.intersect(&view.visible_rect())?;
    let (x, y) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, area.x(), area.y());
    Some(gdk::Rectangle::new(x, y, area.width(), area.height()))
}

/// Whether `area` holds the point at `x`, `y`.
fn contains(area: &gdk::Rectangle, x: f64, y: f64) -> bool {
    #[expect(clippy::cast_possible_truncation, reason = "pixels fit")]
    area.contains_point(x.floor() as i32, y.floor() as i32)
}

/// Whether the key `keys` hears pressed is a modifier, such as Ctrl.
fn is_modifier(keys: &gtk::EventControllerKey) -> bool {
    (keys.current_event()).is_some_and(|event| {
        (event.downcast_ref::<gdk::KeyEvent>()).is_some_and(gdk::KeyEvent::is_modifier)
    })
}
