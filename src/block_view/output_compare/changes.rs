//! Index only the rendered edits, even when a comparison has been clipped.

use jterm_core::output_compare::OutputComparison;
use std::borrow::Cow;
use std::ops::Range;

// GTK addresses characters. The worker also needs byte ranges to copy the
// excerpts without walking the intervening (possibly very long) context.
// The renderer caps the entire report at 512 KiB. Even if every byte
// started a highlight, both offsets and run indices would fit in u32.
const _: () = assert!(jterm_core::output_compare::MAX_RENDER_BYTES <= i32::MAX as usize);

struct Change {
    chars: Range<i32>,
    bytes: Range<u32>,
    // The next group (or the end of the flat array) gives the upper bound.
    first_run: u32,
}

impl Change {
    fn byte_range(&self) -> Range<usize> {
        self.bytes.start as usize..self.bytes.end as usize
    }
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
        let start = self.groups[index].first_run as usize;
        let end = self
            .groups
            .get(index + 1)
            .map_or(self.runs.len(), |g| g.first_run as usize);
        &self.runs[start..end]
    }
}

fn char_len(text: &str) -> i32 {
    // Avoid a second scan of a long ASCII prefix when a later character
    // needs multiple bytes. Only skip whole ASCII blocks, so the remaining
    // slice always starts on a UTF-8 boundary.
    const BLOCK: usize = 64;
    // The direct ASCII check is also cheap for short edits and labels.
    if text.len() < 32 && text.is_ascii() {
        return text.len() as i32;
    }
    let mut prefix = 0;
    let (blocks, _) = text.as_bytes().as_chunks::<BLOCK>();
    for chunk in blocks {
        if !chunk.is_ascii() {
            break;
        }
        prefix += BLOCK;
    }
    (prefix + text[prefix..].chars().count()) as i32
}

// Keep the multi-line scan out of the single-edit and context path.
// Return the number of unconsumed bytes and the count of extra markers.
#[inline(never)]
fn rest_of_run(prefix: u8, mut tail: &[u8]) -> (usize, usize) {
    let mut lines = 0;
    while let Some(body) = tail.strip_prefix(&[prefix]) {
        lines += 1;
        // Consume pairs of blank or single-byte lines together. For the
        // latter, both bodies must be non-LF so no marker gets swallowed.
        tail = match body {
            [b'\n', p, b'\n', rest @ ..] if *p == prefix => {
                lines += 1;
                rest
            }
            [b'\n', rest @ ..] => rest,
            [_, b'\n', p, b, b'\n', rest @ ..] if *p == prefix && *b != b'\n' => {
                lines += 1;
                rest
            }
            [_, b'\n', rest @ ..]
            | [_, _, b'\n', rest @ ..]
            | [_, _, _, b'\n', rest @ ..]
            | [_, _, _, _, b'\n', rest @ ..] => rest,
            _ => memchr::memchr(b'\n', body).map_or(&[][..], |i| &body[i + 1..]),
        };
    }
    (tail.len(), lines)
}

