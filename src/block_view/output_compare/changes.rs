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
