//! What the diff tab shows of a file: its lines from HEAD to the work tree,
//! each change staged or not as the index has it, in hunks, and what the
//! index and the work tree become as changes are staged, unstaged or
//! discarded.

use std::borrow::Cow;
use std::ops::Range;

use crate::git::FileDiffs;

/// How many lines unchanged a hunk shows around its changes.
const CONTEXT: usize = 3;

/// A line of the file, and which of its versions have it: HEAD's, the
/// index's and the work tree's.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Its text, ending with a newline unless it is the last of a version
    /// without one.
    pub text: Vec<u8>,
    pub head: bool,
    pub index: bool,
    pub worktree: bool,
}

impl Line {
    /// Whether it is a change: a line some version has and another has not.
    pub fn changed(&self) -> bool {
        !(self.head && self.index && self.worktree)
    }

    /// Whether, as a change, it is staged: whether the index differs from
    /// HEAD in it.
    pub fn staged(&self) -> bool {
        self.index != self.head
    }
}

/// Lines of the file around changes, as the tab shows them.
#[derive(Debug, PartialEq)]
pub struct Hunk {
    pub lines: Range<usize>,
    /// The numbers of the lines they start and end at in the work tree's
    /// version, or in HEAD's if the work tree has none of them: `3 to 9`.
    pub header: String,
}

/// Whether a box is ticked: none, all or some of what it is for staged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    Off,
    On,
    Mixed,
}

/// What can be done with changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Stage,
    Unstage,
    /// Undo them, in the index and the work tree.
    Discard,
}

/// What a version of the file is to hold: these bytes, or no file at all.
#[derive(Debug, PartialEq)]
pub enum Content {
    Bytes(Vec<u8>),
    Gone,
}

/// What doing an action writes: to the index, and to the work tree, if
/// anything.
#[derive(Debug, PartialEq)]
pub struct Writes {
    pub index: Content,
    pub worktree: Option<Content>,
}

/// What a line of the tab is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// The header of a hunk, by its place in the hunks.
    Header(usize),
    /// A line of the file, by its place in the lines.
    Line(usize),
    /// Anything else, as git says it, tagged as it is to look.
    Other(Option<&'static str>),
}

/// The file's changes, line by line, which can be staged, unstaged or
/// discarded.
#[derive(Debug)]
pub struct Model {
    /// What git said, to check that it says the same before writing.
    pub source: FileDiffs,
    pub lines: Vec<Line>,
    pub hunks: Vec<Hunk>,
    /// Whether HEAD and the work tree have the file at all.
    head: bool,
    worktree: bool,
    /// The file's mode in the index, to keep or give it.
    pub mode: String,
}

/// What the tab shows: its text, what each of its lines is, and the model
/// its changes are of, if they can be staged line by line.
#[derive(Debug)]
pub struct Shown {
    pub text: String,
    pub rows: Vec<Row>,
    pub model: Option<Model>,
}

impl Shown {
    /// What to show of `diffs`: the file's changes, line by line, or if
    /// they cannot be staged so, as in a file in conflict, binary, a link or
    /// a submodule, git's diffs as they are.
    pub fn of(diffs: FileDiffs) -> Self {
        match Model::of(diffs) {
            Ok(model) => {
                let (text, rows) = model.show();
                Self {
                    text,
                    rows,
                    model: Some(model),
                }
            }
            Err(diffs) => {
                let (text, rows) = plain(&[&diffs.staged, &diffs.unstaged]);
                Self {
                    text,
                    rows,
                    model: None,
                }
            }
        }
    }
}

