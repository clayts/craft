//! What the language servers a window runs tell it: each error once, until
//! its server starts afresh, or, for an error about a file's text, until
//! that text changes, when its errors are past, whether any is running, what
//! each server is doing as it goes, and what each finds wrong in each file.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use gtk::gio;
use lsp_types::{Diagnostic, Uri, WorkspaceEdit};

use super::{Encoding, Origin};

/// What a window does with what its servers, by name, tell it.
pub trait Listener {
    /// Tells that `server` failed, as `error` says.
    fn failed(&self, server: &str, error: &str);

    /// Tells that the failures of `server`, or of every server, are past, as
    /// it started afresh or they stopped, to be told again if they recur.
    fn recovered(&self, server: Option<&str>);

    /// Tells that `server`'s failure, as `error` says, is past, as what it
    /// was about has changed, to be told again if it recurs.
    fn forgot(&self, server: &str, error: &str);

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
    /// The errors of each server since it last started afresh, told
    /// already.
    errors: RefCell<Vec<Error>>,
    /// Work under way, in the order it began.
    works: RefCell<Vec<Work>>,
    /// Numbers work, so that each [`Busy`] knows its own.
    next_work: Cell<u64>,
    /// How many servers are running.
    running: Cell<usize>,
    listener: RefCell<Option<Box<dyn Listener>>>,
}

/// A server's error, told already.
struct Error {
    server: String,
    message: String,
    /// The files whose text it was about, until each changes, or none, if it
    /// is about the server, not a file's text.
    files: Option<Vec<String>>,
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
        self.fail(server, message, None);
    }

    /// Tells of `server`'s error, `message`, about the text of the file at
    /// `file`, as [`error`](Self::error) does, until that text
    /// [changes](Self::changed).
    pub fn error_about(&self, server: &str, message: &str, file: &Uri) {
        self.fail(server, message, Some(file.as_str()));
    }

    fn fail(&self, server: &str, message: &str, file: Option<&str>) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        let mut errors = self.errors.borrow_mut();
        let told =
            (errors.iter_mut()).find(|error| error.server == server && error.message == message);
        if let Some(error) = told {
            // Told already: about this file too, or about the server.
            match (&mut error.files, file) {
                (Some(files), Some(file)) if !files.iter().any(|own| own == file) => {
                    files.push(file.to_owned());
                }
                (files @ Some(_), None) => *files = None,
                _ => {}
            }
            return;
        }
        errors.push(Error {
            server: server.to_owned(),
            message: message.to_owned(),
            files: file.map(|file| vec![file.to_owned()]),
        });
        drop(errors);
        if let Some(listener) = &*self.listener.borrow() {
            listener.failed(server, message);
        }
    }

    /// Forgets `server`'s errors about the text of the file at `file`, as it
    /// has changed, or the file is closed, but for those still about other
    /// files' texts.
    pub fn changed(&self, server: &str, file: &Uri) {
        let mut forgotten = Vec::new();
        self.errors.borrow_mut().retain_mut(|error| {
            let Some(files) = &mut error.files else {
                return true;
            };
            if error.server != server {
                return true;
            }
            files.retain(|own| own != file.as_str());
            if files.is_empty() {
                forgotten.push(std::mem::take(&mut error.message));
            }
            !files.is_empty()
        });
        if let Some(listener) = &*self.listener.borrow() {
            for message in forgotten {
                listener.forgot(server, &message);
            }
        }
    }

    /// Forgets `server`'s errors, as it has started afresh, and counts it
    /// running.
    pub fn started(&self, server: &str) {
        self.errors
            .borrow_mut()
            .retain(|error| error.server != server);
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

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    /// Keeps what a status tells it, as "failed server: error" and "forgot
    /// server: error".
    #[derive(Clone, Default)]
    struct Told(Rc<RefCell<Vec<String>>>);

    impl Listener for Told {
        fn failed(&self, server: &str, error: &str) {
            self.0
                .borrow_mut()
                .push(format!("failed {server}: {error}"));
        }

        fn recovered(&self, _: Option<&str>) {}

        fn forgot(&self, server: &str, error: &str) {
            self.0
                .borrow_mut()
                .push(format!("forgot {server}: {error}"));
        }

        fn running(&self, _: bool) {}

        fn progress(&self, _: &str, _: Option<&str>) {}

        fn diagnosed(&self, _: &str, _: &gio::File, _: &[Diagnostic], _: Encoding) {}

        fn edit(&self, _: WorkspaceEdit, _: Origin) -> LocalBoxFuture<'static, Result<(), String>> {
            std::future::ready(Ok(())).boxed_local()
        }
    }

    fn status() -> (Status, Told) {
        let (status, told) = (Status::default(), Told::default());
        status.listen(told.clone());
        (status, told)
    }

    fn uri(path: &str) -> Uri {
        Uri::from_str(&format!("file://{path}")).unwrap()
    }

    fn take(told: &Told) -> Vec<String> {
        told.0.take()
    }

    #[test]
    fn an_error_about_a_text_is_forgotten_once_it_changes() {
        let (status, told) = status();
        let (nix, other) = (uri("/a/flake.nix"), uri("/a/other.nix"));
        status.error_about("nil", "formatting failed", &nix);
        assert_eq!(take(&told), ["failed nil: formatting failed"]);
        // Another file's text, or another server's, is not what it was about.
        status.changed("nil", &other);
        status.changed("nixd", &nix);
        assert_eq!(take(&told), [""; 0]);
        // Already told, it is not told again until forgotten.
        status.error_about("nil", "formatting failed", &nix);
        assert_eq!(take(&told), [""; 0]);
        status.changed("nil", &nix);
        assert_eq!(take(&told), ["forgot nil: formatting failed"]);
        status.changed("nil", &nix);
        assert_eq!(take(&told), [""; 0]);
        status.error_about("nil", "formatting failed", &nix);
        assert_eq!(take(&told), ["failed nil: formatting failed"]);
    }

    #[test]
    fn an_error_about_texts_is_forgotten_once_each_changes() {
        let (status, told) = status();
        let (one, two) = (uri("/a/one.nix"), uri("/a/two.nix"));
        status.error_about("nil", "formatting failed", &one);
        status.error_about("nil", "formatting failed", &two);
        assert_eq!(take(&told), ["failed nil: formatting failed"]);
        status.changed("nil", &one);
        assert_eq!(take(&told), [""; 0]);
        status.changed("nil", &two);
        assert_eq!(take(&told), ["forgot nil: formatting failed"]);
    }

    #[test]
    fn an_error_about_the_server_stays_as_texts_change() {
        let (status, told) = status();
        let nix = uri("/a/flake.nix");
        status.error("nil", "Stopped unexpectedly");
        status.error_about("nil", "formatting failed", &nix);
        // Told also about the server, it is no longer about the text alone.
        status.error("nil", "formatting failed");
        take(&told);
        status.changed("nil", &nix);
        assert_eq!(take(&told), [""; 0]);
    }
}
