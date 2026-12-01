//! Register a terminal's real native toplevel on its toolkit-owned connection.
use companion_protocol::valid_wayland_owner_challenge;
use std::{ffi::c_void, io::ErrorKind, ptr::NonNull};
use wayland_client::{
    backend::{Backend, ObjectId, WaylandError},
    protocol::{wl_registry, wl_surface::WlSurface},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};

mod wire {
    use wayland_client;
    use wayland_client::protocol::*;
    mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../companion-protocol/src/wayland/jterm-eva-owner-v1.xml"
        );
    }
    use __interfaces::*;
    wayland_scanner::generate_client_code!(
        "../companion-protocol/src/wayland/jterm-eva-owner-v1.xml"
    );
}

use wire::jterm_eva_owner_v1::JtermEvaOwnerV1;

#[derive(Default)]
struct Events(Option<(u32, JtermEvaOwnerV1)>);

impl Dispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == JtermEvaOwnerV1::interface().name && state.0.is_none() => {
                state.0 = Some((name, registry.bind(name, 1, queue, ())));
            }
            wl_registry::Event::GlobalRemove { name }
                if state.0.as_ref().is_some_and(|(global, _)| *global == name) =>
            {
                if let Some((_, manager)) = state.0.take() {
                    manager.destroy();
                }
            }
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(Events: ignore JtermEvaOwnerV1);

pub struct GuestRegistration {
    events: Events,
    queue: EventQueue<Events>,
    _registry: wl_registry::WlRegistry,
    connection: Connection,
}

impl GuestRegistration {
    /// # Safety
    /// The display belongs to the current toolkit owner and outlives this
    /// registration. Construct, poll, register and drop on that owner's loop.
    pub unsafe fn new(display: NonNull<c_void>) -> Self {
        let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        Self {
            events: Events::default(),
            queue,
            _registry: registry,
            connection,
        }
    }

    /// The toolkit reads the display socket. Dispatch only events already in
    /// the guest queue and flush without blocking.
    pub fn poll_pending(&mut self) -> bool {
        self.queue.dispatch_pending(&mut self.events).is_ok() && self.flush()
    }

    /// # Safety
    /// The surface is live, is the mapped native toplevel of this host, and
    /// belongs to the same toolkit display used to construct this registration.
    pub unsafe fn register(&self, surface: NonNull<c_void>, challenge: &str) -> Option<()> {
        let (_, manager) = self.events.0.as_ref()?;
        if !valid_wayland_owner_challenge(challenge) {
            return None;
        }
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()).ok()? };
        let surface = WlSurface::from_id(&self.connection, id).ok()?;
        manager.register_surface(&surface, challenge.into());
        self.flush().then_some(())
    }

    fn flush(&self) -> bool {
        match self.connection.flush() {
            Ok(()) => true,
            Err(WaylandError::Io(error)) => error.kind() == ErrorKind::WouldBlock,
            Err(_) => false,
        }
    }
}

impl Drop for GuestRegistration {
    fn drop(&mut self) {
        if let Some((_, manager)) = self.events.0.take() {
            manager.destroy();
            let _ = self.flush();
        }
    }
}

pub fn boottime_ns() -> Option<u64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut value) } != 0 {
        return None;
    }
    u64::try_from(value.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(value.tv_nsec).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_can_be_held_by_a_native_callback_without_controlling_display_reads() {
        fn send<T: Send>() {}
        send::<GuestRegistration>();
        assert!(boottime_ns().is_some_and(|now| now > 0));
    }
}
