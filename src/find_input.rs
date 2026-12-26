//! Let the focused search entry handle candidate selection before Find
//! shortcuts navigate the previous query or close the surrounding UI.
use gtk::prelude::*;
use relm4::gtk;
use std::{cell::Cell, rc::Rc};

/// One flag per entry. Controllers may outlive the entry, so they must
/// retain neither the GTK widget nor any of the uncommitted text.
#[derive(Clone, Default)]
pub(crate) struct FindInput(Rc<Cell<bool>>);

impl FindInput {
    pub(crate) fn bind(&self, entry: &impl IsA<gtk::Editable>) {
        if let Some(text) = entry.delegate().and_downcast::<gtk::Text>() {
            let active = self.clone();
            text.connect_preedit_changed(move |_, value| active.0.set(!value.is_empty()));
            // A hidden search field may be reused without receiving a final
            // empty preedit from the old input context.
            let active = self.clone();
            text.connect_unmap(move |_| active.0.set(false));
        }
    }

    pub(crate) fn composing(&self) -> bool {
        self.0.get()
    }
}
