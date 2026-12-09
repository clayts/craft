//! Searching a project's files on other threads, as `GtkSourceView`
//! searches a file.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::{fs, thread};

use futures_channel::mpsc;
use gtk::glib;
use sourceview::prelude::*;

use crate::editor::MAX_SIZE;
use crate::git;
use crate::sidebar::file_tree::HIDDEN;

/// How many matches a search finds at most, to keep its results in hand.
pub const LIMIT: usize = 10_000;

/// How many leading bytes of a file are checked for a NUL, which only binary
/// files have.
const SNIFF_LEN: u64 = 8192;

/// How many characters of a line a match shows before it, the rest giving
/// way to an ellipsis, so that it shows in a narrow sidebar.
const CONTEXT: usize = 12;

/// How many characters of a line a match shows after it, at most.
const TAIL: usize = 200;

/// What to find, as a find bar's settings say.
#[derive(Clone, Debug)]
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub regex: bool,
}

impl Query {
    pub fn new(settings: &sourceview::SearchSettings) -> Self {
        Self {
            text: settings.search_text().unwrap_or_default().into(),
            case_sensitive: settings.is_case_sensitive(),
            whole_words: settings.is_at_word_boundaries(),
            regex: settings.is_regex_enabled(),
        }
    }

    /// Search settings for the query, for `GtkSourceView` to search a buffer.
    pub fn settings(&self) -> sourceview::SearchSettings {
        let settings = sourceview::SearchSettings::new();
        settings.set_search_text(Some(&self.text));
        settings.set_case_sensitive(self.case_sensitive);
        settings.set_at_word_boundaries(self.whole_words);
        settings.set_regex_enabled(self.regex);
        settings
    }

    /// The query as a regular expression that matches what `GtkSourceView`'s
    /// search does: plain text matches as written, and a whole word as one
    /// that starts and ends a word.
    pub fn regex(&self) -> Result<glib::Regex, glib::Error> {
        let pattern = match (self.regex, self.whole_words) {
            (true, false) => self.text.clone(),
            (true, true) => format!("\\b{}\\b", self.text),
            (false, false) => glib::Regex::escape_string(&self.text).into(),
            (false, true) => format!(
                "(?<!\\w)(?=\\w){}(?<=\\w)(?!\\w)",
                glib::Regex::escape_string(&self.text)
            ),
        };
        let mut flags = glib::RegexCompileFlags::MULTILINE | glib::RegexCompileFlags::OPTIMIZE;
        if !self.case_sensitive {
            flags |= glib::RegexCompileFlags::CASELESS;
        }
        glib::Regex::new(&pattern, flags, glib::RegexMatchFlags::NOTEMPTY)
            .map(|regex| regex.expect("patterns that compile make regexes"))
    }
}

/// A match: where it starts and ends, as a line and a character in it,
/// counted from 0, and its first line, to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub start: (i32, i32),
    pub end: (i32, i32),
    /// The match's first line, as Pango markup with the match in bold.
    pub markup: String,
}

impl Hit {
    /// What lies from byte `start` to `end` of `line`, line `number` of a
    /// text, or to the line's end, should it end first.
    pub fn on_line(number: u32, line: &str, start: usize, end: usize) -> Self {
        let number = i32::try_from(number).unwrap_or(i32::MAX);
        let end = end.clamp(start, line.len());
        let column = |byte: usize| i32::try_from(line[..byte].chars().count()).unwrap_or(i32::MAX);
        Self {
            start: (number, column(start)),
            end: (number, column(end)),
            markup: markup(line, 0, start, end),
        }
    }
}

/// What a search of a project finds, as it goes.
pub enum Found {
    /// A file's matches, or none yet for a file open in a tab, to be searched
    /// as it stands there.
    File {
        path: PathBuf,
        hits: Option<Vec<Hit>>,
    },
    /// Every file of the project, in the order of their paths, once all are
    /// searched.
    All(Vec<PathBuf>),
}

