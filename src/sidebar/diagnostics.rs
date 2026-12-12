//! The sidebar's page of what language servers find wrong, listed under each
//! file in the order it comes, below what the servers say of themselves: the
//! work they are at, and their failures. Its button counts the problems of
//! the most severe kind found, the failures among the errors.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use adw::prelude::*;
use gtk::{gio, glib, pango};
use lsp_types::{Diagnostic, DiagnosticSeverity, Range};

use crate::lsp::{self, Encoding, code_spans};
use crate::sidebar::listing::{self, list_item};
use crate::sidebar::notices::{Notice, Notices};
use crate::ui::{details, menu_on_click};
use crate::window::{Window, history};

/// The most lines of a problem's message that its row shows, the rest left to
/// its tooltip.
const PROBLEM_LINES: i32 = 6;

/// The most characters of a message that a row lays out, as many more than
/// its lines show would be slow to.
const MESSAGE_CHARS: usize = 1000;

/// The most characters of a message that its tooltip shows.
const TOOLTIP_CHARS: usize = 10_000;

/// What a server finds wrong, and where, in the server's encoding.
#[derive(Clone, PartialEq)]
struct Problem {
    severity: DiagnosticSeverity,
    range: Range,
    message: String,
    /// What found it, such as a compiler, and its code for what it found.
    source: Option<String>,
    encoding: Encoding,
}

type Row = listing::Row<Problem>;

/// How many problems are found of each severity, the most severe first:
/// errors, warnings, information and hints.
pub type Severities = [usize; 4];

/// Where problems of `severity` are counted in [`Severities`]: any not known
/// as hints, as their underlines show them.
fn rank(severity: DiagnosticSeverity) -> usize {
    match severity {
        DiagnosticSeverity::ERROR => 0,
        DiagnosticSeverity::WARNING => 1,
        DiagnosticSeverity::INFORMATION => 2,
        _ => 3,
    }
}

/// How many of `problems` there are of each severity.
fn severities(problems: &[Problem]) -> Severities {
    let mut counts = Severities::default();
    for problem in problems {
        counts[rank(problem.severity)] += 1;
    }
    counts
}

/// What each server finds wrong in a file, by the server's name.
type Found = BTreeMap<String, Vec<Problem>>;

pub struct Diagnostics {
    /// The page: what servers say, or that there is nothing.
    widget: gtk::Stack,
    /// What servers say of themselves, listed first.
    notices: Notices,
    /// The problems, listed after.
    rows: gio::ListStore,
    /// What is found wrong in each file, by the file's URI.
    files: RefCell<BTreeMap<String, Found>>,
    /// How many problems are found of each severity, in all.
    found: Cell<Severities>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        let notices = Notices::default();
        let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let models = gio::ListStore::new::<gio::ListModel>();
        models.append(notices.rows());
        models.append(&rows);
        let all = gtk::FlattenListModel::new(Some(models));
        let list = listing::view(&all, &factory());
        list.connect_activate(go_to);
        let copy = gio::SimpleAction::new("copy", Some(glib::VariantTy::STRING));
        copy.connect_activate(glib::clone!(
            #[weak]
            list,
            move |_, text| {
                if let Some(text) = text.and_then(glib::Variant::str) {
                    list.clipboard().set_text(text);
                }
            }
        ));
        let dismiss = gio::SimpleAction::new("dismiss", Some(glib::VariantTy::UINT64));
        dismiss.connect_activate(glib::clone!(
            #[strong]
            notices,
            move |_, id| {
                if let Some(id) = id.and_then(u64::from_variant) {
                    notices.dismiss(id);
                }
            }
        ));
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&copy);
        actions.add_action(&dismiss);
        list.insert_action_group("problems", Some(&actions));
        let none = adw::StatusPage::builder()
            .title("No Problems")
            .icon_name("emoji-people-symbolic")
            .css_classes(["compact"])
            .build();
        let widget = gtk::Stack::new();
        widget.add_named(&none, Some("none"));
        widget.add_named(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&list)
                .build(),
            Some("problems"),
        );
        all.connect_items_changed(glib::clone!(
            #[weak]
            widget,
            move |all, _, _, _| {
                let none = all.n_items() == 0;
                widget.set_visible_child_name(if none { "none" } else { "problems" });
            }
        ));
        Self {
            widget,
            notices,
            rows,
            files: RefCell::default(),
            found: Cell::default(),
        }
    }
}

