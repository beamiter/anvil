//! A deferred focus return belongs to the owner that requested it, not the
//! next owner chosen before GTK gets around to running the idle.
use gtk::prelude::*;
use gtk::{glib, Widget, Window};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(super) struct FocusRestore {
    target: glib::WeakRef<Widget>,
    window: glib::WeakRef<Window>,
    transient: Option<glib::WeakRef<Widget>>,
    superseded: Rc<Cell<bool>>,
    observer: Option<glib::SignalHandlerId>,
    root_observer: Option<glib::SignalHandlerId>,
}

impl FocusRestore {
    /// Capture while the terminal still owns focus. Losing focus to `None`
    /// during a synchronous remap is permitted; a different owner is not.
    pub(super) fn live(target: &impl IsA<Widget>) -> Option<Self> {
        let target = target.as_ref();
        target
            .has_focus()
            .then(|| Self::capture(target, None))
            .flatten()
    }

    /// Arm before popup, not from `closed`: by then a click in another pane
    /// may already have superseded the menu. Return to the actual original
    /// owner, including history/find, rather than inventing live-terminal
    /// ownership just because the menu was opened over that pane.
    pub(super) fn popover(target: &impl IsA<Widget>, popover: &gtk::Popover) -> Option<Self> {
        let window = target.as_ref().root()?.downcast::<Window>().ok()?;
        let owner = gtk::prelude::GtkWindowExt::focus(&window)?;
        Self::capture(&owner, Some(popover.upcast_ref()))
    }

    fn capture(target: &Widget, transient: Option<&Widget>) -> Option<Self> {
        let window = target.root()?.downcast::<Window>().ok()?;
        if !target.is_mapped() || !window.is_mapped() {
            return None;
        }
        let transient = transient.map(|widget| widget.downgrade());
        let observed_transient = transient.clone();
        let target_weak = target.downgrade();
        let superseded = Rc::new(Cell::new(false));
        let superseded_notify = superseded.clone();
        let observer = window.connect_focus_widget_notify(move |window| {
            let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
                return;
            };
            let target = target_weak.upgrade();
            let transient = observed_transient.as_ref().and_then(glib::WeakRef::upgrade);
            if target.as_ref() != Some(&focus)
                && !transient
                    .as_ref()
                    .is_some_and(|owner| &focus == owner || focus.is_ancestor(owner))
            {
                superseded_notify.set(true);
            }
        });
        let original_window = window.downgrade();
        let superseded_root = superseded.clone();
        let root_observer = target.connect_root_notify(move |target| {
            if let Some(root) = target.root() {
                if original_window
                    .upgrade()
                    .as_ref()
                    .map(|window| window.upcast_ref())
                    != Some(&root)
                {
                    superseded_root.set(true);
                }
            }
        });
        Some(Self {
            target: target.downgrade(),
            window: window.downgrade(),
            transient,
            superseded,
            observer: Some(observer),
            root_observer: Some(root_observer),
        })
    }

    /// A focused popup's hide/unparent queues GTK focus repair after paint.
    /// Return its still-owned focus before unparenting, so that automatic
    /// fallback cannot look like a newer user choice and cancel this return.
    /// The observer remains armed through the idle: a later real choice wins.
    pub(super) fn close_popover(self, popover: &gtk::Popover) {
        if let (Some(target), Some(window), Some(transient)) = (
            self.target.upgrade(),
            self.window.upgrade(),
            self.transient.as_ref().and_then(glib::WeakRef::upgrade),
        ) {
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            if !self.superseded.get()
                && &transient == popover.upcast_ref::<Widget>()
                && target.is_mapped()
                && window.is_mapped()
                && target.root().as_ref() == Some(window.upcast_ref())
                && focus.as_ref().is_none_or(|owner| {
                    owner == &target || owner == &transient || owner.is_ancestor(&transient)
                })
            {
                target.grab_focus();
            }
        }
        popover.unparent();
        self.defer();
    }

    pub(super) fn defer(self) {
        glib::idle_add_local_once(move || {
            let (Some(target), Some(window)) = (self.target.upgrade(), self.window.upgrade())
            else {
                return;
            };
            // A temporary remap may finish before this idle. A hidden, removed,
            // disposed or reparented-to-another-window destination never wins.
            if !self.superseded.get()
                && target.is_mapped()
                && window.is_mapped()
                && target.root().as_ref() == Some(window.upcast_ref())
            {
                target.grab_focus();
            }
        });
    }
}

