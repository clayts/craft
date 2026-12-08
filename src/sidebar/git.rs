//! The sidebar's page for git: the branch checked out, to switch from, its
//! commits, to check one out, or amend or undo the last, fetching, pulling and pushing, what has
//! changed, to look at, stage, unstage or discard, and a message to commit
//! it with.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib, pango};

use crate::diff::Target;
use crate::git::{self, Branch, Change, Commit, Status};
use crate::sidebar::listing::{self, list_item};
use crate::ui::{Latest, Timer, display_name, menu_on_click};
use crate::window::Window;

/// How long after git's own files change the page asks git again, so that a
/// burst of changes, as committing makes, asks once.
const SETTLE: Duration = Duration::from_millis(200);

/// How many of a branch's commits its list shows.
const COMMITS: usize = 100;

/// Which of the lists of changed files, in the order they show, a file is
/// in.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    /// Files that merging could not, to resolve, then stage.
    Conflicts,
    /// Changes to commit.
    Staged,
    /// Changes not to commit, files git does not track among them.
    Changes,
}

/// A row of the changes: a file, in one of the lists.
struct Row {
    section: Section,
    change: Change,
    /// The file's name and folder, as markup.
    heading: String,
}

#[derive(Clone)]
pub struct Git(Rc<Inner>);

struct Inner {
    /// The page: that the project is not in a work tree, or the work tree.
    widget: gtk::Stack,
    /// Says that the project is not in a work tree, or that git cannot run.
    none: adw::StatusPage,
    /// Offers to make the project a work tree, if git runs.
    init: gtk::Button,
    /// The project's folder.
    root: RefCell<Option<PathBuf>>,
    /// The top of the work tree the project is in, once known.
    top: RefCell<Option<PathBuf>>,
    /// The work tree's git directory, watched for git's changing it.
    monitor: RefCell<Option<(PathBuf, gio::FileMonitor)>>,
    status: RefCell<Status>,
    rows: gio::ListStore,
    /// The changes, or that there are none.
    changes: gtk::Stack,
    /// The message to commit with, kept until committed with.
    message: gtk::TextBuffer,
    /// The last commit's message, if there is a commit.
    last_message: RefCell<Option<String>>,
    /// The message put in the box, the last commit's, while nothing has
    /// changed, to take away, unless edited, once something has.
    shown: RefCell<Option<String>>,
    /// The button to commit every change, or those staged, or while nothing
    /// has changed, to amend the last commit's message.
    commit: gtk::Button,
    /// The button for the branch's commits, which says which is checked
    /// out, and its label, for that commit.
    last: gtk::MenuButton,
    last_label: gtk::Label,
    /// The popover listing the branch's commits, closed as git sets to work.
    commits: gtk::Popover,
    /// The branch last checked out, whose commits are listed while one of
    /// them is checked out rather than it.
    last_branch: Rc<RefCell<Option<String>>>,
    /// The branch checked out, on the button for switching.
    branch: gtk::Label,
    /// How many commits there are to pull, and to push.
    behind: gtk::Label,
    ahead: gtk::Label,
    pull: gtk::Button,
    push: gtk::Button,
    /// The page's actions, under `git`.
    actions: gio::SimpleActionGroup,
    /// Whether git is at work for the page, which then waits for it.
    busy: Cell<bool>,
    /// The button to fetch, or while git is at work, a spinner.
    fetching: gtk::Stack,
    /// The popover for switching branches, closed as one is chosen.
    branches: gtk::Popover,
    refreshing: Latest,
    settle: Timer,
}

impl Default for Git {
    fn default() -> Self {
        let actions = gio::SimpleActionGroup::new();

        let (none, init) = none_page();

        // The branch, the last commit, and fetching, or a spinner.
        let (popover, branch_list) = branch_popover(&actions);
        let (branches, branch) = branch_button(&popover);
        let (commits, commit_list) = commit_popover();
        let (last, last_label) = commit_button(&commits);
        let (fetch, _) = sync_button("view-refresh-symbolic", "Fetch", "git.fetch");
        let fetching = gtk::Stack::new();
        fetching.add_named(&fetch, Some("fetch"));
        fetching.add_named(&adw::Spinner::new(), Some("busy"));
        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top_row.append(&branches);
        top_row.append(&last);
        top_row.append(&fetching);

        let (sync, (pull, behind), (push, ahead)) = sync_row();

        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        controls.append(&top_row);
        controls.append(&sync);

        let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let changes = changes_page(&rows);

        let (composer, message, commit) = composer();

        let repository = gtk::Box::new(gtk::Orientation::Vertical, 0);
        repository.append(&controls);
        repository.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        repository.append(&changes);
        repository.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        repository.append(&composer);

        let widget = gtk::Stack::new();
        widget.add_named(&none, Some("none"));
        widget.add_named(&repository, Some("repository"));
        widget.insert_action_group("git", Some(&actions));

        let git = Self(Rc::new(Inner {
            widget,
            none,
            init,
            root: RefCell::default(),
            top: RefCell::default(),
            monitor: RefCell::default(),
            status: RefCell::default(),
            rows,
            changes,
            message,
            last_message: RefCell::default(),
            shown: RefCell::default(),
            commit,
            last,
            last_label,
            commits: commits.clone(),
            last_branch: Rc::default(),
            branch,
            behind,
            ahead,
            pull,
            push,
            actions,
            busy: Cell::new(false),
            fetching,
            branches: popover.clone(),
            refreshing: Latest::default(),
            settle: Timer::default(),
        }));
        let inner = &git.0;
        add_actions(inner);
        // Committing waits for a message.
        inner.message.connect_changed(glib::clone!(
            #[weak]
            inner,
            move |_| inner.update_actions()
        ));
        // The branches, and commits, are listed anew as they show.
        popover.connect_show(glib::clone!(
            #[weak]
            inner,
            move |_| inner.list_branches(&branch_list)
        ));
        commits.connect_show(glib::clone!(
            #[weak]
            inner,
            move |_| inner.list_commits(&commit_list)
        ));
        // Asked again as it shows, as it is not while hidden.
        inner.widget.connect_map(glib::clone!(
            #[weak]
            inner,
            move |_| inner.refresh()
        ));
        inner.show_none("", false);
        git
    }
}

