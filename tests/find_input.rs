//! Run on a private display with cargo test --test find_input -- --ignored.
use gtk::prelude::*;
use relm4::gtk;
#[path = "../src/find_input.rs"]
mod find_input;
use find_input::FindInput;

#[test]
#[ignore = "requires a private GTK display"]
fn composition_belongs_to_one_entry_and_clears_on_commit_cancel_or_unmap() {
    gtk::init().unwrap();
    exercise(&gtk::SearchEntry::new());
    exercise(&gtk::Entry::new());
}

fn exercise(entry: &(impl IsA<gtk::Editable> + IsA<gtk::Widget>)) {
    let other = gtk::SearchEntry::new();
    let text = entry.delegate().and_downcast::<gtk::Text>().unwrap();
    let gate = FindInput::default();
    gate.bind(entry);
    let observer = gate.clone();
    let independent = FindInput::default();
    independent.bind(&other);
    let window = gtk::Window::builder().child(entry).build();
    window.present();
    assert!(text.is_mapped());
    assert!(!gate.composing());
    for candidate in ["zhong", "中文"] {
        text.emit_by_name::<()>("preedit-changed", &[&candidate]);
        assert!(observer.composing());
        assert!(!independent.composing());
        assert!(entry.text().is_empty());
    }
    text.emit_by_name::<()>("preedit-changed", &[&""]);
    assert!(!observer.composing());
    text.emit_by_name::<()>("preedit-changed", &[&"字"]);
    assert!(observer.composing());
    entry.set_visible(false);
    assert!(!observer.composing());
    entry.set_visible(true);
    assert!(!observer.composing());
    window.close();
}
