//! The sidebar's page for git: the branch checked out, to switch from,
//! fetching, pulling and pushing, a button to commit what is staged,
//! asking for a message, buttons to stage every change, unstage it, or
//! discard it, once asked, and what has changed, by path, with how many
//! characters, faded while not staged, to look at, or from its menu to
//! stage, unstage, discard, once asked, or go to.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib, pango};

use crate::diff::Target;
use crate::git::{self, Branch, Change, Count, Status};
use crate::sidebar::listing::{self, list_item};
use crate::ui::{
    DISCARD_ICON, Latest, STAGE_ICON, Timer, UNSTAGE_ICON, confirm, display_name, menu_on_click,
};
use crate::window::{Hold, Window};

/// How long after git's own files change the page asks git again, so that a
/// burst of changes, as committing makes, asks once.
const SETTLE: Duration = Duration::from_millis(200);

/// What the page has git do that may change files in the work tree, by the
/// name it gives the work, which language servers then hear of.
const TOUCHING: &[&str] = &[
    "Discard",
    "Pull",
    "Merge",
    "Switch Branch",
    "Stash",
    "Apply Stash",
    "Pop Stash",
];

/// How long git is at work for the page before a spinner says so.
const SPIN: Duration = Duration::from_millis(400);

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
    /// The file's path, from the project's folder if it is in it, or else
    /// from the top of the work tree.
    name: String,
    /// How many characters its changes in the list add and remove, if
    /// known.
    count: Option<Count>,
}

/// How many characters the changes to each file add and remove, by its path
/// from the top of the work tree: those staged, and those not, untracked
/// files' among them.
#[derive(Default, PartialEq)]
struct Counts {
    staged: HashMap<PathBuf, Count>,
    unstaged: HashMap<PathBuf, Count>,
}

impl Counts {
    /// The counts of the work tree at `top`, whose changes are `status`'s.
    /// Those git cannot give are left out.
    /// Git is asked for both at once, and untracked files are read at once.
    async fn of(top: &Path, status: &Status) -> Self {
        let untracked = (status.changes.iter())
            .filter(|change| change.unstaged == '?')
            .map(|change| async move {
                let count = git::untracked_count(top, &change.path).await?;
                Some((change.path.clone(), count))
            });
        let (staged, unstaged, untracked) = futures_util::future::join3(
            git::counts(top, true),
            git::counts(top, false),
            futures_util::future::join_all(untracked),
        )
        .await;
        let mut unstaged = unstaged.unwrap_or_default();
        unstaged.extend(untracked.into_iter().flatten());
        Self {
            staged: staged.unwrap_or_default(),
            unstaged,
        }
    }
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
    counts: RefCell<Counts>,
    rows: gio::ListStore,
    /// The changes, or that there are none.
    changes: gtk::Stack,
    /// The message to commit with, as last written, kept until committed
    /// with.
    draft: RefCell<Draft>,
    /// The button to commit, and the buttons to stage, unstage and discard
    /// every change, shown only while something has changed or a merge is
    /// under way.
    bulk: gtk::Box,
    /// The button to commit what is staged.
    commit: gtk::Button,
    /// The branch checked out, on the button for switching.
    branch: gtk::Label,
    /// How many commits there are to pull, and to push.
    behind: gtk::Label,
    ahead: gtk::Label,
    pull: gtk::Button,
    push: gtk::Button,
    /// The button to undo the last commit, which says why it cannot, when
    /// it cannot.
    undo: gtk::Button,
    /// How many stashes there are, on the stash's button.
    stashes: gtk::Label,
    /// The page's actions, under `git`.
    actions: gio::SimpleActionGroup,
    /// Whether git is at work for the page, which then waits for it, doing
    /// nothing else asked meanwhile.
    busy: Cell<bool>,
    /// The button to fetch, or while git has been at work a while, a
    /// spinner.
    fetching: gtk::Stack,
    /// How long until the spinner shows, so that quick work, such as
    /// staging, does not flash it.
    spin: Timer,
    /// What git may have changed files in the work tree from, to tell of
    /// what changed once the state is known.
    touched: RefCell<Option<Touched>>,
    /// The popover for switching branches, closed as one is chosen.
    branches: gtk::Popover,
    refreshing: Latest,
    settle: Timer,
}

