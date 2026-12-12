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
    let input = input.map(glib::Bytes::from);
    let (out, err) = (process.communicate_future(input.as_ref()).await)
        .map_err(|err| format!("Could not run git: {}", err.message()))?;
    let out = out.map(|out| out.to_vec()).unwrap_or_default();
    let err = err.map(|err| err.to_vec()).unwrap_or_default();
    let status = process.has_exited().then(|| process.exit_status());
    Ok((status, out, err))
}

/// What git says of how a file has changed: from HEAD to the index, and
/// from the index to the work tree, each as a unified diff with the whole
/// file as context, unless the file is in conflict, when the second is the
/// combined diff of its versions, as `git diff` gives it.
#[derive(Debug, Default, PartialEq)]
pub struct FileDiffs {
    pub staged: Vec<u8>,
    pub unstaged: Vec<u8>,
    /// The file's mode in the index, if the index has it, not in conflict.
    pub index_mode: Option<String>,
    pub conflicted: bool,
    pub in_worktree: bool,
}

/// How the file at `path`, from the top of the work tree at `top`, has
/// changed, from the path it had, `from`, if renamed in the index. Its
/// lines are as git keeps them, with no filter or conversion of text.
pub async fn file_diffs(top: &Path, path: &Path, from: Option<&Path>) -> Result<FileDiffs, String> {
    let listed = run(
        top,
        [
            os("--literal-pathspecs"),
            os("ls-files"),
            os("--stage"),
            os("-z"),
            os("--"),
            path.as_os_str(),
        ],
    )
    .await?;
    // Each entry is its mode, object and stage, then a tab and its path.
    let entries: Vec<&[u8]> = (listed.split(|&byte| byte == 0))
        .filter(|entry| !entry.is_empty())
        .collect();
    let field = |entry: &[u8], at: usize| {
        let fields = entry
            .split(|&byte| byte == b'\t')
            .next()
            .unwrap_or_default();
        let field = fields
            .split(|&byte| byte == b' ')
            .nth(at)
            .unwrap_or_default();
        String::from_utf8_lossy(field).into_owned()
    };
    let conflicted = entries.iter().any(|entry| field(entry, 2) != "0");
    let mut diffs = FileDiffs {
        index_mode: entries
            .first()
            .map(|entry| field(entry, 0))
            .filter(|_| !conflicted),
        conflicted,
        in_worktree: top.join(path).symlink_metadata().is_ok(),
        ..FileDiffs::default()
    };
    let path = path.as_os_str();
    if conflicted {
        diffs.unstaged = diff(top, false, &[os("--"), path]).await?;
        return Ok(diffs);
    }
    let mut staged = vec![os("--cached"), os("--find-renames"), os("--"), path];
    staged.extend(from.map(Path::as_os_str));
    diffs.staged = diff(top, true, &staged).await?;
    if diffs.index_mode.is_some() {
        diffs.unstaged = diff(top, true, &[os("--"), path]).await?;
    } else if diffs.in_worktree {
        let untracked = [os("--no-index"), os("--"), os("/dev/null"), path];
        diffs.unstaged = diff(top, true, &untracked).await?;
    }
    Ok(diffs)
}

/// What `git diff` with `args` says in the work tree at `top`, with the
/// whole file as context if `whole`, its text as git keeps it.
async fn diff(top: &Path, whole: bool, args: &[&OsStr]) -> Result<Vec<u8>, String> {
    let mut all = [
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
    ]
    .map(os)
    .to_vec();
    if whole {
        all.push(os("--unified=2147483647"));
    }
    all.extend(args);
    let untracked = args.contains(&os("--no-index"));
    let (status, out, err) = spawn(top, all, None).await?;
    // Comparing files outside the index, git exits with 1 if they differ.
    if status == Some(0) || (untracked && status == Some(1)) {
        Ok(out)
    } else {
        Err(failure(&err, &out))
    }
}

fn os(text: &str) -> &OsStr {
    OsStr::new(text)
}

/// Stores `content` in the work tree's object database, as it is. Returns
/// its object name.
async fn store(top: &Path, content: &[u8]) -> Result<String, String> {
    let (status, out, err) = spawn(
        top,
        ["hash-object", "-w", "--no-filters", "--stdin"],
        Some(content),
    )
    .await?;
    if status == Some(0) {
        Ok(String::from_utf8_lossy(&out).trim().to_owned())
    } else {
        Err(failure(&err, &out))
    }
}

