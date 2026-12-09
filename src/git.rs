//! What git says of a project: which of its files it ignores, outside a work
//! tree, or without git, none, and the state of its work tree, its branches,
//! and running git to change them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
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

/// Runs git in `dir` with `args`, without a terminal to ask for passwords
/// on. Returns what it prints, or what it says went wrong.
pub async fn run<S: AsRef<OsStr>>(
    dir: &Path,
    args: impl IntoIterator<Item = S>,
) -> Result<Vec<u8>, String> {
    let (status, out, err) = spawn(dir, args, None).await?;
    if status == Some(0) {
        Ok(out)
    } else {
        Err(failure(&err, &out))
    }
}

/// Runs git in `dir` with `args`, as [`run`] does, giving it `input`, if
/// any, to read. Returns how it exited, unless killed, and what it printed,
/// and printed of what went wrong.
async fn spawn<S: AsRef<OsStr>>(
    dir: &Path,
    args: impl IntoIterator<Item = S>,
    input: Option<&[u8]>,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), String> {
    let mut flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
    if input.is_some() {
        flags |= gio::SubprocessFlags::STDIN_PIPE;
    }
    let launcher = gio::SubprocessLauncher::new(flags);
    launcher.set_cwd(dir);
    // Failing at once, rather than waiting on a prompt that cannot show.
    launcher.setenv("GIT_TERMINAL_PROMPT", "0", true);
    // Reading the state writes nothing, such as the index, which is watched.
    launcher.setenv("GIT_OPTIONAL_LOCKS", "0", true);
    let command: Vec<OsString> = std::iter::once(OsString::from("git"))
        .chain(args.into_iter().map(|arg| arg.as_ref().to_owned()))
        .collect();
    let command: Vec<&OsStr> = command.iter().map(OsString::as_os_str).collect();
    let process = (launcher.spawn(&command))
        .map_err(|err| format!("Could not run git: {}", err.message()))?;
    let input = input.map(|input| glib::Bytes::from_owned(input.to_vec()));
    let (out, err) = (process.communicate_future(input.as_ref()).await)
        .map_err(|err| format!("Could not run git: {}", err.message()))?;
    let out = out.map(|out| out.to_vec()).unwrap_or_default();
    let err = err.map(|err| err.to_vec()).unwrap_or_default();
    let status = process.has_exited().then(|| process.exit_status());
    Ok((status, out, err))
}

/// How the file at `path`, from the top of the work tree at `top`, has
/// changed, as a unified diff: what is `staged`, from the path it had,
/// `from`, if renamed, or else what is not, the whole file if `untracked`.
pub async fn diff(
    top: &Path,
    path: &Path,
    from: Option<&Path>,
    staged: bool,
    untracked: bool,
) -> Result<String, String> {
    // With the prefixes `git apply` expects, whatever git is configured to
    // print, so that its hunks can be staged.
    let mut args: Vec<&OsStr> = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--find-renames",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]
    .map(OsStr::new)
    .to_vec();
    if untracked {
        args.extend(["--no-index", "--", "/dev/null"].map(OsStr::new));
        args.push(path.as_os_str());
    } else {
        if staged {
            args.push(OsStr::new("--cached"));
        }
        args.extend([OsStr::new("--"), path.as_os_str()]);
        args.extend(from.map(Path::as_os_str));
    }
    let (status, out, err) = spawn(top, args, None).await?;
    // Comparing files outside the index, git exits with 1 if they differ.
    if status == Some(0) || (untracked && status == Some(1)) {
        Ok(String::from_utf8_lossy(&out).into_owned())
    } else {
        Err(failure(&err, &out))
    }
}