impl Model {
    /// The model of `diffs`, or them again, if their lines cannot be staged
    /// one by one, or nothing has changed in them.
    fn of(diffs: FileDiffs) -> Result<Self, FileDiffs> {
        if diffs.conflicted {
            return Err(diffs);
        }
        let staged = parse(&diffs.staged);
        let unstaged = parse(&diffs.unstaged);
        let mode = (diffs.index_mode.as_deref())
            .or(staged.mode)
            .or(unstaged.mode)
            .unwrap_or("100644")
            .to_owned();
        // A version that a diff says is new has no file before it; with no
        // diff between two versions, both have the file or neither.
        let index = diffs.index_mode.is_some() && !unstaged.new;
        let head = if staged.present { !staged.new } else { index };
        let lines = (merge(&staged.ops, &unstaged.ops))
            .filter(|_| staged.plain && unstaged.plain && !special(&mode))
            .filter(|lines| lines.iter().any(Line::changed));
        let Some(lines) = lines else {
            return Err(diffs);
        };
        Ok(Self {
            hunks: hunks(&lines),
            lines,
            head,
            worktree: diffs.in_worktree,
            mode,
            source: diffs,
        })
    }

    /// The text to show, and what each of its lines is: each hunk's
    /// header, then its lines, each marked `-` if HEAD has it, `+` if it is
    /// new, or with a space, if unchanged.
    fn show(&self) -> (String, Vec<Row>) {
        let mut text = String::new();
        let mut rows = Vec::new();
        for (at, hunk) in self.hunks.iter().enumerate() {
            text.push_str(&hunk.header);
            text.push('\n');
            rows.push(Row::Header(at));
            for at in hunk.lines.clone() {
                let line = &self.lines[at];
                text.push(if !line.changed() {
                    ' '
                } else if line.head {
                    '-'
                } else {
                    '+'
                });
                text.push_str(&String::from_utf8_lossy(&line.text));
                rows.push(Row::Line(at));
                if !line.text.ends_with(b"\n") {
                    text.push_str("\n\\ No newline at end of file\n");
                    rows.push(Row::Other(None));
                }
            }
        }
        (text, rows)
    }

    /// Whether the box of `row` is ticked, if it has one: a hunk's, or a
    /// changed line's.
    pub fn check(&self, row: Row) -> Option<Check> {
        let mut changes = self
            .changes(row)
            .into_iter()
            .map(|at| self.lines[at].staged());
        let first = changes.next()?;
        Some(if changes.any(|staged| staged != first) {
            Check::Mixed
        } else if first {
            Check::On
        } else {
            Check::Off
        })
    }

    /// The line of the work tree's version, counted from 0, that `row` is,
    /// or that it would be before if the work tree does not have it: a
    /// line's, or the first of a hunk's.
    pub fn worktree_line(&self, row: Row) -> Option<usize> {
        let at = match row {
            Row::Line(at) => at,
            Row::Header(hunk) => self.hunks.get(hunk)?.lines.start,
            Row::Other(_) => return None,
        };
        Some(self.lines[..at].iter().filter(|line| line.worktree).count())
    }

    /// The changes that `row` is of: a hunk's, or a line's, if
    /// it is a change.
    pub fn changes(&self, row: Row) -> Vec<usize> {
        let lines = match row {
            Row::Header(hunk) => self.hunks[hunk].lines.clone(),
            Row::Line(line) => line..line + 1,
            Row::Other(_) => 0..0,
        };
        lines.filter(|&at| self.lines[at].changed()).collect()
    }

    /// What doing `action` with the lines at `changes` writes.
    pub fn writes(&self, changes: &[usize], action: Action) -> Writes {
        let mut picked = vec![false; self.lines.len()];
        for &at in changes {
            picked[at] = true;
        }
        let index = |at: usize, line: &Line| match action {
            _ if !picked[at] => line.index,
            Action::Stage => !line.head,
            Action::Unstage | Action::Discard => line.head,
        };
        let worktree = |at: usize, line: &Line| {
            if picked[at] { line.head } else { line.worktree }
        };
        Writes {
            index: self.content(index),
            worktree: (action == Action::Discard).then(|| self.content(worktree)),
        }
    }

    /// The version of the file holding the lines that `keep` picks: with
    /// none, no file, unless HEAD and the work tree both have one, and so an
    /// empty file would be the change.
    fn content(&self, keep: impl Fn(usize, &Line) -> bool) -> Content {
        let kept: Vec<&Line> = (self.lines.iter().enumerate())
            .filter(|&(at, line)| keep(at, line))
            .map(|(_, line)| line)
            .collect();
        if kept.is_empty() && !(self.head && self.worktree) {
            return Content::Gone;
        }
        let mut bytes = Vec::new();
        for (at, line) in kept.iter().enumerate() {
            bytes.extend_from_slice(&line.text);
            // A line that was last, without a newline, may be last no more.
            if at + 1 < kept.len() && !line.text.ends_with(b"\n") {
                bytes.push(b'\n');
            }
        }
        Content::Bytes(bytes)
    }
}

