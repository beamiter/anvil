//! Explicit text-only steering. The draft stays editable until this exact
//! submission is acknowledged. Normal send and its shortcuts stay separate.
use super::{gtk, send_shortcut, ComposerDrafts};
use gtk::prelude::*;
use jterm_core::codex_ide::Snapshot;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const LIMIT: usize = 64 * 1024;
const TIP: &str = "仅把文字补充到正在执行的回合，最多 64 KiB。Ctrl+Enter 不会补充本轮。";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    token: u64,
    thread: String,
    generation: u64,
}

struct Submission {
    target: Target,
    text: String,
    edit: u64,
}

type Submit = dyn Fn(&str, u64, &str) -> bool;

pub(super) struct Control {
    slot: gtk::Box,
    editor: gtk::glib::WeakRef<gtk::TextView>,
    reading: Rc<Cell<bool>>,
    composing: Rc<Cell<bool>>,
    edit: Rc<Cell<u64>>,
    shown: RefCell<Option<Target>>,
    pending: RefCell<Option<Submission>>,
    submit: Box<Submit>,
}

pub(super) fn available(view: &Snapshot) -> Option<u64> {
    if view.running && view.ready && view.approval.is_none() && view.approvals_pending == 0 {
        view.steer_token.filter(|token| *token != 0)
    } else {
        None
    }
}

fn valid(text: &str) -> bool {
    text.len() <= LIMIT && !text.trim().is_empty()
}

impl Control {
    pub(super) fn new(
        slot: &gtk::Box,
        editor: &gtk::TextView,
        reading: &Rc<Cell<bool>>,
        composing: &Rc<Cell<bool>>,
        submit: impl Fn(&str, u64, &str) -> bool + 'static,
    ) -> Rc<Self> {
        slot.set_visible(false);
        slot.set_sensitive(false);
        Rc::new(Self {
            slot: slot.clone(),
            editor: editor.downgrade(),
            reading: reading.clone(),
            composing: composing.clone(),
            edit: Rc::default(),
            shown: RefCell::default(),
            pending: RefCell::default(),
            submit: Box::new(submit),
        })
    }

    pub(super) fn input_changed(&self) {
        self.edit.set(self.edit.get().wrapping_add(1));
    }

    pub(super) fn waiting(&self) -> bool {
        self.pending.borrow().is_some()
    }

    fn can_use(&self, editor: &gtk::TextView) -> bool {
        editor.is_editable()
            && editor.is_sensitive()
            && !self.reading.get()
            && !self.composing.get()
    }

    pub(super) fn sync(&self, text: &str, has_images: bool) {
        if !self.slot.is_visible() {
            return;
        }
        let enabled = self.shown.borrow().is_some()
            && !self.waiting()
            && !has_images
            && valid(text)
            && self
                .editor
                .upgrade()
                .is_some_and(|editor| self.can_use(&editor));
        self.slot.set_sensitive(enabled);
        self.slot.set_tooltip_text(Some(if self.waiting() {
            "正在等待本轮补充确认。草稿可以继续编辑。"
        } else if has_images || self.reading.get() {
            "本轮补充仅支持文字，请先移除附图。"
        } else if text.len() > LIMIT {
            "本轮补充不能超过 64 KiB。"
        } else {
            TIP
        }));
    }

    pub(super) fn reset(&self) {
        self.pending.take();
        self.shown.take();
        self.slot.set_visible(false);
        self.slot.set_sensitive(false);
        if let Some(button) = self.slot.first_child() {
            self.slot.remove(&button);
        }
    }