/// For each hunk of `diff`, as [`diff`] gives it, in order, a patch making
/// the change that hunk alone makes, for [`apply`], or `None` for a hunk that
/// cannot be applied alone: one of a file renamed or copied, as the patch
/// would rename or copy it too, or of a file in conflict, whose diff is
/// combined. A change of mode is left out of the patch, to stay as it is.
pub fn hunk_patches(diff: &str) -> Vec<Option<String>> {
    let mut patches = Vec::new();
    // The file's header, whether its hunks apply alone, and the hunk so far.
    let mut header = String::new();
    let mut alone = false;
    let mut hunk: Option<String> = None;
    let mut done = |hunk: Option<String>, header: &str, alone: bool| {
        if let Some(hunk) = hunk {
            patches.push(alone.then(|| format!("{header}{hunk}")));
        }
    };
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff ") {
            done(hunk.take(), &header, alone);
            line.clone_into(&mut header);
            alone = line.starts_with("diff --git ");
        } else if line.starts_with("@@") {
            done(hunk.take(), &header, alone);
            alone &= !line.starts_with("@@@");
            hunk = Some(line.to_owned());
        } else if let Some(hunk) = &mut hunk {
            hunk.push_str(line);
        } else if ["rename ", "copy "]
            .iter()
            .any(|kind| line.starts_with(kind))
        {
            alone = false;
        } else if !line.starts_with("old mode ") && !line.starts_with("new mode ") {
            header.push_str(line);
        }
    }
    done(hunk, &header, alone);
    patches
}

/// Applies `patch`, of the work tree at `top`, to the index if `cached`, or
/// else to the work tree, undoing it instead if `reverse`.
pub async fn apply(top: &Path, patch: &str, cached: bool, reverse: bool) -> Result<(), String> {
    let mut args = vec!["apply", "--whitespace=nowarn"];
    if cached {
        args.push("--cached");
    }
    if reverse {
        args.push("--reverse");
    }
    args.push("-");
    let (status, out, err) = spawn(top, args, Some(patch.as_bytes())).await?;
    if status == Some(0) {
        Ok(())
    } else {
        Err(failure(&err, &out))
    }
}

/// What git says went wrong, in `err`, or failing that `out`, as `git
/// commit` says there is nothing to commit, without its hints.
fn failure(err: &[u8], out: &[u8]) -> String {
    let said = |text: &[u8]| {
        (String::from_utf8_lossy(text).lines())
            .filter(|line| !line.starts_with("hint:"))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    };
    [said(err), said(out)]
        .into_iter()
        .find(|said| !said.is_empty())
        .unwrap_or_else(|| "Git failed".to_owned())
}

/// The top of the work tree that `dir` is in, and its git directory, or
/// `None` outside a work tree.
pub async fn work_tree(dir: &Path) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let Ok(out) = run(dir, ["rev-parse", "--show-toplevel", "--absolute-git-dir"]).await else {
        // Unless git cannot be run at all, `dir` is not in a work tree.
        run(dir, ["--version"]).await?;
        return Ok(None);
    };
    let mut lines = out
        .split(|&byte| byte == b'\n')
        .map(|line| PathBuf::from(OsStr::from_bytes(line)));
    Ok(lines.next().zip(lines.next()))
}

/// A work tree's state: its branch, and what has changed.
#[derive(Debug, Default, PartialEq)]
pub struct Status {
    /// The branch checked out, or `None` if none is.
    pub branch: Option<String>,
    /// The commit checked out, abbreviated, or `None` before the first.
    pub commit: Option<String>,
    /// The branch's upstream, if it has one.
    pub upstream: Option<String>,
    /// How many commits the branch has that its upstream has not.
    pub ahead: u32,
    /// How many commits its upstream has that the branch has not.
    pub behind: u32,
    pub changes: Vec<Change>,
    /// While a merge is under way, the message git suggests committing it
    /// with, without its comments, or `None` if none is.
    pub merge: Option<String>,
}

/// A file that has changed, by its path from the top of the work tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    /// The path it had, if it was renamed or copied.
    pub from: Option<PathBuf>,
    /// How it has changed in the index, as `git status` says: `M`, `A`,
    /// `D`, `R`, `C` or `T`, or `.` if it has not, `?` if it is untracked,
    /// or for a conflict, how each side changed it.
    pub staged: char,
    /// How it has changed in the work tree, as for the index.
    pub unstaged: char,
    pub conflicted: bool,
}

