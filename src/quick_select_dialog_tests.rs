//! Exercise the real picker on an isolated display, with a fixed local snapshot.
use super::*;
use crate::keybindings::KeybindingMap;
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

fn button_text(button: &gtk::Button) -> Option<gtk::glib::GString> {
    button.label().or_else(|| {
        button
            .child()
            .and_downcast::<gtk::Label>()
            .map(|label| label.text())
    })
}

fn button<'a>(widgets: &'a [gtk::Widget], label: &str) -> &'a gtk::Button {
    let compact_icon = match label {
        "Copy locations" => Some("mark-location-symbolic"),
        "Copy shell arguments" => Some("utilities-terminal-symbolic"),
        _ => None,
    };
    widgets
        .iter()
        .find_map(|w| {
            // On reopen the compact breakpoint may already have removed
            // the "Copy " prefix when the dialog first becomes mapped.
            w.downcast_ref::<gtk::Button>().filter(|button| {
                compact_icon.is_some_and(|icon| {
                    button
                        .child()
                        .and_downcast::<gtk::Image>()
                        .is_some_and(|image| image.icon_name().as_deref() == Some(icon))
                }) || button_text(button).is_some_and(|text| {
                    (label == "Copy file names" && text == "Names")
                        || text == label
                        || label
                            .strip_prefix("Copy ")
                            .is_some_and(|short| text.eq_ignore_ascii_case(short))
                })
            })
        })
        .unwrap()
}