/// Makes the index have `content` as the file at `path`, of `mode`, or not
/// have the file, if `None`.
pub async fn set_index(
    top: &Path,
    path: &Path,
    content: Option<&[u8]>,
    mode: &str,
) -> Result<(), String> {
    let Some(content) = content else {
        run(
            top,
            [
                os("update-index"),
                os("--force-remove"),
                os("--"),
                path.as_os_str(),
            ],
        )
        .await?;
        return Ok(());
    };
    let object = store(top, content).await?;
    run(
        top,
        [
            os("update-index"),
            os("--add"),
            os("--cacheinfo"),
            os(mode),
            os(&object),
            path.as_os_str(),
        ],
    )
    .await?;
    Ok(())
}

/// Writes `content`, as git keeps it, to the file at `path` in the work
/// tree, as git would check it out, of `mode` if new, or moves the file to
/// the trash, if `None`.
pub async fn set_worktree(
    top: &Path,
    path: &Path,
    content: Option<&[u8]>,
    mode: &str,
) -> Result<(), String> {
    let file = top.join(path);
    let Some(content) = content else {
        return match gio::File::for_path(&file)
            .trash_future(glib::Priority::DEFAULT)
            .await
        {
            Err(err) if !err.matches(gio::IOErrorEnum::NotFound) => Err(err.message().to_owned()),
            _ => Ok(()),
        };
    };
    let object = store(top, content).await?;
    let mut filtered = OsString::from("--path=");
    filtered.push(path);
    let content = run(
        top,
        [
            os("cat-file"),
            os("--filters"),
            filtered.as_os_str(),
            os(&object),
        ],
    )
    .await?;
    let new = file.symlink_metadata().is_err();
    std::fs::write(&file, content).map_err(|err| err.to_string())?;
    if new && mode == "100755" {
        use std::os::unix::fs::PermissionsExt;
        (std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)))
            .map_err(|err| err.to_string())?;
    }
    Ok(())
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

/// How many characters a file's changes add, and remove, but for line
/// breaks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub added: usize,
    pub removed: usize,
}

/// How many characters the changes to each file add and remove, by its path
/// from the top of the work tree at `top`: those staged, if `staged`, or
/// else those in the work tree, as git compares them character by
/// character. A binary file has none.
pub async fn counts(top: &Path, staged: bool) -> Result<HashMap<PathBuf, Count>, String> {
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--word-diff=porcelain",
        "--word-diff-regex=.",
    ];
    if staged {
        args.push("--cached");
    }
    run(top, args).await.map(|out| parse_counts(&out))
}

/// The counts of characters that `git diff --word-diff=porcelain` gives in
/// `out`, by file.
fn parse_counts(out: &[u8]) -> HashMap<PathBuf, Count> {
    let mut counts = HashMap::new();
    // The file of the diff at hand, its count, and whether its hunks have
    // begun, or it is binary.
    let mut path: Option<PathBuf> = None;
    let mut count = Count::default();
    let (mut hunks, mut binary) = (false, false);
    let mut finish = |path: Option<PathBuf>, count: Count, binary: bool| {
        if let Some(path) = path.filter(|_| !binary) {
            counts.insert(path, count);
        }
    };
    for line in out.split(|&byte| byte == b'\n') {
        if line.starts_with(b"diff ") {
            finish(path.take(), count, binary);
            (count, hunks, binary) = (Count::default(), false, false);
        } else if hunks {
            let chars = || String::from_utf8_lossy(&line[1..]).chars().count();
            match line.first() {
                Some(b'+') => count.added += chars(),
                Some(b'-') => count.removed += chars(),
                _ => {}
            }
        } else if line.starts_with(b"@@") {
            hunks = true;
        } else if line.starts_with(b"Binary files ") || line == b"GIT binary patch" {
            binary = true;
        } else if let Some(name) = (line.strip_prefix(b"+++ ")).or(line.strip_prefix(b"--- ")) {
            // The file the diff is to, or for one deleted, from.
            let name = unquote(name);
            if let Some(name) = (name.strip_prefix(b"a/")).or(name.strip_prefix(b"b/")) {
                path = Some(PathBuf::from(OsStr::from_bytes(name)));
            }
        } else if let Some(name) =
            (line.strip_prefix(b"rename to ")).or(line.strip_prefix(b"copy to "))
        {
            path = Some(PathBuf::from(OsStr::from_bytes(&unquote(name))));
        }
    }
    finish(path, count, binary);
    counts
}

