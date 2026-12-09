//! What the language servers a window runs tell it: each error once, until
//! its server starts afresh, when its errors are past, whether any is
//! running, what each server is doing as it goes, and what each finds wrong
//! in each file.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use gtk::gio;
use lsp_types::{Diagnostic, WorkspaceEdit};

use super::{Encoding, Origin};

/// What a window does with what its servers, by name, tell it.
pub trait Listener {
    /// Tells that `server` failed, as `error` says.
    fn failed(&self, server: &str, error: &str);

    /// Tells that the failures of `server`, or of every server, are past, as
    /// it started afresh or they stopped, to be told again if they recur.
    fn recovered(&self, server: Option<&str>);

    /// Tells whether any server is running, as that changes: started, and
    /// not yet stopped.
    fn running(&self, any: bool);

    /// Tells what `server` is doing now, or that it is doing nothing.
    fn progress(&self, server: &str, doing: Option<&str>);

    /// Tells what `server` finds wrong in `file`, which is all it does for
    /// now, its positions in `encoding`.
    fn diagnosed(
        &self,
        server: &str,
        file: &gio::File,
        diagnostics: &[Diagnostic],
        encoding: Encoding,
    );

    /// Makes `edit`, from the server `origin`, the future failing with the
    /// reason if it cannot.
    fn edit(
        &self,
        edit: WorkspaceEdit,
        origin: Origin,
    ) -> LocalBoxFuture<'static, Result<(), String>>;
}

#[derive(Default)]
pub struct Status {
    /// The errors of each server since it last started afresh, with the
    /// server's name, told already.
    errors: RefCell<Vec<(String, String)>>,
    /// Work under way, in the order it began.
    works: RefCell<Vec<Work>>,
    /// Numbers work, so that each [`Busy`] knows its own.
    next_work: Cell<u64>,
    /// How many servers are running.
    running: Cell<usize>,
    listener: RefCell<Option<Box<dyn Listener>>>,
}

/// Work that a server reports progress on.
struct Work {
    id: u64,
    server: String,
    title: String,
    message: Option<String>,
    percentage: Option<u32>,
}

/// Work that a server does while this lives.
pub struct Busy {
    status: Weak<Status>,
    work: u64,
}

impl Status {
    /// Tells `listener` what servers say from here on.
    pub fn listen(&self, listener: impl Listener + 'static) {
        self.listener.replace(Some(Box::new(listener)));
    }

    /// Has the listener make `edit`, from the server `origin`.
    pub fn edit(
        &self,
        edit: WorkspaceEdit,
        origin: Origin,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        match &*self.listener.borrow() {
            Some(listener) => listener.edit(edit, origin),
            None => std::future::ready(Err("nothing makes edits".to_owned())).boxed_local(),
        }
    }

    /// Tells of `server`'s error, `message`, if it says anything, unless it
    /// has since the server last started afresh.
    pub fn error(&self, server: &str, message: &str) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        let mut errors = self.errors.borrow_mut();
        if (errors.iter()).any(|(own, error)| own == server && error == message) {
            return;
        }
        errors.push((server.to_owned(), message.to_owned()));
        drop(errors);
        if let Some(listener) = &*self.listener.borrow() {
            listener.failed(server, message);
        }
    }

    /// Forgets `server`'s errors, as it has started afresh, and counts it
    /// running.
    pub fn started(&self, server: &str) {
        self.errors.borrow_mut().retain(|(own, _)| own != server);
        if let Some(listener) = &*self.listener.borrow() {
            listener.recovered(Some(server));
        }
        self.running.set(self.running.get() + 1);
        if self.running.get() == 1
            && let Some(listener) = &*self.listener.borrow()
        {
            listener.running(true);
        }
    }

    /// Counts a server that [started](Self::started) as running no longer.
    pub fn stopped(&self) {
        self.running.set(self.running.get().saturating_sub(1));
        if self.running.get() == 0
            && let Some(listener) = &*self.listener.borrow()
        {
            listener.running(false);
        }
    }

    /// Forgets every server's errors, as they have stopped.
    pub fn clear(&self) {
        self.errors.take();
        if let Some(listener) = &*self.listener.borrow() {
            listener.recovered(None);
        }
    }

    /// Tells what `server` finds wrong in `file`, in `encoding`.
    pub fn diagnosed(
        &self,
        server: &str,
        file: &gio::File,
        diagnostics: &[Diagnostic],
        encoding: Encoding,
    ) {
        if let Some(listener) = &*self.listener.borrow() {
            listener.diagnosed(server, file, diagnostics, encoding);
        }
    }

    /// Shows `server` at work on `title` while the result lives.
    pub fn busy(self: &Rc<Self>, server: &str, title: &str) -> Busy {
        let id = self.next_work.get();
        self.next_work.set(id + 1);
        self.works.borrow_mut().push(Work {
            id,
            server: server.to_owned(),
            title: title.to_owned(),
            message: None,
            percentage: None,
        });
        self.progressed(server);
        Busy {
            status: Rc::downgrade(self),
            work: id,
        }
    }

    /// Tells what `server` is doing now: the latest of its work, or nothing.
    fn progressed(&self, server: &str) {
        let doing = (self.works.borrow().iter().rev())
            .find(|work| work.server == server)
            .map(Work::describe);
        if let Some(listener) = &*self.listener.borrow() {
            listener.progress(server, doing.as_deref());
        }
    }

    /// Ends the work that `busy` stood for.
    fn end(&self, busy: &Busy) {
        let mut works = self.works.borrow_mut();
        let Some(index) = works.iter().position(|work| work.id == busy.work) else {
            return;
        };
        let server = works.remove(index).server;
        drop(works);
        self.progressed(&server);
    }
}

impl Busy {
    /// Updates what the work says of itself and how far along it is, where
    /// given.
    pub fn report(&self, message: Option<&str>, percentage: Option<u32>) {
        let Some(status) = self.status.upgrade() else {
            return;
        };
        let mut works = status.works.borrow_mut();
        let Some(work) = works.iter_mut().find(|work| work.id == self.work) else {
            return;
        };
        if let Some(message) = message.map(str::trim).filter(|message| !message.is_empty()) {
            work.message = Some(message.to_owned());
        }
        work.percentage = percentage.or(work.percentage);
        let server = work.server.clone();
        drop(works);
        status.progressed(&server);
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Some(status) = self.status.upgrade() {
            status.end(self);
        }
    }
}

impl Work {
    /// What the work is, how far along, and its latest message, where the
    /// server says.
    fn describe(&self) -> String {
        let percentage = (self.percentage)
            .map(|percentage| format!(" {percentage}%"))
            .unwrap_or_default();
        let message = (self.message.as_ref())
            .map(|message| format!(" – {message}"))
            .unwrap_or_default();
        format!("{}{percentage}{message}", self.title)
    }
}
