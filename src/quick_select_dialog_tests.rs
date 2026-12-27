//! Exercise the real picker on an isolated display, with a fixed local snapshot.
use super::*;
use std::time::{Duration, Instant};

#[track_caller]
fn wait_for(description: &str, ready: impl Fn() -> bool) {
    let context = gtk::glib::MainContext::default();
    let until = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < until, "{description}");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn descendants(root: &gtk::Widget, widgets: &mut Vec<gtk::Widget>) {
    widgets.push(root.clone());
    let mut child = root.first_child();
    while let Some(widget) = child {
        descendants(&widget, widgets);
        child = widget.next_sibling();
    }
}

fn snapshot() -> Snapshot {
    let mut picker = QuickSelect::new();
    let mut grid = String::new();
    let mut history = String::new();
    for index in 0..40 {
        grid.push_str(&format!("https://example.test/row/{index}\n"));
        history.push_str(&format!(
            "./历史/中文项目/very-long-directory/diagnostics-{index}.rs:123456:9876\n"
        ));
    }
    picker.scan(&grid);
    picker.scan_archive(&history, std::iter::empty());
    picker.into()
}

#[test]
#[ignore = "requires an isolated GTK display and clipboard"]
fn filtered_navigation_and_preedit_keep_the_current_row() {
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("org.example.QuickSelectFixture")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = adw::ApplicationWindow::builder()
        .application(&app)
        // Allow the 320px resize even on libadwaita versions that give
        // windows without an explicit minimum a 360px default.
        .width_request(300)
        .default_width(850)
        .default_height(610)
        .build();
    let owner = gtk::Entry::new();
    window.set_content(Some(&owner));
    window.present();
    wait_for("mapped owner", || owner.is_mapped());
    assert!(owner.grab_focus());
    owner.clipboard().set_text("untouched");
    let reloads = Rc::new(Cell::new(0));
    let calls = reloads.clone();
    present(
        &window,
        owner.upcast_ref(),
        Source {
            initial: snapshot(),
            reload: Box::new(move || {
                calls.set(calls.get() + 1);
                Some(snapshot())
            }),
        },
    );
    wait_for("mapped picker", || {
        window
            .visible_dialog()
            .is_some_and(|dialog| dialog.is_mapped())
    });
    let dialog = window.visible_dialog().unwrap();
    let mut widgets = Vec::new();
    descendants(dialog.upcast_ref(), &mut widgets);
    let query = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::Entry>())
        .unwrap();
    let text = query.delegate().and_downcast::<gtk::Text>().unwrap();
    let list = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::ListBox>())
        .unwrap();
    let scroll = list
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let copy = widgets
        .iter()
        .find_map(|w| {
            w.downcast_ref::<gtk::Button>()
                .filter(|button| button.label().as_deref() == Some("Copy"))
        })
        .unwrap();
    let controllers = dialog.observe_controllers();
    let press = |key: Key, mods: ModifierType| {
        for i in 0..controllers.n_items() {
            if let Some(keys) = controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
            {
                if keys.propagation_phase() == gtk::PropagationPhase::Capture
                    && keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods])
                {
                    keys.emit_by_name::<()>("key-released", &[&key, &0u32, &mods]);
                    return;
                }
            }
        }
        panic!("unhandled picker key {key:?}");
    };
    let assert_visible = |index| {
        let row = list.selected_row().unwrap();
        assert_eq!(row.index(), index);
        let description = format!(
            "selected row {index} should be visible with {:?} at {}px after {} refreshes",
            query.text(),
            window.width(),
            reloads.get()
        );
        wait_for(&description, || {
            row.is_mapped()
                && row.compute_bounds(&scroll).is_some_and(|bounds| {
                    bounds.height() > 0.0
                        && bounds.y() >= -0.5
                        && bounds.y() + bounds.height() <= scroll.height() as f32 + 0.5
                })
        });
    };
    // A rapid key can arrive before GTK reallocates a changed filter.
    // These two filters keep exactly the same number of rows.
    query.set_text("source:grid");
    let last = list.row_at_index(39).unwrap();
    wait_for("grid filter has been allocated", || {
        last.compute_bounds(list).is_some_and(|bounds| {
            bounds.height() > 0.0
                && (f64::from(bounds.y() + bounds.height()) - scroll.vadjustment().upper()).abs()
                    < 1.0
        })
    });
    query.set_text("source:history");
    press(Key::Page_Down, ModifierType::empty());
    assert_visible(48);
    window.set_default_size(320, 410);
    wait_for("compact dialog", || {
        window.width() <= 340 && dialog.current_breakpoint().is_some() && copy.width() > 0
    });
    assert_visible(48);
    for widget in [query.upcast_ref::<gtk::Widget>(), copy.upcast_ref()] {
        let b = widget.compute_bounds(&window).unwrap();
        assert!(b.x() >= 0.0 && b.x() + b.width() <= window.width() as f32 + 0.5);
    }
    let value = list
        .selected_row()
        .unwrap()
        .child()
        .unwrap()
        .first_child()
        .and_downcast::<gtk::Label>()
        .unwrap();
    let start = value.text().rfind(":123456:9876").unwrap();
    for offset in start..value.text().len() {
        assert!(value.layout().index_to_pos(offset as i32).width() > 0);
    }

    query.set_text("-dir:");
    assert!(!copy.is_sensitive());
    press(Key::Return, ModifierType::SHIFT_MASK);
    assert!(owns_keyboard(&window));
    query.set_text("目录：中文* -dir:row 列号：9876");
    assert!(copy.is_sensitive());
    assert_visible(40);
    query.set_text("中");
    press(Key::Down, ModifierType::empty());
    assert_visible(41);
    text.emit_by_name::<()>("preedit-changed", &[&"wen"]);
    // A focus transfer may leave the preedit alive in GtkText.
    for (key, mods) in [
        (Key::F5, ModifierType::empty()),
        (Key::_1, ModifierType::ALT_MASK),
        (Key::Return, ModifierType::CONTROL_MASK),
    ] {
        assert!(copy.grab_focus());
        press(key, mods);
        assert!(text.is_focus());
    }
    list.selected_row().unwrap().emit_activate();
    copy.emit_clicked();
    assert_eq!(reloads.get(), 0);
    assert!(owns_keyboard(&window));
    let clipboard = gtk::glib::MainContext::default()
        .block_on(owner.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(clipboard, "untouched");
    text.emit_by_name::<()>("preedit-changed", &[&""]);
    assert_visible(41);
    press(Key::F5, ModifierType::empty());
    press(Key::Page_Down, ModifierType::empty());
    assert_eq!(reloads.get(), 1);
    assert_visible(48);
    press(Key::Escape, ModifierType::empty());
    wait_for("return focus to the opener", || {
        !owns_keyboard(&window)
            && gtk::prelude::RootExt::focus(&window).is_some_and(|w| w.is_ancestor(&owner))
    });
    window.close();
}