impl Drop for FocusRestore {
    fn drop(&mut self) {
        if let (Some(target), Some(observer)) = (self.target.upgrade(), self.root_observer.take()) {
            target.disconnect(observer);
        }
        if let (Some(window), Some(observer)) = (self.window.upgrade(), self.observer.take()) {
            window.disconnect(observer);
        }
    }
}

pub(crate) fn restore_live_focus_deferred(target: &impl IsA<Widget>) {
    if let Some(restore) = FocusRestore::live(target) {
        restore.defer();
    }
}

/// A persistent menu returns pointer-opened focus only while it still owns it.
/// GTK's popdown cascade focuses the launcher after `closed`, so the existing
/// superseded-owner guard must survive through one idle, without unparenting.
pub(crate) fn bind_persistent_menu_focus(button: &gtk::MenuButton, popover: &gtk::Popover) {
    let saved = Rc::new(RefCell::new(None::<FocusRestore>));
    let cycle = Rc::new(Cell::new(0_u64));
    popover.connect_show({
        let cycle = cycle.clone();
        move |_| cycle.set(cycle.get().wrapping_add(1))
    });
    let press = gtk::GestureClick::new();
    press.set_button(gtk::gdk::BUTTON_PRIMARY);
    press.set_propagation_phase(gtk::PropagationPhase::Capture);
    press.connect_pressed({
        let saved = saved.clone();
        let cycle = cycle.clone();
        let button = button.downgrade();
        let popover = popover.downgrade();
        move |_, _, _, _| {
            let (Some(button), Some(popover)) = (button.upgrade(), popover.upgrade()) else {
                return;
            };
            if popover.is_visible() {
                return;
            }
            // A new press also retires old close work while it is held,
            // independently of whether this GTK version shows on release.
            cycle.set(cycle.get().wrapping_add(1));
            let owner = button
                .root()
                .and_downcast::<Window>()
                .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
            if let Some(owner) = owner.filter(|owner| {
                owner != button.upcast_ref::<Widget>() && !owner.is_ancestor(&button)
            }) {
                *saved.borrow_mut() = FocusRestore::capture(&owner, Some(button.upcast_ref()));
            }
        }
    });
    button.add_controller(press);
    popover.connect_closed({
        let button = button.downgrade();
        move |popover| {
            let closed_cycle = cycle.get();
            let cycle = cycle.clone();
            let saved = saved.clone();
            let button = button.clone();
            let popover = popover.downgrade();
            glib::idle_add_local_once(move || {
                let (Some(button), Some(popover)) = (button.upgrade(), popover.upgrade()) else {
                    return;
                };
                if cycle.get() != closed_cycle || popover.is_visible() {
                    return;
                }
                // Keep the guarded owner shared across a rapid reopen. Only
                // the newest closed cycle may consume it, before focus writes.
                let Some(restore) = saved.borrow_mut().take() else {
                    return;
                };
                let (Some(target), Some(window)) =
                    (restore.target.upgrade(), restore.window.upgrade())
                else {
                    return;
                };
                let focus = gtk::prelude::GtkWindowExt::focus(&window);
                if !restore.superseded.get()
                    && !popover.is_visible()
                    && popover.parent().as_ref() == Some(button.upcast_ref())
                    && button.root().as_ref() == Some(window.upcast_ref())
                    && target.root().as_ref() == Some(window.upcast_ref())
                    && target.is_mapped()
                    && target.is_sensitive()
                    && window.is_mapped()
                    && window.is_active()
                    && focus.as_ref().is_some_and(|owner| {
                        owner == button.upcast_ref::<Widget>() || owner.is_ancestor(&button)
                    })
                {
                    // Returning menu ownership is not a request to reveal an
                    // offscreen terminal. Viewport listens to the synchronous
                    // root focus notification, so mute only that automatic
                    // reveal while preserving every original viewport policy.
                    let mut parent = target.parent();
                    let mut reveal = Vec::new();
                    while let Some(widget) = parent {
                        parent = widget.parent();
                        if let Ok(viewport) = widget.downcast::<gtk::Viewport>() {
                            if viewport.is_scroll_to_focus() {
                                viewport.set_scroll_to_focus(false);
                                reveal.push(viewport);
                            }
                        }
                    }
                    target.grab_focus();
                    for viewport in reveal {
                        viewport.set_scroll_to_focus(true);
                    }
                }
            });
        }
    });
}

#[cfg(all(test, anvil_vte_oracle))]
mod tests {
    use super::super::{BlockState, TermView};
    use super::*;
    use crate::config::TerminalMode;
    use std::time::{Duration, Instant};