/// Whether a file of `mode` is a link or a submodule, whose lines are not
/// a file's.
fn special(mode: &str) -> bool {
    mode == "120000" || mode == "160000"
}

/// Which versions a line of a unified diff is in: both, or the old or new
/// alone.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Both,
    Old,
    New,
}

/// What a unified diff of one file says.
#[derive(Debug, Default)]
struct Parsed<'a> {
    /// Its lines, by the versions they are in, with their text.
    ops: Vec<(Side, &'a [u8])>,
    /// Whether there is a diff at all.
    present: bool,
    /// Whether the file is new, or gone, in the new version.
    new: bool,
    /// Whether its lines are a text's, rather than a binary file's, or
    /// combined, as of a file in conflict, or a link's or submodule's.
    plain: bool,
    /// The file's mode, as the diff says it.
    mode: Option<&'a str>,
}

/// What `diff`, a unified diff of a file, says, of the file the diff is
/// to, or with a file renamed but not seen to be, of the file that is not
/// deleted.
fn parse(diff: &[u8]) -> Parsed<'_> {
    let mut sections = Vec::new();
    for line in diff.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b"diff ") || sections.is_empty() {
            sections.push(Vec::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    let deleted =
        |section: &Vec<&[u8]>| (section.iter()).any(|line| line.starts_with(b"deleted file mode "));
    let section = match sections.len() {
        0 => {
            return Parsed {
                plain: true,
                ..Parsed::default()
            };
        }
        1 => &sections[0],
        _ => (sections.iter().find(|section| !deleted(section))).unwrap_or(&sections[0]),
    };
    let mut parsed = Parsed {
        present: true,
        plain: true,
        ..Parsed::default()
    };
    let mut lines = section.iter().copied();
    for line in lines.by_ref() {
        let text = std::str::from_utf8(line).unwrap_or_default().trim_end();
        let mode = |prefix: &str| text.strip_prefix(prefix);
        if text.starts_with("@@") {
            parsed.plain &= !text.starts_with("@@@");
            break;
        } else if ["diff --cc ", "diff --combined ", "Binary files "]
            .iter()
            .any(|start| text.starts_with(start))
            || text == "GIT binary patch"
        {
            parsed.plain = false;
        } else if let Some(mode) = mode("new file mode ") {
            parsed.new = true;
            parsed.mode = Some(mode);
        } else if let Some(mode) = mode("deleted file mode ").or(mode("new mode ")) {
            parsed.mode = Some(mode);
        } else if let Some(index) = mode("index ") {
            parsed.mode = parsed.mode.or(index.split(' ').nth(1));
        }
    }
    parsed.plain &= !parsed.mode.is_some_and(special);
    for line in lines {
        let side = match line.first() {
            Some(b'+') => Side::New,
            Some(b'-') => Side::Old,
            Some(b' ') => Side::Both,
            // A blank line unchanged, as `diff.suppressBlankEmpty` gives it.
            Some(b'\n') => {
                parsed.ops.push((Side::Both, line));
                continue;
            }
            // The line before is the last of its versions, without a newline.
            Some(b'\\') => {
                if let Some((_, text)) = parsed.ops.last_mut() {
                    *text = text.strip_suffix(b"\n").unwrap_or(text);
                }
                continue;
            }
            _ => continue,
        };
        parsed.ops.push((side, &line[1..]));
    }
    parsed
}

/// The file's lines, from `staged`, the lines of a diff from HEAD to the
/// index, and `unstaged`, from the index to the work tree, each with the
/// whole file as context, or none if nothing changed. Lines that HEAD alone
/// has, then those the work tree alone has, come before each of the
/// index's, which both diffs have in order. Returns `None` if they do not
/// agree on the index's lines.
fn merge(staged: &[(Side, &[u8])], unstaged: &[(Side, &[u8])]) -> Option<Vec<Line>> {
    let (staged, unstaged): (Cow<[_]>, Cow<[_]>) = match (staged.is_empty(), unstaged.is_empty()) {
        (true, true) => return Some(Vec::new()),
        (true, false) => (indexed(unstaged, Side::New).into(), unstaged.into()),
        (false, true) => (staged.into(), indexed(staged, Side::Old).into()),
        (false, false) => (staged.into(), unstaged.into()),
    };
    let line = |text: &[u8], head, index, worktree| Line {
        text: text.to_vec(),
        head,
        index,
        worktree,
    };
    let (mut staged, mut unstaged) = (staged.iter().peekable(), unstaged.iter().peekable());
    let mut lines = Vec::new();
    loop {
        while let Some((_, text)) = staged.next_if(|&&(side, _)| side == Side::Old) {
            lines.push(line(text, true, false, false));
        }
        while let Some((_, text)) = unstaged.next_if(|&&(side, _)| side == Side::New) {
            lines.push(line(text, false, false, true));
        }
        match (staged.next(), unstaged.next()) {
            (Some(&(head, text)), Some(&(worktree, _))) => {
                lines.push(line(text, head == Side::Both, true, worktree == Side::Both));
            }
            (None, None) => return Some(lines),
            _ => return None,
        }
    }
}

/// The lines of `ops` that are not on `side` alone, as unchanged: the
/// lines of the index, as a diff of nothing changed would have them.
fn indexed<'a>(ops: &[(Side, &'a [u8])], side: Side) -> Vec<(Side, &'a [u8])> {
    (ops.iter())
        .filter(|&&(other, _)| other != side)
        .map(|&(_, text)| (Side::Both, text))
        .collect()
}

