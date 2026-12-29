//! Read-only view of one completed record's bounded output snapshot.
//!
//! Retention and the snapshot payload live in `block_view::find`; this module
//! only presents them through a GTK dialog while keeping the Relm4 app model
//! backend-neutral, the same split `cross_block_search` uses. Deliberately not
//! a terminal surface — nothing here replays bytes or accepts input.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use std::cell::RefCell;
use std::rc::Rc;

use crate::block_view::{RecordSnapshotView, TermView};

const DIALOG_TITLE: &str = "Output Snapshot";

/// Reported when the record no longer retains a snapshot: the global budget
/// can evict one between navigation and presentation, and an empty pane would
/// claim the command produced no output.
pub(super) const UNAVAILABLE_NOTICE: &str = "This record's output snapshot is no longer retained.";

/// Present the record's retained snapshot, returning the notice to report when
/// there is nothing to present.
pub(super) fn present(
    view: &Rc<TermView>,
    dialog_slot: &Rc<RefCell<Option<adw::Dialog>>>,
    record_id: u64,
) -> Option<&'static str> {
    let Some(snapshot) = view.record_snapshot_view(record_id) else {
        return Some(UNAVAILABLE_NOTICE);
    };
    present_snapshot(&view.widget(), dialog_slot, &snapshot);
    None
}

fn present_snapshot(
    parent: &gtk::Widget,
    dialog_slot: &Rc<RefCell<Option<adw::Dialog>>>,
    snapshot: &RecordSnapshotView,
) {
    // End the borrow first. A fully open dialog may emit closed synchronously.
    let open_dialog = dialog_slot.take();
    if let Some(open) = open_dialog {
        crate::dialogs::close_sheet(&open);
    }

    let dialog = adw::Dialog::builder()
        .title(DIALOG_TITLE)
        .width_request(260)
        .height_request(260)
        .content_width(640)
        .content_height(480)
        .build();
    dialog.add_css_class("workspace-dialog");
    let header_bar = adw::HeaderBar::new();

    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(12);
    body.set_margin_bottom(12);

    if !snapshot.cmd.is_empty() {
        let command = gtk::Label::new(Some(&snapshot.cmd));
        command.set_xalign(0.0);
        command.set_wrap(true);
        command.set_selectable(true);
        command.add_css_class("monospace");
        body.append(&command);
    }

    let status = gtk::Label::new(Some(&snapshot.status_line()));
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    body.append(&status);

    if let Some(note) = snapshot.truncation_note() {
        let note_label = gtk::Label::new(Some(&note));
        note_label.set_xalign(0.0);
        note_label.add_css_class("dim-label");
        body.append(&note_label);
    }

    #[cfg(anvil_shared_terminal)]
    body.append(jterm_gtk_view::DocumentView::new(&snapshot.output).widget());

    #[cfg(not(anvil_shared_terminal))]
    {
        let text = gtk::TextView::new();
        text.buffer().set_text(&snapshot.output);
        text.set_editable(false);
        text.set_cursor_visible(false);
        text.set_monospace(true);
        text.set_left_margin(8);
        text.set_right_margin(8);
        text.set_top_margin(8);
        text.set_bottom_margin(8);
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&text)
            .build();
        body.append(&scrolled);
    }

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&body));
    dialog.set_child(Some(&toolbar_view));

    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_name(Some("anvil-output-snapshot"));
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    key_controller.connect_key_pressed(|controller, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            if let Some(dialog) = controller.widget().and_downcast::<adw::Dialog>() {
                crate::dialogs::close_sheet(&dialog);
                return gtk::glib::Propagation::Stop;
            }
        }
        gtk::glib::Propagation::Proceed
    });
    dialog.add_controller(key_controller);

    // Destroying the host can unroot a sheet without emitting closed. An
    // earlier sheet can also finish closing after its replacement is visible.
    let slot = Rc::downgrade(dialog_slot);
    let release = move |dialog: &adw::Dialog| {
        if let Some(slot) = slot.upgrade() {
            if slot.borrow().as_ref() == Some(dialog) {
                slot.take();
            }
        }
    };
    dialog.connect_closed(release.clone());
    dialog.connect_root_notify(move |dialog| {
        if dialog.root().is_none() {
            release(dialog);
        }
    });

    *dialog_slot.borrow_mut() = Some(dialog.clone());
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires a GTK display"]
    fn snapshot_dialog_releases_on_close_replacement_and_host_teardown() {
        #[track_caller]
        fn wait(ready: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "snapshot dialog did not settle");
                if !gtk::glib::MainContext::default().iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }

        adw::init().unwrap();
        let host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let window = adw::Window::builder()
            .default_width(820)
            .default_height(610)
            .content(&host)
            .build();
        window.present();
        wait(|| host.is_mapped());
        let slot = Rc::new(RefCell::new(None));
        let open = |slot: &Rc<RefCell<Option<adw::Dialog>>>| {
            let snapshot = RecordSnapshotView {
                cmd: "example".into(),
                exit_code: Some(0),
                duration_ms: None,
                is_background: false,
                output: "snapshot output".into(),
                truncated: false,
            };
            present_snapshot(host.upcast_ref(), slot, &snapshot);
            slot.borrow().as_ref().unwrap().clone()
        };

        // Replace the first sheet before it has had a frame to open.
        let old = open(&slot);
        let current = open(&slot);
        wait(|| current.child().is_some_and(|child| child.is_mapped()));
        // Simulate a late signal even with animations disabled.
        old.emit_by_name::<()>("closed", &[]);
        assert_eq!(slot.borrow().as_ref(), Some(&current));
        let old_ref = old.downgrade();
        drop(old);
        wait(|| old_ref.upgrade().is_none());

        let controllers = current.observe_controllers();
        let keys = (0..controllers.n_items())
            .find_map(|index| {
                controllers
                    .item(index)
                    .and_downcast::<gtk::EventControllerKey>()
                    .filter(|ctrl| ctrl.name().as_deref() == Some("anvil-output-snapshot"))
            })
            .unwrap();
        assert!(keys.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Escape,
                &0u32,
                &gtk::gdk::ModifierType::empty()
            ]
        ));
        let closed_ref = current.downgrade();
        drop((current, controllers, keys));
        wait(|| slot.borrow().is_none() && closed_ref.upgrade().is_none());

        // Dropping the pane must release its slot even if the host survives.
        let owner = Rc::new(RefCell::new(None));
        let owner_ref = Rc::downgrade(&owner);
        let abandoned = open(&owner).downgrade();
        drop(owner);
        assert!(owner_ref.upgrade().is_none());

        let last = open(&slot);
        wait(|| last.child().is_some_and(|child| child.is_mapped()));
        let last_ref = last.downgrade();
        drop(last);
        window.destroy();
        drop(window);
        wait(|| {
            slot.borrow().is_none() && last_ref.upgrade().is_none() && abandoned.upgrade().is_none()
        });
    }
}