    const PROMPT: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07";

    fn pump() {
        let end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < end {
            for _ in 0..100 {
                if !glib::MainContext::default().iteration(false) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_for(condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(Instant::now() < end, "GTK condition did not settle");
            pump();
        }
    }

    fn owns_focus(widget: &impl IsA<Widget>) -> bool {
        let widget = widget.as_ref();
        widget
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus == *widget || focus.is_ancestor(widget))
    }

    fn test_terminal(mode: &TerminalMode, name: &str) -> Rc<TermView> {
        static CHILD_ENV: std::sync::Once = std::sync::Once::new();
        CHILD_ENV.call_once(|| {
            crate::child_env::capture_inherited_environment().expect("child environment");
        });
        gtk::init().expect("GTK display");
        let view: Rc<TermView> = TermView::new_with_spawner(
            &crate::config::Config::safe_defaults(),
            mode,
            &["sh".to_string()],
            None,
            false,
            None,
            Default::default(),
            name,
            &[],
            &[],
            |_, _, _, _| crate::pty::OwnedPty::from_live_openpty(Some(true)),
        )
        .expect("nonexecuting PTY")
        .into();
        view.block_onboarding.history_resolved(false);
        view
    }

    fn fixture(mode: TerminalMode) -> (Rc<TermView>, Window, gtk::Box, Vec<Widget>) {
        let view = test_terminal(&mode, "focus-restore-test");
        let pane = vte4::Terminal::new();
        let find = gtk::Entry::new();
        let history = vte4::Terminal::new();
        for terminal in [&pane, &history] {
            vte4::TerminalExt::set_size(terminal, 20, 3);
            terminal.set_vexpand(false);
        }
        let peers: Vec<Widget> = vec![pane.upcast(), find.upcast(), history.upcast()];
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&view.root);
        // Focus peers must not consume three full terminal heights and starve
        // Chat's initially non-measuring native overlay of its first allocation.
        let peer_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        peer_row.set_vexpand(false);
        for peer in &peers {
            peer_row.append(peer);
        }
        column.append(&peer_row);
        let window = Window::builder()
            .default_width(640)
            .default_height(600)
            .build();
        window.set_child(Some(&column));
        window.present();
        // A real shell can print its first prompt before the first allocation.
        // Establish that lifecycle before requiring the docked VTE to be mapped.
        feed(&view, PROMPT);
        let end = Instant::now() + Duration::from_secs(3);
        while !view.vte().is_mapped() || view.root.height() <= 30 {
            assert!(
                Instant::now() < end,
                "{mode:?} fixture: state={:?}, mapped={}, root_height={}",
                view.bstate.get(),
                view.vte().is_mapped(),
                view.root.height()
            );
            pump();
        }
        pump();
        (view, window, column, peers)
    }

    // This is the production parser/ReaderCtx callback, synchronously replayed
    // through its installed selection hold. No idle runs before the next focus
    // choice, so the formerly racy interleaving is deterministic.
    fn feed(view: &TermView, bytes: &[u8]) {
        view.selection_feed_hold.begin_drag();
        assert!(view.selection_feed_hold.try_buffer(bytes));
        view.selection_feed_hold.flush_now();
    }

