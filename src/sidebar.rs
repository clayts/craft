//! A window's sidebar: the file tree, finding and replacing, or what is found
//! wrong, each shown or hidden by its button in the header bar.

pub mod diagnostics;
pub mod file_tree;
pub mod listing;
pub mod search;

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

/// How narrow the sidebar can be dragged to be, in pixels.
const MIN_WIDTH: f64 = 180.0;

/// How much of the window's width the sidebar can be dragged to take.
const MAX_WIDTH: f64 = 0.6;

/// The pages, by name, each with its button's tooltip and icon.
const PAGES: [(&str, &str, &str); 3] = [
    (FILES, "Files", "folder-symbolic"),
    (SEARCH, "Find and Replace", "system-search-symbolic"),
    (DIAGNOSTICS, "Diagnostics", "dialog-warning-symbolic"),
];

pub const FILES: &str = "files";
pub const SEARCH: &str = "search";
pub const DIAGNOSTICS: &str = "diagnostics";

/// The window's action that shows a page, by name, or hides the sidebar if
/// that page shows. Its state, which the buttons show, is the page shown, or
/// nothing while the sidebar is hidden.
pub const ACTION: &str = "sidebar";

#[derive(Clone)]
pub struct Sidebar(Rc<Inner>);

struct Inner {
    /// The split view, under something that follows its size.
    widget: gtk::Overlay,
    /// The sidebar beside the window's content, the header bar included, or
    /// over it while the content would be too narrow beside it.
    split_view: adw::OverlaySplitView,
    pages: gtk::Stack,
    /// The file tree's page, which holds the tree once there is a project.
    files: gtk::ScrolledWindow,
    /// The pages' buttons, for the header bar.
    buttons: gtk::Box,
    /// The Diagnostics button, with its badge, shown only while a server runs.
    diagnostics: gtk::Overlay,
    /// How many errors are found, on the Diagnostics button.
    badge: gtk::Label,
    /// Whether only the find page showed the sidebar, which is to be hidden
    /// again as the page closes.
    revealed: Cell<bool>,
    /// How wide the content must be to show what it shows in full.
    needed: Box<dyn Fn() -> f64>,
    /// Hides the sidebar, giving its focus to the content.
    hide: Box<dyn Fn()>,
}

impl Sidebar {
    /// The sidebar, with the pages `search` and `diagnostics`, beside
    /// `content`, adding to `window` the action its buttons activate, which
    /// passes `chosen` the name of the page whose button was pressed.
    ///
    /// Where `content` would be narrower beside it than `needed` says it
    /// must be, the sidebar shows over it instead, and goes as the focus
    /// leaves it; `hide` hides it, as it does as the window narrows.
    pub fn new(
        window: &impl IsA<gio::ActionMap>,
        content: &impl IsA<gtk::Widget>,
        search: &impl IsA<gtk::Widget>,
        diagnostics: &impl IsA<gtk::Widget>,
        chosen: impl Fn(&str) + 'static,
        needed: impl Fn() -> f64 + 'static,
        hide: impl Fn() + 'static,
    ) -> Self {
        let files = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let pages = gtk::Stack::builder().vexpand(true).build();
        pages.add_named(&files, Some(FILES));
        pages.add_named(search, Some(SEARCH));
        pages.add_named(diagnostics, Some(DIAGNOSTICS));
        let sidebar = gtk::Overlay::builder().child(&pages).build();
        let split_view = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .content(content)
            .show_sidebar(false)
            .build();
        sidebar.add_overlay(&resize_handle(&split_view));
        // Draws nothing, but follows the window's size.
        let size = gtk::DrawingArea::builder().can_target(false).build();
        let widget = gtk::Overlay::builder().child(&split_view).build();
        widget.add_overlay(&size);
        let badge = gtk::Label::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .visible(false)
            .can_target(false)
            .css_classes(["badge", "numeric"])
            .build();
        // Spaced as the header bar's own buttons are.
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        // Hidden until a server runs.
        let diagnostics_button = gtk::Overlay::builder().visible(false).build();
        for (name, tooltip, icon) in PAGES {
            // An icon alone, as anything more makes it a raised button.
            let button = gtk::ToggleButton::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .action_name(format!("win.{ACTION}"))
                .action_target(&name.to_variant())
                .build();
            if name == DIAGNOSTICS {
                // The badge over the button's corner, not in it.
                diagnostics_button.set_child(Some(&button));
                diagnostics_button.add_overlay(&badge);
                buttons.append(&diagnostics_button);
            } else {
                buttons.append(&button);
            }
        }
        let sidebar = Self(Rc::new(Inner {
            widget,
            split_view,
            pages,
            files,
            buttons,
            diagnostics: diagnostics_button,
            badge,
            revealed: Cell::new(false),
            needed: Box::new(needed),
            hide: Box::new(hide),
        }));
        follow(&sidebar.0, &size);
        let action = gio::SimpleAction::new_stateful(
            ACTION,
            Some(glib::VariantTy::STRING),
            &"".to_variant(),
        );
        action.connect_activate(move |_, page| {
            if let Some(page) = page.and_then(glib::Variant::str) {
                chosen(page);
            }
        });
        window.add_action(&action);
        // The buttons show the page shown, if any.
        let inner = &sidebar.0;
        inner.pages.connect_visible_child_name_notify(glib::clone!(
            #[weak]
            action,
            #[weak]
            inner,
            move |_| action.set_state(&inner.shown().unwrap_or_default().to_variant())
        ));
        inner.split_view.connect_show_sidebar_notify(glib::clone!(
            #[weak]
            action,
            #[weak]
            inner,
            move |split_view| {
                // Once hidden, it no longer shows for the find page alone.
                if !split_view.shows_sidebar() {
                    inner.revealed.set(false);
                }
                action.set_state(&inner.shown().unwrap_or_default().to_variant());
            }
        ));
        sidebar
    }

