//! Commenting lines out and back in: Ctrl+/ comments the lines of the
//! selection, or the cursor's line, in the file's language, or uncomments
//! them if every one is a comment already.

use gtk::prelude::*;
use sourceview::prelude::*;

/// How a language marks a comment: from a token to the end of the line, or
/// between two tokens.
#[derive(Debug, PartialEq)]
enum Syntax {
    Line(String),
    Block(String, String),
}

/// A change to one line: `delete` characters from `at` taken out, and
/// `insert` put in their place.
#[derive(Debug, PartialEq)]
struct Edit {
    line: usize,
    at: usize,
    delete: usize,
    insert: String,
}

/// Comments or uncomments the lines of `buffer`'s selection, or its cursor's
/// line, as one action to undo. Does nothing in a language without
/// comments, or with no language.
pub fn toggle(buffer: &sourceview::Buffer) {
    let Some(syntax) = buffer.language().as_ref().and_then(syntax) else {
        return;
    };
    let (start, end) = buffer.selection_bounds().unwrap_or_else(|| {
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        (cursor, cursor)
    });
    let selected = start != end;
    let first = start.line();
    // A selection that ends at the start of a line leaves that line out.
    let last = if selected && end.starts_line() && end.line() > first {
        end.line() - 1
    } else {
        end.line()
    };
    let lines: Vec<String> = (first..=last)
        .map(|line| {
            let start = buffer
                .iter_at_line(line)
                .unwrap_or_else(|| buffer.end_iter());
            let mut end = start;
            if !end.ends_line() {
                end.forward_to_line_end();
            }
            buffer.text(&start, &end, true).into()
        })
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let edits = plan(&lines, &syntax);
    if edits.is_empty() {
        return;
    }
    buffer.begin_user_action();
    // From the end, so that each edit leaves the places of those before it.
    for edit in edits.iter().rev() {
        let line = first + i32::try_from(edit.line).expect("lines fit");
        let offset = |chars: usize| i32::try_from(chars).expect("lines fit");
        let Some(mut from) = buffer.iter_at_line_offset(line, offset(edit.at)) else {
            continue;
        };
        if edit.delete > 0 {
            let Some(mut to) = buffer.iter_at_line_offset(line, offset(edit.at + edit.delete))
            else {
                continue;
            };
            buffer.delete(&mut from, &mut to);
        }
        buffer.insert(&mut from, &edit.insert);
    }
    // The whole lines stay selected, comment tokens and all.
    if selected {
        let start = buffer
            .iter_at_line(first)
            .unwrap_or_else(|| buffer.start_iter());
        let mut end = buffer
            .iter_at_line(last)
            .unwrap_or_else(|| buffer.end_iter());
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        buffer.select_range(&start, &end);
    }
    buffer.end_user_action();
}

/// How `language` marks comments, as its metadata says: by line where it
/// can, or else by block.
fn syntax(language: &sourceview::Language) -> Option<Syntax> {
    if let Some(start) = language.metadata("line-comment-start") {
        return Some(Syntax::Line(start.into()));
    }
    let start = language.metadata("block-comment-start")?;
    let end = language.metadata("block-comment-end")?;
    Some(Syntax::Block(start.into(), end.into()))
}

