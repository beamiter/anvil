//! Preserve the order of local keystrokes and asynchronous clipboard reads.
//! A ticket owns a position, not a second PTY writer. Delivery still passes
//! through the pane's original paste policy and accepted-input observers.

use gtk::{gio, glib, prelude::*};
use relm4::gtk;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

const MAX_READS: usize = 8;
const MAX_STEPS: usize = 512;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const READ_LIMIT: Duration = Duration::from_secs(3);
const TIMEOUT: &str = "Clipboard read timed out. Pending input was cancelled.";
const FULL: &str = "Clipboard input queue full. Pending input was cancelled.";

type Delivery = Box<dyn FnOnce() -> bool>;

#[derive(Clone, Copy)]
enum Key {
    Press(u32),
    Repeat(u32),
    Release(u32, bool),
}

#[derive(Clone, Copy)]
struct Event {
    generation: u64,
    key: Key,
}

// The shared pane considers a deferred PTY write accepted. Mirror physical
// presses only once the real writer has accepted them, so a failed read
// cannot orphan a modifier or leak a rejected key's later release.
#[derive(Default)]
struct Keyboard {
    owner: Option<Box<dyn Fn() -> Option<u64>>>,
    controllers: Vec<glib::WeakRef<gtk::EventControllerKey>>,
    held: Vec<u32>,
    generation: Option<u64>,
}

impl Keyboard {
    fn current(&self) -> Option<u64> {
        self.owner.as_ref()?()
    }

    fn event(&self, bytes: &[u8]) -> Option<Event> {
        use gtk::gdk;
        let generation = self.current()?;
        let event = self.controllers.iter().find_map(|controller| {
            controller
                .upgrade()?
                .current_event()?
                .downcast::<gdk::KeyEvent>()
                .ok()
        })?;
        let code = event.keycode();
        let key = match event.event_type() {
            gdk::EventType::KeyPress if kitty_phase(bytes) == Some(b'2') => Key::Repeat(code),
            gdk::EventType::KeyPress => Key::Press(code),
            // An IM may also commit text while filtering a key release. Only
            // an actual Kitty release from this GTK event can survive failure.
            gdk::EventType::KeyRelease if kitty_phase(bytes) == Some(b'3') => Key::Release(
                code,
                matches!(
                    event.keyval(),
                    gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter
                ),
            ),
            _ => return None,
        };
        Some(Event { generation, key })
    }

    fn allow(&mut self, event: Event) -> bool {
        if self.current() != Some(event.generation) {
            return false;
        }
        if self.generation != Some(event.generation) {
            self.held.clear();
            self.generation = Some(event.generation);
        }
        match event.key {
            Key::Press(_) => true,
            Key::Repeat(code) => self.held.contains(&code),
            Key::Release(code, _) => {
                let Some(index) = self.held.iter().position(|&held| held == code) else {
                    return false;
                };
                self.held.swap_remove(index);
                true
            }
        }
    }
}

fn kitty_phase(bytes: &[u8]) -> Option<u8> {
    let [0x1b, b'[', body @ .., b'A'..=b'Z' | b'u' | b'~'] = bytes else {
        return None;
    };
    let mut fields = body.split(|&b| b == b';');
    let identity = fields.next()?;
    let [modifiers @ .., b':', phase] = fields.next()? else {
        return None;
    };
    if identity.is_empty()
        || !identity.iter().all(|b| b.is_ascii_digit() || *b == b':')
        || modifiers.is_empty()
        || !modifiers.iter().all(u8::is_ascii_digit)
        || (*phase == b'3' && fields.next().is_some())
    {
        return None;
    }
    Some(*phase)
}

enum Step {
    Reading(gio::Cancellable),
    Ready(usize, Option<Event>, Delivery),
}

#[derive(Default)]
struct Queue {
    steps: VecDeque<Step>,
    bytes: usize,
    draining: bool,
    keyboard: Keyboard,
}

#[derive(Clone, Default)]
pub(super) struct PasteOrder(Rc<RefCell<Queue>>);

