//! Copy the added or removed lines across the displayed comparison.
//! The menu and its shortcuts activate the same two local actions.

use super::{
    changes::{all_changes, side_changes, Changes},
    CopyFeedback,
};
use jterm_core::output_compare::OutputComparison;
use relm4::gtk::{
    self,
    gdk::{Key, ModifierType},
    gio,
    prelude::*,
};
use std::rc::Rc;

pub(super) struct EditCopies {
    all: String,
    added: Option<String>,
    removed: Option<String>,
}

impl EditCopies {
    // Prepare immutable clipboard data on the comparison worker. Both views
    // share these payloads because folding affects only unchanged lines.
    pub fn prepare(report: &OutputComparison, changes: &Changes) -> Option<Self> {
        let all = all_changes(report, changes)?;
        let [added, removed] = side_changes(report, changes);
        Some(Self {
            all,
            added,
            removed,
        })
    }
}

pub(super) struct CopyMenu {
    pub button: gtk::MenuButton,
    added: gio::SimpleAction,
    removed: gio::SimpleAction,
}

impl CopyMenu {
    pub fn new(keys: &gtk::EventControllerKey) -> Self {
        let model = gio::Menu::new();
        let actions = gio::SimpleActionGroup::new();
        let item = |name: &str, label: &str, accel: &str| {
            let action = gio::SimpleAction::new(name, None);
            action.set_enabled(false);
            actions.add_action(&action);
            let item = gio::MenuItem::new(Some(label), Some(&format!("edits.{name}")));
            item.set_attribute_value("accel", Some(&accel.to_variant()));
            model.append_item(&item);
            action
        };
        let added = item("added", "Copy added lines", "<Alt>equal");
        let removed = item("removed", "Copy removed lines", "<Alt>minus");
        let button = gtk::MenuButton::new();
        button.set_direction(gtk::ArrowType::Up);
        button.insert_action_group("edits", Some(&actions));
        button.set_menu_model(Some(&model));
        button.set_sensitive(false);
        button.update_property(&[gtk::accessible::Property::Label(
            "Copy added or removed lines",
        )]);
        button.set_tooltip_text(Some(
            "Copy added lines (Alt+=) or removed lines (Alt+-) without diff markers",
        ));
        keys.connect_key_pressed(move |_, key, _, state| {
            let mods = state & gtk::accelerator_get_default_mod_mask();
            // Producing +, = or - may itself require Shift on this layout.
            let alt = ModifierType::ALT_MASK;
            if mods != alt && mods != (alt | ModifierType::SHIFT_MASK) {
                return false.into();
            }
            let name = match key {
                Key::plus | Key::equal => "added",
                Key::minus => "removed",
                Key::KP_Add if mods == alt => "added",
                Key::KP_Subtract if mods == alt => "removed",
                _ => return false.into(),
            };
            actions.activate_action(name, None);
            true.into()
        });
        Self {
            button,
            added,
            removed,
        }
    }

    pub fn bind(&self, all: &gtk::Button, feedback: &Rc<CopyFeedback>, copies: EditCopies) {
        for (action, text, message) in [
            (&self.added, copies.added, "Added lines copied"),
            (&self.removed, copies.removed, "Removed lines copied"),
        ] {
            let Some(text) = text else { continue };
            let anchor = self.button.downgrade();
            let all = all.clone();
            let feedback = feedback.clone();
            action.connect_activate(move |_, _| {
                let Some(menu) = anchor
                    .upgrade()
                    .filter(|w| w.is_mapped() && w.is_sensitive())
                else {
                    return;
                };
                menu.popdown();
                feedback.copy(&all, &text, message);
            });
            action.set_enabled(true);
            self.button.set_sensitive(true);
        }
        let feedback = feedback.clone();
        all.connect_clicked(move |button| {
            if button.is_sensitive() && button.is_mapped() {
                feedback.copy(button, &copies.all, "All displayed changes copied");
            }
        });
        all.set_sensitive(true);
    }
}
