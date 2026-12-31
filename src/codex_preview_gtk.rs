//! Route explicit gestures on the live Codex file preview only. The runtime
//! observer exists just for this transaction, never for ordinary PTY output.
use crate::codex_document;
use crate::codex_preview::{
    foreground_codex, open_system, sandbox, Action, Collection, Feedback, Poll, Preview, Queue,
    Resume, Target, ZoomProfile,
};
use crate::local_preview::preview_codex_file;
use crate::quick_select_dialog::Alternate;
use gtk::{gdk, glib, prelude::*};
use jterm_gtk_view::{Color, EmbeddedTerminal, Pty, TerminalPane};
use relm4::{adw, gtk};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

#[path = "codex_hint_overlay.rs"]
mod codex_hint_overlay;
#[path = "codex_hints.rs"]
mod codex_hints;

#[path = "codex_grid.rs"]
mod codex_grid;
pub(crate) use codex_grid::Grid;

#[path = "codex_scroll.rs"]
mod codex_scroll;

pub(crate) fn runtime<P: Pty>(widget: &gtk::Widget, pane: &Rc<TerminalPane<P>>) {
    if let (Some(root), Some(pid)) = (
        widget.downcast_ref::<gtk::Box>(),
        pane.runtime().and_then(|owner| owner.child_pid()),
    ) {
        install(root, pane, pid, None);
    }
}

pub(crate) fn embedded<P: Pty>(
    root: &gtk::Box,
    terminal: &Rc<EmbeddedTerminal<P>>,
    pid: i32,
    smooth: bool,
    grid: &Rc<Grid>,
) {
    if smooth {
        codex_scroll::install(terminal, pid, grid);
    }
    install(root, terminal.pane(), pid, Some(Rc::downgrade(terminal)));
}

fn view_point<P: Pty>(pane: &TerminalPane<P>, event: &gdk::Event) -> Option<gtk::graphene::Point> {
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
    Some(point)
}

fn click_cell<P: Pty>(pane: &TerminalPane<P>, event: &gdk::Event) -> Option<(usize, usize)> {
    let point = view_point(pane, event)?;
    let view = pane.screen();
    let (x, y) = view.window_to_buffer_coords(
        gtk::TextWindowType::Widget,
        point.x().floor() as i32,
        point.y().floor() as i32,
    );
    // An integer cell width drifts several columns by the second file tab.
    // Hit the glyph GTK painted, then count cells just as the preview parser
    // does. The text offset alone misses wide characters in earlier titles.
    let (hit, _) = view.iter_at_position(x, y)?;
    let row = hit.line() as usize;
    let mut start = hit;
    start.set_line_offset(0);
    let col: usize = view
        .buffer()
        .text(&start, &hit, false)
        .chars()
        .map(jterm_core::char_width::cached_char_width)
        .sum();
    let (cols, rows) = pane.grid_size();
    (col < usize::from(cols) && row < usize::from(rows)).then_some((row, col))
}

struct ArtifactPress {
    point: gtk::graphene::Point,
    row: i32,
    uri: String,
    foreground: i32,
    at: Instant,
}

impl ArtifactPress {
    fn moved(&self, point: &gtk::graphene::Point) -> bool {
        (self.point.x() - point.x()).abs() > 4. || (self.point.y() - point.y()).abs() > 4.
    }

    fn hit<P: Pty>(
        pane: &TerminalPane<P>,
        event: &gdk::Event,
        pid: i32,
        embedded: Option<&Weak<EmbeddedTerminal<P>>>,
    ) -> Option<Self> {
        if !focused(pane) {
            return None;
        }
        // Use the painted paragraph, including font fallback and fractional
        // advances. A nominal cell width drifts after Chinese text and emoji.
        let point = view_point(pane, event)?;
        let view = pane.screen();
        let it = pointer_iter(view, &point)?;
        let row = it.line();
        let text = row_text(view, it);
        let uri = sandbox::link_at(&text, it.line_offset() as usize)?;
        let foreground = foreground_codex(pid)?;
        if let Some(terminal) = embedded {
            if !terminal
                .upgrade()?
                .inspect(|t| t.alternate_screen_active() && !t.publication_held())
            {
                return None;
            }
        } else if pane.runtime()?.child_pid() != Some(pid) {
            return None;
        }
        Some(Self {
            point,
            row,
            uri: uri.to_owned(),
            foreground,
            at: Instant::now(),
        })
    }
}

