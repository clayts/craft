//! What a window's language servers say of themselves, listed at the top of
//! the Diagnostics page: each server at work, with the latest of what it
//! does, then each failure, until dismissed, its server starts afresh, or
//! the text it was about changes.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::ui::Timer;

/// How long a server is at work before it is listed, so that brief work goes
/// unsaid.
const DELAY: Duration = Duration::from_secs(1);

/// How long a server is still listed once it is done, so that work following
/// on does not make it flicker.
const GRACE: Duration = Duration::from_millis(500);

/// A row of what servers say of themselves.
#[derive(Clone, PartialEq)]
pub enum Notice {
    /// A server at work, and what it is doing.
    Busy { server: String, doing: String },
    /// A server's failure, numbered to dismiss it by.
    Failed {
        id: u64,
        server: String,
        error: String,
    },
}

#[derive(Clone)]
pub struct Notices(Rc<Inner>);

struct Inner {
    /// The rows: the servers listed at work, in the order each began, then
    /// the failures, in the order they came.
    rows: gio::ListStore,
    /// The servers at work, or just done, in the order each began.
    servers: RefCell<Vec<Server>>,
    /// Numbers failures, so that each can be dismissed.
    next: Cell<u64>,
}

/// A server at work, or just done.
#[derive(Default)]
struct Server {
    name: String,
    /// What it is doing, or did last.
    doing: String,
    busy: bool,
    /// Whether it is listed: once at work for a moment, until done for a
    /// moment.
    listed: bool,
    /// The wait before it is listed, or no longer is.
    wait: Timer,
}

impl Default for Notices {
    fn default() -> Self {
        Self(Rc::new(Inner {
            rows: gio::ListStore::new::<glib::BoxedAnyObject>(),
            servers: RefCell::default(),
            next: Cell::new(0),
        }))
    }
}

impl Notices {
    /// The rows, each a [`Notice`].
    pub fn rows(&self) -> &gio::ListStore {
        &self.0.rows
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.0.rows.n_items() == 0
    }

    /// Whether any server is listed at work: at work for a moment, until
    /// done for a moment.
    pub fn busy(&self) -> bool {
        // Servers at work are listed first.
        (self.0.notices().next()).is_some_and(|notice| matches!(notice, Notice::Busy { .. }))
    }

    /// How many failures are listed.
    pub fn errors(&self) -> usize {
        (self.0.notices())
            .filter(|notice| matches!(notice, Notice::Failed { .. }))
            .count()
    }

    /// Lists that `server` failed, as `error` says.
    pub fn failed(&self, server: &str, error: &str) {
        let id = self.0.next.get();
        self.0.next.set(id + 1);
        self.0
            .rows
            .append(&glib::BoxedAnyObject::new(Notice::Failed {
                id,
                server: server.to_owned(),
                error: error.to_owned(),
            }));
    }

    /// Forgets the failures of `server`, or of every server.
    pub fn forget(&self, server: Option<&str>) {
        self.remove(|notice| match notice {
            Notice::Failed { server: own, .. } => server.is_none_or(|server| own == server),
            Notice::Busy { .. } => false,
        });
    }

    /// Forgets `server`'s failure, as `error` says, if listed.
    pub fn forget_failure(&self, server: &str, error: &str) {
        self.remove(|notice| {
            matches!(notice, Notice::Failed { server: own, error: told, .. }
                if own == server && told == error)
        });
    }

    /// Forgets the failure numbered `id`.
    pub fn dismiss(&self, id: u64) {
        self.remove(|notice| matches!(notice, Notice::Failed { id: own, .. } if *own == id));
    }

    /// Lists that the server `name` is doing `doing`, or is done.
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
        }
        // Listed, or no longer, once a wait is over.
        if server.listed != server.busy && !server.wait.is_waiting() {
            let wait = if server.listed { GRACE } else { DELAY };
            let (inner, name) = (Rc::downgrade(&self.0), name.to_owned());
            server.wait.start(wait, move || settle(&inner, &name));
        }
        drop(servers);
        self.0.refresh();
    }

    /// Removes the rows whose notices are `unwanted`.
    fn remove(&self, unwanted: impl Fn(&Notice) -> bool) {
        let kept: Vec<glib::BoxedAnyObject> = (self.0.rows.iter::<glib::BoxedAnyObject>())
            .map_while(Result::ok)
            .filter(|object| !unwanted(&object.borrow::<Notice>()))
            .collect();
        if kept.len() != self.0.rows.n_items() as usize {
            self.0.rows.splice(0, self.0.rows.n_items(), &kept);
        }
    }
}

/// Lists the server `name` if it is still at work, now that it has been for
/// a moment, or else forgets it.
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
        server.listed = true;
    } else {
        servers.remove(index);
    }
    drop(servers);
    inner.refresh();
}

impl Inner {
    /// The notices listed, in order.
    fn notices(&self) -> impl Iterator<Item = Notice> + '_ {
        (self.rows.iter::<glib::BoxedAnyObject>())
            .map_while(Result::ok)
            .map(|object| object.borrow::<Notice>().clone())
    }

    /// Lists the servers at work, and what each is doing, in place of those
    /// listed before, if they differ.
    fn refresh(&self) {
        let busy: Vec<Notice> = (self.servers.borrow().iter())
            .filter(|server| server.listed)
            .map(|server| Notice::Busy {
                server: server.name.clone(),
                doing: server.doing.clone(),
            })
            .collect();
        let listed: Vec<Notice> = (self.notices())
            .take_while(|notice| matches!(notice, Notice::Busy { .. }))
            .collect();
        if listed == busy {
            return;
        }
        let rows: Vec<glib::BoxedAnyObject> =
            busy.into_iter().map(glib::BoxedAnyObject::new).collect();
        let listed = u32::try_from(listed.len()).unwrap_or(u32::MAX);
        self.rows.splice(0, listed, &rows);
    }
}