impl Default for Git {
    fn default() -> Self {
        let actions = gio::SimpleActionGroup::new();

        let (none, init) = none_page();

        // The branch, and fetching, or a spinner.
        let (popover, branch_list) = branch_popover(&actions);
        let (branches, branch) = branch_button(&popover);
        let (fetch, _) = sync_button("view-refresh-symbolic", "Fetch", "git.fetch");
        let fetching = gtk::Stack::new();
        fetching.add_named(&fetch, Some("fetch"));
        fetching.add_named(&adw::Spinner::new(), Some("busy"));
        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top_row.append(&branches);
        top_row.append(&fetching);

        let (sync, (pull, behind), (push, ahead), undo, stashes) = sync_row();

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

        let (bulk, commit) = bulk();
        changes.set_vexpand(true);

        let repository = gtk::Box::new(gtk::Orientation::Vertical, 0);
        repository.append(&controls);
        repository.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        repository.append(&bulk);
        repository.append(&changes);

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
            counts: RefCell::default(),
            rows,
            changes,
            draft: RefCell::default(),
            bulk,
            commit,
            branch,
            behind,
            ahead,
            pull,
            push,
            undo,
            stashes,
            actions,
            busy: Cell::new(false),
            spin: Timer::default(),
            touched: RefCell::default(),
            fetching,
            branches: popover.clone(),
            refreshing: Latest::default(),
            settle: Timer::default(),
        }));
        let inner = &git.0;
        add_actions(inner);
        // The branches are listed anew as they show.
        popover.connect_show(glib::clone!(
            #[weak]
            inner,
            move |_| inner.list_branches(&branch_list)
        ));
        // Asked again as it shows, as files may have changed meanwhile.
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
        inner.top.take();
        inner.monitor.take();
        inner.refresh();
    }

    /// Asks git again for the work tree's state, as files may have changed,
    /// whether or not the page shows, as the Git toggle counts the changes.
    pub fn refresh(&self) {
        self.0.refresh();
    }

    /// Asks git again once files have stopped coming and going for a
    /// moment, as moving, adding or removing one changes what git says.
    pub fn refresh_soon(&self) {
        self.0.refresh_soon();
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

    fn window(&self) -> Option<Window> {
        self.widget.root().and_downcast()
    }

    fn refresh(self: &Rc<Self>) {
        let Some(root) = self.root.borrow().clone() else {
            return;
        };
        let inner = Rc::downgrade(self);
        self.refreshing.run(async move {
            let found = match git::work_tree(&root).await {
                Ok(Some((top, dir))) => match git::status(&top, &dir).await {
                    Ok(status) => {
                        let counts = Counts::of(&top, &status).await;
                        Ok(Some((top, dir, status, counts)))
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
                Ok(Some((top, dir, status, counts))) => {
                    inner.show_status(&top, &dir, status, counts);
                }
                Ok(None) => inner.show_none("The project is not in a git repository.", true),
                Err(err) => inner.show_none(&err, false),
            }
        });
    }

    /// Says that there is no work tree, `why`, offering to make one if `init`.
    fn show_none(&self, why: &str, init: bool) {
        // Git's work done, with no work tree to say what it changed, its hold
        // going with it.
        if self.touched.take().is_some()
            && let Some(window) = self.window()
        {
            window.files_changed(&[]);
        }
        self.top.take();
        self.monitor.take();
        self.none.set_description(Some(why));
        self.init.set_visible(init);
        self.widget.set_visible_child_name("none");
        self.update_actions();
        if let Some(window) = self.window() {
            window.show_changes(0);
        }
    }

    /// Shows the state, `status`, of the work tree at `top`, with `counts` of
    /// its changes, watching its git directory, `dir`.
    fn show_status(self: &Rc<Self>, top: &Path, dir: &Path, status: Status, counts: Counts) {
        // Once git is done, not as it changes its own files meanwhile.
        if let Some(touched) = (!self.busy.get()).then(|| self.touched.take()).flatten() {
            self.tell_servers(top, touched, &status);
        }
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
        for (label, count) in [
            (&self.behind, status.behind),
            (&self.ahead, status.ahead),
            (&self.stashes, status.stashes),
        ] {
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
        // A merge just begun, with the message git suggests, unless another
        // is written.
        if let Some(suggested) = (status.merge.as_deref())
            .filter(|_| self.status.borrow().merge.is_none() && self.draft.borrow().is_empty())
        {
            self.draft.replace(Draft::of(suggested));
        }
        if moved || *self.status.borrow() != status || *self.counts.borrow() != counts {
            let root = self.root.borrow().clone().unwrap_or_else(|| top.to_owned());
            let rows = rows(top, &root, &status, &counts);
            self.rows.splice(0, self.rows.n_items(), &rows);
            self.changes
                .set_visible_child_name(if rows.is_empty() { "none" } else { "changes" });
            self.status.replace(status);
            self.counts.replace(counts);
        }
        self.update_actions();
        if let Some(window) = self.window() {
            window.show_changes(self.status.borrow().changes.len());
            // Files' changes may have changed too.
            window.refresh_diffs();
        }
    }

    /// Tells the window which files in the work tree at `top` git may have
    /// changed, `touched`: those changed before it did, or now, by `status`,
    /// and if it checked out another commit than before, those that differ
    /// between the two. Then the editors' hold ends.
    fn tell_servers(&self, top: &Path, touched: Touched, status: &Status) {
        let Some(window) = self.window() else {
            return;
        };
        let Touched {
            before,
            commit,
            hold,
        } = touched;
        let mut paths = before;
        paths.extend(changed_paths(status));
        let commits = commit
            .zip(status.commit.clone())
            .filter(|(old, new)| old != new);
        let top = top.to_owned();
        glib::spawn_future_local(async move {
            if let Some((old, new)) = commits {
                let args = ["diff", "--name-only", "-z", "--no-renames", &old, &new];
                if let Ok(out) = git::run(&top, args).await {
                    paths.extend(
                        (out.split(|&byte| byte == 0))
                            .filter(|path| !path.is_empty())
                            .map(|path| PathBuf::from(std::ffi::OsStr::from_bytes(path))),
                    );
                }
            }
            paths.sort();
            paths.dedup();
            let paths: Vec<PathBuf> = paths.into_iter().map(|path| top.join(path)).collect();
            window.files_changed(&paths);
            drop(hold);
        });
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
            if let Some(inner) = inner.upgrade() {
                inner.refresh_soon();
            }
        });
        self.monitor.replace(Some((dir.to_owned(), monitor)));
    }

    /// Asks git again once [`SETTLE`] has passed without another call.
    fn refresh_soon(self: &Rc<Self>) {
        let later = Rc::downgrade(self);
        self.settle.start(SETTLE, move || {
            if let Some(inner) = later.upgrade() {
                inner.refresh();
            }
        });
    }

    /// Enables what can be done now. While git is at work, all stays as
    /// it was, so that quick work does not flash the buttons insensitive,
    /// as [`Self::run`] waits for it anyway.
    fn update_actions(&self) {
        if !self.busy.get() {
            self.spin.stop();
            self.fetching.set_visible_child_name("fetch");
        }
        let repository = self.top.borrow().is_some();
        let state = State::of(&self.status.borrow());
        let committed = self.status.borrow().commit.is_some();
        self.commit.set_label(state.commit_label());
        let changed = state.staged || state.unstaged || state.conflicted;
        self.bulk
            .set_visible(repository && (changed || state.merging));
        for name in self.actions.list_actions() {
            let enabled = match name.as_str() {
                "init" => !repository,
                "commit" => repository && !state.conflicted && (state.staged || state.merging),
                "stage-all" => repository && state.unstaged,
                "unstage-all" => repository && state.staged,
                "undo-commit" => {
                    let why = repository.then(|| self.cannot_undo()).flatten();
                    self.undo
                        .set_tooltip_text(Some(why.as_deref().unwrap_or(UNDO)));
                    repository && why.is_none()
                }
                "stash" => repository && (state.staged || state.unstaged),
                "apply-stash" | "pop-stash" | "drop-stash" => {
                    repository && self.status.borrow().stashes > 0
                }
                "reset" => {
                    repository && committed && (state.staged || state.unstaged || state.conflicted)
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

    /// Why the last commit cannot be undone now, if it cannot: as git will
    /// not reset softly while a merge is under way, or while files conflict,
    /// nor should it while git has stopped part way through a rebase,
    /// cherry-pick or revert, nor once pushed, which only a force push
    /// would undo.
    fn cannot_undo(&self) -> Option<String> {
        let status = self.status.borrow();
        let state = State::of(&status);
        Some(if status.commit.is_none() {
            "No commit to undo".to_owned()
        } else if state.merging {
            "Cannot undo the last commit during a merge".to_owned()
        } else if let Some(underway) = status.underway {
            format!("Cannot undo the last commit during a {}", underway.name())
        } else if state.conflicted {
            "Cannot undo the last commit while files conflict".to_owned()
        } else if status.upstream.is_some() && status.ahead == 0 {
            "Cannot undo a commit once pushed".to_owned()
        } else {
            return None;
        })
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
        if TOUCHING.contains(&what) {
            let status = self.status.borrow();
            let mut before = changed_paths(&status);
            // Begun before the last such task was taken up: what both may
            // have changed, since the commit before both, under its hold.
            let touched = match self.touched.take() {
                Some(earlier) => {
                    before.extend(earlier.before);
                    Touched { before, ..earlier }
                }
                None => Touched {
                    before,
                    commit: status.commit.clone(),
                    hold: self.window().map(|window| window.hold_changes()),
                },
            };
            self.touched.replace(Some(touched));
        }
        let later = Rc::downgrade(self);
        self.spin.start(SPIN, move || {
            if let Some(inner) = later.upgrade().filter(|inner| inner.busy.get()) {
                inner.fetching.set_visible_child_name("busy");
            }
        });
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

    /// Asks whether to delete the branch `local` here, and `remote`'s branch
    /// `name`, there too, either of which may be empty, for none, and if so
    /// deletes them, unless they are not merged into the branch checked out,
    /// as `git branch -d` says.
    fn delete_branch(self: &Rc<Self>, local: String, remote: String, name: String) {
        let (Some(top), Some(window)) = (self.top.borrow().clone(), self.window()) else {
            return;
        };
        // Closed first, as it would show over the dialog.
        self.branches.popdown();
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let body = match (local.is_empty(), remote.is_empty()) {
                (false, true) => format!("The branch “{local}” will be deleted."),
                (false, false) => {
                    format!("The branch “{local}” will be deleted, and “{name}” on {remote}.")
                }
                _ => format!("The branch “{name}” will be deleted on {remote}."),
            };
            if !confirm(&window, "Delete Branch?", &body, "_Delete").await {
                return;
            }
            let Some(inner) = inner.upgrade() else {
                return;
            };
            inner.run(
                "Delete Branch",
                async move {
                    let local = Some(local.as_str()).filter(|local| !local.is_empty());
                    let remote = Some(remote.as_str()).filter(|remote| !remote.is_empty());
                    let remote = remote.map(|remote| (remote, name.as_str()));
                    git::delete_branch(&top, local, remote).await
                },
                |inner| inner.toast("Branch deleted"),
            );
        });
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

    /// Asks for a message, then commits with it what is staged. The message
    /// is kept, as a draft, until committed with.
    fn commit(self: &Rc<Self>) {
        let (Some(top), Some(window)) = (self.top.borrow().clone(), self.window()) else {
            return;
        };
        let state = State::of(&self.status.borrow());
        let draft = self.draft.borrow().clone();
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (draft, chosen) = compose(&window, state.commit_label(), draft).await;
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let written = draft.message();
            inner.draft.replace(draft);
            if !chosen {
                return;
            }
            let task = async move {
                git::run(&top, ["commit", "--quiet", "-m", &written])
                    .await
                    .map(drop)
            };
            inner.run("Commit", task, |inner| {
                inner.draft.take();
            });
        });
    }

    /// Stages the file at `path`, or unstages it if `unstage`, its old path
    /// too if it was renamed.
    fn stage(self: &Rc<Self>, path: &str, unstage: bool) {
        let mut paths: Vec<OsString> = vec![path.into()];
        paths.extend(
            self.change(path)
                .and_then(|change| change.from)
                .map(OsString::from),
        );
        let args = if unstage {
            self.unstaging(paths)
        } else {
            ["add", "--all", "--"]
                .map(OsString::from)
                .into_iter()
                .chain(paths)
                .collect()
        };
        self.git(if unstage { "Unstage" } else { "Stage" }, args, |_| {});
    }

    /// The arguments that unstage `paths`: resetting them to the commit
    /// checked out, or before the first commit, as there is none to reset
    /// to, taking them out of the index, leaving the files as they are.
    fn unstaging(&self, paths: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
        let committed = self.status.borrow().commit.is_some();
        let unstage: &[&str] = if committed {
            &["reset", "--quiet", "--"]
        } else {
            &[
                "rm",
                "--cached",
                "--force",
                "--quiet",
                "--ignore-unmatch",
                "--",
            ]
        };
        (unstage.iter().map(OsString::from)).chain(paths).collect()
    }

    /// Discards the changes to the file at `path`, unstaging them first if
    /// any are staged: a file that git then does not track goes to the
    /// trash, and a renamed one comes back as it was.
    fn discard(self: &Rc<Self>, path: &str) {
        let (Some(top), Some(change)) = (self.top.borrow().clone(), self.change(path)) else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        let staged = change.staged != '.';
        // Added, renamed or copied, a file is untracked once unstaged.
        let untracked = change.unstaged == '?' || matches!(change.staged, 'A' | 'R' | 'C');
        // The file renamed, back where it was, unless another is there now.
        let restored =
            (change.from.clone()).filter(|from| change.staged == 'R' && !top.join(from).exists());
        let unstage = self.unstaging(
            std::iter::once(OsString::from(path)).chain(change.from.map(OsString::from)),
        );
        let path = path.to_owned();
        let task = async move {
            if staged {
                git::run(&top, unstage).await?;
            }
            if untracked {
                match file.trash_future(glib::Priority::DEFAULT).await {
                    // Gone already, as one added then deleted is.
                    Err(err) if !err.matches(gio::IOErrorEnum::NotFound) => {
                        return Err(err.message().to_owned());
                    }
                    _ => {}
                }
            } else {
                git::run(&top, ["restore", "--worktree", "--", &path]).await?;
            }
            if let Some(from) = restored {
                let restore: [OsString; 4] = [
                    "restore".into(),
                    "--worktree".into(),
                    "--".into(),
                    from.into(),
                ];
                git::run(&top, restore).await?;
            }
            Ok(())
        };
        self.run("Discard", task, |_| {});
    }

    /// Stages every change but conflicts, which are to be resolved first.
    fn stage_all(self: &Rc<Self>) {
        let paths: Vec<OsString> = (self.status.borrow().changes.iter())
            .filter(|change| !change.conflicted && change.unstaged != '.')
            .map(|change| change.path.clone().into_os_string())
            .collect();
        if paths.is_empty() {
            return;
        }
        let args = ["add".into(), "--all".into(), "--".into()]
            .into_iter()
            .chain(paths);
        self.git("Stage", args, |_| {});
    }

    /// Undoes the last commit, keeping its changes, staged, and its message,
    /// as the draft to commit with again. The first commit is undone too,
    /// leaving the branch with none, but a merge commit is not.
    fn undo_commit(self: &Rc<Self>) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let message = Rc::new(RefCell::new(String::new()));
        let written = message.clone();
        let task = async move {
            let parents = git::run(&top, ["rev-list", "--parents", "-n", "1", "HEAD"]).await?;
            // The commit, then its parents.
            let parents =
                (String::from_utf8_lossy(&parents).split_whitespace().count()).saturating_sub(1);
            let text = git::run(&top, ["log", "-1", "--format=%B"]).await?;
            written.replace(String::from_utf8_lossy(&text).trim().to_owned());
            match parents {
                0 => git::run(&top, ["update-ref", "-d", "HEAD"]).await.map(drop),
                1 => git::run(&top, ["reset", "--soft", "--quiet", "HEAD~1"])
                    .await
                    .map(drop),
                _ => Err("A merge commit cannot be undone".to_owned()),
            }
        };
        self.run("Undo Commit", task, move |inner| {
            inner.draft.replace(Draft::of(&message.borrow()));
            inner.toast("Commit undone");
        });
    }

    /// Unstages every change staged, but conflicts, which are not.
    fn unstage_all(self: &Rc<Self>) {
        let mut paths: Vec<OsString> = Vec::new();
        for change in (self.status.borrow().changes.iter())
            .filter(|change| !change.conflicted && change.staged != '.')
        {
            paths.push(change.path.clone().into_os_string());
            paths.extend(change.from.clone().map(PathBuf::into_os_string));
        }
        if paths.is_empty() {
            return;
        }
        let args = self.unstaging(paths);
        self.git("Unstage", args, |_| {});
    }

    /// Asks in a dialog, with `heading` and `body`, whether to discard
    /// changes, and if so, does `discard`.
    fn ask(
        self: &Rc<Self>,
        heading: &'static str,
        body: String,
        discard: impl FnOnce(&Rc<Self>) + 'static,
    ) {
        let Some(window) = self.window() else {
            return;
        };
        let inner = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if !confirm(&window, heading, &body, "_Discard").await {
                return;
            }
            if let Some(inner) = inner.upgrade() {
                discard(&inner);
            }
        });
    }

    /// Asks whether to discard the changes to the file at `path`, those not
    /// staged alone if `unstaged`, and if so, discards them.
    fn ask_discard(self: &Rc<Self>, path: &str, unstaged: bool) {
        let Some(change) = self.change(path) else {
            return;
        };
        let untracked =
            change.unstaged == '?' || (!unstaged && matches!(change.staged, 'A' | 'R' | 'C'));
        let body = if untracked {
            format!("“{path}” will be moved to the trash.")
        } else if unstaged {
            format!("The changes to “{path}” that are not staged will be lost.")
        } else {
            format!("All changes to “{path}”, staged or not, will be lost.")
        };
        let path = path.to_owned();
        self.ask("Discard Changes?", body, move |inner| {
            if unstaged {
                inner.discard_unstaged(&path);
            } else {
                inner.discard(&path);
            }
        });
    }

    /// Discards the changes to the file at `path` that are not staged,
    /// keeping those that are: a file git does not track goes to the
    /// trash.
    fn discard_unstaged(self: &Rc<Self>, path: &str) {
        let (Some(top), Some(change)) = (self.top.borrow().clone(), self.change(path)) else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        let path = path.to_owned();
        let task = async move {
            if change.unstaged == '?' {
                return match file.trash_future(glib::Priority::DEFAULT).await {
                    Err(err) if !err.matches(gio::IOErrorEnum::NotFound) => {
                        Err(err.message().to_owned())
                    }
                    _ => Ok(()),
                };
            }
            git::run(&top, ["restore", "--worktree", "--", &path])
                .await
                .map(drop)
        };
        self.run("Discard", task, |_| {});
    }

    /// Discards every change, staged or not, resetting the files git tracks
    /// to the commit checked out, and moving those it does not track to the
    /// trash.
    fn reset(self: &Rc<Self>) {
        let Some(top) = self.top.borrow().clone() else {
            return;
        };
        let status = self.status.borrow();
        let (untracked, tracked): (Vec<&Change>, Vec<&Change>) =
            (status.changes.iter()).partition(|change| change.unstaged == '?');
        let paths = |changes: Vec<&Change>| -> Vec<PathBuf> {
            (changes.into_iter())
                .map(|change| change.path.clone())
                .collect()
        };
        let (untracked, tracked) = (paths(untracked), paths(tracked));
        drop(status);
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
        self.run("Discard", task, |_| {});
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

    /// Shows how the file at `path` has changed.
    fn diff(&self, path: &str) {
        let (Some(top), Some(change), Some(window)) =
            (self.top.borrow().clone(), self.change(path), self.window())
        else {
            return;
        };
        let file = gio::File::for_path(top.join(path));
        window.show_diff(
            &file,
            Target {
                top,
                from: change.from,
            },
        );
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
    let plain: [(&str, Activate); 13] = [
        ("init", Inner::init),
        ("fetch", |inner| {
            inner.git("Fetch", ["fetch", "--all", "--prune", "--quiet"], |inner| {
                inner.toast("Fetched");
            });
        }),
        ("pull", |inner| {
            inner.git("Pull", ["pull", "--quiet"], |inner| inner.toast("Pulled"));
        }),
        ("push", Inner::push),
        ("commit", Inner::commit),
        ("stage-all", Inner::stage_all),
        ("undo-commit", Inner::undo_commit),
        ("unstage-all", Inner::unstage_all),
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
        ("reset", |inner| {
            let body =
                "Every change will be discarded and untracked files moved to the trash.".to_owned();
            inner.ask("Discard All Changes?", body, Inner::reset);
        }),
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
        ("diff", |inner, path| inner.diff(path)),
        ("stage", |inner, path| inner.stage(path, false)),
        ("unstage", |inner, path| inner.stage(path, true)),
        ("discard", |inner, path| inner.ask_discard(path, false)),
        ("discard-unstaged", |inner, path| {
            inner.ask_discard(path, true);
        }),
        ("open", |inner, path| inner.open(path)),
        ("switch", |inner, branch| {
            inner.git("Switch Branch", ["switch", "--quiet", branch], |_| {});
        }),
        ("track", |inner, branch| {
            let args = ["switch", "--quiet", "--track", branch];
            inner.git("Switch Branch", args, |_| {});
        }),
        ("merge", |inner, branch| {
            let args = ["merge", "--no-edit", "--quiet", branch];
            inner.git("Merge", args, |inner| inner.toast("Merged"));
        }),
        ("create-branch", |inner, branch| {
            let args = ["switch", "--quiet", "--create", branch];
            inner.git("New Branch", args, |_| {});
        }),
    ];
    // The branch here, the remote, and the branch's name, each but the
    // last empty for none.
    let delete = gio::SimpleAction::new(
        "delete-branch",
        Some(glib::VariantTy::new("(sss)").expect("the type is valid")),
    );
    delete.connect_activate(glib::clone!(
        #[weak]
        inner,
        move |_, target| {
            if let Some((local, remote, name)) =
                target.and_then(glib::Variant::get::<(String, String, String)>)
            {
                inner.delete_branch(local, remote, name);
            }
        }
    ));
    inner.actions.add_action(&delete);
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

/// The button to commit what is staged, in the accent colour, then the
/// buttons to stage every change, to unstage every change, and to discard
/// every change, in red, side by side. Returns them, and the button to
/// commit.
fn bulk() -> (gtk::Box, gtk::Button) {
    let commit = gtk::Button::builder()
        .label("_Commit")
        .use_underline(true)
        .hexpand(true)
        .action_name("git.commit")
        .css_classes(["suggested-action"])
        .build();
    let button = |icon: &str, tooltip: &str, action: &str| {
        gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tooltip)
            .action_name(action)
            .build()
    };
    let stage = button(STAGE_ICON, "Stage All", "git.stage-all");
    let unstage = button(UNSTAGE_ICON, "Unstage All", "git.unstage-all");
    let discard = button(DISCARD_ICON, "Discard All", "git.reset");
    discard.add_css_class("destructive-action");
    let bulk = gtk::Box::builder()
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .visible(false)
        .build();
    bulk.append(&commit);
    bulk.append(&stage);
    bulk.append(&unstage);
    bulk.append(&discard);
    (bulk, commit)
}

/// A message to commit with, as written: its subject, and its description.
#[derive(Clone, Default)]
struct Draft {
    subject: String,
    description: String,
}

impl Draft {
    /// The draft of `message`: its first line as its subject, and the rest,
    /// after the blank line, as its description.
    fn of(message: &str) -> Self {
        let (subject, description) = message.split_once('\n').unwrap_or((message, ""));
        Self {
            subject: subject.trim().to_owned(),
            description: description.trim().to_owned(),
        }
    }

    fn is_empty(&self) -> bool {
        self.subject.trim().is_empty() && self.description.trim().is_empty()
    }

    /// The message: the subject, then a blank line and the description, if
    /// there is one, without the space around either.
    fn message(&self) -> String {
        let (subject, description) = (self.subject.trim(), self.description.trim());
        if description.is_empty() {
            subject.to_owned()
        } else {
            format!("{subject}\n\n{description}")
        }
    }
}

/// Asks in a dialog over `window` for a message to commit with, a subject
/// and a description, starting from `draft`, to do what `label`, the
/// button committing, says. Returns the draft as left, and whether to
/// commit with it.
async fn compose(window: &Window, label: &str, draft: Draft) -> (Draft, bool) {
    let subject = gtk::Entry::builder()
        .placeholder_text("Subject")
        .text(&draft.subject)
        .activates_default(true)
        .build();
    let description = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(8)
        .right_margin(8)
        .build();
    let buffer = description.buffer();
    buffer.set_text(&draft.description);
    let placeholder = gtk::Label::builder()
        .label("Description")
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
        .child(&description)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(120)
        .build();
    let overlay = gtk::Overlay::builder().child(&scrolled).build();
    overlay.add_overlay(&placeholder);
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);
    fields.append(&subject);
    fields.append(&gtk::Frame::builder().child(&overlay).build());

    let dialog = adw::AlertDialog::builder()
        .heading(label.replace('_', ""))
        .extra_child(&fields)
        .prefer_wide_layout(true)
        .default_response("commit")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "_Cancel"), ("commit", "C_ommit")]);
    dialog.set_response_appearance("commit", adw::ResponseAppearance::Suggested);
    // Committing waits for a subject.
    let subjected = |subject: &gtk::Entry| !subject.text().trim().is_empty();
    dialog.set_response_enabled("commit", subjected(&subject));
    subject.connect_changed(glib::clone!(
        #[weak]
        dialog,
        move |subject| dialog.set_response_enabled("commit", subjected(subject))
    ));
    dialog.set_focus(Some(&subject));
    let chosen = dialog.choose_future(Some(window)).await == "commit";
    let (start, end) = buffer.bounds();
    let draft = Draft {
        subject: subject.text().into(),
        description: buffer.text(&start, &end, false).into(),
    };
    (draft, chosen)
}