fn pointer_iter(view: &gtk::TextView, point: &gtk::graphene::Point) -> Option<gtk::TextIter> {
    let (x, y) = view.window_to_buffer_coords(
        gtk::TextWindowType::Widget,
        point.x().floor() as i32,
        point.y().floor() as i32,
    );
    view.iter_at_location(x, y)
}

fn row_text(view: &gtk::TextView, it: gtk::TextIter) -> glib::GString {
    let mut from = it;
    from.set_line_offset(0);
    let mut to = it;
    if !to.ends_line() {
        to.forward_to_line_end();
    }
    view.buffer().text(&from, &to, false)
}

// The pointer is a hint only. Clicks always resolve the current text and
// foreground process again, even if the pointer hasn't moved.
#[derive(Default)]
struct Hover {
    row: RefCell<Option<(i32, glib::GString)>>,
    cursor: RefCell<Option<(gdk::Cursor, Option<gdk::Cursor>)>>,
}

impl Hover {
    fn clear(&self, view: &gtk::TextView) {
        self.row.take();
        self.restore(view);
    }

    fn restore(&self, view: &gtk::TextView) {
        if let Some((hand, old)) = self.cursor.take() {
            if view.cursor().as_ref() == Some(&hand) {
                view.set_cursor(old.as_ref());
            }
        }
    }

    fn update<P: Pty>(
        &self,
        pane: &TerminalPane<P>,
        event: &gdk::Event,
        pid: i32,
        embedded: Option<&Weak<EmbeddedTerminal<P>>>,
    ) {
        let view = pane.screen();
        let it = view_point(pane, event).and_then(|p| pointer_iter(view, &p));
        let Some(it) = it.filter(|_| focused(pane)) else {
            return self.clear(view);
        };
        let hit = {
            let mut cache = self.row.borrow_mut();
            if cache.as_ref().is_none_or(|(row, _)| *row != it.line()) {
                *cache = Some((it.line(), row_text(view, it)));
            }
            cache.as_ref().is_some_and(|(_, text)| {
                sandbox::link_at(text, it.line_offset() as usize).is_some()
            })
        };
        if !hit {
            self.restore(view);
        } else if self.cursor.borrow().is_none()
            && ArtifactPress::hit(pane, event, pid, embedded).is_some()
        {
            if let Some(hand) = gdk::Cursor::from_name("pointer", None) {
                self.cursor.replace(Some((hand.clone(), view.cursor())));
                view.set_cursor(Some(&hand));
            }
        }
    }
}

#[derive(Default)]
struct Clicks {
    first: Cell<Option<(usize, usize, u32)>>,
    claimed: Cell<bool>,
}

impl Clicks {
    fn press(&self, row: usize, col: usize, rows: u16, time: u32) -> Option<Action> {
        let double = self
            .first
            .take()
            .is_some_and(|(r, c, at)| (r, c) == (row, col) && time.wrapping_sub(at) <= 450);
        if !double {
            // Let Codex select the tab or focus the sidebar first. Only the
            // footer can have a single-click action, so skip the grid scan.
            self.first.set(Some((row, col, time)));
            if row == 0 || row < usize::from(rows.saturating_sub(8)) {
                return None;
            }
        }
        Some(Action::Click { row, col, double })
    }

    // Keyboard input and scrolling break double clicks, but the release
    // still belongs to the pane that swallowed its physical mouse press.
    fn interrupt(&self) {
        self.first.set(None);
    }

