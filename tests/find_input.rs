//! Run on a private display with cargo test --test find_input -- --ignored.
use gtk::prelude::*;
use relm4::{adw, gtk};
#[path = "../src/find_input.rs"]
mod find_input;
use find_input::FindInput;

#[test]
#[ignore = "requires a private GTK display"]
fn composition_belongs_to_one_entry_and_clears_on_commit_cancel_or_unmap() {
    adw::init().unwrap();
    exercise(&gtk::SearchEntry::new());
    exercise(&gtk::Entry::new());
    opening_query_preserves_only_the_current_edit();
}

fn exercise(entry: &(impl IsA<gtk::Editable> + IsA<gtk::Widget>)) {
    let other = gtk::SearchEntry::new();
    let text = entry.delegate().and_downcast::<gtk::Text>().unwrap();
    let gate = FindInput::default();
    gate.bind(entry);
    let observer = gate.clone();
    let independent = FindInput::default();
    independent.bind(&other);
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 0);
    fields.append(entry);
    fields.append(&other);
    let window = gtk::Window::builder().child(&fields).build();
    window.present();
    assert!(entry.grab_focus());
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
    // A dormant candidate in an unfocused field must not intercept Escape
    // or navigation arriving at another control in the same toolbar.
    assert!(other.grab_focus());
    assert!(!observer.composing());
    assert!(observer.resume_preedit());
    assert!(text.is_focus() && observer.composing());
    entry.set_visible(false);
    assert!(!observer.resume_preedit());
    assert!(!observer.composing());
    entry.set_visible(true);
    assert!(entry.grab_focus());
    assert!(!observer.composing());

    // Exercise the real GtkText IM context without sending desktop input.
    // A preedit-changed signal alone cannot detect a stale pending commit.
    use gtk::gdk::{Key, ModifierType};
    let controllers = text.observe_controllers();
    let im = (0..controllers.n_items())
        .find_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()?
                .im_context()
        })
        .expect("GtkText input context");
    if let Some(multi) = im.downcast_ref::<gtk::IMMulticontext>() {
        multi.set_context_id(Some("gtk-im-context-simple"));
    }
    let surface = window.surface().unwrap();
    let display = surface.display();
    let keyboard = display.default_seat().unwrap().keyboard().unwrap();
    let input = |key, state| {
        let code = display.map_keyval(key).unwrap()[0];
        for press in [true, false] {
            im.filter_key(
                press,
                &surface,
                &keyboard,
                0,
                code.keycode(),
                state,
                code.group(),
            );
        }
    };
    let modifiers = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
    let compose = || {
        for key in [Key::u, Key::_4, Key::e, Key::_2, Key::d] {
            input(key, modifiers);
        }
        assert!(observer.composing());
    };
    compose();
    input(Key::Escape, ModifierType::empty());
    assert!(!observer.composing());
    assert!(entry.text().is_empty());
    compose();
    input(Key::space, modifiers);
    assert_eq!(entry.text(), "中");
    assert!(!observer.composing());
    compose();
    entry.set_visible(false);
    assert!(!observer.composing());
    assert!(im.preedit_string().0.is_empty());
    entry.set_visible(true);
    entry.grab_focus();
    entry.set_position(-1);
    input(Key::a, ModifierType::empty());
    assert_eq!(entry.text(), "中a");
    window.close();
}

// Run on the same thread as the IM exercises. A private window has a focus
// target before its first map, just like Adwaita while opening the sheet.
fn opening_query_preserves_only_the_current_edit() {
    let entry = gtk::SearchEntry::new();
    let editor = entry.delegate().and_downcast::<gtk::Text>().unwrap();
    let window = gtk::Window::builder().child(&entry).build();
    let dialog = adw::Dialog::new();
    let restore = find_input::prepare_search_query(&dialog, &entry, &entry).unwrap();
    let opening = find_input::OpeningQuery::new(&entry);
    entry.set_text("a中🦀b");
    gtk::prelude::GtkWindowExt::set_focus(&window, Some(&editor));
    assert!(editor.is_focus() && !editor.is_mapped());
    restore(&gtk::EventControllerKey::new());

    for (anchor, caret) in [(0, 4), (3, 1)] {
        assert!(opening.opening_query_key(|| {
            editor.select_region(anchor, caret);
            true
        }));
        // X11 PRIMARY can detach before the next forwarded keystroke.
        editor.set_position(anchor);
        assert!(!opening.opening_query_key(|| {
            assert_eq!(
                (editor.selection_bound(), editor.position()),
                (anchor, caret)
            );
            false
        }));
    }
    assert!(opening.opening_query_key(|| {
        editor.set_position(2);
        true
    }));
    // A sheet transition can briefly remove focus before the first
    // allocation and select all when the editor gets it back.
    gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
    assert!(!editor.is_focus() && !editor.is_mapped());
    gtk::prelude::GtkWindowExt::set_focus(&window, Some(&editor));
    editor.select_region(0, -1);
    assert!(opening.opening_query_key(|| {
        assert_eq!(editor.position(), 2);
        assert_eq!(editor.selection_bounds(), None);
        true
    }));
    // A replacement query must never inherit the old character offset.
    entry.set_text("next");
    editor.set_position(0);
    assert!(!opening.opening_query_key(|| {
        assert_eq!(editor.position(), 0);
        false
    }));
    window.close();
}
