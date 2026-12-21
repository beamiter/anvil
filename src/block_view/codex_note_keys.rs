//! Keep Escape repeats inside the note editor. Dismissing on key-down
//! would send subsequent repeats to the running turn's interrupt shortcut.
use super::super::{gtk, shortcut_modifiers};
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    Idle,
    InputMethod,
    DismissOnRelease,
}

impl Escape {
    fn press(self, consumed: impl FnOnce() -> bool) -> Self {
        if self != Self::Idle {
            self
        } else if consumed() {
            Self::InputMethod
        } else {
            Self::DismissOnRelease
        }
    }
}

pub(super) fn install(input: &gtk::TextView, buttons: &gtk::Box, menu: &gtk::MenuButton) {
    let composing = Rc::new(Cell::new(false));
    let active = composing.clone();
    input.connect_preedit_changed(move |_, text| active.set(!text.is_empty()));

    for target in [input.upcast_ref::<gtk::Widget>(), buttons.upcast_ref()] {
        let held = Rc::new(Cell::new(Escape::Idle));
        let reset = held.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| reset.set(Escape::Idle));
        target.add_controller(focus);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pressed = held.clone();
        let composing = composing.clone();
        keys.connect_key_pressed(move |controller, key, _, mods| {
            if key != gtk::gdk::Key::Escape || !shortcut_modifiers(mods).is_empty() {
                return gtk::glib::Propagation::Proceed;
            }
            let action = pressed.get().press(|| {
                let Some(editor) = controller.widget().and_downcast::<gtk::TextView>() else {
                    return false;
                };
                // Filtering the event can end composition synchronously.
                let before = composing.get();
                let handled = controller
                    .current_event()
                    .is_some_and(|event| editor.im_context_filter_keypress(&event));
                before || handled || composing.get()
            });
            pressed.set(action);
            gtk::glib::Propagation::Stop
        });
        let menu = menu.downgrade();
        keys.connect_key_released(move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape && held.take() == Escape::DismissOnRelease {
                if let Some(menu) = menu.upgrade() {
                    menu.popdown();
                }
            }
        });
        target.add_controller(keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_composition_consumes_the_whole_press_until_release() {
        let held = Cell::new(Escape::Idle);
        held.set(held.get().press(|| true));
        assert_eq!(held.get().press(|| false), Escape::InputMethod);
        assert_eq!(held.take(), Escape::InputMethod);
        held.set(held.get().press(|| false));
        assert_eq!(
            held.get().press(|| panic!("repeat")),
            Escape::DismissOnRelease
        );
        assert_eq!(held.take(), Escape::DismissOnRelease);
        assert_eq!(held.take(), Escape::Idle);
    }
}