    // Called after the draft book has reconciled the current thread. A lost
    // token is not an acknowledgment: it can also mean approval or stopping.
    pub(super) fn observe(self: &Rc<Self>, view: &Snapshot, drafts: &ComposerDrafts) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(thread) = view.thread_id.as_deref() else {
            self.reset();
            return;
        };
        let book = drafts.borrow();
        if !book.owns(&view.root, Some(thread)) {
            self.reset();
            return;
        }
        let generation = book.generation();
        let buffer = editor.buffer();
        let same_buffer = book.active.buffer == buffer;
        let no_images = book.active.images.is_empty();
        let sending = book.sending();
        drop(book);
        let pending = self.pending.take();
        if let Some(sent) = pending {
            if sent.target.thread == thread && view.steer_accepted == Some(sent.target.token) {
                if view.ready
                    && self.edit.get() == sent.edit
                    && sent.target.generation == generation
                    && same_buffer
                    && no_images
                    && self.can_use(&editor)
                    && buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), false)
                        .as_str()
                        == sent.text
                {
                    buffer.set_text("");
                }
            } else if view.running
                && sent.target.thread == thread
                && view
                    .steer_token
                    .is_none_or(|token| token == sent.target.token)
            {
                *self.pending.borrow_mut() = Some(sent);
            }
        }
        if !view.running {
            self.reset();
            return;
        }
        let target = available(view)
            .filter(|_| !sending && same_buffer && !self.waiting())
            .map(|token| Target {
                token,
                thread: thread.to_owned(),
                generation,
            });
        self.slot.set_visible(true);
        if target == *self.shown.borrow() && self.slot.first_child().is_some() {
            return;
        }
        // Detach the old button before binding a new token. GTK can emit
        // delayed clicked signals after keyboard activation or pointer down.
        self.slot.set_sensitive(false);
        if let Some(old) = self.slot.first_child() {
            self.slot.remove(&old);
        }
        *self.shown.borrow_mut() = target.clone();
        let button = gtk::Button::with_label("补充本轮");
        button.set_focus_on_click(false);
        self.slot.append(&button);
        let Some(target) = target else { return };
        let armed = self.bind_press(&button);
        let weak = Rc::downgrade(self);
        let drafts = drafts.clone();
        button.connect_clicked(move |button| {
            let Some(control) = weak.upgrade() else {
                return;
            };
            if !button.is_mapped()
                || !button.is_sensitive()
                || !button.is_ancestor(&control.slot)
                || armed
                    .take()
                    .is_some_and(|stamp| stamp != control.edit.get())
                || control.waiting()
                || control.shown.borrow().as_ref() != Some(&target)
            {
                return;
            }
            let Some(editor) = control.editor.upgrade() else {
                return;
            };
            let buffer = editor.buffer();
            let book = drafts.borrow();
            if !control.can_use(&editor)
                || book.sending()
                || !book.active.images.is_empty()
                || book.thread_id() != Some(&target.thread)
                || book.generation() != target.generation
                || book.active.buffer != buffer
            {
                return;
            }
            drop(book);
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let edit = control.edit.get();
            if valid(&text) && (control.submit)(&target.thread, target.token, &text) {
                *control.pending.borrow_mut() = Some(Submission {
                    target: target.clone(),
                    text: text.into(),
                    edit,
                });
                control.slot.set_sensitive(false);
                editor.grab_focus();
            }
        });
    }

    fn bind_press(&self, button: &gtk::Button) -> Rc<Cell<Option<u64>>> {
        let armed = Rc::new(Cell::new(None));
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let stamp = armed.clone();
        let edit = self.edit.clone();
        press.connect_pressed(move |gesture, _, _, _| {
            stamp.set(Some(edit.get()));
            gesture.set_state(gtk::EventSequenceState::Denied);
        });
        button.add_controller(press);
        let stamp = armed.clone();
        let edit = self.edit.clone();
        button.connect_activate(move |_| stamp.set(Some(edit.get())));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(|_, key, _, mods| send_shortcut(key, mods).into());
        button.add_controller(keys);
        armed
    }
}

#[cfg(test)]
mod tests {
    use super::super::drafts;
    use super::*;
    use jterm_core::codex_ide::Attachment;

