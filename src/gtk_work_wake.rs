//! Coalesced GTK main-loop wakes from the transport and native widget events.
use super::gtk::glib::{self, ControlFlow, SourceId};
use std::{
    cell::RefCell,
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub(super) struct WakeSender(Option<Arc<WakeEdge>>);

struct WakeEdge {
    socket: UnixDatagram,
    queued: AtomicBool,
}

impl WakeSender {
    pub fn notify(&self) {
        let Some(edge) = &self.0 else { return };
        if !edge.queued.swap(true, Ordering::AcqRel)
            && edge
                .socket
                .send(&[1])
                .is_err_and(|error| error.kind() != std::io::ErrorKind::WouldBlock)
        {
            edge.queued.store(false, Ordering::Release);
        }
    }

    #[cfg(target_os = "linux")]
    fn receive(&self, socket: &UnixDatagram) -> std::io::Result<usize> {
        let received = socket.recv(&mut [0; 1]);
        if let Some(edge) = &self.0 {
            // Consume the edge before checking the input state. An event
            // posted during the step can then queue the next wake.
            edge.queued.swap(false, Ordering::AcqRel);
        }
        received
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
        Some((socket, receive)) => (
            WakeSender(Some(Arc::new(WakeEdge {
                socket,
                queued: AtomicBool::new(false),
            }))),
            Some(receive),
        ),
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
        let _ = sender.receive(&receiver);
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_burst_queues_one_wake_and_the_next_event_rearms_it() {
        let (sender, receiver) = channel();
        let receiver = receiver.unwrap();
        for _ in 0..128 {
            sender.notify();
        }
        assert_eq!(sender.receive(&receiver).unwrap(), 1);
        assert_eq!(
            receiver.recv(&mut [0; 1]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        sender.notify();
        assert_eq!(receiver.recv(&mut [0; 1]).unwrap(), 1);
    }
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
