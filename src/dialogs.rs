//! Relm4 components for transient application dialogs.

use adw::prelude::*;
use relm4::adw;
use relm4::gtk::{self, glib};
use relm4::ComponentSender;
use std::cell::Cell;

use crate::{AppModel, AppMsg};

pub(crate) mod ai_chat_store;
pub(crate) mod ai_panel;
pub(crate) mod command_palette;
pub(crate) mod debug_dashboard;
pub(crate) mod remote_picker;
pub(crate) mod settings;
pub(crate) mod tasks_panel;
pub(crate) mod workflow;

/// Close a transient sheet even when Escape or a replacement arrives
/// during presentation. On libadwaita 1.5 the dialog can be mapped before
/// its content. Closing in that gap may leave the sheet visible after
/// `closed`. A frame tick can also precede the child's first map.
pub(crate) fn close_sheet(dialog: &adw::Dialog) {
    let Some(child) = dialog
        .child()
        .filter(|child| dialog.is_mapped() && !child.is_mapped())
    else {
        dialog.force_close();
        return;
    };
    let dialog = dialog.downgrade();
    child.add_tick_callback(move |child, _| {
        if let Some(dialog) = dialog.upgrade() {
            if !dialog.is_mapped() || dialog.child().as_ref() != Some(child) {
                return glib::ControlFlow::Break;
            }
            if !child.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            dialog.force_close();
        }
        glib::ControlFlow::Break
    });
}

// During its first two ticks AdwDialog can own keyboard focus before
// the sheet's children are mapped. GTK visits mapped capture controllers
// but skips the unmapped target. Forward the original event to the focused
// editor only in that gap, retaining its IM context and native bindings.
pub(crate) fn forward_opening_key(controller: &gtk::EventControllerKey) -> bool {
    let Some(dialog) = controller.widget() else {
        return false;
    };
    let Some(focus) = dialog.root().and_then(|r| r.focus()) else {
        return false;
    };
    if focus.is_mapped()
        || !focus.is_ancestor(&dialog)
        // Alt+D can move focus from the search bar to a metadata entry
        // while the rest of the cross-block sheet is still opening.
        || (focus.ancestor(gtk::SearchEntry::static_type()).is_none()
            && focus.ancestor(gtk::Entry::static_type()).is_none())
    {
        return false;
    }
    use gtk::gdk::{EventType, KeyEvent};
    let Some(event) = controller.current_event() else {
        return false;
    };
    // Let the editor and its IM context consume the original key first.
    // Unmapped shortcut controllers can decline editing bindings even
    // when plain text has already reached this same focused GtkText.
    if controller.forward(&focus) {
        return true;
    }
    if event.event_type() != EventType::KeyPress {
        return false;
    }
    let (Some(key), Some(text)) = (
        event.downcast_ref::<KeyEvent>(),
        focus.downcast_ref::<gtk::Text>(),
    ) else {
        return false;
    };
    let modifiers = event.modifier_state() & gtk::accelerator_get_default_mod_mask();
    apply_opening_edit(text, key.keyval(), modifiers)
}