    /// The sidebar beside the window's content.
    pub fn widget(&self) -> &gtk::Overlay {
        &self.0.widget
    }

    /// Whether the sidebar shows over the window's content, rather than
    /// beside it.
    pub fn is_over(&self) -> bool {
        self.0.split_view.is_collapsed()
    }

    /// Shows the sidebar over the content, or beside it, as fits now, as
    /// what the content shows changes.
    pub fn fit(&self) {
        self.0.fit();
    }

    /// The pages' buttons, for the header bar.
    pub fn buttons(&self) -> &gtk::Box {
        &self.0.buttons
    }

    /// The page that shows, if the sidebar does.
    pub fn shown(&self) -> Option<String> {
        self.0.shown()
    }

    /// Shows `page`, and the sidebar if it is hidden.
    pub fn show(&self, page: &str) {
        let inner = &self.0;
        // It stays, once a page is chosen.
        inner.revealed.set(false);
        inner.pages.set_visible_child_name(page);
        inner.reveal();
    }

    /// Shows or hides the sidebar, with the page it showed last.
    pub fn set_visible(&self, visible: bool) {
        if visible {
            self.0.reveal();
        } else {
            self.0.split_view.set_show_sidebar(false);
        }
    }

    /// Whether the window's focus is in the sidebar.
    pub fn has_focus(&self) -> bool {
        self.0.has_focus()
    }

    /// Shows the find page, and the sidebar if it is hidden, until the page
    /// closes.
    pub fn show_search(&self) {
        let inner = &self.0;
        if inner.shown().as_deref() == Some(SEARCH) {
            return;
        }
        let hidden = !inner.split_view.shows_sidebar();
        self.show(SEARCH);
        inner.revealed.set(hidden);
    }

    /// Closes the find page for the file tree, hiding the sidebar if only the
    /// page showed it, or if there is no file tree.
    pub fn close_search(&self) {
        let inner = &self.0;
        let revealed = inner.revealed.take();
        let has_files = inner.pages.page(&inner.files).is_visible();
        if has_files {
            inner.pages.set_visible_child_name(FILES);
        }
        if revealed || !has_files {
            inner.split_view.set_show_sidebar(false);
        }
    }

    /// Puts `tree`, the project's files, on the file tree's page, and shows it.
    pub fn set_files(&self, tree: &impl IsA<gtk::Widget>) {
        self.0.files.set_child(Some(tree));
        self.show(FILES);
    }

    /// Has the sidebar and its buttons show only if there is `any` page to
    /// show, and the file tree's page only if there is a project, `files`.
    pub fn set_pages(&self, any: bool, files: bool) {
        let inner = &self.0;
        inner.buttons.set_visible(any);
        if !any {
            inner.split_view.set_show_sidebar(false);
        }
        inner.pages.page(&inner.files).set_visible(files);
        if let Some(button) = inner.buttons.first_child() {
            button.set_visible(files);
        }
        if !files && inner.pages.visible_child_name().as_deref() == Some(FILES) {
            inner.pages.set_visible_child_name(SEARCH);
            inner.split_view.set_show_sidebar(false);
        }
    }

    /// Has the Diagnostics button and page show only while `any` server runs.
    pub fn set_diagnosable(&self, any: bool) {
        let inner = &self.0;
        inner.diagnostics.set_visible(any);
        if !any && inner.pages.visible_child_name().as_deref() == Some(DIAGNOSTICS) {
            inner.split_view.set_show_sidebar(false);
            let has_files = inner.pages.page(&inner.files).is_visible();
            inner
                .pages
                .set_visible_child_name(if has_files { FILES } else { SEARCH });
        }
    }

    /// Shows how many `errors` are found on the Diagnostics button.
    pub fn set_errors(&self, errors: usize) {
        let badge = &self.0.badge;
        badge.set_label(&errors.to_string());
        badge.set_visible(errors > 0);
    }
}

impl Inner {
    /// Shows the sidebar, over the content or beside it, as fits. Over it,
    /// the sidebar takes the focus, to go once the focus leaves it.
    fn reveal(&self) {
        if !self.split_view.shows_sidebar() {
            self.fit();
        }
        self.split_view.set_show_sidebar(true);
        if self.split_view.is_collapsed()
            && !self.has_focus()
            && let Some(page) = self.pages.visible_child()
        {
            page.child_focus(gtk::DirectionType::TabForward);
        }
    }

