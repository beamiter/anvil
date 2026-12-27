//! Run the GTK test on a private display with cargo test --test document_highlights -- --include-ignored.
use document_highlights::{clear, paint, DocumentCursor, DocumentMatches};
use gtk::prelude::*;
use jterm_gtk_view::document_find as document_highlights;
use relm4::gtk;

fn drain() {
    let context = gtk::glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

#[test]
#[ignore = "requires a private GTK display"]
fn interrupted_paint_never_overwrites_a_new_query_or_replacement_document() {
    gtk::init().unwrap();
    let view = gtk::TextView::new();
    let buffer = view.buffer();
    let text = "🙂错 错\r\n".repeat(400);
    let hits = || {
        text.match_indices('错')
            .map(|(i, c)| i..i + c.len())
            .collect()
    };
    buffer.set_text(&text);
    let style = gtk::TextTag::builder().foreground("blue").build();
    buffer.tag_table().add(&style);
    buffer.apply_tag(&style, &buffer.start_iter(), &buffer.end_iter());
    buffer.select_range(&buffer.iter_at_offset(1), &buffer.iter_at_offset(2));
    let tag = || buffer.tag_table().lookup("block-document-find");

    let cursor = DocumentCursor::default();
    let indexed = DocumentMatches::install(&view, &text, hits()).unwrap();
    assert!(indexed.select(&view, 799, &cursor));
    let (a, b) = buffer.selection_bounds().unwrap();
    assert_eq!(
        (a.offset(), b.offset()),
        (buffer.char_count() - 3, buffer.char_count() - 2)
    );
    assert!(!indexed.select(&view, 800, &cursor));
    assert!(indexed.select(&view, 0, &cursor));
    let first = tag().unwrap();
    assert!(
        !buffer.iter_at_offset(1).has_tag(&first),
        "first slice must yield"
    );
    assert!(buffer
        .iter_at_offset(buffer.char_count() - 3)
        .has_tag(&first));
    drain();
    assert!(first.priority() > style.priority());
    assert_eq!(
        first.background_rgba(),
        gtk::gdk::RGBA::parse("#82511d").ok()
    );
    assert_eq!(
        first.foreground_rgba(),
        gtk::gdk::RGBA::parse("#ffffff").ok()
    );
    for (i, ch) in text.chars().enumerate() {
        assert_eq!(buffer.iter_at_offset(i as i32).has_tag(&first), ch == '错');
    }

    paint(&view, hits());
    paint(&view, std::iter::once(0..4).collect());
    drain();
    let newer = tag().unwrap();
    assert!(buffer.start_iter().has_tag(&newer));
    assert!(!buffer.iter_at_offset(1).has_tag(&newer));
    assert!(!buffer
        .iter_at_offset(buffer.char_count() - 3)
        .has_tag(&newer));
    paint(&view, hits());
    clear(&view);
    clear(&view);
    drain();
    assert!(tag().is_none());
    assert!(buffer.start_iter().has_tag(&style));
    for i in 0..buffer.char_count() {
        assert_eq!(
            buffer.iter_at_offset(i).tags().as_slice(),
            std::slice::from_ref(&style)
        );
    }
    let (a, b) = buffer.selection_bounds().unwrap();
    assert_eq!((a.offset(), b.offset()), (1, 2));
    assert_eq!(buffer.tag_table().size(), 1);

    paint(&view, hits());
    buffer.set_text(&text.replace('错', "新"));
    assert!(
        !indexed.select(&view, 0, &cursor),
        "same-length edit invalidates the index"
    );
    drain();
    assert!(tag().is_none());
    assert!(DocumentMatches::install(&view, &text, hits()).is_none());
    buffer.set_text(&text);
    let current = DocumentMatches::install(&view, &text, hits()).unwrap();
    let replacement = gtk::TextBuffer::default();
    replacement.set_text(&text);
    view.set_buffer(Some(&replacement));
    assert!(
        !current.select(&view, 0, &cursor),
        "the index belongs to one buffer"
    );
    drain();
    assert!(tag().is_none());

    let weak = view.downgrade();
    view.set_buffer(Some(&buffer));
    paint(&view, hits());
    drop(view);
    drain();
    assert!(weak.upgrade().is_none());
    assert!(tag().is_none());

    indexed_selection_preserves_adjacent_unicode_hits();
}

fn indexed_selection_preserves_adjacent_unicode_hits() {
    let view = gtk::TextView::new();
    let buffer = view.buffer();
    let text = "a界🙂\r\ne\u{301}界";
    buffer.set_text(text);
    let entry = gtk::Entry::new();
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    layout.append(&entry);
    layout.append(&view);
    let window = gtk::Window::builder().child(&layout).build();
    window.present();
    assert!(entry.grab_focus());
    drain();
    let focus = gtk::prelude::RootExt::focus(&window).unwrap();
    assert!(view.is_realized());
    let primary = view.primary_clipboard();
    primary.set_text("keep this primary selection");

    // Unlike incremental Find, cross-block regexes permit empty hits.
    paint(&view, vec![0..0, 1..4, 4..4, 10..13]);
    let tag = buffer.tag_table().lookup("block-document-find").unwrap();
    assert!(buffer.iter_at_offset(1).has_tag(&tag));
    assert!(buffer.iter_at_offset(5).has_tag(&tag));
    let ranges = vec![1..4, 4..8, 10..13, 13..16];
    let cursor = DocumentCursor::default();
    let indexed = DocumentMatches::install(&view, text, ranges).unwrap();
    drain();
    for (ordinal, expected) in [(3, "界"), (1, "🙂"), (2, "e\u{301}"), (0, "界")] {
        assert!(indexed.select(&view, ordinal, &cursor));
        let (start, end) = buffer.selection_bounds().unwrap();
        assert_eq!(buffer.text(&start, &end, true), expected);
    }
    assert_eq!(gtk::prelude::RootExt::focus(&window).unwrap(), focus);
    let text_in_primary = gtk::glib::MainContext::default()
        .block_on(primary.read_text_future())
        .unwrap();
    assert_eq!(
        text_in_primary.as_deref(),
        Some("keep this primary selection")
    );
    // Edits also retire the index after the last idle paint has finished.
    buffer.set_text(text);
    assert!(!indexed.select(&view, 1, &cursor));
    window.close();
}