impl Git {
    pub fn widget(&self) -> &gtk::Stack {
        &self.0.widget
    }

    /// Shows the work tree that the project, at `root`, is in, if any.
    pub fn set_root(&self, root: &gio::File) {
        let inner = &self.0;
        inner.root.replace(root.path());
        inner.last_branch.take();
        inner.top.take();
        inner.monitor.take();
        inner.refresh();
    }

    /// Asks git again for the work tree's state, as files may have changed,
    /// if the page shows, as it is asked whenever it comes to.
    pub fn refresh(&self) {
        self.0.refresh();
    }
}

impl Inner {
    /// Lists the work tree's branches in `list`, in place of those before.
    fn list_branches(&self, list: &gtk::ListBox) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let list = list.downgrade();
        glib::spawn_future_local(async move {
            let branches = git::branches(&top).await.unwrap_or_default();
            if let Some(list) = list.upgrade() {
                list.remove_all();
                fill_branches(&list, &branches);
            }
        });
    }

    /// Lists the commits of the branch, or the one last checked out, in
    /// `list`, in place of those before.
    fn list_commits(&self, list: &gtk::ListBox) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let known = self.last_branch.borrow().clone();
        let (head, detached) = {
            let status = self.status.borrow();
            (status.commit.clone(), status.branch.is_none())
        };
        let last_branch = self.last_branch.clone();
        let list = list.downgrade();
        glib::spawn_future_local(async move {
            // If not known, as the page did not show before it was checked
            // out, the one git recalls.
            let branch = match known {
                Some(branch) => Some(branch),
                None if detached => git::last_branch(&top).await,
                None => None,
            };
            if branch.is_some() {
                last_branch.replace(branch.clone());
            }
            let rev = branch.as_deref().unwrap_or("HEAD");
            let commits = git::commits(&top, rev, COMMITS).await.unwrap_or_default();
            if let Some(list) = list.upgrade() {
                list.remove_all();
                // Its newest, checked out, is the branch itself again.
                let tip = branch.filter(|_| detached);
                fill_commits(&list, &commits, head.as_deref(), tip.as_deref());
            }
        });
    }

    fn window(&self) -> Option<Window> {
        self.widget.root().and_downcast()
    }

    fn refresh(self: &Rc<Self>) {
        let Some(root) = self.root.borrow().clone() else {
            return;
        };
        if !self.widget.is_mapped() {
            return;
        }
        let inner = Rc::downgrade(self);
        self.refreshing.run(async move {
            let found = match git::work_tree(&root).await {
                Ok(Some((top, dir))) => match git::status(&top).await {
                    Ok(status) => {
                        let last = git::last_message(&top).await;
                        Ok(Some((top, dir, status, last)))
                    }
                    Err(err) => Err(err),
                },
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            };
            let Some(inner) = inner.upgrade() else {
                return;
            };
            match found {
                Ok(Some((top, dir, status, last))) => {
                    inner.show_status(&top, &dir, status, last);
                }
                Ok(None) => inner.show_none("The project is not in a git repository.", true),
                Err(err) => inner.show_none(&err, false),
            }
        });
    }

    /// Says that there is no work tree, `why`, offering to make one if `init`.
    fn show_none(&self, why: &str, init: bool) {
        self.top.take();
        self.monitor.take();
        self.none.set_description(Some(why));
        self.init.set_visible(init);
        self.widget.set_visible_child_name("none");
        self.update_actions();
    }

    /// Shows the state, `status`, of the work tree at `top`, watching its git
    /// directory, `dir`, and the last commit's message, `last`.
    fn show_status(self: &Rc<Self>, top: &Path, dir: &Path, status: Status, last: Option<String>) {
        self.watch(dir);
        let moved = self.top.borrow().as_deref() != Some(top);
        self.top.replace(Some(top.to_owned()));
        self.widget.set_visible_child_name("repository");
        self.branch
            .set_label(&match (&status.branch, &status.commit) {
                (Some(branch), _) => branch.clone(),
                (None, Some(_)) => "Detached".to_owned(),
                (None, None) => "No Branch".to_owned(),
            });
        if let Some(branch) = &status.branch {
            self.last_branch.replace(Some(branch.clone()));
        }
        self.last_label
            .set_label(status.commit.as_deref().unwrap_or("No Commits"));
        self.last.set_tooltip_text(Some(
            last.as_deref()
                .and_then(|last| last.lines().next())
                .unwrap_or("Commits"),
        ));
        for (label, count) in [(&self.behind, status.behind), (&self.ahead, status.ahead)] {
            label.set_label(&count.to_string());
            label.set_visible(count > 0);
        }
        let upstream = status.upstream.as_deref();
        self.pull
            .set_tooltip_text(Some(&upstream.map_or("Pull".to_owned(), |upstream| {
                format!("Pull from {upstream}")
            })));
        self.push.set_tooltip_text(Some(
            &upstream.map_or("Push".to_owned(), |upstream| format!("Push to {upstream}")),
        ));
        let clean = status.changes.is_empty();
        if moved || *self.status.borrow() != status {
            let rows = rows(&gio::File::for_path(top), &status);
            self.rows.splice(0, self.rows.n_items(), &rows);
            self.changes
                .set_visible_child_name(if rows.is_empty() { "none" } else { "changes" });
            self.status.replace(status);
        }
        self.show_message(clean, last);
        self.update_actions();
        // Files' changes may have changed too.
        if let Some(window) = self.window() {
            window.refresh_diffs();
        }
    }

    /// While nothing has changed, shows in the box the last commit's message,
    /// `last`, to amend it, unless another is written, and once something
    /// has, takes it away, unless edited.
    fn show_message(&self, clean: bool, last: Option<String>) {
        let untouched = self.untouched();
        let shown = last.clone().filter(|_| clean && untouched);
        self.last_message.replace(last);
        if untouched {
            let text = shown.clone().unwrap_or_default();
            // Not anew while it shows, as that moves the cursor.
            if message(&self.message) != text {
                self.message.set_text(&text);
            }
            self.shown.replace(shown);
        }
    }

    /// Whether the box has no message but the one it was given to show.
    fn untouched(&self) -> bool {
        let written = message(&self.message);
        written.is_empty() || self.shown.borrow().as_deref() == Some(&written)
    }

    /// Asks git again whenever it changes what is in `dir`, its directory,
    /// such as the index or the branch checked out, unless already watched.
    fn watch(self: &Rc<Self>, dir: &Path) {
        if (self.monitor.borrow().as_ref()).is_some_and(|(watched, _)| watched == dir) {
            return;
        }
        let Ok(monitor) = gio::File::for_path(dir)
            .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        else {
            return;
        };
        let inner = Rc::downgrade(self);
        monitor.connect_changed(move |_, _, _, _| {
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let later = Rc::downgrade(&inner);
            inner.settle.start(SETTLE, move || {
                if let Some(inner) = later.upgrade() {
                    inner.refresh();
                }
            });
        });
        self.monitor.replace(Some((dir.to_owned(), monitor)));
    }

    /// Enables what can be done now: nothing while git is at work.
    fn update_actions(&self) {
        let busy = self.busy.get();
        self.fetching
            .set_visible_child_name(if busy { "busy" } else { "fetch" });
        let repository = self.top.borrow().is_some();
        let state = State::of(&self.status.borrow());
        let committed = self.status.borrow().commit.is_some();
        let message = message(&self.message);
        let written = !message.is_empty();
        let clean = !state.staged && !state.unstaged && !state.conflicted;
        // A message other than the last commit's, to give it.
        let reworded = written && self.last_message.borrow().as_deref() != Some(&message);
        let (label, action) = if clean && committed {
            ("_Amend", "git.amend")
        } else if state.staged_only() {
            ("Commit _Staged", "git.commit")
        } else {
            ("Commit _All", "git.commit")
        };
        self.commit.set_label(label);
        self.commit.set_action_name(Some(action));
        for name in self.actions.list_actions() {
            let enabled = !busy
                && match name.as_str() {
                    "init" => !repository,
                    "commit" => {
                        repository
                            && written
                            && !state.conflicted
                            && (state.staged || state.unstaged)
                    }
                    "amend" => {
                        repository && committed && !state.conflicted && (state.staged || reworded)
                    }
                    "undo-commit" => repository && committed,
                    "stash" => repository && (state.staged || state.unstaged),
                    "reset" => {
                        repository
                            && committed
                            && (state.staged || state.unstaged || state.conflicted)
                    }
                    _ => repository,
                };
            if let Some(action) = self
                .actions
                .lookup_action(&name)
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(enabled);
            }
        }
    }

    /// Runs `task`, saying it failed, as `what`, if it does, while the page
    /// waits for it, then asks git again for the state, calling `done` first
    /// if it succeeded.
    fn run(
        self: &Rc<Self>,
        what: &'static str,
        task: impl Future<Output = Result<(), String>> + 'static,
        done: impl FnOnce(&Self) + 'static,
    ) {
        if self.busy.replace(true) {
            return;
        }
        self.branches.popdown();
        self.commits.popdown();
        self.update_actions();
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(inner) = inner.upgrade() else {
                return;
            };
            inner.busy.set(false);
            match result {
                Ok(()) => done(&inner),
                Err(err) => {
                    // Shown anew, as boxes ticked for it are not as they were.
                    inner.status.take();
                    if let Some(window) = inner.window() {
                        window.failed(what, &err);
                    }
                }
            }
            inner.update_actions();
            inner.refresh();
        });
    }

    /// Runs git in the work tree with `args`, as [`Self::run`] does.
    fn git<S: AsRef<std::ffi::OsStr>>(
        self: &Rc<Self>,
        what: &'static str,
        args: impl IntoIterator<Item = S>,
        done: impl FnOnce(&Self) + 'static,
    ) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let args: Vec<OsString> = args.into_iter().map(|arg| arg.as_ref().into()).collect();
        self.run(
            what,
            async move { git::run(&top, args).await.map(drop) },
            done,
        );
    }

    /// Says `message` in a toast.
    fn toast(&self, message: &str) {
        if let Some(window) = self.window() {
            window.toast(message);
        }
    }

    /// The change to the file at `path`, from the top of the work tree.
    fn change(&self, path: &str) -> Option<Change> {
        (self.status.borrow().changes.iter())
            .find(|change| change.path == Path::new(path))
            .cloned()
    }

    fn init(self: &Rc<Self>) {
        let Some(root) = self.root.borrow().clone() else {
            return;
        };
        self.run(
            "Initialize",
            async move { git::run(&root, ["init", "--quiet"]).await.map(drop) },
            |_| {},
        );
    }

    /// Pushes the branch, to its upstream, or if it has none, to the remote,
    /// making that its upstream.
    fn push(self: &Rc<Self>) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let (branch, upstream) = {
            let status = self.status.borrow();
            (status.branch.clone(), status.upstream.clone())
        };
        let task = async move {
            let (Some(branch), None) = (branch, upstream) else {
                return git::run(&top, ["push"]).await.map(drop);
            };
            let Some(remote) = git::remote(&top).await? else {
                return Err("There is no remote to push to".to_owned());
            };
            git::run(&top, ["push", "--set-upstream", &remote, &branch])
                .await
                .map(drop)
        };
        self.run("Push", task, |inner| inner.toast("Pushed"));
    }

    /// Commits with the message written what is staged, or unless only
    /// some changes are, every change, staging it first.
    fn commit(self: &Rc<Self>) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let written = message(&self.message);
        if written.is_empty() {
            return;
        }
        let all = !State::of(&self.status.borrow()).staged_only();
        let task = glib::clone!(
            #[strong]
            written,
            async move {
                if all {
                    git::run(&top, ["add", "--all"]).await?;
                }
                git::run(&top, ["commit", "--quiet", "-m", &written])
                    .await
                    .map(drop)
            }
        );
        self.run("Commit", task, move |inner| inner.sent(&written));
    }

    /// Commits what is staged in place of the last commit, with the message
    /// written, or if none is, the last commit's.
    fn amend(self: &Rc<Self>) {
        let written = message(&self.message);
        let mut args = vec!["commit", "--quiet", "--amend"];
        if written.is_empty() {
            args.push("--no-edit");
        } else {
            args.extend(["-m", &written]);
        }
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        self.git("Amend", args, move |inner| {
            inner.sent(&written);
            inner.toast("Last commit amended");
        });
    }

    /// Clears the message, as committed with, `sent`, unless another was
    /// written meanwhile.
    fn sent(&self, sent: &str) {
        if !sent.is_empty() && message(&self.message) == sent {
            self.message.set_text("");
        }
    }

    /// Undoes the last commit, keeping its changes staged, and its message to
    /// commit again with, unless one is written.
    fn undo_commit(self: &Rc<Self>) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let said = Rc::new(RefCell::new(String::new()));
        let task = glib::clone!(
            #[strong]
            said,
            async move {
                if git::run(&top, ["rev-parse", "--verify", "--quiet", "HEAD~1"])
                    .await
                    .is_err()
                {
                    return Err("The last commit is the first, with none before it".to_owned());
                }
                let message = git::run(&top, ["log", "-1", "--format=%B"]).await?;
                git::run(&top, ["reset", "--soft", "--quiet", "HEAD~1"]).await?;
                said.replace(String::from_utf8_lossy(&message).trim().to_owned());
                Ok(())
            }
        );
        self.run("Undo Commit", task, move |inner| {
            if inner.untouched() {
                inner.shown.replace(None);
                inner.message.set_text(&said.take());
            }
            inner.toast("Commit undone, its changes staged");
        });
    }

    /// Stages the file at `path`, or unstages it if `unstage`, its old path
    /// too if it was renamed.
    fn stage(self: &Rc<Self>, path: &str, unstage: bool) {
        let mut args: Vec<OsString> = if unstage {
            vec!["reset".into(), "--quiet".into(), "--".into(), path.into()]
        } else {
            vec!["add".into(), "--all".into(), "--".into(), path.into()]
        };
        if let Some(from) = self.change(path).and_then(|change| change.from) {
            args.push(from.into());
        }
        self.git(if unstage { "Unstage" } else { "Stage" }, args, |_| {});
    }

    /// Discards the changes to the file at `path` that are not staged, once
    /// asked whether to: a file that git does not track goes to the trash.
    fn discard(self: &Rc<Self>, path: &str) {
        let (Some(top), Some(change), Some(window)) =
            (self.top.borrow().clone(), self.change(path), self.window())
        else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        let untracked = change.unstaged == '?';
        let name = display_name(&file);
        let body = if untracked {
            format!("“{name}” will be moved to the trash.")
        } else {
            format!("Changes to “{name}” that are not staged will be lost.")
        };
        let inner = Rc::downgrade(self);
        let path = path.to_owned();
        glib::spawn_future_local(async move {
            if !confirm(&window, "Discard Changes?", &body, "_Discard").await {
                return;
            }
            let Some(inner) = inner.upgrade() else {
                return;
            };
            if untracked {
                let task = async move {
                    (file.trash_future(glib::Priority::DEFAULT).await)
                        .map_err(|err| err.message().to_owned())
                };
                inner.run("Discard", task, |_| {});
            } else {
                inner.git("Discard", ["restore", "--worktree", "--", &path], |_| {});
            }
        });
    }

    /// Discards every change, staged or not, once asked whether to,
    /// resetting the files git tracks to the commit checked out, and moving
    /// those it does not track to the trash.
    fn reset(self: &Rc<Self>) {
        let (Some(top), Some(window), Some(commit)) = (
            self.top.borrow().clone(),
            self.window(),
            self.status.borrow().commit.clone(),
        ) else {
            return;
        };
        let (untracked, tracked) = {
            let status = self.status.borrow();
            let (untracked, tracked): (Vec<&Change>, Vec<&Change>) = status
                .changes
                .iter()
                .partition(|change| change.unstaged == '?');
            let paths = |changes: Vec<&Change>| -> Vec<PathBuf> {
                changes
                    .into_iter()
                    .map(|change| change.path.clone())
                    .collect()
            };
            (paths(untracked), paths(tracked))
        };
        let files = |count: usize| {
            if count == 1 {
                "1 file".to_owned()
            } else {
                format!("{count} files")
            }
        };
        let mut said = Vec::new();
        if !tracked.is_empty() {
            said.push(format!(
                "Changes to {} will be lost, as they are reset to {commit}.",
                files(tracked.len())
            ));
        }
        if !untracked.is_empty() {
            said.push(format!(
                "{} that git does not track will be moved to the trash.",
                files(untracked.len())
            ));
        }
        let body = said.join(" ");
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !confirm(&window, "Discard Changes?", &body, "_Discard").await {
                return;
            }
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let task = async move {
                if !tracked.is_empty() {
                    git::run(&top, ["reset", "--hard", "--quiet", "HEAD"]).await?;
                }
                for path in untracked {
                    (gio::File::for_path(top.join(path)))
                        .trash_future(glib::Priority::DEFAULT)
                        .await
                        .map_err(|err| err.message().to_owned())?;
                }
                Ok(())
            };
            inner.run("Discard", task, |_| {});
        });
    }

    /// Drops the latest stash, once asked whether to.
    fn drop_stash(self: &Rc<Self>) {
        let Some(window) = self.window() else {
            return;
        };
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let body = "The changes last stashed will be lost.";
            if !confirm(&window, "Drop Stash?", body, "_Drop").await {
                return;
            }
            if let Some(inner) = inner.upgrade() {
                inner.git("Drop Stash", ["stash", "drop", "--quiet"], |_| {});
            }
        });
    }

    /// Shows how the file at `path` has changed: what is `staged`, or what
    /// is not.
    fn diff(&self, path: &str, staged: bool) {
        let (Some(top), Some(change), Some(window)) =
            (self.top.borrow().clone(), self.change(path), self.window())
        else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        let target = Target {
            top,
            from: change.from.filter(|_| staged),
            staged,
            untracked: !staged && change.unstaged == '?',
        };
        window.show_diff(&file, target);
    }

    /// Opens the file at `path`, unless it is gone.
    fn open(&self, path: &str) {
        let (Some(top), Some(window)) = (self.top.borrow().clone(), self.window()) else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        if file.query_exists(gio::Cancellable::NONE) {
            window.visit_file(file);
        } else {
            window.toast(&format!("“{}” is deleted", display_name(&file)));
        }
    }
}

