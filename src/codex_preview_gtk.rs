//! Route explicit gestures on the live Codex file preview only. The runtime
//! observer exists just for this transaction, never for ordinary PTY output.
use crate::codex_preview::{open_system, Action, Poll, Preview, Target};
use crate::quick_select_dialog::Alternate;
use gtk::{gdk, glib, prelude::*};
use jterm_gtk_view::{Color, EmbeddedTerminal, Pty, TerminalPane};
use relm4::{adw, gtk};
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

pub(crate) fn runtime<P: Pty>(widget: &gtk::Widget, pane: &Rc<TerminalPane<P>>) {
    if let (Some(root), Some(pid)) = (
        widget.downcast_ref::<gtk::Box>(),
        pane.runtime().and_then(|owner| owner.child_pid()),
    ) {
        install(root, pane, pid, None);
    }
}

pub(crate) fn embedded<P: Pty>(root: &gtk::Box, terminal: &Rc<EmbeddedTerminal<P>>, pid: i32) {
    install(root, terminal.pane(), pid, Some(Rc::downgrade(terminal)));
}

fn click_cell<P: Pty>(pane: &TerminalPane<P>, event: &gdk::Event) -> Option<(usize, usize)> {
    let (x, y) = event.position()?;
    let screen = pane.screen();
    let native = screen.native()?;
    if event.surface() != native.surface() {
        return None;
    }
    let (dx, dy) = native.surface_transform();
    let point = native.dynamic_cast::<gtk::Widget>().ok()?.compute_point(
        screen,
        &gtk::graphene::Point::new((x - dx) as f32, (y - dy) as f32),
    )?;
    let (left, top, width, height) = pane.cell_metrics();
    let col = (point.x().floor() as i32 - left).div_euclid(width.max(1));
    let row = (point.y().floor() as i32 - top).div_euclid(height.max(1));
    let (cols, rows) = pane.grid_size();
    ((0..i32::from(cols)).contains(&col) && (0..i32::from(rows)).contains(&row))
        .then_some((row as usize, col as usize))
}

#[derive(Default)]
struct Clicks(Cell<Option<(usize, usize, u32)>>);

impl Clicks {
    fn press(&self, row: usize, col: usize, rows: u16, time: u32) -> Option<Action> {
        let double = self
            .0
            .take()
            .is_some_and(|(r, c, at)| (r, c) == (row, col) && time.wrapping_sub(at) <= 450);
        if !double {
            // Let Codex select the tab or focus the sidebar first. Only the
            // footer can have a single-click action, so skip the grid scan.
            self.0.set(Some((row, col, time)));
            if row == 0 || row < usize::from(rows.saturating_sub(8)) {
                return None;
            }
        }
        Some(Action::Click { row, col, double })
    }

    fn reset(&self) {
        self.0.set(None);
    }
}

fn focused<P: Pty>(pane: &TerminalPane<P>) -> bool {
    pane.view_is_attached()
        && pane.screen().is_mapped()
        && pane.screen().has_focus()
        && !pane.has_selection()
}

fn painted(view: &gtk::TextView) -> glib::GString {
    let buffer = view.buffer();
    buffer.text(&buffer.start_iter(), &buffer.end_iter(), false)
}

