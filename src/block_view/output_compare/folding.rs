//! Fold long unchanged runs without losing a selection in the retained text.

use jterm_core::output_compare::MAX_RENDER_BYTES;
use relm4::gtk::{self, prelude::*};
use std::fmt::Write as _;

pub(super) struct FoldedContext {
    pub text: String,
    pub selections: SelectionMap,
}

// GTK offsets count characters, not UTF-8 bytes. One entry per continuous
// stretch of shared text keeps the map independent of the number of hidden lines.
struct Shared {
    full: i32,
    folded: i32,
    len: i32,
}

#[derive(Default)]
pub(super) struct SelectionMap(Vec<Shared>);

impl SelectionMap {
    fn translate(&self, caret: i32, anchor: i32, folding: bool) -> Option<(i32, i32)> {
        let lower = caret.min(anchor);
        let upper = caret.max(anchor);
        let source = |s: &Shared| if folding { s.full } else { s.folded };
        let index = self.0.partition_point(|s| source(s) + s.len <= lower);
        let span = self.0.get(index)?;
        let start = source(span);
        // Never select a fold marker in place of real text, or expand a
        // selection over previously hidden output when switching back.
        if lower < start || upper > start + span.len {
            return None;
        }
        let delta = if folding { span.folded } else { span.full } - start;
        Some((caret + delta, anchor + delta))
    }

    // An entire edit, including missing-newline notices, is always in
    // one shared span. All its highlight runs have the same displacement.
    pub fn edit_shift(&self, range: &std::ops::Range<i32>) -> i32 {
        let (start, _) = self
            .translate(range.start, range.end, true)
            .expect("only unchanged lines can be folded");
        start - range.start
    }

    pub fn switch(&self, view: &gtk::TextView, target: &gtk::TextBuffer, folding: bool) {
        let buffer = view.buffer();
        let selected = buffer.selection_bounds().and_then(|(start, end)| {
            let (start, end) = (start.offset(), end.offset());
            if buffer.cursor_position() == start {
                self.translate(start, end, folding)
            } else {
                self.translate(end, start, folding)
            }
        });
        // The buffers are reused. Never revive an old selection or displace
        // someone else's PRIMARY when there is no selection to carry over.
        if target.has_selection() {
            target.place_cursor(&target.start_iter());
        }
        let Some((caret, anchor)) = selected else {
            view.set_buffer(Some(target));
            return;
        };
        // Register the new buffer before the view unregisters the old
        // one. Clearing and immediately reclaiming X11 PRIMARY can send
        // a late SelectionClear that collapses the new selection.
        let primary = view.primary_clipboard();
        target.add_selection_clipboard(&primary);
        target.select_range(
            &target.iter_at_offset(caret),
            &target.iter_at_offset(anchor),
        );
        view.set_buffer(Some(target));
        target.remove_selection_clipboard(&primary);
    }
}

