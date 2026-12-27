//! Let the focused search entry handle candidate selection before Find
//! shortcuts navigate the previous query or close the surrounding UI.
use gtk::prelude::*;
use relm4::gtk;
use std::rc::Rc;

/// Track the preedit owner weakly. A controller can outlive its entry and
/// must retain neither the widget nor any uncommitted text.
#[derive(Clone, Default)]
pub(crate) struct FindInput(Rc<gtk::glib::WeakRef<gtk::Text>>);

impl FindInput {
    pub(crate) fn bind(&self, entry: &impl IsA<gtk::Editable>) {
        if let Some(text) = entry.delegate().and_downcast::<gtk::Text>() {
            let active = self.clone();
            text.connect_preedit_changed(move |text, value| {
                active.0.set((!value.is_empty()).then_some(text));
            });
            // GtkText may keep a pending commit across unmap. Cancel it in
            // the delegate's own IM context so the first key after reopening
            // cannot insert a candidate from the previous search.
            let active = self.clone();
            text.connect_unmap(move |_| active.cancel_preedit());
        }
    }

    /// Also used when a new document reuses an already mapped editor.
    pub(crate) fn cancel_preedit(&self) {
        let Some(text) = self.0.upgrade() else {
            return;
        };
        self.0.set(None);
        let controllers = text.observe_controllers();
        for index in 0..controllers.n_items() {
            if let Some(im) = controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()
                .and_then(|keys| keys.im_context())
            {
                im.reset();
            }
        }
    }

    /// A pointer press may move focus to a button without ending preedit.
    /// Keep a copy action from using results for the previous filter.
    pub(crate) fn resume_preedit(&self) -> bool {
        let Some(text) = self.0.upgrade() else {
            return false;
        };
        if !text.is_focus() {
            text.grab_focus_without_selecting();
        }
        true
    }

    pub(crate) fn composing(&self) -> bool {
        // A temporary focus change can leave preedit alive in GtkText.
        // Let other controls handle their own Escape and navigation keys.
        self.0.upgrade().is_some_and(|text| text.is_focus())
    }
}