/// The hunks of `lines`: their changes, each with as many lines around it
/// as are unchanged, up to [`CONTEXT`], one hunk where they meet.
fn hunks(lines: &[Line]) -> Vec<Hunk> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (at, _) in lines.iter().enumerate().filter(|(_, line)| line.changed()) {
        let (start, end) = (
            at.saturating_sub(CONTEXT),
            (at + 1 + CONTEXT).min(lines.len()),
        );
        match ranges.last_mut() {
            Some(last) if start <= last.end => last.end = end,
            _ => ranges.push(start..end),
        }
    }
    // Lines of HEAD's version and the work tree's before each hunk.
    let (mut head, mut worktree, mut at) = (0, 0, 0);
    let mut hunks = Vec::new();
    for range in ranges {
        for line in &lines[at..range.start] {
            head += usize::from(line.head);
            worktree += usize::from(line.worktree);
        }
        let of = |version: fn(&Line) -> bool| {
            lines[range.clone()]
                .iter()
                .filter(|line| version(line))
                .count()
        };
        let (start, count) = match of(|line| line.worktree) {
            0 => (head, of(|line| line.head)),
            count => (worktree, count),
        };
        hunks.push(Hunk {
            header: span(start + 1, count),
            lines: range.clone(),
        });
        at = range.start;
    }
    hunks
}

/// What to show of `diffs`, unified diffs as git gives them: their hunks,
/// without their files' headers, or for a binary file or a change of mode
/// alone, all of each, as there are no hunks, each hunk's header as the
/// number of the line it starts at. Each line is tagged as [`tags`] says.
fn plain(diffs: &[&[u8]]) -> (String, Vec<Row>) {
    let text: Vec<String> = (diffs.iter())
        .map(|diff| super::hunks(&String::from_utf8_lossy(diff)))
        .filter(|text| !text.is_empty())
        .collect();
    let text = text.join("\n");
    let tags = super::tags(&text);
    let lines: Vec<Cow<str>> = (text.lines().zip(&tags))
        .map(|(line, tag)| match tag {
            Some("hunk") => header(line).into(),
            _ => line.into(),
        })
        .collect();
    let mut shown = lines.join("\n");
    if !shown.is_empty() {
        shown.push('\n');
    }
    (shown, tags.into_iter().map(Row::Other).collect())
}