/// The path that git gives as `text`, in quotes, with escapes as C has
/// them, if it holds what needs them.
fn unquote(text: &[u8]) -> Vec<u8> {
    let Some(inner) = (text.strip_prefix(b"\"")).and_then(|text| text.strip_suffix(b"\"")) else {
        return text.to_vec();
    };
    let mut bytes = Vec::new();
    let mut rest = inner.iter().copied().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(digit) = rest.next_if(u8::is_ascii_digit) {
                        value = value * 8 + u32::from(digit - b'0');
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    bytes
}

/// How many characters the untracked file at `path`, from the top of the
/// work tree at `top`, adds, all of them, but for line breaks, unless it is
/// binary, or too big to read for this.
pub async fn untracked_count(top: &Path, path: &Path) -> Option<Count> {
    /// The most read of a file to count it.
    const MOST: u64 = 1 << 20;
    let file = gio::File::for_path(top.join(path));
    let info = (file.query_info_future(
        gio::FILE_ATTRIBUTE_STANDARD_SIZE,
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
    ))
    .await
    .ok()?;
    if u64::try_from(info.size()).unwrap_or(u64::MAX) > MOST {
        return None;
    }
    let (bytes, _) = file.load_contents_future().await.ok()?;
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|text| !text.contains('\0'))?;
    Some(Count {
        added: text.chars().filter(|&char| char != '\n').count(),
        removed: 0,
    })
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
    /// How many stashes there are.
    pub stashes: u32,
    pub changes: Vec<Change>,
    /// While a merge is under way, the message git suggests committing it
    /// with, without its comments, or `None` if none is.
    pub merge: Option<String>,
    /// A rebase, cherry-pick or revert stopped part way, if one is.
    pub underway: Option<Underway>,
}

/// What git has stopped part way through, to go on with or abort, other
/// than a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underway {
    Rebase,
    CherryPick,
    Revert,
}

impl Underway {
    /// What git is doing, by its git directory, `dir`, if any of these.
    fn of(dir: &Path) -> Option<Self> {
        let exists =
            |name: &str| gio::File::for_path(dir.join(name)).query_exists(gio::Cancellable::NONE);
        if exists("rebase-merge") || exists("rebase-apply") {
            Some(Self::Rebase)
        } else if exists("CHERRY_PICK_HEAD") {
            Some(Self::CherryPick)
        } else if exists("REVERT_HEAD") {
            Some(Self::Revert)
        } else {
            None
        }
    }

    /// Its name, as in “during a rebase”.
    pub fn name(self) -> &'static str {
        match self {
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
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
            "--show-stash",
            "-z",
            "--untracked-files=all",
        ],
    )
    .await?;
    let mut status = parse_status(&out);
    if gio::File::for_path(dir.join("MERGE_HEAD")).query_exists(gio::Cancellable::NONE) {
        // Unset, git exits with 1, and comments with `#`.
        let config = ["config", "--get-regexp", r"^core\.comment(char|string)$"];
        let comment = comment_string(&run(top, config).await.unwrap_or_default());
        let suggested = gio::File::for_path(dir.join("MERGE_MSG"))
            .load_contents_future()
            .await
            .map(|(bytes, _)| merge_message(&bytes, &comment));
        status.merge = Some(suggested.unwrap_or_default());
    }
    status.underway = Underway::of(dir);
    Ok(status)
}

/// What starts the lines git comments out of messages, by `out`, what
/// `git config --get-regexp` gives of `core.commentChar` and
/// `core.commentString`, the last set winning: `#`, unless it sets another,
/// as it does too with `auto`, until a commit chooses one.
fn comment_string(out: &[u8]) -> String {
    (String::from_utf8_lossy(out).lines().last())
        .and_then(|line| line.split_once(' '))
        .map(|(_, value)| value.to_owned())
        .filter(|value| !value.is_empty() && value != "auto")
        .unwrap_or_else(|| "#".to_owned())
}