/// The state of the work tree at `top`, its top, with `dir` its git
/// directory.
pub async fn status(top: &Path, dir: &Path) -> Result<Status, String> {
    let out = run(
        top,
        [
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )
    .await?;
    let mut status = parse_status(&out);
    if gio::File::for_path(dir.join("MERGE_HEAD")).query_exists(gio::Cancellable::NONE) {
        let suggested = gio::File::for_path(dir.join("MERGE_MSG"))
            .load_contents_future()
            .await
            .map(|(bytes, _)| merge_message(&bytes));
        status.merge = Some(suggested.unwrap_or_default());
    }
    Ok(status)
}

/// The message in `bytes`, as git writes it to suggest one, without the
/// lines it comments out.
fn merge_message(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// The state that `git status --porcelain=v2 --branch -z` gives in `out`.
fn parse_status(out: &[u8]) -> Status {
    let mut status = Status::default();
    let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
    let mut fields = out.split(|&byte| byte == 0);
    while let Some(field) = fields.next() {
        let text = String::from_utf8_lossy(field);
        let xy = |text: &str| {
            let mut xy = text.split(' ').nth(1).unwrap_or_default().chars();
            (xy.next().unwrap_or('.'), xy.next().unwrap_or('.'))
        };
        // The path follows a set number of fields, and may hold spaces.
        let after = |spaces: usize| {
            (field.iter().enumerate())
                .filter(|&(_, &byte)| byte == b' ')
                .nth(spaces - 1)
                .map(|(at, _)| path(&field[at + 1..]))
        };
        if let Some(header) = text.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.oid" if value != "(initial)" => {
                    status.commit = Some(value.chars().take(7).collect());
                }
                "branch.head" if value != "(detached)" => status.branch = Some(value.to_owned()),
                "branch.upstream" => status.upstream = Some(value.to_owned()),
                "branch.ab" => {
                    let mut counts = value
                        .split(' ')
                        .map(|count| count.trim_start_matches(['+', '-']).parse().unwrap_or(0));
                    status.ahead = counts.next().unwrap_or(0);
                    status.behind = counts.next().unwrap_or(0);
                }
                _ => {}
            }
        } else if text.starts_with("1 ") {
            let (staged, unstaged) = xy(&text);
            if let Some(path) = after(8) {
                status.changes.push(Change {
                    path,
                    from: None,
                    staged,
                    unstaged,
                    conflicted: false,
                });
            }
        } else if text.starts_with("2 ") {
            let (staged, unstaged) = xy(&text);
            // The path it had follows as a field of its own.
            let from = fields.next().map(path);
            if let Some(path) = after(9) {
                status.changes.push(Change {
                    path,
                    from,
                    staged,
                    unstaged,
                    conflicted: false,
                });
            }
        } else if text.starts_with("u ") {
            let (staged, unstaged) = xy(&text);
            if let Some(path) = after(10) {
                status.changes.push(Change {
                    path,
                    from: None,
                    staged,
                    unstaged,
                    conflicted: true,
                });
            }
        } else if let Some(untracked) = field.strip_prefix(b"? ") {
            status.changes.push(Change {
                path: path(untracked),
                from: None,
                staged: '.',
                unstaged: '?',
                conflicted: false,
            });
        }
    }
    status
}

/// A branch that can be checked out.
#[derive(Debug, PartialEq)]
pub struct Branch {
    /// Its name, without its remote's: `main` for `origin/main`.
    pub name: String,
    /// The remote it is a branch of, or none for a branch here that tracks
    /// none of the remotes' branches.
    pub remote: Option<String>,
    /// The branch here to switch to for it: itself, or for a remote's, the
    /// one that tracks it, if any.
    pub local: Option<String>,
    /// Whether it, or for a remote's, the branch here that tracks it, is
    /// checked out.
    pub current: bool,
}

