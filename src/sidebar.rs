//! A window's sidebar: the file tree, finding and replacing, git, or what is
//! found wrong, each shown by its toggle in the sidebar's own header bar.

pub mod diagnostics;
pub mod file_tree;
pub mod git;
pub mod listing;
pub mod notices;
pub mod search;
pub mod steady;

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::sidebar::diagnostics::Severities;

/// How narrow the sidebar can be dragged to be, in pixels.
const MIN_WIDTH: f64 = 180.0;

/// How much of the window's width the sidebar can be dragged to take.
const MAX_WIDTH: f64 = 0.6;

/// The pages, by name, each with its toggle's tooltip and icon.
const PAGES: [(&str, &str, &str); 4] = [
    (FILES, "Files", "folder-symbolic"),
    (SEARCH, "Find and Replace", "system-search-symbolic"),
    (DIAGNOSTICS, "Diagnostics", DIAGNOSTICS_ICON),
    (GIT, "Git", "builder-vcs-git-symbolic"),
];

pub const FILES: &str = "files";
pub const SEARCH: &str = "search";
pub const GIT: &str = "git";
pub const DIAGNOSTICS: &str = "diagnostics";

/// The Diagnostics toggle's icon, while servers are not at work.
const DIAGNOSTICS_ICON: &str = "dialog-warning-symbolic";

/// What a badge counts, the most pressing first: what servers find wrong, by
/// severity, then files changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Error,
    Warning,
    Information,
    Hint,
    Changes,
}

impl Kind {
    /// The kinds of problem, in the order [`Severities`] counts them.
    const SEVERITIES: [Self; 4] = [Self::Error, Self::Warning, Self::Information, Self::Hint];

    /// The badge's style class, which colours it.
    fn class(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "information",
            Self::Hint => "hint",
            Self::Changes => "changes",
        }
    }
}

/// What a badge shows: how many there are of a kind, if any.
type Count = Option<(Kind, usize)>;

#[derive(Clone)]
pub struct Sidebar(Rc<Inner>);

struct Inner {
    /// The sidebar beside the window's content, the header bar included.
    split_view: adw::OverlaySplitView,
    pages: gtk::Stack,
    /// The sidebar's header bar, with the toggles across it.
    header: adw::HeaderBar,
    /// The file tree's page, which holds the tree once there is a project.
    files: gtk::ScrolledWindow,
    /// The pages' toggles, across the sidebar's header bar, the page shown
    /// active.
    toggles: adw::ToggleGroup,
    /// Whether the file tree's and git's toggles are in the group, as there
    /// is a project.
    has_files: Cell<bool>,
    /// Whether the Diagnostics toggle is in the group, as a server runs or
    /// there are servers' notices.
    diagnosable: Cell<bool>,
    /// Whether the toggles are being put in the group, which changes the
    /// active toggle without its being chosen.
    arranging: Cell<bool>,
    /// How many problems are found, of the most severe kind, on the
    /// Diagnostics toggle.
    problems: gtk::Label,
    /// What [`Self::problems`] shows.
    problem_count: Cell<Count>,
    /// The Diagnostics toggle's icon, or a spinner while servers are at work.
    activity: gtk::Stack,
    /// How many files have changed, on the Git toggle.
    changes: gtk::Label,
    /// What [`Self::changes`] shows.
    change_count: Cell<Count>,
    /// The most pressing of the toggles' badges, repeated for the button
    /// that shows the sidebar.
    summary: gtk::Label,
    /// Whether only the find page showed the sidebar, which is to be hidden
    /// again as the page closes.
    revealed: Cell<bool>,
}