/// What the work tree's changes are: whether any are staged, any are not,
/// and any conflict, and whether a merge is under way, to commit even with
/// none.
#[derive(Clone, Copy)]
#[expect(clippy::struct_excessive_bools, reason = "what is so, or not")]
struct State {
    staged: bool,
    unstaged: bool,
    conflicted: bool,
    merging: bool,
}

impl State {
    /// What the button to commit says it commits.
    fn commit_label(self) -> &'static str {
        if self.merging && !self.staged {
            "Commit _Merge"
        } else {
            "_Commit"
        }
    }

    fn of(status: &Status) -> Self {
        let changes = &status.changes;
        Self {
            staged: (changes.iter()).any(|change| !change.conflicted && change.staged != '.'),
            unstaged: (changes.iter()).any(|change| !change.conflicted && change.unstaged != '.'),
            conflicted: changes.iter().any(|change| change.conflicted),
            merging: status.merge.is_some(),
        }
    }
}

/// The row of buttons for pulling and pushing, with their counts, for
/// undoing the last commit, and for the stash's menu, with how many stashes
/// there are. Returns it, the buttons for pulling and pushing, each with its
/// count, the button for undoing, and the count of stashes.
fn sync_row() -> (
    gtk::Box,
    (gtk::Button, gtk::Label),
    (gtk::Button, gtk::Label),
    gtk::Button,
    gtk::Label,
) {
    let (pull, behind) = sync_button("go-down-symbolic", "Pull", "git.pull");
    let (push, ahead) = sync_button("go-up-symbolic", "Push", "git.push");
    let undo = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .tooltip_text(UNDO)
        .action_name("git.undo-commit")
        .build();
    let (content, stashes) = counted("vcs-stash-symbolic");
    let stash = gtk::MenuButton::builder()
        .child(&content)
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
    let sync = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sync.append(&syncing);
    sync.append(&undo);
    sync.append(&stash);
    (sync, (pull, behind), (push, ahead), undo, stashes)
}

