//! Feed hold that keeps a live-VTE text selection alive while output streams.
//!
//! VTE clears a selection when the cells beneath it are repainted. Interactive
//! commands, progress displays, and other live output can repaint many times a
//! second, so selection over the running surface needs to defer the PTY feed.
//! The hold lasts as long as the selection itself; copy, input, clearing, or
//! the bounded safety cap resumes it. Parked bytes are replayed through the
//! same parser/state-machine pipeline in arrival order; display is delayed,
//! never discarded or reordered.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use jterm_core::terminal_report::classify_terminal_report;
#[cfg(anvil_shared_terminal)]
use relm4::gtk;
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
use vte4::TerminalExt;

use super::{BlockState, MouseReporting};

type FlushFn = Box<dyn Fn(Vec<u8>)>;
type StateFn = Box<dyn Fn(bool)>;
type WatchStateFn = Rc<dyn Fn(bool)>;

/// A firehose must not let selection parking grow memory without bound or
/// stall the Block state machine indefinitely.
const MAX_PARKED_BYTES: usize = 2 * 1024 * 1024;

/// Only streaming states can destroy a live selection. When mouse reporting
/// is active the child owns the drag, unless Shift forces VTE local selection.
pub(crate) fn feed_hold_eligible(
    state: BlockState,
    mouse: MouseReporting,
    shift_held: bool,
) -> bool {
    let streaming = matches!(
        state,
        BlockState::CollectingOutput
            | BlockState::PostCommand
            | BlockState::AltScreen
            | BlockState::RawFallback
    );
    streaming && (!mouse.is_tracking() || shift_held)
}

pub(crate) struct SelectionFeedHold {
    holding: Cell<bool>,
    /// VTE clears an old selection on press before growing the new one. Do not
    /// treat that mid-drag selection-changed signal as an instruction to flush.
    dragging: Cell<bool>,
    parked: RefCell<Vec<u8>>,
    parsed_prefix: RefCell<Option<Box<dyn FnOnce()>>>,
    flush_cb: RefCell<Option<FlushFn>>,
    /// The indicator changes only once bytes are really parked, so a click
    /// without output never flashes a false paused state.
    state_cb: RefCell<Option<StateFn>>,
    release_cb: RefCell<Option<Box<dyn Fn()>>>,
    watch_cb: RefCell<Option<WatchStateFn>>,
}