impl Diagnostics {
    pub fn widget(&self) -> &gtk::Stack {
        &self.widget
    }

    /// What servers say of themselves, at the top of the page.
    pub fn notices(&self) -> &Notices {
        &self.notices
    }

    /// How many problems are found of each severity, in all, the servers'
    /// failures among the errors.
    pub fn severities(&self) -> Severities {
        let mut found = self.found.get();
        found[0] += self.notices.errors();
        found
    }

    /// Lists what `server` finds wrong in `file` now, its positions in
    /// `encoding`, in place of what it found before, and says whether that
    /// differs.
    pub fn update(
        &self,
        server: &str,
        file: &gio::File,
        diagnostics: &[Diagnostic],
        encoding: Encoding,
    ) -> bool {
        let problems: Vec<Problem> = (diagnostics.iter())
            .map(|diagnostic| Problem {
                severity: lsp::severity(diagnostic),
                range: diagnostic.range,
                message: diagnostic.message.clone(),
                source: source(diagnostic),
                encoding,
            })
            .collect();
        let uri = file.uri().to_string();
        let mut files = self.files.borrow_mut();
        let before = (files.get(&uri)).and_then(|found| found.get(server));
        if before.map_or(&[][..], Vec::as_slice) == problems.as_slice() {
            // Servers often say the same again.
            return false;
        }
        let gone = before.map_or_else(Severities::default, |before| severities(before));
        let now = severities(&problems);
        let mut found = self.found.get();
        for (rank, count) in found.iter_mut().enumerate() {
            *count = *count - gone[rank] + now[rank];
        }
        self.found.set(found);
        let index: usize = files
            .range(..uri.clone())
            .map(|(_, found)| rows_of(found))
            .sum();
        let removed = files.get(&uri).map_or(0, rows_of);
        let found = files.entry(uri.clone()).or_default();
        if problems.is_empty() {
            found.remove(server);
        } else {
            found.insert(server.to_owned(), problems);
        }
        let added = rows(file, found);
        if found.is_empty() {
            files.remove(&uri);
        }
        drop(files);
        let at = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
        self.rows.splice(at(index), at(removed), &added);
        true
    }
}

/// How many rows `found` takes: a file's own and one for each problem, or
/// none.
fn rows_of(found: &Found) -> usize {
    match found.values().map(Vec::len).sum() {
        0 => 0,
        count => count + 1,
    }
}

/// The rows for what is `found` wrong in `file`: the file's own, then each
/// problem, in the order they come in the file, or none.
fn rows(file: &gio::File, found: &Found) -> Vec<glib::BoxedAnyObject> {
    let mut problems: Vec<Problem> = found.values().flatten().cloned().collect();
    problems.sort_by_key(|problem| problem.range.start);
    listing::rows(file, problems)
}

/// What found `diagnostic`, and its code for it, where the server says.
fn source(diagnostic: &Diagnostic) -> Option<String> {
    let code = diagnostic.code.as_ref().map(|code| match code {
        lsp_types::NumberOrString::Number(number) => number.to_string(),
        lsp_types::NumberOrString::String(text) => text.clone(),
    });
    match (diagnostic.source.clone(), code) {
        (Some(source), Some(code)) => Some(format!("{source} {code}")),
        (text, None) | (None, text) => text,
    }
}

/// The icon for how bad a problem is, and its style class, for its colour,
/// that of its underline.
pub fn severity_icon(severity: DiagnosticSeverity) -> (&'static str, &'static str) {
    let icon = match severity {
        DiagnosticSeverity::ERROR => "dialog-error-symbolic",
        DiagnosticSeverity::WARNING => "dialog-warning-symbolic",
        _ => "dialog-information-symbolic",
    };
    (icon, severity_class(severity))
}

/// The style class giving something the colour that underlines problems of
/// `severity`.
pub fn severity_class(severity: DiagnosticSeverity) -> &'static str {
    match severity {
        DiagnosticSeverity::ERROR => "problem-error",
        DiagnosticSeverity::WARNING => "problem-warning",
        DiagnosticSeverity::INFORMATION => "problem-information",
        _ => "problem-hint",
    }
}

/// The widgets of a row, as [`factory`] sets them up.
struct Parts {
    icon: gtk::Image,
    spinner: adw::Spinner,
    text: gtk::Label,
    detail: gtk::Label,
    count: gtk::Label,
    close: gtk::Button,
}