impl Branch {
    /// Its name with its remote's, as `git switch --track` takes it:
    /// `origin/main`.
    pub fn full_name(&self) -> String {
        match &self.remote {
            Some(remote) => format!("{remote}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// The branches of the work tree at `top`: its own that track none of its
/// remotes' branches, by name, then each remote's, `origin`'s first, by name.
pub async fn branches(top: &Path) -> Result<Vec<Branch>, String> {
    let out = run(
        top,
        [
            "for-each-ref",
            "--format=%(HEAD) %(refname) %(upstream)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await?;
    Ok(parse_branches(&String::from_utf8_lossy(&out)))
}

/// The branches that `git for-each-ref` lists in `out`, as [`branches`]
/// asks.
fn parse_branches(out: &str) -> Vec<Branch> {
    // The branches here, each checked out or not, with what it tracks.
    let mut ours: Vec<(&str, bool, &str)> = Vec::new();
    // The remotes' branches, each by its reference, its remote and its name.
    let mut theirs: Vec<(&str, &str, &str)> = Vec::new();
    for line in out.lines() {
        // The mark of the branch checked out, `*`, or else a space, first.
        let Some((head, rest)) = line.split_at_checked(1) else {
            continue;
        };
        let mut fields = rest.trim_start().splitn(2, ' ');
        let reference = fields.next().unwrap_or_default();
        let upstream = fields.next().unwrap_or_default().trim();
        if let Some(name) = reference.strip_prefix("refs/heads/") {
            ours.push((name, head == "*", upstream));
        } else if let Some(name) = reference.strip_prefix("refs/remotes/")
            && !reference.ends_with("/HEAD")
            && let Some((remote, name)) = name.split_once('/')
        {
            theirs.push((reference, remote, name));
        }
    }
    let mut branches: Vec<Branch> = (ours.iter())
        .filter(|(_, _, upstream)| !theirs.iter().any(|(reference, ..)| reference == upstream))
        .map(|&(name, current, _)| Branch {
            name: name.to_owned(),
            remote: None,
            local: Some(name.to_owned()),
            current,
        })
        .collect();
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    let mut remotes: Vec<Branch> = (theirs.iter())
        .map(|&(reference, remote, name)| {
            let tracking = ours.iter().find(|(_, _, upstream)| *upstream == reference);
            Branch {
                name: name.to_owned(),
                remote: Some(remote.to_owned()),
                local: tracking.map(|(local, ..)| (*local).to_owned()),
                current: tracking.is_some_and(|(_, current, _)| *current),
            }
        })
        .collect();
    let elsewhere = |branch: &Branch| branch.remote.as_deref() != Some("origin");
    remotes.sort_by(|a, b| {
        (elsewhere(a).cmp(&elsewhere(b)))
            .then_with(|| a.remote.cmp(&b.remote))
            .then_with(|| a.name.cmp(&b.name))
    });
    branches.extend(remotes);
    branches
}

/// Deletes a branch of the work tree at `top`: the one here, `local`, and
/// the remote's, `remote`, as its remote and its name, there too, either of
/// which may be none. As `git branch -d` deletes them, so neither goes
/// unless merged into the branch checked out, and nothing goes unless both
/// are merged.
pub async fn delete_branch(
    top: &Path,
    local: Option<&str>,
    remote: Option<(&str, &str)>,
) -> Result<(), String> {
    let tracking = remote.map(|(remote, name)| format!("refs/remotes/{remote}/{name}"));
    // The remote's first, as git takes a branch here to be merged once it is
    // merged into the remote's branch it tracks, and else into the branch
    // checked out, as with the remote's gone.
    let kept = match &tracking {
        Some(tracking) => {
            let commit = run(top, ["rev-parse", "--verify", "--quiet", tracking]).await?;
            let short = &tracking["refs/remotes/".len()..];
            run(top, ["branch", "--delete", "--remotes", short]).await?;
            Some((tracking, String::from_utf8_lossy(&commit).trim().to_owned()))
        }
        None => None,
    };
    if let Some(local) = local
        && let Err(err) = run(top, ["branch", "--delete", local]).await
    {
        // The remote's back as it was, as it is not deleted after all.
        if let Some((tracking, commit)) = kept {
            run(top, ["update-ref", tracking.as_str(), commit.as_str()]).await?;
        }
        return Err(err);
    }
    if let Some((remote, name)) = remote {
        run(top, ["push", "--quiet", remote, "--delete", name]).await?;
    }
    Ok(())
}

/// The remote to push the work tree at `top`'s branches to, if it has any:
/// `origin`, or else its first.
pub async fn remote(top: &Path) -> Result<Option<String>, String> {
    let out = run(top, ["remote"]).await?;
    let out = String::from_utf8_lossy(&out);
    let remotes: Vec<&str> = out.lines().collect();
    Ok((remotes.iter())
        .find(|&&remote| remote == "origin")
        .or(remotes.first())
        .map(|&remote| remote.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use gtk::glib;

    use super::{
        Branch, Change, Status, apply, check_ignore, delete_branch, diff, failure, files,
        hunk_patches, merge_message, parse_branches, parse_status, status,
    };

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

    #[test]
    fn status_says_what_changed() {
        let out = [
            "# branch.oid 0123456789abcdef0123456789abcdef01234567",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +2 -1",
            "1 .M N... 100644 100644 100644 0123 0123 src/a b.rs",
            "1 A. N... 000000 100644 100644 0000 0123 new.rs",
            "2 R. N... 100644 100644 100644 0123 0123 R100 to.rs",
            "from.rs",
            "u UU N... 100644 100644 100644 100644 0123 0123 0123 both.rs",
            "? notes.txt",
            "",
        ]
        .join("\0");
        let change = |path: &str, from: Option<&str>, staged, unstaged, conflicted| Change {
            path: path.into(),
            from: from.map(Into::into),
            staged,
            unstaged,
            conflicted,
        };
        assert_eq!(
            parse_status(out.as_bytes()),
            Status {
                branch: Some("main".to_owned()),
                commit: Some("0123456".to_owned()),
                upstream: Some("origin/main".to_owned()),
                ahead: 2,
                behind: 1,
                changes: vec![
                    change("src/a b.rs", None, '.', 'M', false),
                    change("new.rs", None, 'A', '.', false),
                    change("to.rs", Some("from.rs"), 'R', '.', false),
                    change("both.rs", None, 'U', 'U', true),
                    change("notes.txt", None, '.', '?', false),
                ],
                merge: None,
            }
        );
    }

    #[test]
    fn merge_messages_are_without_comments() {
        let written = "Merge branch 'other'\n\n# Conflicts:\n#\tf\n";
        assert_eq!(merge_message(written.as_bytes()), "Merge branch 'other'");
    }

    #[test]
    fn status_before_the_first_commit_or_detached() {
        let out = "# branch.oid (initial)\0# branch.head (detached)\0";
        assert_eq!(parse_status(out.as_bytes()), Status::default());
    }

    #[test]
    fn branches_are_ours_alone_then_each_remotes() {
        let out = [
            "  refs/heads/feature refs/remotes/origin/feature",
            "* refs/heads/main refs/remotes/origin/main",
            "  refs/heads/scratch ",
            "  refs/heads/stale refs/remotes/origin/stale",
            "  refs/remotes/origin/HEAD ",
            "  refs/remotes/origin/main ",
            "  refs/remotes/origin/feature ",
            "  refs/remotes/fork/fix ",
            "  refs/remotes/fork/feature/x ",
        ]
        .join("\n");
        let branch = |name: &str, remote: Option<&str>, local: Option<&str>, current| Branch {
            name: name.to_owned(),
            remote: remote.map(str::to_owned),
            local: local.map(str::to_owned),
            current,
        };
        let branches = parse_branches(&out);
        assert_eq!(
            branches,
            vec![
                branch("scratch", None, Some("scratch"), false),
                branch("stale", None, Some("stale"), false),
                branch("feature", Some("origin"), Some("feature"), false),
                branch("main", Some("origin"), Some("main"), true),
                branch("feature/x", Some("fork"), None, false),
                branch("fix", Some("fork"), None, false),
            ]
        );
        assert_eq!(branches[4].full_name(), "fork/feature/x");
    }

    #[test]
    fn a_merge_resolved_as_it_was_is_still_to_commit() {
        let top = std::env::temp_dir().join(format!("craft-merge-{}", std::process::id()));
        fs::create_dir_all(&top).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&top)
                .output()
                .unwrap();
            out.status.success()
        };
        assert!(git(&["init", "-q", "-b", "main"]));
        for (args, file) in [
            (&["config", "user.name", "Craft"][..], None),
            (&["config", "user.email", "craft@example.com"], None),
            (&["commit", "-q", "-m", "first"], Some("first")),
            (&["switch", "-q", "-c", "other"], None),
            (&["commit", "-q", "-am", "theirs"], Some("theirs")),
            (&["switch", "-q", "main"], None),
            (&["commit", "-q", "-am", "ours"], Some("ours")),
        ] {
            if let Some(text) = file {
                fs::write(top.join("f"), text).unwrap();
                assert!(git(&["add", "f"]));
            }
            assert!(git(args));
        }
        // It conflicts, then is resolved as it was on the branch.
        assert!(!git(&["merge", "-q", "other"]));
        let conflicted = glib::MainContext::new().block_on(status(&top, &top.join(".git")));
        fs::write(top.join("f"), "ours").unwrap();
        assert!(git(&["add", "f"]));
        let resolved = glib::MainContext::new().block_on(status(&top, &top.join(".git")));
        assert!(git(&["commit", "-q", "-m", "merged"]));
        let committed = glib::MainContext::new().block_on(status(&top, &top.join(".git")));
        fs::remove_dir_all(&top).unwrap();
        let conflicted = conflicted.unwrap();
        assert!(conflicted.changes[0].conflicted);
        assert_eq!(conflicted.merge.as_deref(), Some("Merge branch 'other'"));
        let resolved = resolved.unwrap();
        assert!(resolved.changes.is_empty());
        assert_eq!(resolved.merge.as_deref(), Some("Merge branch 'other'"));
        assert_eq!(committed.unwrap().merge, None);
    }

    #[test]
    fn deleting_branches_deletes_them_there_too_once_merged() {
        let root = std::env::temp_dir().join(format!("craft-delete-{}", std::process::id()));
        let (remote, top) = (root.join("remote.git"), root.join("top"));
        fs::create_dir_all(&top).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&root, &["init", "-q", "--bare", "remote.git"]);
        let remote = remote.to_str().unwrap();
        git(&top, &["init", "-q", "-b", "main"]);
        for args in [
            &["config", "user.name", "Craft"][..],
            &["config", "user.email", "craft@example.com"],
            &["commit", "-q", "--allow-empty", "-m", "first"],
            &["remote", "add", "origin", remote],
            &["push", "-q", "-u", "origin", "main"],
            // Merged, here and there.
            &["branch", "done"],
            &["push", "-q", "-u", "origin", "done"],
            // Pushed, but not merged into main.
            &["switch", "-q", "-c", "pushed"],
            &["commit", "-q", "--allow-empty", "-m", "pushed"],
            &["push", "-q", "-u", "origin", "pushed"],
            // Merged into what it tracks, but with more here.
            &["switch", "-q", "-c", "ahead", "main"],
            &["push", "-q", "-u", "origin", "ahead"],
            &["commit", "-q", "--allow-empty", "-m", "ahead"],
            // Merged, but only here.
            &["switch", "-q", "-c", "here", "main"],
            &["switch", "-q", "main"],
        ] {
            git(&top, args);
        }
        let delete =
            |local, remote| glib::MainContext::new().block_on(delete_branch(&top, local, remote));
        let refs = |dir: &Path| git(dir, &["for-each-ref", "--format=%(refname)"]);
        let done = delete(Some("done"), Some(("origin", "done")));
        let pushed = delete(Some("pushed"), Some(("origin", "pushed")));
        let ahead = delete(Some("ahead"), Some(("origin", "ahead")));
        let here = delete(Some("here"), None);
        let (ours, theirs) = (refs(&top), refs(Path::new(remote)));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(done, Ok(()));
        assert!(pushed.unwrap_err().contains("not fully merged"));
        assert!(ahead.unwrap_err().contains("not fully merged"));
        assert_eq!(here, Ok(()));
        assert_eq!(
            ours,
            [
                "refs/heads/ahead",
                "refs/heads/main",
                "refs/heads/pushed",
                "refs/remotes/origin/ahead",
                "refs/remotes/origin/main",
                "refs/remotes/origin/pushed",
                "",
            ]
            .join("\n")
        );
        assert_eq!(
            theirs,
            "refs/heads/ahead\nrefs/heads/main\nrefs/heads/pushed\n"
        );
    }

    #[test]
    fn hunks_are_patches_of_their_own() {
        let diff = "diff --git a/f b/f\nold mode 100644\nnew mode 100755\nindex 1..2\n\
                    --- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@ g\n-c\n+d\n\
                    \\ No newline at end of file\n";
        let header = "diff --git a/f b/f\nindex 1..2\n--- a/f\n+++ b/f\n";
        assert_eq!(
            hunk_patches(diff),
            [
                Some(format!("{header}@@ -1 +1 @@\n-a\n+b\n")),
                Some(format!(
                    "{header}@@ -9 +9 @@ g\n-c\n+d\n\\ No newline at end of file\n"
                )),
            ]
        );
        let renamed = "diff --git a/f b/g\nsimilarity index 90%\nrename from f\n\
                       rename to g\n--- a/f\n+++ b/g\n@@ -1 +1 @@\n-a\n+b\n";
        let combined = "diff --cc f\nindex 1,2..3\n--- a/f\n+++ b/f\n\
                        @@@ -1,1 -1,1 +1,1 @@@\n- a\n -b\n++c\n";
        assert_eq!(hunk_patches(renamed), [None]);
        assert_eq!(hunk_patches(combined), [None]);
        assert_eq!(hunk_patches(""), [] as [Option<String>; 0]);
    }

    #[test]
    fn hunks_stage_unstage_and_discard_alone() {
        let top = std::env::temp_dir().join(format!("craft-hunks-{}", std::process::id()));
        fs::create_dir_all(&top).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&top)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let lines = |changed: &[usize]| -> String {
            (0..20)
                .map(|line| {
                    if changed.contains(&line) {
                        format!("changed {line}\n")
                    } else {
                        format!("line {line}\n")
                    }
                })
                .collect()
        };
        git(&["init", "-q", "-b", "main"]);
        // Prefixes that `git apply` would not expect, unless overridden.
        git(&["config", "diff.noprefix", "true"]);
        git(&["config", "user.name", "Craft"]);
        git(&["config", "user.email", "craft@example.com"]);
        fs::write(top.join("f"), lines(&[])).unwrap();
        git(&["add", "f"]);
        git(&["commit", "-q", "-m", "first"]);
        // Far enough apart to be hunks of their own.
        fs::write(top.join("f"), lines(&[1, 18])).unwrap();
        let path = Path::new("f");
        let context = glib::MainContext::new();
        let hunks = |staged| {
            hunk_patches(
                &context
                    .block_on(diff(&top, path, None, staged, false))
                    .unwrap(),
            )
        };
        let apply = |hunk: &Option<String>, cached, reverse| {
            context.block_on(apply(&top, hunk.as_deref().unwrap(), cached, reverse))
        };

        let unstaged = hunks(false);
        assert_eq!(unstaged.len(), 2);
        // Staging the second hunk stages it alone.
        assert_eq!(apply(&unstaged[1], true, false), Ok(()));
        let staged = git(&["show", ":f"]);
        let (left, staged_after) = (hunks(false), hunks(true));
        // Unstaging it puts it back.
        assert_eq!(apply(&staged_after[0], true, true), Ok(()));
        let unstaged_again = git(&["show", ":f"]);
        // Discarding the first leaves the second.
        assert_eq!(apply(&unstaged[0], false, true), Ok(()));
        let discarded = fs::read_to_string(top.join("f")).unwrap();
        // A hunk no longer there cannot be applied.
        let stale = apply(&unstaged[0], false, true);
        fs::remove_dir_all(&top).unwrap();

        assert_eq!(staged, lines(&[18]));
        assert_eq!(left.len(), 1);
        assert!(left[0].as_deref().unwrap().contains("+changed 1\n"));
        assert_eq!(staged_after.len(), 1);
        assert_eq!(unstaged_again, lines(&[]));
        assert_eq!(discarded, lines(&[18]));
        assert!(stale.is_err());
    }

    #[test]
    fn failures_leave_out_hints() {
        let err = b"error: failed to push some refs\nhint: Updates were rejected\n";
        assert_eq!(failure(err, b""), "error: failed to push some refs");
        assert_eq!(
            failure(b"", b"nothing to commit, working tree clean\n"),
            "nothing to commit, working tree clean"
        );
    }
}