impl SelectionFeedHold {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            holding: Cell::new(false),
            dragging: Cell::new(false),
            parked: RefCell::new(Vec::new()),
            parsed_prefix: RefCell::new(None),
            flush_cb: RefCell::new(None),
            state_cb: RefCell::new(None),
            release_cb: RefCell::new(None),
            watch_cb: RefCell::new(None),
        })
    }

    pub(crate) fn set_flush(&self, flush: impl Fn(Vec<u8>) + 'static) {
        *self.flush_cb.borrow_mut() = Some(Box::new(flush));
    }

    pub(crate) fn set_state_listener(&self, listener: impl Fn(bool) + 'static) {
        *self.state_cb.borrow_mut() = Some(Box::new(listener));
    }

    pub(crate) fn set_release_listener(&self, listener: impl Fn() + 'static) {
        *self.release_cb.borrow_mut() = Some(Box::new(listener));
    }

    /// Independent of the badge and pre-flush selection release listener.
    pub(crate) fn set_watch_listener(&self, listener: impl Fn(bool) + 'static) {
        *self.watch_cb.borrow_mut() = Some(Rc::new(listener));
    }

    fn notify_watch(&self, held: bool) {
        let callback = self.watch_cb.borrow().clone();
        if let Some(callback) = callback {
            callback(held);
        }
    }

    fn notify_state(&self, parked: bool) {
        if let Some(callback) = self.state_cb.borrow().as_ref() {
            callback(parked);
        }
    }

    /// Selection clearing and keyboard input are early-release triggers on the
    /// live VTE itself. Explicit input paths also flush before writing.
    ///
    /// `cpr_outstanding` is the pane's count of cursor position queries left
    /// to the live VTE: only while one is open is a `CSI row;col R` commit its
    /// answer rather than a modified F3. The caller installs this hook before
    /// the commit handler that settles the count.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(crate) fn install_vte_hooks(
        self: &Rc<Self>,
        vte: &vte4::Terminal,
        cpr_outstanding: Rc<Cell<u32>>,
    ) {
        let weak = Rc::downgrade(self);
        vte.connect_selection_changed(move |vte| {
            if let Some(hold) = weak.upgrade() {
                if !vte.has_selection() {
                    hold.selection_cleared();
                }
            }
        });

        let weak = Rc::downgrade(self);
        vte.connect_commit(move |_, text, _| {
            if let Some(hold) = weak.upgrade() {
                hold.on_live_commit(text.as_bytes(), cpr_outstanding.get() > 0);
            }
        });
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn install_text_view_hooks(self: &Rc<Self>, view: &gtk::TextView) {
        use gtk::prelude::{TextBufferExt, TextViewExt};
        let weak = Rc::downgrade(self);
        view.buffer().connect_has_selection_notify(move |buffer| {
            if let Some(hold) = weak.upgrade() {
                if buffer.has_selection() {
                    hold.hold_output();
                } else {
                    hold.selection_cleared();
                }
            }
        });
    }

    /// One `commit` from the live VTE. Typing, a click or a wheel notch aimed
    /// at the program is the user acting on it and releases the hold. libvte
    /// also commits what it generates on its own — a focus report on every
    /// Alt+Tab once the program enabled DECSET 1004 (claude, codex and kimi
    /// all do), a motion report whenever the pointer moves under DECSET 1003,
    /// and its answers to the program's queries. None of those is the user
    /// letting go of the selection, so they leave the output parked.
    fn on_live_commit(&self, commit: &[u8], cpr_outstanding: bool) {
        let generated = classify_terminal_report(commit, cpr_outstanding)
            .is_some_and(|report| report.is_passive() || report.is_reply());
        if !generated {
            self.flush_now();
        }
    }

    pub(crate) fn begin_drag(&self) {
        self.dragging.set(true);
        self.hold_output();
    }

    fn hold_output(&self) {
        if !self.holding.replace(true) {
            self.notify_watch(true);
        }
    }

    pub(crate) fn end_drag(self: &Rc<Self>, selection_alive: bool) {
        if !self.dragging.replace(false) || !self.holding.get() {
            return;
        }
        if !selection_alive {
            self.flush_now();
        }
    }

    /// Returns true when the caller must skip normal processing. Overflow has
    /// already replayed the buffered bytes, including this chunk, in order.
    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    pub(super) fn is_holding(&self) -> bool {
        self.holding.get()
    }

    /// A partially dispatched read precedes any raw reads parked later.
    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    pub(super) fn park_parsed_prefix(&self, resume: impl FnOnce() + 'static) {
        debug_assert!(self.is_holding());
        let previous = self.parsed_prefix.replace(Some(Box::new(resume)));
        debug_assert!(previous.is_none());
        if self.parked.borrow().is_empty() {
            self.notify_state(true);
        }
    }

    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    pub(super) fn discard_on_close(&self) {
        self.holding.set(false);
        self.dragging.set(false);
        self.parked.borrow_mut().clear();
        self.parsed_prefix.borrow_mut().take();
    }

    pub(crate) fn try_buffer(&self, data: &[u8]) -> bool {
        if !self.holding.get() {
            return false;
        }
        let (first_park, overflow) = {
            let mut parked = self.parked.borrow_mut();
            let was_empty = parked.is_empty() && self.parsed_prefix.borrow().is_none();
            parked.extend_from_slice(data);
            (
                was_empty && !parked.is_empty(),
                parked.len() > MAX_PARKED_BYTES,
            )
        };
        if first_park {
            self.notify_state(true);
        }
        if overflow {
            self.flush_now();
        }
        true
    }

    fn selection_cleared(&self) {
        if self.holding.get() && !self.dragging.get() {
            self.flush_now();
        }
    }

    pub(crate) fn flush_now(&self) {
        if !self.holding.replace(false) {
            return;
        }
        let parked = std::mem::take(&mut *self.parked.borrow_mut());
        let prefix = self.parsed_prefix.take();
        if let Some(released) = self.release_cb.borrow().as_ref() {
            released();
        }
        if parked.is_empty() && prefix.is_none() {
            self.notify_watch(false);
            return;
        }
        self.notify_state(false);
        if let Some(prefix) = prefix {
            prefix();
        }
        if !parked.is_empty() {
            if let Some(flush) = self.flush_cb.borrow().as_ref() {
                flush(parked);
            }
        }
        // Replay may finish/change the command. Attach only after its final facts.
        self.notify_watch(false);
    }

    /// Run an irreversible follow-up only after parked bytes have re-entered
    /// the normal pipeline. PTY exit and direct control writes use this helper
    /// so teardown/input cannot overtake the stream tail.
    pub(crate) fn flush_then(&self, action: impl FnOnce()) {
        self.flush_now();
        action();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{feed_hold_eligible, SelectionFeedHold, MAX_PARKED_BYTES};
    use crate::block_view::{BlockState, MouseEncoding, MouseMode, MouseReporting};

    type FlushLog = Rc<RefCell<Vec<Vec<u8>>>>;

    fn hold_with_log() -> (Rc<SelectionFeedHold>, FlushLog) {
        let hold = SelectionFeedHold::new();
        let log: FlushLog = Rc::new(RefCell::new(Vec::new()));
        let log_for_flush = log.clone();
        hold.set_flush(move |bytes| log_for_flush.borrow_mut().push(bytes));
        (hold, log)
    }

    const SGR_ANY: MouseReporting = MouseReporting::new(MouseMode::AnyEvent, MouseEncoding::Sgr);

    #[test]
    fn releasing_an_empty_hold_notifies_the_external_selection_owner_once() {
        let hold = SelectionFeedHold::new();
        let count = Rc::new(std::cell::Cell::new(0));
        let observed = count.clone();
        hold.set_release_listener(move || observed.set(observed.get() + 1));
        hold.begin_drag();
        hold.flush_now();
        hold.flush_now();
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn eligibility_requires_streaming_or_shift_for_mouse_reporting() {
        // An encoding with no tracking mode reports nothing, so VTE keeps
        // its own local selection.
        assert!(feed_hold_eligible(
            BlockState::CollectingOutput,
            MouseReporting::new(MouseMode::None, MouseEncoding::Sgr),
            false
        ));
        assert!(feed_hold_eligible(
            BlockState::CollectingOutput,
            MouseReporting::OFF,
            false
        ));
        assert!(feed_hold_eligible(
            BlockState::AltScreen,
            MouseReporting::OFF,
            false
        ));
        assert!(feed_hold_eligible(
            BlockState::RawFallback,
            MouseReporting::OFF,
            false
        ));
        assert!(!feed_hold_eligible(
            BlockState::Idle,
            MouseReporting::OFF,
            false
        ));
        assert!(!feed_hold_eligible(
            BlockState::AwaitingCommand,
            MouseReporting::OFF,
            false
        ));
        assert!(!feed_hold_eligible(
            BlockState::CollectingOutput,
            SGR_ANY,
            false
        ));
        assert!(feed_hold_eligible(
            BlockState::CollectingOutput,
            SGR_ANY,
            true
        ));
        assert!(!feed_hold_eligible(BlockState::Idle, SGR_ANY, true));
    }

    #[test]
    fn parks_bytes_only_while_holding() {
        let (hold, log) = hold_with_log();
        assert!(!hold.try_buffer(b"live"));
        hold.begin_drag();
        assert!(hold.try_buffer(b"parked"));
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn drag_end_without_selection_flushes_in_order() {
        let (hold, log) = hold_with_log();
        hold.begin_drag();
        assert!(hold.try_buffer(b"one "));
        assert!(hold.try_buffer(b"two"));
        hold.end_drag(false);
        assert_eq!(log.borrow().as_slice(), [b"one two".to_vec()]);
        assert!(!hold.try_buffer(b"after"));
    }

    #[test]
    fn surviving_selection_keeps_feed_parked_until_copy_or_input() {
        let (hold, log) = hold_with_log();
        hold.begin_drag();
        assert!(hold.try_buffer(b"codex redraw"));
        hold.end_drag(true);
        assert!(hold.try_buffer(b" stays parked"));
        assert!(log.borrow().is_empty());
        hold.flush_now();
        assert_eq!(
            log.borrow().as_slice(),
            [b"codex redraw stays parked".to_vec()]
        );
    }

    #[test]
    fn selection_cleared_flushes_only_after_drag() {
        let (hold, log) = hold_with_log();
        hold.begin_drag();
        assert!(hold.try_buffer(b"kept"));
        hold.selection_cleared();
        assert!(log.borrow().is_empty());
        hold.dragging.set(false);
        hold.selection_cleared();
        assert_eq!(log.borrow().as_slice(), [b"kept".to_vec()]);
    }

    #[test]
    fn overflow_releases_hold_immediately() {
        let (hold, log) = hold_with_log();
        hold.begin_drag();
        let big = vec![b'x'; MAX_PARKED_BYTES];
        assert!(hold.try_buffer(&big));
        assert!(log.borrow().is_empty());
        assert!(hold.try_buffer(b"y"));
        assert_eq!(log.borrow().len(), 1);
        assert_eq!(log.borrow()[0].len(), MAX_PARKED_BYTES + 1);
        assert!(!hold.try_buffer(b"live"));
    }

    #[test]
    fn ended_drag_without_hold_is_noop() {
        let (hold, log) = hold_with_log();
        hold.end_drag(true);
        hold.flush_now();
        assert!(log.borrow().is_empty());
        assert!(!hold.try_buffer(b"live"));
    }

    #[test]
    fn libvte_generated_commits_leave_a_selection_parked() {
        let (hold, log) = hold_with_log();
        hold.begin_drag();
        assert!(hold.try_buffer(b"codex redraw"));
        hold.end_drag(true);
        // Alt+Tab away and back under DECSET 1004, the pointer drifting under
        // DECSET 1003, and the program's DA1/DECRQM/XTVERSION/CPR answers.
        for commit in [
            &b"\x1b[O"[..],
            b"\x1b[I",
            b"\x1b[<35;10;5M",
            b"\x1b[?61;1;21;22c",
            b"\x1b[?2026;4$y",
            b"\x1bP>|VTE(7600)\x1b\\",
        ] {
            hold.on_live_commit(commit, false);
            assert!(hold.try_buffer(b"."), "{commit:?} released the hold");
        }
        hold.on_live_commit(b"\x1b[3;1R", true);
        assert!(hold.try_buffer(b"."), "an awaited CPR released the hold");
        assert!(log.borrow().is_empty());

        // The same shape with no CPR asked for is Shift+F3: a key.
        hold.on_live_commit(b"\x1b[1;2R", false);
        assert_eq!(log.borrow().len(), 1);
    }

    #[test]
    fn typing_clicks_and_wheel_notches_still_release_the_hold() {
        for commit in [
            &b"a"[..],
            b"\r",
            b"\x1b",
            b"\x1b[A",
            // A press and a release aimed at the program, and a wheel notch.
            b"\x1b[<0;4;2M",
            b"\x1b[<0;4;2m",
            b"\x1b[<64;4;2M",
        ] {
            let (hold, log) = hold_with_log();
            hold.begin_drag();
            assert!(hold.try_buffer(b"parked"));
            hold.end_drag(true);
            hold.on_live_commit(commit, false);
            assert_eq!(
                log.borrow().as_slice(),
                [b"parked".to_vec()],
                "{commit:?} must release the hold"
            );
        }
    }

    #[test]
    fn followup_action_runs_after_parked_bytes_replay() {
        let hold = SelectionFeedHold::new();
        let order = Rc::new(RefCell::new(Vec::new()));
        let replay_order = order.clone();
        hold.set_flush(move |_| replay_order.borrow_mut().push("replay"));
        hold.begin_drag();
        assert!(hold.try_buffer(b"tail"));

        let action_order = order.clone();
        hold.flush_then(move || action_order.borrow_mut().push("exit-or-control"));
        assert_eq!(order.borrow().as_slice(), ["replay", "exit-or-control"]);
    }
    #[test]
    fn watch_hold_restores_only_after_replay_and_empty_release_is_observed() {
        let hold = SelectionFeedHold::new();
        let order = Rc::new(RefCell::new(Vec::new()));
        let log = order.clone();
        hold.set_watch_listener(move |held| {
            log.borrow_mut()
                .push(if held { "retire" } else { "restore" })
        });
        let log = order.clone();
        hold.set_release_listener(move || log.borrow_mut().push("selection-release"));
        let log = order.clone();
        hold.set_flush(move |_| log.borrow_mut().push("replay"));
        hold.begin_drag();
        hold.try_buffer(b"data");
        hold.flush_now();
        assert_eq!(
            &*order.borrow(),
            &["retire", "selection-release", "replay", "restore"]
        );
        order.borrow_mut().clear();
        hold.begin_drag();
        hold.flush_now();
        assert_eq!(
            &*order.borrow(),
            &["retire", "selection-release", "restore"]
        );
    }
}