impl Parts {
    /// The parts of `row`.
    fn of(row: &gtk::Widget) -> Self {
        fn cast<T: IsA<gtk::Widget>>(widget: gtk::Widget) -> T {
            widget.downcast().expect("rows are set up")
        }
        let child = |widget: Option<gtk::Widget>| widget.expect("rows are set up");
        let icon = child(row.first_child());
        let spinner = child(icon.next_sibling());
        let column = child(spinner.next_sibling());
        let count = child(column.next_sibling());
        let close = child(count.next_sibling());
        let (text, detail) = (child(column.first_child()), child(column.last_child()));
        Self {
            icon: cast(icon),
            spinner: cast(spinner),
            text: cast(text),
            detail: cast(detail),
            count: cast(count),
            close: cast(close),
        }
    }

    /// Shows `message` as a problem's or a failure's: wrapped, and cut short
    /// past a few lines, with as much as a tooltip holds of it, what it
    /// quotes in backticks in a monospace font.
    fn show_message(&self, message: &str) {
        let text = &self.text;
        text.set_wrap(true);
        text.set_wrap_mode(pango::WrapMode::WordChar);
        // Cut short past so many lines, which Pango counts by paragraph, so
        // the message's lines are made to flow as one.
        text.set_lines(PROBLEM_LINES);
        text.set_ellipsize(pango::EllipsizeMode::End);
        // Only as much as can show, as a long message is slow to lay out, and
        // all of it, up to a point, in the tooltip.
        let flowing: String = (message.split_whitespace())
            .flat_map(|word| [" ", word])
            .skip(1)
            .flat_map(str::chars)
            .take(MESSAGE_CHARS)
            .collect();
        // What it quotes in backticks, as code.
        text.set_markup(&code_spans(&flowing));
        let whole: String = message.chars().take(TOOLTIP_CHARS).collect();
        text.set_tooltip_markup(Some(&code_spans(&whole)));
    }

    /// Shows `icon`, of the style `class`, or else a spinner, for work.
    fn show_icon(&self, icon: Option<(&str, &str)>) {
        if let Some((name, class)) = icon {
            self.icon.set_icon_name(Some(name));
            self.icon.set_css_classes(&[class]);
        }
        self.icon.set_visible(icon.is_some());
        self.spinner.set_visible(icon.is_none());
    }

    /// Shows `detail` under the text.
    fn show_detail(&self, detail: &str) {
        self.detail.set_label(detail);
        self.detail.set_visible(true);
    }
}

/// Rows for what servers say of themselves: work, with a spinner, what it is
/// and under that, the server, and failures, with an error icon, what failed,
/// the server, and a button to dismiss it. Then rows for files, with their
/// names and how many problems they have, and for problems, with an icon for
/// how bad each is, what it is, and under that, where it is and what found
/// it. Each but work has a menu to copy a message or a file's path.
fn factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| set_up(list_item(item)));
    factory.connect_bind(|_, item| bind(list_item(item)));
    factory
}

/// Sets up `item`'s row, with all a row of any kind can show.
fn set_up(item: &gtk::ListItem) {
    let icon = gtk::Image::builder()
        .valign(gtk::Align::Start)
        .margin_top(2)
        .build();
    let spinner = adw::Spinner::builder()
        .valign(gtk::Align::Start)
        .margin_top(2)
        .build();
    let text = gtk::Label::builder().xalign(0.0).build();
    let detail = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label", "numeric"])
        .build();
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .build();
    column.append(&text);
    column.append(&detail);
    let count = gtk::Label::builder()
        .css_classes(["dim-label", "numeric"])
        .build();
    let close = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("Dismiss")
        .valign(gtk::Align::Start)
        .action_name("problems.dismiss")
        .css_classes(["flat", "circular"])
        .build();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&icon);
    row.append(&spinner);
    row.append(&column);
    row.append(&count);
    row.append(&close);
    row.add_controller(menu_on_click(glib::clone!(
        #[weak]
        item,
        #[upgrade_or]
        None,
        move |_| menu(&item)
    )));
    item.set_child(Some(&row));
}

