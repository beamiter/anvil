//! Copy one side of the active change or the entire comparison.

use super::{
    changes::{all_changes, side_copies, Changes, SideCopy},
    CopyFeedback,
};
use jterm_core::output_compare::OutputComparison;
use relm4::gtk::{
    self,
    gdk::{Key, ModifierType},
    gio,
    prelude::*,
};
use std::{borrow::Cow, cell::Cell, rc::Rc};

pub(super) struct EditCopies {
    all: String,
    sides: [Option<SideCopy>; 2],
}

impl EditCopies {
    // Prepare immutable clipboard data on the comparison worker. Both views
    // share these payloads because folding affects only unchanged lines.
    pub fn prepare(report: &OutputComparison, changes: &Changes) -> Option<Self> {
        let all = all_changes(report, changes)?;
        Some(Self {
            all,
            sides: side_copies(report, changes),
        })
    }
}

pub(super) struct CopyMenu {
    pub button: gtk::MenuButton,
    all: [gio::SimpleAction; 2],
    current: [gio::SimpleAction; 2],
}

impl CopyMenu {
    pub fn new(keys: &gtk::EventControllerKey) -> Self {
        let model = gio::Menu::new();
        let actions = gio::SimpleActionGroup::new();
        let section = |title: &str, items: [(&str, &str, &str); 2]| {
            let menu = gio::Menu::new();
            let pair = items.map(|(name, label, accel)| {
                let action = gio::SimpleAction::new(name, None);
                action.set_enabled(false);
                actions.add_action(&action);
                let item = gio::MenuItem::new(Some(label), Some(&format!("edits.{name}")));
                item.set_attribute_value("accel", Some(&accel.to_variant()));
                menu.append_item(&item);
                action
            });
            model.append_section(Some(title), &menu);
            pair
        };
        let all = section(
            "All changes",
            [
                ("added", "Copy added lines", "<Alt>equal"),
                ("removed", "Copy removed lines", "<Alt>minus"),
            ],
        );
        let current = section(
            "Current change",
            [
                ("current-added", "Copy additions", "<Alt>Right"),
                ("current-removed", "Copy removals", "<Alt>Left"),
            ],
        );
        let button = gtk::MenuButton::new();
        button.set_direction(gtk::ArrowType::Up);
        button.insert_action_group("edits", Some(&actions));
        button.set_menu_model(Some(&model));
        button.set_sensitive(false);
        button.update_property(&[gtk::accessible::Property::Label(
            "Copy added or removed lines",
        )]);
        button.set_tooltip_text(Some(
            "Copy lines without diff markers from the current change (Alt+Right or Alt+Left) or all changes (Alt+= or Alt+-)",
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
                Key::Right | Key::KP_Right if mods == alt => "current-added",
                Key::Left | Key::KP_Left if mods == alt => "current-removed",
                _ => return false.into(),
            };
            actions.activate_action(name, None);
            true.into()
        });
        Self {
            button,
            all,
            current,
        }
    }

    pub fn bind(
        &self,
        change: &gtk::Button,
        all: &gtk::Button,
        feedback: &Rc<CopyFeedback>,
        copies: EditCopies,
    ) -> impl Fn(usize) + 'static {
        let active = Rc::new(Cell::new(0));
        let sides = copies.sides.map(|side| side.map(Rc::new));
        for (i, side) in sides.iter().enumerate() {
            let Some(side) = side else { continue };
            let messages = if i == 0 {
                ["Added lines copied", "Additions in current change copied"]
            } else {
                ["Removed lines copied", "Removals in current change copied"]
            };
            for (action, target, current, message) in [
                (&self.all[i], all, false, messages[0]),
                (&self.current[i], change, true, messages[1]),
            ] {
                let anchor = self.button.downgrade();
                let target = target.clone();
                let feedback = feedback.clone();
                let active = active.clone();
                let side = side.clone();
                action.connect_activate(move |_, _| {
                    let Some(menu) = anchor
                        .upgrade()
                        .filter(|w| w.is_mapped() && w.is_sensitive())
                    else {
                        return;
                    };
                    let text = if current {
                        let Some(text) = side.change(active.get()) else {
                            return;
                        };
                        text
                    } else {
                        Cow::Borrowed(side.all.as_str())
                    };
                    menu.popdown();
                    feedback.copy(&target, &text, message);
                });
            }
            self.all[i].set_enabled(true);
            self.button.set_sensitive(true);
        }
        let feedback = feedback.clone();
        all.connect_clicked(move |button| {
            if button.is_sensitive() && button.is_mapped() {
                feedback.copy(button, &copies.all, "All displayed changes copied");
            }
        });
        all.set_sensitive(true);
        // Update synchronously with F3, even before GTK paints the new highlight.
        let current = self.current.clone();
        move |index| {
            active.set(index);
            for (action, side) in current.iter().zip(&sides) {
                action.set_enabled(side.as_ref().is_some_and(|side| side.has_change(index)));
            }
        }
    }
}