    /// Shows the sidebar over the content where the content would be too
    /// narrow beside it, or else beside it, hiding it as it comes to be too
    /// narrow.
    fn fit(&self) {
        let split_view = &self.split_view;
        let width = f64::from(split_view.width());
        // As wide as the split view would make it beside the content.
        let sidebar = (width * split_view.sidebar_width_fraction()).clamp(
            split_view.min_sidebar_width(),
            split_view
                .max_sidebar_width()
                .max(split_view.min_sidebar_width()),
        );
        let narrow = width - sidebar < (self.needed)();
        if narrow == split_view.is_collapsed() {
            return;
        }
        if narrow && split_view.shows_sidebar() {
            (self.hide)();
        }
        // The split view would show the sidebar as it widens, though hidden.
        let shown = split_view.shows_sidebar();
        split_view.set_collapsed(narrow);
        split_view.set_show_sidebar(shown);
    }

    /// Whether the window's focus is in the sidebar.
    fn has_focus(&self) -> bool {
        let focus = (self.split_view.root()).and_then(|root| root.focus());
        (focus.zip(self.split_view.sidebar()))
            .is_some_and(|(focus, sidebar)| focus.is_ancestor(&sidebar))
    }

    /// Hides the sidebar shown over the content as the focus leaves it for
    /// elsewhere in the window, but not for a dialog or another window.
    fn left(&self) {
        let split_view = &self.split_view;
        if !split_view.is_collapsed() || !split_view.shows_sidebar() || self.has_focus() {
            return;
        }
        let window = split_view.root().and_downcast::<adw::ApplicationWindow>();
        if window.is_some_and(|window| window.is_active() && window.visible_dialog().is_none()) {
            split_view.set_show_sidebar(false);
        }
    }

    fn shown(&self) -> Option<String> {
        (self.split_view.shows_sidebar())
            .then(|| self.pages.visible_child_name())
            .flatten()
            .map(String::from)
    }
}

/// Has the sidebar of `inner` fit the window as `size`, which spans it,
/// changes size, and go as the focus leaves it, where it shows over the
/// content.
fn follow(inner: &Rc<Inner>, size: &gtk::DrawingArea) {
    // Each later, not while sizes are given out, and once the focus has gone
    // where it is going.
    let later = |inner: &Rc<Inner>, then: fn(&Inner)| {
        let inner = Rc::downgrade(inner);
        move || {
            let inner = inner.clone();
            glib::idle_add_local_once(move || {
                if let Some(inner) = inner.upgrade() {
                    then(&inner);
                }
            });
        }
    };
    let fit = later(inner, Inner::fit);
    size.connect_resize(move |_, _, _| fit());
    let left = later(inner, Inner::left);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| left());
    if let Some(sidebar) = inner.split_view.sidebar() {
        sidebar.add_controller(focus);
    }
}

/// A handle along the sidebar's inner edge, dragged to resize the sidebar of
/// `split_view`, within limits.
fn resize_handle(split_view: &adw::OverlaySplitView) -> gtk::Widget {
    let handle = gtk::Box::builder()
        .width_request(6)
        .halign(gtk::Align::End)
        .cursor(&gdk::Cursor::from_name("col-resize", None).expect("cursors have names"))
        .build();
    let drag = gtk::GestureDrag::new();
    // The sidebar's width, and the pointer's place across the window, as the
    // drag began: the drag's own offsets are from the handle, which moves.
    let start = Rc::new(Cell::new((0.0, 0.0)));
    let across = |drag: &gtk::GestureDrag| {
        (drag.current_event()).and_then(|event| event.position().map(|(x, _)| x))
    };
    drag.connect_drag_begin(glib::clone!(
        #[strong]
        start,
        #[weak]
        handle,
        move |drag, _, _| {
            let width = handle.parent().map_or(0, |sidebar| sidebar.width());
            if let Some(x) = across(drag) {
                start.set((f64::from(width), x));
            }
            drag.set_state(gtk::EventSequenceState::Claimed);
        }
    ));
    let split_view = split_view.downgrade();
    let resize = Rc::new(move |drag: &gtk::GestureDrag| {
        let (Some(split_view), Some(x)) = (split_view.upgrade(), across(drag)) else {
            return;
        };
        let (width, from) = start.get();
        let most = f64::from(split_view.width()) * MAX_WIDTH;
        let width = (width + x - from).clamp(MIN_WIDTH, most.max(MIN_WIDTH));
        split_view.set_min_sidebar_width(width);
        split_view.set_max_sidebar_width(width);
    });
    drag.connect_drag_update(glib::clone!(
        #[strong]
        resize,
        move |drag, _, _| resize(drag)
    ));
    // A drag too quick to follow may not have reached where it ends.
    drag.connect_drag_end(move |drag, _, _| resize(drag));
    handle.add_controller(drag);
    handle.upcast()
}
