//! Finding what looks like a link in a line of text: web and mail addresses
//! anywhere, the targets of Markdown's links and HTML's `href` and `src`, and
//! words that look like paths, such as `src/main.rs:12` or `README.md`, which
//! are links only if there is a file there, as the caller finds.

use std::ops::Range;

/// The schemes of the addresses found anywhere, each followed by `://`.
const SCHEMES: [&str; 6] = ["https", "http", "ftp", "ftps", "sftp", "file"];

/// How long a word can be, in bytes, to be taken for a path.
const MAX_PATH: usize = 1024;

/// Where a link goes.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// An address for the system to open, such as a web page's.
    Uri(String),
    /// A path, relative, absolute or from `~`, and the place in the file
    /// given with it. `named` says whether a link names it as its target, as
    /// Markdown's do, rather than its only looking like a path.
    Path {
        path: String,
        place: Place,
        named: bool,
    },
    /// A place in the same file, by its fragment, such as a heading's
    /// `install` or a line's `L12`.
    Here(String),
}

/// A place in a file that a link gives: a line, and a column on it, or an
/// anchor, such as a heading's, or neither, for the file's start.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub anchor: Option<String>,
}

impl Place {
    /// The place that `fragment`, what follows a link's `#`, gives: a line,
    /// as `L12` or `12,5`, or else an anchor, if there is one.
    pub fn from_fragment(fragment: &str) -> Self {
        match fragment_line(fragment) {
            (Some(line), column) => Self {
                line: Some(line),
                column,
                anchor: None,
            },
            _ => Self {
                anchor: (!fragment.is_empty())
                    .then(|| percent_decoded(fragment).unwrap_or_else(|| fragment.to_owned())),
                ..Self::default()
            },
        }
    }
}

/// A link: where it is in the line, in bytes, and where it goes.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub target: Target,
}

/// The links in `line`, in order: addresses, and if `paths`, paths too.
pub fn find(line: &str, paths: bool) -> Vec<Found> {
    let mut found = Vec::new();
    addresses(line, &mut found);
    if paths {
        named(line, &mut found);
        words(line, &mut found);
    }
    found.sort_by_key(|found| found.range.start);
    found
}

/// Whether `range` overlaps a link already `found`.
fn overlaps(found: &[Found], range: &Range<usize>) -> bool {
    (found.iter()).any(|found| found.range.start < range.end && range.start < found.range.end)
}

/// Finds the web and mail addresses in `line`: those of [`SCHEMES`],
/// `mailto:` and `www.`, each starting a word.
fn addresses(line: &str, found: &mut Vec<Found>) {
    let mut start = 0;
    while start < line.len() {
        let rest = &line[start..];
        let starts_word = !line[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if starts_word && let Some((prefix, www)) = address_prefix(rest) {
            let end = address_end(line, start, start + prefix);
            if end > start + prefix {
                let text = &line[start..end];
                let uri = if www {
                    format!("https://{text}")
                } else {
                    text.to_owned()
                };
                found.push(Found {
                    range: start..end,
                    target: Target::Uri(uri),
                });
                start = end;
                continue;
            }
        }
        start += rest.chars().next().map_or(1, char::len_utf8);
    }
}

/// How long the start of an address that `text` begins with is, such as
/// `https://` or `www.`, and whether it is `www.`, if it begins with one.
fn address_prefix(text: &str) -> Option<(usize, bool)> {
    let starts = |prefix: &str| {
        text.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if starts("www.") {
        return Some((4, true));
    }
    if starts("mailto:") {
        return Some((7, false));
    }
    let scheme = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(text.len());
    (text[scheme..].starts_with("://")
        && SCHEMES
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&text[..scheme])))
    .then_some((scheme + 3, false))
}