/// The lines from `start`, counted from 1, `count` of them, as a hunk's
/// header says them: `3 to 9`.
fn span(start: usize, count: usize) -> String {
    format!("{start} to {}", start + count.max(1) - 1)
}

/// A hunk's header, `line`, as the numbers of the lines it starts and ends
/// at in the version it changes to, or the one it changes from if that has
/// none of it: `60 to 66` of `@@ -60,6 +60,7 @@ fn main() {`.
fn header(line: &str) -> String {
    let ranges: Vec<(usize, usize)> = (line.split_whitespace())
        .skip(1)
        .take_while(|word| !word.starts_with('@'))
        .filter_map(|range| {
            let range = range.get(1..)?;
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            Some((start.parse().ok()?, count.parse().ok()?))
        })
        .collect();
    let to = ranges.last().filter(|(_, count)| *count > 0);
    to.or(ranges.first())
        .map_or_else(String::new, |&(start, count)| span(start, count))
}

#[cfg(test)]
mod tests {
    use super::{Action, Check, Content, FileDiffs, Line, Model, Row, Shown, Writes, header};

    /// The diffs of a file in the index and the work tree, from HEAD to the
    /// index, `staged`, and from the index to the work tree, `unstaged`.
    fn diffs(staged: &str, unstaged: &str) -> FileDiffs {
        FileDiffs {
            staged: staged.as_bytes().to_vec(),
            unstaged: unstaged.as_bytes().to_vec(),
            index_mode: Some("100644".to_owned()),
            conflicted: false,
            in_worktree: true,
        }
    }

    const HEADER: &str = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n";

    /// A unified diff of `f`, with `body` as its one hunk.
    fn diff(body: &str) -> String {
        format!("{HEADER}@@ -1 +1 @@\n{body}")
    }

    fn texts(model: &Model, version: fn(&Line) -> bool) -> String {
        (model.lines.iter())
            .filter(|line| version(line))
            .map(|line| String::from_utf8_lossy(&line.text).into_owned())
            .collect()
    }

    #[test]
    fn versions_line_up_on_the_index() {
        // HEAD: a b c d; index: a B c d; work tree: a B c D e.
        let staged = diff(" a\n-b\n+B\n c\n d\n");
        let unstaged = diff(" a\n B\n c\n-d\n+D\n+e\n");
        let model = Model::of(diffs(&staged, &unstaged)).unwrap();
        assert_eq!(texts(&model, |line| line.head), "a\nb\nc\nd\n");
        assert_eq!(texts(&model, |line| line.index), "a\nB\nc\nd\n");
        assert_eq!(texts(&model, |line| line.worktree), "a\nB\nc\nD\ne\n");
        let staged: Vec<bool> = (model.lines.iter())
            .filter(|line| line.changed())
            .map(Line::staged)
            .collect();
        // b, B staged; d, D and e not.
        assert_eq!(staged, [true, true, false, false, false]);
        assert_eq!(model.hunks.len(), 1);
        assert_eq!(model.hunks[0].header, "1 to 5");
        assert_eq!(model.check(Row::Header(0)), Some(Check::Mixed));
        assert_eq!(model.check(Row::Line(0)), None);
        // a b B c d D e: b is gone from the work tree, before B, its second
        // line; d before D, its fourth.
        let lines: Vec<Option<usize>> = (0..7)
            .map(|at| model.worktree_line(Row::Line(at)))
            .collect();
        let at = |line| Some(line);
        assert_eq!(lines, [at(0), at(1), at(1), at(2), at(3), at(3), at(4)]);
        assert_eq!(model.worktree_line(Row::Header(0)), Some(0));
        assert_eq!(model.worktree_line(Row::Other(None)), None);
    }

    #[test]
    fn a_diff_of_nothing_is_the_other_one_s_index() {
        let unstaged = diff(" a\n-b\n+c\n");
        let model = Model::of(diffs("", &unstaged)).unwrap();
        assert_eq!(texts(&model, |line| line.head), "a\nb\n");
        assert_eq!(texts(&model, |line| line.worktree), "a\nc\n");
        let staged = diff(" a\n-b\n+c\n");
        let model = Model::of(diffs(&staged, "")).unwrap();
        assert_eq!(texts(&model, |line| line.index), "a\nc\n");
        assert_eq!(texts(&model, |line| line.worktree), "a\nc\n");
        assert_eq!(model.check(Row::Header(0)), Some(Check::On));
    }

