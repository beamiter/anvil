//! Let the focused search entry handle candidate selection before Find
//! shortcuts navigate the previous query or close the surrounding UI.
use adw::prelude::*;
use relm4::{adw, gtk};
use std::cell::{Cell, RefCell};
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

// A delayed X11 PRIMARY event can collapse a selection made by an early
// Ctrl+A or Shift+Left back to its anchor before the editor maps. Keep the
// user's range until the next forwarded edit or the first map, whichever
// comes first. Mapped editors handle their own selections.
pub(crate) struct OpeningQuery {
    editor: Option<gtk::Text>,
    selection: Rc<Cell<Option<(i32, i32)>>>,
}

impl OpeningQuery {
    pub(crate) fn new(entry: &impl IsA<gtk::Editable>) -> Self {
        let editor = entry.delegate().and_downcast::<gtk::Text>();
        let selection = Rc::new(Cell::new(None));
        if let Some(text) = &editor {
            let changed = selection.clone();
            text.connect_changed(move |_| changed.set(None));
            let focus = selection.clone();
            text.connect_has_focus_notify(move |text| {
                // Before the first map Adwaita can briefly focus the sheet
                // itself. Keep the caret so the next key appends to the prefix.
                if text.is_mapped() && !text.is_focus() {
                    focus.set(None);
                }
            });
            let mapped = selection.clone();
            text.connect_map(move |text| {
                Self::restore(text, mapped.get());
                // The native sheet can grab focus again after mapping. Keep
                // the last opening caret through that grab only. A real edit,
                // focus move or mapped key invalidates the pending restore.
                let mapped = mapped.clone();
                let weak = text.downgrade();
                gtk::glib::idle_add_local_once(move || {
                    if let Some(text) = weak.upgrade() {
                        Self::restore(&text, mapped.take());
                    }
                });
            });
        }
        Self { editor, selection }
    }

    fn restore(text: &gtk::Text, selection: Option<(i32, i32)>) {
        if let Some((anchor, caret)) = selection {
            if !text.is_focus() {
                return;
            }
            // The late grab can still be selecting all or it may already
            // have lost PRIMARY, collapsing that selection to byte zero.
            if anchor == caret
                && text.selection_bound() == 0
                && (text.position() == 0 || text.position() == i32::from(text.text_length()))
            {
                text.set_position(caret);
            } else if text.position() == anchor && text.selection_bound() == anchor {
                text.select_region(anchor, caret);
            }
        }
    }

    pub(crate) fn opening_query_key(&self, forward: impl FnOnce() -> bool) -> bool {
        let Some(text) = self.editor.as_ref().filter(|t| t.is_focus()) else {
            return forward();
        };
        Self::restore(text, self.selection.take());
        if text.is_mapped() {
            return forward();
        }
        let handled = forward();
        if handled {
            self.selection
                .set(Some((text.selection_bound(), text.position())));
        }
        handled
    }
}

/// A cross-block query can receive forwarded input before its first map.
/// Choose the initial sheet before installing the regular selection guard.
pub(crate) fn prepare_search_query(
    dialog: &adw::Dialog,
    owner: &impl IsA<gtk::Widget>,
    entry: &gtk::SearchEntry,
) -> Option<impl Fn(&gtk::EventControllerKey)> {
    let editor = entry.delegate().and_downcast::<gtk::Text>()?;
    // AdwDialog's compact breakpoints swap the floating sheet for a
    // bottom sheet between the first two frames. Start in that mode so
    // GTK cannot select the prefix as it reparents an already active
    // GtkText. A window may be active before its first allocation.
    if owner
        .root()
        .and_downcast::<gtk::Window>()
        .is_some_and(|host| {
            host.width() > 0 && host.height() > 0 && (host.width() <= 450 || host.height() <= 360)
        })
    {
        dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
        let weak = dialog.downgrade();
        // Switching presentation inside the map signal can detach the
        // sheet while GTK is still realizing its children. Hand control
        // back to Adwaita on the first frame after mapping instead.
        editor.add_tick_callback(move |editor, _| {
            if !editor.is_mapped() {
                return gtk::glib::ControlFlow::Continue;
            }
            if let Some(dialog) = weak.upgrade() {
                dialog.set_presentation_mode(adw::DialogPresentationMode::Auto);
            }
            gtk::glib::ControlFlow::Break
        });
    }
    preserve_query_selection(entry)
}

