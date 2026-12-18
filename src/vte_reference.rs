use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(anvil_legacy_renderer)]
use unicode_width::UnicodeWidthStr;
#[cfg(anvil_legacy_renderer)]
use vte4::{Format, Terminal, TerminalExt};

#[cfg(anvil_legacy_renderer)]
use jterm_core::link::{
    detect_delimited_references, detect_explicit_file_references_with_wrapping, DelimitedReference,
};

use relm4::gtk as gtk4;

#[cfg(anvil_legacy_renderer)]
const CONTEXT_ROWS: i64 = 7;

#[cfg(anvil_legacy_renderer)]
fn rows(terminal: &Terminal, first: i64, last: i64) -> Vec<String> {
    (first..=last)
        .map(|row| {
            terminal
                .text_range_format(Format::Text, row, 0, row, terminal.column_count())
                .0
                .map_or_else(String::new, |text| text.to_string())
        })
        .collect()
}

#[cfg(anvil_legacy_renderer)]
fn soft_wraps_at(terminal: &Terminal, first: i64, selected: usize, rows: &[&str]) -> Vec<bool> {
    let mut soft_wraps = vec![false; rows.len()];
    let columns = terminal.column_count();
    let joins = |index: usize| {
        let left = rows[index];
        let right = rows[index + 1];
        if left.is_empty() || right.is_empty() {
            return false;
        }
        let row = first + index as i64;
        // VTE omits a line feed in a pair range only at an actual soft wrap.
        // Require exact bytes so spacing or a synthetic margin cannot alter the path.
        terminal
            .text_range_format(Format::Text, row, 0, row + 1, columns)
            .0
            .is_some_and(|pair| pair.strip_prefix(left) == Some(right))
    };
    for index in (0..selected).rev() {
        if !joins(index) {
            break;
        }
        soft_wraps[index] = true;
    }
    for (index, wrapped) in soft_wraps
        .iter_mut()
        .enumerate()
        .take(rows.len().saturating_sub(1))
        .skip(selected)
    {
        if !joins(index) {
            break;
        }
        *wrapped = true;
    }
    soft_wraps
}

#[cfg(anvil_legacy_renderer)]
pub(crate) fn hit(terminal: &Terminal, x: f64, y: f64) -> Option<DelimitedReference> {
    let border = terminal.border();
    let (left, top) = border.map_or((0.0, 0.0), |border| {
        (f64::from(border.left()), f64::from(border.top()))
    });
    let dx = (x - left) / terminal.char_width().max(1) as f64;
    let dy = (y - top) / terminal.char_height().max(1) as f64;
    if dx < 0.0
        || dx >= terminal.column_count() as f64
        || dy < 0.0
        || dy >= terminal.row_count() as f64
    {
        return None;
    }
    let adjustment = terminal.vadjustment()?;
    let row = (adjustment.value() + dy).floor() as i64;
    let first = (row - CONTEXT_ROWS).max(adjustment.lower() as i64);
    let last = (row + CONTEXT_ROWS).min(adjustment.upper().ceil() as i64 - 1);
    let lines = rows(terminal, first, last);
    let selected_row = usize::try_from(row - first).ok()?;
    lines.get(selected_row)?;
    let col = dx.floor() as usize;
    let rows: Vec<_> = lines.iter().map(String::as_str).collect();
    let contains_click = |reference: &DelimitedReference| {
        reference.spans.iter().any(|(row, bytes)| {
            *row == selected_row
                && (lines[*row][..bytes.start].width()..lines[*row][..bytes.end].width())
                    .contains(&col)
        })
    };
    if rows
        .iter()
        .any(|row| row.contains(['"', '\'', '`', '「', '“', '<']))
    {
        let soft_wraps = soft_wraps_at(terminal, first, selected_row, &rows);
        if soft_wraps.contains(&true) {
            if let Some(reference) =
                detect_explicit_file_references_with_wrapping(&rows, &soft_wraps)
                    .into_iter()
                    .find(&contains_click)
            {
                return Some(reference);
            }
        }
    }
    detect_delimited_references(&rows)
        .into_iter()
        .find(contains_click)
}