    #[test]
    fn only_running_unblocked_turns_and_nonempty_utf8_text_can_be_steered() {
        assert!(!valid("  \n"));
        let full = "好".repeat(LIMIT / 3) + "a";
        assert!(valid(&full));
        assert!(!valid(&(full + "a")));
        let mut view = Snapshot {
            ready: true,
            running: true,
            steer_token: Some(5),
            thread_id: Some("t".into()),
            ..Default::default()
        };
        assert_eq!(available(&view), Some(5));
        view.approvals_pending = 1;
        assert_eq!(available(&view), None);
        view.approvals_pending = 0;
        view.running = false;
        assert_eq!(available(&view), None);
        view.running = true;
        view.steer_token = Some(0);
        assert_eq!(available(&view), None);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn steering_rejects_stale_clicks_and_consumes_only_the_matching_untouched_draft() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let editor = gtk::TextView::new();
        let reading = Rc::new(Cell::new(false));
        let composing = Rc::new(Cell::new(false));
        let calls = Rc::new(RefCell::new(Vec::new()));
        let output = calls.clone();
        let control = Control::new(
            &slot,
            &editor,
            &reading,
            &composing,
            move |thread, token, text| {
                assert_eq!(thread, "t");
                output.borrow_mut().push((token, text.to_string()));
                token != 6
            },
        );
        let make = || gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        let book = Rc::new(RefCell::new(drafts::Drafts::new("/test".into(), make())));
        book.borrow_mut().reconcile(
            drafts::Frame {
                thread: Some("t"),
                revision: 1,
                last_user_id: 1,
                finished: false,
            },
            false,
            false,
            make,
        );
        let buffer = book.borrow().active.buffer.clone();
        editor.set_buffer(Some(&buffer));
        let weak = Rc::downgrade(&control);
        buffer.connect_changed(move |_| {
            if let Some(control) = weak.upgrade() {
                control.input_changed();
            }
        });
        row.append(&editor);
        row.append(&slot);
        window.set_child(Some(&row));
        window.present();
        let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let sync = || control.sync(&text(), !book.borrow().active.images.is_empty());
        let apply = |token, steer_accepted| {
            let view = Snapshot {
                root: "/test".into(),
                thread_id: Some("t".into()),
                ready: true,
                running: true,
                steer_token: token,
                steer_accepted,
                ..Default::default()
            };
            control.observe(&view, &book);
            sync();
        };
        let button = || slot.first_child().and_downcast::<gtk::Button>().unwrap();
        apply(Some(1), None);
        assert!(!button().is_sensitive());
        buffer.set_text("只检查边界");
        sync();
        let retired = button();
        retired.emit_activate();
        buffer.set_text("已修改");
        retired.emit_clicked();
        assert!(calls.borrow().is_empty());
        buffer.set_text("只检查边界");
        apply(Some(2), None);
        retired.emit_clicked();
        assert!(calls.borrow().is_empty());
        reading.set(true);
        sync();
        assert!(!button().is_sensitive());
        reading.set(false);
        composing.set(true);
        sync();
        assert!(!button().is_sensitive());
        composing.set(false);
        book.borrow_mut()
            .active
            .images
            .push(Attachment::File("a.png".into()));
        sync();
        assert!(!button().is_sensitive());
        book.borrow_mut().active.images.clear();
        sync();
        button().emit_clicked();
        button().emit_clicked();
        assert_eq!(*calls.borrow(), vec![(2, "只检查边界".to_owned())]);
        apply(None, None);
        assert!(control.waiting());
        assert_eq!(text(), "只检查边界");
        buffer.set_text("新草稿");
        apply(Some(3), Some(2));
        assert_eq!(text(), "新草稿");
        button().emit_clicked();
        apply(Some(4), Some(3));
        assert!(text().is_empty());
        buffer.set_text("保留");
        sync();
        button().emit_clicked();
        book.borrow_mut()
            .active
            .images
            .push(Attachment::File("b.png".into()));
        apply(Some(5), Some(4));
        assert_eq!(text(), "保留");
        book.borrow_mut().active.images.clear();
        sync();
        button().emit_clicked();
        apply(Some(6), None);
        assert!(!control.waiting());
        assert_eq!(text(), "保留");
        button().emit_clicked();
        assert!(!control.waiting());
        assert_eq!(text(), "保留");
        apply(Some(7), None);
        button().emit_clicked();
        buffer.set_text("先编辑");
        buffer.set_text("保留");
        apply(Some(8), Some(7));
        assert_eq!(text(), "保留");

        button().emit_clicked();
        control.observe(
            &Snapshot {
                root: "/test".into(),
                thread_id: Some("t".into()),
                ready: true,
                ..Default::default()
            },
            &book,
        );
        assert!(!control.waiting());
        assert!(!slot.is_visible());
        assert_eq!(text(), "保留");
        apply(Some(9), None);
        button().emit_clicked();
        assert!(control.waiting());
        control.reset(); // Local interrupt was queued before the next poll.
        control.observe(
            &Snapshot {
                root: "/test".into(),
                thread_id: Some("t".into()),
                ready: true,
                steer_accepted: Some(9),
                ..Default::default()
            },
            &book,
        );
        assert_eq!(text(), "保留");

        apply(Some(10), None);
        button().emit_clicked();
        control.observe(
            &Snapshot {
                root: "/test".into(),
                thread_id: Some("other".into()),
                ready: true,
                steer_accepted: Some(10),
                ..Default::default()
            },
            &book,
        );
        assert!(!slot.is_visible());
        assert_eq!(text(), "保留");
        window.close();
    }
}