/// What the button to undo the last commit says, when it can.
const UNDO: &str = "Undo Last Commit";

/// A button for fetching, pulling or pushing: its `icon`, with a count, for
/// pulling and pushing, of how many commits there are to, and its `tooltip`,
/// activating `action`. Returns it and its count.
fn sync_button(icon: &str, tooltip: &str, action: &str) -> (gtk::Button, gtk::Label) {
    let (content, count) = counted(icon);
    let button = gtk::Button::builder()
        .child(&content)
        .tooltip_text(tooltip)
        .action_name(action)
        .build();
    (button, count)
}

/// A button's content: its `icon`, with a count beside it, hidden until
/// set. Returns it and its count.
fn counted(icon: &str) -> (gtk::Box, gtk::Label) {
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
    (content, count)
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
        .css_classes(["navigation-sidebar", "branches"])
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
        .width_request(320)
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

/// Lists `branches` in `list`: those here that track none of the remotes'
/// branches, under a heading saying so, then each remote's, under its name,
/// the one checked out marked. A remote's switches to the branch here that
/// tracks it, or makes one to.
fn fill_branches(list: &gtk::ListBox, branches: &[Branch]) {
    let mut group = None;
    for branch in branches {
        let place = branch.remote.as_deref().unwrap_or("Local only");
        if group != Some(place) {
            let heading = gtk::Label::builder()
                .label(place)
                .xalign(0.0)
                .margin_top(if group.is_some() { 6 } else { 0 })
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes(["heading", "dim-label"])
                .build();
            list.append(
                &gtk::ListBoxRow::builder()
                    .child(&heading)
                    .activatable(false)
                    .selectable(false)
                    .build(),
            );
            group = Some(place);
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
        let full_name = branch.full_name();
        let row = gtk::ListBoxRow::builder().child(&content).build();
        if !branch.current {
            row.add_controller(branch_menu(branch));
            let (action, target) = match &branch.local {
                Some(local) => ("git.switch", local.clone()),
                None => ("git.track", full_name),
            };
            row.set_action_name(Some(action));
            row.set_action_target_value(Some(&target.to_variant()));
        }
        list.append(&row);
    }
}

/// The menu of a branch's row, but the one checked out's: to merge it into
/// that one, or delete it, here and the remote's there.
fn branch_menu(branch: &Branch) -> gtk::GestureClick {
    // The branch here, if any, as it is the one switched to.
    let merged = branch.local.clone().unwrap_or_else(|| branch.full_name());
    let deleted = (
        branch.local.clone().unwrap_or_default(),
        branch.remote.clone().unwrap_or_default(),
        branch.name.clone(),
    );
    menu_on_click(move |_| {
        let menu = gio::Menu::new();
        let merge = gio::MenuItem::new(Some("_Merge"), None);
        merge.set_action_and_target_value(Some("git.merge"), Some(&merged.to_variant()));
        menu.append_item(&merge);
        let delete = gio::MenuItem::new(Some("_Delete…"), None);
        delete.set_action_and_target_value(Some("git.delete-branch"), Some(&deleted.to_variant()));
        menu.append_item(&delete);
        Some(menu)
    })
}

/// What git may change files from, as it is set to work on them: the files
/// changed and the commit checked out before, and the hold on the editors'
/// saying their files changed, which ends once they have been told what did.
struct Touched {
    before: Vec<PathBuf>,
    commit: Option<String>,
    hold: Option<Hold>,
}

/// The paths of the files changed in `status`, from the top of the work
/// tree, and those they had, if renamed.
fn changed_paths(status: &Status) -> Vec<PathBuf> {
    (status.changes.iter())
        .flat_map(|change| std::iter::once(change.path.clone()).chain(change.from.clone()))
        .collect()
}

/// The rows listing the changes of `status`, in the work tree at `top`, with
/// `counts` of them, each by its path from `root`, the project's folder:
/// the conflicts, then what is staged, then what is not.
fn rows(top: &Path, root: &Path, status: &Status, counts: &Counts) -> Vec<glib::BoxedAnyObject> {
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
                    name: shown_path(top, root, &change.path),
                    count: match section {
                        Section::Conflicts => None,
                        Section::Staged => counts.staged.get(&change.path).copied(),
                        Section::Changes => counts.unstaged.get(&change.path).copied(),
                    },
                }),
        );
    }
    rows.into_iter().map(glib::BoxedAnyObject::new).collect()
}

