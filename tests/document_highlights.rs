//! Run the GTK test on a private display with cargo test --test document_highlights -- --include-ignored.
#[path = "../src/block_view/document_highlights.rs"]
mod document_highlights;
use document_highlights::{clear, paint};
use gtk::prelude::*;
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

    paint(&view, hits());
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
    drain();
    assert!(tag().is_none());
    paint(&view, hits());
    view.set_buffer(Some(&gtk::TextBuffer::default()));
    drain();
    assert!(tag().is_none());

    let weak = view.downgrade();
    view.set_buffer(Some(&buffer));
    paint(&view, hits());
    drop(view);
    drain();
    assert!(weak.upgrade().is_none());
    assert!(tag().is_none());
}