/// Searches the files under `root` for `query` on other threads, one for
/// each core, but for those git ignores and binary ones. Sends each file's
/// matches in turn, in the order of their paths, and each file in `open`
/// unsearched, then all the files, unless what it sends to is dropped, or
/// more than [`LIMIT`] matches are found, first.
pub fn scan(root: PathBuf, query: Query, open: HashSet<PathBuf>) -> mpsc::UnboundedReceiver<Found> {
    let (sender, receiver) = mpsc::unbounded();
    thread::spawn(move || {
        if query.regex().is_err() {
            return;
        }
        let files = project_files(&root);
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let (done, results) = std::sync::mpsc::channel();
        let workers = thread::available_parallelism().map_or(1, NonZero::get);
        let finished = thread::scope(|scope| {
            for _ in 0..workers {
                let done = done.clone();
                let (files, open, next, stop, query, sender) =
                    (&files, &open, &next, &stop, &query, &sender);
                scope.spawn(move || {
                    let Ok(regex) = query.regex() else {
                        return;
                    };
                    while !stop.load(Relaxed) && !sender.is_closed() {
                        let index = next.fetch_add(1, Relaxed);
                        let Some(path) = files.get(index) else {
                            return;
                        };
                        // `None` for a file with no matches, `Some(None)` for
                        // one open in a tab, to be searched there.
                        let found = if open.contains(path) {
                            Some(None)
                        } else {
                            read(path)
                                .map(|text| hits(&regex, text.as_gstr(), LIMIT + 1))
                                .filter(|hits| !hits.is_empty())
                                .map(Some)
                        };
                        if done.send((index, found)).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(done);
            // Each file's matches, sent in order, as they may come out of it.
            let mut waiting = BTreeMap::new();
            let (mut emitted, mut count) = (0, 0);
            for (index, found) in results {
                waiting.insert(index, found);
                while let Some(found) = waiting.remove(&emitted) {
                    if sender.is_closed() || count > LIMIT {
                        stop.store(true, Relaxed);
                        return false;
                    }
                    let path = files[emitted].clone();
                    emitted += 1;
                    let hits = match found {
                        None => continue,
                        Some(None) => None,
                        Some(Some(mut hits)) => {
                            hits.truncate(LIMIT + 1 - count);
                            count += hits.len();
                            Some(hits)
                        }
                    };
                    if sender.unbounded_send(Found::File { path, hits }).is_err() {
                        stop.store(true, Relaxed);
                        return false;
                    }
                }
            }
            // Unless a worker stopped short, as for a search cancelled.
            emitted == files.len()
        });
        if finished {
            sender.unbounded_send(Found::All(files)).ok();
        }
    });
    receiver
}

/// The files under `root` but for those git ignores, in the order of their
/// paths. Blocks.
pub fn project_files(root: &Path) -> Vec<PathBuf> {
    git::files(root).unwrap_or_else(|| {
        let mut files = Vec::new();
        add_files(root, &mut files);
        files
    })
}

/// Adds the files under `folder`, outside a git work tree, to `files`, in
/// the order of their paths, but for version control's own, which the tree
/// leaves out too. Links are not followed, so that each file comes once.
fn add_files(folder: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<(PathBuf, bool)> = (entries.flatten())
        .filter(|entry| !HIDDEN.iter().any(|name| entry.file_name() == *name))
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            (kind.is_file() || kind.is_dir()).then(|| (entry.path(), kind.is_dir()))
        })
        .collect();
    entries.sort_unstable();
    for (path, folder) in entries {
        if folder {
            add_files(&path, files);
        } else {
            files.push(path);
        }
    }
}

/// The text of the file at `path`, unless it is not UTF-8 text, or is a
/// link, as git lists those it tracks, or is too large to search.
pub fn read(path: &Path) -> Option<glib::GString> {
    let metadata = path.symlink_metadata().ok()?;
    if metadata.is_symlink() || metadata.len() > MAX_SIZE {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    // A binary file shows itself early, so is read no further.
    (&mut file).take(SNIFF_LEN).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .map(glib::GString::from)
}

/// The matches of `regex` in `text`, up to `limit` of them.
pub fn hits(regex: &glib::Regex, text: &glib::GStr, limit: usize) -> Vec<Hit> {
    let mut hits = Vec::new();
    let Ok(matches) = regex.match_full(text, 0, glib::RegexMatchFlags::empty()) else {
        return hits;
    };
    let mut lines = Lines::new(text);
    while let Some((start, end)) = (matches.matches()).then(|| matches.fetch_pos(0)).flatten() {
        let (start, end) = (offset(start), offset(end));
        let first = lines.locate(start);
        let markup = markup(text, lines.line_start, start, end);
        hits.push(Hit {
            start: first,
            end: lines.locate(end),
            markup,
        });
        if hits.len() >= limit || !matches.next().unwrap_or(false) {
            break;
        }
    }
    hits
}

fn offset(position: i32) -> usize {
    usize::try_from(position).expect("matches are in the text")
}

/// Finds the lines and characters of byte offsets into a text, given in
/// order, counting on from the last.
struct Lines<'a> {
    text: &'a str,
    /// The last offset given, its line, and its character in that line.
    offset: usize,
    line: i32,
    character: usize,
    /// Where the line of the last offset given starts.
    line_start: usize,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            offset: 0,
            line: 0,
            character: 0,
            line_start: 0,
        }
    }

    /// The line `offset`, no lower than the last given, is on, and its
    /// character in that line.
    fn locate(&mut self, offset: usize) -> (i32, i32) {
        let mut from = self.offset;
        for (index, _) in self.text[self.offset..offset].match_indices('\n') {
            self.line += 1;
            self.character = 0;
            self.line_start = self.offset + index + 1;
            from = self.line_start;
        }
        self.character += self.text[from..offset].chars().count();
        self.offset = offset;
        (self.line, i32::try_from(self.character).unwrap_or(i32::MAX))
    }
}

