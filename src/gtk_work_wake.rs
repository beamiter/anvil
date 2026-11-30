//! Coalesced GTK main-loop wakes from the transport and native widget events.
use super::gtk::glib::{self, ControlFlow, SourceId};
use std::{
    cell::RefCell,
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub(super) struct WakeSender(Option<Arc<UnixDatagram>>);

impl WakeSender {
    pub fn notify(&self) {
        if let Some(socket) = &self.0 {
            // A full queue already guarantees an imminent main-loop wake.
            let _ = socket.send(&[1]);
        }
    }
}

pub(super) fn channel() -> (WakeSender, Option<UnixDatagram>) {
    let pair = (|| {
        let (send, receive) = UnixDatagram::pair().ok()?;
        send.set_nonblocking(true).ok()?;
        receive.set_nonblocking(true).ok()?;
        Some((send, receive))
    })();
    match pair {
        Some((send, receive)) => (WakeSender(Some(Arc::new(send))), Some(receive)),
        None => (WakeSender::default(), None),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn install(
    sender: WakeSender,
    receiver: Option<UnixDatagram>,
    mut step: impl FnMut() -> ControlFlow + 'static,
    next: impl Fn() -> Instant + 'static,
) {
    let Some(receiver) = receiver else {
        glib::timeout_add_local(Duration::from_millis(50), step);
        return;
    };
    let alarm = Rc::new(RefCell::new(Option::<SourceId>::None));
    let initial = sender.clone();
    crate::pty::unix_fd_add_local(receiver.as_raw_fd(), move || {
        // Bound draining so motion and input bursts cannot monopolize GTK.
        for _ in 0..64 {
            if receiver.recv(&mut [0; 1]).is_err() {
                break;
            }
        }
        if let Some(id) = alarm.borrow_mut().take() {
            id.remove();
        }
        if step() == ControlFlow::Break {
            return false;
        }
        let delay = next()
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let slot = alarm.clone();
        let sender = sender.clone();
        let id = glib::timeout_add_local_once(delay, move || {
            slot.borrow_mut().take();
            sender.notify();
        });
        *alarm.borrow_mut() = Some(id);
        true
    });
    initial.notify();
}

#[cfg(not(target_os = "linux"))]
pub(super) fn install(
    _sender: WakeSender,
    _receiver: Option<UnixDatagram>,
    step: impl FnMut() -> ControlFlow + 'static,
    _next: impl Fn() -> Instant + 'static,
) {
    glib::timeout_add_local(Duration::from_millis(50), step);
}