impl Sidebar {
    /// The sidebar, with the pages `search`, `git` and `diagnostics`, beside
    /// `content`, passing `chosen` the name of the page whose toggle is
    /// pressed.
    pub fn new(
        content: &impl IsA<gtk::Widget>,
        search: &impl IsA<gtk::Widget>,
        git: &impl IsA<gtk::Widget>,
        diagnostics: &impl IsA<gtk::Widget>,
        chosen: impl Fn(&str) + 'static,
    ) -> Self {
        let files = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let pages = gtk::Stack::builder().vexpand(true).build();
        pages.add_named(&files, Some(FILES));
        pages.add_named(search, Some(SEARCH));
        pages.add_named(git, Some(GIT));
        pages.add_named(diagnostics, Some(DIAGNOSTICS));
        let toggles = adw::ToggleGroup::builder()
            .hexpand(true)
            .homogeneous(true)
            .build();
        let header = adw::HeaderBar::builder().title_widget(&toggles).build();
        let pane = adw::ToolbarView::builder().content(&pages).build();
        pane.add_top_bar(&header);
        let sidebar = gtk::Overlay::builder().child(&pane).build();
        let split_view = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .content(content)
            .show_sidebar(false)
            .build();
        sidebar.add_overlay(&resize_handle(&split_view));
        let sidebar = Self(Rc::new(Inner {
            split_view,
            pages,
            header,
            files,
            toggles,
            has_files: Cell::new(true),
            // Left out until a server runs.
            diagnosable: Cell::new(false),
            arranging: Cell::new(false),
            problems: badge(),
            problem_count: Cell::new(None),
            activity: activity(),
            changes: badge(),
            change_count: Cell::new(None),
            summary: badge(),
            revealed: Cell::new(false),
        }));
        let inner = &sidebar.0;
        inner.arrange();
        inner.toggles.connect_active_name_notify(glib::clone!(
            #[weak]
            inner,
            move |group| {
                let Some(name) = group.active_name() else {
                    return;
                };
                if !inner.arranging.get() && inner.pages.visible_child_name() != Some(name.clone())
                {
                    chosen(&name);
                }
            }
        ));
        // The active toggle is the page shown, or last shown.
        inner.pages.connect_visible_child_name_notify(glib::clone!(
            #[weak]
            inner,
            move |_| inner.activate_toggle()
        ));
        inner.split_view.connect_show_sidebar_notify(glib::clone!(
            #[weak]
            inner,
            move |split_view| {
                // Once hidden, it no longer shows for the find page alone.
                if !split_view.shows_sidebar() {
                    inner.revealed.set(false);
                }
            }
        ));
        sidebar
    }

    /// The sidebar beside the window's content.
    pub fn widget(&self) -> &adw::OverlaySplitView {
        &self.0.split_view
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
        inner.split_view.set_show_sidebar(true);
    }

    /// Shows or hides the sidebar, with the page it showed last.
    pub fn set_visible(&self, visible: bool) {
        self.0.split_view.set_show_sidebar(visible);
    }

    /// Whether `window`'s focus is in the sidebar.
    pub fn has_focus(&self, window: &impl IsA<gtk::Window>) -> bool {
        let sidebar = self.0.split_view.sidebar();
        (GtkWindowExt::focus(window).zip(sidebar))
            .is_some_and(|(focus, sidebar)| focus.is_ancestor(&sidebar))
    }

    /// Shows the find page, and the sidebar if it is hidden, until the page
    /// closes.
    pub fn show_search(&self) {
        let inner = &self.0;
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

    /// Has the sidebar show only if there is `any` page to show, and the file
    /// tree's and git's pages only if there is a project, `files`.
    pub fn set_pages(&self, any: bool, files: bool) {
        let inner = &self.0;
        if !any {
            inner.split_view.set_show_sidebar(false);
        }
        inner.pages.page(&inner.files).set_visible(files);
        if let Some(git) = inner.pages.child_by_name(GIT) {
            inner.pages.page(&git).set_visible(files);
        }
        if inner.has_files.replace(files) != files {
            inner.arrange();
        }
        let shown = inner.pages.visible_child_name();
        if !files && matches!(shown.as_deref(), Some(FILES | GIT)) {
            inner.pages.set_visible_child_name(SEARCH);
            inner.split_view.set_show_sidebar(false);
        }
    }

    /// Has the Diagnostics toggle and page show only while there is `any`
    /// reason to: a server running, or saying something of itself.
    pub fn set_diagnosable(&self, any: bool) {
        let inner = &self.0;
        if inner.diagnosable.replace(any) != any {
            inner.arrange();
        }
        if !any && inner.pages.visible_child_name().as_deref() == Some(DIAGNOSTICS) {
            inner.split_view.set_show_sidebar(false);
            let has_files = inner.pages.page(&inner.files).is_visible();
            inner
                .pages
                .set_visible_child_name(if has_files { FILES } else { SEARCH });
        }
    }

    /// The most pressing of the toggles' badges, of those in the group, to
    /// put over the button that shows the sidebar.
    pub fn summary(&self) -> &gtk::Label {
        &self.0.summary
    }

    /// Shows on the Diagnostics toggle how many problems are `found` of the
    /// most severe kind, in its colour.
    pub fn set_problems(&self, found: Severities) {
        let inner = &self.0;
        let count = (Kind::SEVERITIES.into_iter().zip(found)).find(|&(_, count)| count > 0);
        show(&inner.problems, count);
        inner.problem_count.set(count);
        inner.summarize();
    }

    /// Shows a spinner in place of the Diagnostics toggle's icon while
    /// servers are `busy`.
    pub fn set_busy(&self, busy: bool) {
        (self.0.activity).set_visible_child_name(if busy { "busy" } else { "idle" });
    }

    /// Shows how many files have `changed`, as git's page lists them, on the
    /// Git toggle.
    pub fn set_changes(&self, changed: usize) {
        let inner = &self.0;
        let count = (changed > 0).then_some((Kind::Changes, changed));
        show(&inner.changes, count);
        inner.change_count.set(count);
        inner.summarize();
    }
}

impl Inner {
    /// Makes the toggle of the page shown the active one, or none, while the
    /// page has none, as the file tree's has none without a project.
    fn activate_toggle(&self) {
        let shown = self.pages.visible_child_name();
        let name = shown
            .as_deref()
            .filter(|&name| self.toggles.toggle_by_name(name).is_some());
        self.toggles.set_active_name(name);
    }