    fn reset(&self) {
        self.interrupt();
        self.claimed.set(false);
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

// Each path read needs two distinct acknowledgements. The first is the
// verified path page. The second is the return to the original file panel.
struct Flight {
    preview: Preview,
    waiting: Option<OpenWait>,
    revision: u64,
    queue: Queue,
    // Only cache the panel check. Every key still needs a live job and
    // matching input revision. No painted buffer or path is retained.
    verified: Option<(u64, i32)>,
}

// Only the current request owns its progress toast. Dropping the request
// (including a focus change) must not dismiss an error shown in its place.
struct OpenWait {
    since: Instant,
    toast: Option<adw::Toast>,
}

impl OpenWait {
    fn accepts(path: &std::path::Path) -> bool {
        !codex_document::is_html(path)
    }

    fn new(action: Action) -> Option<Self> {
        codex_document::native_open(action).then(|| Self {
            since: Instant::now(),
            toast: None,
        })
    }

    fn due(&self, now: Instant) -> bool {
        self.toast.is_none() && now.duration_since(self.since) >= Duration::from_millis(600)
    }

    fn show(&mut self, root: &gtk::Box) {
        if let Some(overlay) = root
            .ancestor(adw::ToastOverlay::static_type())
            .and_downcast::<adw::ToastOverlay>()
        {
            let toast = adw::Toast::new("Waiting for Codex to confirm the file path…");
            toast.set_timeout(0);
            overlay.add_toast(toast.clone());
            self.toast = Some(toast);
        }
    }
}

impl Drop for OpenWait {
    fn drop(&mut self) {
        if let Some(toast) = self.toast.take() {
            toast.dismiss();
        }
    }
}

// The initial request and the eventual dispatch must use the same viewer filter.
fn begin_preview(text: &str, pid: i32, action: Action) -> Option<Preview> {
    if codex_document::native_open(action) {
        Preview::begin_with_viewer(text, pid, action, OpenWait::accepts)
    } else {
        Preview::begin(text, pid, action)
    }
}

impl Flight {
    fn accepts(&mut self, version: u64, pid: i32, text: impl FnOnce() -> glib::GString) -> bool {
        if !self.preview.queueable() || self.preview.action_timed_out() {
            return false;
        }
        let Some(group) = foreground_codex(pid) else {
            return false;
        };
        if self.verified == Some((version, group)) {
            return true;
        }
        if !self.preview.can_enqueue(&text(), pid) {
            return false;
        }
        self.verified = Some((version, group));
        true
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Start(Action),
    Path,
    Returning,
}

// One instance per installed pane. Keep saved excerpts across temporary
// focus changes, but discard input state if key releases go to another pane.
#[derive(Default)]
struct State {
    pending: Cell<Option<glib::SourceId>>,
    flight: RefCell<Option<Flight>>,
    artifact: RefCell<Option<ArtifactPress>>,
    hover: Hover,
    buffer_version: Cell<u64>,
    pressed: RefCell<HashSet<u32>>,
    collection: RefCell<Collection>,
    notice: glib::WeakRef<adw::Toast>,
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(toast) = self.notice.upgrade() {
            toast.dismiss();
        }
    }
}

fn install<P: Pty>(
    root: &gtk::Box,
    pane: &Rc<TerminalPane<P>>,
    pid: i32,
    embedded: Option<Weak<EmbeddedTerminal<P>>>,
) {
    pane.set_image_upload(
        move || jterm_core::ssh_image::Target::observe(pid),
        jterm_core::ssh_image::Target::upload,
    );
    codex_hint_overlay::install(pane, pid, embedded.clone());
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
    let state = Rc::new(State::default());
    let clicks = Rc::new(Clicks::default());
    let cancel = state.clone();
    let reset = clicks.clone();
    screen.connect_has_focus_notify(move |screen| {
        if !screen.has_focus() {
            reset.reset();
            cancel.pressed.borrow_mut().clear();
            cancel.artifact.take();
            cancel.hover.clear(screen);
            cancel.flight.take();
            if let Some(task) = cancel.pending.take() {
                task.remove();
            }
        }
    });
    let clear = Rc::downgrade(&state);
    let weak_view = screen.downgrade();
    screen.buffer().connect_changed(move |_| {
        if let (Some(state), Some(view)) = (clear.upgrade(), weak_view.upgrade()) {
            state
                .buffer_version
                .set(state.buffer_version.get().wrapping_add(1));
            state.hover.clear(&view);
        }
    });
    let pane = Rc::downgrade(pane);
    let root = root.downgrade();
    events.connect_event(move |_, event| {
        use gdk::EventType::*;
        if event.event_type() == MotionNotify {
            if state.artifact.borrow().as_ref().is_some_and(|press| {
                pane.upgrade()
                    .and_then(|p| view_point(&p, event))
                    .is_none_or(|point| press.moved(&point))
            }) {
                state.artifact.take();
            }
            if let Some(pane) = pane.upgrade() {
                if event.modifier_state().intersects(
                    gtk::accelerator_get_default_mod_mask()
                        | gdk::ModifierType::BUTTON1_MASK
                        | gdk::ModifierType::BUTTON2_MASK
                        | gdk::ModifierType::BUTTON3_MASK,
                ) {
                    state.hover.clear(pane.screen());
                } else {
                    state.hover.update(&pane, event, pid, embedded.as_ref());
                }
            }
            return glib::Propagation::Proceed;
        }
        if matches!(event.event_type(), Scroll | KeyPress | LeaveNotify) {
            clicks.interrupt();
        }
        if matches!(
            event.event_type(),
            Scroll | KeyPress | ButtonPress | LeaveNotify
        ) {
            if let Some(pane) = pane.upgrade() {
                state.hover.clear(pane.screen());
            }
            state.artifact.take();
        }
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
        // Observe without consuming either half of Codex's mouse report.
        // A drag, changed target, focus loss or switch of foreground cancels.
        if event.event_type() == ButtonRelease && primary() {
            if let Some(press) = state.artifact.take() {
                if plain && press.at.elapsed() < Duration::from_millis(650) {
                    if let Some(hit) = ArtifactPress::hit(&pane, event, pid, embedded.as_ref()) {
                        if press.foreground == hit.foreground
                            && press.row == hit.row
                            && !press.moved(&hit.point)
                            && press.uri == hit.uri
                        {
                            if let Err(message) =
                                codex_document::artifact(&hit.uri).and_then(|path| {
                                    preview_codex_file(pane.screen().upcast_ref(), path)
                                })
                            {
                                if let Some(root) = root.upgrade() {
                                    notice(&root, &state, message);
                                }
                            }
                        }
                    }
                }
                return glib::Propagation::Proceed;
            }
        }
        let action = match event.event_type() {
            KeyRelease if key.is_some_and(|k| state.pressed.borrow_mut().remove(&k.keycode())) => {
                return glib::Propagation::Stop;
            }
            // One action per physical press, especially for undo and clear.
            KeyPress
                if plain && key.is_some_and(|k| state.pressed.borrow().contains(&k.keycode())) =>
            {
                return glib::Propagation::Stop;
            }
            ButtonRelease if primary() && clicks.claimed.take() => return glib::Propagation::Stop,
            ButtonPress if plain && primary() => {
                clicks.claimed.set(false);
                if !focused(&pane) {
                    clicks.reset();
                    return glib::Propagation::Proceed;
                }
                if let Some(hit) = ArtifactPress::hit(&pane, event, pid, embedded.as_ref()) {
                    clicks.reset();
                    state.artifact.replace(Some(hit));
                    return glib::Propagation::Proceed;
                }
                let Some((row, col)) = click_cell(&pane, event) else {
                    clicks.reset();
                    return glib::Propagation::Proceed;
                };
                clicks.press(row, col, pane.grid_size().1, event.time())
            }
            KeyPress | ButtonPress => {
                if primary() {
                    clicks.reset();
                } else {
                    clicks.interrupt();
                }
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
        // A narrow path page can show only "p/esc hide path". Check it
        // against the in-flight request below even if the copy hint is gone.
        if state.flight.borrow().is_none() {
            let buffer = pane.screen().buffer();
            let footer = buffer.iter_at_line((buffer.line_count() - 8).max(0));
            if !footer.is_some_and(|start| {
                let hints = buffer.text(&start, &buffer.end_iter(), false);
                hints.contains("c copy path")
                    || (action == Action::Edit && hints.contains("enter open"))
            }) {
                return glib::Propagation::Proceed;
            }
        }
        let mut ongoing = state.flight.borrow_mut();
        if let Some(flight) = ongoing.as_mut() {
            // While the path page is visible there is no ordinary focused
            // footer. Only a gesture owned by this exact request may wait.
            if !action.queueable()
                || flight.revision != pane.input_revision()
                || !flight.accepts(state.buffer_version.get(), pid, || painted(pane.screen()))
            {
                return glib::Propagation::Proceed;
            }
            let accepted = flight.queue.push(action);
            drop(ongoing);
            if !accepted {
                if let Some(root) = root.upgrade() {
                    notice(
                        &root,
                        &state,
                        "Preview shortcut queue full. Try again after the current action.",
                    );
                }
            }
        } else {
            drop(ongoing);
            let text = painted(pane.screen());
            let Some(preview) = begin_preview(&text, pid, action) else {
                return glib::Propagation::Proceed;
            };
            if !start(
                &pane,
                root.clone(),
                pid,
                embedded.clone(),
                action,
                preview,
                state.clone(),
            ) {
                return glib::Propagation::Proceed;
            }
        }
        if let Some(key) = key {
            state.pressed.borrow_mut().insert(key.keycode());
        }
        if matches!(action, Action::Click { .. }) {
            clicks.claimed.set(true);
        }
        glib::Propagation::Stop
    });
    screen.add_controller(events);
}

fn notice(root: &gtk::Box, state: &State, message: &str) {
    // Each pane replaces only its own Codex feedback, including queued toasts.
    if let Some(previous) = state.notice.upgrade() {
        previous.dismiss();
    }
    state.notice.set(None);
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
        toast.set_timeout(if message.len() > 60 { 8 } else { 3 });
        state.notice.set(Some(&toast));
        overlay.add_toast(toast);
    }
}

// An interrupted path round-trip can leave the reader on its File path
// page. Never send a blind Escape or retry a command on a newer frame.
fn open_failure(action: Action, phase: &Phase, timed_out: bool) -> Option<&'static str> {
    if !codex_document::native_open(action) {
        return None;
    }
    Some(match (timed_out, phase) {
        (true, Phase::Start(_)) => "Preview timed out. Focus the file and press o to retry.",
        (false, Phase::Start(_)) => "Terminal busy. Focus the file and press o to retry.",
        (true, _) => "Preview timed out. If File path appears, press Esc. Focus the file and press o to retry.",
        (false, _) => "Terminal busy. If File path appears, press Esc. Focus the file and press o to retry.",
    })
}

fn start<P: Pty>(
    pane: &Rc<TerminalPane<P>>,
    root: glib::WeakRef<gtk::Box>,
    pid: i32,
    embedded: Option<Weak<EmbeddedTerminal<P>>>,
    action: Action,
    preview: Preview,
    state: Rc<State>,
) -> bool {
    let runtime = if let Some(owner) = pane.runtime() {
        let (Ok(ticket), Ok(observer)) = (pane.view_attachment(), owner.observe()) else {
            return false;
        };
        Some((ticket, observer))
    } else {
        None
    };
    state.flight.replace(Some(Flight {
        revision: pane.input_revision(),
        waiting: OpenWait::new(action),
        preview,
        queue: Queue::default(),
        verified: None,
    }));
    let pane = Rc::downgrade(pane);
    let mut phase = Phase::Start(action);
    let mut staged = None;
    let owner = state.clone();
    let mut step = move |flight: &mut Flight| -> Option<()> {
        let pane = pane.upgrade()?;
        let root = root.upgrade()?;
        if !focused(&pane) || pane.input_revision() != flight.revision {
            return None;
        }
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
        let entered = phase;
        let report = |preview: &Preview, timed_out| {
            if let Some(message) = open_failure(action, &entered, timed_out) {
                if foreground_codex(pid).is_some_and(|group| preview.matches_foreground(group)) {
                    notice(&root, &owner, message);
                }
            }
        };
        if flight.preview.expired() {
            report(&flight.preview, true);
            return None;
        }
        if let Some(wait) = flight
            .waiting
            .as_mut()
            .filter(|wait| wait.due(Instant::now()))
        {
            if foreground_codex(pid).is_some_and(|group| flight.preview.matches_foreground(group)) {
                wait.show(&root);
            }
        }
        let send = |preview: &Preview, byte| {
            pane.write_input(vec![byte])
                .map_err(|_| report(preview, false))
                .ok()
        };
        let text = painted(pane.screen());
        let Some(frame) = frame.filter(|f| !f.cursor().visible && Alternate::matches(f, &text))
        else {
            // When the shell takes over there may never be a matching reader
            // frame again. Retire the visible hint with its foreground job.
            if flight
                .waiting
                .as_ref()
                .is_some_and(|wait| wait.toast.is_some())
                && !foreground_codex(pid)
                    .is_some_and(|group| flight.preview.matches_foreground(group))
            {
                return None;
            }
            return Some(());
        };
        let style = |row: usize, col: usize| {
            let cell = frame.rows().get(row)?.cells.get(col)?;
            Some((
                cell.flags.dim(),
                cell.background != Color::Default,
                cell.flags.inverse(),
            ))
        };
        if matches!(phase, Phase::Path) {
            let target = match flight.preview.poll(&text, pid, style) {
                Poll::ShowPath => {
                    send(&flight.preview, b'p')?;
                    flight.revision = pane.input_revision();
                    return Some(());
                }
                Poll::Cancel => {
                    if flight.preview.expired() {
                        report(&flight.preview, true);
                    }
                    return None;
                }
                Poll::Waiting => return Some(()),
                Poll::Restore(target) => target,
            };
            send(&flight.preview, b'p')?;
            flight.revision = pane.input_revision();
            // The write is not an acknowledgement. Even opening an editor
            // must wait for this pane to return to the same focused reader.
            staged = Some(target);
            phase = Phase::Returning;
            return Some(());
        }

        match flight.preview.restored(&text, pid) {
            Resume::Cancel => {
                if flight.preview.expired() {
                    report(&flight.preview, true);
                }
                return None;
            }
            Resume::Waiting => return Some(()),
            Resume::Ready => {}
        }

        // Drain short runs of local commands on this verified frame. Limit
        // work per GTK tick, keeping only the last notice and clipboard write.
        let mut message = None;
        let mut copy = None;
        let mut collected = false;
        if let Some(target) = staged.take() {
            message = Some(match target {
                Some(Target::Vim(path, _) | Target::System(path))
                    if codex_document::native_open(action) && OpenWait::accepts(&path) =>
                {
                    if let Err(message) = preview_codex_file(pane.screen().upcast_ref(), path) {
                        notice(&root, &owner, message);
                    }
                    return None;
                }
                Some(Target::Vim(path, start)) => {
                    crate::vim9_ide::open_codex_file(&root, pane.screen(), path, start);
                    return None;
                }
                Some(Target::System(path)) => {
                    if let Err(error) = open_system(&path, ZoomProfile::Percent) {
                        log::warn!("Failed to launch the desktop file viewer: {error}");
                        pane.screen().error_bell();
                    }
                    return None;
                }
                Some(Target::Collect(excerpt)) => {
                    collected = true;
                    owner.collection.borrow_mut().add(excerpt)
                }
                Some(Target::Copy { text, message }) => {
                    copy = Some(text);
                    message
                }
                Some(Target::Notice(message)) => message,
                None => "Could not read the full Codex file path",
            });
        }
        let tick = Instant::now();
        let mut completed = 0;
        loop {
            let action = match phase {
                Phase::Start(action) => action,
                Phase::Returning => match flight
                    .queue
                    .pop_after_capture(std::mem::take(&mut collected))
                {
                    Some(key) => key,
                    None => break,
                },
                Phase::Path => unreachable!(),
            };
            // Revalidate the gesture (including its click coordinates) on
            // the published frame. For a viewer open, restored() above has
            // also verified the original focused reader. Keep that request
            // so painting cannot reset either the native or HTML deadline.
            let preview = Preview::begin(&text, pid, action)?;
            if !flight.preview.same_job(&preview) {
                return None;
            }
            if flight.waiting.is_none() {
                flight.preview = preview;
            }
            if !flight.preview.capture(style) {
                return None;
            }
            flight.verified = None;
            let Some(feedback) = owner.collection.borrow_mut().local(&flight.preview) else {
                send(&flight.preview, flight.preview.initial_byte())?;
                flight.revision = pane.input_revision();
                phase = Phase::Path;
                break;
            };
            message = Some(match feedback {
                Feedback::Notice(message) => message,
                Feedback::Copy { text, message } => {
                    copy = Some(text);
                    message
                }
            });
            phase = Phase::Returning;
            completed += 1;
            if Queue::yield_frame(completed, tick.elapsed()) {
                break;
            }
        }
        if let Some(text) = copy {
            pane.screen().clipboard().set_text(&text);
        }
        let waiting = matches!(phase, Phase::Path) || !flight.queue.is_empty();
        if !waiting {
            if let Some(message) = message {
                notice(&root, &owner, message);
            }
        }
        waiting.then_some(())
    };
    let active = state.clone();
    let task = glib::timeout_add_local(Duration::from_millis(12), move || {
        let id = active.pending.take();
        if let Some(mut flight) = active.flight.take() {
            if step(&mut flight).is_some() {
                active.flight.replace(Some(flight));
                active.pending.set(id);
                return glib::ControlFlow::Continue;
            }
        }
        glib::ControlFlow::Break
    });
    state.pending.set(Some(task));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slow_native_opens_show_progress() {
        for action in [Action::Edit, Action::Folder, Action::Add, Action::Reference] {
            assert!(OpenWait::new(action).is_none());
        }
        for action in [
            Action::Open,
            Action::Click {
                row: 0,
                col: 2,
                double: true,
            },
            Action::Click {
                row: 30,
                col: 8,
                double: false,
            },
        ] {
            let wait = OpenWait::new(action).unwrap();
            assert!(!wait.due(wait.since + Duration::from_millis(599)));
            assert!(wait.due(wait.since + Duration::from_millis(600)));
        }
    }

    #[test]
    fn viewer_wait_excludes_webkit_paths() {
        for name in ["index.HTML", "page.htm", "book.Xhtml"] {
            assert!(!OpenWait::accepts(std::path::Path::new(name)));
        }
        for name in ["main.rs", "report.pdf", "a.html.cbz", "README"] {
            assert!(OpenWait::accepts(std::path::Path::new(name)));
        }
    }

    #[test]
    fn open_failures_only_suggest_escaping_after_the_path_request() {
        for timed_out in [true, false] {
            assert!(open_failure(Action::Edit, &Phase::Path, timed_out).is_none());
            let initial =
                open_failure(Action::Open, &Phase::Start(Action::Open), timed_out).unwrap();
            assert!(!initial.contains("Esc"));
            for phase in [Phase::Path, Phase::Returning] {
                let message = open_failure(Action::Open, &phase, timed_out).unwrap();
                assert_eq!(message.contains("timed out"), timed_out);
                assert!(message.contains("File path"));
                assert!(message.contains("press o"));
            }
        }
    }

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
    fn interrupted_clicks_do_not_pair_or_lose_their_release_until_blur() {
        let clicks = Clicks::default();
        assert!(clicks.press(39, 42, 40, 100).is_some());
        clicks.claimed.set(true);
        clicks.interrupt();
        assert!(clicks.claimed.take());
        assert_eq!(
            clicks.press(39, 42, 40, 200),
            Some(Action::Click {
                row: 39,
                col: 42,
                double: false
            })
        );
        clicks.claimed.set(true);
        clicks.reset();
        assert!(!clicks.claimed.take());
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