    #[test]
    fn lines_stage_unstage_and_discard() {
        let unstaged = diff(" a\n-b\n+B\n c\n");
        let model = Model::of(diffs("", &unstaged)).unwrap();
        let bytes = |text: &str| Content::Bytes(text.as_bytes().to_vec());
        // Staging the line added alone puts it beside the one it replaces.
        assert_eq!(
            model.writes(&[2], Action::Stage),
            Writes {
                index: bytes("a\nb\nB\nc\n"),
                worktree: None,
            }
        );
        assert_eq!(
            model
                .writes(&model.changes(Row::Header(0)), Action::Stage)
                .index,
            bytes("a\nB\nc\n")
        );
        assert_eq!(
            model.writes(&[1, 2], Action::Discard),
            Writes {
                index: bytes("a\nb\nc\n"),
                worktree: Some(bytes("a\nb\nc\n")),
            }
        );
    }

    #[test]
    fn new_files_go_when_none_of_them_is_left() {
        let added = "diff --git a/f b/f\nnew file mode 100755\nindex 0..1\n--- /dev/null\n\
                     +++ b/f\n@@ -0,0 +1,2 @@\n+a\n+b\n";
        // Untracked: not in the index at all.
        let mut untracked = diffs("", added);
        untracked.index_mode = None;
        let model = Model::of(untracked).unwrap();
        assert_eq!(model.mode, "100755");
        assert_eq!(model.hunks[0].header, "1 to 2");
        assert_eq!(
            model.writes(&[0], Action::Stage).index,
            Content::Bytes(b"a\n".to_vec())
        );
        assert_eq!(
            model.writes(&[0, 1], Action::Discard).worktree,
            Some(Content::Gone)
        );
        // Added, then unstaged line by line.
        let model = Model::of(diffs(added, "")).unwrap();
        assert_eq!(model.writes(&[0, 1], Action::Unstage).index, Content::Gone);
    }

    #[test]
    fn lines_without_a_newline_get_one_when_not_last() {
        let unstaged =
            format!("{HEADER}@@ -1,2 +1,3 @@\n a\n-b\n\\ No newline at end of file\n+b\n+c\n");
        let model = Model::of(diffs("", &unstaged)).unwrap();
        // Staging `c` alone keeps `b` without one, so gives it one.
        assert_eq!(
            model.writes(&[3], Action::Stage).index,
            Content::Bytes(b"a\nb\nc\n".to_vec())
        );
        let shown = Shown::of(diffs("", &unstaged));
        assert_eq!(
            shown.text,
            "1 to 3\n a\n-b\n\\ No newline at end of file\n+b\n+c\n"
        );
        assert_eq!(
            shown.rows,
            [
                Row::Header(0),
                Row::Line(0),
                Row::Line(1),
                Row::Other(None),
                Row::Line(2),
                Row::Line(3)
            ]
        );
    }

    #[test]
    fn far_changes_are_hunks_of_their_own() {
        let body: String = (1..=20)
            .map(|line| match line {
                2 => "-2\n+two\n".to_owned(),
                18 => "-18\n+eighteen\n".to_owned(),
                _ => format!(" {line}\n"),
            })
            .collect();
        let model = Model::of(diffs("", &diff(&body))).unwrap();
        let headers: Vec<&str> = model
            .hunks
            .iter()
            .map(|hunk| hunk.header.as_str())
            .collect();
        assert_eq!(headers, ["1 to 5", "15 to 20"]);
    }

