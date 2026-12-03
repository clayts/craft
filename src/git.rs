//! Which of a project's files git ignores, as git itself says. Outside a
//! work tree, or without git, none is.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

/// The files under `root` that git does not ignore, tracked, submodules'
/// too, or not, sorted, or `None` outside a work tree. Blocks.
pub fn files(root: &Path) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    // Git lists submodules' files only with the tracked ones.
    for kind in [
        ["--cached", "--recurse-submodules"],
        ["--others", "--exclude-standard"],
    ] {
        let output = Command::new("git")
            .args(["ls-files", "-z"])
            .args(kind)
            .current_dir(root)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        files.extend(
            (output.stdout.split(|&byte| byte == 0))
                .filter(|path| !path.is_empty())
                .map(|path| root.join(OsStr::from_bytes(path))),
        );
    }
    // Files in conflict come once for each side.
    files.sort_unstable();
    files.dedup();
    Some(files)
}

/// Which files git ignores, asked a folder's files at a time, as the file
/// tree shows them. A file counts as ignored until git says otherwise, so
/// that none shows only to vanish. Git is asked again as the `.gitignore` of
/// a folder asked about changes.
pub struct Ignores {
    /// Whether git ignores each file asked about, `true` until it says.
    said: RefCell<HashMap<PathBuf, bool>>,
    /// The files to ask about next, by folder.
    asking: RefCell<HashMap<PathBuf, Vec<PathBuf>>>,
    /// The `.gitignore` of each folder asked about, watched.
    watched: RefCell<HashMap<PathBuf, gio::FileMonitor>>,
    /// Called whenever git answers.
    answered: Box<dyn Fn()>,
}

impl Ignores {
    pub fn new(answered: impl Fn() + 'static) -> Rc<Self> {
        Rc::new(Self {
            said: RefCell::default(),
            asking: RefCell::default(),
            watched: RefCell::default(),
            answered: Box::new(answered),
        })
    }

    /// Whether git ignores the file at `path`, asking it if it has not been.
    pub fn ignores(self: &Rc<Self>, path: &Path) -> bool {
        if let Some(&ignored) = self.said.borrow().get(path) {
            return ignored;
        }
        // Recorded, so that it is asked once, though the filter runs again as
        // git answers for other folders.
        self.said.borrow_mut().insert(path.to_owned(), true);
        self.ask(path.to_owned());
        true
    }

    /// Asks git anew about every file asked about before, as what it
    /// ignores may have changed, keeping what it said until it answers.
    fn ask_again(self: &Rc<Self>) {
        let paths: Vec<PathBuf> = self.said.borrow().keys().cloned().collect();
        for path in paths {
            self.ask(path);
        }
    }

    fn ask(self: &Rc<Self>, path: PathBuf) {
        let mut asking = self.asking.borrow_mut();
        if asking.is_empty() {
            let ignores = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(ignores) = ignores.upgrade() {
                    ignores.ask_git();
                }
            });
        }
        let folder = path.parent().map(Path::to_owned).unwrap_or_default();
        asking.entry(folder).or_default().push(path);
    }

    /// Asks git about the files waiting, a folder at a time, as git answers
    /// for none of a batch holding a file it cannot answer for, such as one
    /// beyond a link.
    fn ask_git(self: &Rc<Self>) {
        for (folder, paths) in self.asking.take() {
            self.watch(&folder);
            let this = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let ignored = check_ignore(&folder, &paths).await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                let mut said = this.said.borrow_mut();
                for path in paths {
                    let answer = ignored.contains(&path);
                    said.insert(path, answer);
                }
                drop(said);
                (this.answered)();
            });
        }
    }

    /// Asks git anew whenever the `.gitignore` in `folder` comes, goes, or
    /// is written, unless it is watched already.
    fn watch(self: &Rc<Self>, folder: &Path) {
        if self.watched.borrow().contains_key(folder) {
            return;
        }
        let gitignore = gio::File::for_path(folder.join(".gitignore"));
        let Ok(monitor) =
            gitignore.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        else {
            return;
        };
        let this = Rc::downgrade(self);
        monitor.connect_changed(move |_, _, _, event| {
            // Writing takes several Changed events; the hint after them is
            // enough.
            let written = !matches!(
                event,
                gio::FileMonitorEvent::Changed
                    | gio::FileMonitorEvent::AttributeChanged
                    | gio::FileMonitorEvent::PreUnmount
                    | gio::FileMonitorEvent::Unmounted
            );
            if written && let Some(this) = this.upgrade() {
                this.ask_again();
            }
        });
        self.watched.borrow_mut().insert(folder.to_owned(), monitor);
    }
}