/// What an action of the page does, given the page.
type Activate = fn(&Rc<Inner>);

/// What an action of the page does, given the page and the action's text,
/// such as a path.
type ActivateWith = fn(&Rc<Inner>, &str);

/// Adds the page's actions to `inner`'s group.
fn add_actions(inner: &Rc<Inner>) {
    let plain: [(&str, Activate); 12] = [
        ("init", Inner::init),
        ("fetch", |inner| {
            inner.git("Fetch", ["fetch", "--all", "--quiet"], |inner| {
                inner.toast("Fetched");
            });
        }),
        ("pull", |inner| {
            inner.git("Pull", ["pull", "--quiet"], |inner| inner.toast("Pulled"));
        }),
        ("push", Inner::push),
        ("commit", Inner::commit),
        ("amend", Inner::amend),
        ("undo-commit", Inner::undo_commit),
        ("stash", |inner| {
            let args = ["stash", "push", "--include-untracked", "--quiet"];
            inner.git("Stash", args, |inner| inner.toast("Changes stashed"));
        }),
        ("apply-stash", |inner| {
            inner.git("Apply Stash", ["stash", "apply", "--quiet"], |_| {});
        }),
        ("pop-stash", |inner| {
            inner.git("Pop Stash", ["stash", "pop", "--quiet"], |_| {});
        }),
        ("drop-stash", Inner::drop_stash),
        ("reset", Inner::reset),
    ];
    for (name, activate) in plain {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(glib::clone!(
            #[weak]
            inner,
            move |_, _| activate(&inner)
        ));
        inner.actions.add_action(&action);
    }
    let with_text: [(&str, ActivateWith); 10] = [
        ("diff", |inner, path| inner.diff(path, false)),
        ("diff-staged", |inner, path| inner.diff(path, true)),
        ("stage", |inner, path| inner.stage(path, false)),
        ("unstage", |inner, path| inner.stage(path, true)),
        ("discard", Inner::discard),
        ("open", |inner, path| inner.open(path)),
        ("switch", |inner, branch| {
            inner.git("Switch Branch", ["switch", "--quiet", branch], |_| {});
        }),
        ("track", |inner, branch| {
            let args = ["switch", "--quiet", "--track", branch];
            inner.git("Switch Branch", args, |_| {});
        }),
        ("checkout", |inner, commit| {
            let args = ["switch", "--quiet", "--detach", commit];
            inner.git("Check Out Commit", args, |_| {});
        }),
        ("create-branch", |inner, branch| {
            let args = ["switch", "--quiet", "--create", branch];
            inner.git("New Branch", args, |_| {});
        }),
    ];
    for (name, activate) in with_text {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        action.connect_activate(glib::clone!(
            #[weak]
            inner,
            move |_, text| {
                if let Some(text) = text.and_then(glib::Variant::str) {
                    activate(&inner, text);
                }
            }
        ));
        inner.actions.add_action(&action);
    }
}