/// The edits that comment `lines`, at the indent of the least indented, or
/// uncomment them if all are comments already. Blank lines are left as
/// they are. Places count characters.
fn plan(lines: &[&str], syntax: &Syntax) -> Vec<Edit> {
    let (start, end) = match syntax {
        Syntax::Line(start) => (start.as_str(), None),
        Syntax::Block(start, end) => (start.as_str(), Some(end.as_str())),
    };
    let filled = || (lines.iter().enumerate()).filter(|(_, line)| !line.trim().is_empty());
    let commented = |line: &str| {
        let line = line.trim();
        line.starts_with(start)
            && end.is_none_or(|end| line.len() >= start.len() + end.len() && line.ends_with(end))
    };
    if filled().next().is_none() {
        return Vec::new();
    }
    let mut edits = Vec::new();
    if filled().all(|(_, line)| commented(line)) {
        for (index, line) in filled() {
            let indent = indent(line);
            let after = &line[indent_bytes(line)..][start.len()..];
            let space = usize::from(after.starts_with(' '));
            edits.push(Edit {
                line: index,
                at: indent,
                delete: start.chars().count() + space,
                insert: String::new(),
            });
            if let Some(end) = end {
                let content = line.trim_end();
                let before = &content[..content.len() - end.len()];
                // Not the space of the start token, on a line of nothing else.
                let space = usize::from(
                    before.ends_with(' ') && before.len() > indent_bytes(line) + start.len(),
                );
                edits.push(Edit {
                    line: index,
                    at: before.chars().count() - space,
                    delete: end.chars().count() + space,
                    insert: String::new(),
                });
            }
        }
    } else {
        let column = filled().map(|(_, line)| indent(line)).min().unwrap_or(0);
        for (index, line) in filled() {
            edits.push(Edit {
                line: index,
                at: column,
                delete: 0,
                insert: format!("{start} "),
            });
            if let Some(end) = end {
                edits.push(Edit {
                    line: index,
                    at: line.trim_end().chars().count(),
                    delete: 0,
                    insert: format!(" {end}"),
                });
            }
        }
    }
    edits
}

/// How many characters of whitespace `line` starts with.
fn indent(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// How many bytes of whitespace `line` starts with.
fn indent_bytes(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lines` with the edits of [`plan`] made.
    fn apply(lines: &[&str], syntax: &Syntax) -> Vec<String> {
        let mut edited: Vec<Vec<char>> = lines.iter().map(|line| line.chars().collect()).collect();
        for edit in plan(lines, syntax).iter().rev() {
            let line = &mut edited[edit.line];
            line.splice(edit.at..edit.at + edit.delete, edit.insert.chars());
        }
        edited.iter().map(|line| line.iter().collect()).collect()
    }

    fn slashes() -> Syntax {
        Syntax::Line("//".into())
    }

    fn css() -> Syntax {
        Syntax::Block("/*".into(), "*/".into())
    }

    #[test]
    fn comments_at_the_least_indent() {
        let lines = ["    if x {", "        y();", "", "    }"];
        assert_eq!(
            apply(&lines, &slashes()),
            ["    // if x {", "    //     y();", "", "    // }"]
        );
    }

    #[test]
    fn uncomments_what_it_commented() {
        let lines = ["    if x {", "        y();", "", "    }"];
        let commented = apply(&lines, &slashes());
        let commented: Vec<&str> = commented.iter().map(String::as_str).collect();
        assert_eq!(apply(&commented, &slashes()), lines);
    }

    #[test]
    fn uncomments_without_a_space() {
        assert_eq!(apply(&["  //x", "// y"], &slashes()), ["  x", "y"]);
    }

    #[test]
    fn comments_a_mix() {
        assert_eq!(apply(&["// a", "b"], &slashes()), ["// // a", "// b"]);
    }

    #[test]
    fn comments_with_blocks_and_back() {
        let lines = ["a { color: red; }", "  b {}"];
        let commented = apply(&lines, &css());
        assert_eq!(commented, ["/* a { color: red; } */", "/*   b {} */"]);
        let commented: Vec<&str> = commented.iter().map(String::as_str).collect();
        assert_eq!(apply(&commented, &css()), lines);
    }

    #[test]
    fn comments_overlapping_tokens() {
        assert_eq!(apply(&["/*/"], &css()), ["/* /*/ */"]);
    }

    #[test]
    fn leaves_blank_lines() {
        assert_eq!(plan(&["", "   "], &slashes()), Vec::new());
    }

    #[test]
    fn counts_characters() {
        assert_eq!(
            apply(&["\u{a0}é"], &Syntax::Line("#".into())),
            ["\u{a0}# é"]
        );
    }
}