// Only a space-prefixed line in the escaped report is unchanged output.
// Keep both ends of each run, including the line a trailing annotation
// belongs to. Capture, alignment and clipping notices always stay visible.
pub(super) fn fold_context(report: &str) -> Option<FoldedContext> {
    const EDGE: usize = 3;
    const MARKER_SUFFIX: &str = " unchanged lines folded]\n";
    let mut folded = String::new();
    let mut selections = SelectionMap::default();
    let (mut full_pos, mut folded_pos) = (0, 0);
    // Keep the start of the hidden section and just the last EDGE line
    // offsets. A long run of blank lines can dwarf the report in a Vec.
    let mut hidden_start = 0;
    let mut tail = [0; EDGE];
    let mut run_len = 0;
    let mut copied = 0;
    // Only line starts matter. The sentinel flushes a final run even
    // when the last line has no newline.
    let bytes = report.as_bytes();
    let starts = std::iter::once(0).chain(memchr::memchr_iter(b'\n', bytes).map(|i| i + 1));
    for offset in starts.chain([bytes.len()]) {
        if bytes.get(offset) == Some(&b' ') {
            if run_len == EDGE {
                hidden_start = offset;
            }
            tail[run_len % EDGE] = offset;
            run_len += 1;
            continue;
        }
        if run_len >= 2 * EDGE + 2 {
            let hidden = run_len - 2 * EDGE;
            let start = hidden_start;
            // The next slot to overwrite is the oldest preserved tail line.
            let end = tail[run_len % EDGE];
            // Short blank lines can take fewer bytes than the marker.
            // Check the exact ASCII size without allocating a temporary.
            let digits = hidden.ilog10() as usize + 1;
            let marker_len = 1 + digits + MARKER_SUFFIX.len();
            let prefix_len = folded.len() + (start - copied);
            if prefix_len + marker_len + (report.len() - end) <= MAX_RENDER_BYTES {
                let shared = &report[copied..start];
                let len = shared.chars().count() as i32;
                selections.0.push(Shared {
                    full: full_pos,
                    folded: folded_pos,
                    len,
                });
                full_pos += len + report[start..end].chars().count() as i32;
                folded_pos += len + marker_len as i32;
                // The three trailing lines will also be retained. Reserve
                // them now so appending a marker cannot double a large prefix.
                folded.reserve(shared.len() + marker_len + (offset - end));
                folded.push_str(shared);
                write!(folded, "[{hidden}{MARKER_SUFFIX}").unwrap();
                copied = end;
            }
        }
        run_len = 0;
    }
    if copied == 0 {
        return None;
    }
    let tail = &report[copied..];
    selections.0.push(Shared {
        full: full_pos,
        folded: folded_pos,
        len: tail.chars().count() as i32,
    });
    folded.reserve_exact(tail.len());
    folded.push_str(tail);
    Some(FoldedContext {
        text: folded,
        selections,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifting_edits_matches_reindexing_the_folded_report() {
        use super::super::displayed_changes;

        // Exercise shifts in both directions, adjacent runs, multi-byte
        // text and an unterminated last line.
        let short = " \n".repeat(8);
        let long = " 共同の行 🦀\n".repeat(80);
        let text = format!("@@ -1 +1 @@\n-old\n+新\n{short}+more\n{long}-end\n\\ No newline\n+末");
        let folded = fold_context(&text).unwrap();
        let full = displayed_changes(&text);
        let reference = displayed_changes(&folded.text);
        assert_eq!(full.len(), 3);
        assert_eq!(full.len(), reference.len());
        for index in 0..full.len() {
            let group = full.excerpt(index);
            let shift = folded.selections.edit_shift(&group);
            assert_eq!(
                group.start + shift..group.end + shift,
                reference.excerpt(index)
            );
            let runs = full.highlights(index);
            let expected = reference.highlights(index);
            assert_eq!(runs.len(), expected.len());
            for (run, other) in runs.iter().zip(expected) {
                assert_eq!(run.range.start + shift..run.range.end + shift, other.range);
                assert_eq!(run.added, other.added);
            }
        }
    }

    #[test]
    fn marker_width_and_final_unterminated_line_fit_the_exact_budget() {
        for hidden in [9, 10] {
            let marker = format!("[{hidden} unchanged lines folded]\n");
            let head = " \n".repeat(3);
            let tail = " \n \n 末🦀";
            let padding = MAX_RENDER_BYTES - head.len() - marker.len() - tail.len() - 2;
            let prefix = format!("+{}\n{head}", "x".repeat(padding));
            let full = format!("{prefix}{}{tail}", " \n".repeat(hidden));
            let folded = fold_context(&full).unwrap();
            assert_eq!(folded.text, format!("{prefix}{marker}{tail}"));
            assert_eq!(folded.text.len(), MAX_RENDER_BYTES);
            let start = prefix.len() as i32;
            let before = start + (hidden * 2) as i32;
            let after = start + marker.len() as i32;
            assert_eq!(
                folded.selections.translate(before, before + 1, true),
                Some((after, after + 1))
            );
            assert!(fold_context(&format!("+{full}")).is_none());
        }
    }

    #[test]
    fn retained_selections_round_trip_with_direction_and_unicode_offsets() {
        let context = " 甲\n 乙\n 丙\n 删除🦀\n γ\n 末\n 尾\n 🦀\n";
        let full = format!("head\n{context}-old\n+新\n{context}-旧\n+new\n");
        let folded = fold_context(&full).unwrap();
        let full: Vec<_> = full.chars().collect();
        let short: Vec<_> = folded.text.chars().collect();
        let map = &folded.selections;
        assert_eq!(map.0.len(), 3);
        for span in &map.0 {
            // Include the newline immediately before a hidden run, and
            // the first character immediately after it.
            for start in 0..span.len {
                for end in start + 1..=span.len {
                    let (a, b) = (span.full + start, span.full + end);
                    let (c, d) = (span.folded + start, span.folded + end);
                    assert_eq!(
                        &full[a as usize..b as usize],
                        &short[c as usize..d as usize]
                    );
                    for (from, to) in [((a, b), (c, d)), ((b, a), (d, c))] {
                        assert_eq!(map.translate(from.0, from.1, true), Some(to));
                        assert_eq!(map.translate(to.0, to.1, false), Some(from));
                    }
                }
            }
        }
    }

    #[test]
    fn markers_and_hidden_text_cannot_become_part_of_a_selection() {
        let full = format!("-old\n{}+new\n", " unchanged\n".repeat(9));
        let folded = fold_context(&full).unwrap();
        let map = &folded.selections;
        for (text, hidden, folding) in [
            (full.as_str(), " unchanged\n".repeat(3), true),
            (
                folded.text.as_str(),
                "[3 unchanged lines folded]\n".to_string(),
                false,
            ),
        ] {
            let start = "-old\n".len() + 3 * " unchanged\n".len();
            let end = start + hidden.len();
            assert_eq!(&text[start..end], hidden);
            let (a, b) = (start as i32, end as i32);
            for (l, r) in [
                (a - 1, a + 1),
                (a, b),
                (a + 1, b - 1),
                (b - 1, b + 1),
                (0, b + 1),
            ] {
                assert_eq!(map.translate(l, r, folding), None);
                assert_eq!(map.translate(r, l, folding), None);
            }
        }
    }
}