/// Which of `paths`, all in `folder`, git ignores: none if it cannot say.
async fn check_ignore(folder: &Path, paths: &[PathBuf]) -> HashSet<PathBuf> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_os_str().as_bytes());
        input.push(0);
    }
    let launcher = gio::SubprocessLauncher::new(
        gio::SubprocessFlags::STDIN_PIPE
            | gio::SubprocessFlags::STDOUT_PIPE
            | gio::SubprocessFlags::STDERR_SILENCE,
    );
    launcher.set_cwd(folder);
    let command = ["git", "check-ignore", "-z", "--stdin"].map(OsStr::new);
    let Ok(process) = launcher.spawn(&command) else {
        return HashSet::new();
    };
    let Ok((Some(output), _)) = process
        .communicate_future(Some(&glib::Bytes::from_owned(input)))
        .await
    else {
        return HashSet::new();
    };
    // Exit status 1 means that none is ignored, and more a failure. A signal
    // leaves no status.
    if !process.has_exited() || process.exit_status() > 1 {
        return HashSet::new();
    }
    (output.split(|&byte| byte == 0))
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use gtk::glib;

    use super::{check_ignore, files};

    /// What git says it ignores of `paths`, all in `folder`.
    fn ignored(folder: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
        let context = glib::MainContext::new();
        let ignored = context
            .with_thread_default(|| context.block_on(check_ignore(folder, paths)))
            .unwrap();
        let mut ignored: Vec<PathBuf> = ignored.into_iter().collect();
        ignored.sort();
        ignored
    }

    #[test]
    fn git_says_what_it_ignores() {
        let root = std::env::temp_dir().join(format!("craft-git-{}", std::process::id()));
        for folder in ["src", "target"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for (file, text) in [
            (".gitignore", "target/\n*.log\n"),
            ("a.log", ""),
            ("b c.txt", ""),
            ("src/d.rs", ""),
            ("target/e", ""),
        ] {
            fs::write(root.join(file), text).unwrap();
        }
        std::os::unix::fs::symlink(root.join("src"), root.join("link")).unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status();
        let paths =
            |files: &[&str]| -> Vec<PathBuf> { files.iter().map(|file| root.join(file)).collect() };
        let listed = files(&root);
        let asked = ignored(&root, &paths(&["a.log", "b c.txt", "src", "target"]));
        // Git cannot answer for a file beyond a link.
        let beyond = ignored(&root.join("link"), &paths(&["link/d.rs"]));
        fs::remove_dir_all(&root).unwrap();
        assert!(init.unwrap().success());
        assert_eq!(
            listed,
            Some(paths(&[".gitignore", "b c.txt", "link", "src/d.rs"]))
        );
        assert_eq!(asked, paths(&["a.log", "target"]));
        assert_eq!(beyond, Vec::<PathBuf>::new());
    }

    #[test]
    fn nothing_is_ignored_outside_git() {
        let root = std::env::temp_dir().join(format!("craft-no-git-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let listed = files(&root);
        let asked = ignored(&root, &[root.join("a.log")]);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(listed, None);
        assert_eq!(asked, Vec::<PathBuf>::new());
    }
}
