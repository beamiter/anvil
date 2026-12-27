//! Keep keyboard and accessibility activation in order with other actions.
//! GtkButton normally schedules clicked after an animation, before ordinary
//! activate handlers run. A changing selection can then retarget a copy,
//! and a delayed reset or filter can overtake edits. Pointer clicks are unchanged.

use gtk::{glib, prelude::*};
use relm4::gtk;

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;

    fn activate_now(button: &gtk::Button) {
        if button.is_mapped() && button.is_sensitive() {
            button.emit_clicked();
        }
    }

    #[derive(Default)]
    pub struct ImmediateButton;

    #[glib::object_subclass]
    impl ObjectSubclass for ImmediateButton {
        const NAME: &'static str = "AnvilImmediateButton";
        type Type = super::ImmediateButton;
        type ParentType = gtk::Button;
    }

    impl ObjectImpl for ImmediateButton {}
    impl WidgetImpl for ImmediateButton {}
    impl ButtonImpl for ImmediateButton {
        fn activate(&self) {
            activate_now(self.obj().upcast_ref());
        }
    }

    #[derive(Default)]
    pub struct ImmediateToggleButton;

    #[glib::object_subclass]
    impl ObjectSubclass for ImmediateToggleButton {
        const NAME: &'static str = "AnvilImmediateToggleButton";
        type Type = super::ImmediateToggleButton;
        type ParentType = gtk::ToggleButton;
    }

    impl ObjectImpl for ImmediateToggleButton {}
    impl WidgetImpl for ImmediateToggleButton {}
    impl ToggleButtonImpl for ImmediateToggleButton {}
    impl ButtonImpl for ImmediateToggleButton {
        fn activate(&self) {
            // Keep GtkToggleButton's native clicked -> toggled ordering.
            activate_now(self.obj().upcast_ref());
        }
    }
}

glib::wrapper! {
    pub struct ImmediateButton(ObjectSubclass<imp::ImmediateButton>)
        @extends gtk::Button, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
}

glib::wrapper! {
    pub struct ImmediateToggleButton(ObjectSubclass<imp::ImmediateToggleButton>)
        @extends gtk::ToggleButton, gtk::Button, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
}

pub(crate) fn toggle() -> gtk::ToggleButton {
    glib::Object::new::<ImmediateToggleButton>().upcast()
}

pub(crate) fn with_label(label: &str) -> gtk::Button {
    let button = glib::Object::new::<ImmediateButton>();
    button.set_label(label);
    button.upcast()
}

pub(crate) fn from_icon_name(name: &str) -> gtk::Button {
    let button = glib::Object::new::<ImmediateButton>();
    button.set_icon_name(name);
    button.upcast()
}
