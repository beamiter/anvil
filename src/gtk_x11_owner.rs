//! Optional X11 loss claims come only from this mapped GTK drawing window.
use super::gtk;
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc};
#[path = "gtk_x11_map.rs"]
mod mapped_call;

#[cfg(target_os = "linux")]
type GetXid = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_ulong;

pub(super) struct Claim {
    surface: gtk::gdk::Surface,
    window: gtk::glib::WeakRef<gtk::Window>,
    overlay: gtk::glib::WeakRef<gtk::Overlay>,
    xid: u32,
    #[cfg(target_os = "linux")]
    get_xid: GetXid,
}

#[derive(Default)]
pub(super) struct Pin(Option<Claim>);

pub(super) fn requested(window: &gtk::Window) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var("EVA_COMPANION_X11_LOSS").as_deref() == Ok("1")
            && gtk::glib::Type::from_name("GdkX11Display")
                .is_some_and(|kind| gtk::prelude::WidgetExt::display(window).type_().is_a(kind))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        false
    }
}

impl Claim {
    pub(super) fn xid(&self) -> u32 {
        self.xid
    }

    #[cfg(target_os = "linux")]
    fn capture(window: &gtk::Window, overlay: &gtk::Overlay) -> Option<Option<Self>> {
        if !window.is_mapped() || !overlay.is_mapped() {
            return None;
        }
        let surface = window.surface()?;
        if !surface.is_mapped()
            || surface.is_destroyed()
            || overlay.native()?.surface().as_ref() != Some(&surface)
        {
            return None;
        }
        if !gtk::glib::Type::from_name("GdkX11Surface")
            .is_some_and(|kind| surface.type_().is_a(kind))
        {
            return Some(None);
        }
        // The same optional native symbol used by the desktop-session bridge,
        // after checking the actual GDK X11 type, never an environment XID.
        let symbol =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"gdk_x11_surface_get_xid".as_ptr()) };
        if symbol.is_null() {
            return Some(None);
        }
        let get_xid: GetXid = unsafe { std::mem::transmute(symbol) };
        let Some(xid) = u32::try_from(unsafe { get_xid(surface.as_ptr().cast()) })
            .ok()
            .filter(|id| *id != 0)
        else {
            return Some(None);
        };
        Some(Some(Self {
            surface,
            window: window.downgrade(),
            overlay: overlay.downgrade(),
            xid,
            get_xid,
        }))
    }
    #[cfg(not(target_os = "linux"))]
    fn capture(_: &gtk::Window, _: &gtk::Overlay) -> Option<Option<Self>> {
        None
    }

    fn source_matches(&self) -> bool {
        let (Some(window), Some(overlay)) = (self.window.upgrade(), self.overlay.upgrade()) else {
            return false;
        };
        if self.surface.is_destroyed() {
            return false;
        }
        let current = window.surface();
        let drawing = overlay.native().and_then(|native| native.surface());
        if current
            .as_ref()
            .is_some_and(|surface| surface != &self.surface)
            || drawing
                .as_ref()
                .is_some_and(|surface| surface != &self.surface)
        {
            return false;
        }
        // Minimize/hide does not replace the pinned native window. No map event
        // can install another host; a new/destroyed source terminates the old one.
        if !window.is_mapped() || !overlay.is_mapped() {
            return true;
        }
        if current.as_ref() != Some(&self.surface)
            || drawing.as_ref() != Some(&self.surface)
            || !self.surface.is_mapped()
        {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            u32::try_from(unsafe { (self.get_xid)(self.surface.as_ptr().cast()) }).ok()
                == Some(self.xid)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

impl Pin {
    pub(super) fn new(claim: Option<Claim>) -> Self {
        Self(claim)
    }
    pub(super) fn source_matches(&self) -> bool {
        self.0.as_ref().is_none_or(Claim::source_matches)
    }
}

pub(super) fn when_mapped(
    window: &gtk::Window,
    overlay: &gtk::Overlay,
    install: impl FnOnce(&gtk::Window, &gtk::Overlay, Option<Claim>) + 'static,
) {
    let pending = Rc::new(RefCell::new(Some(install)));
    let native = window.downgrade();
    let drawing = overlay.downgrade();
    let attempt: Rc<dyn Fn()> = Rc::new(move || {
        if pending.borrow().is_none() {
            return;
        }
        let (Some(window), Some(overlay)) = (native.upgrade(), drawing.upgrade()) else {
            pending.borrow_mut().take();
            return;
        };
        let claim = Claim::capture(&window, &overlay);
        let mapped = mapped_call::take_mapped(&mut *pending.borrow_mut(), claim);
        if let Some((install, claim)) = mapped {
            install(&window, &overlay, claim);
        }
    });
    for native_window in [true, false] {
        let attempt = attempt.clone();
        let mapped = move || {
            let attempt = attempt.clone();
            gtk::glib::idle_add_local_once(move || attempt());
        };
        if native_window {
            window.connect_map(move |_| mapped());
        } else {
            overlay.connect_map(move |_| mapped());
        }
    }
    let bind_surface = {
        let attempt = attempt.clone();
        move |window: &gtk::Window| {
            if let Some(surface) = window.surface() {
                let attempt = attempt.clone();
                surface.connect_mapped_notify(move |_| {
                    let attempt = attempt.clone();
                    gtk::glib::idle_add_local_once(move || attempt());
                });
            }
        }
    };
    bind_surface(window);
    window.connect_realize(bind_surface);
    attempt();
}
