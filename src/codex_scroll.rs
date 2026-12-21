//! Smooth the *presented* rows of a local fullscreen Codex transcript. GTK
//! still sends the original wheel event. No extra input, history, or PTY resize.
use super::{gtk, Grid};
use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use jterm_gtk_view::{EmbeddedTerminal, Pty};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[path = "codex_preview/motion.rs"]
mod motion;
use motion::{Band, Columns, Travel};

struct Gesture {
    deadline: i64,
    direction: i32,
    waiting_since: Option<i64>,
    initial_height: i32,
    before: Rc<glib::GString>,
    size: (i32, i32),
    travel: Vec<Travel<gsk::RenderNode>>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ScrollClip {
        pub(super) view: glib::WeakRef<gtk::TextView>,
        pub(super) grid: std::cell::OnceCell<Rc<Grid>>,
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
            // Mixed font fallback can give successive paragraphs different
            // heights. Paint each uniform run once and keep intervening rows
            // (plus all UI outside the moving area) on the newest frame.
            gesture
                .travel
                .retain(|motion| motion.remaining(now).round() != 0.);
            let mut fixed_top = 0;
            for motion in &gesture.travel {
                super::stationary(out, &current, fixed_top, motion.band.top, obj.width());
                super::draw(
                    out,
                    &current,
                    motion,
                    motion.remaining(now).round() as i32,
                    obj.width(),
                );
                fixed_top = motion.band.bottom;
            }
            if fixed_top == 0 {
                out.append_node(&current);
            } else {
                super::stationary(out, &current, fixed_top, obj.height(), obj.width());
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
        now - start >= 48_000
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
        let text = clip.text(view);
        if text == self.before {
            return;
        }
        let old = std::mem::replace(&mut self.before, text);
        let mut prior = std::mem::take(&mut self.travel);
        let Some(previous) = previous else { return };
        let Some((shift, columns)) = motion::detect_columns(
            old.as_str(),
            self.before.as_str(),
            self.direction,
            unicode_width::UnicodeWidthStr::width,
        ) else {
            return;
        };
        let Some(bands) = layout(view, clip, shift.band, columns, &self.before) else {
            return;
        };
        for (region, stride) in bands {
            if region.bottom - region.top <= shift.rows.abs() * stride {
                continue;
            }
            let old_motion = prior
                .iter()
                .position(|t| t.band == region)
                .map(|i| prior.swap_remove(i));
            self.travel.push(Travel::advance(
                old_motion,
                region,
                shift.rows * stride,
                now,
                previous.clone(),
            ));
        }
        self.deadline = now + 110_000;
    }
}

fn layout(
    view: &gtk::TextView,
    clip: &ScrollClip,
    rows: std::ops::Range<usize>,
    columns: Columns,
    text: &str,
) -> Option<Vec<(Band, i32)>> {
    let buffer = view.buffer();
    let mut runs: Vec<(Band, i32)> = Vec::new();
    // All rows share the same scroll origin and widget translation for
    // the duration of this synchronous layout. Only their glyph extents vary.
    let (x0, y0) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, 0, 0);
    let origin = view.compute_point(clip, &graphene::Point::new(x0 as f32, y0 as f32))?;
    let width = clip.width();
    let height = clip.height();
    let mut lines = text.split('\n').skip(rows.start);
    for row in rows {
        let line = lines.next()?;
        let (y, stride) = view.line_yrange(&buffer.iter_at_line(row as i32)?);
        let top = (origin.y() + y as f32).round() as i32;
        let bottom = top + stride;
        if stride <= 0 || top < 0 || bottom > height {
            return None;
        }

        // Measure the divider on this paragraph, not the tab header. CJK
        // fallback and fractional advances can change both X and Y.
        let edges = |col| {
            let index = motion::divider(line, col, unicode_width::UnicodeWidthStr::width)?;
            let offset = line[..index].chars().count();
            let iter = buffer.iter_at_line_offset(row as i32, offset as i32)?;
            if iter.char() != '│' {
                return None;
            }
            let rect = view.iter_location(&iter);
            let start = (origin.x() + rect.x() as f32).round() as i32;
            let end = start + rect.width();
            if start <= 0 || end <= start || end >= width {
                return None;
            }
            Some((start as usize, end as usize - 1))
        };
        let horizontal = match columns {
            Columns::All => Columns::All,
            Columns::Left(col) => Columns::Left(edges(col)?.0),
            Columns::Right(col) => Columns::Right(edges(col)?.1),
            Columns::Between(a, b) => Columns::Between(edges(a)?.1, edges(b)?.0),
        };
        if horizontal.range(width as usize).is_empty() {
            return None;
        }
        if let Some((band, height)) = runs.last_mut() {
            if band.bottom > top {
                return None;
            }
            if band.bottom == top && *height == stride {
                // Intersect moving columns. A stationary glyph must never
                // enter even a neighboring row's translated clip.
                band.columns = match (band.columns, horizontal) {
                    (Columns::Left(a), Columns::Left(b)) => Columns::Left(a.min(b)),
                    (Columns::Right(a), Columns::Right(b)) => Columns::Right(a.max(b)),
                    (Columns::Between(a, b), Columns::Between(c, d)) if a.max(c) + 1 < b.min(d) => {
                        Columns::Between(a.max(c), b.min(d))
                    }
                    (Columns::All, Columns::All) => Columns::All,
                    _ => return None,
                };
                band.bottom = bottom;
                continue;
            }
        }
        // Keep the antialiased edge of the sticky prompt on the live layer.
        let top = top + i32::from(runs.is_empty());
        runs.push((
            Band {
                columns: horizontal,
                top,
                bottom,
            },
            stride,
        ));
    }
    // Bound rendering work for pathological alternating line heights.
    runs.retain(|(band, stride)| band.bottom - band.top >= 3 * stride - 1);
    (runs.len() <= 8).then_some(runs)
}