impl PasteOrder {
    pub(super) fn watch<P: jterm_gtk_view::Pty>(
        &self,
        terminal: &Rc<jterm_gtk_view::EmbeddedTerminal<P>>,
    ) {
        let controllers = terminal.pane().screen().observe_controllers();
        let order = Rc::downgrade(&self.0);
        terminal
            .pane()
            .screen()
            .connect_has_focus_notify(move |screen| {
                if !screen.has_focus() {
                    if let Some(queue) = order.upgrade() {
                        queue.borrow_mut().keyboard.held.clear();
                    }
                }
            });
        let mut queue = self.0.borrow_mut();
        queue.keyboard.controllers = (0..controllers.n_items())
            .filter_map(|i| {
                controllers
                    .item(i)?
                    .downcast::<gtk::EventControllerKey>()
                    .ok()
                    .map(|c| c.downgrade())
            })
            .collect();
        let terminal = Rc::downgrade(terminal);
        queue.keyboard.owner = Some(Box::new(move || {
            let terminal = terminal.upgrade()?;
            let pane = terminal.pane();
            let screen = pane.screen();
            let (flags, generation) = terminal.inspect(|t| t.keyboard_report_state());
            (flags & 2 != 0 && pane.view_is_attached() && screen.is_mapped() && screen.has_focus())
                .then_some(generation)
        }));
    }

    pub(super) fn pending(&self) -> bool {
        let queue = self.0.borrow();
        queue.draining || !queue.steps.is_empty()
    }

    pub(super) fn cancel(&self) {
        let steps = {
            let mut queue = self.0.borrow_mut();
            queue.bytes = 0;
            std::mem::take(&mut queue.steps)
        };
        // A cancellation or a delivery can synchronously re-enter the pane.
        for step in steps {
            if let Step::Reading(request) = step {
                request.cancel();
            }
        }
    }

    // Keep only genuine release reports. Admission below still requires an
    // accepted press in this pane and this keyboard generation.
    fn reject(&self) {
        let mut queue = self.0.borrow_mut();
        let mut cancelled = Vec::new();
        let mut bytes = 0;
        queue.steps.retain(|step| match step {
            Step::Ready(
                len,
                Some(Event {
                    key: Key::Release(_, false),
                    ..
                }),
                _,
            ) => {
                bytes += len;
                true
            }
            Step::Reading(ticket) => {
                cancelled.push(ticket.clone());
                false
            }
            _ => false,
        });
        queue.bytes = bytes;
        drop(queue);
        for ticket in cancelled {
            ticket.cancel();
        }
        self.drain();
    }

    fn deliver(&self, event: Option<Event>, send: impl FnOnce() -> bool) -> bool {
        if event.is_some_and(|key| !self.0.borrow_mut().keyboard.allow(key)) {
            return true;
        }
        if !send() {
            return false;
        }
        if let Some(Event {
            key: Key::Press(code),
            generation,
        }) = event
        {
            let keyboard = &mut self.0.borrow_mut().keyboard;
            if keyboard.generation == Some(generation) && !keyboard.held.contains(&code) {
                keyboard.held.push(code);
            }
        }
        true
    }

    pub(super) fn write_key(
        &self,
        bytes: &[u8],
        send: impl FnOnce(&[u8], bool) -> Result<(), String> + 'static,
    ) -> Result<(), String> {
        let event = self.0.borrow().keyboard.event(bytes);
        if !self.pending() {
            let mut result = Ok(());
            self.deliver(event, || {
                result = send(bytes, false);
                result.is_ok()
            });
            return result;
        }
        let bytes = bytes.to_vec();
        self.enqueue(bytes.len(), event, move || send(&bytes, true).is_ok())
    }