// Only called after the focused, unmapped search editor declined the event.
// Use native actions so GTK owns the selection, clipboard, and word boundaries.
fn apply_opening_edit(
    text: &gtk::Text,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    use gtk::gdk::{Key, ModifierType};
    use gtk::{DeleteType, MovementStep};
    let ctrl = ModifierType::CONTROL_MASK;
    let shift = ModifierType::SHIFT_MASK;
    let extend = modifiers.contains(shift);
    // Keypad navigation uses separate GDK keyvals when Num Lock is off.
    // Leave keypad digits and all composition to the editor's IM context.
    let key = match key {
        Key::KP_Left => Key::Left,
        Key::KP_Right => Key::Right,
        Key::KP_Home => Key::Home,
        Key::KP_End => Key::End,
        Key::KP_Delete => Key::Delete,
        Key::KP_Insert => Key::Insert,
        key => key,
    };
    match key {
        Key::a | Key::A if modifiers == ctrl => text.select_region(0, -1),
        Key::c | Key::C | Key::Insert if modifiers == ctrl => text.emit_copy_clipboard(),
        Key::x | Key::X if modifiers == ctrl => text.emit_cut_clipboard(),
        Key::v | Key::V if modifiers == ctrl => text.emit_paste_clipboard(),
        Key::Insert if modifiers == shift => text.emit_paste_clipboard(),
        Key::Delete if modifiers == shift => text.emit_cut_clipboard(),
        Key::z | Key::Z if modifiers == ctrl || modifiers == (ctrl | shift) => {
            let action = if extend { "text.redo" } else { "text.undo" };
            return text.activate_action(action, None).is_ok();
        }
        Key::BackSpace if modifiers.is_empty() || modifiers == shift => text.emit_backspace(),
        Key::Delete if modifiers.is_empty() => text.emit_delete_from_cursor(DeleteType::Chars, 1),
        Key::BackSpace | Key::Delete if modifiers == ctrl => {
            let direction = if key == Key::BackSpace { -1 } else { 1 };
            text.emit_delete_from_cursor(DeleteType::WordEnds, direction);
        }
        Key::Left | Key::Right if (ctrl | shift).contains(modifiers) => {
            let step = if modifiers.contains(ctrl) {
                MovementStep::Words
            } else {
                MovementStep::VisualPositions
            };
            let direction = if key == Key::Left { -1 } else { 1 };
            text.emit_move_cursor(step, direction, extend);
        }
        // Ctrl+Home/End alone navigate results in the dialog controller.
        Key::Home | Key::End if modifiers == (ctrl | shift) => {
            let direction = if key == Key::Home { -1 } else { 1 };
            text.emit_move_cursor(MovementStep::BufferEnds, direction, true);
        }
        Key::Home | Key::End if shift.contains(modifiers) => {
            let direction = if key == Key::Home { -1 } else { 1 };
            text.emit_move_cursor(MovementStep::DisplayLineEnds, direction, extend);
        }
        _ => return false,
    }
    true
}

fn scroll_row_into_view(
    scroll: &gtk::ScrolledWindow,
    list_box: &gtk::ListBox,
    row: &gtk::ListBoxRow,
) {
    if scroll_allocated_row(scroll, list_box, row) {
        return;
    }

    // Keyboard navigation can select a replacement row before GTK allocates
    // it. Retry after layout while this same row still owns the selection.
    let scroll = scroll.downgrade();
    let row = row.downgrade();
    let before_layout = Cell::new(true);
    list_box.add_tick_callback(move |list_box, _| {
        let (Some(scroll), Some(row)) = (scroll.upgrade(), row.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        if list_box.selected_row().as_ref() != Some(&row) {
            return glib::ControlFlow::Break;
        }
        if scroll_allocated_row(&scroll, list_box, &row) || !before_layout.replace(false) {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn scroll_allocated_row(
    scroll: &gtk::ScrolledWindow,
    list_box: &gtk::ListBox,
    row: &gtk::ListBoxRow,
) -> bool {
    let Some(bounds) = row.compute_bounds(list_box) else {
        return false;
    };
    let adj = scroll.vadjustment();
    if row.height() <= 1 || adj.page_size() <= 0.0 {
        return false;
    }
    let top = f64::from(bounds.y());
    let bottom = f64::from(bounds.y() + bounds.height());
    let view_top = adj.value();
    let view_bottom = view_top + adj.page_size();
    if top < view_top {
        adj.set_value(top);
    } else if bottom > view_bottom {
        adj.set_value((bottom - adj.page_size()).max(adj.lower()));
    }
    true
}

/// Confirm closing a tab/pane that has a running process (ssh, docker, nix
/// develop, …). On confirmation, dispatches `on_confirm` to force the close.
pub(crate) fn confirm_close(
    window: &adw::ApplicationWindow,
    running: &str,
    on_confirm: AppMsg,
    sender: &ComponentSender<AppModel>,
) {
    let body = format!(
        "Running work or unverified shell activity remains here:\n\n{running}\n\nClose anyway?"
    );
    let dialog = adw::AlertDialog::new(Some("Close with running process?"), Some(&body));
    dialog.add_responses(&[("cancel", "Cancel"), ("close", "Close")]);
    dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    {
        let sender = sender.clone();
        dialog.connect_response(None, move |_, resp| {
            if resp == "close" {
                sender.input(on_confirm.clone());
            }
        });
    }
    dialog.present(Some(window));
}
