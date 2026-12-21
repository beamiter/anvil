//! Smooth the *presented* rows of a local fullscreen Codex transcript. GTK
//! still sends the original wheel event. No extra input, history, or PTY resize.
use super::gtk;
use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use jterm_gtk_view::{EmbeddedTerminal, Pty};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[path = "codex_preview/motion.rs"]
mod motion;
use motion::{Band, Travel};

struct Gesture {
    deadline: i64,
    direction: i32,
    waiting_since: Option<i64>,
    initial_height: i32,
    before: glib::GString,
    size: (i32, i32),
    travel: Option<Travel<gsk::RenderNode>>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ScrollClip {
        pub(super) view: glib::WeakRef<gtk::TextView>,
        pub(super) last: RefCell<Option<gsk::RenderNode>>,
        pub(super) gesture: RefCell<Option<Gesture>>,
        pub(super) changed: Cell<bool>,
        pub(super) validated: Cell<bool>,
        pub(super) layout: Cell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
        pub(super) tick: Cell<Option<gtk::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScrollClip {
        const NAME: &'static str = "JtermCodexScrollClip";
        type Type = super::ScrollClip;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for ScrollClip {
        fn dispose(&self) {
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for ScrollClip {
        fn unmap(&self) {
            if let Some(tick) = self.tick.take() {
                tick.remove();
            }
            self.obj().end_frames();
            self.gesture.take();
            self.last.take();
            self.parent_unmap();
        }

        fn snapshot(&self, out: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(child) = obj.first_child() else {
                return;
            };
            let snapshot = gtk::Snapshot::new();
            obj.snapshot_child(&child, &snapshot);
            let Some(node) = snapshot.to_node() else {
                self.last.take();
                self.gesture.take();
                return;
            };
            let now = glib::monotonic_time();
            let active = self
                .gesture
                .take()
                .filter(|g| g.size == (obj.width(), obj.height()) && now <= g.deadline);
            let (Some(mut gesture), Some(view)) = (active, self.view.upgrade()) else {
                out.append_node(&node);
                self.last.replace(Some(node));
                return;
            };
            let previous = self.last.take();
            let mut current = node;
            if self.changed.get() {
                // GtkTextView invalidates its cached lines asynchronously.
                // A changed buffer can still snapshot the *old* glyphs here,
                // particularly if a preceding wheel already queued a draw.
                // Keep presenting the last valid frame until GTK validates
                // the new text, including the terminal's delayed CJK row fit.
                let ready = self.validated.get() && gesture.ready(&view, now);
                match previous {
                    Some(last) if !ready => current = last,
                    previous => {
                        self.changed.set(false);
                        gesture.waiting_since = None;
                        gesture.update(&obj, &view, previous, now);
                    }
                }
            }
            let mut animated = false;
            if let Some(travel) = &gesture.travel {
                let remaining = travel.remaining(now).round() as i32;
                if remaining != 0 {
                    super::draw(out, &current, travel, remaining, obj.width(), obj.height());
                    animated = true;
                } else {
                    gesture.travel = None;
                }
            }
            if !animated {
                out.append_node(&current);
            }
            self.last.replace(Some(current));
            self.gesture.replace(Some(gesture));
        }
    }
}

glib::wrapper! {
    pub struct ScrollClip(ObjectSubclass<imp::ScrollClip>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn content_height(view: &gtk::TextView) -> i32 {
    let (y, height) = view.line_yrange(&view.buffer().end_iter());
    y + height
}

impl Gesture {
    fn ready(&mut self, view: &gtk::TextView, now: i64) -> bool {
        let start = *self.waiting_since.get_or_insert(now);
        // A fallback font can enlarge the grid for one or two frames.
        // Never wait indefinitely for a fit that GTK cannot provide.
        let height = content_height(view);
        now - start >= 80_000
            || height <= self.initial_height + 1
            || height <= view.visible_rect().height() + 1
    }

    fn update(
        &mut self,
        clip: &ScrollClip,
        view: &gtk::TextView,
        previous: Option<gsk::RenderNode>,
        now: i64,
    ) {
        let text = super::painted(view);
        if text == self.before {
            return;
        }
        let old = std::mem::replace(&mut self.before, text);
        let travel = self.travel.take();
        let Some(previous) = previous else { return };
        let Some(shift) = motion::detect(old.as_str(), self.before.as_str(), self.direction) else {
            return;
        };
        // GTK may pad CJK rows or round a scaled font differently. Only
        // translate a run with a uniform, measured paragraph stride.
        let Some(band) = layout(view, clip, shift.band) else {
            return;
        };
        let (region, stride) = band;
        self.travel = Some(Travel::advance(
            travel,
            region,
            shift.rows * stride,
            now,
            previous,
        ));
        self.deadline = now + 110_000;
    }
}

fn layout(
    view: &gtk::TextView,
    clip: &ScrollClip,
    rows: std::ops::Range<usize>,
) -> Option<(Band, i32)> {
    let buffer = view.buffer();
    let (y, stride) = view.line_yrange(&buffer.iter_at_line(rows.start as i32)?);
    let (last, height) = view.line_yrange(&buffer.iter_at_line(rows.end as i32 - 1)?);
    let span = rows.len() as i32 * stride;
    if stride <= 0 || height != stride || last + height - y != span {
        return None;
    }
    let (_, top) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, 0, y);
    let point = view.compute_point(clip, &graphene::Point::new(0.0, top as f32))?;
    let top = point.y().round() as i32;
    let bottom = top + span;
    // The final antialiased pixel of a sticky prompt can extend to the
    // next paragraph boundary. Keep that edge in the stationary layer.
    (top >= 0 && bottom <= clip.height()).then_some((
        Band {
            top: top + 1,
            bottom,
        },
        stride,
    ))
}

fn draw(
    out: &gtk::Snapshot,
    current: &gsk::RenderNode,
    travel: &Travel<gsk::RenderNode>,
    lag: i32,
    width: i32,
    height: i32,
) {
    let slice = |node: &gsk::RenderNode, lo: i32, hi: i32, offset: i32| {
        if hi <= lo {
            return;
        }
        out.push_clip(&graphene::Rect::new(
            0.,
            lo as f32,
            width as f32,
            (hi - lo) as f32,
        ));
        out.save();
        out.translate(&graphene::Point::new(0., offset as f32));
        out.append_node(node);
        out.restore();
        out.pop();
    };
    let Band { top, bottom } = travel.band;
    slice(current, 0, top, 0);
    slice(current, bottom, height, 0);
    // Fill only the exposed strip from each previous frame. Never stretch,
    // blend or double-paint text at the boundary between raw snapshots.
    let mut offset = -lag.clamp(top - bottom, bottom - top);
    slice(current, top + offset.max(0), bottom + offset.min(0), offset);
    for (delta, node) in &travel.edges {
        let next = offset + delta;
        if offset < 0 {
            slice(node, bottom + offset, bottom + next.min(0), next);
        } else {
            slice(node, top + next.max(0), top + offset, next);
        }
        if next.signum() != offset.signum() {
            break;
        }
        offset = next;
    }
}

impl ScrollClip {
    fn end_frames(&self) {
        if let Some((clock, handler)) = self.imp().layout.take() {
            clock.disconnect(handler);
        }
    }

    fn cancel(&self) {
        if self.imp().gesture.take().is_some() {
            self.queue_draw();
        }
    }

    fn arm(&self, view: &gtk::TextView, direction: i32) {
        let deadline = glib::monotonic_time() + 180_000;
        let imp = self.imp();
        let mut pending = imp.gesture.borrow_mut();
        if let Some(gesture) = pending.as_mut() {
            gesture.direction = direction;
            gesture.deadline = deadline;
        } else {
            // The first wheel precedes the application's next grid. Do
            // not keep a copy of ordinary command output while idle.
            let before = super::painted(view);
            imp.changed.set(false);
            *pending = Some(Gesture {
                deadline,
                direction,
                waiting_since: None,
                initial_height: content_height(view),
                before,
                size: (self.width(), self.height()),
                travel: None,
            });
        }
        drop(pending);
        if let Some(tick) = imp.tick.take() {
            imp.tick.set(Some(tick));
            return;
        }
        // Layout runs after the PTY owner has published its rows in UPDATE.
        // Validate those paragraphs before the very first PAINT instead of
        // always spending an extra refresh on the old text. A late buffer
        // change revokes this validation and requests another layout.
        if let Some(clock) = self.frame_clock() {
            let weak = self.downgrade();
            let id = clock.connect_layout(move |_| {
                let Some(clip) = weak.upgrade() else { return };
                let imp = clip.imp();
                if imp.changed.get() {
                    if let Some(view) = imp.view.upgrade() {
                        content_height(&view);
                        view.queue_draw();
                        imp.validated.set(true);
                    }
                }
            });
            imp.layout.set(Some((clock, id)));
        }
        let tick = self.add_tick_callback(|clip, clock| {
            let imp = clip.imp();
            let active = imp
                .gesture
                .borrow()
                .as_ref()
                .is_some_and(|g| g.deadline >= glib::monotonic_time());
            if !active {
                imp.tick.take();
                clip.end_frames();
                clip.cancel();
                return glib::ControlFlow::Break;
            }
            if imp.changed.get() {
                clock.request_phase(gdk::FrameClockPhase::LAYOUT);
                clip.queue_draw();
            } else if imp
                .gesture
                .borrow()
                .as_ref()
                .is_some_and(|g| g.travel.is_some())
            {
                clip.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        imp.tick.set(Some(tick));
    }
}

pub(super) fn install<P: Pty>(terminal: &Rc<EmbeddedTerminal<P>>, pid: i32) {
    let view = terminal.pane().screen();
    let Some(scroll) = view.parent().and_downcast::<gtk::ScrolledWindow>() else {
        return;
    };
    let Some(overlay) = scroll.parent().and_downcast::<gtk::Overlay>() else {
        return;
    };
    if overlay.child().as_ref() != Some(scroll.upcast_ref()) {
        return;
    }
    let clip: ScrollClip = glib::Object::new();
    clip.imp().view.set(Some(view));
    overlay.set_child(Some(&clip));
    scroll.set_parent(&clip);
    let weak = clip.downgrade();
    view.buffer().connect_changed(move |_| {
        if let Some(clip) = weak
            .upgrade()
            .filter(|c| c.imp().gesture.borrow().is_some())
        {
            let imp = clip.imp();
            imp.validated.set(false);
            if !imp.changed.replace(true) {
                if let Some(clock) = clip.frame_clock() {
                    clock.request_phase(gdk::FrameClockPhase::LAYOUT);
                }
            }
        }
    });
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let owner = Rc::downgrade(terminal);
    let weak = clip.downgrade();
    events.connect_event(move |_, event| {
        let Some(clip) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if let Some(wheel) = event.downcast_ref::<gdk::ScrollEvent>() {
            let sign = match wheel.direction() {
                gdk::ScrollDirection::Up => 1,
                gdk::ScrollDirection::Down => -1,
                gdk::ScrollDirection::Smooth if wheel.deltas().1 < 0.0 => 1,
                gdk::ScrollDirection::Smooth if wheel.deltas().1 > 0.0 => -1,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(terminal) = owner.upgrade() {
                let pane = terminal.pane();
                let view = pane.screen();
                if !event
                    .modifier_state()
                    .intersects(gtk::accelerator_get_default_mod_mask())
                    && view.settings().is_gtk_enable_animations()
                    && !pane.has_selection()
                    && pane.view_is_attached()
                    && view.buffer().char_count() <= 128 * 1024
                    && terminal.inspect(|t| {
                        t.alternate_screen_active() && t.mouse_report_profile().is_some()
                    })
                    && crate::codex_preview::foreground_codex(pid).is_some()
                {
                    clip.arm(view, sign);
                    return glib::Propagation::Proceed;
                }
            }
            clip.cancel();
        } else if matches!(
            event.event_type(),
            gdk::EventType::KeyPress | gdk::EventType::ButtonPress | gdk::EventType::FocusChange
        ) {
            clip.cancel();
        }
        glib::Propagation::Proceed
    });
    clip.add_controller(events);
}
