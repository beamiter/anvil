//! Opt-in evidence for native work-card frames and body animation submissions.
use super::gtk;
use gtk::prelude::*;
use serde_json::json;
use std::{cell::RefCell, rc::Rc, time::Duration};

const WAIT_US: i64 = 4_000_000;
const MAX_FRAMES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Metric {
    Click,
    CardOpened,
    LocalFact,
    Cancel,
}

impl Metric {
    fn key(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::CardOpened => "card_opened",
            Self::LocalFact => "local_fact",
            Self::Cancel => "cancel",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Motion {
    Animated,
    Static,
    Hidden,
}

impl Motion {
    fn key(self) -> &'static str {
        match self {
            Self::Animated => "animated",
            Self::Static => "static",
            Self::Hidden => "hidden",
        }
    }
}

struct Mark {
    metric: Metric,
    value: u64,
    marked_us: i64,
    widget: gtk::glib::WeakRef<gtk::Widget>,
}

struct NativeFrame {
    mark: Mark,
    frame: i64,
    clock: gtk::gdk::FrameClock,
    surface: gtk::gdk::Surface,
}

#[derive(Default)]
struct State {
    marks: Vec<Mark>,
    frames: Vec<NativeFrame>,
    polling: bool,
    motion: Option<Motion>,
    animation_submissions: u64,
}

#[derive(Clone)]
pub(crate) struct Trace(Rc<RefCell<State>>);

impl Trace {
    pub(crate) fn requested() -> Option<Self> {
        (std::env::var("EVA_COMPANION_NATIVE_TRACE").as_deref() == Ok("1")).then(|| {
            emit(json!({"kind": "ready", "clock": "CLOCK_MONOTONIC"}));
            Self(Rc::new(RefCell::new(State::default())))
        })
    }

    /// Call at the commit of the exact observed widget state, on the UI thread.
    pub(crate) fn mark(&self, metric: Metric, value: u64, widget: &impl IsA<gtk::Widget>) {
        let mut state = self.0.borrow_mut();
        state.marks.retain(|mark| mark.metric != metric);
        state.marks.push(Mark {
            metric,
            value,
            marked_us: gtk::glib::monotonic_time(),
            widget: widget.upcast_ref::<gtk::Widget>().downgrade(),
        });
    }

    /// Call from the existing after-paint handler for the same native surface.
    pub(crate) fn after_paint(&self, clock: &gtk::gdk::FrameClock, surface: &gtk::gdk::Surface) {
        let now = gtk::glib::monotonic_time();
        let frame = clock.frame_counter();
        if frame < 0 || surface.is_destroyed() {
            return;
        }
        let mut state = self.0.borrow_mut();
        let marks = std::mem::take(&mut state.marks);
        for mark in marks {
            if now - mark.marked_us >= WAIT_US {
                continue;
            }
            let Some(widget) = mark.widget.upgrade() else {
                continue;
            };
            if widget.is_mapped()
                && widget.width() > 0
                && widget.height() > 0
                && widget.native().and_then(|native| native.surface()).as_ref() == Some(surface)
            {
                if state.frames.len() < MAX_FRAMES {
                    state.frames.push(NativeFrame {
                        mark,
                        frame,
                        clock: clock.clone(),
                        surface: surface.clone(),
                    });
                }
            } else {
                state.marks.push(mark);
            }
        }
        if state.frames.is_empty() || state.polling {
            return;
        }
        state.polling = true;
        drop(state);
        let weak = Rc::downgrade(&self.0);
        // The observer never queues draws. This source only reads timestamps
        // while an actual marked frame is awaiting compositor feedback.
        gtk::glib::timeout_add_local(Duration::from_millis(8), move || {
            let Some(state) = weak.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            let mut state = state.borrow_mut();
            state.frames.retain(poll_frame);
            if state.frames.is_empty() {
                state.polling = false;
                gtk::glib::ControlFlow::Break
            } else {
                gtk::glib::ControlFlow::Continue
            }
        });
    }

    pub(crate) fn animation_submitted(&self) {
        let mut state = self.0.borrow_mut();
        state.animation_submissions = state.animation_submissions.saturating_add(1);
    }

    pub(crate) fn observe_motion(&self, motion: Motion) {
        let mut state = self.0.borrow_mut();
        let previous = state.motion.replace(motion);
        if previous != Some(motion) {
            emit(
                json!({"kind": "motion", "previous": previous.map(Motion::key), "mode": motion.key(),
                        "at_ns": gtk::glib::monotonic_time() * 1000,
                        "submissions": state.animation_submissions}),
            );
        }
    }
}

fn poll_frame(frame: &NativeFrame) -> bool {
    if frame.surface.is_destroyed() || gtk::glib::monotonic_time() - frame.mark.marked_us >= WAIT_US
    {
        return false;
    }
    let Some(timings) = frame.clock.timings(frame.frame) else {
        return false;
    };
    if !timings.is_complete() {
        return true;
    }
    let presented_us = timings.presentation_time();
    if presented_us > 0 && presented_us >= frame.mark.marked_us {
        emit(
            json!({"kind": "presentation", "metric": frame.mark.metric.key(), "value": frame.mark.value,
                    "marked_ns": frame.mark.marked_us * 1000, "presented_ns": presented_us * 1000,
                    "serial": frame.frame + 1, "surface_id": format!("{:p}", frame.surface.as_ptr())}),
        );
    }
    false
}

fn emit(value: serde_json::Value) {
    log::info!(target: "eva_native_latency", "EVA_NATIVE_LATENCY {value}");
}