/// Shows in `item`'s row what it lists, as [`factory`] says.
fn bind(item: &gtk::ListItem) {
    let row = item.child().expect("rows are set up");
    let parts = Parts::of(&row);
    let object = item.item().and_downcast::<glib::BoxedAnyObject>();
    let object = object.expect("the list holds rows");
    if let Ok(notice) = object.try_borrow::<Notice>() {
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        parts.count.set_visible(false);
        match &*notice {
            Notice::Busy { server, doing } => {
                parts.show_icon(None);
                let text = &parts.text;
                text.set_wrap(false);
                text.set_lines(-1);
                text.set_ellipsize(pango::EllipsizeMode::End);
                text.set_text(doing);
                text.set_tooltip_text(Some(doing));
                parts.show_detail(server);
                parts.close.set_visible(false);
            }
            Notice::Failed { id, server, error } => {
                parts.show_icon(Some(severity_icon(DiagnosticSeverity::ERROR)));
                parts.show_message(error);
                parts.show_detail(server);
                parts.close.set_action_target_value(Some(&id.to_variant()));
                parts.close.set_visible(true);
            }
        }
        return;
    }
    parts.close.set_visible(false);
    match &*object.borrow::<Row>() {
        Row::File {
            file,
            count: problems,
        } => {
            let root = (row.root().and_downcast::<Window>()).and_then(|window| window.project());
            row.set_margin_top(0);
            row.set_margin_bottom(0);
            parts.icon.set_visible(false);
            parts.spinner.set_visible(false);
            let text = &parts.text;
            text.set_wrap(false);
            text.set_lines(-1);
            text.set_ellipsize(pango::EllipsizeMode::End);
            text.set_markup(&listing::heading(root.as_ref(), file));
            text.set_tooltip_text(None);
            parts.detail.set_visible(false);
            parts.count.set_label(&problems.to_string());
            parts.count.set_visible(true);
        }
        Row::Found { found: problem, .. } => {
            row.set_margin_top(6);
            row.set_margin_bottom(6);
            parts.show_icon(Some(severity_icon(problem.severity)));
            parts.show_message(&problem.message);
            let start = problem.range.start;
            let place = format!("{}:{}", start.line + 1, start.character + 1);
            parts.show_detail(&match &problem.source {
                Some(source) => format!("{place} · {source}"),
                None => place,
            });
            parts.count.set_visible(false);
        }
    }
}

/// The menu of `item`'s row, to copy its problem's or failure's message or
/// its file's path, if it is not work.
fn menu(item: &gtk::ListItem) -> Option<gio::Menu> {
    let object = item.item().and_downcast::<glib::BoxedAnyObject>()?;
    let (label, text) = if let Ok(notice) = object.try_borrow::<Notice>() {
        match &*notice {
            Notice::Busy { .. } => return None,
            Notice::Failed { error, .. } => ("_Copy", error.clone()),
        }
    } else {
        match &*object.borrow::<Row>() {
            Row::File { file, .. } => ("_Copy Path", file.parse_name().into()),
            Row::Found { found, .. } => ("_Copy", found.message.clone()),
        }
    };
    let copy = gio::MenuItem::new(Some(label), None);
    copy.set_action_and_target_value(Some("problems.copy"), Some(&text.to_variant()));
    let menu = gio::Menu::new();
    menu.append_item(&copy);
    Some(menu)
}

/// Shows what the row at `position` of `list` is about: a problem, selected
/// in its file, or a file, opening each in a tab if need be, or all of a
/// failure, to read or copy.
fn go_to(list: &gtk::ListView, position: u32) {
    let Some(window) = list.root().and_downcast::<Window>() else {
        return;
    };
    let Some(object) = (list.model())
        .and_then(|model| model.item(position))
        .and_downcast::<glib::BoxedAnyObject>()
    else {
        return;
    };
    if let Ok(notice) = object.try_borrow::<Notice>() {
        if let Notice::Failed { server, error, .. } = &*notice {
            details(&window, server, error);
        }
        return;
    }
    let (file, problem) = match &*object.borrow::<Row>() {
        Row::File { file, .. } => (file.clone(), None),
        Row::Found { file, found } => (file.clone(), Some(found.clone())),
    };
    history::leave(&window);
    glib::spawn_future_local(async move {
        let Some(editor) = Window::visit(&window.downgrade(), file).await else {
            return;
        };
        if let Some(problem) = problem {
            let buffer = editor.buffer();
            let start = problem.encoding.iter_at(&buffer, problem.range.start);
            let end = problem.encoding.iter_at(&buffer, problem.range.end);
            editor.reveal(&start, &end);
        }
        editor.grab_focus();
    });
}