    #[test]
    #[ignore = "requires DISPLAY; real parser and mapped VTE focus"]
    fn deferred_pty_focus_respects_newer_owners() {
        for mode in [
            TerminalMode::Block,
            TerminalMode::Chat,
            TerminalMode::Unified,
        ] {
            let (view, window, _, peers) = fixture(mode);
            for alt_exit in [false, true] {
                for peer in &peers {
                    if alt_exit {
                        feed(&view, b"\x1b[?1049h");
                        pump();
                        assert_eq!(view.bstate.get(), BlockState::AltScreen);
                    }
                    view.vte().grab_focus();
                    assert!(view.vte().has_focus());
                    feed(&view, if alt_exit { b"\x1b[?1049l" } else { PROMPT });
                    assert_ne!(view.bstate.get(), BlockState::AltScreen);
                    peer.grab_focus();
                    assert!(owns_focus(peer));
                    pump();
                    assert!(
                        owns_focus(peer),
                        "PTY idle stole a newer pane/find/history owner"
                    );
                }
            }
            // Positive controls for both production paths: disabling either
            // restore must not make the negative ownership cases pass alone.
            for alt_exit in [false, true] {
                for remap in [false, true] {
                    if alt_exit {
                        feed(&view, b"\x1b[?1049h");
                        pump();
                        assert_eq!(view.bstate.get(), BlockState::AltScreen);
                    }
                    view.vte().grab_focus();
                    assert!(view.vte().has_focus());
                    feed(&view, if alt_exit { b"\x1b[?1049l" } else { PROMPT });
                    gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
                    if remap {
                        view.vte().set_visible(false);
                        view.vte().set_visible(true);
                        // Mapping may synchronously restore this same terminal.
                        // Reject any unrelated owner before recreating the empty
                        // focus precondition that the queued idle must repair.
                        let remapped_owner = gtk::prelude::GtkWindowExt::focus(&window);
                        assert!(
                            remapped_owner.as_ref().is_none_or(|owner| {
                                owner == view.vte().upcast_ref::<Widget>()
                            }),
                            "remap selected another owner (alt_exit={alt_exit}): {remapped_owner:?}"
                        );
                        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
                    }
                    assert!(view.vte().is_mapped());
                    assert!(
                        gtk::prelude::GtkWindowExt::focus(&window).is_none(),
                        "fixture must clear focus before idle (alt_exit={alt_exit}, remap={remap})"
                    );
                    pump();
                    assert!(
                        view.vte().has_focus(),
                        "legitimate restore was lost (alt_exit={alt_exit}, remap={remap})"
                    );
                }
            }
            window.close();
            pump();
        }
    }

    #[test]
    #[ignore = "requires DISPLAY; mapped focus and widget lifecycle"]
    fn deferred_focus_preserves_remaps_and_retires_hidden_targets() {
        let (view, window, column, peers) = fixture(TerminalMode::Block);
        let terminal = view.vte();
        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
        terminal.set_visible(false);
        terminal.set_visible(true);
        pump();
        assert!(
            terminal.has_focus(),
            "temporary same-owner remap must restore"
        );

        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        peers[0].grab_focus();
        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
        pump();
        assert!(
            !terminal.has_focus(),
            "new owner then None must retire the old idle"
        );

        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        terminal.set_visible(false);
        pump();
        terminal.set_visible(true);
        peers[1].grab_focus();
        pump();
        assert!(
            owns_focus(&peers[1]),
            "hidden target must not leave a later focus retry"
        );

        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        column.remove(&view.root);
        pump();
        assert!(
            !terminal.has_focus(),
            "detached target must not regain focus"
        );
        column.prepend(&view.root);
        peers[2].grab_focus();
        pump();
        assert!(owns_focus(&peers[2]));

        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
        let other_window = Window::new();
        column.remove(&view.root);
        other_window.set_child(Some(&view.root));
        other_window.set_child(Widget::NONE);
        column.prepend(&view.root);
        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
        pump();
        assert!(
            !terminal.has_focus(),
            "root round-trip must not revive an old focus request"
        );

        // Each observer captures this state. Weak expiration proves both the
        // window and target handlers were disconnected, not merely made inert.
        for retire in [false, true] {
            terminal.grab_focus();
            let restore = FocusRestore::live(terminal).unwrap();
            let state = Rc::downgrade(&restore.superseded);
            restore.defer();
            if retire {
                peers[0].grab_focus();
            }
            pump();
            assert!(state.upgrade().is_none(), "idle leaked a tracking handler");
        }
        terminal.grab_focus();
        let restore = FocusRestore::live(terminal).unwrap();
        let state = Rc::downgrade(&restore.superseded);
        drop(restore);
        assert!(
            state.upgrade().is_none(),
            "abandoned token leaked a handler"
        );

        terminal.grab_focus();
        view.render_backend.focus_live_deferred();
        window.close();
        drop(view);
        pump();

        // No pending source or observer may keep native objects alive.
        let target = vte4::Terminal::new();
        let window = Window::builder().child(&target).build();
        window.present();
        wait_for(|| target.is_mapped());
        assert!(target.grab_focus());
        restore_live_focus_deferred(&target);
        let weak_target = target.downgrade();
        let weak_window = window.downgrade();
        window.set_child(Widget::NONE);
        window.destroy();
        drop(target);
        drop(window);
        assert!(weak_target.upgrade().is_none());
        assert!(weak_window.upgrade().is_none());
        pump();
    }