#[cfg(anvil_legacy_renderer)]
pub(crate) fn web_match(terminal: &Terminal, x: f64, y: f64) -> Option<String> {
    if let Some(reference) = hit(terminal, x, y) {
        return (reference.web && !reference.blocked).then_some(reference.target);
    }
    let text = terminal.check_match_at(x, y).0?;
    let mut url: &str = text.as_str();
    if url.ends_with(')') {
        let opens = url.bytes().filter(|&byte| byte == b'(').count();
        let closes = url.bytes().filter(|&byte| byte == b')').count();
        let trailing = url.bytes().rev().take_while(|&byte| byte == b')').count();
        url = &url[..url.len() - closes.saturating_sub(opens).min(trailing)];
    }
    Some(
        url.trim_end_matches(['.', ',', ';', '!', '"', '\''])
            .to_owned(),
    )
}

#[cfg(anvil_legacy_renderer)]
pub(crate) fn selected_text(terminal: &Terminal) -> Option<String> {
    // VTE owns selection boundaries and genuine soft-wrap handling. In
    // particular, do not trim or join hard-line fragments into another name.
    terminal
        .text_selected(Format::Text)
        .map(|text| text.to_string())
}

#[cfg(anvil_legacy_renderer)]
pub(crate) fn copy_selection(terminal: &Terminal) {
    if let Some(text) = selected_text(terminal) {
        terminal.clipboard().set_text(&text);
    }
}

pub(crate) fn ctrl_only_modifiers(state: gtk4::gdk::ModifierType) -> bool {
    use gtk4::gdk::ModifierType as M;
    state.contains(M::CONTROL_MASK)
        && !state
            .intersects(M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK | M::HYPER_MASK | M::META_MASK)
}

fn ctrl_state_after_key(
    state: gtk4::gdk::ModifierType,
    keyval: gtk4::gdk::Key,
    pressed: bool,
) -> gtk4::gdk::ModifierType {
    use gtk4::gdk::{Key, ModifierType as M};
    if matches!(keyval, Key::Control_L | Key::Control_R) {
        if pressed {
            state | M::CONTROL_MASK
        } else {
            state - M::CONTROL_MASK
        }
    } else {
        state
    }
}

/// Keep native drag selection available. Activation requires a release over
/// the same target, on the same widget, without crossing the drag threshold.
pub(crate) fn click<T: PartialEq + 'static>(
    widget: &impl IsA<gtk4::Widget>,
    hit: impl Fn(f64, f64) -> Option<T> + 'static,
    activate: impl Fn(T) + 'static,
) {
    let gesture = gtk4::GestureClick::new();
    gesture.set_button(1);
    gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let pending = Rc::new(RefCell::new(None));
    let hit = Rc::new(hit);
    let press = pending.clone();
    let press_hit = hit.clone();
    gesture.connect_pressed(move |gesture, count, x, y| {
        let ctrl = ctrl_only_modifiers(gesture.current_event_state());
        let target = (count == 1 && ctrl).then(|| press_hit(x, y)).flatten();
        gesture.set_state(if target.is_some() {
            gtk4::EventSequenceState::Claimed
        } else {
            gtk4::EventSequenceState::Denied
        });
        *press.borrow_mut() = target.map(|target| (x, y, target));
    });
    let stopped = pending.clone();
    gesture.connect_stopped(move |_| {
        stopped.borrow_mut().take();
    });
    let cancelled = pending.clone();
    gesture.connect_cancel(move |_, _| {
        cancelled.borrow_mut().take();
    });
    gesture.connect_released(move |gesture, count, x, y| {
        let Some((px, py, target)) = pending.borrow_mut().take() else {
            return;
        };
        if count == 1
            && (x - px).hypot(y - py) <= 4.0
            && hit(x, y).is_some_and(|current| current == target)
        {
            activate(target);
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        }
    });
    widget.add_controller(gesture);
}

