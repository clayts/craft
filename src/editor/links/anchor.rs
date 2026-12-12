//! Finding where a link's anchor is in a file: a Markdown heading, by the
//! name GitHub gives it, as `#getting-started` for "Getting Started", or an
//! element with that `id` or `name`, as in HTML.

use std::collections::HashMap;

/// The line, from 0, that `anchor` names in `text`: in Markdown, if
/// `markdown`, a heading's, the first being the first whose name it is, and
/// otherwise an element's with it as its `id` or `name`.
pub fn line_of(text: &str, anchor: &str, markdown: bool) -> Option<usize> {
    let anchor = anchor.to_lowercase();
    if markdown && let Some(line) = heading(text, &anchor) {
        return Some(line);
    }
    let quoted = [
        format!("id=\"{anchor}\""),
        format!("id='{anchor}'"),
        format!("name=\"{anchor}\""),
        format!("name='{anchor}'"),
    ];
    text.lines().position(|line| {
        let line = line.to_lowercase();
        quoted.iter().any(|quoted| line.contains(quoted.as_str()))
    })
}

/// The line of the Markdown heading in `text` that `anchor`, in lower case,
/// names, by its own `{#id}` or the name GitHub gives it: its text in lower
/// case, without punctuation, with hyphens for spaces, and `-1`, `-2` and so
/// on after it for the second, third and so on of the same name.
fn heading(text: &str, anchor: &str) -> Option<usize> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut fence: Option<&str> = None;
    let mut previous: Option<(usize, &str)> = None;
    let mut lines = text.lines().enumerate().peekable();
    // Front matter, between lines of `---`, has no headings.
    if lines
        .peek()
        .is_some_and(|(_, line)| line.trim_end() == "---")
    {
        lines.next();
        for (_, line) in lines.by_ref() {
            if matches!(line.trim_end(), "---" | "...") {
                break;
            }
        }
    }
    for (index, line) in lines {
        let indent = line.len() - line.trim_start_matches(' ').len();
        let trimmed = line.trim();
        if indent <= 3 {
            let marker = ["```", "~~~"]
                .into_iter()
                .find(|marker| trimmed.starts_with(marker));
            match (fence, marker) {
                (None, Some(marker)) => {
                    fence = Some(marker);
                    previous = None;
                    continue;
                }
                (Some(open), Some(marker)) if open == marker => {
                    fence = None;
                    continue;
                }
                _ => {}
            }
        }
        if fence.is_some() {
            continue;
        }
        let found = if indent <= 3
            && let Some(title) = atx(trimmed)
        {
            Some((index, title))
        } else if indent <= 3
            && !trimmed.is_empty()
            && (trimmed.chars().all(|c| c == '=') || trimmed.chars().all(|c| c == '-'))
        {
            // A setext heading's underline, under its text.
            previous.take()
        } else {
            None
        };
        if let Some((line, title)) = found {
            let (title, id) = own_id(title);
            if id.is_some_and(|id| id.to_lowercase() == anchor) {
                return Some(line);
            }
            let slug = slug(title);
            let count = seen.entry(slug.clone()).or_insert(0);
            let name = if *count == 0 {
                slug
            } else {
                format!("{slug}-{count}")
            };
            *count += 1;
            if name == anchor {
                return Some(line);
            }
            previous = None;
        } else {
            previous = (!trimmed.is_empty() && indent <= 3).then_some((index, trimmed));
        }
    }
    None
}

/// The text of an ATX heading, such as `## Usage ##`, without its `#`s.
fn atx(line: &str) -> Option<&str> {
    let level = line.len() - line.trim_start_matches('#').len();
    let rest = &line[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let rest = rest.trim();
    // Closing `#`s, after a space.
    let without = rest.trim_end_matches('#');
    Some(if without.is_empty() || without.ends_with([' ', '\t']) {
        without.trim_end()
    } else {
        rest
    })
}

/// A heading's text without the `{#id}` at its end, if any, and that id.
fn own_id(title: &str) -> (&str, Option<&str>) {
    if let Some(start) = title.rfind("{#")
        && title.ends_with('}')
    {
        let id = title[start + 2..title.len() - 1].split_whitespace().next();
        return (title[..start].trim_end(), id);
    }
    (title, None)
}

/// The name GitHub gives a heading of `title`.
fn slug(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|&c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::line_of;

    const TEXT: &str = "\
---
title: Not a heading
---
# Craft

## Getting Started ##

```sh
# Not a heading
```

Usage, in short
---------------

## Getting started
### Café & co.
## Custom {#own}
<a name=\"old-anchor\"></a>
";

    #[test]
    fn headings_are_found_by_their_names() {
        let line = |anchor| line_of(TEXT, anchor, true);
        assert_eq!(line("craft"), Some(3));
        assert_eq!(line("getting-started"), Some(5));
        assert_eq!(line("Getting-Started"), Some(5));
        assert_eq!(line("getting-started-1"), Some(14));
        assert_eq!(line("usage-in-short"), Some(11));
        assert_eq!(line("café--co"), Some(15));
        assert_eq!(line("own"), Some(16));
        assert_eq!(line("old-anchor"), Some(17));
        assert_eq!(line("not-a-heading"), None);
        assert_eq!(line("title-not-a-heading"), None);
    }

    #[test]
    fn elsewhere_only_ids_count() {
        assert_eq!(line_of(TEXT, "craft", false), None);
        assert_eq!(
            line_of("<h2 id=\"usage\">Usage</h2>", "usage", false),
            Some(0)
        );
    }
}