    #[test]
    fn what_cannot_be_staged_by_line_shows_as_git_says() {
        let binary = "diff --git a/f b/f\nindex 1..2 100644\nBinary files a/f and b/f differ\n";
        let shown = Shown::of(diffs("", binary));
        assert!(shown.model.is_none());
        assert_eq!(shown.text, binary);
        let combined =
            "diff --cc f\nindex 1,2..3\n--- a/f\n+++ b/f\n@@@ -1,1 -1,1 +1,2 @@@\n- a\n -b\n++c\n";
        let mut conflicted = diffs("", combined);
        conflicted.conflicted = true;
        let shown = Shown::of(conflicted);
        assert!(shown.model.is_none());
        assert_eq!(shown.text, "1 to 2\n- a\n -b\n++c\n");
        assert_eq!(shown.rows[0], Row::Other(Some("hunk")));
        assert_eq!(Shown::of(diffs("", "")).text, "");
    }

    #[test]
    fn headers_are_their_line_numbers() {
        assert_eq!(
            header("@@ -60,6 +62,7 @@ fn main() -> glib::ExitCode {"),
            "62 to 68"
        );
        assert_eq!(header("@@@ -1,1 -1,1 +3,5 @@@"), "3 to 7");
        assert_eq!(header("@@ -1 +1 @@"), "1 to 1");
        assert_eq!(header("@@ -5,2 +4,0 @@"), "5 to 6");
    }
}

#[cfg(test)]
mod git_tests {
    use std::fmt::Write;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use gtk::glib;

    use super::{Action, Content, Row, Shown};
    use crate::git::{file_diffs, set_index, set_worktree};

    #[test]
    fn writes_go_through_git_as_it_converts_text() {
        let top = std::env::temp_dir().join(format!("craft-lines-{}", std::process::id()));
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
        let lines = |changed: &[usize], end: &str| {
            let mut text = String::new();
            for line in 0..20 {
                let word = if changed.contains(&line) {
                    "changed"
                } else {
                    "line"
                };
                write!(text, "{word} {line}{end}").unwrap();
            }
            text
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Craft"]);
        git(&["config", "user.email", "craft@example.com"]);
        // Kept with newlines alone, but checked out with carriage returns.
        git(&["config", "core.autocrlf", "true"]);
        fs::write(top.join("f"), lines(&[], "\r\n")).unwrap();
        git(&["add", "f"]);
        git(&["commit", "-q", "-m", "first"]);
        fs::write(top.join("f"), lines(&[1, 18], "\r\n")).unwrap();
        let path = Path::new("f");
        let context = glib::MainContext::new();
        let shown = || Shown::of(context.block_on(file_diffs(&top, path, None)).unwrap());
        let write = |action: Action, row: Row| {
            let shown = shown();
            let model = shown.model.unwrap();
            let writes = model.writes(&model.changes(row), action);
            let bytes = |content: &Content| match content {
                Content::Bytes(bytes) => Some(bytes.clone()),
                Content::Gone => None,
            };
            context
                .block_on(set_index(
                    &top,
                    path,
                    bytes(&writes.index).as_deref(),
                    &model.mode,
                ))
                .unwrap();
            if let Some(worktree) = &writes.worktree {
                context
                    .block_on(set_worktree(
                        &top,
                        path,
                        bytes(worktree).as_deref(),
                        &model.mode,
                    ))
                    .unwrap();
            }
        };

        let before = shown();
        assert_eq!(before.model.as_ref().unwrap().hunks.len(), 2);
        // Staging the second hunk stages it alone, and still shows it.
        write(Action::Stage, Row::Header(1));
        assert_eq!(git(&["show", ":f"]), lines(&[18], "\n"));
        let after = shown();
        assert_eq!(after.text, before.text);
        let model = after.model.unwrap();
        assert_eq!(model.check(Row::Header(1)), Some(super::Check::On));
        assert_eq!(model.check(Row::Header(0)), Some(super::Check::Off));
        // Discarding the first keeps carriage returns in the work tree.
        write(Action::Discard, Row::Header(0));
        assert_eq!(
            fs::read_to_string(top.join("f")).unwrap(),
            lines(&[18], "\r\n")
        );
        // Unstaging the other, now the only hunk, leaves it changed in the
        // work tree alone.
        write(Action::Unstage, Row::Header(0));
        assert_eq!(git(&["show", ":f"]), lines(&[], "\n"));
        assert_eq!(git(&["status", "--porcelain"]), " M f\n");
        fs::remove_dir_all(&top).unwrap();
    }
}