/// The path to show of `path`, from `top`, the top of the work tree: from
/// `root`, the project's folder, if it is in it, or else from `top`.
fn shown_path(top: &Path, root: &Path, path: &Path) -> String {
    let full = top.join(path);
    full.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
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

/// Makes the rows of the changes: a letter for how a file has changed, its
/// path, and how many characters it adds and removes, faded if not staged,
/// with a menu to stage it, or unstage it, to discard its changes, and to
/// go to it.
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
            .ellipsize(pango::EllipsizeMode::Start)
            .build();
        let added = gtk::Label::builder()
            .css_classes(["numeric", "success"])
            .build();
        let removed = gtk::Label::builder()
            .css_classes(["numeric", "error"])
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&letter);
        content.append(&name);
        content.append(&added);
        content.append(&removed);
        let shown = item.downgrade();
        content.add_controller(menu_on_click(move |_| {
            let object = (shown.upgrade())
                .and_then(|item| item.item())
                .and_downcast::<glib::BoxedAnyObject>()?;
            Some(change_menu(&object.borrow::<Row>()))
        }));
        item.set_child(Some(&content));
    });
    factory.connect_bind(|_, item| bind(list_item(item)));
    factory
}

/// The menu of `row`: to stage its file's changes, or unstage them, or
/// mark a conflict resolved, to discard its changes, but a conflict's, and
/// to go to the file.
fn change_menu(row: &Row) -> gio::Menu {
    let path = row.change.path.to_string_lossy().to_variant();
    let item = |label: &str, action: &str| {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some(action), Some(&path));
        item
    };
    let changes = gio::Menu::new();
    match row.section {
        Section::Staged => {
            changes.append_item(&item("_Unstage", "git.unstage"));
            changes.append_item(&item("_Discard Changes", "git.discard"));
        }
        Section::Changes => {
            changes.append_item(&item("_Stage", "git.stage"));
            changes.append_item(&item("_Discard Changes", "git.discard-unstaged"));
        }
        Section::Conflicts => {
            changes.append_item(&item("_Mark Resolved", "git.stage"));
        }
    }
    let menu = gio::Menu::new();
    menu.append_section(None, &changes);
    menu.append_item(&item("_View in File", "git.open"));
    menu
}

