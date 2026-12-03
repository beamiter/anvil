//! Register only the mapped GTK toplevel on its existing toolkit connection.
use super::gtk;
use companion_host::{wayland_owner::GuestRegistration, SharedHost};
use gdk4_wayland::{prelude::WaylandSurfaceExtManual, WaylandDisplay, WaylandToplevel};
use gtk::prelude::*;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Registration {
    guest: Option<Guest>,
    retry_at: Option<Instant>,
}

struct Guest {
    registration: GuestRegistration,
    surface: gtk::gdk::Surface,
    // Field order drops the guest queue before its retained toolkit display.
    _display: WaylandDisplay,
}

impl Registration {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    pub(super) fn update(
        &mut self,
        host: &mut SharedHost,
        surface: Option<&gtk::gdk::Surface>,
        now: Instant,
    ) {
        let Some(challenge) = host.wayland_owner_challenge() else {
            self.clear();
            return;
        };
        let Some(surface) = surface.filter(|surface| !surface.is_destroyed()) else {
            self.clear();
            return;
        };
        let Some(toplevel) = surface.downcast_ref::<WaylandToplevel>() else {
            self.clear();
            return;
        };
        if self
            .guest
            .as_ref()
            .is_some_and(|guest| guest.surface != *surface)
        {
            self.clear();
        }
        if self.retry_at.is_some_and(|retry_at| now < retry_at) {
            return;
        }
        self.retry_at = None;
        let Some(raw_surface) = toplevel.wl_surface_raw() else {
            self.clear();
            return;
        };
        if self.guest.is_none() {
            let Ok(display) = surface.display().downcast::<WaylandDisplay>() else {
                return;
            };
            let Some(raw_display) = display.wl_display_raw().filter(|_| !display.is_closed())
            else {
                return;
            };
            // The GTK main loop owns and reads this display; the retained GTK
            // objects outlive this queue, which is dropped on unmap.
            let registration = unsafe { GuestRegistration::new(raw_display) };
            self.guest = Some(Guest {
                registration,
                surface: surface.clone(),
                _display: display,
            });
        }
        let Some(guest) = self.guest.as_mut() else {
            return;
        };
        if !guest.registration.poll_pending() {
            self.clear();
            return;
        }
        // The caller checked the mapped native FrameDomain. The actual GTK
        // toplevel proxy is held only for the duration of this marshal.
        if unsafe { guest.registration.register(raw_surface, challenge) }.is_some() {
            let challenge = challenge.to_owned();
            self.clear();
            host.wayland_owner_registration_sent(&challenge);
        } else {
            self.retry_at = Some(now + Duration::from_millis(30));
        }
    }
}
