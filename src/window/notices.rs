//! Toasts of what a window's language servers say: each failure, and while
//! any is at work, one toast naming them, with the latest of what they do.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{glib, pango};

use crate::ui::Timer;

/// How long a server is at work before the toast says so, so that brief work
/// goes unsaid.
const DELAY: Duration = Duration::from_secs(1);

/// How long the toast still names a server once it is done, so that work
/// following on does not make it flicker.
const GRACE: Duration = Duration::from_millis(500);

/// The width of the progress toast's text, in characters, fixed so that the
/// toast keeps its width as the text changes.
const PROGRESS_CHARS: i32 = 56;

/// How many characters of an error fit in a toast's one-line title.
const ERROR_CHARS: usize = 50;

#[derive(Clone)]
pub struct Notices(Rc<Inner>);

struct Inner {
    toasts: adw::ToastOverlay,
    /// The servers at work, in the order each began.
    servers: RefCell<Vec<Server>>,
    /// Counts what servers say they are doing, so that the latest is known.
    said: Cell<u64>,
    /// The toast saying what servers are at work, while any is.
    toast: RefCell<Option<Progress>>,
    /// Whether the toast was closed, to stay so until servers are done.
    closed: Cell<bool>,
}

/// A server at work, or just done.
#[derive(Default)]
struct Server {
    name: String,
    /// What it is doing, or did last.
    doing: String,
    /// When it last said so, as counted.
    said: u64,
    busy: bool,
    /// Whether the toast names it: once at work for a moment, until done for
    /// a moment.
    named: bool,
    /// The wait before the toast names it, or no longer does.
    wait: Timer,
}

/// The progress toast, and its text.
struct Progress {
    toast: adw::Toast,
    text: gtk::Label,
}

impl Notices {
    pub fn new(toasts: &adw::ToastOverlay) -> Self {
        Self(Rc::new(Inner {
            toasts: toasts.clone(),
            servers: RefCell::default(),
            said: Cell::new(0),
            toast: RefCell::default(),
            closed: Cell::new(false),
        }))
    }

    /// Shows that `server` failed, as [`failed`] does.
    pub fn failed(&self, server: &str, error: &str) {
        failed(&self.0.toasts, server, error);
    }

    /// Shows that the server `name` is doing `doing`, or is done.
    pub fn progress(&self, name: &str, doing: Option<&str>) {
        let mut servers = self.0.servers.borrow_mut();
        let index = match servers.iter().position(|server| server.name == name) {
            Some(index) => index,
            None if doing.is_some() => {
                servers.push(Server {
                    name: name.to_owned(),
                    ..Server::default()
                });
                servers.len() - 1
            }
            None => return,
        };
        let server = &mut servers[index];
        server.busy = doing.is_some();
        if let Some(doing) = doing {
            doing.clone_into(&mut server.doing);
            self.0.said.set(self.0.said.get() + 1);
            server.said = self.0.said.get();
        }
        // Named, or no longer, once a wait is over.
        if server.named != server.busy && !server.wait.is_waiting() {
            let wait = if server.named { GRACE } else { DELAY };
            let (inner, name) = (Rc::downgrade(&self.0), name.to_owned());
            server.wait.start(wait, move || settle(&inner, &name));
        }
        drop(servers);
        self.0.refresh();
    }
}

/// Names the server `name` in the toast if it is still at work, now that it
/// has been for a moment, or else forgets it.
fn settle(inner: &Weak<Inner>, name: &str) {
    let Some(inner) = inner.upgrade() else {
        return;
    };
    let mut servers = inner.servers.borrow_mut();
    let Some(index) = servers.iter().position(|server| server.name == name) else {
        return;
    };
    let server = &mut servers[index];
    if server.busy {
        server.named = true;
    } else {
        servers.remove(index);
    }
    drop(servers);
    inner.refresh();
}

impl Inner {
    /// Shows the servers named at work, and the latest that they are doing,
    /// while there are any, unless the toast was closed.
    fn refresh(self: &Rc<Self>) {
        let servers = self.servers.borrow();
        let at_work: Vec<&Server> = servers.iter().filter(|server| server.named).collect();
        let Some(latest) = at_work.iter().max_by_key(|server| server.said) else {
            drop(servers);
            self.closed.set(false);
            if let Some(progress) = self.toast.take() {
                progress.toast.dismiss();
            }
            return;
        };
        if self.closed.get() {
            return;
        }
        let names = (at_work.iter().map(|server| server.name.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let doing = latest.doing.clone();
        drop(servers);
        if self.toast.borrow().is_none() {
            self.show();
        }
        if let Some(progress) = &*self.toast.borrow() {
            progress.text.set_markup(&format!(
                "<b>{}</b>  {}",
                glib::markup_escape_text(&names),
                glib::markup_escape_text(&doing)
            ));
        }
    }

    /// Shows the toast, with a spinner, which stays until servers are done,
    /// or it is closed.
    fn show(self: &Rc<Self>) {
        let spinner = adw::Spinner::new();
        let text = gtk::Label::builder()
            .xalign(0.0)
            .width_chars(PROGRESS_CHARS)
            .max_width_chars(PROGRESS_CHARS)
            .ellipsize(pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title.append(&spinner);
        title.append(&text);
        let toast = adw::Toast::builder()
            .custom_title(&title)
            .timeout(0)
            .build();
        let inner = Rc::downgrade(self);
        toast.connect_dismissed(move |toast| {
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let closed =
                (inner.toast.borrow().as_ref()).is_some_and(|progress| progress.toast == *toast);
            if closed {
                inner.toast.take();
                inner.closed.set(true);
            }
        });
        self.toast.replace(Some(Progress {
            toast: toast.clone(),
            text,
        }));
        self.toasts.add_toast(toast);
    }
}

/// Shows all of `server`'s `error`, to read or copy.
/// Shows in `toasts` that `what`, such as a server, failed: the first line of
/// `error`, with Details for all of it if more than that, ahead of the
/// progress toast.
pub fn failed(toasts: &adw::ToastOverlay, what: &str, error: &str) {
    let first = error.lines().next().unwrap_or_default();
    let toast = adw::Toast::builder()
        .title(format!("{what}: {first}"))
        .use_markup(false)
        .priority(adw::ToastPriority::High)
        .build();
    if first.len() < error.len() || first.chars().count() > ERROR_CHARS {
        toast.set_button_label(Some("Details"));
        let weak = toasts.downgrade();
        let (what, error) = (what.to_owned(), error.to_owned());
        toast.connect_button_clicked(move |_| {
            if let Some(toasts) = weak.upgrade() {
                details(&toasts, &what, &error);
            }
        });
    }
    toasts.add_toast(toast);
}

fn details(parent: &impl IsA<gtk::Widget>, server: &str, error: &str) {
    let text = gtk::Label::builder()
        .label(error)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .build();
    let dialog = adw::AlertDialog::builder()
        .heading(server)
        .extra_child(&text)
        .build();
    dialog.add_responses(&[("copy", "_Copy"), ("close", "_Close")]);
    dialog.set_default_response(Some("close"));
    let error = error.to_owned();
    dialog.connect_response(Some("copy"), move |dialog, _| {
        dialog.clipboard().set_text(&error);
    });
    dialog.present(Some(parent));
}