/// Show a pointer cursor and preview hint only while Ctrl is held over a
/// previewable file reference. Plain hover never alters the terminal cursor.
pub(crate) fn install_ctrl_hover(
    widget: &impl IsA<gtk4::Widget>,
    hit: impl Fn(f64, f64) -> Option<(gtk4::Widget, String)> + 'static,
) {
    use gtk4::gdk::{EventType, KeyEvent};

    struct HoverState {
        widget: gtk4::glib::WeakRef<gtk4::Widget>,
        previous_tooltip: Option<gtk4::glib::GString>,
        label: String,
    }

    let clear_hover = |active: &RefCell<Option<HoverState>>| {
        if let Some(prev) = active.borrow_mut().take() {
            if let Some(w) = prev.widget.upgrade() {
                w.set_cursor_from_name(None);
                w.set_tooltip_text(prev.previous_tooltip.as_deref());
            }
        }
    };

    let observer = gtk4::EventControllerLegacy::new();
    observer.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let root = widget.as_ref().downgrade();
    let last_point = std::cell::Cell::new(None::<(f64, f64)>);
    let active = RefCell::new(None::<HoverState>);
    let hit = Rc::new(hit);
    observer.connect_event(move |_, event| {
        let update = |ctrl_only: bool, pt: Option<(f64, f64)>| {
            let matched = ctrl_only
                .then_some(pt)
                .flatten()
                .and_then(|(x, y)| hit(x, y));
            match matched {
                Some((target, label)) => {
                    let same = active.borrow().as_ref().is_some_and(|state| {
                        state.widget.upgrade().as_ref() == Some(&target) && state.label == label
                    });
                    if !same {
                        clear_hover(&active);
                        let previous_tooltip = target.tooltip_text();
                        target.set_cursor_from_name(Some("pointer"));
                        target.set_tooltip_text(Some(&format!("Ctrl+Click to preview {label}")));
                        *active.borrow_mut() = Some(HoverState {
                            widget: target.downgrade(),
                            previous_tooltip,
                            label,
                        });
                    }
                }
                None => clear_hover(&active),
            }
        };
        match event.event_type() {
            EventType::MotionNotify => {
                let pt = root.upgrade().and_then(|root| event_point(&root, event));
                last_point.set(pt);
                update(ctrl_only_modifiers(event.modifier_state()), pt);
            }
            EventType::KeyPress | EventType::KeyRelease => {
                if let Some(key) = event.downcast_ref::<KeyEvent>() {
                    let pressed = event.event_type() == EventType::KeyPress;
                    let next_state =
                        ctrl_state_after_key(event.modifier_state(), key.keyval(), pressed);
                    update(ctrl_only_modifiers(next_state), last_point.get());
                }
            }
            EventType::LeaveNotify | EventType::GrabBroken | EventType::FocusChange => {
                last_point.set(None);
                clear_hover(&active);
            }
            _ => {}
        }
        gtk4::glib::Propagation::Proceed
    });
    widget.add_controller(observer);
}

pub(crate) fn event_point(widget: &gtk4::Widget, event: &gtk4::gdk::Event) -> Option<(f64, f64)> {
    let (x, y) = event.position()?;
    let native = widget.native()?;
    if event.surface() != native.surface() {
        return None;
    }
    let (dx, dy) = native.surface_transform();
    native
        .dynamic_cast::<gtk4::Widget>()
        .ok()?
        .compute_point(
            widget,
            &gtk4::graphene::Point::new((x - dx) as f32, (y - dy) as f32),
        )
        .map(|point| (f64::from(point.x()), f64::from(point.y())))
}

#[cfg(anvil_legacy_renderer)]
pub(crate) fn install_hover(terminal: &Terminal) {
    terminal.set_word_char_exceptions("-_./~:+?&=#%@");
    let motion = gtk4::EventControllerMotion::new();
    let custom = Rc::new(std::cell::Cell::new(false));
    let previous = custom.clone();
    let weak = terminal.downgrade();
    motion.connect_motion(move |controller, x, y| {
        let Some(terminal) = weak.upgrade() else {
            return;
        };
        let ctrl_only = ctrl_only_modifiers(controller.current_event_state());
        let matched = ctrl_only
            && terminal.check_hyperlink_at(x, y).is_none()
            && hit(&terminal, x, y).is_some_and(|reference| {
                !reference.blocked
                    && (!reference.web || jterm_core::link::is_openable_url(&reference.target))
            });
        if matched != previous.replace(matched) {
            terminal.set_cursor_from_name(matched.then_some("pointer"));
        }
    });
    let weak = terminal.downgrade();
    motion.connect_leave(move |_| {
        if custom.replace(false) {
            if let Some(terminal) = weak.upgrade() {
                terminal.set_cursor_from_name(None);
            }
        }
    });
    terminal.add_controller(motion);
}