    fn persistent_pointer_capture(button: &gtk::MenuButton) {
        let controllers = button.observe_controllers();
        let gestures = (0..controllers.n_items())
            .filter_map(|i| controllers.item(i).and_downcast::<gtk::GestureClick>())
            .filter(|gesture| {
                gesture.propagation_phase() == gtk::PropagationPhase::Capture
                    && gesture.button() == gtk::gdk::BUTTON_PRIMARY
            })
            .collect::<Vec<_>>();
        assert_eq!(gestures.len(), 1);
        // Deterministic callback interleaving, not a physical-pointer claim.
        gestures[0].emit_by_name::<()>("pressed", &[&1_i32, &0.0_f64, &0.0_f64]);
        // Replay Capture -> GtkButton's default press focus -> popup. Without
        // default focus, older GTK can repair A's hidden child after B opens.
        assert!(button.grab_focus());
        assert!(owns_focus(button));
    }

    fn persistent_menu_sequences(view: &TermView, column: &gtk::Box) {
        let button = gtk::MenuButton::new();
        button.set_label("Tools fixture");
        let popover = gtk::Popover::new();
        let action = gtk::Button::with_label("Fixture action");
        popover.set_child(Some(&action));
        button.set_popover(Some(&popover));
        bind_persistent_menu_focus(&button, &popover);
        column.append(&button);
        pump();
        let owner = view.vte();
        for pump_while_b_open in [false, true] {
            assert!(owner.grab_focus());
            assert!(owns_focus(owner));
            persistent_pointer_capture(&button);
            button.popup();
            pump();
            assert!(popover.is_visible());
            assert!(owns_focus(&action));
            popover.popdown(); // A close idle remains pending.
            persistent_pointer_capture(&button);
            button.popup();
            assert!(popover.is_visible());
            if pump_while_b_open {
                pump(); // A's idle must neither take nor drop B's shared owner.
                assert!(popover.is_visible());
                assert!(
                    owns_focus(&action),
                    "visible popover lost action focus: root={:?}, child={:?}, visible={}",
                    popover.root().and_then(|root| root.focus()),
                    popover.focus_child(),
                    popover.is_visible()
                );
            }
            popover.popdown();
            pump();
            assert!(
                owns_focus(owner),
                "persistent reopen sequence pump_open={pump_while_b_open}"
            );
            assert_eq!(
                popover.parent().as_ref(),
                Some(button.upcast_ref::<Widget>())
            );
            println!("PERSISTENT_MENU_SEQUENCE pump_while_b_open={pump_while_b_open} owner_restored=true retained=true");
        }
        column.remove(&button);
        pump();
    }

    #[test]
    #[ignore = "requires DISPLAY; popover focus ownership"]
    fn popover_focus_return_retires_on_newer_owner() {
        let (view, window, column, peers) = fixture(TerminalMode::Block);
        let owners = [
            view.vte().clone().upcast::<Widget>(),
            peers[1].clone(),
            peers[2].clone(),
        ];
        for owner in &owners {
            for takeover in [
                "none",
                "before_close",
                "before_close_then_none",
                "after_close",
            ] {
                assert!(owner.grab_focus());
                assert!(owns_focus(owner));
                let popover = gtk::Popover::new();
                popover.set_autohide(false);
                popover.set_parent(&view.block_scroll);
                let action = gtk::Button::with_label("Copy");
                popover.set_child(Some(&action));
                let restore = FocusRestore::popover(view.vte(), &popover).unwrap();
                let observer_state = Rc::downgrade(&restore.superseded);
                let restore = std::cell::RefCell::new(Some(restore));
                let closed = Rc::new(Cell::new(false));
                let closed_signal = closed.clone();
                // Mirror the production closed callback, including its ordering
                // relative to hide/unparent and GTK's after-paint focus repair.
                popover.connect_closed(move |popover| {
                    closed_signal.set(true);
                    restore.borrow_mut().take().unwrap().close_popover(popover);
                });
                popover.popup();
                pump();
                assert!(action.grab_focus());
                assert!(owns_focus(&action));
                if takeover.starts_with("before_close") {
                    assert!(peers[0].grab_focus());
                    assert!(owns_focus(&peers[0]));
                    if takeover == "before_close_then_none" {
                        gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
                    }
                }
                popover.popdown();
                assert!(closed.get(), "production close callback must run");
                if takeover == "none" || takeover == "after_close" {
                    assert!(
                        owns_focus(owner),
                        "eligible close returns focus before unparent"
                    );
                }
                if takeover == "after_close" {
                    assert!(peers[0].grab_focus());
                }
                pump();
                match takeover {
                    "none" => assert!(
                        owns_focus(owner),
                        "ordinary menu return preserves its owner"
                    ),
                    "before_close_then_none" => {
                        assert!(gtk::prelude::GtkWindowExt::focus(&window).is_none())
                    }
                    _ => assert!(
                        owns_focus(&peers[0]),
                        "closed menu stole newer pane focus ({takeover})"
                    ),
                }
                assert!(
                    observer_state.upgrade().is_none(),
                    "closed menu leaked tracking handlers"
                );
            }
        }
        persistent_menu_sequences(&view, &column);
        window.close();
        pump();
    }