/// Shows the file that `item` holds.
fn bind(item: &gtk::ListItem) {
    let Some(content) = item.child() else {
        return;
    };
    let letter = content.first_child();
    let name = letter.as_ref().and_then(gtk::Widget::next_sibling);
    let added = name.as_ref().and_then(gtk::Widget::next_sibling);
    let removed = added.as_ref().and_then(gtk::Widget::next_sibling);
    let (Some(letter), Some(name), Some(added), Some(removed)) = (
        letter.and_downcast::<gtk::Label>(),
        name.and_downcast::<gtk::Label>(),
        added.and_downcast::<gtk::Label>(),
        removed.and_downcast::<gtk::Label>(),
    ) else {
        return;
    };
    let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
        return;
    };
    let Row {
        section,
        change,
        name: shown,
        count,
    } = &*object.borrow::<Row>();
    let (code, style, said) = kind(*section, change);
    letter.set_label(code);
    letter.set_css_classes(&["git-status", style]);
    letter.set_tooltip_text(Some(said));
    name.set_label(shown);
    let path = change.path.to_string_lossy();
    name.set_tooltip_text(Some(&match &change.from {
        Some(from) => format!("{path}, renamed from {}", from.to_string_lossy()),
        None => path.into_owned(),
    }));
    let count = count.unwrap_or_default();
    added.set_label(&format!("+{}", count.added));
    added.set_visible(count.added > 0);
    removed.set_label(&format!("\u{2212}{}", count.removed));
    removed.set_visible(count.removed > 0);
    // What is not staged is faded.
    if *section == Section::Changes {
        content.add_css_class("dim-label");
    } else {
        content.remove_css_class("dim-label");
    }
}

/// Shows how the file of the row at `position` in `list` has changed.
fn open_row(list: &gtk::ListView, position: u32) {
    let Some(object) = (list.model())
        .and_then(|model| model.item(position))
        .and_downcast::<glib::BoxedAnyObject>()
    else {
        return;
    };
    let path = (object.borrow::<Row>().change.path)
        .to_string_lossy()
        .to_variant();
    let _ = list.activate_action("git.diff", Some(&path));
}

#[cfg(test)]
mod tests {
    use super::Draft;

    #[test]
    fn messages_are_a_subject_then_a_description() {
        let draft = Draft {
            subject: " Fix it ".to_owned(),
            description: "\nBecause.\n\nAnd so.\n".to_owned(),
        };
        assert_eq!(draft.message(), "Fix it\n\nBecause.\n\nAnd so.");
        let bare = Draft {
            subject: "Fix it".to_owned(),
            description: "  ".to_owned(),
        };
        assert_eq!(bare.message(), "Fix it");
        let merge = Draft::of("Merge branch 'other'\n\nConflicts:\n\tf");
        assert_eq!(merge.subject, "Merge branch 'other'");
        assert_eq!(merge.description, "Conflicts:\n\tf");
        assert!(Draft::default().is_empty());
    }
}