/// The line of `text` that starts at `line_start`, as Pango markup with what
/// lies from `start` to `end` on it, or to its end, in bold, and without the
/// spaces it starts with. Only a little of what comes before shows, and of
/// what comes after, so that a long line takes no longer than a short one.
fn markup(text: &str, line_start: usize, start: usize, end: usize) -> String {
    let end = text[start..end]
        .find('\n')
        .map_or(end, |index| start + index);
    let before = &text[line_start..start];
    let cut = (before.char_indices().rev().nth(CONTEXT - 1)).map(|(index, _)| index);
    let before = match cut {
        Some(cut) if !before[..cut].trim_start().is_empty() => format!("…{}", &before[cut..]),
        _ => before.trim_start().to_owned(),
    };
    let after: String = (text[end..].chars())
        .take_while(|&c| c != '\n')
        .take(TAIL)
        .collect();
    let after = after.trim_end_matches('\r');
    format!(
        "{}<b>{}</b>{}",
        glib::markup_escape_text(&before),
        glib::markup_escape_text(text[start..end].trim_end_matches('\r')),
        glib::markup_escape_text(after)
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use gtk::glib;

    use super::{Found, Hit, LIMIT, Lines, Query, add_files, hits, markup, scan};

    fn query(text: &str, case_sensitive: bool, whole_words: bool, regex: bool) -> Query {
        Query {
            text: text.to_owned(),
            case_sensitive,
            whole_words,
            regex,
        }
    }

    /// Where `query` matches in `text`.
    fn found(query: &Query, text: &str) -> Vec<((i32, i32), (i32, i32))> {
        hits(
            &query.regex().unwrap(),
            glib::GString::from(text).as_gstr(),
            usize::MAX,
        )
        .into_iter()
        .map(|hit| (hit.start, hit.end))
        .collect()
    }

    #[test]
    fn files_come_in_order_but_for_version_control_and_links() {
        let root = std::env::temp_dir().join(format!("craft-files-{}", std::process::id()));
        for folder in ["a", ".git"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["b.txt", "a/c.txt", ".git/HEAD", ".hidden"] {
            fs::write(root.join(file), "").unwrap();
        }
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        let mut files: Vec<PathBuf> = Vec::new();
        add_files(&root, &mut files);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            files,
            [".hidden", "a/c.txt", "b.txt"].map(|file| root.join(file))
        );
    }

    /// What `scan` sends for `query` in `root`, with `open` files.
    fn scanned(root: &std::path::Path, query: &Query, open: &[&str]) -> Vec<Found> {
        use futures_util::StreamExt;
        let open = open.iter().map(|file| root.join(file)).collect();
        let found = scan(root.to_owned(), query.clone(), open);
        glib::MainContext::new().block_on(found.collect())
    }

    #[test]
    fn scans_send_files_in_order_and_stop_past_the_limit() {
        let root = std::env::temp_dir().join(format!("craft-scan-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for n in 0..200 {
            let text = if n % 3 == 0 { "x\ny x\n" } else { "y\n" };
            fs::write(root.join(format!("{n:03}.txt")), text).unwrap();
        }
        fs::write(root.join("binary"), b"x\0").unwrap();
        let found = scanned(&root, &query("x", true, false, false), &["001.txt"]);
        let (files, all): (Vec<_>, Vec<_>) = found
            .iter()
            .partition(|found| matches!(found, Found::File { .. }));
        let names: Vec<String> = (files.iter())
            .map(|found| match found {
                Found::File { path, hits } => {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    assert_eq!(
                        hits.as_ref().map(Vec::len),
                        (name != "001.txt").then_some(2)
                    );
                    name
                }
                Found::All(_) => unreachable!(),
            })
            .collect();
        let mut expected: Vec<String> = (0..200)
            .filter(|n| n % 3 == 0 || *n == 1)
            .map(|n| format!("{n:03}.txt"))
            .collect();
        expected.sort();
        assert_eq!(names, expected);
        assert!(matches!(all[..], [Found::All(files)] if files.len() == 201));
        // Past the limit, files stop coming, and so does the list of all.
        let many = format!("{}\n", "x ".repeat(LIMIT / 4));
        for n in 0..10 {
            fs::write(root.join(format!("{n:03}.txt")), &many).unwrap();
        }
        let found = scanned(&root, &query("x", true, false, false), &[]);
        fs::remove_dir_all(&root).unwrap();
        let counts: Vec<usize> = (found.iter())
            .map(|found| match found {
                Found::File { hits, .. } => hits.as_ref().unwrap().len(),
                Found::All(_) => panic!("the list of all came past the limit"),
            })
            .collect();
        assert_eq!(counts, [LIMIT / 4, LIMIT / 4, LIMIT / 4, LIMIT / 4, 1]);
    }

    #[test]
    fn lines_and_characters_are_counted() {
        let mut lines = Lines::new("ab\nçd\n\nef");
        assert_eq!(lines.locate(1), (0, 1));
        assert_eq!(lines.locate(3), (1, 0));
        assert_eq!(lines.locate(5), (1, 1));
        assert_eq!(lines.locate(8), (3, 0));
        assert_eq!(lines.locate(10), (3, 2));
    }

    #[test]
    fn plain_text_matches_as_written() {
        let text = "a.b A.B a.bc\nxa.b";
        assert_eq!(
            found(&query("a.b", false, false, false), text),
            [
                ((0, 0), (0, 3)),
                ((0, 4), (0, 7)),
                ((0, 8), (0, 11)),
                ((1, 1), (1, 4))
            ]
        );
        assert_eq!(found(&query("a.b", true, false, false), text).len(), 3);
        assert_eq!(
            found(&query("a.b", true, true, false), text),
            [((0, 0), (0, 3))]
        );
    }

    #[test]
    fn whole_words_start_and_end_words() {
        let text = "f(x) g (x) (x)";
        assert_eq!(found(&query("(x", true, true, false), text), []);
        assert_eq!(
            found(&query("x", true, true, false), text),
            [((0, 2), (0, 3)), ((0, 8), (0, 9)), ((0, 12), (0, 13))]
        );
    }

    #[test]
    fn regexes_match_across_lines_but_never_empty() {
        let text = "fn a() {\n}\nfn b() {}\n";
        assert_eq!(
            found(&query(r"\{\n\}", true, false, true), text),
            [((0, 7), (1, 1))]
        );
        assert_eq!(
            found(&query("^fn", true, false, true), text),
            [((0, 0), (0, 2)), ((2, 0), (2, 2))]
        );
        assert_eq!(found(&query("x*", true, false, true), text), []);
        assert!(query("(", true, false, true).regex().is_err());
    }

    #[test]
    fn matches_show_on_their_lines() {
        assert_eq!(
            markup("  let a = <b>;\r\n", 0, 6, 7),
            "let <b>a</b> = &lt;b&gt;;"
        );
        assert_eq!(markup("one\ntwo\nthree", 4, 5, 10), "t<b>wo</b>");
        let long = format!("{}x", "0123456789".repeat(5));
        assert_eq!(markup(&long, 0, 50, 51), "…890123456789<b>x</b>");
        // Leading spaces do not count towards what is cut.
        let indented = format!("{}abc x", " ".repeat(20));
        assert_eq!(markup(&indented, 0, 24, 25), "abc <b>x</b>");
    }

    #[test]
    fn hits_hold_their_lines() {
        assert_eq!(
            hits(
                &query("b", true, false, false).regex().unwrap(),
                glib::gstr!("a\n  b c"),
                usize::MAX
            ),
            [Hit {
                start: (1, 2),
                end: (1, 3),
                markup: "<b>b</b> c".to_owned()
            }]
        );
    }
}