    #[test]
    #[ignore = "requires isolated X11 DISPLAY with xdotool and GTK_IM_MODULE=simple"]
    fn popover_reparent_preserves_exact_native_pty_input_owner() {
        assert_eq!(std::env::var("GTK_IM_MODULE").as_deref(), Ok("simple"));
        for reparent in [false, true] {
            let first = test_terminal(&TerminalMode::Block, "popover-first");
            let second = test_terminal(&TerminalMode::Block, "popover-second");
            assert_ne!(first.pty.master_fd_raw(), second.pty.master_fd_raw());
            let panes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            panes.append(&first.root);
            panes.append(&second.root);
            let window = Window::builder()
                .title("anvil-native-ime-qa")
                .default_width(1000)
                .default_height(600)
                .child(&panes)
                .build();
            window.present();
            for view in [&first, &second] {
                feed(view, PROMPT);
            }
            wait_for(|| first.vte().is_mapped() && second.vte().is_mapped());

            // Activate the dedicated X11 window before arming any focus return.
            let activate = std::process::Command::new("xdotool")
                .args([
                    "search",
                    "--onlyvisible",
                    "--name",
                    "^anvil-native-ime-qa$",
                    "windowfocus",
                    "--sync",
                ])
                .output()
                .expect("activate the isolated QA window");
            assert!(
                activate.status.success(),
                "{}",
                String::from_utf8_lossy(&activate.stderr)
            );
            wait_for(|| window.is_active());
            assert!(first.vte().grab_focus());
            assert!(owns_focus(first.vte()));

            let popover = gtk::Popover::new();
            popover.set_autohide(false);
            popover.set_parent(&first.block_scroll);
            let action = gtk::Button::with_label("Copy");
            popover.set_child(Some(&action));
            let restore = FocusRestore::popover(first.vte(), &popover).unwrap();
            let observer = Rc::downgrade(&restore.superseded);
            let restore = RefCell::new(Some(restore));
            popover.connect_closed(move |popover| {
                restore.borrow_mut().take().unwrap().close_popover(popover);
            });
            popover.popup();
            pump();
            assert!(action.grab_focus());
            assert!(owns_focus(&action));
            popover.popdown();
            assert!(popover.parent().is_none());
            assert!(
                observer.upgrade().is_some(),
                "close must still have a pending idle"
            );

            let (owner, other, key, expected) = if reparent {
                let temporary = Window::new();
                panes.remove(&first.root);
                temporary.set_child(Some(&first.root));
                assert_eq!(first.vte().root().as_ref(), Some(temporary.upcast_ref()));
                temporary.set_child(Widget::NONE);
                panes.prepend(&first.root);
                assert!(second.vte().grab_focus());
                (&second, &first, "ascii-b", b"b")
            } else {
                // Clear the synchronous return so this branch requires the idle.
                gtk::prelude::GtkWindowExt::set_focus(&window, Widget::NONE);
                assert!(gtk::prelude::GtkWindowExt::focus(&window).is_none());
                (&first, &second, "ascii-a", b"a")
            };
            pump();
            assert!(owns_focus(owner.vte()));
            assert!(observer.upgrade().is_none());
            for view in [&first, &second] {
                assert!(view
                    .pty
                    .drain_test_slave(Duration::from_millis(30))
                    .is_empty());
            }
            let sent = std::process::Command::new("python3")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/scripts/qa-native-ime-keyboard.py"
                ))
                .args([key, "--require-focus"])
                .output()
                .expect("send the fixed native key");
            assert!(
                sent.status.success(),
                "{}",
                String::from_utf8_lossy(&sent.stderr)
            );
            pump();
            assert_eq!(
                owner.pty.drain_test_slave(Duration::from_millis(150)),
                expected
            );
            assert!(other
                .pty
                .drain_test_slave(Duration::from_millis(50))
                .is_empty());
            assert!(owner
                .pty
                .drain_test_slave(Duration::from_millis(50))
                .is_empty());
            window.close();
            first.pty.kill();
            second.pty.kill();
            pump();
        }
    }
}