fn snapshot() -> Snapshot {
    let mut picker = QuickSelect::new();
    let mut grid = String::new();
    let mut history = String::new();
    for index in 0..40 {
        grid.push_str(&format!(
            "https://node-{index}.example.test:{}/row/{index}\n",
            3000 + index
        ));
        if index == 1 {
            history.push_str(&format!("src/{}.rs\n", "x".repeat(2041)));
            continue;
        }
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
        .default_width(1000)
        .default_height(610)
        .build();
    let owner = gtk::Entry::new();
    window.set_content(Some(&owner));
    window.present();
    wait_for("mapped owner", || owner.is_mapped());
    assert!(owner.grab_focus());
    owner.clipboard().set_text("untouched");
    let bindings = Rc::new(RefCell::new(KeybindingMap::from_defaults()));
    let reloads = Rc::new(Cell::new(0));
    let calls = reloads.clone();
    present(
        &window,
        owner.upcast_ref(),
        Source {
            initial: snapshot(),
            reload: Box::new(move || {
                calls.set(calls.get() + 1);
                (calls.get() == 1).then(snapshot)
            }),
        },
        bindings.clone(),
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
    let copy = button(&widgets, "Copy");
    let paths = button(&widgets, "Copy paths");
    let args = button(&widgets, "Copy shell arguments");
    let names = button(&widgets, "Copy file names");
    let locations = button(&widgets, "Copy locations");
    let dirs = button(&widgets, "Copy dirs");
    let hosts = button(&widgets, "Copy hosts");
    let path_mods = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
    let dir_mods = ModifierType::ALT_MASK;
    let host_mods = ModifierType::CONTROL_MASK | ModifierType::ALT_MASK;
    let dispatch = |key: Key, mods: ModifierType| {
        let controllers = window.visible_dialog().unwrap().observe_controllers();
        for i in 0..controllers.n_items() {
            if let Some(keys) = controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
            {
                if keys.propagation_phase() == gtk::PropagationPhase::Capture
                    && keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods])
                {
                    keys.emit_by_name::<()>("key-released", &[&key, &0u32, &mods]);
                    return true;
                }
            }
        }
        false
    };
    let press = |key: Key, mods: ModifierType| {
        assert!(dispatch(key, mods), "unhandled picker key {key:?}");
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
    // Wait for the actual layout and reveal callbacks, then compare the
    // selected row to the number of uniform rows that fit in this window.
    assert_visible(0);
    let wait_for_layout = || {
        let frame = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = frame.clone();
        list.add_tick_callback(move |_, _| {
            count.set(count.get() + 1);
            if count.get() == 3 {
                gtk::glib::ControlFlow::Break
            } else {
                gtk::glib::ControlFlow::Continue
            }
        });
        wait_for("three layout ticks", || frame.get() >= 3);
    };
    wait_for_layout();
    let first = list.row_at_index(0).unwrap();
    let row_height = first.compute_bounds(list).unwrap().height() as f64;
    let page = scroll.vadjustment().page_size();
    press(Key::KP_Page_Down, ModifierType::empty());
    let paged = list.selected_row().unwrap().index();
    assert!(paged > 0);
    if page > row_height * 2. {
        assert!((paged as f64 * row_height - (page - row_height)).abs() <= row_height * 2.);
    }
    press(Key::Home, ModifierType::CONTROL_MASK);
    assert_visible(0);
    press(Key::n, ModifierType::CONTROL_MASK);
    assert_visible(1);
    press(Key::p, ModifierType::CONTROL_MASK);
    assert_visible(0);
    query.set_text("has:host 有：端口");
    assert!(hosts.is_sensitive() && !locations.is_sensitive());
    query.set_text("有：位置");
    assert!(locations.is_sensitive() && !hosts.is_sensitive());
    query.set_text("has:line");
    press(Key::f, ModifierType::CONTROL_MASK);
    assert_eq!(query.selection_bounds(), Some((0, 8)));
    query.set_text("");
    // A rapid key can arrive before GTK reallocates a changed filter.
    // These two filters keep exactly the same number of rows.
    query.set_text("source:grid");
    assert!(!paths.is_sensitive());
    assert!(!locations.is_sensitive());
    assert!(!names.is_sensitive());
    press(Key::l, ModifierType::ALT_MASK);
    press(Key::n, ModifierType::ALT_MASK);
    assert!(!dirs.is_sensitive());
    assert!(hosts.is_sensitive());
    press(Key::Return, path_mods);
    press(Key::KP_Enter, dir_mods);
    assert!(owns_keyboard(&window));
    let last = list.row_at_index(39).unwrap();
    wait_for("grid filter has been allocated", || {
        last.compute_bounds(list).is_some_and(|bounds| {
            bounds.height() > 0.0
                && (f64::from(bounds.y() + bounds.height()) - scroll.vadjustment().upper()).abs()
                    < 1.0
        })
    });
    query.set_text("source:history");
    assert!(paths.is_sensitive());
    assert!(names.is_sensitive());
    assert!(locations.is_sensitive());
    assert!(dirs.is_sensitive());
    assert!(!hosts.is_sensitive());
    press(Key::Return, host_mods);
    assert!(owns_keyboard(&window));
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_visible(48);
    let value = list
        .selected_row()
        .unwrap()
        .child()
        .unwrap()
        .first_child()
        .and_downcast::<gtk::Label>()
        .unwrap();
    let expanded_lines = value.layout().line_count();
    assert!(!value.layout().is_ellipsized());
    let keyboard = widgets
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::MenuButton>())
        .find(|menu| menu.icon_name().as_deref() == Some("input-keyboard-symbolic"))
        .expect("keyboard shortcuts");
    let status_line = widgets
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .find(|label| label.accessible_role() == gtk::AccessibleRole::Status)
        .expect("Quick Select status");
    let check_layout = || {
        wait_for("result area and actions fit", || {
            let Some(status_bounds) = status_line.compute_bounds(&window) else {
                return false;
            };
            let Some(copy_bounds) = copy.compute_bounds(&window) else {
                return false;
            };
            let Some(list_bounds) = scroll.compute_bounds(&window) else {
                return false;
            };
            // measure() expects the whole button, including CSS padding and
            // borders. width() reports only the content inside that box.
            let copy_width = copy_bounds.width().round() as i32;
            if copy_width < copy.measure(gtk::Orientation::Horizontal, -1).0 {
                return false;
            }
            let expected = copy.measure(gtk::Orientation::Vertical, copy_width).1;
            status_line.layout().line_count() <= 2
                && status_bounds.width() > 100.0
                && status_bounds.y() + status_bounds.height() <= list_bounds.y() + 0.5
                && list_bounds.height() >= 80.0
                && copy_bounds.height() > 0.0
                && copy_bounds.height() <= expected as f32 + 2.0
                && copy_bounds.y() + copy_bounds.height() <= window.height() as f32 + 0.5
        });
    };
    check_layout();
    press(Key::F1, ModifierType::CONTROL_MASK);
    wait_for("keyboard guide mapped", || {
        keyboard.popover().is_some_and(|p| p.is_mapped())
    });
    press(Key::Escape, ModifierType::empty());
    wait_for("keyboard guide returned to query", || {
        !keyboard.is_active() && text.is_focus()
    });
    assert_visible(48);
    // GtkPaned may briefly hide the same terminal when both sidebars
    // collapse in one resize. Validate the idle check after remapping.
    owner.set_visible(false);
    assert!(!owner.is_mapped());
    owner.set_visible(true);
    let redraw = Rc::new(Cell::new(false));
    let idle = redraw.clone();
    gtk::glib::idle_add_local_once(move || idle.set(true));
    wait_for("transiently hidden owner remapped", || {
        redraw.get() && owner.is_mapped()
    });
    assert!(owns_keyboard(&window));
    assert_visible(48);
    text.select_region(12, 5);
    let backwards = (text.selection_bound(), text.position());
    assert_eq!(backwards, (12, 5));
    window.set_default_size(320, 410);
    wait_for("compact dialog", || {
        window.width() <= 340 && dialog.current_breakpoint().is_some() && copy.width() > 0
    });
    wait_for("mapped compact query", || {
        text.is_mapped() && text.is_focus()
    });
    assert_eq!((text.selection_bound(), text.position()), backwards);
    // A delayed X11 SelectionClear from the first sheet can otherwise
    // collapse the next selection, even after it has already been mapped.
    text.select_region(5, 12);
    for (width, height) in [(1000, 610), (320, 410), (1000, 610), (320, 410)] {
        window.set_default_size(width, height);
        wait_for("remapped query selection", || {
            (window.width() - width).abs() <= 20 && text.is_mapped() && text.is_focus()
        });
        let primary = gtk::glib::MainContext::default()
            .block_on(text.primary_clipboard().read_text_future())
            .unwrap();
        assert_eq!(primary.as_deref(), Some("e:histo"));
        assert_eq!((text.selection_bound(), text.position()), (5, 12));
    }
    text.set_position(-1);
    check_layout();
    assert_visible(48);
    assert_eq!(button_text(paths).as_deref(), Some("Paths"));
    assert_eq!(button_text(names).as_deref(), Some("Names"));
    assert_eq!(button_text(dirs).as_deref(), Some("Dirs"));
    assert_eq!(button_text(hosts).as_deref(), Some("Hosts"));
    assert!(args.child().is_some_and(|child| child.is::<gtk::Image>()));
    assert!(args
        .tooltip_text()
        .is_some_and(|text| text.contains("Alt+A")));
    assert!(locations
        .child()
        .is_some_and(|child| child.is::<gtk::Image>()));
    assert!(locations
        .tooltip_text()
        .is_some_and(|text| text.contains("Alt+L")));
    let all = button(&widgets, "All");
    let minimum = dialog
        .child()
        .unwrap()
        .measure(gtk::Orientation::Horizontal, -1)
        .0;
    assert!(
        minimum <= dialog.width_request(),
        "compact content needs {minimum}px"
    );
    assert_eq!(dialog.width_request(), 250);
    for action in [paths, names, dirs, hosts, button(&widgets, "JSON"), all] {
        let label = action.child().and_downcast::<gtk::Label>().unwrap();
        assert!(!label.layout().is_ellipsized(), "clipped {}", label.text());
    }
    // Simulate a wider font without changing the display's GTK settings.
    let caption = names.child().and_downcast::<gtk::Label>().unwrap();
    let original = caption.attributes();
    let large = gtk::pango::AttrList::new();
    large.insert(gtk::pango::AttrFloat::new_scale(2.0));
    caption.set_attributes(Some(&large));
    let scaled_minimum = dialog
        .child()
        .unwrap()
        .measure(gtk::Orientation::Horizontal, -1)
        .0;
    caption.set_attributes(original.as_ref());
    assert!(
        scaled_minimum <= dialog.width_request(),
        "scaled captions need {scaled_minimum}px"
    );
    for widget in [
        query.upcast_ref::<gtk::Widget>(),
        copy.upcast_ref(),
        paths.upcast_ref(),
        args.upcast_ref(),
        names.upcast_ref(),
        locations.upcast_ref(),
        dirs.upcast_ref(),
        hosts.upcast_ref(),
        button(&widgets, "JSON").upcast_ref(),
        all.upcast_ref(),
    ] {
        let b = widget.compute_bounds(&window).unwrap();
        assert!(b.x() >= 0.0 && b.x() + b.width() <= window.width() as f32 + 0.5);
    }
    assert!(!value.layout().is_ellipsized());
    assert!(value.layout().line_count() > expanded_lines);
    assert!(!value.has_tooltip());
    let attrs = value.attributes().unwrap();
    assert_eq!(
        attrs.iterator().get(gtk::pango::AttrType::InsertHyphens),
        Some(gtk::pango::AttrInt::new_insert_hyphens(false).into())
    );
    let start = value.text().rfind(":123456:9876").unwrap();
    for offset in start..value.text().len() {
        assert!(value.layout().index_to_pos(offset as i32).width() > 0);
    }

    // The penultimate history row fills several pages. Arrows still
    // navigate rows, while paging can reveal its middle without copying.
    press(Key::End, ModifierType::CONTROL_MASK);
    assert_visible(79);
    press(Key::Up, ModifierType::empty());
    let tall = list.selected_row().unwrap();
    assert_eq!(tall.index(), 78);
    let adj = scroll.vadjustment();
    let bounds = tall.compute_bounds(list).unwrap();
    let top = f64::from(bounds.y());
    assert!(f64::from(bounds.height()) > adj.page_size() * 2.0);
    assert!((adj.value() - top).abs() <= 1.0);
    press(Key::Page_Down, ModifierType::empty());
    assert_eq!(list.selected_row().as_ref(), Some(&tall));
    assert!(adj.value() > top && adj.value() <= top + adj.page_size());
    press(Key::Page_Up, ModifierType::empty());
    assert_eq!(list.selected_row().as_ref(), Some(&tall));
    assert!((adj.value() - top).abs() <= 1.0);
    press(Key::Down, ModifierType::empty());
    assert_visible(79);
    press(Key::Up, ModifierType::empty());
    adj.set_value(top + f64::from(bounds.height()) - adj.page_size());
    press(Key::KP_Page_Down, ModifierType::empty());
    assert_visible(79);

    // Paging past the only match must not reveal its first line again.
    query.set_text("rows:79");
    wait_for_layout();
    assert_eq!(list.selected_row().as_ref(), Some(&tall));
    let bottom = adj.upper() - adj.page_size();
    assert!(bottom > adj.page_size());
    while adj.value() < bottom - 0.5 {
        let before = adj.value();
        press(Key::Page_Down, ModifierType::empty());
        assert!(adj.value() > before);
    }
    for key in [Key::Page_Down, Key::KP_Page_Down, Key::Down] {
        press(key, ModifierType::empty());
        assert_eq!(list.selected_row().as_ref(), Some(&tall));
        assert!(
            (adj.value() - bottom).abs() <= 1.0,
            "{key:?} at the bottom should keep {bottom}, got {}",
            adj.value()
        );
    }

    // Exercise GtkText's native paste path: the old 2048-character cutoff
    // silently discarded the exclusion, enabling a copy of every URL.
    query.set_text("");
    assert!(query.grab_focus());
    let paste = format!(
        "{:width$}-host:node-39.example.test",
        "type:url",
        width = MAX_FILTER_CHARS
    );
    owner.clipboard().set_text(&paste);
    text.emit_paste_clipboard();
    wait_for("pasted filter", || query.text().starts_with("type:url"));
    assert_eq!(query.text().chars().count(), MAX_FILTER_CHARS + 1);
    assert!(query.has_css_class("error"));
    assert!(list.selected_row().is_none());
    assert!(widgets.iter().any(|w| w
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.is_visible() && label.text() == "Filter too long")));
    for action in [
        copy,
        paths,
        args,
        names,
        locations,
        dirs,
        hosts,
        all,
        button(&widgets, "JSON"),
    ] {
        assert!(!action.is_sensitive());
        action.emit_clicked();
    }
    query.emit_activate();
    press(Key::Return, host_mods);
    press(Key::Return, dir_mods);
    press(Key::l, ModifierType::ALT_MASK);
    press(Key::n, ModifierType::ALT_MASK);
    press(Key::Return, ModifierType::CONTROL_MASK);
    assert!(owns_keyboard(&window));
    let clipboard = gtk::glib::MainContext::default()
        .block_on(owner.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(clipboard, paste);
    owner.clipboard().set_text("untouched");
    query.delete_text(MAX_FILTER_CHARS as i32, -1);
    assert!(!query.has_css_class("error"));
    assert!(copy.is_sensitive() && hosts.is_sensitive() && !paths.is_sensitive());
    assert_eq!(list.selected_row().unwrap().index(), 0);

    // A syntax error, a corrected query with no matches, and a matching
    // query must not share error state or a stale accessible selection.
    let assert_error = |expected| {
        assert_eq!(query.has_css_class("error"), expected);
        // GTK_A11Y=none discards all accessible properties and states.
        if gtk::test_accessible_has_property(query, gtk::AccessibleProperty::Label) {
            assert_eq!(
                gtk::test_accessible_has_state(query, gtk::AccessibleState::Invalid),
                expected
            );
            assert_eq!(
                gtk::test_accessible_has_property(query, gtk::AccessibleProperty::Description),
                expected
            );
        }
    };
    query.set_text("有：主机 -“未闭合");
    assert_error(true);
    assert!(list.selected_row().is_none());
    query.set_text("有：主机 -有：主机");
    assert_error(false);
    assert!(!copy.is_sensitive());
    assert!(list.selected_row().is_none());
    query.set_text("-unique:host");
    assert_error(true);
    assert_eq!(status_line.text(), "Invalid grouping");
    query.set_text("unique:host");
    assert_error(false);
    assert!(copy.is_sensitive() && hosts.is_sensitive());

    query.set_text("-dir:");
    assert!(!copy.is_sensitive());
    assert!(!paths.is_sensitive());
    assert!(!dirs.is_sensitive());
    press(Key::KP_Enter, path_mods);
    press(Key::Return, dir_mods);
    press(Key::Return, ModifierType::SHIFT_MASK);
    assert!(owns_keyboard(&window));
    query.set_text("端口：3000-3001 -port:3001");
    assert_visible(39);
    assert!(copy.is_sensitive());
    assert!(!paths.is_sensitive());
    query.set_text("-scheme:http,unknown");
    assert!(widgets.iter().any(|w| w
        .downcast_ref::<gtk::Label>()
        .is_some_and(|label| label.is_visible() && label.text() == "Invalid scheme")));
    assert!(!copy.is_sensitive() && !hosts.is_sensitive() && !paths.is_sensitive());
    assert!(!all.is_sensitive());
    assert!(!button(&widgets, "JSON").is_sensitive());
    press(Key::Return, host_mods);
    assert!(owns_keyboard(&window));
    query.set_text("协议：HTTPS,ssh 主机：*.example.test -host:node-39.* port:3038-3039");
    assert_visible(1);
    assert!(copy.is_sensitive());
    assert!(!paths.is_sensitive());
    assert!(hosts.is_sensitive());
    text.emit_by_name::<()>("preedit-changed", &[&"zhu"]);
    assert!(hosts.grab_focus());
    press(Key::KP_Enter, host_mods);
    assert!(text.is_focus());
    assert!(hosts.grab_focus());
    hosts.emit_clicked();
    assert!(text.is_focus());
    assert!(owns_keyboard(&window));
    text.emit_by_name::<()>("preedit-changed", &[&""]);
    query.set_text("-host:node-38.example.test:3038");
    assert!(!copy.is_sensitive());
    assert!(!button(&widgets, "JSON").is_sensitive());
    assert!(!all.is_sensitive());
    assert!(!paths.is_sensitive());
    assert!(!hosts.is_sensitive());
    press(Key::Return, host_mods);
    hosts.emit_clicked();
    assert!(owns_keyboard(&window));
    query.set_text("host:node-38.example.test");
    assert_visible(1);
    assert!(copy.is_sensitive());
    query.set_text("-port:443,65536");
    assert!(!copy.is_sensitive());
    assert!(!button(&widgets, "JSON").is_sensitive());
    assert!(!all.is_sensitive());
    assert!(!paths.is_sensitive());
    query.set_text("目录：中文* -dir:row 列号：9876");
    assert!(copy.is_sensitive());
    assert_visible(40);
    query.set_text("路径：./历史/* -path:*/diagnostics-39.rs");
    assert!(copy.is_sensitive() && paths.is_sensitive() && dirs.is_sensitive());
    assert!(!hosts.is_sensitive());
    assert_visible(41);
    query.set_text("path:* -路径：「未完成");
    assert!(!copy.is_sensitive() && !paths.is_sensitive() && !dirs.is_sensitive());
    assert!(!locations.is_sensitive());
    assert!(!names.is_sensitive());
    press(Key::l, ModifierType::ALT_MASK);
    press(Key::n, ModifierType::ALT_MASK);
    press(Key::Return, path_mods);
    assert!(owns_keyboard(&window));
    query.set_text("中");
    press(Key::Down, ModifierType::empty());
    assert_visible(41);
    text.emit_by_name::<()>("preedit-changed", &[&"wen"]);
    // A focus transfer may leave the preedit alive in GtkText.
    for (key, mods) in [
        (Key::F5, ModifierType::empty()),
        (Key::_1, ModifierType::ALT_MASK),
        (Key::l, ModifierType::ALT_MASK),
        (Key::n, ModifierType::ALT_MASK),
        (Key::Return, ModifierType::CONTROL_MASK),
        (Key::Return, path_mods),
        (Key::Return, dir_mods),
    ] {
        assert!(copy.grab_focus());
        press(key, mods);
        assert!(text.is_focus());
    }
    list.selected_row().unwrap().emit_activate();
    copy.emit_clicked();
    assert!(paths.grab_focus());
    paths.emit_clicked();
    assert!(text.is_focus());
    assert!(names.grab_focus());
    names.emit_clicked();
    assert!(text.is_focus());
    assert!(dirs.grab_focus());
    dirs.emit_clicked();
    assert!(text.is_focus());
    assert!(locations.grab_focus());
    locations.emit_clicked();
    assert!(text.is_focus());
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
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_eq!(reloads.get(), 1);
    assert_visible(48);
    // An unavailable refresh must immediately retire every old copy target.
    assert!(dirs.is_sensitive());
    press(Key::F5, ModifierType::empty());
    assert_eq!(reloads.get(), 2);
    assert!(!query.has_css_class("error"));
    assert!(!copy.is_sensitive() && !paths.is_sensitive() && !dirs.is_sensitive());
    assert!(!locations.is_sensitive());
    assert!(!names.is_sensitive());
    press(Key::l, ModifierType::ALT_MASK);
    press(Key::n, ModifierType::ALT_MASK);
    locations.emit_clicked();
    press(Key::Return, dir_mods);
    dirs.emit_clicked();
    assert!(owns_keyboard(&window));
    let clipboard = gtk::glib::MainContext::default()
        .block_on(owner.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(clipboard, "untouched");
    press(Key::Escape, ModifierType::empty());
    wait_for("return focus to the opener", || {
        !owns_keyboard(&window)
            && gtk::prelude::RootExt::focus(&window).is_some_and(|w| w.is_ancestor(&owner))
    });
    let reopen = || {
        owner.clipboard().set_text("untouched");
        let mut picker = QuickSelect::new();
        picker.scan(
            "src/a.rs:7 https://site/src/a.rs src/a.rs:9:1 ./b.rs#L2 tests/c.rs:12-16 \
             src/a.rs(9,1) ./b.rs:002 tests/c.rs#L12-L16 \
             ssh://User:secret@SITE:22/repo https://ignored:3000/ \
             https://[::1]:443/?next=secret 192.0.2.7:443 https://site:443/",
        );
        let calls = reloads.clone();
        present(
            &window,
            owner.upcast_ref(),
            Source {
                initial: picker.into(),
                reload: Box::new(move || {
                    calls.set(calls.get() + 1);
                    None
                }),
            },
            bindings.clone(),
        );
        wait_for("reopened picker", || {
            window.visible_dialog().is_some_and(|d| d.is_mapped())
        });
        let picker = window.visible_dialog().unwrap();
        let mut controls = Vec::new();
        descendants(picker.upcast_ref(), &mut controls);
        (picker, controls)
    };
    let assert_closed = |picker: &adw::Dialog, description: &str, expected: &str| {
        wait_for(description, || {
            !owns_keyboard(&window) && picker.parent().is_none()
        });
        let copied = gtk::glib::MainContext::default()
            .block_on(owner.clipboard().read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied, expected);
        assert!(owner.text().is_empty());
        assert_eq!(reloads.get(), 2);
    };
    // A live keybinding reload must take precedence even in an open picker.
    let (picker, _) = reopen();
    let overrides = "quick_select = 'Alt+A'".parse::<toml::Table>().unwrap();
    *bindings.borrow_mut() = KeybindingMap::from_user_overrides(&overrides).unwrap();
    assert!(!dispatch(Key::a, ModifierType::ALT_MASK));
    assert!(owns_keyboard(&window));
    *bindings.borrow_mut() = KeybindingMap::from_defaults();
    press(Key::a, ModifierType::ALT_MASK);
    assert_closed(
        &picker,
        "copy shell arguments",
        "'src/a.rs' './b.rs' 'tests/c.rs'",
    );

    for key in [Some(Key::n), Some(Key::N), None] {
        let (picker, controls) = reopen();
        let entry = controls
            .iter()
            .find_map(|widget| widget.downcast_ref::<gtk::Entry>())
            .unwrap();
        entry.set_text("type:url");
        let action = button(&controls, "Copy file names");
        assert!(!action.is_sensitive());
        press(Key::n, ModifierType::ALT_MASK);
        assert!(owns_keyboard(&window));
        entry.set_text("ext:rs");
        assert!(action.is_sensitive());
        if let Some(key) = key {
            press(key, ModifierType::ALT_MASK);
        } else {
            wait_for("compact file names", || {
                action.is_mapped() && action.width() > 0
            });
            action.emit_clicked();
        }
        assert_closed(&picker, "copy file names", "a.rs\nb.rs\nc.rs");
    }

    // Main Enter intentionally arrives as soon as the dialog maps, before
    // its sheet opens on libadwaita 1.5. Also exercise a fully mapped sheet.
    for (label, mods, filter, expected) in [
        ("Copy paths", path_mods, "", "src/a.rs\n./b.rs\ntests/c.rs"),
        (
            "Copy dirs",
            dir_mods,
            "ext:rs 行号：2,7,14",
            "src\n.\ntests",
        ),
        (
            "Copy hosts",
            host_mods,
            "port:22,443",
            "site\n::1\n192.0.2.7",
        ),
    ] {
        for key in [Some(Key::Return), Some(Key::KP_Enter), Some(Key::d), None] {
            if key == Some(Key::d) && label != "Copy dirs" {
                continue;
            }
            let (picker, controls) = reopen();
            let entry = controls
                .iter()
                .find_map(|w| w.downcast_ref::<gtk::Entry>())
                .unwrap();
            entry.set_text(filter);
            let action = button(&controls, label);
            if key != Some(Key::Return) {
                wait_for(&format!("compact {label} button"), || {
                    picker.current_breakpoint().is_some()
                        && action.is_mapped()
                        && action.is_sensitive()
                        && action.width() > 0
                });
            }
            if let Some(key) = key {
                press(key, mods);
            } else if matches!(label, "Copy hosts" | "Copy dirs") {
                // Keyboard activation belongs to the filter at keypress,
                // even if a new query arrives before a button animation ends.
                assert!(action.grab_focus());
                assert!(gtk::prelude::WidgetExt::activate(action));
                entry.set_text("host:ignored");
            } else {
                action.emit_clicked();
            }
            // A second queued action must not overwrite the first copy.
            button(&controls, "Copy").emit_clicked();
            assert_closed(&picker, &format!("{label} {key:?} closes picker"), expected);
        }
    }
    for key in [Some(Key::l), Some(Key::L), None] {
        let (picker, controls) = reopen();
        let entry = controls
            .iter()
            .find_map(|w| w.downcast_ref::<gtk::Entry>())
            .unwrap();
        entry.set_text("ext:rs line:2,9,14");
        let action = button(&controls, "Copy locations");
        if let Some(key) = key {
            press(key, ModifierType::ALT_MASK);
        } else {
            wait_for("compact locations action", || {
                action.is_mapped() && action.is_sensitive()
            });
            assert!(action.grab_focus());
            assert!(gtk::prelude::WidgetExt::activate(action));
            entry.set_text("type:url");
        }
        assert_closed(
            &picker,
            "copy locations closes picker",
            "src/a.rs:9:1\n./b.rs:2\ntests/c.rs:12-16",
        );
    }
    let (picker, controls) = reopen();
    let entry = controls
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::Entry>())
        .unwrap();
    entry.set_text("去重：路径");
    press(Key::Return, ModifierType::CONTROL_MASK);
    assert_closed(
        &picker,
        "copy the first original result per path",
        "src/a.rs:7\n./b.rs#L2\ntests/c.rs:12-16",
    );

    // The other bulk shortcuts still copy complete URL values.
    for (mods, expected) in [
        (ModifierType::CONTROL_MASK, "https://ignored:3000/"),
        (ModifierType::SHIFT_MASK, r#"["https://ignored:3000/"]"#),
    ] {
        let (picker, controls) = reopen();
        let entry = controls
            .iter()
            .find_map(|w| w.downcast_ref::<gtk::Entry>())
            .unwrap();
        entry.set_text("scheme:https -协议：ssh host:ignored");
        press(Key::Return, mods);
        assert_closed(&picker, "copy original URL closes picker", expected);
    }
    let (picker, controls) = reopen();
    press(Key::Escape, ModifierType::empty());
    button(&controls, "Copy locations").emit_clicked();
    button(&controls, "Copy paths").emit_clicked();
    button(&controls, "Copy dirs").emit_clicked();
    button(&controls, "Copy hosts").emit_clicked();
    let entry = controls
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::Entry>())
        .unwrap();
    entry.emit_by_name::<()>("icon-release", &[&gtk::EntryIconPosition::Secondary]);
    assert_closed(&picker, "early Escape closes picker", "untouched");

    let (picker, controls) = reopen();
    owner.set_visible(false);
    button(&controls, "Copy locations").emit_clicked();
    button(&controls, "Copy paths").emit_clicked();
    button(&controls, "Copy dirs").emit_clicked();
    button(&controls, "Copy hosts").emit_clicked();
    assert_closed(&picker, "hidden owner closes picker", "untouched");
    window.close();
}
