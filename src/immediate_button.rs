//! Keep keyboard and accessibility activation in order with other actions.
//! GtkButton normally schedules clicked after an animation, before ordinary
//! activate handlers run. A changing selection can then retarget a copy or
//! let an older request overwrite the clipboard. Pointer clicks are unchanged.

use gtk::{glib, prelude::*};
use relm4::gtk;

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;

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
            let button = self.obj();
            if button.is_mapped() && button.is_sensitive() {
                button.emit_clicked();
            }
        }
    }
}

glib::wrapper! {
    pub struct ImmediateButton(ObjectSubclass<imp::ImmediateButton>)
        @extends gtk::Button, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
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