/// Asks in a dialog over `window`, with `heading` and `body`, whether to do
/// what a destructive button, `label`, does. Returns whether to.
async fn confirm(window: &Window, heading: &str, body: &str, label: &str) -> bool {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "_Cancel"), ("confirm", label)]);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.choose_future(Some(window)).await == "confirm"
}

/// The page saying that the project is not in a work tree, and its button
/// for making it one.
fn none_page() -> (adw::StatusPage, gtk::Button) {
    let init = gtk::Button::builder()
        .label("_Initialize Repository")
        .use_underline(true)
        .halign(gtk::Align::Center)
        .action_name("git.init")
        .css_classes(["pill"])
        .build();
    let none = adw::StatusPage::builder()
        .title("No Repository")
        .icon_name("builder-vcs-git-symbolic")
        .child(&init)
        .css_classes(["compact"])
        .build();
    (none, init)
}

/// The button showing the branch checked out, with `popover` for switching,
/// and its label, for the branch's name.
fn branch_button(popover: &gtk::Popover) -> (gtk::MenuButton, gtk::Label) {
    let branch = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    let label = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    label.append(&branch);
    label.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
    let button = gtk::MenuButton::builder()
        .child(&label)
        .hexpand(true)
        .tooltip_text("Switch Branch")
        .popover(popover)
        .build();
    (button, branch)
}