fn install<P: Pty>(
    root: &gtk::Box,
    pane: &Rc<TerminalPane<P>>,
    pid: i32,
    embedded: Option<Weak<EmbeddedTerminal<P>>>,
) {
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let screen = pane.screen();
    let controllers = screen.observe_controllers();
    let im = (0..controllers.n_items()).find_map(|index| {
        controllers
            .item(index)?
            .downcast::<gtk::EventControllerKey>()
            .ok()?
            .im_context()
    });
    let pending = Rc::new(Cell::new(None::<glib::SourceId>));
    let clicks = Rc::new(Clicks::default());
    let cancel = pending.clone();
    let reset = clicks.clone();
    screen.connect_has_focus_notify(move |screen| {
        if !screen.has_focus() {
            reset.reset();
            if let Some(task) = cancel.take() {
                task.remove();
            }
        }
    });
    let pane = Rc::downgrade(pane);
    let root = root.downgrade();
    let pressed_key = Cell::new(None);
    let pressed_mouse = Cell::new(false);
    events.connect_event(move |_, event| {
        use gdk::EventType::*;
        if !matches!(
            event.event_type(),
            ButtonPress | ButtonRelease | KeyPress | KeyRelease
        ) {
            return glib::Propagation::Proceed;
        }
        let key = event.downcast_ref::<gdk::KeyEvent>();
        let primary = || {
            event
                .downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|button| button.button() == gdk::BUTTON_PRIMARY)
        };
        let plain = !event
            .modifier_state()
            .intersects(gtk::accelerator_get_default_mod_mask());
        let Some(pane) = pane.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let action = match event.event_type() {
            KeyRelease if key.is_some_and(|k| pressed_key.get() == Some(k.keycode())) => {
                pressed_key.set(None);
                return glib::Propagation::Stop;
            }
            ButtonRelease if primary() && pressed_mouse.take() => return glib::Propagation::Stop,
            ButtonPress if plain && primary() => {
                let Some((row, col)) = click_cell(&pane, event) else {
                    clicks.reset();
                    return glib::Propagation::Proceed;
                };
                clicks.press(row, col, pane.grid_size().1, event.time())
            }
            KeyPress | ButtonPress => {
                clicks.reset();
                key.filter(|_| plain)
                    .and_then(|k| k.keyval().to_unicode())
                    .and_then(Action::key)
            }
            _ => None,
        };
        let Some(action) = action else {
            return glib::Propagation::Proceed;
        };
        if !focused(&pane)
            || im
                .as_ref()
                .is_some_and(|im| !im.preedit_string().0.is_empty())
        {
            return glib::Propagation::Proceed;
        }
        // Avoid copying the grid for ordinary typing in the shell or editor.
        let buffer = pane.screen().buffer();
        let footer = buffer.iter_at_line((buffer.line_count() - 8).max(0));
        if !footer.is_some_and(|start| {
            buffer
                .text(&start, &buffer.end_iter(), false)
                .contains("c copy path")
        }) {
            return glib::Propagation::Proceed;
        }
        let Some(preview) = Preview::begin(&painted(pane.screen()), pid, action) else {
            return glib::Propagation::Proceed;
        };
        if let Some(task) = pending.take() {
            pending.set(Some(task));
            return glib::Propagation::Stop;
        }
        if !start(
            &pane,
            root.clone(),
            pid,
            embedded.clone(),
            action,
            preview,
            pending.clone(),
        ) {
            return glib::Propagation::Proceed;
        }
        pressed_key.set(key.map(|key| key.keycode()));
        pressed_mouse.set(matches!(action, Action::Click { .. }));
        glib::Propagation::Stop
    });
    screen.add_controller(events);
}

fn notice(root: &gtk::Box, message: &str) {
    if let Some(overlay) = root
        .ancestor(adw::ToastOverlay::static_type())
        .and_downcast::<adw::ToastOverlay>()
    {
        let toast = adw::Toast::new(message);
        // A standard toast title is ellipsized. Keep all shortcuts readable.
        let label = gtk::Label::new(Some(message));
        label.set_wrap(true);
        label.set_max_width_chars(46);
        toast.set_custom_title(Some(&label));
        toast.set_timeout(if message.len() > 80 { 8 } else { 3 });
        overlay.add_toast(toast);
    }
}

