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