/// The list of `rows`, the changes, or while there are none, a page saying
/// so.
fn changes_page(rows: &gio::ListStore) -> gtk::Stack {
    let list = listing::view(rows, &factory());
    list.connect_activate(open_row);
    let clean = adw::StatusPage::builder()
        .title("No Changes")
        .icon_name("object-select-symbolic")
        .css_classes(["compact"])
        .build();
    let changes = gtk::Stack::builder().vexpand(true).build();
    changes.add_named(&clean, Some("none"));
    changes.add_named(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build(),
        Some("changes"),
    );
    changes
}

/// The foot of the page: a box for the message to commit with, and the
/// button to commit. Returns it, the message and the button.
fn composer() -> (gtk::Box, gtk::TextBuffer, gtk::Button) {
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(8)
        .right_margin(8)
        .build();
    let buffer = view.buffer();
    let placeholder = gtk::Label::builder()
        .label("Message")
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .margin_top(6)
        .margin_start(8)
        .can_target(false)
        .css_classes(["dim-label"])
        .build();
    buffer
        .bind_property("text", &placeholder, "visible")
        .transform_to(|_, text: String| Some(text.is_empty()))
        .sync_create()
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(60)
        .max_content_height(160)
        .propagate_natural_height(true)
        .build();
    let overlay = gtk::Overlay::builder().child(&scrolled).build();
    overlay.add_overlay(&placeholder);
    let commit = gtk::Button::builder()
        .label("Commit _All")
        .use_underline(true)
        .action_name("git.commit")
        .css_classes(["suggested-action"])
        .build();
    let composer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    composer.append(&gtk::Frame::builder().child(&overlay).build());
    composer.append(&commit);
    (composer, buffer, commit)
}