fn start<P: Pty>(
    pane: &Rc<TerminalPane<P>>,
    root: glib::WeakRef<gtk::Box>,
    pid: i32,
    embedded: Option<Weak<EmbeddedTerminal<P>>>,
    action: Action,
    mut preview: Preview,
    pending: Rc<Cell<Option<glib::SourceId>>>,
) -> bool {
    let runtime = if let Some(owner) = pane.runtime() {
        let (Ok(ticket), Ok(observer)) = (pane.view_attachment(), owner.observe()) else {
            return false;
        };
        Some((ticket, observer))
    } else {
        None
    };
    let mut revision = pane.input_revision();
    let pane = Rc::downgrade(pane);
    let mut requested = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut step = move || -> Option<()> {
        let pane = pane.upgrade()?;
        let root = root.upgrade()?;
        if !focused(&pane) || pane.input_revision() != revision || Instant::now() >= deadline {
            return None;
        }
        let text = painted(pane.screen());
        // Require an exact match between the published grid and the visible
        // TextView. A new observer or a paint can lag by one display frame.
        let published;
        let local;
        let frame = if let Some((ticket, observer)) = &runtime {
            if pane.view_attachment().ok().as_ref() != Some(ticket)
                || pane.runtime()?.child_pid() != Some(pid)
                || observer.is_closed()
            {
                return None;
            }
            published = observer.latest();
            published.as_ref().map(|snapshot| &*snapshot.frame)
        } else {
            let terminal = embedded.as_ref()?.upgrade()?;
            local = terminal.inspect(|term| {
                if term.publication_held() {
                    return None;
                }
                term.frame().ok()
            });
            local.as_ref()
        };
        let Some(frame) = frame.filter(|f| !f.cursor().visible && Alternate::matches(f, &text))
        else {
            return Some(());
        };
        match preview.poll(&text, pid) {
            Poll::Cancel => None,
            Poll::Waiting if !requested => {
                // Sidebar focus can move back to the composer while the first
                // observer frame is in flight, without changing its header.
                preview = Preview::begin(&text, pid, action)?;
                if !preview.capture(|row, col| {
                    let cell = frame.rows().get(row)?.cells.get(col)?;
                    Some((
                        cell.flags.dim(),
                        cell.background != Color::Default,
                        cell.flags.inverse(),
                    ))
                }) {
                    return None;
                }
                if let Some(message) = preview.notice() {
                    notice(&root, message);
                    return None;
                }
                pane.write_input(vec![b'p']).ok()?;
                revision = pane.input_revision();
                requested = true;
                Some(())
            }
            Poll::Waiting => Some(()),
            Poll::Restore(target) if requested => {
                pane.write_input(vec![b'p']).ok()?;
                let Some(target) = target else {
                    notice(&root, "Could not read the full Codex file path");
                    return None;
                };
                match target {
                    Target::Vim(path, start) => {
                        crate::vim9_ide::open_codex_file(&root, pane.screen(), path, start)
                    }
                    Target::Copy { text, message } => {
                        pane.screen().clipboard().set_text(&text);
                        notice(&root, message);
                    }
                    Target::Notice(message) => notice(&root, message),
                    Target::System(path) => {
                        if let Err(error) = open_system(&path) {
                            log::warn!("Failed to launch the desktop file viewer: {error}");
                            pane.screen().error_bell();
                        }
                    }
                }
                None
            }
            Poll::Restore(_) => None,
        }
    };
    let active = pending.clone();
    let task = glib::timeout_add_local(Duration::from_millis(12), move || {
        let id = active.take();
        if step().is_some() {
            active.set(id);
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });
    pending.set(Some(task));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_requires_the_same_grid_cell_and_a_short_delay() {
        let clicks = Clicks::default();
        assert_eq!(clicks.press(4, 17, 40, 100), None);
        assert_eq!(clicks.press(5, 17, 40, 200), None);
        assert_eq!(clicks.press(5, 18, 40, 300), None);
        assert_eq!(clicks.press(5, 18, 40, 800), None);
        assert_eq!(
            clicks.press(5, 18, 40, 900),
            Some(Action::Click {
                row: 5,
                col: 18,
                double: true
            })
        );
        assert_eq!(clicks.press(5, 18, 40, 950), None);
        clicks.reset();
        assert_eq!(clicks.press(5, 18, 40, 990), None);
    }

    #[test]
    fn footer_accepts_single_clicks_but_tab_titles_need_two() {
        let clicks = Clicks::default();
        assert_eq!(
            clicks.press(39, 42, 40, 500),
            Some(Action::Click {
                row: 39,
                col: 42,
                double: false
            })
        );
        assert_eq!(clicks.press(0, 42, 6, u32::MAX - 10), None);
        assert_eq!(
            clicks.press(0, 42, 6, 90),
            Some(Action::Click {
                row: 0,
                col: 42,
                double: true
            })
        );
    }
}
