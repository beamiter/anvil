//! Highlight byte ranges from completed-document Find and cross-block jumps.
use gtk::{glib, prelude::*};
use relm4::gtk;
use std::{
    cell::Cell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

const TAG: &str = "block-document-find";
const SLICE: Duration = Duration::from_millis(4);
const MAX_PER_SLICE: usize = 256;

// Both scanners emit disjoint ranges in order. Visit each UTF-8 prefix
// once, preserving the byte-to-character mapping across lines and CRLF.
fn character_ranges(text: &str, ranges: Vec<Range<usize>>) -> Vec<Range<i32>> {
    let (mut byte, mut character) = (0, 0);
    ranges
        .into_iter()
        .filter_map(|range| {
            let start = character + text.get(byte..range.start)?.chars().count() as i32;
            let end = start + text.get(range.clone())?.chars().count() as i32;
            (byte, character) = (range.end, end);
            (end > start).then_some(start..end)
        })
        .collect()
}

// Removing thousands of tag boundaries from one long line in a single GTK
// operation repeatedly walks the same fragments. Clear from the front in
// small groups, skipping unmarked text and keeping long solid spans whole.
fn remove(buffer: &gtk::TextBuffer, tag: &gtk::TextTag) {
    let mut cursor = buffer.start_iter();
    while !cursor.is_end() && (cursor.has_tag(tag) || cursor.forward_to_tag_toggle(Some(tag))) {
        let start = cursor;
        cursor.forward_to_tag_toggle(Some(tag));
        cursor.forward_chars(256);
        buffer.remove_tag(tag, &start, &cursor);
    }
    // Retire the identity checked by any pending slices.
    buffer.tag_table().remove(tag);
}

pub(super) fn clear(view: &gtk::TextView) {
    let buffer = view.buffer();
    if let Some(tag) = buffer.tag_table().lookup(TAG) {
        remove(&buffer, &tag);
    }
}

/// Keep the same scalar offsets used for painting available to F3 and
/// Shift+F3. The pane-wide match cap bounds the index, and it owns neither
/// the text nor a strong reference to the buffer.
pub(super) struct DocumentMatches {
    ranges: Box<[Range<i32>]>,
    buffer: glib::WeakRef<gtk::TextBuffer>,
    changed: Rc<Cell<bool>>,
    handler: Option<glib::SignalHandlerId>,
}

impl Drop for DocumentMatches {
    fn drop(&mut self) {
        if let (Some(buffer), Some(id)) = (self.buffer.upgrade(), self.handler.take()) {
            buffer.disconnect(id);
        }
    }
}

impl DocumentMatches {
    fn current(&self, buffer: &gtk::TextBuffer) -> bool {
        !self.changed.get() && self.buffer.upgrade().as_ref() == Some(buffer)
    }

    pub(super) fn select(&self, view: &gtk::TextView, occurrence: usize) -> bool {
        let Some(range) = self.ranges.get(occurrence) else {
            return false;
        };
        let buffer = view.buffer();
        if !self.current(&buffer) {
            return false;
        }

        // Match jterm_gtk_view::select_finished_text_bytes without copying
        // the document and counting its entire UTF-8 prefix on every step.
        // In particular, a Find selection must not take over X11 PRIMARY.
        let primary = view.is_realized().then(|| view.primary_clipboard());
        if let Some(clipboard) = &primary {
            buffer.remove_selection_clipboard(clipboard);
        }
        buffer.select_range(
            &buffer.iter_at_offset(range.end),
            &buffer.iter_at_offset(range.start),
        );
        if let Some(clipboard) = &primary {
            buffer.add_selection_clipboard(clipboard);
        }
        // Selection signals can replace or edit the document synchronously.
        if !self.current(&view.buffer()) {
            return false;
        }
        if view.vadjustment().is_some_and(|adjustment| {
            adjustment.upper() - adjustment.lower() > adjustment.page_size()
        }) {
            view.scroll_to_iter(
                &mut buffer.iter_at_offset(range.start),
                0.05,
                false,
                0.0,
                0.0,
            );
        }
        true
    }
}

// Coalesce only the work sent to GTK. Adjacent matches can have different
// widths and must retain their original ordinal and selection boundaries.
fn paint_ranges(ranges: &[Range<i32>]) -> Vec<Range<i32>> {
    let mut spans: Vec<Range<i32>> = Vec::new();
    for range in ranges {
        if let Some(last) = spans.last_mut().filter(|last| last.end == range.start) {
            last.end = range.end;
        } else {
            spans.push(range.clone());
        }
    }
    spans
}

pub(super) fn paint(view: &gtk::TextView, ranges: Vec<Range<usize>>) {
    paint_indexed(view, ranges, None);
}

pub(super) fn paint_indexed(
    view: &gtk::TextView,
    ranges: Vec<Range<usize>>,
    snapshot: Option<&str>,
) -> Option<Rc<DocumentMatches>> {
    clear(view);
    let buffer = view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    // GTK callbacks can run between scan and paint, including when clearing
    // the preceding selection. Never index offsets against a different text.
    if snapshot.is_some_and(|scanned| scanned != text.as_str()) {
        return None;
    }
    // Incremental Find rejects zero-width patterns before scanning. Never
    // shift its ordinals by dropping a malformed range. Cross-block painting
    // permits empty regex hits, whose jump targets are handled separately.
    let count = ranges.len();
    let ranges = character_ranges(&text, ranges);
    if ranges.is_empty() || (snapshot.is_some() && ranges.len() != count) {
        return None;
    }
    let mut spans = paint_ranges(&ranges);
    let changed = Rc::new(Cell::new(false));
    let cancelled = changed.clone();
    let matches = Rc::new(DocumentMatches {
        ranges: ranges.into_boxed_slice(),
        buffer: buffer.downgrade(),
        changed,
        handler: Some(buffer.connect_changed(move |_| cancelled.set(true))),
    });

    // A fresh, highest-priority tag has the finished-text Find colors and
    // doubles as the identity of this pass. Other document tags stay intact.
    let tag = gtk::TextTag::builder()
        .name(TAG)
        .background("#82511d")
        .foreground("#ffffff")
        .build();
    if !buffer.tag_table().add(&tag) {
        return Some(matches);
    }

    let pending = matches.clone();
    let weak_view = view.downgrade();
    let mut paint_slice = move || {
        let Some(buffer) = pending.buffer.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let table = buffer.tag_table();
        let start = Instant::now();
        for applied in 1..=MAX_PER_SLICE {
            if table.lookup(TAG).as_ref() != Some(&tag) {
                break;
            }
            if pending.changed.get()
                || weak_view
                    .upgrade()
                    .is_none_or(|view| view.buffer() != buffer)
            {
                remove(&buffer, &tag);
                break;
            }
            // Insert from the end. Seeking a later hit on a long line would
            // otherwise traverse every tag boundary already added before it.
            let Some(range) = spans.pop() else { break };
            buffer.apply_tag(
                &tag,
                &buffer.iter_at_offset(range.start),
                &buffer.iter_at_offset(range.end),
            );
            if !spans.is_empty() && (applied == MAX_PER_SLICE || start.elapsed() >= SLICE) {
                return glib::ControlFlow::Continue;
            }
        }
        glib::ControlFlow::Break
    };
    if paint_slice().is_continue() {
        glib::idle_add_local(paint_slice);
    }
    Some(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_ranges_follow_scalar_offsets_after_unicode_and_line_breaks() {
        let text = "🙂e\u{301}错 \r\n界错\n错 ";
        let hits = text
            .match_indices('错')
            .map(|(i, c)| i..i + c.len())
            .collect();
        assert_eq!(character_ranges(text, hits), vec![3..4, 8..9, 10..11]);
    }

    #[test]
    fn dense_hits_merge_for_paint_only() {
        let text = "界🙂".repeat(5_000);
        let hits = text
            .char_indices()
            .map(|(i, c)| i..i + c.len_utf8())
            .collect();
        let ranges = character_ranges(&text, hits);
        let spans = paint_ranges(&ranges);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], 0..10_000);
        assert_eq!(ranges.len(), 10_000);
        assert_eq!(ranges[9_999], 9_999..10_000);
        assert_eq!(paint_ranges(&[1..2, 2..3, 4..5, 5..6]), vec![1..3, 4..6]);
    }

    #[test]
    fn invalid_or_empty_ranges_do_not_shift_later_highlights() {
        assert_eq!(
            character_ranges("甲 x 乙", vec![0..1, 1..3, 0..0, 0..3, 7..20, 4..5, 6..9]),
            vec![0..1, 2..3, 4..5]
        );
        assert!(character_ranges("", vec![]).is_empty());
    }
}