/// The message in `bytes`, as git writes it to suggest one, without the
/// lines it comments out, those starting with `comment`.
fn merge_message(bytes: &[u8], comment: &str) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.starts_with(comment))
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
                // Left out with none.
                "stash" => status.stashes = value.parse().unwrap_or(0),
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
        Branch, Change, Count, Status, Underway, check_ignore, comment_string, counts,
        delete_branch, failure, files, merge_message, parse_branches, parse_status, status,
        unquote, untracked_count,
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
    fn changes_are_counted_by_character() {
        let root = std::env::temp_dir().join(format!("craft-counts-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Craft"]);
        git(&["config", "user.email", "craft@example.com"]);
        fs::write(root.join("a"), "hello world\nsecond line\nthird\n").unwrap();
        fs::write(root.join("gone"), "bye\n").unwrap();
        fs::write(root.join("bin"), [0u8, 1, 2]).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "first"]);
        // Staged: "there " added; then, not staged, a line taken out.
        fs::write(root.join("a"), "hello there world\nsecond line\nthird\n").unwrap();
        git(&["add", "a"]);
        fs::write(root.join("a"), "hello there world\nthird\n").unwrap();
        fs::remove_file(root.join("gone")).unwrap();
        fs::write(root.join("bin"), [3u8, 0, 4]).unwrap();
        fs::write(root.join("new file"), "héllo\n").unwrap();
        let context = glib::MainContext::new();
        let (staged, unstaged, untracked) = context
            .with_thread_default(|| {
                context.block_on(async {
                    (
                        counts(&root, true).await.unwrap(),
                        counts(&root, false).await.unwrap(),
                        untracked_count(&root, Path::new("new file")).await,
                    )
                })
            })
            .unwrap();
        fs::remove_dir_all(&root).unwrap();
        let count = |added, removed| Some(Count { added, removed });
        assert_eq!(staged.get(Path::new("a")).copied(), count(6, 0));
        assert_eq!(staged.len(), 1);
        assert_eq!(unstaged.get(Path::new("a")).copied(), count(0, 11));
        assert_eq!(unstaged.get(Path::new("gone")).copied(), count(0, 3));
        assert_eq!(unstaged.get(Path::new("bin")).copied(), None);
        assert_eq!(
            untracked,
            Some(Count {
                added: 5,
                removed: 0
            })
        );
    }

    #[test]
    fn quoted_paths_are_unquoted() {
        assert_eq!(unquote(b"plain name"), b"plain name");
        assert_eq!(
            unquote(b"\"a\\tb\\\"c\\303\\251\""),
            "a\tb\"c\u{e9}".as_bytes()
        );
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
            "# stash 3",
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
                stashes: 3,
                changes: vec![
                    change("src/a b.rs", None, '.', 'M', false),
                    change("new.rs", None, 'A', '.', false),
                    change("to.rs", Some("from.rs"), 'R', '.', false),
                    change("both.rs", None, 'U', 'U', true),
                    change("notes.txt", None, '.', '?', false),
                ],
                merge: None,
                underway: None,
            }
        );
    }

    #[test]
    fn merge_messages_are_without_comments() {
        let written = "Merge branch 'other'\n\n# Conflicts:\n#\tf\n";
        assert_eq!(
            merge_message(written.as_bytes(), "#"),
            "Merge branch 'other'"
        );
        // With another comment character, lines starting with `#` are kept.
        let written = "Merge branch 'other'\n\n#42 is fixed\n; Conflicts:\n;\tf\n";
        assert_eq!(
            merge_message(written.as_bytes(), ";"),
            "Merge branch 'other'\n\n#42 is fixed"
        );
    }

    #[test]
    fn comments_start_as_git_is_configured() {
        assert_eq!(comment_string(b""), "#");
        assert_eq!(comment_string(b"core.commentchar ;\n"), ";");
        assert_eq!(comment_string(b"core.commentchar auto\n"), "#");
        // The last set wins.
        assert_eq!(
            comment_string(b"core.commentchar ;\ncore.commentstring //\n"),
            "//"
        );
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
        assert_eq!(resolved.changes, []);
        assert_eq!(resolved.merge.as_deref(), Some("Merge branch 'other'"));
        assert_eq!(committed.unwrap().merge, None);
    }

    #[test]
    fn rebases_cherry_picks_and_reverts_stopped_part_way_are_under_way() {
        let top = std::env::temp_dir().join(format!("craft-underway-{}", std::process::id()));
        fs::create_dir_all(&top).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(&top)
                .output()
                .unwrap();
            out.status.success()
        };
        let underway = || {
            let status = glib::MainContext::new().block_on(status(&top, &top.join(".git")));
            status.unwrap().underway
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
        let before = underway();
        assert!(!git(&["rebase", "-q", "other"]));
        let rebasing = underway();
        assert!(git(&["rebase", "--abort"]));
        assert!(!git(&["cherry-pick", "other"]));
        let picking = underway();
        assert!(git(&["cherry-pick", "--abort"]));
        assert!(!git(&["revert", "--no-edit", "HEAD~1"]));
        let reverting = underway();
        assert!(git(&["revert", "--abort"]));
        let after = underway();
        fs::remove_dir_all(&top).unwrap();
        assert_eq!(before, None);
        assert_eq!(rebasing, Some(Underway::Rebase));
        assert_eq!(picking, Some(Underway::CherryPick));
        assert_eq!(reverting, Some(Underway::Revert));
        assert_eq!(after, None);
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
    fn failures_leave_out_hints() {
        let err = b"error: failed to push some refs\nhint: Updates were rejected\n";
        assert_eq!(failure(err, b""), "error: failed to push some refs");
        assert_eq!(
            failure(b"", b"nothing to commit, working tree clean\n"),
            "nothing to commit, working tree clean"
        );
    }
}
