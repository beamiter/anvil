//! Index only the rendered edits, even when a comparison has been clipped.

use jterm_core::output_compare::OutputComparison;
use std::ops::Range;

// GTK addresses characters. The worker also needs byte ranges to copy the
// excerpts without walking the intervening (possibly very long) context.
struct Change {
    chars: Range<i32>,
    bytes: Range<usize>,
    runs: Range<usize>,
}

pub(super) struct Run {
    pub range: Range<i32>,
    pub added: bool,
}

#[derive(Default)]
pub(super) struct Changes {
    groups: Vec<Change>,
    // One flat array avoids a separate allocation for every F3 stop.
    runs: Vec<Run>,
    // Count bytes while indexing so the two clipboard buffers need only
    // one pass over the edits. A synthetic final LF is an upper bound.
    added_bytes: usize,
    removed_bytes: usize,
}

impl Changes {
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn excerpt(&self, index: usize) -> Range<i32> {
        self.groups[index].chars.clone()
    }

    pub fn highlights(&self, index: usize) -> &[Run] {
        &self.runs[self.groups[index].runs.clone()]
    }
}

pub(super) fn displayed_changes(report: &str) -> Changes {
    let mut changes = Changes::default();
    let (mut chars, mut bytes) = (0, 0);
    let mut body = false;
    for line in report.split_inclusive('\n') {
        let (start, byte_start) = (chars, bytes);
        chars += line.chars().count() as i32;
        bytes += line.len();
        if !body {
            // Skip the ---/+++ file labels and any capture/alignment notices.
            body = line.starts_with("@@ -");
            continue;
        }
        // Ignore context before consulting the previous change. Most
        // lines in a long comparison can be unchanged.
        let edit = match line.as_bytes() {
            [b'+', ..] => Some(true),
            [b'-', ..] => Some(false),
            [b'\\', b' ', ..] => None,
            _ => continue,
        };
        if let Some(added) = edit {
            if added {
                changes.added_bytes += line.len() - 1;
            } else {
                changes.removed_bytes += line.len() - 1;
            }
            match changes.runs.last_mut() {
                Some(run) if run.added == added && run.range.end == start => run.range.end = chars,
                _ => changes.runs.push(Run {
                    range: start..chars,
                    added,
                }),
            }
        }
        // A missing-newline annotation belongs in the excerpt but
        // receives no color and doesn't split a replacement in two.
        let end = changes.runs.len();
        if let Some(group) = changes.groups.last_mut().filter(|g| g.chars.end == start) {
            group.runs.end = end;
            group.chars.end = chars;
            group.bytes.end = bytes;
        } else if edit.is_some() {
            changes.groups.push(Change {
                chars: start..chars,
                bytes: byte_start..bytes,
                runs: end - 1..end,
            });
        }
    }
    changes
}

pub(super) fn all_changes(report: &OutputComparison, changes: &Changes) -> Option<String> {
    if changes.is_empty() {
        return None;
    }
    let mut text = if report.is_complete() {
        String::new()
    } else {
        format!("[Displayed changes only · {}]\n", report.summary())
    };
    let bytes = changes.groups.iter().map(|g| g.bytes.len()).sum::<usize>();
    text.reserve_exact(bytes + changes.len() - 1);
    // Even an edited blank line has a +/- marker, so a bare blank line
    // separates groups unambiguously.
    for (i, change) in changes.groups.iter().enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&report.text[change.bytes.clone()]);
    }
    Some(text)
}

