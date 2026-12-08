//! Which lines of a text an edit changes: servers may replace the whole of a
//! file to change a few lines of it, as formatting does, which made as it is
//! would lose the cursor's, the view's, and every mark's place in it.

use std::ops::Range;

/// How many steps of the diff are taken at most, each a line inserted or
/// deleted, past which what is between the first and the last line changed
/// is taken as changed whole, as finding which lines are would take long.
const MAX_STEPS: usize = 1000;

/// The changes that make `old` into `new`, from first to last, each as the
/// characters of `old` it replaces, and what of `new` replaces them: whole
/// lines, as few as found, but for an end without a line break.
pub fn hunks<'a>(old: &str, new: &'a str) -> Vec<(Range<usize>, &'a str)> {
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (
        old.split_inclusive('\n').collect(),
        new.split_inclusive('\n').collect(),
    );
    let prefix = (old_lines.iter().zip(&new_lines))
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = (old_lines[prefix..].iter().rev())
        .zip(new_lines[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let middle_old = &old_lines[prefix..old_lines.len() - suffix];
    let middle_new = &new_lines[prefix..new_lines.len() - suffix];
    let changes = if middle_old.is_empty() && middle_new.is_empty() {
        Vec::new()
    } else {
        diff(middle_old, middle_new)
            .unwrap_or_else(|| vec![(0..middle_old.len(), 0..middle_new.len())])
    };
    // From lines to characters of `old` and bytes of `new`.
    let chars = offsets(&old_lines, |line| line.chars().count());
    let bytes = offsets(&new_lines, str::len);
    (changes.into_iter())
        .map(|(old_range, new_range)| {
            let from = chars[prefix + old_range.start]..chars[prefix + old_range.end];
            (
                from,
                &new[bytes[prefix + new_range.start]..bytes[prefix + new_range.end]],
            )
        })
        .collect()
}

/// Where each of `lines` starts, as `length` measures them, and where the
/// last ends.
fn offsets(lines: &[&str], length: impl Fn(&str) -> usize) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(lines.len() + 1);
    let mut at = 0;
    offsets.push(at);
    for line in lines {
        at += length(line);
        offsets.push(at);
    }
    offsets
}

/// The runs of lines of `old` to replace with those of `new` to make `new`, as
/// Myers's diff finds them, unless that takes more than [`MAX_STEPS`].
fn diff(old: &[&str], new: &[&str]) -> Option<Vec<(Range<usize>, Range<usize>)>> {
    let (old_len, new_len) = (old.len(), new.len());
    let offset = old_len + new_len + 1;
    // How far along `old` each diagonal, `at_old - at_new + offset`, has
    // reached.
    let mut reached = vec![0; 2 * offset + 1];
    // What of `reached` each step began with that it could read, the
    // diagonals beside those it could reach, from the first, to trace the
    // way back.
    let mut trace = Vec::new();
    for step in 0..=(old_len + new_len).min(MAX_STEPS) {
        let first = offset - step - 1;
        trace.push((first, reached[first..=offset + step + 1].to_vec()));
        for diagonal in (offset - step..=offset + step).step_by(2) {
            let down = diagonal == offset - step
                || (diagonal != offset + step && reached[diagonal - 1] < reached[diagonal + 1]);
            let mut at_old = if down {
                reached[diagonal + 1]
            } else {
                reached[diagonal - 1] + 1
            };
            let mut at_new = at_old + offset - diagonal;
            while at_old < old_len && at_new < new_len && old[at_old] == new[at_new] {
                at_old += 1;
                at_new += 1;
            }
            reached[diagonal] = at_old;
            if at_old >= old_len && at_new >= new_len {
                return Some(back(&trace, offset, (old_len, new_len)));
            }
        }
    }
    None
}

/// The way back from the end through `trace`, as runs of lines replaced,
/// from first to last.
fn back(
    trace: &[(usize, Vec<usize>)],
    offset: usize,
    (mut x, mut y): (usize, usize),
) -> Vec<(Range<usize>, Range<usize>)> {
    let mut runs: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for (step, (first, reached)) in trace.iter().enumerate().skip(1).rev() {
        let reached = |diagonal: usize| reached[diagonal - first];
        let diagonal = x + offset - y;
        let down = diagonal == offset - step
            || (diagonal != offset + step && reached(diagonal - 1) < reached(diagonal + 1));
        let before = if down { diagonal + 1 } else { diagonal - 1 };
        let before_x = reached(before);
        let before_y = before_x + offset - before;
        // A line of `new` inserted, going down, or else one of `old` deleted.
        let change = if down {
            (before_x..before_x, before_y..before_y + 1)
        } else {
            (before_x..before_x + 1, before_y..before_y)
        };
        match runs.last_mut() {
            Some((xs, ys)) if xs.start == change.0.end && ys.start == change.1.end => {
                xs.start = change.0.start;
                ys.start = change.1.start;
            }
            _ => runs.push(change),
        }
        (x, y) = (before_x, before_y);
    }
    runs.reverse();
    runs
}

#[cfg(test)]
mod tests {
    use super::hunks;

    /// `old` with `hunks` made.
    fn made(old: &str, new: &str) -> String {
        let mut text: Vec<char> = old.chars().collect();
        for (range, with) in hunks(old, new).into_iter().rev() {
            text.splice(range, with.chars());
        }
        text.into_iter().collect()
    }

    #[test]
    fn changes_only_the_lines_that_differ() {
        let old = "a\nb  \nc\nd\ne  \nf\n";
        let new = "a\nb\nc\nd\ne\nf\n";
        assert_eq!(hunks(old, new), [(2..6, "b\n"), (10..14, "e\n")]);
        assert_eq!(made(old, new), new);
    }

    #[test]
    fn inserts_and_deletes_lines() {
        let old = "a\nb\nc\n";
        let new = "x\na\nc\nd";
        assert_eq!(hunks(old, new), [(0..0, "x\n"), (2..4, ""), (6..6, "d")]);
        assert_eq!(made(old, new), new);
        assert_eq!(hunks(new, new), Vec::new());
        assert_eq!(hunks("", "a\n"), [(0..0, "a\n")]);
        assert_eq!(hunks("é\nb", "é\nc"), [(2..3, "c")]);
    }

    #[test]
    fn makes_any_change() {
        let texts = [
            "",
            "a",
            "a\n",
            "a\nb\n",
            "b\na\n",
            "a\na\nb",
            "c\nb\na\nb\n",
        ];
        for old in texts {
            for new in texts {
                assert_eq!(made(old, new), new, "{old:?} to {new:?}");
            }
        }
    }
}