#[cfg(all(test, anvil_vte_oracle))]
mod tests {
    use super::*;

    fn settle() {
        let context = gtk4::glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(180);
        while std::time::Instant::now() < deadline {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "requires an isolated X11 display"]
    fn mapped_url_rows_cannot_retarget_the_origin_or_bypass_osc8() {
        gtk4::init().expect("isolated display is required");
        let terminal = Terminal::new();
        // Match production live/block VTE construction: OSC8 is opt-in,
        // independent of installing the plain-text URL matcher below.
        terminal.set_allow_hyperlink(true);
        terminal.set_size(80, 4);
        crate::block_view::add_url_match_regex(&terminal);
        let window = gtk4::Window::new();
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed(b"(https://safe. \r\n example/path)\r\n");
        settle();
        let border = terminal.border();
        let (left, top) = border.map_or((0.0, 0.0), |b| (f64::from(b.left()), f64::from(b.top())));
        let at = |row: f64, col: f64| {
            (
                left + (col + 0.5) * terminal.char_width() as f64,
                top + (row + 0.5) * terminal.char_height() as f64,
            )
        };
        for (row, col) in [(0.0, 5.0), (1.0, 4.0)] {
            let (x, y) = at(row, col);
            let reference = hit(&terminal, x, y).expect("must reserve both URL fragments");
            assert!(reference.web && reference.blocked);
            assert!(web_match(&terminal, x, y).is_none());
            assert!(crate::terminal::url::openable_link_at(&terminal, x, y).is_none());
        }
        terminal.select_all();
        let native = terminal.text_selected(Format::Text).unwrap().to_string();
        assert!(native.contains('\n'));
        assert_eq!(selected_text(&terminal), Some(native));
        terminal.unselect_all();
        terminal.feed(b"\x1b[2J\x1b[H(https://safe.example/path)\r\n");
        settle();
        let (x, y) = at(0.0, 5.0);
        assert_eq!(
            crate::terminal::url::openable_link_at(&terminal, x, y).as_deref(),
            Some("https://safe.example/path")
        );
        // Explicit targets retain priority, even over an ambiguous visible label.
        terminal.feed(b"\x1b[2J\x1b[H\x1b]8;;https://explicit.example/target\x1b\\(https://safe. \r\n example/path)\x1b]8;;\x1b\\\r\n");
        settle();
        assert_eq!(
            crate::terminal::url::openable_link_at(&terminal, x, y).as_deref(),
            Some("https://explicit.example/target")
        );
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated X11 display and xdotool"]
    fn mapped_vte_blocks_ambiguous_paths_and_preserves_native_selection() {
        let exercise_pointer = true;
        if gtk4::init().is_err() {
            assert!(!exercise_pointer, "pointer test requires an X11 display");
            return;
        }
        let terminal = Terminal::new();
        terminal.set_size(80, 4);
        let window = gtk4::Window::new();
        window.set_decorated(false);
        window.set_title(Some("jterm-wrapped-reference-test"));
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed("路线图 (/tmp/中 文/PMG-SOTA-\r\n    roadmap.canvas.tsx) \r\n".as_bytes());
        settle();
        let border = terminal.border();
        let (left, top) = border.map_or((0.0, 0.0), |border| {
            (f64::from(border.left()), f64::from(border.top()))
        });
        let hit_col = |row: f64, col: f64| {
            hit(
                &terminal,
                left + (col + 0.5) * terminal.char_width() as f64,
                top + (row + 0.5) * terminal.char_height() as f64,
            )
            .filter(|reference| !reference.blocked)
            .map(|reference| reference.target)
        };
        let expected = Some("/tmp/中 文/PMG-SOTA-roadmap.canvas.tsx".into());
        assert_eq!(hit_col(0.0, 12.0), None);
        assert_eq!(hit_col(1.0, 8.0), None);
        assert_eq!(hit_col(1.0, 2.0), None);
        // Positive control: the identical exact target on one physical row is
        // still available. Keep the same click coordinates for the OS fixture.
        terminal
            .feed("\x1b[2J\x1b[H\r\n    (/tmp/中 文/PMG-SOTA-roadmap.canvas.tsx) \r\n".as_bytes());
        settle();
        assert_eq!(hit_col(1.0, 8.0), expected);
        if exercise_pointer {
            let target = Rc::new(RefCell::new(None));
            let activated = target.clone();
            let weak = terminal.downgrade();
            click(
                &terminal,
                move |x, y| {
                    hit(&weak.upgrade()?, x, y)
                        .filter(|reference| !reference.blocked)
                        .map(|reference| reference.target)
                },
                move |path| *activated.borrow_mut() = Some(path),
            );
            let xdotool = |args: &[&str]| {
                let output = std::process::Command::new("xdotool")
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{args:?}: {output:?}");
                String::from_utf8(output.stdout).unwrap()
            };
            let id = xdotool(&["search", "--name", "^jterm-wrapped-reference-test$"]);
            let id = id.lines().next().unwrap();
            xdotool(&["windowfocus", id]);
            settle();
            let x = (left + 8.5 * terminal.char_width() as f64)
                .floor()
                .to_string();
            let y = (top + 1.5 * terminal.char_height() as f64)
                .floor()
                .to_string();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &x,
                &y,
                "keydown",
                "Control_L",
                "mousedown",
                "1",
            ]);
            settle();
            assert!(target.borrow().is_none());
            xdotool(&["mouseup", "1", "keyup", "Control_L"]);
            settle();
            assert_eq!(target.borrow_mut().take(), expected);
            std::thread::sleep(std::time::Duration::from_millis(300));
            xdotool(&[
                "keydown",
                "Control_L",
                "mousedown",
                "1",
                "mousemove_relative",
                "50",
                "0",
                "mouseup",
                "1",
                "keyup",
                "Control_L",
            ]);
            settle();
            assert!(target.borrow().is_none());

            // Hard-line whitespace remains native selection data, never a
            // synthesized no-space path. No blocked region may activate.
            terminal.feed(
                "\x1b[2J\x1b[H路线图 (/tmp/中 文/PMG-SOTA- \r\n    roadmap.canvas.tsx) \r\n"
                    .as_bytes(),
            );
            settle();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &x,
                &y,
                "keydown",
                "Control_L",
                "mousedown",
                "1",
                "mouseup",
                "1",
                "keyup",
                "Control_L",
            ]);
            settle();
            assert!(target.borrow().is_none());
            let start_x = (left + 8.1 * terminal.char_width() as f64)
                .ceil()
                .to_string();
            let start_y = (top + 0.5 * terminal.char_height() as f64)
                .floor()
                .to_string();
            let end_x = (left + 21.9 * terminal.char_width() as f64)
                .floor()
                .to_string();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &start_x,
                &start_y,
                "mousedown",
                "1",
            ]);
            settle();
            xdotool(&["mousemove", "--window", id, &end_x, &y]);
            settle();
            xdotool(&["mouseup", "1"]);
            settle();
            let native = terminal
                .text_selected(Format::Text)
                .expect("drag must select native text")
                .to_string();
            assert!(
                native.contains('\n'),
                "fixture must select both hard lines: {native:?}"
            );
            assert_eq!(
                selected_text(&terminal),
                Some(native),
                "selection must remain exactly VTE-owned"
            );
        }
        window.close();
    }
}

#[cfg(test)]
mod ctrl_hover_tests {
    use super::{ctrl_only_modifiers, ctrl_state_after_key};
    use relm4::gtk::gdk::{Key, ModifierType as M};

    #[test]
    fn preview_requires_ctrl_only_modifiers() {
        assert!(!ctrl_only_modifiers(M::empty()));
        assert!(ctrl_only_modifiers(M::CONTROL_MASK));
        assert!(!ctrl_only_modifiers(M::CONTROL_MASK | M::SHIFT_MASK));
        assert!(!ctrl_only_modifiers(M::CONTROL_MASK | M::ALT_MASK));
        assert!(!ctrl_only_modifiers(M::SHIFT_MASK));
    }

    #[test]
    fn ctrl_key_transitions_toggle_hover_modifier_state() {
        let held = ctrl_state_after_key(M::empty(), Key::Control_L, true);
        assert!(ctrl_only_modifiers(held));
        let released = ctrl_state_after_key(held, Key::Control_L, false);
        assert!(!ctrl_only_modifiers(released));
        let other = ctrl_state_after_key(M::empty(), Key::a, true);
        assert!(!ctrl_only_modifiers(other));
    }
}