/// Return additions and removals in display order, keeping escapes intact.
/// Allocate each side only on its first visible byte. Clipping can leave
/// just a marker, even when the report counts include more edits.
pub(super) fn side_changes(report: &OutputComparison, changes: &Changes) -> [Option<String>; 2] {
    let buffer = |side: &str, bytes| {
        let mut text = if report.is_complete() {
            String::new()
        } else {
            format!("[Displayed {side} only · {}]\n", report.summary())
        };
        text.reserve_exact(bytes);
        text
    };
    let (mut added, mut removed) = (None, None);
    for group in &changes.groups {
        let mut excerpt = &report.text[group.bytes.clone()];
        // A clipped edit borrows the LF at the start of the notice.
        if report.rendering_limited && report.text[group.bytes.end..].starts_with('[') {
            excerpt = excerpt.strip_suffix('\n').unwrap_or(excerpt);
        }
        while !excerpt.is_empty() {
            let (line, rest) = excerpt.split_once('\n').unwrap_or((excerpt, ""));
            // A missing-newline annotation belongs only to the preceding edit.
            let newline = line.len() != excerpt.len() && !rest.starts_with("\\ ");
            excerpt = rest;
            let (dest, side, bytes) = match line.as_bytes() {
                [b'+', ..] => (&mut added, "additions", changes.added_bytes),
                [b'-', ..] => (&mut removed, "removals", changes.removed_bytes),
                _ => continue,
            };
            let body = &line[1..];
            if !body.is_empty() || newline {
                let text = dest.get_or_insert_with(|| buffer(side, bytes));
                text.push_str(body);
                if newline {
                    text.push('\n');
                }
            }
        }
    }
    [added, removed]
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::output_compare::{compare, OutputSnapshot, MAX_INPUT_BYTES};

    fn snapshot(text: &str) -> OutputSnapshot<'_> {
        OutputSnapshot {
            text,
            truncated: false,
        }
    }

    #[test]
    fn sides_strip_one_marker_and_keep_rendered_escapes_across_groups() {
        let report = compare(
            snapshot("+++ shared\n--旧\n\n中间 🦀\n  old\tline\r\nbefore"),
            snapshot("+++ shared\n++新\n中间 🦀\n\\ No newline at end of compared text\n+after"),
        );
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 2);
        let [added, removed] = side_changes(&report, &changes);
        assert_eq!(removed.as_deref(), Some("--旧\n\n  old\\tline\\r\nbefore"));
        assert_eq!(
            added.as_deref(),
            Some("++新\n\\\\ No newline at end of compared text\n+after")
        );
    }

    #[test]
    fn absent_sides_are_distinct_from_blank_lines_and_unterminated_text() {
        for (before, after, removed, added) in [
            ("same", "same", None, None),
            ("", "\n\n", None, Some("\n\n")),
            ("\n", "", Some("\n"), None),
            ("a", "a\n", Some("a"), Some("a\n")),
            ("a\n", "a", Some("a\n"), Some("a")),
            ("🦀", "终", Some("🦀"), Some("终")),
        ] {
            let report = compare(snapshot(before), snapshot(after));
            let changes = displayed_changes(&report.text);
            let sides = side_changes(&report, &changes);
            assert_eq!(sides.each_ref().map(Option::as_deref), [added, removed]);
        }
    }

    #[test]
    fn sides_join_many_groups_without_context_or_extra_separators() {
        let before = "shared 🦀\n旧\n".repeat(511);
        let after = "shared 🦀\n新\n".repeat(511);
        let report = compare(snapshot(&before), snapshot(&after));
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 511);
        assert_eq!(
            side_changes(&report, &changes),
            [Some("新\n".repeat(511)), Some("旧\n".repeat(511))]
        );
    }

    #[test]
    fn sides_disclose_capture_and_alignment_limits_once() {
        let before = "old\n".repeat(1024);
        let after = "new\n".repeat(1024);
        let mut partial = snapshot(&before);
        partial.truncated = true;
        let report = compare(partial, snapshot(&after));
        assert!(report.alignment_limited);
        let changes = displayed_changes(&report.text);
        let sides = side_changes(&report, &changes);
        for (value, expected) in sides.into_iter().zip([after, before]) {
            let copy = value.unwrap();
            let (notice, body) = copy.split_once('\n').unwrap();
            assert!(
                notice.contains("partial captured output") && notice.contains("coarse alignment")
            );
            assert_eq!(body, expected);
        }
    }

    #[test]
    fn clipped_sides_exclude_the_notice_separator_and_unshown_edits() {
        let huge = "\x1b".repeat(MAX_INPUT_BYTES / 2);
        let report = compare(snapshot(""), snapshot(&huge));
        assert!(report.rendering_limited);
        let changes = displayed_changes(&report.text);
        let [added, removed] = side_changes(&report, &changes);
        let copy = added.unwrap();
        let (notice, body) = copy.split_once('\n').unwrap();
        assert!(notice.contains("display clipped"));
        assert!(body.starts_with("\\u{1b}") && !body.contains('\n'));
        assert!(removed.is_none());

        let before = format!("{huge}\nold\n");
        let after = format!("{huge}\nnew\n");
        let report = compare(snapshot(&before), snapshot(&after));
        assert!(report.rendering_limited && report.added_lines > 0 && report.removed_lines > 0);
        let changes = displayed_changes(&report.text);
        assert_eq!(side_changes(&report, &changes), [None, None]);
    }

    #[test]
    fn clipped_marker_cannot_invent_a_blank_line_or_a_notice_only_copy() {
        let mut report = compare(snapshot("old\n"), snapshot("new\n"));
        report.rendering_limited = true;
        for (marker, body) in [("+", None), ("+\n+", Some("\n")), ("+界", Some("界"))] {
            report.text = format!("@@ -1 +1 @@\n-old\n{marker}\n[Comparison display clipped]\n");
            let [added, removed] = side_changes(&report, &displayed_changes(&report.text));
            assert_eq!(
                added,
                body.map(|s| format!("[Displayed additions only · {}]\n{s}", report.summary()))
            );
            assert_eq!(
                removed,
                Some(format!(
                    "[Displayed removals only · {}]\nold\n",
                    report.summary()
                ))
            );
        }
    }

    #[test]
    fn dense_replacement_sizes_each_side_from_rendered_bytes() {
        let before = "a\n".repeat(4096);
        let after = "界\t\n".repeat(4096);
        let report = compare(snapshot(&before), snapshot(&after));
        let changes = displayed_changes(&report.text);
        let escaped = "界\\t\n".repeat(4096);
        assert_eq!(changes.added_bytes, escaped.len());
        assert_eq!(changes.removed_bytes, before.len());
        let [added, removed] = side_changes(&report, &changes);
        assert!(added.unwrap().ends_with(&escaped));
        assert!(removed.unwrap().ends_with(&before));
    }
}