    fn reserve(&self) -> Result<gio::Cancellable, &'static str> {
        let mut queue = self.0.borrow_mut();
        if queue.steps.len() >= MAX_STEPS
            || queue
                .steps
                .iter()
                .filter(|s| matches!(s, Step::Reading(_)))
                .count()
                >= MAX_READS
        {
            drop(queue);
            self.reject();
            return Err(FULL);
        }
        let request = gio::Cancellable::new();
        queue.steps.push_back(Step::Reading(request.clone()));
        Ok(request)
    }

    #[cfg(test)]
    fn defer(&self, len: usize, deliver: impl FnOnce() -> bool + 'static) -> Result<(), String> {
        self.enqueue(len, None, deliver)
    }

    fn enqueue(
        &self,
        len: usize,
        event: Option<Event>,
        deliver: impl FnOnce() -> bool + 'static,
    ) -> Result<(), String> {
        let mut queue = self.0.borrow_mut();
        if queue.steps.len() >= MAX_STEPS || len > MAX_BYTES - queue.bytes {
            drop(queue);
            self.reject();
            return Err(FULL.into());
        }
        queue.bytes += len;
        queue
            .steps
            .push_back(Step::Ready(len, event, Box::new(deliver)));
        drop(queue);
        self.drain();
        Ok(())
    }

    fn complete(
        &self,
        request: &gio::Cancellable,
        len: usize,
        deliver: Delivery,
    ) -> Result<(), &'static str> {
        let mut queue = self.0.borrow_mut();
        let Some(index) = queue
            .steps
            .iter()
            .position(|step| matches!(step, Step::Reading(ticket) if ticket == request))
        else {
            // A callback from a previous attachment cannot consume a new ticket.
            return Ok(());
        };
        if len > MAX_BYTES - queue.bytes {
            drop(queue);
            self.reject();
            return Err(FULL);
        }
        queue.bytes += len;
        queue.steps[index] = Step::Ready(len, None, deliver);
        drop(queue);
        self.drain();
        Ok(())
    }

    fn drain(&self) {
        let mut queue = self.0.borrow_mut();
        if queue.draining {
            return;
        }
        queue.draining = true;
        while matches!(queue.steps.front(), Some(Step::Ready(..))) {
            let Some(Step::Ready(len, event, deliver)) = queue.steps.pop_front() else {
                unreachable!()
            };
            queue.bytes -= len;
            drop(queue);
            // Never send a waiting Enter after a failed paste or a rejected key.
            if !self.deliver(event, deliver) {
                self.reject();
            }
            queue = self.0.borrow_mut();
        }
        queue.draining = false;
    }

    pub(super) fn read(
        &self,
        widget: &impl IsA<gtk::Widget>,
        notify: Rc<dyn Fn(&str)>,
        deliver: impl FnOnce(Result<Option<glib::GString>, glib::Error>) -> bool + 'static,
    ) {
        let widget = widget.as_ref();
        if !widget.is_mapped() {
            return;
        }
        let request = match self.reserve() {
            Ok(request) => request,
            Err(error) => return notify(error),
        };
        let order = self.clone();
        let unmap = widget.connect_unmap(move |_| order.cancel());
        let order = self.clone();
        let focus = widget.connect_has_focus_notify(move |widget| {
            if !widget.has_focus() {
                order.cancel();
            }
        });
        let deadline = Instant::now() + READ_LIMIT;
        let timer = Rc::new(Cell::new(None));
        let timeout = timer.clone();
        let order = self.clone();
        let ticket = request.clone();
        let warn = notify.clone();
        timer.set(Some(glib::timeout_add_local_once(READ_LIMIT, move || {
            timeout.take();
            if !ticket.is_cancelled() {
                order.reject();
                warn(TIMEOUT);
            }
        })));
        let origin = widget.downgrade();
        let order = self.clone();
        let ticket = request.clone();
        widget
            .clipboard()
            .read_text_async(Some(&request), move |result| {
                if let Some(id) = timer.take() {
                    id.remove();
                }
                if let Some(widget) = origin.upgrade() {
                    widget.disconnect(unmap);
                    widget.disconnect(focus);
                }
                if ticket.is_cancelled() {
                    return;
                }
                // GTK may dispatch a ready read before an overdue timeout.
                if Instant::now() >= deadline {
                    order.reject();
                    notify(TIMEOUT);
                    return;
                }
                let len = result
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .map_or(0, |text| text.len());
                let send = Box::new(move || {
                    origin.upgrade().is_some_and(|widget| widget.is_mapped()) && deliver(result)
                });
                if let Err(error) = order.complete(&ticket, len, send) {
                    notify(error);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(key: Key) -> Option<Event> {
        Some(Event { generation: 1, key })
    }

    #[test]
    fn failed_paste_releases_only_prior_accepted_keys_once() {
        let order = PasteOrder::default();
        order.0.borrow_mut().keyboard.owner = Some(Box::new(|| Some(1)));
        let received = Rc::new(RefCell::new(Vec::new()));
        let write = |bytes: &'static [u8]| -> Delivery {
            let received = received.clone();
            Box::new(move || {
                received.borrow_mut().extend_from_slice(bytes);
                true
            })
        };
        assert!(order.deliver(event(Key::Press(37)), write(b"\x1b[57442;5u")));
        assert!(order.deliver(event(Key::Press(50)), write(b"\x1b[57441;6u")));
        assert!(!order.deliver(event(Key::Press(99)), || false));
        let first = order.reserve().unwrap();
        order
            .enqueue(1, event(Key::Press(55)), || panic!("V"))
            .unwrap();
        order
            .enqueue(1, event(Key::Release(55, false)), || panic!("V up"))
            .unwrap();
        order
            .enqueue(1, event(Key::Release(50, false)), write(b"\x1b[57441;5:3u"))
            .unwrap();
        let second = order.reserve().unwrap();
        order
            .enqueue(1, event(Key::Release(37, false)), write(b"\x1b[57442;1:3u"))
            .unwrap();
        order
            .enqueue(1, event(Key::Release(37, false)), || {
                panic!("duplicate Ctrl up")
            })
            .unwrap();
        order
            .enqueue(1, event(Key::Release(99, false)), || {
                panic!("refused press")
            })
            .unwrap();
        order
            .enqueue(1, event(Key::Press(36)), || panic!("Return"))
            .unwrap();
        order
            .enqueue(1, event(Key::Release(36, true)), || panic!("Return up"))
            .unwrap();
        order.complete(&first, 0, Box::new(|| false)).unwrap();
        assert!(second.is_cancelled());
        assert!(order.deliver(event(Key::Release(36, true)), || panic!("late Return up")));
        assert_eq!(
            &*received.borrow(),
            b"\x1b[57442;5u\x1b[57441;6u\x1b[57441;5:3u\x1b[57442;1:3u"
        );
        assert!(!order.pending());
        assert_eq!(order.0.borrow().bytes, 0);
    }

    #[test]
    fn released_keys_require_the_original_generation_and_pane() {
        for owner in [None, Some(2), Some(1)] {
            let order = PasteOrder::default();
            let generation = Rc::new(Cell::new(Some(1)));
            let current = generation.clone();
            order.0.borrow_mut().keyboard.owner = Some(Box::new(move || current.get()));
            let first = order.reserve().unwrap();
            order.enqueue(1, event(Key::Press(50)), || true).unwrap();
            let second = order.reserve().unwrap();
            let released = Rc::new(Cell::new(false));
            let sent = released.clone();
            order
                .enqueue(1, event(Key::Release(50, false)), move || {
                    sent.set(true);
                    true
                })
                .unwrap();
            order.complete(&first, 1, Box::new(|| true)).unwrap();
            generation.set(owner);
            order.complete(&second, 0, Box::new(|| false)).unwrap();
            assert_eq!(released.get(), owner == Some(1));
        }
        assert_eq!(kitty_phase(b"\x1b[57442;1:3u"), Some(b'3'));
        assert_eq!(kitty_phase(b"\x1b[97:65;2:2;65u"), Some(b'2'));
        assert_eq!(kitty_phase(b"\x1b[57442;1:3u\r"), None);
        assert_eq!(kitty_phase(b"\x1b[57442;1:3;13u"), None);
    }

    #[test]
    fn reversed_reads_preserve_interleaved_keys_and_observers() {
        let order = PasteOrder::default();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let action = |value| -> Delivery {
            let calls = calls.clone();
            Box::new(move || {
                calls.borrow_mut().push(value);
                true
            })
        };
        let first = order.reserve().unwrap();
        order.defer(1, action("a")).unwrap();
        let second = order.reserve().unwrap();
        order.defer(1, action("z")).unwrap();
        order.complete(&second, 3, action("二")).unwrap();
        assert!(calls.borrow().is_empty());
        order.complete(&first, 3, action("一")).unwrap();
        assert_eq!(*calls.borrow(), ["一", "a", "二", "z"]);
        assert!(!order.pending());
        assert_eq!(order.0.borrow().bytes, 0);
    }

    #[test]
    fn cancellation_and_rejection_discard_suffix_and_ignore_stale_callbacks() {
        let order = PasteOrder::default();
        let stale = order.reserve().unwrap();
        order.defer(1, || panic!("stale Enter")).unwrap();
        order.cancel();
        assert!(stale.is_cancelled());
        let first = order.reserve().unwrap();
        let second = order.reserve().unwrap();
        order
            .complete(&stale, 1, Box::new(|| panic!("stale callback")))
            .unwrap();
        order.defer(1, || panic!("Enter after refusal")).unwrap();
        order.complete(&first, 1, Box::new(|| false)).unwrap();
        assert!(!order.pending());
        assert!(second.is_cancelled());
    }

    #[test]
    fn delivery_is_reentrant_and_queue_limits_reset_cleanly() {
        let order = PasteOrder::default();
        let first = order.reserve().unwrap();
        let nested = order.clone();
        order
            .complete(
                &first,
                1,
                Box::new(move || {
                    nested.defer(1, || true).unwrap();
                    true
                }),
            )
            .unwrap();
        assert!(!order.pending());
        let next = order.reserve().unwrap();
        order.defer(MAX_BYTES, || panic!("overflowed")).unwrap();
        assert!(order.complete(&next, 1, Box::new(|| false)).is_err());
        assert!(!order.pending());
        for _ in 0..MAX_READS {
            order.reserve().unwrap();
        }
        assert!(order.reserve().is_err());
        assert!(!order.pending());
        order.reserve().unwrap();
        for _ in 1..MAX_STEPS {
            order.defer(0, || false).unwrap();
        }
        assert!(order.defer(0, || false).is_err());
        assert!(!order.pending());
    }
}