/// Where the address at `start` in `line` ends, its first `from` bytes being
/// its scheme or the like: before a space, quote or angle bracket, and
/// before punctuation that ends a sentence, or a bracket that closes one
/// opened before it.
fn address_end(line: &str, start: usize, from: usize) -> usize {
    let mut end = from;
    for (index, c) in line[from..].char_indices() {
        if c.is_whitespace()
            || c.is_control()
            || matches!(c, '<' | '>' | '"' | '\'' | '`' | '\\' | '|')
        {
            break;
        }
        end = from + index + c.len_utf8();
    }
    while end > from {
        let text = &line[start..end];
        let Some(last) = text.chars().next_back() else {
            break;
        };
        let unbalanced = |open: char| {
            text.chars().filter(|&c| c == open).count()
                < text.chars().filter(|&c| c == last).count()
        };
        let trailing = match last {
            '.' | ',' | ':' | ';' | '!' | '?' | '*' | '_' | '~' => true,
            ')' => unbalanced('('),
            ']' => unbalanced('['),
            '}' => unbalanced('{'),
            _ => false,
        };
        if !trailing {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// Finds the targets that links in `line` name, but for addresses: those of
/// Markdown's inline links and reference definitions, HTML's `href` and
/// `src` attributes, and CSS's `url()`.
fn named(line: &str, found: &mut Vec<Found>) {
    let mut targets = Vec::new();
    // [text](target "title"), or ![alt](<target with spaces>).
    for (index, _) in line.match_indices("](") {
        targets.push(bracketed(line, index + 2));
    }
    // [label]: target, at the start of a line.
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent <= 3
        && line[indent..].starts_with('[')
        && let Some(close) = line[indent..].find("]:")
    {
        let after = indent + close + 2;
        let start = after + (line[after..].len() - line[after..].trim_start().len());
        targets.push(bracketed(line, start));
    }
    // href="target", src='target'.
    let lower = line.to_ascii_lowercase();
    for attribute in ["href", "src"] {
        for (index, _) in lower.match_indices(attribute) {
            let before = lower[..index].chars().next_back();
            if !before.is_some_and(char::is_whitespace) {
                continue;
            }
            let rest = &line[index + attribute.len()..];
            let Some(value) = rest.trim_start().strip_prefix('=') else {
                continue;
            };
            let value = value.trim_start();
            let start = line.len() - value.len();
            targets.push(quoted(line, start));
        }
    }
    // url(target), with or without quotes.
    for (index, _) in lower.match_indices("url(") {
        if lower[..index]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let start = index + 4;
        let range = quoted(line, start).or_else(|| {
            let end = start + line[start..].find(')')?;
            Some(start..end)
        });
        targets.push(range);
    }
    for range in targets.into_iter().flatten() {
        let text = &line[range.clone()];
        if overlaps(found, &range) {
            continue;
        }
        if let Some(target) = named_target(text) {
            found.push(Found { range, target });
        }
    }
}

/// The range of the target at `start` in `line`, as Markdown has it: within
/// `<` and `>`, or up to a space, or a closing bracket not opened within.
fn bracketed(line: &str, start: usize) -> Option<Range<usize>> {
    let rest = &line[start..];
    if let Some(inner) = rest.strip_prefix('<') {
        let end = inner.find('>')?;
        return Some(start + 1..start + 1 + end);
    }
    let mut depth = 0_u32;
    let mut end = rest.len();
    for (index, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => {
                end = index;
                break;
            }
            ')' => depth -= 1,
            c if c.is_whitespace() => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    (end > 0).then_some(start..start + end)
}

/// The range of what is quoted at `start` in `line`, within its quotes.
fn quoted(line: &str, start: usize) -> Option<Range<usize>> {
    let rest = &line[start..];
    let quote = rest.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let end = rest[1..].find(quote)?;
    (end > 0).then_some(start + 1..start + 1 + end)
}

/// Where `text`, a link's target, goes, if it is a path, with the place in
/// the file it gives, or a place in the same file: not an address, which
/// [`addresses`] finds if it is one to open.
fn named_target(text: &str) -> Option<Target> {
    let text = text.trim();
    if text.is_empty() || text.starts_with("//") || has_scheme(text) {
        return None;
    }
    if let Some(fragment) = text.strip_prefix('#') {
        return (!fragment.is_empty()).then(|| Target::Here(fragment.to_owned()));
    }
    let (path, fragment) = text.split_once('#').unwrap_or((text, ""));
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let path = percent_decoded(path)?;
    (!path.is_empty()).then(|| Target::Path {
        path,
        place: Place::from_fragment(fragment),
        named: true,
    })
}

/// Whether `text` starts with a URI scheme and a colon, such as `mailto:`
/// or `data:`, rather than a path, though a letter alone, as in `C:`, is a
/// drive.
fn has_scheme(text: &str) -> bool {
    let Some(colon) = text.find(':') else {
        return false;
    };
    let scheme = &text[..colon];
    scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// The line and column that a fragment such as `L12` or `12,5` gives, as
/// GitHub's and editors' links do.
fn fragment_line(fragment: &str) -> (Option<u32>, Option<u32>) {
    let fragment = fragment.strip_prefix('L').unwrap_or(fragment);
    let fragment = fragment
        .split_once('-')
        .map_or(fragment, |(start, _)| start);
    let (line, column) = (fragment.split_once([',', ':', 'C']))
        .map_or((fragment, None), |(line, column)| (line, Some(column)));
    match line.parse::<u32>() {
        Ok(line) if line > 0 => (
            Some(line),
            column
                .and_then(|column| column.parse().ok())
                .filter(|&column| column > 0),
        ),
        _ => (None, None),
    }
}

/// `text` with its `%` escapes decoded, if they make UTF-8.
fn percent_decoded(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_owned());
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = hex {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Whether `c` can be in a word taken for a path, with a line after it.
fn in_path(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~' | '+' | '@' | '%' | '#' | ':')
}

/// Finds the words in `line` that look like paths, with `/` in them, or a
/// file's extension, as `src/main.rs` or `README.md`, or a dotfile's name,
/// as `.envrc`, with any line after, as `:12`, `:12:5` or `#L12`.
fn words(line: &str, found: &mut Vec<Found>) {
    let mut chars = line.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if !in_path(c) {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some(&(index, c)) = chars.peek() {
            if !in_path(c) {
                break;
            }
            end = index + c.len_utf8();
            chars.next();
        }
        // Punctuation that ends a sentence.
        let word = line[start..end].trim_end_matches(['.', ':', '#']);
        let range = start..start + word.len();
        // A closing tag's name, as `</a>`, is no path.
        let closing = word.starts_with('/') && line[..start].ends_with('<');
        if word.len() > MAX_PATH || closing || overlaps(found, &range) {
            continue;
        }
        if let Some(target) = word_target(word) {
            found.push(Found { range, target });
        }
    }
}

/// Where `word` goes, if it looks like a path.
fn word_target(word: &str) -> Option<Target> {
    if word.contains("://") || word.contains("::") || word.starts_with("//") {
        return None;
    }
    let (word, place) = if let Some((path, fragment)) = word.split_once('#') {
        (path, Place::from_fragment(fragment))
    } else {
        let (word, (line, column)) = line_after(word);
        let place = Place {
            line,
            column,
            anchor: None,
        };
        (word, place)
    };
    // What is left with a colon is no path, such as a time or a key.
    if word.contains(':') || word.contains('#') || !looks_like_path(word) {
        return None;
    }
    Some(Target::Path {
        path: word.to_owned(),
        place,
        named: false,
    })
}

/// `word` without the line and column after it, as `:12` or `:12:5`, and
/// those.
fn line_after(word: &str) -> (&str, (Option<u32>, Option<u32>)) {
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u32>().ok())
            .flatten()
            .filter(|&number| number > 0)
    };
    let mut parts = word.rsplitn(3, ':');
    let last = parts.next().unwrap_or_default();
    let middle = parts.next();
    let first = parts.next();
    match (first, middle.and_then(number), number(last)) {
        (Some(path), Some(line), Some(column)) => (path, (Some(line), Some(column))),
        _ => match word.rsplit_once(':') {
            Some((path, line)) if number(line).is_some() => (path, (number(line), None)),
            _ => (word, (None, None)),
        },
    }
}

/// Whether `word` looks like a path: one with `/` in it and a name, or a
/// file's name with an extension, with letters in it, or a dotfile's.
fn looks_like_path(word: &str) -> bool {
    let has_name = word.chars().any(char::is_alphanumeric);
    if word.contains('/') {
        return has_name;
    }
    if let Some(name) = word.strip_prefix('.') {
        return name.starts_with(|c: char| c.is_alphabetic()) && !name.contains('.');
    }
    word.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && !stem.ends_with('.')
            && extension.chars().any(char::is_alphabetic)
            && extension.chars().all(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use super::{Found, Place, Target, find};

    /// The text of each link found in `line`, and where it goes.
    fn links(line: &str) -> Vec<(&str, Target)> {
        (find(line, true).into_iter())
            .map(|Found { range, target }| (&line[range], target))
            .collect()
    }

    fn uri(text: &str) -> Target {
        Target::Uri(text.to_owned())
    }

    fn path(path: &str, line: Option<u32>, column: Option<u32>, named: bool) -> Target {
        Target::Path {
            path: path.to_owned(),
            place: Place {
                line,
                column,
                anchor: None,
            },
            named,
        }
    }

    fn heading(path: &str, anchor: &str) -> Target {
        Target::Path {
            path: path.to_owned(),
            place: Place {
                anchor: Some(anchor.to_owned()),
                ..Place::default()
            },
            named: true,
        }
    }

    #[test]
    fn addresses_are_found_anywhere() {
        assert_eq!(
            links("// See https://example.com/a?b=1#c, or (http://x.org/wiki/A_(b)).")
                .into_iter()
                .collect::<Vec<_>>(),
            [
                (
                    "https://example.com/a?b=1#c",
                    uri("https://example.com/a?b=1#c")
                ),
                ("http://x.org/wiki/A_(b)", uri("http://x.org/wiki/A_(b)")),
            ]
        );
        assert_eq!(
            links(r#"let url = "https://docs.rs/gtk4";"#),
            [("https://docs.rs/gtk4", uri("https://docs.rs/gtk4"))]
        );
        assert_eq!(
            links("Mail mailto:me@example.com or visit www.gnome.org."),
            [
                ("mailto:me@example.com", uri("mailto:me@example.com")),
                ("www.gnome.org", uri("https://www.gnome.org")),
            ]
        );
        assert_eq!(links("<https://a.b/c>")[0].0, "https://a.b/c");
        assert_eq!(links("ws://a.b, xhttps://a.b, https://"), []);
    }

    #[test]
    fn markdown_and_html_targets_are_found() {
        assert_eq!(
            links("[the guide](docs/guide.md#install) and [c](https://c.org)"),
            [
                ("docs/guide.md#install", heading("docs/guide.md", "install")),
                ("https://c.org", uri("https://c.org")),
            ]
        );
        assert_eq!(
            links("![logo](<my logo.png> \"Logo\")")[0],
            ("my logo.png", path("my logo.png", None, None, true))
        );
        assert_eq!(
            links("[1]: LICENSE"),
            [("LICENSE", path("LICENSE", None, None, true))]
        );
        assert_eq!(
            links(r#"<a href="../index.html">Home</a><img src='a%20b.svg'>"#),
            [
                ("../index.html", path("../index.html", None, None, true)),
                ("a%20b.svg", path("a b.svg", None, None, true)),
            ]
        );
        assert_eq!(
            links("background: url(img/bg.png);"),
            [("img/bg.png", path("img/bg.png", None, None, true))]
        );
        assert_eq!(
            links("[top](#top) [js](javascript:void(0)) [x](a.md#caf%C3%A9)"),
            [
                ("#top", Target::Here("top".to_owned())),
                ("a.md#caf%C3%A9", heading("a.md", "café")),
            ]
        );
        assert_eq!(
            links("[code](src/main.rs#L12)")[0].1,
            path("src/main.rs", Some(12), None, true)
        );
    }

    #[test]
    fn words_that_look_like_paths_are_found() {
        assert_eq!(
            links("error at src/editor.rs:1202:5: in ./build.rs, ~/notes.txt and Cargo.toml."),
            [
                (
                    "src/editor.rs:1202:5",
                    path("src/editor.rs", Some(1202), Some(5), false)
                ),
                ("./build.rs", path("./build.rs", None, None, false)),
                ("~/notes.txt", path("~/notes.txt", None, None, false)),
                ("Cargo.toml", path("Cargo.toml", None, None, false)),
            ]
        );
        assert_eq!(
            links("#include \"gtk/gtk.h\""),
            [("gtk/gtk.h", path("gtk/gtk.h", None, None, false))]
        );
        assert_eq!(links("cat .envrc")[0].1, path(".envrc", None, None, false));
        assert_eq!(
            links("file.rs:12")[0].1,
            path("file.rs", Some(12), None, false)
        );
        assert_eq!(
            links("use std::fs; x = 1.5 / 2; v1.2.3 at 12:30, this..that; ..."),
            []
        );
    }
}