/// The message written in `buffer`, without the space around it.
fn message(buffer: &gtk::TextBuffer) -> String {
    let (start, end) = buffer.bounds();
    buffer.text(&start, &end, false).trim().to_owned()
}

/// What the work tree's changes are: whether any are staged, any are not,
/// and any conflict.
#[derive(Clone, Copy)]
struct State {
    staged: bool,
    unstaged: bool,
    conflicted: bool,
}

impl State {
    fn of(status: &Status) -> Self {
        let changes = &status.changes;
        Self {
            staged: (changes.iter()).any(|change| !change.conflicted && change.staged != '.'),
            unstaged: (changes.iter()).any(|change| !change.conflicted && change.unstaged != '.'),
            conflicted: changes.iter().any(|change| change.conflicted),
        }
    }

    /// Whether only some changes are staged, to commit alone.
    fn staged_only(self) -> bool {
        self.staged && self.unstaged
    }
}

/// The row of buttons for pulling and pushing, with their counts, for the
/// stash's menu, and for discarding changes. Returns it, and the buttons for pulling and pushing,
/// each with its count.
fn sync_row() -> (
    gtk::Box,
    (gtk::Button, gtk::Label),
    (gtk::Button, gtk::Label),
) {
    let (pull, behind) = sync_button("go-down-symbolic", "Pull", "git.pull");
    let (push, ahead) = sync_button("go-up-symbolic", "Push", "git.push");
    let stash = gtk::MenuButton::builder()
        .icon_name("vcs-stash-symbolic")
        .tooltip_text("Stash")
        .menu_model(&stash_menu())
        .build();
    let syncing = gtk::Box::builder()
        .homogeneous(true)
        .hexpand(true)
        .css_classes(["linked"])
        .build();
    syncing.append(&pull);
    syncing.append(&push);
    let discard = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Discard Changes")
        .action_name("git.reset")
        .css_classes(["destructive-action"])
        .build();
    let sync = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sync.append(&syncing);
    sync.append(&stash);
    sync.append(&discard);
    (sync, (pull, behind), (push, ahead))
}

/// A button for fetching, pulling or pushing: its `icon`, with a count, for
/// pulling and pushing, of how many commits there are to, and its `tooltip`,
/// activating `action`. Returns it and its count.
fn sync_button(icon: &str, tooltip: &str, action: &str) -> (gtk::Button, gtk::Label) {
    let count = gtk::Label::builder()
        .visible(false)
        .css_classes(["numeric"])
        .build();
    let content = gtk::Box::builder()
        .spacing(4)
        .halign(gtk::Align::Center)
        .build();
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&count);
    let button = gtk::Button::builder()
        .child(&content)
        .tooltip_text(tooltip)
        .action_name(action)
        .build();
    (button, count)
}