/// Keep the same PRIMARY bytes available while GtkText detaches its live
/// provider. Releasing PRIMARY and reclaiming it can deliver a stale X11
/// SelectionClear after the next map, collapsing the restored selection.
fn hold_primary(
    primary: gtk::gdk::Clipboard,
    owner: &gtk::gdk::ContentProvider,
) -> Option<gtk::glib::WeakRef<gtk::gdk::ContentProvider>> {
    let value = owner.value(String::static_type()).ok()?;
    let hold = gtk::gdk::ContentProvider::for_value(&value);
    primary.set_content(Some(&hold)).ok()?;
    let weak = hold.downgrade();
    // Closing the dialog instead of remapping must not leave a copy
    // behind or clear a newer owner.
    gtk::glib::idle_add_local_once(move || {
        if primary.content().as_ref() == Some(&hold) {
            let _ = primary.set_content(None::<&gtk::gdk::ContentProvider>);
        }
    });
    Some(weak)
}

/// Keep the query and X11 PRIMARY intact when Adwaita moves the editor
/// between a floating dialog and a narrow bottom sheet. Call the returned
/// handler from the dialog's capture controller before dispatching an edit.
pub(crate) fn preserve_query_selection(
    entry: &impl IsA<gtk::Editable>,
) -> Option<impl Fn(&gtk::EventControllerKey)> {
    let editor = entry.delegate().and_downcast::<gtk::Text>()?;
    // When resizing a mapped sheet, unparenting can lose the selection
    // even with a review on top. Preserve the original direction.
    let selection = Rc::new(Cell::new(None));
    let provider = Rc::new(RefCell::new(None));
    editor.connect_unmap({
        let selection = selection.clone();
        let provider = provider.clone();
        move |text| {
            if text.is_focus() || text.selection_bounds().is_some() {
                selection.set(Some((text.selection_bound(), text.position())));
                *provider.borrow_mut() = text.selection_bounds().and_then(|_| {
                    let primary = text.primary_clipboard();
                    let previous = primary.content()?;
                    let temporary = if text.is_focus() && primary.is_local() {
                        hold_primary(primary, &previous)
                    } else {
                        None
                    };
                    Some((previous.downgrade(), temporary))
                });
            }
        }
    });
    // The native focus grab may transiently select all before mapping.
    // Restore an insertion point before GtkText publishes that selection
    // over another application's PRIMARY.
    let keep_caret = {
        let selection = selection.clone();
        move |text: &gtk::Text| {
            let Some((anchor, caret)) = selection.get() else {
                return;
            };
            if anchor == caret
                && !text.is_mapped()
                && text.is_focus()
                && text.selection_bound() == 0
                && text.position() > 0
            {
                text.set_position(caret);
            }
        }
    };
    editor.connect_cursor_position_notify(keep_caret.clone());
    editor.connect_selection_bound_notify(keep_caret);
    let restore = move |text: &gtk::Text| {
        let Some((anchor, caret)) = selection.take() else {
            return;
        };
        let (previous, temporary) = provider
            .take()
            .map(|(owner, hold)| (owner.upgrade(), hold.and_then(|weak| weak.upgrade())))
            .unwrap_or_default();
        // GtkText can keep the old caret's blink tick across unmap.
        // Before forwarding the first edit, let it recheck blinking
        // while unmapped. Collapsing a new selection instead would
        // also change the target of a pending clipboard paste.
        if !text.is_mapped() && anchor == caret {
            text.notify("has-focus");
        }
        let current = (text.selection_bound(), text.position());
        if current == (anchor, caret) || (!text.is_focus() && anchor == caret) {
            return;
        }
        let primary = text.primary_clipboard();
        if anchor != caret
            && (!primary.is_local()
                || primary.content().is_some_and(|p| {
                    Some(&p) != previous.as_ref() && Some(&p) != temporary.as_ref()
                }))
        {
            return;
        }
        text.select_region(anchor, caret);
        // GTK detaches the owning GtkText provider on unrealize, collapsing
        // its selection to the anchor. Only the focused editor reclaims it
        // automatically. Reattach that live provider while a review owns focus.
        if let Some(owner) = previous {
            if current == (anchor, anchor) && primary.is_local() && primary.content() == temporary {
                let _ = primary.set_content(Some(&owner));
            }
        }
    };
    editor.connect_map(restore.clone());
    let editor = editor.downgrade();
    Some(move |controller: &gtk::EventControllerKey| {
        // During a sheet swap GTK can deliver edits before the next
        // map. Restore once so an intentional Ctrl+A survives and mapping
        // cannot rewind the new caret after an edit.
        if let Some(text) = editor.upgrade() {
            if !text.is_mapped()
                && text.is_focus()
                && controller
                    .current_event()
                    .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
                    .is_some_and(|event| !event.is_modifier())
            {
                restore(&text);
            }
        }
    })
}