pub(super) fn displayed_changes(report: &str) -> Changes {
    debug_assert!(i32::try_from(report.len()).is_ok());
    let mut changes = Changes::default();
    let bytes = report.as_bytes();
    let mut starts = memchr::memchr_iter(b'\n', bytes).map(|i| i + 1);
    // Skip the ---/+++ file labels and any capture/alignment notices.
    if !bytes.starts_with(b"@@ -") && !starts.any(|i| bytes[i..].starts_with(b"@@ -")) {
        return changes;
    }
    let (mut chars, mut counted) = (0, 0);
    let mut end = starts.next().unwrap_or(bytes.len());
    // Empty lines and one-byte edits are common in dense reports.
    // Avoid a separate memchr call for each of these tiny rows.
    let next_start = |start: usize| match &bytes[start..] {
        [b'\n', ..] => start + 1,
        [_, b'\n', ..] => start + 2,
        [_, _, b'\n', ..] => start + 3,
        line => memchr::memchr(b'\n', line).map_or(bytes.len(), |i| start + i + 1),
    };
    while let Some(&prefix) = bytes.get(end) {
        let start = end;
        end = next_start(end);
        let edit = match prefix {
            b'+' => Some(true),
            b'-' => Some(false),
            b'\\' if bytes.get(start + 1) == Some(&b' ') => None,
            b' ' if bytes.get(end) == Some(&b' ') => {
                // Skip runs of context in bulk. Only markers at the
                // start of a line can introduce an edit or a note.
                let Some(offset) = memchr::memchr3(b'+', b'-', b'\\', &bytes[end..]) else {
                    break;
                };
                let marker = end + offset;
                end = if bytes[marker - 1] == b'\n' {
                    marker
                } else {
                    // Paths and flags can contain a marker on every row.
                    // Fall back to scanning line starts for this context run.
                    memchr::memchr_iter(b'\n', &bytes[marker..])
                        .map(|i| marker + i + 1)
                        .find(|&i| bytes.get(i) != Some(&b' '))
                        .unwrap_or(bytes.len())
                };
                continue;
            }
            _ => continue,
        };
        // One highlight per consecutive run of the same marker. Each
        // line contributes one prefix byte to skip in the side copies.
        // Scan short runs in place to avoid a bulk scanner call for
        // each side of small alternating edits.
        let mut lines = 1;
        while edit.is_some() && bytes.get(end) == Some(&prefix) {
            if lines == 3 {
                let (remaining, more) = rest_of_run(prefix, &bytes[end..]);
                end = bytes.len() - remaining;
                lines += more;
                break;
            }
            lines += 1;
            end = next_start(end);
        }
        // GTK counts characters. Scan intervening context as a single
        // slice, and never count a trailing stretch with no more edits.
        if counted < start {
            chars += char_len(&report[counted..start]);
        }
        let char_start = chars;
        chars += char_len(&report[start..end]);
        counted = end;
        if let Some(added) = edit {
            if added {
                changes.added_bytes += end - start - lines;
            } else {
                changes.removed_bytes += end - start - lines;
            }
            changes.runs.push(Run {
                range: char_start..chars,
                added,
            });
        }
        // A missing-newline annotation extends an adjacent excerpt
        // without adding a highlight or creating a new F3 stop.
        if let Some(group) = changes
            .groups
            .last_mut()
            .filter(|g| g.bytes.end as usize == start)
        {
            group.chars.end = chars;
            group.bytes.end = end as u32;
        } else if edit.is_some() {
            changes.groups.push(Change {
                chars: char_start..chars,
                bytes: start as u32..end as u32,
                first_run: (changes.runs.len() - 1) as u32,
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
        text.push_str(&report.text[change.byte_range()]);
    }
    Some(text)
}

// The whole side and its individual F3 stops share one UTF-8 payload.
// Only boundaries between stops need storage. At most MAX_RENDER_BYTES
// plus a short limit notice are addressable, so byte offsets fit in u32.
pub(super) struct SideCopy {
    pub all: String,
    notice_len: usize,
    ends: Vec<u32>,
}

impl SideCopy {
    fn range(&self, index: usize) -> Range<usize> {
        let start = if index == 0 {
            self.notice_len
        } else {
            self.ends[index - 1] as usize
        };
        let end = self.ends.get(index).map_or(self.all.len(), |&n| n as usize);
        start..end
    }

    pub fn has_change(&self, index: usize) -> bool {
        !self.range(index).is_empty()
    }

    pub fn change(&self, index: usize) -> Option<Cow<'_, str>> {
        let range = self.range(index);
        if range.is_empty() {
            return None;
        }
        if self.notice_len == 0 {
            return Some(Cow::Borrowed(&self.all[range]));
        }
        // Every excerpt from a partial comparison must retain its notice.
        if range.start == self.notice_len {
            return Some(Cow::Borrowed(&self.all[..range.end]));
        }
        let mut text = String::with_capacity(self.notice_len + range.len());
        text.push_str(&self.all[..self.notice_len]);
        text.push_str(&self.all[range]);
        Some(Cow::Owned(text))
    }
}

/// Return additions and removals in display order, keeping escapes intact.
/// Allocate each side only on its first visible byte. Clipping can leave
/// just a marker, even when the report counts include more edits.
pub(super) fn side_copies(report: &OutputComparison, changes: &Changes) -> [Option<SideCopy>; 2] {
    let buffer = |side: &str, bytes, index| {
        let mut text = if report.is_complete() {
            String::new()
        } else {
            format!("[Displayed {side} only · {}]\n", report.summary())
        };
        text.reserve_exact(bytes);
        let notice_len = text.len();
        let mut ends = Vec::with_capacity(changes.len() - 1);
        // Earlier stops carried no lines on this side.
        ends.resize(index, notice_len as u32);
        SideCopy {
            all: text,
            notice_len,
            ends,
        }
    };
    let (mut added, mut removed) = (None, None);
    for (index, group) in changes.groups.iter().enumerate() {
        let range = group.byte_range();
        let mut excerpt = &report.text[range.clone()];
        // A clipped edit borrows the LF at the start of the notice.
        if report.rendering_limited && report.text[range.end..].starts_with('[') {
            excerpt = excerpt.strip_suffix('\n').unwrap_or(excerpt);
        }
        while !excerpt.is_empty() {
            // Tiny groups often contain a single short line. Avoid search
            // dispatch there, and use the vectorized scan for longer text.
            let end = if excerpt.len() <= 32 {
                excerpt.as_bytes().iter().position(|b| *b == b'\n')
            } else {
                memchr::memchr(b'\n', excerpt.as_bytes())
            }
            .map_or(excerpt.len(), |i| i + 1);
            let (line, rest) = excerpt.split_at(end);
            excerpt = rest;
            let (dest, side, bytes) = match line.as_bytes() {
                [b'+', ..] => (&mut added, "additions", changes.added_bytes),
                [b'-', ..] => (&mut removed, "removals", changes.removed_bytes),
                _ => continue,
            };
            // A following missing-newline annotation means the preceding
            // LF is only a display separator, not part of the copied side.
            let body = &line[1..];
            let body = if rest.starts_with("\\ ") {
                body.strip_suffix('\n').unwrap_or(body)
            } else {
                body
            };
            if !body.is_empty() {
                let text = &mut dest.get_or_insert_with(|| buffer(side, bytes, index)).all;
                text.push_str(body);
            }
        }
        if index + 1 < changes.len() {
            for side in [&mut added, &mut removed].into_iter().flatten() {
                side.ends.push(side.all.len() as u32);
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

    fn side_changes(report: &OutputComparison, changes: &Changes) -> [Option<String>; 2] {
        side_copies(report, changes).map(|side| side.map(|copy| copy.all))
    }

    #[test]
    fn indexed_runs_preserve_annotations_and_unicode_boundaries() {
        let prefix = "--- 旧\n+++ 新\n@@ -1 +1 @@\n 共通🦀\n";
        let removed = "-old\n-界\n";
        let added = "+new\n+🦀\n";
        let annotation = "\\ No newline at end of compared text\n";
        let group = format!("{removed}{annotation}{added}{annotation}");
        let context = " unchanged\n".repeat(256);
        let tail = "+末";
        let report = format!("{prefix}{group}{context}{tail}");
        let changes = displayed_changes(&report);
        assert_eq!(changes.len(), 2);
        let excerpt = |range: Range<i32>| {
            report
                .chars()
                .skip(range.start as usize)
                .take(range.len())
                .collect::<String>()
        };
        assert_eq!(excerpt(changes.excerpt(0)), group);
        assert_eq!(excerpt(changes.excerpt(1)), tail);
        let highlights = |index| {
            changes
                .highlights(index)
                .iter()
                .map(|run| (run.added, excerpt(run.range.clone())))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            highlights(0),
            [(false, removed.to_owned()), (true, added.to_owned())]
        );
        assert_eq!(highlights(1), [(true, tail.to_owned())]);
        assert_eq!(changes.added_bytes, "new\n🦀\n末".len());
        assert_eq!(changes.removed_bytes, "old\n界\n".len());
    }

    #[test]
    fn character_offsets_survive_multibyte_text_at_ascii_block_edges() {
        for width in 0..=192 {
            let ascii = "x".repeat(width);
            for symbol in ['é', '界', '🦀'] {
                let context = format!("@@ -1 +1 @@\n {ascii}{symbol}{ascii}\n");
                let edit = format!("+{ascii}{symbol}{ascii}\n");
                let start = context.chars().count() as i32;
                let end = start + edit.chars().count() as i32;
                let report = format!("{context}{edit}-末");
                let changes = displayed_changes(&report);
                let runs = changes.highlights(0);
                assert_eq!(runs[0].range, start..end);
                assert_eq!(runs[1].range, end..end + 2);
                assert_eq!(changes.excerpt(0), start..end + 2);
            }
        }
    }

    #[test]
    fn context_markers_never_become_edits_or_shift_unicode_copies() {
        let mut report = compare(snapshot("old"), snapshot("new"));
        let head = "@@ -1 +1 @@\n-a\n+b\n";
        let context = " \n \n 界+++\n \n \n -minus\n \n \n 🦀\\ note\n \n \n";
        let last = "-\n+末";
        report.text = format!("{head}{context}{last}");
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 2);
        let start = (head.chars().count() + context.chars().count()) as i32;
        assert_eq!(
            changes.excerpt(1),
            start..start + last.chars().count() as i32
        );
        assert_eq!(&report.text[changes.groups[1].byte_range()], last);
        assert_eq!(
            side_changes(&report, &changes),
            [Some("b\n末".into()), Some("a\n\n".into())]
        );
    }

    #[test]
    fn offsets_and_clipboard_sides_stay_aligned_past_64k() {
        let mut report = compare(snapshot("before\n"), snapshot("after\n"));
        let header = "@@ -1 +1 @@\n";
        let context = format!(" {}🌏\n", "x".repeat(70_000));
        let alternating = "-old\n+new\n".repeat(1024);
        let last = "-旧\n+新🦀";
        let prefix = format!("{header}{context}{alternating} 未变\n");
        report.text = format!("{prefix}{last}");
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes.highlights(0).len(), 2048);
        assert_eq!(changes.highlights(1).len(), 2);
        let start = prefix.chars().count() as i32;
        assert_eq!(
            changes.excerpt(1),
            start..start + last.chars().count() as i32
        );
        assert_eq!(&report.text[changes.groups[1].byte_range()], last);
        let [added, removed] = side_copies(&report, &changes);
        let added = added.unwrap();
        let removed = removed.unwrap();
        assert_eq!(
            added.change(0).as_deref(),
            Some("new\n".repeat(1024).as_str())
        );
        assert_eq!(
            removed.change(0).as_deref(),
            Some("old\n".repeat(1024).as_str())
        );
        assert_eq!(added.change(1).as_deref(), Some("新🦀"));
        assert_eq!(removed.change(1).as_deref(), Some("旧\n"));
    }

    #[test]
    fn current_side_tracks_missing_groups_unicode_and_blank_lines() {
        let report = compare(
            snapshot("same\nold\nmid\n--gone\nend\n"),
            snapshot("\nsame\nmid\n++界🦀\nend\nlast"),
        );
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 4);
        let [added, removed] = side_copies(&report, &changes);
        for (side, expected) in [
            (
                added.unwrap(),
                [Some("\n"), None, Some("++界🦀\n"), Some("last")],
            ),
            (
                removed.unwrap(),
                [None, Some("old\n"), Some("--gone\n"), None],
            ),
        ] {
            assert_eq!(side.ends.len(), 3);
            for (i, text) in expected.into_iter().enumerate() {
                assert_eq!(side.has_change(i), text.is_some());
                assert_eq!(side.change(i).as_deref(), text);
            }
            assert_eq!(side.all, expected.into_iter().flatten().collect::<String>());
        }
    }

    #[test]
    fn current_side_keeps_one_limit_notice_without_inventing_a_clipped_line() {
        let mut report = compare(snapshot("old\n"), snapshot("new\n"));
        report.rendering_limited = true;
        report.text =
            "@@ -1 +1 @@\n-old\n+one\n shared\n+two\n more\n+\n[Comparison display clipped]\n"
                .into();
        let [added, removed] = side_copies(&report, &displayed_changes(&report.text));
        let added = added.unwrap();
        for (i, body) in ["one\n", "two\n"].into_iter().enumerate() {
            let expected = format!("[Displayed additions only · {}]\n{body}", report.summary());
            assert_eq!(added.change(i).unwrap(), expected);
        }
        assert!(!added.has_change(2));
        assert!(added.change(2).is_none());
        assert!(removed.unwrap().change(1).is_none());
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
        let mut report = compare(partial, snapshot(&after));
        // Repeated rows now fit the core's exact alignment budget. Also
        // exercise the disclosure path with an explicitly limited report.
        assert!(!report.alignment_limited);
        for coarse in [false, true] {
            report.alignment_limited = coarse;
            let changes = displayed_changes(&report.text);
            let sides = side_changes(&report, &changes);
            for (value, expected) in sides.into_iter().zip([&after, &before]) {
                let copy = value.unwrap();
                let (notice, body) = copy.split_once('\n').unwrap();
                assert!(
                    notice.contains("partial captured output")
                        && notice.contains("coarse alignment") == coarse
                );
                assert_eq!(body, expected);
            }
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

    #[test]
    fn dense_short_rows_preserve_blank_lines_markers_and_partial_tails() {
        let mut report = compare(snapshot("old\n"), snapshot("new\n"));
        let rows = ["", "-", "+", "--", "π", "界", "🦀", "short", "longer text"];
        for left in rows {
            for right in rows {
                let head = "@@ -1,3 +1,3 @@\n";
                let removed = format!("-old\n-{left}\n-{right}\n");
                let added = format!("+new\n+{right}\n+{left}");
                report.text = format!("{head}{removed}{added}");
                let changes = displayed_changes(&report.text);
                let start = head.len() as i32;
                let split = start + removed.chars().count() as i32;
                let end = split + added.chars().count() as i32;
                assert_eq!(changes.len(), 1);
                let runs = changes.highlights(0);
                assert_eq!(runs.len(), 2);
                assert_eq!(runs[0].range, start..split);
                assert_eq!(runs[1].range, split..end);
                let before = format!("old\n{left}\n{right}\n");
                let after = format!("new\n{right}\n{left}");
                assert_eq!(changes.removed_bytes, before.len());
                assert_eq!(changes.added_bytes, after.len());
                assert_eq!(side_changes(&report, &changes), [Some(after), Some(before)]);
            }
        }
    }

    #[test]
    fn short_and_batched_runs_share_one_highlight_per_side() {
        let mut report = compare(snapshot("old\n"), snapshot("new\n"));
        let header = "@@ -1 +1 @@\n";
        for count in 1..=10 {
            let removed = "-x\n".repeat(count);
            let added = "+界\n".repeat(count);
            let added = added.trim_end_matches('\n');
            report.text = format!("{header}{removed}{added}");
            let changes = displayed_changes(&report.text);
            let runs = changes.highlights(0);
            let start = header.len() as i32;
            let split = start + removed.len() as i32;
            let end = split + added.chars().count() as i32;
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0].range, start..split);
            assert_eq!(runs[1].range, split..end);
            assert_eq!(changes.excerpt(0), start..end);
            let before = "x\n".repeat(count);
            let after = "界\n".repeat(count).trim_end().to_owned();
            assert_eq!(changes.removed_bytes, before.len());
            assert_eq!(changes.added_bytes, after.len());
            assert_eq!(side_changes(&report, &changes), [Some(after), Some(before)]);
        }
    }
}