/// The button showing the commit checked out, with `popover`, listing the
/// branch's, and its label, for the commit.
fn commit_button(popover: &gtk::Popover) -> (gtk::MenuButton, gtk::Label) {
    let label = gtk::Label::builder().css_classes(["numeric"]).build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&label);
    content.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
    let button = gtk::MenuButton::builder()
        .child(&content)
        .tooltip_text("Commits")
        .popover(popover)
        .build();
    (button, label)
}

/// The popover listing the branch's commits, to check one out, with buttons
/// to amend and undo the last. Returns it and its list, for the commits.
fn commit_popover() -> (gtk::Popover, gtk::ListBox) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["navigation-sidebar"])
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(320)
        .propagate_natural_height(true)
        .build();
    let buttons = gtk::Box::builder().homogeneous(true).spacing(6).build();
    for (label, action) in [
        ("_Amend Last", "git.amend"),
        ("_Undo Last", "git.undo-commit"),
    ] {
        buttons.append(
            &gtk::Button::builder()
                .label(label)
                .use_underline(true)
                .action_name(action)
                .build(),
        );
    }
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .width_request(280)
        .build();
    content.append(&scrolled);
    content.append(&buttons);
    (gtk::Popover::builder().child(&content).build(), list)
}

/// Lists `commits` in `list`, the one checked out, `head`, marked, each
/// checking it out, but for the newest, which, if `tip` names the branch it
/// is the newest of, checks out the branch again.
fn fill_commits(list: &gtk::ListBox, commits: &[Commit], head: Option<&str>, tip: Option<&str>) {
    for (index, commit) in commits.iter().enumerate() {
        let current = head.is_some_and(|head| commit.hash.starts_with(head));
        let check = gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .opacity(if current { 1.0 } else { 0.0 })
            .build();
        let hash = gtk::Label::builder()
            .label(&commit.short)
            .css_classes(["numeric", "dim-label"])
            .build();
        let subject = gtk::Label::builder()
            .label(&commit.subject)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&check);
        content.append(&hash);
        content.append(&subject);
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .tooltip_text(format!("{}\n{}", commit.subject, commit.by))
            .build();
        if !current {
            let (action, target) = match tip {
                Some(branch) if index == 0 => ("git.switch", branch),
                _ => ("git.checkout", commit.hash.as_str()),
            };
            row.set_action_name(Some(action));
            row.set_action_target_value(Some(&target.to_variant()));
        }
        list.append(&row);
    }
}

/// The menu for stashing changes, and taking them back, keeping the stash or
/// not.
fn stash_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(Some("Push Stash"), Some("git.stash"));
    menu.append(Some("Apply Stash"), Some("git.apply-stash"));
    menu.append(Some("Pop Stash"), Some("git.pop-stash"));
    menu.append(Some("Drop Stash…"), Some("git.drop-stash"));
    menu
}

/// The popover listing the branches to switch to, with an entry to name a
/// new branch, activating `actions`' actions. Returns it and its list, for
/// the branches.
fn branch_popover(actions: &gio::SimpleActionGroup) -> (gtk::Popover, gtk::ListBox) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["navigation-sidebar"])
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(320)
        .propagate_natural_height(true)
        .build();
    let entry = gtk::Entry::builder()
        .placeholder_text("New Branch")
        .hexpand(true)
        .build();
    let create = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Create Branch")
        .sensitive(false)
        .build();
    let new = gtk::Box::builder().css_classes(["linked"]).build();
    new.append(&entry);
    new.append(&create);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .width_request(240)
        .build();
    content.append(&scrolled);
    content.append(&new);
    let popover = gtk::Popover::builder().child(&content).build();

    entry.connect_changed(glib::clone!(
        #[weak]
        create,
        move |entry| create.set_sensitive(!entry.text().trim().is_empty())
    ));
    let create_branch = glib::clone!(
        #[weak]
        actions,
        #[weak]
        entry,
        move || {
            let name = entry.text().trim().to_owned();
            if name.is_empty() {
                return;
            }
            entry.set_text("");
            actions.activate_action("create-branch", Some(&name.to_variant()));
        }
    );
    entry.connect_activate(glib::clone!(
        #[strong]
        create_branch,
        move |_| create_branch()
    ));
    create.connect_clicked(move |_| create_branch());
    (popover, list)
}

/// Lists `branches` in `list`: the work tree's own, the one checked out
/// marked, then its remotes', under a heading.
fn fill_branches(list: &gtk::ListBox, branches: &[Branch]) {
    let mut remote_heading = false;
    for branch in branches {
        if branch.remote && !remote_heading {
            remote_heading = true;
            let heading = gtk::Label::builder()
                .label("Remote Branches")
                .xalign(0.0)
                .margin_top(6)
                .css_classes(["heading", "dim-label"])
                .build();
            list.append(
                &gtk::ListBoxRow::builder()
                    .child(&heading)
                    .activatable(false)
                    .selectable(false)
                    .build(),
            );
        }
        let check = gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .opacity(if branch.current { 1.0 } else { 0.0 })
            .build();
        let name = gtk::Label::builder()
            .label(&branch.name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&check);
        content.append(&name);
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .tooltip_text(&branch.name)
            .build();
        if !branch.current {
            row.set_action_name(Some(if branch.remote {
                "git.track"
            } else {
                "git.switch"
            }));
            row.set_action_target_value(Some(&branch.name.to_variant()));
        }
        list.append(&row);
    }
}

