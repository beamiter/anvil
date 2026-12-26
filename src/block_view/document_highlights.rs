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

pub(super) fn paint(view: &gtk::TextView, ranges: Vec<Range<usize>>) {
    clear(view);
    let buffer = view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let mut spans = character_ranges(&text, ranges);
    if spans.is_empty() {
        return;
    }

    // A fresh, highest-priority tag has the finished-text Find colors and
    // doubles as the identity of this pass. Other document tags stay intact.
    let tag = gtk::TextTag::builder()
        .name(TAG)
        .background("#82511d")
        .foreground("#ffffff")
        .build();
    if !buffer.tag_table().add(&tag) {
        return;
    }

    let changed = Rc::new(Cell::new(false));
    let cancelled = changed.clone();
    let mut handler = Some(buffer.connect_changed(move |_| cancelled.set(true)));
    let weak_buffer = buffer.downgrade();
    let weak_view = view.downgrade();
    let mut paint_slice = move || {
        let Some(buffer) = weak_buffer.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let table = buffer.tag_table();
        let start = Instant::now();
        for applied in 1..=MAX_PER_SLICE {
            if table.lookup(TAG).as_ref() != Some(&tag) {
                break;
            }
            if changed.get()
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
        if let Some(id) = handler.take() {
            buffer.disconnect(id);
        }
        glib::ControlFlow::Break
    };
    if paint_slice().is_continue() {
        glib::idle_add_local(paint_slice);
    }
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
    fn invalid_or_empty_ranges_do_not_shift_later_highlights() {
        assert_eq!(
            character_ranges("甲 x 乙", vec![0..1, 1..3, 0..0, 0..3, 7..20, 4..5, 6..9]),
            vec![0..1, 2..3, 4..5]
        );
        assert!(character_ranges("", vec![]).is_empty());
    }
}