    /// Puts in the group toggles for the pages that can show, keeping the
    /// active toggle the page's. The group can hide a toggle only by leaving
    /// it out, nor take back one it let go, so the toggles are made anew.
    fn arrange(&self) {
        self.arranging.set(true);
        self.toggles.remove_all();
        for (name, tooltip, icon) in PAGES {
            let shows = match name {
                FILES | GIT => self.has_files.get(),
                DIAGNOSTICS => self.diagnosable.get(),
                _ => true,
            };
            if shows {
                self.toggles.add(self.toggle(name, tooltip, icon));
            }
        }
        self.activate_toggle();
        // A toggle alone has nothing to choose between. Without the toggles,
        // the header bar keeps no room of its own above the page.
        let alone = self.toggles.n_toggles() <= 1;
        self.toggles.set_visible(!alone);
        if alone {
            self.header.add_css_class("bare");
        } else {
            self.header.remove_css_class("bare");
        }
        self.arranging.set(false);
        self.summarize();
    }

    /// Repeats the most pressing badge of the toggles in the group on the
    /// summary.
    fn summarize(&self) {
        let counts = [
            self.problem_count.get().filter(|_| self.diagnosable.get()),
            self.change_count.get().filter(|_| self.has_files.get()),
        ];
        show(
            &self.summary,
            counts.into_iter().flatten().min_by_key(|&(kind, _)| kind),
        );
    }

    /// The toggle for the page `name`, with its `tooltip` and `icon`, and for
    /// Diagnostics and Git, their badges.
    fn toggle(&self, name: &str, tooltip: &str, icon: &str) -> adw::Toggle {
        let toggle = adw::Toggle::builder()
            .name(name)
            .tooltip(tooltip)
            .icon_name(icon)
            .build();
        let (badge, icon): (_, gtk::Widget) = match name {
            DIAGNOSTICS => {
                // Taken from the toggle it was on before.
                if let Some(overlay) = self.activity.parent().and_downcast::<gtk::Overlay>() {
                    overlay.set_child(None::<&gtk::Widget>);
                }
                (&self.problems, self.activity.clone().upcast())
            }
            GIT => (
                &self.changes,
                padded(gtk::Image::from_icon_name(icon)).upcast(),
            ),
            _ => return toggle,
        };
        // Taken from the toggle it was on before.
        if let Some(overlay) = badge.parent().and_downcast::<gtk::Overlay>() {
            overlay.remove_overlay(badge);
        }
        let overlay = gtk::Overlay::builder().child(&icon).build();
        overlay.add_overlay(badge);
        toggle.set_child(Some(&overlay));
        toggle
    }

    fn shown(&self) -> Option<String> {
        (self.split_view.shows_sidebar())
            .then(|| self.pages.visible_child_name())
            .flatten()
            .map(String::from)
    }
}

/// The Diagnostics toggle's icon, `idle`, or a spinner in its place,
/// `busy`.
fn activity() -> gtk::Stack {
    let stack = padded(gtk::Stack::new());
    stack.add_named(&gtk::Image::from_icon_name(DIAGNOSTICS_ICON), Some("idle"));
    // As large as the icon, which the stack keeps its size.
    let spinner = adw::Spinner::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    stack.add_named(&spinner, Some("busy"));
    stack.set_visible_child_name("idle");
    stack
}

/// `icon`, for a toggle with a badge over its corner, as wide again on each
/// side, to stay in the middle with the badge beside it.
fn padded<W: IsA<gtk::Widget>>(icon: W) -> W {
    icon.set_margin_start(8);
    icon.set_margin_end(8);
    icon
}

/// A badge, to show a count over a button's corner, hidden until there is
/// one.
fn badge() -> gtk::Label {
    gtk::Label::builder()
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .visible(false)
        .can_target(false)
        .css_classes(["badge", "numeric"])
        .build()
}

/// Shows `count` on `badge`, in the colour of its kind, or hides it for none.
fn show(badge: &gtk::Label, count: Count) {
    let Some((kind, count)) = count else {
        badge.set_visible(false);
        return;
    };
    badge.set_label(&count.to_string());
    badge.set_css_classes(&["badge", "numeric", kind.class()]);
    badge.set_visible(true);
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