/// The rows listing the changes of `status`, in the work tree at `top`: the
/// conflicts, then what is staged, then what is not.
fn rows(top: &gio::File, status: &Status) -> Vec<glib::BoxedAnyObject> {
    let mut rows = Vec::new();
    for section in [Section::Conflicts, Section::Staged, Section::Changes] {
        rows.extend(
            (status.changes.iter())
                .filter(|change| match section {
                    Section::Conflicts => change.conflicted,
                    Section::Staged => !change.conflicted && change.staged != '.',
                    Section::Changes => !change.conflicted && change.unstaged != '.',
                })
                .map(|change| Row {
                    section,
                    change: change.clone(),
                    heading: listing::heading(Some(top), &top.resolve_relative_path(&change.path)),
                }),
        );
    }
    rows.into_iter().map(glib::BoxedAnyObject::new).collect()
}

/// How a file has changed in `section`, as a letter, the style to colour it
/// in, and in words.
fn kind(section: Section, change: &Change) -> (&'static str, &'static str, &'static str) {
    if change.conflicted {
        return ("C", "error", "Conflicted");
    }
    let code = if section == Section::Staged {
        change.staged
    } else {
        change.unstaged
    };
    match code {
        '?' => ("U", "success", "Untracked"),
        'A' => ("A", "success", "Added"),
        'D' => ("D", "error", "Deleted"),
        'R' => ("R", "accent", "Renamed"),
        'C' => ("C", "accent", "Copied"),
        'T' => ("T", "warning", "Type Changed"),
        _ => ("M", "warning", "Modified"),
    }
}

/// A menu item activating the page's `action` with the text `target`.
fn item(label: &str, action: &str, target: Option<&str>) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(
        Some(&format!("git.{action}")),
        target.map(ToVariant::to_variant).as_ref(),
    );
    item
}

/// The menu of what can be done with `row`'s file.
fn row_menu(
    Row {
        section, change, ..
    }: &Row,
) -> gio::Menu {
    let menu = gio::Menu::new();
    let path = change.path.to_string_lossy();
    let path = Some(path.as_ref());
    let diff = if *section == Section::Staged {
        "diff-staged"
    } else {
        "diff"
    };
    menu.append_item(&item("Show Changes", diff, path));
    menu.append_item(&item("Open File", "open", path));
    if *section == Section::Changes {
        let changes = gio::Menu::new();
        changes.append_item(&item("Discard Changes…", "discard", path));
        menu.append_section(None, &changes);
    }
    menu
}

/// Makes the rows of the changes: a letter for how a file has changed, its
/// name and folder, and a box to tick to stage it, or untick to unstage it.
fn factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let item = list_item(item);
        let letter = gtk::Label::builder()
            .width_chars(1)
            .css_classes(["git-status"])
            .build();
        let name = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .use_markup(true)
            .build();
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&letter);
        content.append(&name);
        content.append(&check);
        let shown = item.downgrade();
        content.add_controller(menu_on_click(move |_| {
            let object = shown
                .upgrade()?
                .item()
                .and_downcast::<glib::BoxedAnyObject>()?;
            Some(row_menu(&object.borrow::<Row>()))
        }));
        item.set_child(Some(&content));
    });
    factory.connect_bind(|_, item| bind(list_item(item)));
    factory
}

/// Shows the file that `item` holds.
fn bind(item: &gtk::ListItem) {
    let Some(content) = item.child() else {
        return;
    };
    let letter = content.first_child();
    let name = letter.as_ref().and_then(gtk::Widget::next_sibling);
    let check = name.as_ref().and_then(gtk::Widget::next_sibling);
    let (Some(letter), Some(name), Some(check)) = (
        letter.and_downcast::<gtk::Label>(),
        name.and_downcast::<gtk::Label>(),
        check.and_downcast::<gtk::CheckButton>(),
    ) else {
        return;
    };
    let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
        return;
    };
    let Row {
        section,
        change,
        heading,
    } = &*object.borrow::<Row>();
    let (code, style, said) = kind(*section, change);
    letter.set_label(code);
    letter.set_css_classes(&["git-status", style]);
    letter.set_tooltip_text(Some(said));
    name.set_markup(heading);
    let path = change.path.to_string_lossy().into_owned();
    name.set_tooltip_text(Some(&match &change.from {
        Some(from) => format!("{path}, renamed from {}", from.to_string_lossy()),
        None => path.clone(),
    }));
    // Whether the box is ticked, and what unticking or ticking it does.
    let (ticked, tooltip, action) = match section {
        Section::Staged => (true, "Unstage", "git.unstage"),
        Section::Conflicts => (false, "Mark Resolved", "git.stage"),
        Section::Changes => (false, "Stage", "git.stage"),
    };
    // Ticked as it is before it does anything again.
    check.set_action_name(None);
    check.set_active(ticked);
    check.set_tooltip_text(Some(tooltip));
    check.set_action_target_value(Some(&path.to_variant()));
    check.set_action_name(Some(action));
}

/// Shows how the file of the row at `position` in `list` has changed.
fn open_row(list: &gtk::ListView, position: u32) {
    let Some(object) = (list.model())
        .and_then(|model| model.item(position))
        .and_downcast::<glib::BoxedAnyObject>()
    else {
        return;
    };
    let Row {
        section, change, ..
    } = &*object.borrow::<Row>();
    let path = change.path.to_string_lossy().to_variant();
    let action = if *section == Section::Staged {
        "git.diff-staged"
    } else {
        "git.diff"
    };
    let _ = list.activate_action(action, Some(&path));
}