fn stationary(out: &gtk::Snapshot, node: &gsk::RenderNode, top: i32, bottom: i32, width: i32) {
    if top < bottom {
        out.push_clip(&graphene::Rect::new(
            0.,
            top as f32,
            width as f32,
            (bottom - top) as f32,
        ));
        out.append_node(node);
        out.pop();
    }
}

fn draw(
    out: &gtk::Snapshot,
    current: &gsk::RenderNode,
    travel: &Travel<gsk::RenderNode>,
    lag: i32,
    width: i32,
) {
    let Band {
        top,
        bottom,
        columns,
    } = travel.band;
    let horizontal = columns.range(width as usize);
    let x = horizontal.start as i32;
    let right = horizontal.end as i32;
    // The opposite side, including the divider, is always the newest grid.
    for (left, extent) in [(0, x), (right, width - right)] {
        if extent > 0 {
            out.push_clip(&graphene::Rect::new(
                left as f32,
                top as f32,
                extent as f32,
                (bottom - top) as f32,
            ));
            out.append_node(current);
            out.pop();
        }
    }
    let slice = |node: &gsk::RenderNode, lo: i32, hi: i32, offset: i32| {
        if hi <= lo {
            return;
        }
        out.push_clip(&graphene::Rect::new(
            x as f32,
            lo as f32,
            (right - x) as f32,
            (hi - lo) as f32,
        ));
        out.save();
        out.translate(&graphene::Point::new(0., offset as f32));
        out.append_node(node);
        out.restore();
        out.pop();
    };
    // One raw previous frame covers the entire exposed strip.
    let offset = -lag.clamp(top - bottom, bottom - top);
    slice(current, top + offset.max(0), bottom + offset.min(0), offset);
    let (lo, hi) = if offset < 0 {
        (bottom + offset, bottom)
    } else {
        (top, top + offset)
    };
    slice(&travel.old, lo, hi, offset + travel.delta);
}

impl ScrollClip {
    fn text(&self, view: &gtk::TextView) -> Rc<glib::GString> {
        self.imp()
            .grid
            .get()
            .expect("installed scroll clip")
            .text(view)
    }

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
            // A second notch can arrive while the first row-fit timer is
            // pending. Give its own output the same bounded fit window.
            gesture.waiting_since = None;
            gesture.deadline = deadline;
        } else {
            // The first wheel precedes the application's next grid. Do
            // not keep a copy of ordinary command output while idle.
            let before = self.text(view);
            imp.changed.set(false);
            *pending = Some(Gesture {
                deadline,
                direction,
                waiting_since: None,
                initial_height: content_height(view),
                before,
                size: (self.width(), self.height()),
                travel: Vec::new(),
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
                .is_some_and(|g| !g.travel.is_empty())
            {
                clip.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        imp.tick.set(Some(tick));
    }
}

pub(super) fn install<P: Pty>(terminal: &Rc<EmbeddedTerminal<P>>, pid: i32, grid: &Rc<Grid>) {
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
    clip.imp().grid.get_or_init(|| grid.clone());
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
