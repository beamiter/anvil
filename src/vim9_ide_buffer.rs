//! Buffer text is shaped by Pango and painted by GTK from Vim's semantic RGB
//! render frames. No terminal cells, ANSI escapes, or VTE palette entries are
//! consulted here. VTE remains the PTY/input adapter and compatibility view.

use super::{gtk, EditorTerminal};
use gtk::{gdk, glib, pango, prelude::*, subclass::prelude::*};
use jterm_core::vim9::{
    Vim9BufferPosition, Vim9Command, Vim9CompletionAction, Vim9CursorBlink, Vim9InputSnapshot,
    Vim9PixelRect, Vim9PixelScroll, Vim9PointerPhase, Vim9RenderCursor, Vim9RenderFrame,
    Vim9RenderMetrics, Vim9RenderPopup, Vim9RenderRect, Vim9RenderRun, Vim9RenderStyle,
    Vim9RenderWindow, Vim9ScrollAccumulator, Vim9ScrollAnimation, Vim9Session, Vim9Viewport,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

const DEFAULT_FOREGROUND: u32 = 0xd9e0ee;
const DEFAULT_BACKGROUND: u32 = 0x121720;

type Metrics = Vim9RenderMetrics;

#[derive(Clone)]
struct Preedit {
    text: String,
    attributes: pango::AttrList,
    cursor: i32,
}

struct PresentedFrame {
    frame: Arc<Vim9RenderFrame>,
    metrics: Metrics,
    offsets: HashMap<i64, f32>,
    precision_windows: Vec<i64>,
    cursor: Option<Vim9PixelRect>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollSource {
    Discrete,
    Smooth,
    WaylandTouchpad(u32),
}

// Use the device timestamp when callbacks have queued behind a busy GTK
// frame. Event times wrap every 2^32 ms. A compositor with a different clock
// origin falls back to dispatch time. Never rewind a sampled animation.
fn touchpad_time(
    event_ms: u32,
    dispatch_ms: u32,
    now: std::time::Instant,
    floor: Option<std::time::Instant>,
) -> std::time::Instant {
    let age = dispatch_ms.wrapping_sub(event_ms);
    if event_ms == 0 || age > 120 {
        return now;
    }
    let sampled = now
        .checked_sub(std::time::Duration::from_millis(u64::from(age)))
        .unwrap_or(now);
    floor.map_or(sampled, |last| sampled.max(last).min(now))
}

#[derive(Clone, Copy)]
enum CompletionGesture {
    Click(i32),
    Wheel(f64),
}

struct SourceGesture {
    gesture: u64,
    request: u64,
    last: Vim9BufferPosition,
    pending: Option<(Vim9BufferPosition, Vim9PointerPhase)>,
    released: bool,
    edge: Option<DragEdge>,
}

/// A held drag samples the original split, even over its neighbour. Delay
/// the first step to avoid scrolling on a quick excursion across the border.
#[derive(Clone, Copy)]
struct DragEdge {
    x: f32,
    y: f32,
    down: bool,
    due: f64,
}

impl DragEdge {
    fn at(point: (f32, f32), clip: Vim9PixelRect, old: Option<Self>, now: f64) -> Option<Self> {
        let (x, y) = point;
        if !x.is_finite() || !y.is_finite() || (y >= clip.y && y < clip.y + clip.height) {
            return None;
        }
        let down = y >= clip.y + clip.height;
        let due = old
            .filter(|e| e.down == down)
            .map_or(now + 0.090, |e| e.due);
        Some(Self { x, y, down, due })
    }

    fn step(
        &mut self,
        shown: &PresentedFrame,
        last: Vim9BufferPosition,
        now: f64,
    ) -> Option<Vim9BufferPosition> {
        if now < self.due {
            return None;
        }
        let window = shown
            .frame
            .windows
            .iter()
            .find(|w| w.window == last.window)?;
        if !window.native_pointer
            || window.buffer != last.buffer
            || window.changedtick != last.changedtick
        {
            return None;
        }
        let metrics = shown.metrics;
        let clip = metrics.rect(&window.view)?;
        let edge_y = if self.down {
            clip.y + clip.height
        } else {
            clip.y
        };
        let distance = (self.y - edge_y).abs() / metrics.line_height;
        self.due = now + (0.100 - f64::from(distance) * 0.013).max(0.035);
        // Expose only the next *sampled* display row. A wrap can leave
        // topline unchanged. Never derive a Vim line or a byte from pixels.
        let direction = if self.down { -1.0 } else { 1.0 };
        let offset = shown
            .offsets
            .get(&window.window)
            .copied()
            .unwrap_or_default();
        // A fast flick can leave multiple whole rows translated while
        // Vim is responding. On reversal, reveal the next row of *that*
        // image before reaching into the opposite margin.
        let rows = (direction * offset / metrics.line_height).ceil();
        let view = Vim9Viewport::new(
            &shown.frame,
            window.window,
            metrics,
            direction * (rows + 1.0) * metrics.line_height,
        )?;
        let target = view.drag_anchor_at(self.x, self.y)?.position;
        (target != last).then_some(target)
    }
}

struct PaintState {
    cursor_blink: Vim9CursorBlink,
    cursor_on: bool,
    frame: Option<Arc<Vim9RenderFrame>>,
    metrics: Metrics,
    font: pango::FontDescription,
    font_generation: u64,
    ligatures: bool,
    focused: bool,
    preedit: Option<Preedit>,
    time: f64,
}

impl Default for PaintState {
    fn default() -> Self {
        Self {
            cursor_blink: Vim9CursorBlink::default(),
            cursor_on: true,
            frame: None,
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 0.0,
                line_height: 0.0,
            },
            font: pango::FontDescription::from_string("Monospace 12"),
            font_generation: 0,
            ligatures: true,
            focused: false,
            preedit: None,
            time: 0.0,
        }
    }
}

impl PaintState {
    fn restart_cursor_blink(&mut self) {
        self.cursor_blink.reset();
        self.cursor_on = true;
    }
}

/// Style buckets allow borrowed text lookup: a warm paint does not allocate
/// a new String for each syntax run just to query the layout cache.
struct StyledCache<T> {
    buckets: [HashMap<String, T>; 4],
}

impl<T> Default for StyledCache<T> {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| HashMap::new()),
        }
    }
}

impl<T> StyledCache<T> {
    fn bucket(bold: bool, italic: bool) -> usize {
        usize::from(bold) | (usize::from(italic) << 1)
    }

    fn get(&self, text: &str, bold: bool, italic: bool) -> Option<&T> {
        self.buckets[Self::bucket(bold, italic)].get(text)
    }

    fn get_or_insert_with(
        &mut self,
        text: &str,
        bold: bool,
        italic: bool,
        create: impl FnOnce() -> T,
    ) -> &T {
        let bucket = &mut self.buckets[Self::bucket(bold, italic)];
        if !bucket.contains_key(text) {
            bucket.insert(text.to_owned(), create());
        }
        &bucket[text]
    }

    fn len(&self) -> usize {
        self.buckets.iter().map(HashMap::len).sum()
    }

    fn clear(&mut self) {
        for bucket in &mut self.buckets {
            bucket.clear();
        }
    }
}

struct ShapedLayout {
    layout: pango::Layout,
    width: f32,
    baseline: f32,
}

type LayoutCache = StyledCache<ShapedLayout>;

/// Retain live shapes under cache pressure without reintroducing allocating
/// tuple keys. Style buckets preserve the same bold/italic shape identity.
fn trim_layout_cache<T>(frame: &Vim9RenderFrame, layouts: &mut StyledCache<T>) {
    if layouts.len() <= 4096 {
        return;
    }
    let live: HashSet<_> = frame
        .runs
        .iter()
        .chain(
            frame
                .windows
                .iter()
                .flat_map(|window| &window.overscan)
                .flat_map(|row| &row.runs),
        )
        .chain(frame.completion.iter().flat_map(|menu| &menu.runs))
        .chain(frame.popups.iter().flat_map(|popup| &popup.runs))
        .map(|run| {
            (
                StyledCache::<T>::bucket(run.style.bold, run.style.italic),
                run.text.as_str(),
            )
        })
        .collect();
    for (style, bucket) in layouts.buckets.iter_mut().enumerate() {
        bucket.retain(|text, _| live.contains(&(style, text.as_str())));
    }
}

/// Retain the immutable text/background scene independently of cursor, focus
/// and input-method overlays. A cursor-only frame reuses GTK render nodes.
struct TextScene {
    frame: Arc<Vim9RenderFrame>,
    metrics: Metrics,
    font_generation: u64,
    ligatures: bool,
    scale_factor: i32,
    node: gtk::gsk::RenderNode,
}

fn same_text_content(previous: &Vim9RenderFrame, next: &Vim9RenderFrame) -> bool {
    previous.default_style == next.default_style
        && previous.paint_views().eq(next.paint_views())
        && previous.runs.len() == next.runs.len()
        && (previous.runs == next.runs
            // Full frames arrive grouped by window; row deltas are grouped by
            // screen row. Compare the actual per-view painting order so that
            // their equivalent interleaving does not rebuild the text scene.
            || previous.paint_views().all(|view| {
                previous
                    .runs
                    .iter()
                    .filter(|run| view.contains(run.row, run.column))
                    .eq(next
                        .runs
                        .iter()
                        .filter(|run| view.contains(run.row, run.column)))
            }))
}

impl TextScene {
    fn matches(&self, state: &PaintState, frame: &Arc<Vim9RenderFrame>, scale_factor: i32) -> bool {
        self.metrics == state.metrics
            && self.font_generation == state.font_generation
            && self.ligatures == state.ligatures
            && self.scale_factor == scale_factor
            && (Arc::ptr_eq(&self.frame, frame) || same_text_content(&self.frame, frame))
    }
}

/// Popup text and completion stay in screen space. Cursor/focus snapshots
/// reuse this node independently of the buffer's scrolling text scene.
struct OverlayScene {
    frame: Arc<Vim9RenderFrame>,
    metrics: Metrics,
    font_generation: u64,
    ligatures: bool,
    scale_factor: i32,
    size: (i32, i32),
    node: Option<gtk::gsk::RenderNode>,
}

fn same_overlay_content(previous: &Vim9RenderFrame, next: &Vim9RenderFrame) -> bool {
    previous.default_style == next.default_style
        && previous.completion == next.completion
        && previous.popups == next.popups
}

impl OverlayScene {
    fn matches(
        &self,
        state: &PaintState,
        frame: &Arc<Vim9RenderFrame>,
        scale: i32,
        size: (i32, i32),
    ) -> bool {
        self.metrics == state.metrics
            && self.font_generation == state.font_generation
            && self.ligatures == state.ligatures
            && self.scale_factor == scale
            && self.size == size
            && (Arc::ptr_eq(&self.frame, frame) || same_overlay_content(&self.frame, frame))
    }
}

/// Each retained scene supplies rows exposed at the edge while a new Vim
/// viewport eases into place. Keeping the outgoing text prevents blank bands.
#[derive(Clone)]
struct ScrollScene {
    /// Display rows from this outgoing viewport to the current one. A closed
    /// fold is one row, so this is not a topline difference.
    rows: i64,
    node: gtk::gsk::RenderNode,
}

#[derive(Default)]
struct WindowMotion {
    animation: Vim9ScrollAnimation,
    history: Vec<ScrollScene>,
}

/// Short, screen-space travel between *acknowledged* Normal-mode positions.
/// The cursor and text have separate offsets. For example, holding j at
/// 'scrolloff' moves the text while the caret stays on the same screen row.
#[derive(Clone, Copy, Debug)]
struct Navigation {
    started: f64,
    dx: f32,
    dy: f32,
    dw: f32,
    scroll: f32,
}

impl Navigation {
    fn sample(self, now: f64) -> (f32, f32, f32, f32) {
        let elapsed = (now - self.started).max(0.0);
        let ease = |seconds: f64| (1.0 - elapsed / seconds).max(0.0).powi(3) as f32;
        let cursor = ease(0.060);
        let scroll = ease(0.100);
        (
            self.dx * cursor,
            // Ctrl-E / Ctrl-Y and touchpad handoffs move the cursor with
            // its glyph. Independent motion still uses the shorter easing.
            self.dy
                * if self.dy == self.scroll {
                    scroll
                } else {
                    cursor
                },
            self.scroll * scroll,
            self.dw * cursor,
        )
    }

    fn active(self, now: f64) -> bool {
        let (x, y, scroll, width) = self.sample(now);
        x.abs().max(y.abs()).max(scroll.abs()).max(width.abs()) >= 0.05
    }

    fn between(
        previous: &Vim9RenderFrame,
        next: &Vim9RenderFrame,
        metrics: Metrics,
        motion: Option<Self>,
        now: f64,
    ) -> Option<Self> {
        if !previous.supported
            || !next.supported
            || previous.mode != "n"
            || next.mode != "n"
            || previous.has_overlays()
            || next.has_overlays()
            || previous.window != next.window
            || previous.buffer != next.buffer
            || previous.changedtick != next.changedtick
            || previous.view != next.view
            || previous.rows != next.rows
            || previous.columns != next.columns
            || previous.default_style != next.default_style
            || previous.cursor.appearance != next.cursor.appearance
            || previous.cursor.row.abs_diff(next.cursor.row) > 3
            || previous.cursor.column.abs_diff(next.cursor.column) > 12
            || !previous
                .windows
                .iter()
                .map(|w| (w.window, &w.view))
                .eq(next.windows.iter().map(|w| (w.window, &w.view)))
        {
            return None;
        }
        let old = previous
            .windows
            .iter()
            .find(|w| w.window == previous.window)?;
        let new = next.windows.iter().find(|w| w.window == next.window)?;
        if !same_scroll_window(previous, next, old, new) {
            return None;
        }
        let shift = old.topline_shift(new)?;
        if shift.unsigned_abs() > 3
            || (shift != 0
                && !(old.native_pointer
                    && new.native_pointer
                    && old.native_scroll
                    && new.native_scroll))
        {
            return None;
        }
        let start = metrics.cursor_rect(&previous.cursor)?;
        let end = metrics.cursor_rect(&next.cursor)?;
        let (x, y, scroll, width) = motion.map_or((0.0, 0.0, 0.0, 0.0), |m| m.sample(now));
        let travel = Self {
            started: now,
            dx: x + start.x - end.x,
            dy: y + start.y - end.y,
            // Crossing between ASCII and CJK should grow/shrink the same
            // moving block, including on rapid direction changes.
            dw: width + start.width - end.width,
            scroll: scroll + shift as f32 * metrics.line_height,
        };
        // A missing margin must snap. Never expose a blank edge or accept a
        // click on pixels whose Vim source is unknown.
        Vim9Viewport::new(next, new.window, metrics, travel.scroll)?;
        if shift == 0 && start == end {
            return motion.filter(|m| m.active(now));
        }
        travel.active(now).then_some(travel)
    }
}

#[derive(Default)]
struct ScrollInput {
    fractions: Vim9ScrollAccumulator,
    pending: HashMap<i64, i32>,
    requested: HashMap<i64, f64>,
    after_key: Option<WheelHandoff>,
}

// A wheel event can arrive after Vim has handled a navigation key but
// before GTK has its new source rows. Keep painting the gesture locally,
// then submit against the new viewport. A key at EOF may produce none.
#[derive(Clone, Copy)]
struct WheelHandoff {
    window: i64,
    expects_scroll: bool,
    started: f64,
    lines: f64,
    direct: bool,
}

impl WheelHandoff {
    fn record(&mut self, lines: f64, direct: bool) {
        // A precision device takes over an unfinished notch. Reversing a
        // discrete wheel also replaces its unplayed tail.
        if self.direct != direct || (!direct && self.lines * lines < 0.0) {
            self.lines = 0.0;
        }
        self.lines = (self.lines + lines).clamp(-120.0, 120.0);
        self.direct = direct;
    }

    // An earlier key's cursor-only frame can arrive after Ctrl-E/Ctrl-Y.
    // Distinguish that from a new viewport and from a replacement source.
    fn viewport_moved(self, old: &Vim9RenderFrame, frame: &Vim9RenderFrame) -> Option<bool> {
        if old.window != self.window
            || frame.window != self.window
            || old.mode != "n"
            || frame.mode != "n"
        {
            return None;
        }
        let prior = old.windows.iter().find(|w| w.window == self.window)?;
        let next = frame.windows.iter().find(|w| w.window == self.window)?;
        if !same_scroll_window(old, frame, prior, next) || prior.scroll_ack != next.scroll_ack {
            return None;
        }
        Some((prior.topline, prior.skipcol) != (next.topline, next.skipcol))
    }

    fn follow(self, w: &Vim9RenderWindow, metrics: Metrics) -> Option<Vim9PixelScroll> {
        if self.lines == 0.0 || self.window != w.window {
            return None;
        }
        let mut fresh = Vim9PixelScroll::new(w, metrics)?;
        if self.direct {
            fresh.push(self.lines);
        } else {
            fresh.push_wheel(self.lines);
        }
        Some(fresh)
    }
}

/// Metadata distinguishes an explicit modern render-only window from old
/// producers whose optional native-input flags were absent on the wire.
fn render_only_window(window: &Vim9RenderWindow) -> bool {
    window.line_count > 0
        && !window.line_lengths.is_empty()
        && !window.native_pointer
        && !window.native_scroll
}

fn legacy_scroll_target(frame: &Vim9RenderFrame, window_id: i64) -> bool {
    frame
        .windows
        .iter()
        .any(|window| window.window == window_id && !render_only_window(window))
}

impl ScrollInput {
    fn retire_window(&mut self, window: i64) {
        self.fractions.discard(window);
        self.pending.remove(&window);
        self.requested.remove(&window);
    }

    fn retire_render_only(&mut self, frame: &Vim9RenderFrame) {
        for window in frame
            .windows
            .iter()
            .filter(|window| render_only_window(window))
        {
            self.retire_window(window.window);
        }
    }
}

fn paint_shifted_scene(
    snapshot: &gtk::Snapshot,
    node: &gtk::gsk::RenderNode,
    view: &gtk::graphene::Rect,
    offset: f32,
) {
    snapshot.save();
    snapshot.translate(&gtk::graphene::Point::new(0.0, offset));
    snapshot.push_clip(view);
    snapshot.append_node(node);
    snapshot.pop();
    snapshot.restore();
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct BufferSurface {
        pub(super) state: RefCell<PaintState>,
        pub(super) layouts: RefCell<LayoutCache>,
        pub(super) layout_context_serial: Cell<u32>,
        pub(super) render_scale: Cell<f32>,
        pub(super) text_scene: RefCell<Option<TextScene>>,
        pub(super) overlay_scene: RefCell<Option<OverlayScene>>,
        pub(super) motions: RefCell<HashMap<i64, WindowMotion>>,
        pub(super) scroll_input: RefCell<ScrollInput>,
        pub(super) pointer: Cell<Option<(f64, f64)>>,
        pub(super) pixels: RefCell<HashMap<i64, Vim9PixelScroll>>,
        pub(super) pixel_enabled: Cell<bool>,
        pub(super) touchpad_window: Cell<Option<i64>>,
        pub(super) scroll_clock: Cell<Option<std::time::Instant>>,
        pub(super) keyboard_at: Cell<Option<f64>>,
        pub(super) navigation: Cell<Option<Navigation>>,
        pub(super) wheel_animation: Cell<bool>,
        pub(super) completion_scroll: Cell<(u64, f64)>,
        pub(super) completion_press: Cell<Option<(u64, usize)>>,
        pub(super) source_gesture: RefCell<Option<SourceGesture>>,
        pub(super) gesture_sequence: Cell<u64>,
        pub(super) presented: RefCell<Option<PresentedFrame>>,
        #[cfg(test)]
        pub(super) painted_revision: Cell<u64>,
        #[cfg(test)]
        pub(super) scene_builds: Cell<usize>,
        #[cfg(test)]
        pub(super) overlay_builds: Cell<usize>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BufferSurface {
        const NAME: &'static str = "AnvilVim9BufferSurface";
        type Type = super::BufferSurface;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for BufferSurface {}

    impl WidgetImpl for BufferSurface {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let surface = self.obj();
            // Pango may update DPI/font options without changing GTK's integer
            // scale factor. Cached measurements and render nodes share that
            // context generation and must retire together.
            let serial = surface.pango_context().serial();
            if self.layout_context_serial.replace(serial) != serial {
                self.layouts.borrow_mut().clear();
                self.text_scene.borrow_mut().take();
                self.overlay_scene.borrow_mut().take();
                self.motions.borrow_mut().clear();
                self.navigation.set(None);
            }
            let state = self.state.borrow();
            let Some(frame) = state.frame.as_ref() else {
                self.presented.borrow_mut().take();
                self.overlay_scene.borrow_mut().take();
                return;
            };
            let metrics = state.metrics;
            if !metrics.is_valid() {
                self.presented.borrow_mut().take();
                return;
            }
            let keyboard_scroll = self
                .navigation
                .get()
                .is_some_and(|m| m.sample(state.time).2 != 0.0);
            // An acknowledged integer position can keep a live controller
            // for the next tiny input without reshaping text on every blink.
            let fractional = self
                .pixels
                .borrow()
                .values()
                .any(|s| s.offset(frame, metrics) != 0.0);
            if keyboard_scroll || fractional {
                paint_pixel_scene(
                    &surface,
                    snapshot,
                    &state,
                    frame,
                    &mut self.layouts.borrow_mut(),
                );
            } else {
                let mut scene = self.text_scene.borrow_mut();
                if !scene
                    .as_ref()
                    .is_some_and(|cached| cached.matches(&state, frame, surface.scale_factor()))
                {
                    #[cfg(test)]
                    self.scene_builds.set(self.scene_builds.get() + 1);
                    let mut layouts = self.layouts.borrow_mut();
                    *scene = build_text_scene(&surface, &state, frame, &mut layouts).map(|node| {
                        TextScene {
                            frame: frame.clone(),
                            metrics,
                            font_generation: state.font_generation,
                            ligatures: state.ligatures,
                            scale_factor: surface.scale_factor(),
                            node,
                        }
                    });
                }
                if let Some(scene) = scene.as_mut() {
                    // Advance the frame identity after reusing the same scene, so
                    // another focus/preedit snapshot is an O(1) pointer check.
                    scene.frame = frame.clone();
                    let motions = self.motions.borrow();
                    if motions.is_empty() {
                        snapshot.append_node(&scene.node);
                    } else {
                        for window in &frame.windows {
                            let view = view_rectangle(&window.view, metrics);
                            snapshot.push_clip(&view);
                            let (_, background, _) = colors(
                                window_normal_style(frame, window.window),
                                &frame.default_style,
                            );
                            snapshot.append_color(&rgb(background), &view);
                            if let Some(motion) = motions.get(&window.window) {
                                let offset = motion.animation.offset(state.time) as f32;
                                if let Some(outgoing) = motion.history.first() {
                                    let delta = outgoing.rows as f64;
                                    paint_shifted_scene(
                                        snapshot,
                                        &outgoing.node,
                                        &view,
                                        offset - (delta * f64::from(metrics.line_height)) as f32,
                                    );
                                }
                                paint_shifted_scene(snapshot, &scene.node, &view, offset);
                            } else {
                                snapshot.append_node(&scene.node);
                            }
                            snapshot.pop();
                        }
                    }
                }
                drop(scene);
            }
            // Scope follows focus even on a cursor-only delta. Draw separately
            // from retained text, at the same offset as this split's glyphs.
            for window in &frame.windows {
                let offset = surface.presentation_offset(&state, frame, window.window);
                for (rect, color) in
                    window.indent_guide_rects(metrics, offset, surface.render_scale())
                {
                    snapshot.append_color(&rgb(color), &graphene_rect(rect));
                }
            }
            let cursor = surface.projected_cursor();
            let mut ime_cursor = cursor;
            // Cursor and composition are transient layers over the retained
            // buffer scene, and never invalidate unchanged shaped text.
            for region in frame.paint_views() {
                let view = view_rectangle(region, metrics);
                snapshot.push_clip(&view);
                if frame.cursor.visible && region.contains(frame.cursor.row, frame.cursor.column) {
                    let Some(cursor) = cursor.map(graphene_rect) else {
                        snapshot.pop();
                        continue;
                    };
                    let (foreground, _, _) = colors(
                        window_normal_style(frame, frame.window),
                        &frame.default_style,
                    );
                    if let Some(preedit) = state.preedit.as_ref() {
                        ime_cursor =
                            paint_preedit(&surface, snapshot, &state, preedit, &cursor, &view);
                    } else if state.cursor_on {
                        if frame.cursor.appearance.is_some() {
                            paint_native_cursor(
                                &surface,
                                snapshot,
                                &state,
                                frame,
                                &cursor,
                                &self.layouts.borrow(),
                            );
                        } else {
                            paint_cursor(snapshot, &cursor, foreground, &frame.mode, state.focused);
                        }
                    }
                }
                snapshot.pop();
            }
            *self.presented.borrow_mut() = Some(PresentedFrame {
                frame: frame.clone(),
                metrics,
                offsets: frame
                    .windows
                    .iter()
                    .map(|w| {
                        (
                            w.window,
                            surface.presentation_offset(&state, frame, w.window),
                        )
                    })
                    .collect(),
                precision_windows: self
                    .pixels
                    .borrow()
                    .keys()
                    .copied()
                    .chain(keyboard_scroll.then_some(frame.window))
                    .collect(),
                cursor: ime_cursor,
            });
            paint_active_split(&surface, snapshot, &state, frame);
            paint_retained_overlays(
                &surface,
                snapshot,
                &state,
                frame,
                &mut self.layouts.borrow_mut(),
                &mut self.overlay_scene.borrow_mut(),
            );
            #[cfg(test)]
            self.painted_revision.set(frame.revision);
        }
    }
}

glib::wrapper! {
    pub struct BufferSurface(ObjectSubclass<imp::BufferSurface>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn paint_active_split(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
) {
    if frame.windows.len() < 2 {
        return;
    }
    let Some(window) = frame
        .windows
        .iter()
        .find(|window| window.window == frame.window)
    else {
        return;
    };
    let view = view_rectangle(&window.view, state.metrics);
    let under = window_normal_style(frame, frame.window);
    let (foreground, background, _) = colors(under, &frame.default_style);
    let accent = frame
        .cursor
        .appearance
        .as_ref()
        .map_or(foreground, |cursor| {
            let (_, caret) = cursor.colors(under, &frame.default_style);
            if caret == background {
                foreground
            } else {
                caret
            }
        });
    let mut color = rgb(accent);
    color.set_alpha(if state.focused { 0.60 } else { 0.24 });
    let edge = (1.0 / surface.render_scale())
        .min(view.width() * 0.5)
        .min(view.height() * 0.5);
    // Overlay only the inside edge of the active text viewport. Its position
    // is fixed during pixel scrolling and cannot cover a Vim separator or
    // status row. Completion paints afterward, above this transient layer.
    for rect in [
        gtk::graphene::Rect::new(view.x(), view.y(), view.width(), edge),
        gtk::graphene::Rect::new(
            view.x(),
            view.y() + view.height() - edge,
            view.width(),
            edge,
        ),
        gtk::graphene::Rect::new(view.x(), view.y() + edge, edge, view.height() - edge * 2.0),
        gtk::graphene::Rect::new(
            view.x() + view.width() - edge,
            view.y() + edge,
            edge,
            view.height() - edge * 2.0,
        ),
    ] {
        snapshot.append_color(&color, &rect);
    }
}

/// Elide fills already supplied by the window backdrop. Once a row contains
/// another color, preserve all later fills: a Normal run may erase a guide or
/// selection beneath it. Empty sets allocate nothing for ordinary source text.
struct BackgroundRows {
    normal: u32,
    changed: HashSet<usize>,
}

impl BackgroundRows {
    fn new(normal: u32) -> Self {
        Self {
            normal,
            changed: HashSet::new(),
        }
    }

    fn needs_fill(&mut self, row: usize, background: u32) -> bool {
        if background != self.normal {
            self.changed.insert(row);
            true
        } else {
            self.changed.contains(&row)
        }
    }
}

fn build_text_scene(
    surface: &BufferSurface,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    layouts: &mut LayoutCache,
) -> Option<gtk::gsk::RenderNode> {
    let snapshot = gtk::Snapshot::new();
    let metrics = state.metrics;
    let baseline = row_baseline(surface, state);
    // Clip and cover each Vim editing window independently. A single
    // bounding rectangle would erase live PTY status lines, split
    // separators and plugin-owned chrome between the native panes.
    trim_layout_cache(frame, layouts);
    for (index, region) in frame.paint_views().enumerate() {
        let view = view_rectangle(region, metrics);
        snapshot.push_clip(&view);
        let window = frame
            .windows
            .get(index)
            .map_or(frame.window, |window| window.window);
        let (_, background, _) = colors(window_normal_style(frame, window), &frame.default_style);
        snapshot.append_color(&rgb(background), &view);
        let mut backgrounds = BackgroundRows::new(background);

        // Paint backgrounds before ink so a subsequent syntax run
        // cannot erase italic glyphs from the previous run.
        for run in frame
            .runs
            .iter()
            .filter(|run| region.contains(run.row, run.column))
        {
            let (_, background, _) = colors(&run.style, &frame.default_style);
            if !backgrounds.needs_fill(run.row, background) {
                continue;
            }
            snapshot.append_color(
                &rgb(background),
                &gtk::graphene::Rect::new(
                    metrics.origin_x + run.column as f32 * metrics.cell_width,
                    metrics.origin_y + run.row as f32 * metrics.line_height,
                    run.cells as f32 * metrics.cell_width,
                    metrics.line_height,
                ),
            );
        }

        // Layouts are cached across cursor and viewport updates. Pango
        // shapes a complete same-style run, including font fallback and
        // supported ligatures; GTK retains device-independent text nodes.
        for run in frame
            .runs
            .iter()
            .filter(|run| region.contains(run.row, run.column))
        {
            let x = metrics.origin_x + run.column as f32 * metrics.cell_width;
            let y = metrics.origin_y + run.row as f32 * metrics.line_height;
            let width = run.cells as f32 * metrics.cell_width;
            paint_text_run(
                surface,
                &snapshot,
                state,
                run,
                &frame.default_style,
                Vim9PixelRect {
                    x,
                    y,
                    width,
                    height: metrics.line_height,
                },
                baseline,
                decoration_phase_x(frame, run, metrics),
                &view,
                layouts,
            );
        }

        snapshot.pop();
    }
    snapshot.to_node()
}

fn paint_pixel_scene(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    layouts: &mut LayoutCache,
) {
    let metrics = state.metrics;
    let baseline = row_baseline(surface, state);
    trim_layout_cache(frame, layouts);
    for window in &frame.windows {
        let offset = surface.presentation_offset(state, frame, window.window);
        let Some(view) = Vim9Viewport::new(frame, window.window, metrics, offset) else {
            continue;
        };
        snapshot.push_clip(&graphene_rect(view.clip()));
        let (_, background, _) = colors(
            window_normal_style(frame, window.window),
            &frame.default_style,
        );
        snapshot.append_color(&rgb(background), &graphene_rect(view.clip()));
        let mut backgrounds = BackgroundRows::new(background);
        for projected in view.runs() {
            let (_, background, _) = colors(&projected.run.style, &frame.default_style);
            // Pixel Y identifies the presented row, including overscan whose
            // source run.row may alias a visible row's coordinate.
            if backgrounds.needs_fill(projected.rect.y.to_bits() as usize, background) {
                snapshot.append_color(&rgb(background), &graphene_rect(projected.clip));
            }
        }
        for projected in view.runs() {
            paint_text_run(
                surface,
                snapshot,
                state,
                projected.run,
                &frame.default_style,
                projected.rect,
                baseline,
                decoration_phase_x(frame, projected.run, metrics),
                &graphene_rect(view.clip()),
                layouts,
            );
        }
        snapshot.pop();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_run(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    run: &Vim9RenderRun,
    normal: &Vim9RenderStyle,
    rect: Vim9PixelRect,
    baseline: f32,
    decoration_phase: f32,
    clip: &gtk::graphene::Rect,
    layouts: &mut LayoutCache,
) {
    // Snapshot clips apply on the GPU. Reject invisible ink before Pango
    // shaping or Cairo path construction, while retaining italic overhang.
    let overhang = state.metrics.line_height * 0.25;
    if clip_run_rect(
        Vim9PixelRect {
            x: rect.x - overhang,
            width: rect.width + overhang * 2.0,
            ..rect
        },
        clip,
    )
    .is_none()
    {
        return;
    }
    let x = rect.x;
    let y = rect.y;
    let width = rect.width;
    let (foreground, _, special) = colors(&run.style, normal);
    if !run.text.is_empty() && width > 0.0 {
        // Spaces have no glyph ink; their background and decorations remain.
        if run.text.bytes().any(|byte| byte != b' ') {
            let shaped =
                layouts.get_or_insert_with(&run.text, run.style.bold, run.style.italic, || {
                    let layout = surface.create_pango_layout(Some(&run.text));
                    let mut font = state.font.clone();
                    if run.style.bold {
                        font.set_weight(pango::Weight::Bold);
                    }
                    if run.style.italic {
                        font.set_style(pango::Style::Italic);
                    }
                    layout.set_font_description(Some(&font));
                    layout.set_single_paragraph_mode(true);
                    layout.set_auto_dir(false);
                    let attributes = pango::AttrList::new();
                    attributes.insert(pango::AttrFontFeatures::new(if state.ligatures {
                        "calt=1,liga=1"
                    } else {
                        "calt=0,liga=0"
                    }));
                    layout.set_attributes(Some(&attributes));
                    let (_, logical) = layout.extents();
                    let width = logical.width() as f32 / pango::SCALE as f32;
                    let baseline = layout.baseline() as f32 / pango::SCALE as f32;
                    ShapedLayout {
                        layout,
                        width,
                        baseline,
                    }
                });
            // A fallback CJK font can have different ascent and
            // descent from the Latin font. Centering every run's
            // logical box independently makes their baselines drift.
            let text_y = y + baseline - shaped.baseline;
            // A non-ASCII glyph substituting for one source byte is a
            // display marker (for example listchars), not an editable
            // multibyte character. Keep its ink within its single cell
            // when a fallback font has wider bearings.
            let marker = run.cells == 1
                && !run.text.is_ascii()
                && run.byte_end.checked_sub(run.byte_start) == Some(1);
            if marker {
                snapshot.push_clip(&graphene_rect(rect));
            }
            snapshot.save();
            snapshot.translate(&gtk::graphene::Point::new(x, text_y));
            // VTE rounds its input grid to whole logical pixels. Match
            // that advance without independently slicing Unicode or
            // breaking a shaped run into terminal-sized glyph boxes.
            if shaped.width > 0.0 {
                snapshot.scale(width / shaped.width, 1.0);
            }
            snapshot.append_layout(&shaped.layout, &rgb(foreground));
            snapshot.restore();
            if marker {
                snapshot.pop();
            }
        }
        if let Some(visible) = clip_run_rect(rect, clip) {
            decorations(
                snapshot,
                &run.style,
                special,
                visible,
                decoration_phase + visible.x - rect.x,
            );
        }
    }
}

fn paint_retained_overlays(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Arc<Vim9RenderFrame>,
    layouts: &mut LayoutCache,
    cached: &mut Option<OverlayScene>,
) {
    if !frame.has_overlays() {
        cached.take();
        return;
    }
    let size = (surface.width(), surface.height());
    let scale = surface.scale_factor();
    if !cached
        .as_ref()
        .is_some_and(|scene| scene.matches(state, frame, scale, size))
    {
        let overlay = gtk::Snapshot::new();
        paint_overlays(surface, &overlay, state, frame, layouts);
        #[cfg(test)]
        surface
            .imp()
            .overlay_builds
            .set(surface.imp().overlay_builds.get() + 1);
        *cached = Some(OverlayScene {
            frame: frame.clone(),
            metrics: state.metrics,
            font_generation: state.font_generation,
            ligatures: state.ligatures,
            scale_factor: scale,
            size,
            node: overlay.to_node(),
        });
    }
    if let Some(scene) = cached {
        if let Some(node) = &scene.node {
            snapshot.append_node(node);
        }
        // Keep repeated focus/blink snapshots on the O(1) Arc identity path.
        scene.frame = frame.clone();
    }
}

/// Popup windows and the completion menu share Vim's screen coordinates, not
/// a buffer's scroll transform. Vim reserves z-index 100 for the menu.
fn paint_overlays(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    layouts: &mut LayoutCache,
) {
    trim_layout_cache(frame, layouts);
    let mut popups: Vec<_> = frame.popups.iter().collect();
    // At the same z-index, Vim paints the older (lower-id) popup on top.
    popups.sort_by_key(|popup| (popup.zindex, std::cmp::Reverse(popup.id)));
    for popup in popups.iter().filter(|popup| popup.zindex < 100) {
        paint_popup(surface, snapshot, state, frame, popup, layouts);
    }
    paint_completion(surface, snapshot, state, frame, layouts);
    for popup in popups.iter().filter(|popup| popup.zindex >= 100) {
        paint_popup(surface, snapshot, state, frame, popup, layouts);
    }
}

fn paint_popup(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    popup: &Vim9RenderPopup,
    layouts: &mut LayoutCache,
) {
    let metrics = state.metrics;
    let baseline = row_baseline(surface, state);
    let view = view_rectangle(&popup.view, metrics);
    let card = popup.is_documentation_card();
    let (foreground, background, _) = colors(&popup.default_style, &frame.default_style);
    snapshot.push_clip(&gtk::graphene::Rect::new(
        0.0,
        0.0,
        surface.width() as f32,
        surface.height() as f32,
    ));
    let rounded = gtk::gsk::RoundedRect::from_rect(view, 6.0);
    if card {
        snapshot.append_outset_shadow(
            &rounded,
            &gdk::RGBA::new(0.0, 0.0, 0.0, 0.18),
            0.0,
            2.0,
            0.0,
            6.0,
        );
        snapshot.push_rounded_clip(&rounded);
    } else {
        snapshot.push_clip(&view);
    }
    snapshot.append_color(&rgb(background), &view);
    for run in &popup.runs {
        let (_, run_background, _) = colors(&run.style, &popup.default_style);
        if card && run_background == background {
            continue;
        }
        snapshot.append_color(
            &rgb(run_background),
            &view_rectangle(
                &Vim9RenderRect {
                    row: run.row,
                    column: run.column,
                    rows: 1,
                    columns: run.cells,
                },
                metrics,
            ),
        );
    }
    for run in &popup.runs {
        paint_text_run(
            surface,
            snapshot,
            state,
            run,
            &popup.default_style,
            Vim9PixelRect {
                x: metrics.origin_x + run.column as f32 * metrics.cell_width,
                y: metrics.origin_y + run.row as f32 * metrics.line_height,
                width: run.cells as f32 * metrics.cell_width,
                height: metrics.line_height,
            },
            baseline,
            run.column.saturating_sub(popup.view.column) as f32 * metrics.cell_width,
            &view,
            layouts,
        );
    }
    if card {
        let mut border = rgb(foreground);
        border.set_alpha(0.20);
        let pixel = 1.0 / surface.render_scale();
        snapshot.append_border(&rounded, &[pixel; 4], &[border; 4]);
    }
    snapshot.pop();
    snapshot.pop();
}

fn paint_completion(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    layouts: &mut LayoutCache,
) {
    let Some(completion) = &frame.completion else {
        return;
    };
    let metrics = state.metrics;
    let baseline = row_baseline(surface, state);
    let view = view_rectangle(&completion.view, metrics);
    // The popup uses Vim's exact grid geometry. It may cross editing panes
    // and status lines, so this layer sits outside every per-window clip.
    snapshot.push_clip(&gtk::graphene::Rect::new(
        0.0,
        0.0,
        surface.width() as f32,
        surface.height() as f32,
    ));
    // Match the documentation card. Keep the clip inside the exact Vim
    // bounds, including when the menu opens above the caret near an edge.
    let radius = 5.0_f32
        .min(metrics.cell_width * 0.6)
        .min(metrics.line_height * 0.3);
    let rounded = gtk::gsk::RoundedRect::from_rect(view, radius);
    snapshot.append_outset_shadow(
        &rounded,
        &gdk::RGBA::new(0.0, 0.0, 0.0, 0.20),
        0.0,
        1.5,
        0.0,
        4.5,
    );
    snapshot.push_rounded_clip(&rounded);
    let (foreground, background, _) = colors(&completion.default_style, &frame.default_style);
    snapshot.append_color(&rgb(background), &view);
    // Vim publishes a row backdrop followed by optional kind/menu runs and
    // a separate scrollbar. Shape only the backdrop, never the text cells.
    let mut row_fill = None;
    for run in &completion.runs {
        let (_, color, _) = colors(&run.style, &completion.default_style);
        let rect = gtk::graphene::Rect::new(
            metrics.origin_x + run.column as f32 * metrics.cell_width,
            metrics.origin_y + run.row as f32 * metrics.line_height,
            run.cells as f32 * metrics.cell_width,
            metrics.line_height,
        );
        if run.column == completion.view.column
            && run.cells == completion.view.columns
            && run.text.trim().is_empty()
        {
            row_fill = Some((run.row, color));
            if color != background {
                let row = gtk::gsk::RoundedRect::from_rect(rect, radius);
                snapshot.push_rounded_clip(&row);
                snapshot.append_color(&rgb(color), &rect);
                snapshot.pop();
            }
        } else if row_fill != Some((run.row, color)) {
            snapshot.append_color(&rgb(color), &rect);
        }
    }
    for run in &completion.runs {
        paint_text_run(
            surface,
            snapshot,
            state,
            run,
            &completion.default_style,
            Vim9PixelRect {
                x: metrics.origin_x + run.column as f32 * metrics.cell_width,
                y: metrics.origin_y + run.row as f32 * metrics.line_height,
                width: run.cells as f32 * metrics.cell_width,
                height: metrics.line_height,
            },
            baseline,
            run.column.saturating_sub(completion.view.column) as f32 * metrics.cell_width,
            &view,
            layouts,
        );
    }
    let edge = (1.0 / surface.render_scale())
        .min(view.width() * 0.5)
        .min(view.height() * 0.5);
    let mut border = rgb(foreground);
    border.set_alpha(0.20);
    snapshot.append_border(&rounded, &[edge; 4], &[border; 4]);
    snapshot.pop();
    snapshot.pop();
}

fn graphene_rect(rect: Vim9PixelRect) -> gtk::graphene::Rect {
    gtk::graphene::Rect::new(rect.x, rect.y, rect.width, rect.height)
}

fn view_rectangle(view: &Vim9RenderRect, metrics: Metrics) -> gtk::graphene::Rect {
    metrics
        .rect(view)
        .map(graphene_rect)
        .unwrap_or_else(|| gtk::graphene::Rect::new(0.0, 0.0, 0.0, 0.0))
}

pub(super) fn rgb(value: u32) -> gdk::RGBA {
    gdk::RGBA::new(
        ((value >> 16) & 255) as f32 / 255.0,
        ((value >> 8) & 255) as f32 / 255.0,
        (value & 255) as f32 / 255.0,
        1.0,
    )
}

pub(super) fn colors(style: &Vim9RenderStyle, normal: &Vim9RenderStyle) -> (u32, u32, u32) {
    let foreground = style
        .foreground
        .or(normal.foreground)
        .unwrap_or(DEFAULT_FOREGROUND);
    let background = style
        .background
        .or(normal.background)
        .unwrap_or(DEFAULT_BACKGROUND);
    let (foreground, background) = if style.reverse {
        (background, foreground)
    } else {
        (foreground, background)
    };
    (
        foreground,
        background,
        style.special.or(normal.special).unwrap_or(foreground),
    )
}

/// Keep the wave anchored to its own window when a split or widget moves.
/// Syntax-run boundaries do not restart the phase.
fn decoration_phase_x(frame: &Vim9RenderFrame, run: &Vim9RenderRun, metrics: Metrics) -> f32 {
    let origin = frame
        .windows
        .iter()
        .find(|window| window.window == run.window)
        .map_or(frame.view.column, |window| window.view.column);
    run.column.saturating_sub(origin) as f32 * metrics.cell_width
}

fn undercurl_displacement(phase: f32) -> f32 {
    let phase = phase.rem_euclid(4.0);
    -phase.min(4.0 - phase)
}

/// Emit a clipped piece of one continuous, four-logical-pixel wave. `phase`
/// and `x` are separate so moving the window never shifts the wave in its text.
fn undercurl_path(x: f32, y: f32, width: f32, phase: f32, mut point: impl FnMut(f32, f32)) {
    point(x, y + undercurl_displacement(phase));
    let mut distance = 2.0 - phase.rem_euclid(2.0);
    while distance < width {
        point(x + distance, y + undercurl_displacement(phase + distance));
        distance += 2.0;
    }
    point(x + width, y + undercurl_displacement(phase + width));
}

/// Limit horizontal decoration work to visible pixels. Keep the original
/// row height and baseline when only part of a scrolled row is visible.
fn clip_run_rect(rect: Vim9PixelRect, clip: &gtk::graphene::Rect) -> Option<Vim9PixelRect> {
    let left = rect.x.max(clip.x());
    let right = (rect.x + rect.width).min(clip.x() + clip.width());
    (right > left
        && clip.height() > 0.0
        && rect.height > 0.0
        && rect.y < clip.y() + clip.height()
        && rect.y + rect.height > clip.y())
    .then_some(Vim9PixelRect {
        x: left,
        width: right - left,
        ..rect
    })
}

fn decorations(
    snapshot: &gtk::Snapshot,
    style: &Vim9RenderStyle,
    color: u32,
    rect: Vim9PixelRect,
    phase: f32,
) {
    let Vim9PixelRect {
        x,
        y,
        width,
        height,
    } = rect;
    let color = rgb(color);
    if style.underline {
        snapshot.append_color(
            &color,
            &gtk::graphene::Rect::new(x, y + height - 2.0, width, 1.0),
        );
    }
    if style.strikethrough {
        snapshot.append_color(
            &color,
            &gtk::graphene::Rect::new(x, y + height * 0.55, width, 1.0),
        );
    }
    if style.undercurl {
        let rect = gtk::graphene::Rect::new(x, y, width, height);
        let cr = snapshot.append_cairo(&rect);
        cr.set_source_rgb(
            color.red() as f64,
            color.green() as f64,
            color.blue() as f64,
        );
        cr.set_line_width(1.0);
        let mut first = true;
        undercurl_path(x, y + height - 2.0, width, phase, |x, y| {
            if first {
                cr.move_to(f64::from(x), f64::from(y));
                first = false;
            } else {
                cr.line_to(f64::from(x), f64::from(y));
            }
        });
        let _ = cr.stroke();
    }
}

/// Full-width empty line=0 rows carry the window's resolved Normal style.
/// Do not mistake a narrow colorcolumn or a source glyph for that base palette.
fn window_normal_style(frame: &Vim9RenderFrame, window_id: i64) -> &Vim9RenderStyle {
    let view = frame
        .windows
        .iter()
        .find(|window| window.window == window_id)
        .map_or(&frame.view, |window| &window.view);
    frame
        .runs
        .iter()
        .find(|run| {
            (frame.windows.is_empty() || run.window == window_id)
                && run.row == view.row
                && run.column == view.column
                && run.cells == view.columns
                && run.line == 0
                && run.text.is_empty()
                && run.byte_start == 0
                && run.byte_end == 0
        })
        .map_or(&frame.default_style, |run| &run.style)
}

fn same_scroll_window(
    previous_frame: &Vim9RenderFrame,
    next_frame: &Vim9RenderFrame,
    previous: &Vim9RenderWindow,
    next: &Vim9RenderWindow,
) -> bool {
    !render_only_window(next)
        && previous.window == next.window
        && previous.buffer == next.buffer
        && previous.changedtick == next.changedtick
        && previous.view == next.view
        && previous.leftcol == next.leftcol
        && previous.textoff == next.textoff
        && window_normal_style(previous_frame, previous.window)
            == window_normal_style(next_frame, next.window)
}

fn run_under_cursor(frame: &Vim9RenderFrame, run: &Vim9RenderRun) -> bool {
    (frame.windows.is_empty() || run.window == frame.window)
        && run.row == frame.cursor.row
        && run.column <= frame.cursor.column
        && frame.cursor.column < run.column + run.cells
}

/// The final resolved run under the caret also supplies blank/EOL window
/// colors. A per-window line=0 backdrop is paint, even without source bytes.
fn cursor_under_style(frame: &Vim9RenderFrame) -> &Vim9RenderStyle {
    frame
        .runs
        .iter()
        .rfind(|run| run_under_cursor(frame, run))
        .map_or(&frame.default_style, |run| &run.style)
}

fn cursor_paint_cell(
    metrics: Metrics,
    cursor: &Vim9RenderCursor,
    offset: f32,
) -> Option<Vim9PixelRect> {
    if !offset.is_finite() {
        return None;
    }
    let mut cell = metrics.cursor_rect(cursor)?;
    cell.y += offset;
    Some(cell)
}

fn paint_native_cursor(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    frame: &Vim9RenderFrame,
    cell: &gtk::graphene::Rect,
    layouts: &LayoutCache,
) {
    let Some(appearance) = &frame.cursor.appearance else {
        return;
    };
    let under = cursor_under_style(frame);
    let (fg, bg) = appearance.colors(under, &frame.default_style);
    // `cell` is already clipped by Vim9Viewport. Shape against the complete
    // source row, otherwise a partially hidden block caret moves its glyph
    // baseline to the split edge and rescales horizontal/vertical carets.
    let offset = surface.presentation_offset(state, frame, frame.window);
    let Some(mut full_cell) = cursor_paint_cell(state.metrics, &frame.cursor, offset) else {
        return;
    };
    let moving = surface.imp().navigation.get().is_some();
    if moving {
        full_cell.x = cell.x();
        full_cell.y = cell.y();
        full_cell.width = cell.width();
    }
    snapshot.push_clip(cell);
    if !state.focused {
        paint_cursor(snapshot, &graphene_rect(full_cell), bg, &frame.mode, false);
        snapshot.pop();
        return;
    }
    let caret = graphene_rect(appearance.paint_rect(
        full_cell,
        state.metrics.cell_width,
        surface.render_scale(),
    ));
    snapshot.append_color(&rgb(bg), &caret);
    snapshot.push_clip(&caret);
    let baseline = row_baseline(surface, state);
    let invert = |run: &Vim9RenderRun, rect: Vim9PixelRect| {
        let Some(visible) = clip_run_rect(rect, &caret) else {
            return;
        };
        if let Some(shaped) = layouts.get(&run.text, run.style.bold, run.style.italic) {
            let width = rect.width;
            let x = rect.x;
            let y = rect.y + baseline - shaped.baseline;
            snapshot.save();
            snapshot.translate(&gtk::graphene::Point::new(x, y));
            if shaped.width > 0.0 {
                snapshot.scale(width / shaped.width, 1.0);
            }
            snapshot.append_layout(&shaped.layout, &rgb(fg));
            snapshot.restore();
            decorations(
                snapshot,
                &run.style,
                fg,
                visible,
                decoration_phase_x(frame, run, state.metrics) + visible.x - x,
            );
        }
    };
    if moving {
        // Invert the real glyphs as the block crosses them, including a
        // partially visible neighbour. Never carry the target glyph with it.
        if let Some(view) = Vim9Viewport::new(frame, frame.window, state.metrics, offset) {
            for projected in view.runs() {
                invert(projected.run, projected.rect);
            }
        }
    } else {
        for run in frame.runs.iter().filter(|run| run_under_cursor(frame, run)) {
            invert(
                run,
                Vim9PixelRect {
                    x: state.metrics.origin_x + run.column as f32 * state.metrics.cell_width,
                    y: full_cell.y,
                    width: run.cells as f32 * state.metrics.cell_width,
                    height: state.metrics.line_height,
                },
            );
        }
    }
    snapshot.pop();
    snapshot.pop();
}

fn paint_cursor(
    snapshot: &gtk::Snapshot,
    rect: &gtk::graphene::Rect,
    color: u32,
    mode: &str,
    focused: bool,
) {
    let mut color = rgb(color);
    if !focused {
        for edge in [
            gtk::graphene::Rect::new(rect.x(), rect.y(), rect.width(), 1.0),
            gtk::graphene::Rect::new(rect.x(), rect.y() + rect.height() - 1.0, rect.width(), 1.0),
            gtk::graphene::Rect::new(rect.x(), rect.y(), 1.0, rect.height()),
            gtk::graphene::Rect::new(rect.x() + rect.width() - 1.0, rect.y(), 1.0, rect.height()),
        ] {
            snapshot.append_color(&color, &edge);
        }
    } else if mode.starts_with('i') {
        snapshot.append_color(
            &color,
            &gtk::graphene::Rect::new(rect.x(), rect.y(), 2.0, rect.height()),
        );
    } else if mode.starts_with('R') {
        snapshot.append_color(
            &color,
            &gtk::graphene::Rect::new(rect.x(), rect.y() + rect.height() - 3.0, rect.width(), 3.0),
        );
    } else {
        color.set_alpha(0.38);
        snapshot.append_color(&color, rect);
    }
}

fn row_baseline(surface: &BufferSurface, state: &PaintState) -> f32 {
    let metrics = surface.pango_context().metrics(Some(&state.font), None);
    let ascent = metrics.ascent() as f32 / pango::SCALE as f32;
    let descent = metrics.descent() as f32 / pango::SCALE as f32;
    (state.metrics.line_height - ascent - descent) * 0.5 + ascent
}

fn paint_preedit(
    surface: &BufferSurface,
    snapshot: &gtk::Snapshot,
    state: &PaintState,
    preedit: &Preedit,
    cursor: &gtk::graphene::Rect,
    view: &gtk::graphene::Rect,
) -> Option<Vim9PixelRect> {
    let frame = state.frame.as_ref()?;
    let layout = surface.create_pango_layout(Some(&preedit.text));
    layout.set_font_description(Some(&state.font));
    layout.set_attributes(Some(&preedit.attributes));
    layout.set_single_paragraph_mode(true);
    // GTK gives a character offset. Pango needs a UTF-8 byte index,
    // including for preedit strings mixing pinyin, Hanzi and combining marks.
    let byte = preedit
        .text
        .char_indices()
        .nth(preedit.cursor.max(0) as usize)
        .map_or(preedit.text.len(), |(byte, _)| byte);
    let (strong, _) = layout.cursor_pos(byte.min(i32::MAX as usize) as i32);
    let advance = strong.x() as f32 / pango::SCALE as f32;
    let stroke = surface.render_scale().recip().min(view.width());
    let (width, _) = layout.pixel_size();
    let right = view.x() + view.width();
    // Keep the insertion bar in the split even for a long preedit string.
    let x = cursor
        .x()
        .min((right - width as f32 - 4.0).max(view.x()))
        .min(right - stroke - advance)
        .max(view.x() - advance);
    let y =
        cursor.y() + row_baseline(surface, state) - layout.baseline() as f32 / pango::SCALE as f32;
    let (foreground, background, _) = colors(
        window_normal_style(frame, frame.window),
        &frame.default_style,
    );
    snapshot.append_color(
        &rgb(background),
        &gtk::graphene::Rect::new(x, cursor.y(), width as f32 + 4.0, state.metrics.line_height),
    );
    snapshot.save();
    snapshot.translate(&gtk::graphene::Point::new(x, y));
    snapshot.append_layout(&layout, &rgb(foreground));
    snapshot.restore();
    snapshot.append_color(
        &rgb(foreground),
        &gtk::graphene::Rect::new(
            x,
            cursor.y() + state.metrics.line_height - 1.0,
            width as f32,
            1.0,
        ),
    );
    let caret = Vim9PixelRect {
        x: x + advance,
        y: cursor.y(),
        width: stroke,
        height: state.metrics.line_height,
    };
    snapshot.append_color(&rgb(foreground), &graphene_rect(caret));
    Some(caret)
}

impl BufferSurface {
    fn new() -> Self {
        let surface: Self = glib::Object::builder().build();
        surface.set_widget_name("vim9-native-buffer");
        surface.set_hexpand(true);
        surface.set_vexpand(true);
        surface.set_can_target(false);
        surface.set_focusable(false);
        surface.pango_context().set_round_glyph_positions(false);
        surface
            .imp()
            .layout_context_serial
            .set(surface.pango_context().serial());
        surface.connect_unmap(|surface| {
            surface.cancel_scroll();
            surface.imp().pointer.set(None);
            surface.imp().presented.borrow_mut().take();
        });
        surface.connect_scale_factor_notify(Self::update_render_scale);
        surface.update_property(&[gtk::accessible::Property::Label(
            "Native Vim buffer rendering",
        )]);
        surface
    }

    fn render_scale(&self) -> f32 {
        let scale = self.imp().render_scale.get();
        if scale > 0.0 {
            scale
        } else {
            self.scale_factor().max(1) as f32
        }
    }

    fn update_render_scale(&self) {
        // A transition from 125% to 150% need not change the integer
        // widget scale. GDK reports the actual fractional surface scale.
        // Apply it only to physical strokes, never to pointer/IM coordinates.
        let scale = self
            .native()
            .and_then(|native| native.surface())
            .map_or_else(
                || self.scale_factor() as f32,
                |surface| surface.scale() as f32,
            );
        if self.imp().render_scale.replace(scale) == scale {
            return;
        }
        self.cancel_scroll();
        self.imp().presented.borrow_mut().take();
        self.imp().layouts.borrow_mut().clear();
        self.imp().text_scene.borrow_mut().take();
        self.imp().overlay_scene.borrow_mut().take();
        self.queue_draw();
    }

    fn set_font(&self, font: &pango::FontDescription) {
        self.cancel_scroll();
        let mut state = self.imp().state.borrow_mut();
        state.font = font.clone();
        state.font_generation = state.font_generation.wrapping_add(1);
        // Font metrics and VTE's PTY allocation change asynchronously. Do not
        // paint the old geometry with the new font while a resized frame is
        // in flight; the live Vim surface owns this short transition.
        state.frame = None;
        drop(state);
        self.imp().layouts.borrow_mut().clear();
        self.imp().text_scene.borrow_mut().take();
        self.imp().overlay_scene.borrow_mut().take();
        self.queue_draw();
    }

    fn contains_presented_buffer_point(&self, x: f64, y: f64) -> bool {
        self.imp().presented.borrow().as_ref().is_some_and(|shown| {
            shown.frame.paint_views().any(|view| {
                shown
                    .metrics
                    .rect(view)
                    .is_some_and(|rect| rect.contains(x as f32, y as f32))
            })
        })
    }

    fn restart_cursor_blink(&self) {
        self.imp().state.borrow_mut().restart_cursor_blink();
        self.queue_draw();
    }

    fn set_preedit(&self, preedit: Option<Preedit>) {
        if preedit.is_some() {
            self.cancel_scroll();
        }
        let mut state = self.imp().state.borrow_mut();
        state.cursor_blink.reset();
        state.preedit = preedit;
        drop(state);
        self.queue_draw();
    }

    pub(super) fn is_preediting(&self) -> bool {
        self.imp().state.borrow().preedit.is_some()
    }

    fn cancel_navigation(&self) {
        self.imp().keyboard_at.set(None);
        if self.imp().navigation.take().is_some() {
            self.queue_draw();
        }
    }

    fn begin_keyboard(&self, key: gdk::Key, modifiers: gdk::ModifierType, now: f64) {
        self.cancel_wheel();
        let imp = self.imp();
        imp.keyboard_at.set(Some(now));
        self.restart_cursor_blink();
        let navigation = !modifiers.intersects(
            gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::SHIFT_MASK,
        ) && if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
            matches!(key, gdk::Key::e | gdk::Key::y)
        } else {
            matches!(
                key,
                gdk::Key::Up
                    | gdk::Key::Down
                    | gdk::Key::Left
                    | gdk::Key::Right
                    | gdk::Key::h
                    | gdk::Key::j
                    | gdk::Key::k
                    | gdk::Key::l
            )
        };
        if !navigation {
            return;
        }
        let state = imp.state.borrow();
        if let Some(frame) = state
            .frame
            .as_ref()
            .filter(|f| f.mode == "n" && !f.has_overlays())
        {
            imp.scroll_input.borrow_mut().after_key = Some(WheelHandoff {
                window: frame.window,
                expects_scroll: modifiers.contains(gdk::ModifierType::CONTROL_MASK),
                started: now,
                lines: 0.0,
                direct: false,
            });
        }
        if !imp.wheel_animation.get() || imp.navigation.get().is_some() {
            return;
        }
        // The outer window controller has already discarded unsent wheel
        // impulses. Start the glide at the last pixels actually displayed.
        let shown = imp.presented.borrow();
        let (Some(frame), Some(shown)) = (&state.frame, shown.as_ref()) else {
            return;
        };
        if state.metrics != shown.metrics
            || !Arc::ptr_eq(frame, &shown.frame)
            || frame.mode != "n"
            || frame.has_overlays()
            || !state.focused
            || state.preedit.is_some()
            || !shown.precision_windows.contains(&frame.window)
        {
            return;
        }
        let offset = shown
            .offsets
            .get(&frame.window)
            .copied()
            .unwrap_or_default();
        // A flick may still have a whole sampled row on screen while
        // Vim acknowledges it. Keep the same short-travel limit as the
        // subsequent keyboard animation.
        if offset.abs() > 0.0 && offset.abs() <= 3.0 * state.metrics.line_height {
            imp.navigation.set(Some(Navigation {
                started: now,
                dx: 0.0,
                dy: offset,
                dw: 0.0,
                scroll: offset,
            }));
        }
    }

    fn update_navigation(
        &self,
        next: Option<&Arc<Vim9RenderFrame>>,
        metrics: Metrics,
        now: f64,
        enabled: bool,
    ) -> bool {
        let state = self.imp().state.borrow();
        let imp = self.imp();
        let Some((previous, next)) = state.frame.as_ref().zip(next).filter(|_| {
            enabled
                && state.focused
                && state.preedit.is_none()
                && state.metrics == metrics
                && imp.source_gesture.borrow().is_none()
                && imp.pixels.borrow().is_empty()
                && imp.motions.borrow().is_empty()
        }) else {
            self.cancel_navigation();
            return false;
        };
        let old = imp.navigation.get();
        // A tick timestamp can precede dispatch of the just-handled key
        // by part of one refresh interval.
        let motion = if Arc::ptr_eq(previous, next) {
            old.filter(|m| m.active(now))
        } else if imp
            .keyboard_at
            .get()
            .is_some_and(|at| (-0.040..0.250).contains(&(now - at)))
        {
            Navigation::between(previous, next, metrics, old, now)
        } else {
            None
        };
        imp.navigation.set(motion);
        // The last tick paints the exact Vim cell before the clock stops.
        if motion.is_some() || old.is_some() {
            self.queue_draw();
        }
        motion.is_some()
    }

    pub(super) fn cancel_scroll(&self) {
        self.cancel_navigation();
        self.cancel_wheel();
    }

    fn sample_touchpad_time(&self, event_ms: u32) -> std::time::Instant {
        let time = touchpad_time(
            event_ms,
            (glib::monotonic_time() / 1_000) as u32,
            std::time::Instant::now(),
            self.imp().scroll_clock.get(),
        );
        self.imp().scroll_clock.set(Some(time));
        time
    }

    fn stop_touchpad(&self) {
        if let Some(id) = self.imp().touchpad_window.take() {
            if let Some(scroll) = self.imp().pixels.borrow_mut().get_mut(&id) {
                scroll.cancel_touchpad();
            }
        }
    }

    fn release_touchpad(&self, now: std::time::Instant) {
        let imp = self.imp();
        if let Some(id) = imp.touchpad_window.get() {
            if let Some(scroll) = imp.pixels.borrow_mut().get_mut(&id) {
                scroll.release_touchpad(now);
            }
        }
    }

    pub(super) fn cancel_wheel(&self) {
        self.imp().touchpad_window.set(None);
        self.imp().pixels.borrow_mut().clear();
        self.imp().source_gesture.borrow_mut().take();
        self.imp().motions.borrow_mut().clear();
        let mut input = self.imp().scroll_input.borrow_mut();
        input.fractions.clear();
        input.pending.clear();
        input.requested.clear();
        input.after_key = None;
        self.queue_draw();
    }

    /// Called before replacing the acknowledged frame. It never animates a
    /// guessed viewport or a changed buffer, split layout or font geometry.
    fn retarget_scroll(
        &self,
        next: &Option<Arc<Vim9RenderFrame>>,
        metrics: Metrics,
        now: f64,
        enabled: bool,
    ) {
        let state = self.imp().state.borrow();
        let mut motions = self.imp().motions.borrow_mut();
        if !self.imp().pixels.borrow().is_empty() {
            motions.clear();
            return;
        }
        let was_animating = !motions.is_empty();
        if was_animating {
            self.queue_draw();
        }
        motions.retain(|_, motion| motion.animation.is_active(now));
        let (Some(previous), Some(next)) = (&state.frame, next) else {
            motions.clear();
            return;
        };
        if !enabled
            || previous.has_overlays()
            || next.has_overlays()
            || state.metrics != metrics
            || previous.default_style != next.default_style
            || previous.windows.len() != next.windows.len()
            || next.windows.is_empty()
        {
            motions.clear();
            return;
        }
        // Unchanged frames take an O(1) path even on high-refresh monitors.
        if Arc::ptr_eq(previous, next) {
            return;
        }
        let input = self.imp().scroll_input.borrow();
        let mut scene = self.imp().text_scene.borrow_mut();
        if !scene
            .as_ref()
            .is_some_and(|scene| scene.matches(&state, previous, self.scale_factor()))
        {
            let requested_movement = next.windows.iter().any(|window| {
                input
                    .requested
                    .get(&window.window)
                    .is_some_and(|time| now - time < 0.25)
                    && previous
                        .windows
                        .iter()
                        .any(|old| old.window == window.window && !old.same_first_row(window))
            });
            if requested_movement {
                // Precision snapshots paint directly and do not update the
                // retained integer scene. Rebuild it lazily when a real wheel
                // acknowledgement needs that outgoing viewport; otherwise the
                // first wheel after a touchpad gesture would snap instead of
                // animating. Cached Pango layouts remain reusable.
                #[cfg(test)]
                self.imp()
                    .scene_builds
                    .set(self.imp().scene_builds.get() + 1);
                *scene =
                    build_text_scene(self, &state, previous, &mut self.imp().layouts.borrow_mut())
                        .map(|node| TextScene {
                            frame: previous.clone(),
                            metrics,
                            font_generation: state.font_generation,
                            ligatures: state.ligatures,
                            scale_factor: self.scale_factor(),
                            node,
                        });
            }
        }
        let Some(scene) = scene
            .as_ref()
            .filter(|scene| scene.matches(&state, previous, self.scale_factor()))
        else {
            motions.clear();
            return;
        };
        for window in &next.windows {
            let old = previous
                .windows
                .iter()
                .find(|old| old.window == window.window);
            let Some(old) = old.filter(|old| same_scroll_window(previous, next, old, window))
            else {
                motions.remove(&window.window);
                continue;
            };
            if old.same_first_row(window) {
                continue;
            }
            // Across a closed fold, Vim moves topline by many lines for one
            // row, and 'smoothscroll' moves within a wrapped topline. An
            // unsampled distance snaps rather than animating a guess.
            let Some(shift) = old.topline_shift(window) else {
                motions.remove(&window.window);
                continue;
            };
            let delta = shift as f64 * f64::from(metrics.line_height);
            let recent = input
                .requested
                .get(&window.window)
                .is_some_and(|time| now - time < 0.25);
            if !recent || delta.abs() >= window.view.rows as f64 * f64::from(metrics.line_height) {
                motions.remove(&window.window);
                continue;
            }
            let motion = motions.entry(window.window).or_default();
            motion.animation.retarget(delta, now);
            for scene in &mut motion.history {
                scene.rows += shift;
            }
            motion.history.push(ScrollScene {
                rows: shift,
                node: scene.node.clone(),
            });
            // Paint the newest outgoing viewport that covers the exposed
            // edge. Keep its newer candidates too: a sustained gesture will
            // need them once this source moves beyond the visible span.
            // Older scenes outside the overlap are discarded every frame.
            let offset = motion.animation.offset(now);
            let height = window.view.rows as f64 * f64::from(metrics.line_height);
            let outgoing = motion.history.iter().rposition(|scene| {
                let distance = scene.rows as f64 * f64::from(metrics.line_height);
                if offset >= 0.0 {
                    distance >= offset && distance <= height
                } else {
                    distance <= offset && distance >= -height
                }
            });
            if let Some(outgoing) = outgoing.filter(|_| offset.abs() < height) {
                motion.history.drain(..outgoing);
            } else {
                motions.remove(&window.window);
            }
        }
        if was_animating || !motions.is_empty() {
            self.queue_draw();
        }
    }

    pub(super) fn enqueue_scroll(&self, x: f64, y: f64, dy: f64, unit: gdk::ScrollUnit) -> bool {
        self.enqueue_scroll_input(x, y, dy, unit, ScrollSource::Discrete)
    }

    fn enqueue_scroll_input(
        &self,
        x: f64,
        y: f64,
        dy: f64,
        unit: gdk::ScrollUnit,
        source: ScrollSource,
    ) -> bool {
        self.cancel_navigation();
        if self.overlays_visible() {
            self.cancel_scroll();
            return false;
        }
        if self.stale_scroll_source_at(x, y) {
            // The event belongs to the image still on screen. Do not send it
            // to a replacement buffer before GTK has presented that buffer.
            self.cancel_scroll();
            return true;
        }
        let state = self.imp().state.borrow();
        let Some(frame) = &state.frame else {
            return false;
        };
        let Some((row, column)) = state.metrics.cell_at(x as f32, y as f32) else {
            return false;
        };
        let Some(window) = frame
            .windows
            .iter()
            .find(|window| window.view.contains(row, column))
        else {
            return false;
        };
        if render_only_window(window) {
            // Preserve the real Vim mouse protocol and mappings in help,
            // quickfix and other explicitly render-only windows.
            self.imp()
                .scroll_input
                .borrow_mut()
                .retire_window(window.window);
            // A controller can retire before GTK submits the integer image.
            // Consume this transition event rather than route coordinates
            // from a still-visible fractional image into the PTY grid.
            return self.precision_image_at(x, y);
        }
        if !dy.is_finite() || state.preedit.is_some() {
            return false;
        }
        let lines = match unit {
            gdk::ScrollUnit::Surface => dy / f64::from(state.metrics.line_height),
            _ => dy * 3.0,
        };
        // X11 touchpad valuators use smooth wheel units. Preserve their
        // supplied fractional distance and momentum just like surface pixels.
        let precision = source != ScrollSource::Discrete
            || unit == gdk::ScrollUnit::Surface
            || dy.fract() != 0.0;
        let finger = match source {
            ScrollSource::WaylandTouchpad(time)
                if unit == gdk::ScrollUnit::Surface
                    && self.imp().wheel_animation.get()
                    && state.focused =>
            {
                Some(time)
            }
            _ => None,
        };
        if finger.is_none() || self.imp().touchpad_window.get() != Some(window.window) {
            self.stop_touchpad();
        }
        let mut input = self.imp().scroll_input.borrow_mut();
        if self.imp().source_gesture.borrow().is_some() {
            return true;
        }
        if self.imp().pixel_enabled.get()
            && matches!(frame.mode.as_str(), "n" | "i")
            && window.native_scroll
            && !input.pending.contains_key(&window.window)
        {
            let mut pixels = self.imp().pixels.borrow_mut();
            let scroll = match pixels.entry(window.window) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let Some(scroll) = Vim9PixelScroll::new(window, state.metrics) else {
                        return false;
                    };
                    entry.insert(scroll)
                }
            };
            let direct = precision || !self.imp().wheel_animation.get();
            if let Some(event_ms) = finger {
                self.imp().touchpad_window.set(Some(window.window));
                scroll.push_touchpad(lines, self.sample_touchpad_time(event_ms));
            } else if direct {
                scroll.push(lines);
            } else {
                scroll.push_wheel(lines);
            }
            if let Some(key) = input
                .after_key
                .as_mut()
                .filter(|k| k.window == window.window)
            {
                key.record(lines, direct);
            }
            input.fractions.discard(window.window);
            self.imp().motions.borrow_mut().clear();
            drop(state);
            self.restart_cursor_blink();
            return true;
        }
        // Unsupported native pointer/input semantics keep Vim's compatibility
        // route and its acknowledged-row presentation.
        self.imp().pixels.borrow_mut().clear();
        let count = input.fractions.add(window.window, lines);
        if count != 0 {
            let pending = input.pending.entry(window.window).or_default();
            *pending = (*pending + count).clamp(-120, 120);
        }
        true
    }

    fn presentation_offset(&self, state: &PaintState, frame: &Vim9RenderFrame, window: i64) -> f32 {
        if let Some(travel) = self
            .imp()
            .navigation
            .get()
            .filter(|_| frame.window == window)
        {
            return travel.sample(state.time).2;
        }
        if let Some(scroll) = self.imp().pixels.borrow().get(&window) {
            return scroll.offset(frame, state.metrics);
        }
        self.imp()
            .motions
            .borrow()
            .get(&window)
            .map_or(0.0, |motion| motion.animation.offset(state.time) as f32)
    }

    fn projected_cursor(&self) -> Option<Vim9PixelRect> {
        let state = self.imp().state.borrow();
        let frame = state.frame.as_ref()?;
        let offset = self.presentation_offset(&state, frame, frame.window);
        if self.imp().pixels.borrow().contains_key(&frame.window) {
            return Vim9Viewport::new(frame, frame.window, state.metrics, offset)?.cursor_rect();
        }
        let mut cursor = state.metrics.cursor_rect(&frame.cursor)?;
        if let Some(travel) = self.imp().navigation.get() {
            let (dx, dy, _, dw) = travel.sample(state.time);
            cursor.x += dx;
            cursor.y += dy;
            cursor.width += dw;
            return Some(cursor);
        }
        cursor.y += offset;
        Some(cursor)
    }

    /// The IM candidate rectangle must follow the caret already submitted to
    /// GTK, even when the polling loop has received a newer cursor/scroll frame.
    /// Geometry and buffer switches retire it until a replacement is painted.
    fn presented_cursor(&self) -> Option<Vim9PixelRect> {
        let state = self.imp().state.borrow();
        let current = state.frame.as_ref()?;
        let presented = self.imp().presented.borrow();
        let presented = presented.as_ref()?;
        if state.metrics != presented.metrics
            || current.window != presented.frame.window
            || current.buffer != presented.frame.buffer
            || current.view != presented.frame.view
        {
            return None;
        }
        presented.cursor
    }

    fn overlays_visible(&self) -> bool {
        self.imp()
            .state
            .borrow()
            .frame
            .as_ref()
            .is_some_and(|frame| frame.has_overlays())
            || self
                .imp()
                .presented
                .borrow()
                .as_ref()
                .is_some_and(|shown| shown.frame.has_overlays())
    }

    /// Route only the topmost authenticated menu. A pending GTK redraw may
    /// already have a different page or no menu at all. Consume that click
    /// rather than forwarding its old coordinates to a new row or the PTY.
    fn completion_event(
        &self,
        x: f64,
        y: f64,
        gesture: CompletionGesture,
        mut send: impl FnMut(Vim9Command),
    ) -> bool {
        use Vim9CompletionAction::{Accept, Next, Previous, Select};
        let imp = self.imp();
        let presented = imp.presented.borrow();
        let Some(shown) = presented.as_ref() else {
            return false;
        };
        let Some((row, col)) = shown.metrics.cell_at(x as f32, y as f32) else {
            return false;
        };
        let hit = |frame: &Vim9RenderFrame| {
            frame.completion.as_ref().is_some_and(|menu| {
                menu.menu_id != 0
                    && menu.view.contains(row, col)
                    && !frame
                        .popups
                        .iter()
                        .any(|p| p.zindex >= 100 && p.view.contains(row, col))
            })
        };
        let state = imp.state.borrow();
        if !hit(&shown.frame) {
            return state.frame.as_deref().is_some_and(hit);
        }
        let Some(menu) = &shown.frame.completion else {
            return false;
        };
        let Some(current) = state.frame.as_ref().filter(|f| hit(f)) else {
            return true;
        };
        if shown.metrics != state.metrics
            || state.preedit.is_some()
            || !current.completion.as_ref().is_some_and(|live| {
                live.menu_id == menu.menu_id && live.first == menu.first && live.view == menu.view
            })
        {
            return true;
        }
        let (motion, steps) = match gesture {
            CompletionGesture::Click(count) => {
                let target = (menu.menu_id, menu.first + row - menu.view.row);
                if menu.scrollbar && col - menu.view.column == menu.view.columns - 1 {
                    imp.completion_press.set(None);
                    return true;
                }
                let same = imp.completion_press.replace(Some(target)) == Some(target);
                (if count == 2 && same { Accept } else { Select }, 1)
            }
            CompletionGesture::Wheel(delta) => {
                imp.completion_press.set(None);
                if !delta.is_finite() || delta == 0.0 {
                    return true;
                }
                let (id, previous) = imp.completion_scroll.get();
                let carry = if id == menu.menu_id && previous * delta > 0.0 {
                    previous
                } else {
                    0.0
                };
                let total = carry + delta.clamp(-4.0, 4.0);
                let steps = (total.abs() + 1e-9).floor();
                let remainder = (total.abs() - steps).max(0.0).copysign(total);
                imp.completion_scroll.set((menu.menu_id, remainder));
                (if delta < 0.0 { Previous } else { Next }, steps as usize)
            }
        };
        for _ in 0..steps {
            if let Some(command) = shown.frame.completion_input(row, col, motion) {
                send(command);
            }
        }
        true
    }

    /// Hit the last submitted native image, not a newer frame received between
    /// presentation ticks. Source generation is checked again before dispatch.
    fn source_at(&self, x: f64, y: f64) -> Option<Vim9BufferPosition> {
        if self.overlays_visible() {
            return None;
        }
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let state = self.imp().state.borrow();
        if state.preedit.is_some() {
            return None;
        }
        let current = state.frame.as_ref()?;
        if !matches!(current.mode.as_str(), "n" | "v") {
            return None;
        }
        let presented = self.imp().presented.borrow();
        let presented = presented.as_ref()?;
        if presented.metrics != state.metrics {
            return None;
        }
        for window in &presented.frame.windows {
            let live = current.windows.iter().find(|w| w.window == window.window)?;
            if !window.native_pointer
                || !live.native_pointer
                || live.buffer != window.buffer
                || live.changedtick != window.changedtick
                || live.view != window.view
                || live.leftcol != window.leftcol
                || live.textoff != window.textoff
            {
                continue;
            }
            let offset = presented
                .offsets
                .get(&window.window)
                .copied()
                .unwrap_or(0.0);
            if let Some(view) =
                Vim9Viewport::new(&presented.frame, window.window, presented.metrics, offset)
            {
                if let Some(anchor) = view.anchor_at(x as f32, y as f32) {
                    return Some(anchor.position);
                }
            }
        }
        None
    }

    fn pointer_command(
        position: Vim9BufferPosition,
        gesture: u64,
        phase: Vim9PointerPhase,
    ) -> Vim9Command {
        Vim9Command::Pointer {
            window: position.window,
            buffer: position.buffer,
            changedtick: position.changedtick,
            line: position.line,
            byte_column: position.byte_column,
            gesture,
            phase,
        }
    }

    fn precision_image_at(&self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        self.imp().presented.borrow().as_ref().is_some_and(|shown| {
            shown.frame.windows.iter().any(|window| {
                shown.precision_windows.contains(&window.window)
                    && shown
                        .offsets
                        .get(&window.window)
                        .is_some_and(|offset| *offset != 0.0)
                    && shown
                        .metrics
                        .rect(&window.view)
                        .is_some_and(|rect| rect.contains(x as f32, y as f32))
            })
        })
    }

    fn stale_precision_at(&self, x: f64, y: f64) -> bool {
        self.precision_image_at(x, y) && self.source_at(x, y).is_none()
    }

    fn should_settle_press(&self, x: f64, y: f64, button: u32, count: i32, modified: bool) -> bool {
        self.stale_precision_at(x, y)
            || (self.precision_image_at(x, y) && (button != 1 || count != 1 || modified))
    }

    fn stale_scroll_source_at(&self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let presented = self.imp().presented.borrow();
        let Some(shown) = presented.as_ref() else {
            return false;
        };
        let Some(window) = shown.frame.windows.iter().find(|window| {
            shown
                .metrics
                .rect(&window.view)
                .is_some_and(|rect| rect.contains(x as f32, y as f32))
        }) else {
            return false;
        };
        let state = self.imp().state.borrow();
        state.metrics != shown.metrics
            || state.frame.as_ref().is_none_or(|current| {
                current
                    .windows
                    .iter()
                    .find(|live| live.window == window.window)
                    .is_none_or(|live| {
                        live.buffer != window.buffer
                            || live.changedtick != window.changedtick
                            || live.view != window.view
                            || live.leftcol != window.leftcol
                            || live.textoff != window.textoff
                    })
            })
    }

    fn direct_source_at(&self, x: f64, y: f64) -> Option<Vim9BufferPosition> {
        let position = self.source_at(x, y)?;
        // Do not replace stationary Vim mouse behavior. Source transactions
        // are necessary only while precision presentation differs from its
        // integer grid; plain clicks/multi-clicks otherwise remain Vim-owned.
        let presented = self.imp().presented.borrow();
        let presented = presented.as_ref()?;
        // Cancellation/acknowledgement may retire the live pixel controller
        // before GTK paints its replacement. Ownership follows the submitted
        // image until that image is replaced, just like its hit coordinates.
        if !presented.precision_windows.contains(&position.window) {
            return None;
        }
        let offset = presented.offsets.get(&position.window).copied()?;
        (offset != 0.0).then_some(position)
    }

    fn freeze_drag_offset(&self, id: i64) {
        let mut pixels = self.imp().pixels.borrow_mut();
        for scroll in pixels.values_mut() {
            scroll.stop_animation();
        }
        // Button capture at the workbench root may already have retired
        // pending input. While waiting for Vim, a fling can expose several
        // sampled rows. Freeze the whole submitted image through the press,
        // including the fractional part, without resuming the fling.
        if pixels.contains_key(&id) {
            return;
        }
        let state = self.imp().state.borrow();
        let shown = self.imp().presented.borrow();
        let (Some(frame), Some(shown)) = (&state.frame, shown.as_ref()) else {
            return;
        };
        let Some(window) = frame.windows.iter().find(|w| w.window == id) else {
            return;
        };
        let offset = shown.offsets.get(&id).copied().unwrap_or_default();
        if offset == 0.0
            || !shown
                .frame
                .windows
                .iter()
                .any(|old| old.window == id && old.same_first_row(window))
        {
            return;
        }
        if let Some(mut pixel) = Vim9PixelScroll::new(window, state.metrics) {
            pixel.push(-f64::from(offset) / f64::from(state.metrics.line_height));
            pixels.insert(id, pixel);
        }
    }

    fn press_source(&self, session: &Vim9Session, x: f64, y: f64) -> bool {
        let Some(position) = self.direct_source_at(x, y) else {
            return false;
        };
        self.cancel_navigation();
        let gesture = self.imp().gesture_sequence.get() % i32::MAX as u64 + 1;
        let Ok(request) = session.send(Self::pointer_command(
            position,
            gesture,
            Vim9PointerPhase::Press,
        )) else {
            // This press targets a visible fractional image. Failed transport
            // must settle it, not fall through to different terminal cells.
            self.cancel_scroll();
            return true;
        };
        self.imp().gesture_sequence.set(gesture);
        self.stop_touchpad();
        self.freeze_drag_offset(position.window);
        *self.imp().source_gesture.borrow_mut() = Some(SourceGesture {
            gesture,
            request,
            last: position,
            pending: None,
            released: false,
            edge: None,
        });
        // Drop unsent legacy wheel impulses; an already accepted source-bound
        // scroll stays ordered ahead of the click on the same bridge channel.
        let mut input = self.imp().scroll_input.borrow_mut();
        input.pending.clear();
        input.fractions.clear();
        input.requested.clear();
        input.after_key = None;
        self.imp().motions.borrow_mut().clear();
        true
    }

    fn queue_source_pointer(&self, x: f64, y: f64, phase: Vim9PointerPhase) -> bool {
        if self.overlays_visible() {
            self.cancel_scroll();
            return false;
        }
        let mut gesture = self.imp().source_gesture.borrow_mut();
        let Some(gesture) = gesture.as_mut() else {
            return false;
        };
        if gesture.released {
            return true;
        }
        let state = self.imp().state.borrow();
        let presented = self.imp().presented.borrow();
        let position = (|| {
            let shown = presented.as_ref()?;
            let live = state.frame.as_ref()?;
            let id = gesture.last.window;
            let previous = shown.frame.windows.iter().find(|w| w.window == id)?;
            let current = live.windows.iter().find(|w| w.window == id)?;
            if state.metrics != shown.metrics
                || state.preedit.is_some()
                || !matches!(live.mode.as_str(), "n" | "v")
                || !previous.native_pointer
                || !current.native_pointer
                || previous.buffer != gesture.last.buffer
                || previous.changedtick != gesture.last.changedtick
                || !same_scroll_window(&shown.frame, live, previous, current)
            {
                return None;
            }
            let offset = shown.offsets.get(&id).copied().unwrap_or_default();
            let view = Vim9Viewport::new(&shown.frame, id, shown.metrics, offset)?;
            let point = (x as f32, y as f32);
            let edge = DragEdge::at(point, view.clip(), gesture.edge, state.time);
            if phase == Vim9PointerPhase::Drag {
                gesture.edge = edge;
            } else if edge.is_some() {
                return None;
            }
            Some(view.drag_anchor_at(point.0, point.1)?.position)
        })();
        if phase == Vim9PointerPhase::Release {
            // Releasing outside the split completes at the last admitted
            // source target, never at another split or fabricated source row.
            gesture.pending = Some((position.unwrap_or(gesture.last), phase));
            gesture.released = true;
            gesture.edge = None;
        } else if let Some(position) = position {
            if position != gesture.last {
                gesture.pending = Some((position, phase));
                gesture.last = position;
            }
        }
        true
    }

    fn source_motion(&self, x: f64, y: f64, primary_down: bool) {
        if self.overlays_visible() {
            self.cancel_scroll();
            return;
        }
        if primary_down {
            self.queue_source_pointer(x, y, Vim9PointerPhase::Drag);
        } else if let Some(gesture) = self.imp().source_gesture.borrow_mut().as_mut() {
            // Some compositors/widget grabs lose the release event. A later
            // hover must finish at the last admitted target, never extend the
            // selection to the unpressed pointer's new location.
            if !gesture.released {
                gesture.pending = Some((gesture.last, Vim9PointerPhase::Release));
                gesture.released = true;
                gesture.edge = None;
            }
        }
    }

    fn advance_native_input(
        &self,
        session: &Vim9Session,
        input: &Vim9InputSnapshot,
        next: &Option<Arc<Vim9RenderFrame>>,
        metrics: Metrics,
        enabled: bool,
    ) {
        self.imp().pixel_enabled.set(enabled);
        let after_key = self
            .imp()
            .scroll_input
            .borrow_mut()
            .after_key
            .take()
            .filter(|key| glib::monotonic_time() as f64 / 1_000_000.0 - key.started < 0.200);
        let Some(frame) = next.as_ref() else {
            self.imp().touchpad_window.set(None);
            self.imp().pixels.borrow_mut().clear();
            self.imp().source_gesture.borrow_mut().take();
            // Keep last-image ownership until GTK actually clears/replaces
            // the surface; an intervening click must not hit a different grid.
            return;
        };
        if frame.has_overlays() {
            // Menu input is separate from buffer wheel and pointer requests.
            self.imp().pixel_enabled.set(false);
            if self
                .imp()
                .state
                .borrow()
                .frame
                .as_ref()
                .is_none_or(|old| !old.has_overlays())
            {
                self.cancel_scroll();
            }
            return;
        }
        self.imp().completion_press.set(None);
        self.imp().completion_scroll.set((0, 0.0));
        self.imp()
            .scroll_input
            .borrow_mut()
            .retire_render_only(frame);
        {
            let mut motions = self.imp().motions.borrow_mut();
            let before = motions.len();
            motions.retain(|window, _| legacy_scroll_target(frame, *window));
            if motions.len() != before {
                self.queue_draw();
            }
        }
        let changed_geometry = {
            let state = self.imp().state.borrow();
            state.metrics != metrics
                || state.frame.as_ref().is_some_and(|old| {
                    old.rows != frame.rows
                        || old.columns != frame.columns
                        || old.windows.len() != frame.windows.len()
                        || old
                            .windows
                            .iter()
                            .zip(&frame.windows)
                            .any(|(a, b)| a.window != b.window || a.view != b.view)
                })
        };
        if self.imp().touchpad_window.get().is_some_and(|id| {
            !enabled
                || changed_geometry
                || !matches!(frame.mode.as_str(), "n" | "i")
                || !frame
                    .windows
                    .iter()
                    .any(|w| w.window == id && w.native_scroll)
        }) {
            self.stop_touchpad();
        }
        let mut pointer = self.imp().source_gesture.borrow_mut();
        if !enabled
            || changed_geometry
            || !matches!(frame.mode.as_str(), "n" | "v")
            || pointer.as_ref().is_some_and(|gesture| {
                !frame.windows.iter().any(|w| {
                    w.window == gesture.last.window
                        && w.buffer == gesture.last.buffer
                        && w.changedtick == gesture.last.changedtick
                        && w.native_pointer
                })
            })
        {
            *pointer = None;
        }
        let mut waiting = None;
        let mut moved = None;
        if let Some(key) = after_key.filter(|_| enabled && !changed_geometry && pointer.is_none()) {
            let state = self.imp().state.borrow();
            if let Some(old) = &state.frame {
                if Arc::ptr_eq(old, frame) {
                    waiting = Some(key);
                } else {
                    match key.viewport_moved(old, frame) {
                        Some(true) => moved = Some(key),
                        Some(false) if key.expects_scroll => waiting = Some(key),
                        _ => {}
                    }
                }
            }
        }
        self.imp().scroll_input.borrow_mut().after_key = waiting;
        let mut pixels = self.imp().pixels.borrow_mut();
        let before = pixels.len();
        let was_animating = pixels.values().any(Vim9PixelScroll::is_animating);
        // Releasing a source-bound drag ends its transaction, but Visual
        // selection still refers to the same frozen fractional image. Keep
        // that image until actual input or an incompatible frame retires it.
        if !enabled || changed_geometry || !matches!(frame.mode.as_str(), "n" | "i" | "v") {
            pixels.clear();
        } else {
            pixels.retain(|window, scroll| {
                frame
                    .windows
                    .iter()
                    .find(|w| w.window == *window)
                    .is_some_and(|w| {
                        let pending = scroll
                            .request_id()
                            .is_some_and(|id| input.command_pending(id));
                        if scroll.reconcile(w, metrics, pending) {
                            return true;
                        }
                        // Never retry a submitted request or rebind a pointer.
                        if pointer.is_some() || scroll.request_id().is_some() {
                            return false;
                        }
                        let Some(fresh) = moved.and_then(|key| key.follow(w, metrics)) else {
                            return false;
                        };
                        *scroll = fresh;
                        true
                    })
            });
        }
        if pixels.len() != before || was_animating {
            self.queue_draw();
        }
        if pointer.is_none() && matches!(frame.mode.as_str(), "n" | "i") {
            // The same snapshot can span several ticks. Never send a
            // generation-checked scroll against the pre-key topline.
            for (window, scroll) in pixels.iter_mut() {
                if waiting.is_some_and(|key| key.window == *window) {
                    continue;
                }
                if let Some(command) = scroll.command() {
                    if let Ok(id) = session.send(command) {
                        scroll.submitted(id);
                    }
                }
            }
        }
        if let Some(gesture) = pointer.as_mut() {
            if !input.command_pending(gesture.request) {
                if !gesture.released && gesture.pending.is_none() {
                    if let Some(edge) = &mut gesture.edge {
                        let shown = self.imp().presented.borrow();
                        if let Some(shown) = shown.as_ref().filter(|p| Arc::ptr_eq(frame, &p.frame))
                        {
                            let now = glib::monotonic_time() as f64 / 1_000_000.0;
                            if let Some(position) = edge.step(shown, gesture.last, now) {
                                gesture.pending = Some((position, Vim9PointerPhase::Drag));
                            }
                        }
                    }
                }
                if let Some((position, phase)) = gesture.pending.take() {
                    match session.send(Self::pointer_command(position, gesture.gesture, phase)) {
                        Ok(id) => {
                            gesture.request = id;
                            gesture.last = position;
                        }
                        // Fail closed on transport saturation/disconnect. Do
                        // not replay an old drag after unrelated keyboard input.
                        Err(_) => {
                            *pointer = None;
                        }
                    }
                } else if gesture.released {
                    // A click without a drag can return directly to Normal
                    // mode. Discard whole-row motion frozen for hit testing
                    // instead of sending it as a new scroll after release.
                    if frame.mode == "n"
                        && pixels
                            .get(&gesture.last.window)
                            .is_some_and(|scroll| scroll.command().is_some())
                    {
                        pixels.remove(&gesture.last.window);
                        self.queue_draw();
                    }
                    *pointer = None;
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn scroll_offset(&self, window: i64) -> f64 {
        let state = self.imp().state.borrow();
        state.frame.as_ref().map_or(0.0, |frame| {
            f64::from(self.presentation_offset(&state, frame, window))
        })
    }

    #[cfg(test)]
    pub(super) fn native_font_size(&self) -> i32 {
        self.imp().state.borrow().font.size()
    }

    #[cfg(test)]
    pub(super) fn scene_build_count(&self) -> usize {
        self.imp().scene_builds.get()
    }

    #[cfg(test)]
    pub(super) fn painted_frame(&self) -> Option<Arc<Vim9RenderFrame>> {
        let frame = self.imp().state.borrow().frame.clone()?;
        (self.imp().painted_revision.get() == frame.revision).then_some(frame)
    }

    #[cfg(test)]
    pub(super) fn painted_geometry(&self) -> Option<(Metrics, Vim9PixelRect)> {
        let presented = self.imp().presented.borrow();
        let presented = presented.as_ref()?;
        Some((presented.metrics, presented.cursor?))
    }
}

fn owns_scroll_zoom(modifiers: gdk::ModifierType, preediting: bool) -> bool {
    !preediting
        && modifiers.contains(gdk::ModifierType::CONTROL_MASK)
        && !modifiers.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK)
}

fn scroll_zoom_step(delta: f64, unit: gdk::ScrollUnit) -> Option<f64> {
    if !delta.is_finite() || delta == 0.0 {
        return None;
    }
    // GDK defines wheel units as detents and surface units as logical pixels.
    // 40 pixels per point is our zoom sensitivity, not a device conversion.
    Some(match unit {
        gdk::ScrollUnit::Surface => -delta / 40.0,
        _ => -delta,
    })
}

pub(super) fn font_zoom_key(key: gdk::Key, modifiers: gdk::ModifierType) -> Option<Option<f64>> {
    let character = match key {
        gdk::Key::KP_Add => Some('+'),
        gdk::Key::KP_Subtract => Some('-'),
        gdk::Key::KP_0 => Some('0'),
        _ => key.to_unicode(),
    };
    crate::vim9_zoom::key_step(
        character,
        modifiers.contains(gdk::ModifierType::CONTROL_MASK),
        modifiers.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK),
    )
}

pub(super) fn contains_buffer_pointer(root: &gtk::Widget) -> bool {
    if let Some(surface) = root.downcast_ref::<BufferSurface>() {
        return surface.is_mapped() && surface.imp().pointer.get().is_some();
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if contains_buffer_pointer(&widget) {
            return true;
        }
        child = widget.next_sibling();
    }
    false
}

fn zoom_font(font_button: &gtk::FontDialogButton, step: Option<f64>) {
    let Some(mut font) = font_button.font_desc() else {
        return;
    };
    let current = f64::from(font.size()) / f64::from(pango::SCALE);
    let size = step.map_or(12.0, |step| (current + step).clamp(6.0, 72.0));
    if font.is_size_absolute() {
        font.set_absolute_size(size * f64::from(pango::SCALE));
    } else {
        font.set_size((size * f64::from(pango::SCALE)).round() as i32);
    }
    font_button.set_font_desc(&font);
}

pub(super) struct NativeBuffer {
    pub widget: gtk::Overlay,
    pub menu: gtk::MenuButton,
    pub badge: gtk::Label,
    pub surface: BufferSurface,
}

impl NativeBuffer {
    pub(super) fn new(
        session: &Vim9Session,
        terminal: &EditorTerminal,
        native_enabled: bool,
        smooth_enabled: bool,
    ) -> Self {
        let widget = gtk::Overlay::new();
        widget.set_child(Some(terminal.root()));
        let surface = BufferSurface::new();
        widget.add_overlay(&surface);
        widget.set_measure_overlay(&surface, false);
        let badge = gtk::Label::new(Some("GUI · connecting"));
        badge.add_css_class("caption");
        badge.set_ellipsize(pango::EllipsizeMode::End);
        badge.set_max_width_chars(28);
        badge.set_single_line_mode(true);
        badge.set_tooltip_text(Some(
            "The editor buffer is drawn from Vim GUI highlight colors.",
        ));

        let menu = gtk::MenuButton::new();
        menu.set_icon_name("preferences-desktop-font-symbolic");
        menu.set_tooltip_text(Some("Editor rendering, font and line spacing"));
        let popover = gtk::Popover::new();
        let settings = gtk::Box::new(gtk::Orientation::Vertical, 10);
        settings.set_margin_start(14);
        settings.set_margin_end(14);
        settings.set_margin_top(14);
        settings.set_margin_bottom(14);
        let render_status = gtk::Label::new(Some("GUI · connecting"));
        render_status.set_xalign(0.0);
        render_status.set_wrap(true);
        render_status.add_css_class("caption");
        settings.append(&render_status);
        let enabled = gtk::CheckButton::with_label("Native GUI buffer");
        enabled.set_active(native_enabled);
        enabled.set_tooltip_text(Some("Use Vim's GUI RGB highlights and Pango text rendering. Unsupported views use Vim's compatibility display."));
        settings.append(&enabled);
        let smooth = gtk::CheckButton::with_label("Smooth scrolling");
        smooth.set_active(smooth_enabled);
        smooth.set_tooltip_text(Some(
            "Smooth wheel steps and short Normal-mode cursor moves. Precision devices follow your fingers. System reduced motion takes priority.",
        ));
        settings.append(&smooth);
        {
            let surface = surface.clone();
            smooth.connect_toggled(move |_| surface.cancel_scroll());
        }
        let font_dialog = gtk::FontDialog::new();
        font_dialog.set_title("Editor font");
        font_dialog.set_filter(Some(&gtk::CustomFilter::new(|object| {
            object.downcast_ref::<pango::FontFamily>().map_or_else(
                || {
                    object
                        .downcast_ref::<pango::FontFace>()
                        .is_some_and(|face| face.family().is_monospace())
                },
                |family| family.is_monospace(),
            )
        })));
        let font = gtk::FontDialogButton::new(Some(font_dialog));
        font.set_font_desc(&pango::FontDescription::from_string("Monospace 12"));
        font.set_tooltip_text(Some(
            "Editor font; workspace and sidebar fonts keep their own settings",
        ));
        settings.append(&font);
        let ligatures = gtk::CheckButton::with_label("Font ligatures");
        ligatures.set_active(true);
        settings.append(&ligatures);
        let spacing_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        spacing_row.append(&gtk::Label::new(Some("Line spacing")));
        let spacing = gtk::SpinButton::with_range(1.0, 1.8, 0.05);
        spacing.set_digits(2);
        spacing.set_value(1.15);
        spacing.set_tooltip_text(Some("Line height multiplier for this editor"));
        terminal.set_line_height_scale(1.15);
        spacing_row.append(&spacing);
        settings.append(&spacing_row);
        popover.set_child(Some(&settings));
        menu.set_popover(Some(&popover));

        // A single native IM context owns composition while the native buffer
        // is visible. Commits still enter the real Vim PTY; ordinary special
        // keys fall through to VTE. Otherwise VTE would draw preedit beneath
        // the opaque native buffer and hide Chinese/Japanese composition.
        let im = gtk::IMMulticontext::new();
        im.set_client_widget(Some(terminal.widget()));
        im.set_use_preedit(true);
        let im_keys = gtk::EventControllerKey::new();
        im_keys.set_name(Some("vim9-native-input-method"));
        im_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        terminal.add_controller(im_keys.clone());
        {
            let weak_terminal = terminal.downgrade();
            let weak_surface = surface.downgrade();
            im.connect_commit(move |_, text| {
                if let Some(terminal) = weak_terminal.upgrade() {
                    terminal.commit_text(text);
                }
                if let Some(surface) = weak_surface.upgrade() {
                    surface.set_preedit(None);
                }
            });
        }
        {
            let weak_surface = surface.downgrade();
            im.connect_preedit_changed(move |im| {
                if let Some(surface) = weak_surface.upgrade() {
                    let (text, attributes, cursor) = im.preedit_string();
                    surface.set_preedit((!text.is_empty()).then(|| Preedit {
                        text: text.into(),
                        attributes,
                        cursor,
                    }));
                }
            });
        }
        {
            let weak_surface = surface.downgrade();
            im.connect_preedit_end(move |_| {
                if let Some(surface) = weak_surface.upgrade() {
                    surface.set_preedit(None);
                }
            });
        }
        {
            let terminal = terminal.clone();
            let surface = surface.clone();
            font.connect_font_desc_notify(move |font| {
                if let Some(font) = font.font_desc() {
                    terminal.set_font(&font);
                    surface.set_font(&font);
                }
            });
        }
        {
            let terminal = terminal.clone();
            spacing.connect_value_changed(move |spacing| {
                terminal.set_line_height_scale(spacing.value())
            });
        }
        {
            let surface = surface.clone();
            ligatures.connect_toggled(move |button| {
                surface.imp().state.borrow_mut().ligatures = button.is_active();
                surface.imp().layouts.borrow_mut().clear();
                surface.queue_draw();
            });
        }

        // Capture on the overlay, before the pane's scrolling container
        // and PTY mouse-reporting controller. GTK runs legacy handlers on
        // the same widget even when a sibling gesture claims the press.
        let motion = gtk::EventControllerMotion::new();
        motion.set_name(Some("vim9-buffer-pointer"));
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let surface = surface.downgrade();
            motion.connect_enter(move |_, x, y| {
                if let Some(surface) = surface.upgrade() {
                    // A stationary pointer can enter a newly mapped editor
                    // without a motion event before its first wheel gesture.
                    surface.imp().pointer.set(Some((x, y)));
                }
            });
        }
        {
            let surface = surface.downgrade();
            motion.connect_motion(move |controller, x, y| {
                if let Some(surface) = surface.upgrade() {
                    surface.imp().pointer.set(Some((x, y)));
                    surface.source_motion(
                        x,
                        y,
                        controller
                            .current_event_state()
                            .contains(gdk::ModifierType::BUTTON1_MASK),
                    );
                }
            });
        }
        {
            let surface = surface.downgrade();
            motion.connect_leave(move |_| {
                if let Some(surface) = surface.upgrade() {
                    surface.imp().pointer.set(None);
                }
            });
        }
        widget.add_controller(motion);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_name(Some("vim9-buffer-smooth-scroll"));
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        // GTK delivers Wayland finger deltas in logical surface pixels.
        // Only axis_stop can start a coast. A hold timeout, X11 smooth
        // wheel or a new contact must never synthesize a second tail.
        {
            let surface = surface.downgrade();
            scroll.connect_scroll_begin(move |_| {
                if let Some(surface) = surface.upgrade() {
                    surface.stop_touchpad();
                    surface
                        .imp()
                        .scroll_clock
                        .set(Some(std::time::Instant::now()));
                }
            });
        }
        {
            let surface = surface.downgrade();
            scroll.connect_scroll_end(move |controller| {
                if let Some(surface) = surface.upgrade() {
                    if controller.current_event().is_some_and(|event| {
                        event
                            .downcast_ref::<gdk::ScrollEvent>()
                            .is_some_and(|event| event.is_stop())
                    }) {
                        surface.release_touchpad(
                            surface.sample_touchpad_time(controller.current_event_time()),
                        );
                    } else {
                        surface.stop_touchpad();
                    }
                }
            });
        }
        {
            let surface = surface.downgrade();
            let session = session.clone();
            scroll.connect_scroll(move |controller, dx, dy| {
                let Some(surface) = surface.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let modifiers = controller.current_event_state();
                let modified = modifiers.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK
                        | gdk::ModifierType::SHIFT_MASK,
                );
                if modified || dx.abs() > dy.abs() {
                    surface.stop_touchpad();
                }
                if surface.is_preediting() {
                    // Keep a candidate selection anchored to the composing
                    // text. Letting this through would scroll the PTY below.
                    return glib::Propagation::Stop;
                }
                if surface.overlays_visible() {
                    surface.cancel_scroll();
                    if let Some((x, y)) = surface.imp().pointer.get().filter(|_| !modified) {
                        let delta = if dx.abs() > dy.abs() {
                            0.0
                        } else if controller.unit() == gdk::ScrollUnit::Surface {
                            dy / f64::from(surface.imp().state.borrow().metrics.line_height)
                        } else {
                            dy
                        };
                        if surface.completion_event(x, y, CompletionGesture::Wheel(delta), |cmd| {
                            let _ = session.send(cmd);
                        }) {
                            surface.restart_cursor_blink();
                            return glib::Propagation::Stop;
                        }
                    }
                    return glib::Propagation::Proceed;
                }
                let Some((x, y)) = surface.imp().pointer.get() else {
                    surface.stop_touchpad();
                    return glib::Propagation::Proceed;
                };
                if surface.stale_scroll_source_at(x, y) {
                    surface.cancel_scroll();
                    return glib::Propagation::Stop;
                }
                if owns_scroll_zoom(modifiers, surface.is_preediting()) {
                    // The zoom controller owns this gesture and invalidates
                    // old viewport geometry through the font-change handler.
                    return glib::Propagation::Proceed;
                }
                if modified || dy == 0.0 || dx.abs() > dy.abs() {
                    // GDK can end a precision gesture with a zero-delta
                    // event. Small transverse jitter also should not discard
                    // the fraction between two vertical samples.
                    if surface.precision_image_at(x, y) {
                        if modified {
                            surface.cancel_scroll();
                        }
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                let smooth_event = controller.current_event().is_some_and(|event| {
                    event
                        .downcast_ref::<gdk::ScrollEvent>()
                        .is_some_and(|event| event.direction() == gdk::ScrollDirection::Smooth)
                });
                let accepted = if smooth_event {
                    // Wayland also sends surface units for continuous
                    // trackpoints. Only finger motion owns a release tail.
                    let source = if controller.current_event_device().is_some_and(|device| {
                        device.source() == gdk::InputSource::Touchpad
                            && device.display().type_().name() == "GdkWaylandDisplay"
                    }) {
                        ScrollSource::WaylandTouchpad(controller.current_event_time())
                    } else {
                        ScrollSource::Smooth
                    };
                    surface.enqueue_scroll_input(x, y, dy, controller.unit(), source)
                } else {
                    surface.enqueue_scroll(x, y, dy, controller.unit())
                };
                if accepted {
                    glib::Propagation::Stop
                } else {
                    surface.stop_touchpad();
                    glib::Propagation::Proceed
                }
            });
        }
        widget.add_controller(scroll);
        // Keyboard/preedit cancels unsent native gestures before PTY input.
        let editing = gtk::EventControllerKey::new();
        editing.set_name(Some("vim9-buffer-scroll-stop"));
        editing.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let surface = surface.downgrade();
            editing.connect_key_pressed(move |_, key, _, modifiers| {
                if let Some(surface) = surface.upgrade() {
                    // Retarget a held navigation key from the current visual
                    // position, but never carry a pending wheel into an edit.
                    surface.begin_keyboard(
                        key,
                        modifiers,
                        glib::monotonic_time() as f64 / 1_000_000.0,
                    );
                }
                glib::Propagation::Proceed
            });
        }
        terminal.add_controller(editing);
        let clicking = gtk::GestureClick::new();
        clicking.set_name(Some("vim9-buffer-click"));
        clicking.set_button(0);
        clicking.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let surface = surface.downgrade();
            let terminal = terminal.downgrade();
            let session = session.clone();
            let im = im.clone();
            clicking.connect_pressed(move |gesture, count, x, y| {
                let Some(surface) = surface.upgrade() else {
                    return;
                };
                if surface.contains_presented_buffer_point(x, y) {
                    if surface.is_preediting() {
                        im.reset();
                        surface.set_preedit(None);
                    }
                    if let Some(terminal) = terminal.upgrade() {
                        terminal.grab_focus();
                    }
                    // A same-cell click has no cursor-frame change to restart
                    // the clock. Show it now and retain Vim's next wait period.
                    surface.restart_cursor_blink();
                }
                let modified = gesture.current_event_state().intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::SHIFT_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK,
                );
                if surface.overlays_visible() {
                    surface.cancel_scroll();
                    if gesture.current_button() == 1
                        && !modified
                        && surface.completion_event(x, y, CompletionGesture::Click(count), |cmd| {
                            let _ = session.send(cmd);
                        })
                    {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                    return;
                }
                if surface.should_settle_press(x, y, gesture.current_button(), count, modified) {
                    // Consume unsupported clicks and stale images until the
                    // fractional view settles. Their integer terminal cells
                    // would not address the source currently on screen.
                    surface.cancel_scroll();
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    return;
                }
                if gesture.current_button() == 1
                    && count == 1
                    && !modified
                    && surface.press_source(&session, x, y)
                {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                } else {
                    surface.cancel_scroll();
                }
            });
        }
        {
            let surface = surface.downgrade();
            clicking.connect_released(move |gesture, _, x, y| {
                if gesture.current_button() != 1 {
                    return;
                }
                if let Some(surface) = surface.upgrade() {
                    if surface.queue_source_pointer(x, y, Vim9PointerPhase::Release) {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                }
            });
        }
        {
            let surface = surface.downgrade();
            clicking.connect_unpaired_release(move |_, x, y, button, _| {
                if button == 1 {
                    if let Some(surface) = surface.upgrade() {
                        surface.queue_source_pointer(x, y, Vim9PointerPhase::Release);
                    }
                }
            });
        }
        {
            let surface = surface.downgrade();
            clicking.connect_cancel(move |_, _| {
                if let Some(surface) = surface.upgrade() {
                    surface.cancel_scroll();
                }
            });
        }
        widget.add_controller(clicking);

        // Zoom belongs to the buffer even when the workbench chrome is off.
        // Updating the font control uses the same frame invalidation and real
        // Vim-grid resize path as the native font chooser.
        let zoom_keys = gtk::EventControllerKey::new();
        zoom_keys.set_name(Some("vim9-buffer-zoom"));
        zoom_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let font = font.downgrade();
            let surface = surface.downgrade();
            zoom_keys.connect_key_pressed(move |_, key, _, modifiers| {
                if surface
                    .upgrade()
                    .is_some_and(|surface| surface.is_preediting())
                {
                    return glib::Propagation::Proceed;
                }
                let step = font_zoom_key(key, modifiers);
                match (font.upgrade(), step) {
                    (Some(font), Some(step)) => {
                        zoom_font(&font, step);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }
        terminal.add_controller(zoom_keys);
        let zoom_scroll =
            gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        zoom_scroll.set_name(Some("vim9-buffer-zoom-scroll"));
        zoom_scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let font = font.downgrade();
            let surface = surface.downgrade();
            zoom_scroll.connect_scroll(move |controller, _, dy| {
                if !owns_scroll_zoom(
                    controller.current_event_state(),
                    surface
                        .upgrade()
                        .is_some_and(|surface| surface.is_preediting()),
                ) {
                    return glib::Propagation::Proceed;
                }
                let Some(step) = scroll_zoom_step(dy, controller.unit()) else {
                    return glib::Propagation::Proceed;
                };
                let Some(font) = font.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                zoom_font(&font, Some(step));
                glib::Propagation::Stop
            });
        }
        terminal.add_controller(zoom_scroll);

        install_im_cursor(&surface, terminal, &im);
        let im_active = Rc::new(Cell::new(false));
        {
            let im = im.clone();
            let im_active = im_active.clone();
            let surface = surface.clone();
            terminal.connect_has_focus_notify(move |terminal| {
                if im_active.get() {
                    if terminal.has_focus() {
                        im.focus_in();
                    } else {
                        im.focus_out();
                        if surface.is_preediting() {
                            im.reset();
                            surface.set_preedit(None);
                        }
                    }
                }
                if !terminal.has_focus() {
                    surface.cancel_scroll();
                }
                surface.imp().state.borrow_mut().focused = terminal.has_focus();
                surface.queue_draw();
            });
        }
        let session = session.clone();
        let weak_terminal = terminal.downgrade();
        let poll_surface = surface.clone();
        let poll_badge = badge.clone();
        let poll = RefCell::new((None, 0, 0, String::new()));
        let update = move |now: f64| {
            let mut poll = poll.borrow_mut();
            let (subscribed, font_generation, render_revision_floor, old_status) = &mut *poll;
            let terminal = weak_terminal.upgrade()?;
            let wanted = enabled.is_active();
            let input = session.input_snapshot();
            let frame = input.frame.clone();
            let generation = poll_surface.imp().state.borrow().font_generation;
            if generation != *font_generation {
                *font_generation = generation;
                *render_revision_floor = frame.as_ref().map_or(0, |frame| frame.revision);
                // A font-family/style change can retain the same PTY geometry.
                // Re-subscribing explicitly requests a fresh keyframe in that
                // case, instead of waiting forever for a Vim resize event.
                *subscribed = None;
            }
            // send() is bounded and refuses unauthenticated sessions; retry
            // subscription after startup rather than silently losing it.
            // Wait for VTE's new grid before requesting a keyframe: racing
            // that request with allocation can leave Vim 9.1 on the old grid.
            // Disabling rendering does not need to wait for allocation.
            if *subscribed != Some(wanted)
                && (!wanted || terminal.grid_matches_allocation())
                && session
                    .send(Vim9Command::SetRender { enabled: wanted })
                    .is_ok()
            {
                *subscribed = Some(wanted);
            }
            let geometry_matches = frame.as_ref().is_some_and(|frame| {
                frame.revision > *render_revision_floor
                    && terminal.grid_matches_allocation()
                    && (frame.rows, frame.columns) == terminal.grid_size()
            });
            let terminal_selection = terminal.has_selection();
            let active = wanted
                && !terminal_selection
                && geometry_matches
                && frame.as_ref().is_some_and(|frame| frame.supported);
            poll_surface.update_render_scale();
            let metrics = terminal_metrics(&terminal);
            let next = if active { frame.clone() } else { None };
            let animations =
                smooth.is_active() && poll_surface.settings().is_gtk_enable_animations();
            if poll_surface.imp().wheel_animation.replace(animations) && !animations {
                poll_surface.stop_touchpad();
                for scroll in poll_surface.imp().pixels.borrow_mut().values_mut() {
                    scroll.stop_animation();
                }
            }
            // Raw surface pixels describe direct manipulation, independent
            // of the optional animation used to interpolate wheel notches.
            poll_surface.advance_native_input(&session, &input, &next, metrics, active);
            if poll_surface.imp().touchpad_window.get().is_some() {
                poll_surface
                    .imp()
                    .scroll_clock
                    .set(Some(std::time::Instant::now()));
            }
            poll_surface.retarget_scroll(&next, metrics, now, animations);
            {
                let mut input = poll_surface.imp().scroll_input.borrow_mut();
                input.requested.retain(|_, time| now - *time < 0.25);
                if active {
                    let pending = std::mem::take(&mut input.pending);
                    for (window, lines) in pending {
                        if lines == 0
                            || !frame
                                .as_ref()
                                .is_some_and(|frame| legacy_scroll_target(frame, window))
                        {
                            continue;
                        }
                        if session.send(Vim9Command::Scroll { window, lines }).is_ok() {
                            input.requested.insert(window, now);
                        } else {
                            input.pending.insert(window, lines);
                        }
                    }
                } else {
                    input.pending.clear();
                    input.fractions.clear();
                    input.requested.clear();
                }
            }
            let navigating = poll_surface.update_navigation(
                next.as_ref(),
                metrics,
                now,
                animations && terminal.has_focus(),
            );
            let mut state = poll_surface.imp().state.borrow_mut();
            let mut changed = match (&state.frame, &next) {
                (Some(previous), Some(next)) => !Arc::ptr_eq(previous, next),
                (None, None) => false,
                _ => true,
            } || state.metrics != metrics;
            let focused = terminal.has_focus();
            if navigating
                || poll_surface.imp().source_gesture.borrow().is_some()
                || next.as_ref().is_some_and(|frame| {
                    poll_surface
                        .imp()
                        .pixels
                        .borrow()
                        .get(&frame.window)
                        .is_some_and(Vim9PixelScroll::is_animating)
                })
            {
                state.cursor_blink.reset();
            }
            let cursor_on =
                if let Some(frame) = next.as_ref().filter(|f| f.cursor.appearance.is_some()) {
                    state
                        .cursor_blink
                        .sample(frame, focused, std::time::Instant::now())
                        .0
                } else {
                    state.cursor_blink.reset();
                    true
                };
            changed |= state.cursor_on != cursor_on;
            state.cursor_on = cursor_on;
            let reset_preedit = state.preedit.is_some()
                && state
                    .frame
                    .as_ref()
                    .zip(next.as_ref())
                    .is_some_and(|(old, new)| old.window != new.window || old.buffer != new.buffer);
            state.metrics = metrics;
            state.time = now;
            state.frame = next;
            state.focused = focused;
            if !active || reset_preedit {
                state.preedit = None;
            }
            drop(state);
            if reset_preedit {
                im.reset();
            }
            if changed {
                poll_surface.queue_draw();
            }

            if im_active.replace(active) != active {
                terminal.delegate_composition(active);
                if active {
                    im_keys.set_im_context(Some(&im));
                    if terminal.has_focus() {
                        im.focus_in();
                    }
                } else {
                    im.focus_out();
                    im.reset();
                    im_keys.set_im_context(None::<&gtk::IMContext>);
                }
            }
            let status = if !wanted {
                "Vim · compatibility display".into()
            } else if terminal_selection {
                "Vim · terminal text selection".into()
            } else if active {
                "GUI · RGB / Pango".into()
            } else if let Some(frame) = frame.as_ref() {
                if !frame.supported {
                    format!("Vim · {}", super::visible(&frame.fallback_reason))
                } else {
                    "GUI · resizing".into()
                }
            } else {
                "GUI · connecting".into()
            };
            if status != *old_status {
                poll_badge.set_label(&status);
                poll_badge.set_tooltip_text(Some(&status));
                render_status.set_label(&status);
                *old_status = status;
            }
            Some(
                navigating
                    || !poll_surface.imp().motions.borrow().is_empty()
                    || poll_surface
                        .imp()
                        .pixels
                        .borrow()
                        .values()
                        .any(Vim9PixelScroll::is_animating),
            )
        };
        install_update_driver(&widget, update);
        Self {
            widget,
            menu,
            badge,
            surface,
        }
    }
}

// Notify the input method after the new snapshot, instead of reporting the
// previous caret on every poll. The IM client and the overlay are siblings.
// Their offsets are logical GTK coordinates even on a fractional-scale output.
fn install_im_cursor(surface: &BufferSurface, terminal: &EditorTerminal, im: &gtk::IMMulticontext) {
    let handler = Rc::new(Cell::new(None));
    let mapped = handler.clone();
    let client = terminal.widget().downgrade();
    let im = im.downgrade();
    surface.connect_map(move |surface| {
        let Some(clock) = surface.frame_clock() else {
            return;
        };
        let surface = surface.downgrade();
        let client = client.clone();
        let im = im.clone();
        let last = Cell::new(None);
        let id = clock.connect_after_paint(move |_| {
            let (Some(surface), Some(client), Some(im)) =
                (surface.upgrade(), client.upgrade(), im.upgrade())
            else {
                return;
            };
            let Some(cursor) = surface.presented_cursor().filter(|_| client.has_focus()) else {
                last.set(None);
                return;
            };
            let point = gtk::graphene::Point::new(cursor.x, cursor.y);
            let Some(point) = surface.compute_point(&client, &point) else {
                return;
            };
            let rect = gdk::Rectangle::new(
                point.x().round() as i32,
                point.y().round() as i32,
                cursor.width.ceil() as i32,
                cursor.height.ceil() as i32,
            );
            if last.replace(Some(rect)) != Some(rect) {
                im.set_cursor_location(&rect);
            }
        });
        mapped.set(Some((clock, id)));
    });
    surface.connect_unmap(move |_| {
        if let Some((clock, id)) = handler.take() {
            clock.disconnect(id);
        }
    });
}

// An X11 frame-clock tick can keep the display server busy even when the
// editor never queues a paint. Reconcile mapped editor state independently;
// use real frame ticks only while scroll or cursor motion needs them.
fn install_update_driver(widget: &gtk::Overlay, update: impl Fn(f64) -> Option<bool> + 'static) {
    if widget.display().type_().name() != "GdkX11Display" {
        widget.add_tick_callback(move |_, clock| {
            if update(clock.frame_time() as f64 / 1_000_000.0).is_some() {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
        return;
    }

    let update = Rc::new(update);
    let current_source = Rc::new(RefCell::new(None::<glib::SourceId>));
    let animation = Rc::new(RefCell::new(None::<gtk::TickCallbackId>));
    {
        let current_source = current_source.clone();
        let animation = animation.clone();
        widget.connect_map(move |widget| {
            let weak_widget = widget.downgrade();
            let animation_for_poll = animation.clone();
            let source_for_poll = current_source.clone();
            let update = update.clone();
            // Preserve the monitor's ordinary sampling cadence. Do not request
            // a GTK frame for a poll that keeps the visible editor unchanged.
            let refresh = widget
                .native()
                .and_then(|native| native.surface())
                .and_then(|surface| widget.display().monitor_at_surface(&surface))
                .map(|monitor| monitor.refresh_rate())
                .filter(|rate| *rate > 0)
                .unwrap_or(60_000);
            let interval_ms = (1_000_000 / refresh).clamp(4, 16) as u64;
            let source =
                glib::timeout_add_local(std::time::Duration::from_millis(interval_ms), move || {
                    let Some(widget) = weak_widget.upgrade() else {
                        source_for_poll.borrow_mut().take();
                        return glib::ControlFlow::Break;
                    };
                    if animation_for_poll.borrow().is_some() || !editor_toplevel_visible(&widget) {
                        return glib::ControlFlow::Continue;
                    }
                    let now = glib::monotonic_time() as f64 / 1_000_000.0;
                    match update(now) {
                        Some(true) => {
                            let update = update.clone();
                            let completed = animation_for_poll.clone();
                            let id = widget.add_tick_callback(move |widget, clock| {
                                if editor_toplevel_visible(widget)
                                    && update(clock.frame_time() as f64 / 1_000_000.0) == Some(true)
                                {
                                    glib::ControlFlow::Continue
                                } else {
                                    completed.borrow_mut().take();
                                    glib::ControlFlow::Break
                                }
                            });
                            *animation_for_poll.borrow_mut() = Some(id);
                        }
                        Some(false) => {}
                        None => {
                            source_for_poll.borrow_mut().take();
                            return glib::ControlFlow::Break;
                        }
                    }
                    glib::ControlFlow::Continue
                });
            *current_source.borrow_mut() = Some(source);
        });
    }
    widget.connect_unmap(move |_| {
        if let Some(source) = current_source.borrow_mut().take() {
            source.remove();
        }
        if let Some(id) = animation.borrow_mut().take() {
            id.remove();
        }
    });
}

fn editor_toplevel_visible(widget: &gtk::Overlay) -> bool {
    widget
        .native()
        .and_then(|native| native.surface())
        .is_some_and(|surface| {
            surface.is_mapped()
                && surface
                    .downcast::<gdk::Toplevel>()
                    .map_or(true, |toplevel| {
                        !toplevel.state().contains(gdk::ToplevelState::MINIMIZED)
                    })
        })
}

fn terminal_metrics(terminal: &EditorTerminal) -> Metrics {
    let (origin_x, origin_y, cell_width, line_height) = terminal.cell_metrics();
    Metrics {
        origin_x,
        origin_y,
        cell_width,
        line_height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn navigation_frame() -> (Vim9RenderFrame, Metrics) {
        let view = Vim9RenderRect {
            rows: 8,
            columns: 28,
            ..Default::default()
        };
        let cursor = Vim9RenderCursor {
            row: 2,
            column: 1,
            width: 1,
            visible: true,
            appearance: Some(jterm_core::vim9::Vim9CursorAppearance::default()),
            ..Default::default()
        };
        let window = Vim9RenderWindow {
            window: 2,
            buffer: 1,
            changedtick: 3,
            topline: 11,
            botline: 18,
            view: view.clone(),
            cursor: cursor.clone(),
            native_scroll: true,
            native_pointer: true,
            ..Default::default()
        };
        (
            Vim9RenderFrame {
                supported: true,
                rows: 9,
                columns: 28,
                window: 2,
                buffer: 1,
                changedtick: 3,
                mode: "n".into(),
                view,
                cursor,
                windows: vec![window],
                ..Default::default()
            },
            Metrics {
                origin_x: 1.0,
                origin_y: 2.0,
                cell_width: 8.0,
                line_height: 20.0,
            },
        )
    }

    #[test]
    fn keyboard_travel_retargets_in_place_and_rejects_unrelated_frames() {
        let (start, metrics) = navigation_frame();
        let mut end = start.clone();
        end.cursor.column += 4;
        let motion = Navigation::between(&start, &end, metrics, None, 0.0).unwrap();
        assert_eq!(motion.sample(0.0), (-32.0, 0.0, 0.0, 0.0));
        assert_eq!(motion.sample(0.030), (-4.0, 0.0, 0.0, 0.0));
        assert!(!motion.active(0.060));
        let mut again = end.clone();
        again.cursor.column += 1;
        let continued = Navigation::between(&end, &again, metrics, Some(motion), 0.030).unwrap();
        assert_eq!(continued.sample(0.030), (-12.0, 0.0, 0.0, 0.0));
        for invalidate in [
            |f: &mut Vim9RenderFrame| f.cursor.column += 12,
            |f: &mut Vim9RenderFrame| f.cursor.row += 4,
            |f: &mut Vim9RenderFrame| f.mode = "i".into(),
            |f: &mut Vim9RenderFrame| f.cursor.visible = false,
            |f: &mut Vim9RenderFrame| f.window += 1,
            |f: &mut Vim9RenderFrame| f.changedtick += 1,
            |f: &mut Vim9RenderFrame| f.windows[0].leftcol += 1,
            |f: &mut Vim9RenderFrame| f.windows.push(Vim9RenderWindow::default()),
            |f: &mut Vim9RenderFrame| f.completion = Some(Default::default()),
            |f: &mut Vim9RenderFrame| f.popups.push(Default::default()),
        ] {
            let mut unrelated = again.clone();
            invalidate(&mut unrelated);
            assert!(Navigation::between(&end, &unrelated, metrics, Some(motion), 0.030).is_none());
        }
    }

    #[test]
    fn touchpad_timestamp_accounts_for_dispatch_delay_and_wrap_without_rewinding() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let sampled = now - Duration::from_millis(24);
        assert_eq!(touchpad_time(100, 124, now, None), sampled);
        assert_eq!(touchpad_time(u32::MAX - 4, 19, now, None), sampled);
        let frame = now - Duration::from_millis(7);
        assert_eq!(touchpad_time(100, 124, now, Some(frame)), frame);
        assert_eq!(touchpad_time(0, 12, now, None), now);
        assert_eq!(touchpad_time(9, 1000, now, None), now);
    }

    #[test]
    fn navigation_keeps_a_continuous_caret_across_wide_glyphs() {
        let (ascii, mut metrics) = navigation_frame();
        metrics.cell_width = 7.375;
        let mut wide = ascii.clone();
        wide.cursor.column += 1;
        wide.cursor.width = 2;
        let forward = Navigation::between(&ascii, &wide, metrics, None, 0.0).unwrap();
        let (x, _, _, dw) = forward.sample(0.0);
        assert_eq!((x, dw), (-metrics.cell_width, -metrics.cell_width));
        let (x, _, _, dw) = forward.sample(0.030);
        let reverse = Navigation::between(&wide, &ascii, metrics, Some(forward), 0.030).unwrap();
        let (back, _, _, width) = reverse.sample(0.030);
        assert_eq!(
            (back, width),
            (x + metrics.cell_width, dw + metrics.cell_width)
        );
        assert!(!reverse.active(0.100));
    }

    #[test]
    fn drag_edges_follow_real_rows_and_stop_at_unavailable_margins() {
        let (mut frame, metrics) = navigation_frame();
        let clip = metrics.rect(&frame.view).unwrap();
        let window = &mut frame.windows[0];
        window.line_lengths = vec![0; 8];
        window.line_count = 64;
        for (row, line) in [(-1, 10), (8, 19), (9, 20)] {
            window.overscan.push(jterm_core::vim9::Vim9RenderMarginRow {
                row,
                line,
                ..Default::default()
            });
        }
        let mut shown = PresentedFrame {
            frame: Arc::new(frame),
            metrics,
            offsets: HashMap::new(),
            precision_windows: vec![2],
            cursor: None,
        };
        let last = Vim9BufferPosition {
            window: 2,
            buffer: 1,
            changedtick: 3,
            line: 18,
            byte_column: 0,
        };
        let mut edge = DragEdge::at((4.0, 172.0), clip, None, 0.0).unwrap();
        assert!(edge.step(&shown, last, 0.015).is_none());
        assert_eq!(edge.step(&shown, last, 0.095).unwrap().line, 19);
        assert!(edge.step(&shown, last, 0.105).is_none());
        // The first extra row is already partly visible. Advance past it.
        shown.offsets.insert(2, -3.25);
        assert_eq!(edge.step(&shown, last, 0.20).unwrap().line, 20);
        shown.offsets.insert(2, -28.0);
        assert!(edge.step(&shown, last, 0.30).is_none());
        let mut reverse = DragEdge::at((4.0, -20.0), clip, Some(edge), 0.31).unwrap();
        assert!(reverse.step(&shown, last, 0.35).is_none());
        // With -28 pixels shown, line 12 is the first partially visible
        // row. Reversing must visit 11 before the top overscan row 10.
        assert_eq!(reverse.step(&shown, last, 0.42).unwrap().line, 11);
        shown.offsets.insert(2, -8.0);
        assert_eq!(reverse.step(&shown, last, 0.53).unwrap().line, 10);
        assert!(DragEdge::at((2.0, 50.0), clip, Some(reverse), 0.44).is_none());
        assert!(DragEdge::at((f32::NAN, -1.0), clip, None, 0.45).is_none());
        Arc::make_mut(&mut shown.frame).windows[0].changedtick += 1;
        assert!(reverse.step(&shown, last, 0.6).is_none());
    }

    #[test]
    #[ignore = "requires GTK display and Vim 9 with the native bridge"]
    fn native_held_drag_extends_after_vim_scrolls_the_view() {
        use std::time::{Duration, Instant};
        fn wait(label: &str, ready: impl Fn() -> bool) {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready() {
                assert!(Instant::now() < deadline, "{label}");
                context.iteration(false);
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        if !jterm_core::child_env::inherited_environment_is_captured() {
            jterm_core::child_env::capture_inherited_environment().unwrap();
        }
        gtk::init().unwrap();
        let session = Vim9Session::start(jterm_core::vim9::Vim9EntryRequest::user_action(
            std::env::temp_dir(),
        ))
        .unwrap();
        let editor = EditorTerminal::start(session.launch()).unwrap();
        let native = NativeBuffer::new(&session, &editor, true, true);
        let surface = &native.surface;
        let window = gtk::Window::builder()
            .default_width(950)
            .default_height(600)
            .child(&native.widget)
            .build();
        window.present();
        editor.grab_focus();
        let frame = || {
            surface
                .imp()
                .presented
                .borrow()
                .as_ref()
                .map(|p| p.frame.clone())
        };
        wait("native frame", || frame().is_some());
        editor.write_test_input(b":enew | set mouse=a scrolloff=2 | call setline(1, repeat(['0123456789'], 150)) | normal! 50Gzz\r");
        wait("centered fixture", || {
            frame().is_some_and(|f| {
                f.cursor.line == 50
                    && f.mode == "n"
                    && f.windows.first().is_some_and(|w| w.native_pointer)
            })
        });
        let initial = frame().unwrap();
        let view = &initial.windows[0];
        let metrics = surface.imp().state.borrow().metrics;
        let rect = metrics.rect(&view.view).unwrap();
        let x = f64::from(rect.x + metrics.cell_width * (4.2 + view.textoff as f32));
        let y = f64::from(rect.y + metrics.line_height * 8.9);
        let before = surface.source_at(x, y).unwrap();
        assert!(surface.enqueue_scroll(
            x,
            y,
            f64::from(metrics.line_height) * 0.25,
            gdk::ScrollUnit::Surface
        ));
        wait("quarter row submitted", || surface.precision_image_at(x, y));
        surface.cancel_scroll(); // Workbench press capture precedes the editor.
        assert!(surface.press_source(&session, x, y));
        wait("press tracks the newly visible row", || {
            frame().is_some_and(|f| {
                f.cursor.line == before.line + 1 && f.cursor.byte_column == before.byte_column
            })
        });
        let below = f64::from(rect.y + rect.height + 3.0 * metrics.line_height);
        surface.source_motion(x, below, true);
        // One motion must survive multiple scroll acknowledgements.
        wait("held drag crosses the old viewport", || {
            frame().is_some_and(|f| {
                f.mode == "v"
                    && f.cursor.line >= view.botline + 3
                    && f.windows.first().is_some_and(|w| w.topline > view.topline)
            })
        });
        assert!(surface.queue_source_pointer(x, below, Vim9PointerPhase::Release));
        wait("release acknowledged", || {
            surface.imp().source_gesture.borrow().is_none()
        });
        assert_eq!(frame().unwrap().mode, "v");
        editor.write_test_input(b"\x1b:qa!\r");
        window.close();
    }

    #[test]
    #[ignore = "requires GTK display; checks completion click and touchpad input"]
    fn native_completion_targets_only_the_submitted_page() {
        use Vim9CompletionAction::{Accept, Next, Previous, Select};
        gtk::init().unwrap();
        let surface = BufferSurface::new();
        let (mut frame, metrics) = navigation_frame();
        frame.mode = "ic".into();
        frame.completion = Some(jterm_core::vim9::Vim9RenderCompletion {
            menu_id: 27,
            first: 8,
            scrollbar: true,
            view: Vim9RenderRect {
                row: 1,
                column: 2,
                rows: 3,
                columns: 6,
            },
            ..Default::default()
        });
        let imp = surface.imp();
        let show = |frame: &Vim9RenderFrame| {
            let frame = Arc::new(frame.clone());
            let mut state = imp.state.borrow_mut();
            state.metrics = metrics;
            state.frame = Some(frame.clone());
            *imp.presented.borrow_mut() = Some(PresentedFrame {
                frame,
                metrics,
                offsets: HashMap::new(),
                precision_windows: Vec::new(),
                cursor: None,
            });
        };
        show(&frame);
        let input = |x, gesture| {
            let mut actions = Vec::new();
            let consumed = surface.completion_event(x, 52.0, gesture, |cmd| {
                let Vim9Command::CompletionInput {
                    menu_id: 27,
                    index: 9,
                    motion,
                } = cmd
                else {
                    panic!("wrong completion target")
                };
                actions.push(motion);
            });
            consumed.then_some(actions)
        };
        use CompletionGesture::{Click, Wheel};
        assert_eq!(input(5.0, Click(1)), None);
        assert_eq!(input(19.0, Click(1)), Some(vec![Select]));
        assert_eq!(input(19.0, Click(2)), Some(vec![Accept]));
        assert_eq!(input(59.0, Click(1)), Some(vec![])); // scrollbar
        assert_eq!(input(59.0, Wheel(0.4)), Some(vec![]));
        assert_eq!(input(59.0, Wheel(0.6)), Some(vec![Next]));
        assert_eq!(input(19.0, Wheel(-1.0)), Some(vec![Previous]));
        let mut different = frame.clone();
        different.completion.as_mut().unwrap().first += 1;
        imp.state.borrow_mut().frame = Some(Arc::new(different));
        assert_eq!(input(19.0, Click(2)), Some(vec![]));
        imp.state.borrow_mut().frame = None;
        assert_eq!(input(19.0, Wheel(1.0)), Some(vec![]));
        frame.popups.push(Vim9RenderPopup {
            zindex: 101,
            view: frame.view.clone(),
            ..Default::default()
        });
        show(&frame);
        assert_eq!(input(19.0, Click(1)), None);
        frame.popups.clear();
        frame.completion.as_mut().unwrap().menu_id = 0;
        show(&frame);
        assert_eq!(input(19.0, Click(1)), None);
    }

    #[test]
    fn keyboard_scroll_preserves_screen_caret_and_requires_real_margin_rows() {
        let (start, metrics) = navigation_frame();
        let mut end = start.clone();
        end.windows[0].topline += 1;
        assert!(Navigation::between(&start, &end, metrics, None, 0.0).is_none());
        end.windows[0]
            .overscan
            .push(jterm_core::vim9::Vim9RenderMarginRow {
                row: -1,
                line: 11,
                ..Default::default()
            });
        let motion = Navigation::between(&start, &end, metrics, None, 0.0).unwrap();
        assert_eq!(motion.sample(0.0), (0.0, 0.0, 20.0, 0.0));
        assert_eq!(motion.sample(0.050), (0.0, 0.0, 2.5, 0.0));
        assert!(!motion.active(0.100));
        end.windows[0].native_pointer = false;
        assert!(Navigation::between(&start, &end, metrics, None, 0.0).is_none());
    }

    #[test]
    #[ignore = "requires GTK display; checks submitted cursor positions and motion policy"]
    fn native_keyboard_motion_reuses_text_and_cancels_on_preedit_or_reduced_motion() {
        gtk::init().unwrap();
        let (start, metrics) = navigation_frame();
        let surface = BufferSurface::new();
        surface.allocate(240, 190, -1, None);
        let mut end = start.clone();
        end.cursor.column += 4;
        let end = Arc::new(end);
        let imp = surface.imp();
        let draw = |frame, time| {
            let mut state = imp.state.borrow_mut();
            state.frame = Some(frame);
            state.time = time;
            state.metrics = metrics;
            state.focused = true;
            drop(state);
            let snapshot = gtk::Snapshot::new();
            imp.snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
            surface.presented_cursor().unwrap().x
        };
        for enabled in [false, true] {
            assert_eq!(draw(Arc::new(start.clone()), 0.0), 9.0);
            imp.keyboard_at.set(Some(0.0));
            assert_eq!(
                surface.update_navigation(Some(&end), metrics, 0.0, enabled),
                enabled
            );
            assert_eq!(draw(end.clone(), 0.030), if enabled { 37.0 } else { 41.0 });
        }
        assert_eq!(imp.scene_builds.get(), 1);
        surface.set_preedit(Some(Preedit {
            text: "中".into(),
            attributes: pango::AttrList::new(),
            cursor: 1,
        }));
        assert!(draw(end, 0.032) > 41.0);
        assert_eq!(surface.projected_cursor().unwrap().x, 41.0);
        assert!(imp.navigation.get().is_none());
    }

    #[test]
    fn overlay_identity_ignores_source_and_cursor_but_tracks_every_paint_key() {
        use jterm_core::vim9::Vim9RenderCompletion;
        let frame = Arc::new(Vim9RenderFrame {
            completion: Some(Vim9RenderCompletion::default()),
            ..Default::default()
        });
        let mut state = PaintState::default();
        let cached = OverlayScene {
            frame: frame.clone(),
            metrics: state.metrics,
            font_generation: state.font_generation,
            ligatures: state.ligatures,
            scale_factor: 1,
            size: (320, 200),
            node: None,
        };
        let mut next = (*frame).clone();
        next.cursor.column += 1;
        next.runs.push(Vim9RenderRun {
            text: "source changed".into(),
            ..Default::default()
        });
        assert!(cached.matches(&state, &Arc::new(next.clone()), 1, (320, 200)));
        next.completion.as_mut().unwrap().view.column += 1;
        assert!(!cached.matches(&state, &Arc::new(next), 1, (320, 200)));
        let mut next = (*frame).clone();
        next.default_style.background = Some(0x123456);
        assert!(!cached.matches(&state, &Arc::new(next), 1, (320, 200)));
        assert!(!cached.matches(&state, &frame, 2, (320, 200)));
        assert!(!cached.matches(&state, &frame, 1, (321, 200)));
        state.font_generation += 1;
        assert!(!cached.matches(&state, &frame, 1, (320, 200)));
        state.font_generation -= 1;
        state.ligatures = !state.ligatures;
        assert!(!cached.matches(&state, &frame, 1, (320, 200)));
        state.ligatures = !state.ligatures;
        state.metrics.origin_x += 1.0;
        assert!(!cached.matches(&state, &frame, 1, (320, 200)));
    }

    #[test]
    #[ignore = "requires GTK display; checks retained popup/completion nodes and font-context invalidation"]
    fn retained_overlays_reuse_blink_frames_then_refresh_theme_contents_and_pango() {
        use jterm_core::vim9::Vim9RenderCompletion;
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        surface.allocate(320, 200, -1, None);
        let mut frame = Vim9RenderFrame {
            completion: Some(Vim9RenderCompletion {
                view: Vim9RenderRect {
                    row: 1,
                    column: 1,
                    rows: 2,
                    columns: 10,
                },
                runs: vec![Vim9RenderRun {
                    row: 1,
                    column: 1,
                    cells: 4,
                    text: "menu".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        {
            let mut state = surface.imp().state.borrow_mut();
            state.metrics = Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 10.0,
                line_height: 20.0,
            };
            state.frame = Some(Arc::new(frame.clone()));
        }
        let draw = || {
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
        };
        draw();
        assert_eq!(surface.imp().overlay_builds.get(), 1);
        for column in 0..20 {
            frame.cursor.column = column;
            surface.imp().state.borrow_mut().frame = Some(Arc::new(frame.clone()));
            draw();
        }
        assert_eq!(
            surface.imp().overlay_builds.get(),
            1,
            "cursor-only frames reuse the entire overlay scene"
        );
        frame.completion.as_mut().unwrap().runs[0].text = "next".into();
        surface.imp().state.borrow_mut().frame = Some(Arc::new(frame.clone()));
        draw();
        assert_eq!(surface.imp().overlay_builds.get(), 2);
        frame.default_style.background = Some(0x214365);
        surface.imp().state.borrow_mut().frame = Some(Arc::new(frame.clone()));
        draw();
        assert_eq!(surface.imp().overlay_builds.get(), 3);
        let context = surface.pango_context();
        context.changed();
        draw();
        assert_eq!(
            surface.imp().overlay_builds.get(),
            4,
            "Pango context generation must retire overlays"
        );
        surface.allocate(300, 200, -1, None);
        draw();
        assert_eq!(
            surface.imp().overlay_builds.get(),
            5,
            "widget clipping changes require a new overlay node"
        );
        frame.completion = None;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(frame));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(
            surface.imp().overlay_scene.borrow().is_none(),
            "closing the last overlay releases its scene"
        );
    }

    #[test]
    fn clipping_limits_decoration_work_without_moving_scrolled_row_baselines() {
        let rect = Vim9PixelRect {
            x: -100000.25,
            y: -7.5,
            width: 200000.0,
            height: 20.0,
        };
        let clip = gtk::graphene::Rect::new(10.25, 0.0, 80.0, 10.0);
        let visible = clip_run_rect(rect, &clip).unwrap();
        assert_eq!((visible.x, visible.width), (10.25, 80.0));
        assert_eq!((visible.y, visible.height), (rect.y, rect.height));
        let phase = 3.25 + visible.x - rect.x;
        let mut points = Vec::new();
        undercurl_path(
            visible.x,
            visible.y + visible.height - 2.0,
            visible.width,
            phase,
            |x, y| points.push((x, y)),
        );
        assert!(
            points.len() <= 42,
            "hidden line width must not grow Cairo paths"
        );
        assert!(points.iter().all(|(x, _)| *x >= 10.25 && *x <= 90.25));
        assert!(clip_run_rect(rect, &gtk::graphene::Rect::new(0.0, 20.0, 10.0, 10.0)).is_none());
        assert!(clip_run_rect(rect, &gtk::graphene::Rect::new(0.0, 0.0, 0.0, 10.0)).is_none());
        assert!(clip_run_rect(rect, &gtk::graphene::Rect::new(0.0, 0.0, 10.0, 0.0)).is_none());
    }

    #[test]
    #[ignore = "requires GTK display; verifies invisible runs never enter Pango cache"]
    fn clipped_ink_skips_shaping_but_retains_italic_overhang() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        let state = PaintState {
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 10.0,
                line_height: 20.0,
            },
            ..Default::default()
        };
        let run = Vim9RenderRun {
            text: "界e\u{301}".into(),
            cells: 3,
            style: Vim9RenderStyle {
                italic: true,
                undercurl: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let rect = Vim9PixelRect {
            x: 0.0,
            y: 0.0,
            width: 30.0,
            height: 20.0,
        };
        let mut layouts = LayoutCache::default();
        let snapshot = gtk::Snapshot::new();
        paint_text_run(
            &surface,
            &snapshot,
            &state,
            &run,
            &Vim9RenderStyle::default(),
            rect,
            16.0,
            0.0,
            &gtk::graphene::Rect::new(40.0, 0.0, 10.0, 20.0),
            &mut layouts,
        );
        assert_eq!(layouts.len(), 0);
        assert!(snapshot.to_node().is_none());
        let snapshot = gtk::Snapshot::new();
        paint_text_run(
            &surface,
            &snapshot,
            &state,
            &run,
            &Vim9RenderStyle::default(),
            rect,
            16.0,
            0.0,
            &gtk::graphene::Rect::new(32.0, 0.0, 10.0, 20.0),
            &mut layouts,
        );
        assert_eq!(
            layouts.len(),
            1,
            "nearby italic ink must still shape its whole Unicode run"
        );
    }

    #[test]
    fn layout_pressure_keeps_visible_margin_and_overlay_shapes_warm() {
        use jterm_core::vim9::{Vim9RenderCompletion, Vim9RenderMarginRow, Vim9RenderWindow};
        let run = |text: &str| Vim9RenderRun {
            text: text.into(),
            ..Default::default()
        };
        let frame = Vim9RenderFrame {
            runs: vec![run("visible")],
            windows: vec![Vim9RenderWindow {
                overscan: vec![Vim9RenderMarginRow {
                    runs: vec![run("margin")],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            completion: Some(Vim9RenderCompletion {
                runs: vec![run("completion")],
                ..Default::default()
            }),
            popups: vec![Vim9RenderPopup {
                runs: vec![run("popup")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut layouts = StyledCache::default();
        for index in 0..4096 {
            layouts.get_or_insert_with(&format!("cold-{index}"), false, false, || index);
        }
        for text in ["visible", "margin", "completion", "popup"] {
            layouts.get_or_insert_with(text, false, false, || usize::MAX);
        }
        trim_layout_cache(&frame, &mut layouts);
        assert_eq!(layouts.len(), 4);
        assert!(layouts
            .buckets
            .iter()
            .flat_map(|bucket| bucket.values())
            .all(|value| *value == usize::MAX));
        // A stale font variant must not count as the visible regular shape.
        for index in 0..4096 {
            layouts.get_or_insert_with(&format!("cold-{index}"), true, false, || index);
        }
        layouts.get_or_insert_with("visible", true, false, || 0);
        trim_layout_cache(&frame, &mut layouts);
        assert_eq!(layouts.len(), 4);
        assert!(layouts.get("visible", true, false).is_none());
        assert_eq!(layouts.get("visible", false, false), Some(&usize::MAX));
    }

    #[test]
    #[ignore = "requires GTK display; verifies clipped native cursor pixels"]
    fn native_cursor_shape_does_not_move_into_clipped_row() {
        use jterm_core::vim9::{Vim9CursorAppearance, Vim9CursorShape};
        gtk::init().unwrap();
        let surface = BufferSurface::new();
        let state = PaintState {
            focused: true,
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 20.0,
            },
            ..Default::default()
        };
        let frame = Vim9RenderFrame {
            default_style: Vim9RenderStyle {
                foreground: Some(0xffffff),
                background: Some(0),
                ..Default::default()
            },
            cursor: Vim9RenderCursor {
                visible: true,
                width: 1,
                appearance: Some(Vim9CursorAppearance {
                    shape: Vim9CursorShape::Horizontal,
                    percentage: 20,
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let render = |height: f32| {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(&rgb(0), &gtk::graphene::Rect::new(0.0, 0.0, 8.0, 20.0));
            paint_native_cursor(
                &surface,
                &snapshot,
                &state,
                &frame,
                &gtk::graphene::Rect::new(0.0, 0.0, 8.0, height),
                &LayoutCache::default(),
            );
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 8, 20).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let pixels = image.data().unwrap().to_vec();
            pixels
        };
        let full = render(20.0);
        assert!(full
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[..3] != [0, 0, 0]));
        let cropped = render(10.0);
        assert!(
            cropped
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[..3] == [0, 0, 0]),
            "clipping the bottom half must hide, not reposition, the underline"
        );
    }

    #[test]
    #[ignore = "requires GTK display; verifies background-only runs and paint layer order"]
    fn native_background_layers_keep_ink_and_peer_split_clip() {
        use jterm_core::vim9::Vim9RenderWindow;
        gtk::init().unwrap();
        let surface = BufferSurface::new();
        let state = PaintState {
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 10.0,
            },
            ..Default::default()
        };
        for marker in ["→", "·"] {
            let run = Vim9RenderRun {
                text: marker.into(),
                cells: 1,
                line: 1,
                byte_start: 0,
                byte_end: 1,
                style: Vim9RenderStyle {
                    underline: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let marker_snapshot = gtk::Snapshot::new();
            let mut cache = LayoutCache::default();
            paint_text_run(
                &surface,
                &marker_snapshot,
                &state,
                &run,
                &Vim9RenderStyle::default(),
                Vim9PixelRect {
                    x: 0.0,
                    y: 0.0,
                    width: state.metrics.cell_width,
                    height: state.metrics.line_height,
                },
                row_baseline(&surface, &state),
                0.0,
                &gtk::graphene::Rect::new(0.0, 0.0, 8.0, 10.0),
                &mut cache,
            );
            assert!(cache.get(marker, false, false).unwrap().width > 0.0);
            assert!(
                marker_snapshot.to_node().unwrap().bounds().width()
                    <= state.metrics.cell_width + 0.5,
                "listchars marker must retain one-cell advance"
            );
        }
        let left = Vim9RenderRect {
            row: 0,
            column: 0,
            rows: 1,
            columns: 2,
        };
        let right = Vim9RenderRect {
            column: 3,
            ..left.clone()
        };
        let frame = Vim9RenderFrame {
            supported: true,
            view: left.clone(),
            default_style: Vim9RenderStyle {
                foreground: Some(0xffffff),
                background: Some(0),
                ..Default::default()
            },
            windows: vec![
                Vim9RenderWindow {
                    window: 10,
                    view: left,
                    ..Default::default()
                },
                Vim9RenderWindow {
                    window: 20,
                    view: right,
                    ..Default::default()
                },
            ],
            runs: vec![
                // The later empty background must not erase earlier ink.
                Vim9RenderRun {
                    window: 10,
                    cells: 2,
                    text: "  ".into(),
                    line: 1,
                    style: Vim9RenderStyle {
                        underline: true,
                        special: Some(0xff0000),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 10,
                    cells: 2,
                    line: 0,
                    style: Vim9RenderStyle {
                        background: Some(0x0000ff),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 20,
                    column: 3,
                    cells: 2,
                    line: 0,
                    style: Vim9RenderStyle {
                        background: Some(0x00ff00),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        for pixel_path in [false, true] {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(&rgb(0), &gtk::graphene::Rect::new(0.0, 0.0, 40.0, 10.0));
            let mut layouts = LayoutCache::default();
            if pixel_path {
                paint_pixel_scene(&surface, &snapshot, &state, &frame, &mut layouts);
            } else {
                snapshot
                    .append_node(build_text_scene(&surface, &state, &frame, &mut layouts).unwrap());
            }
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 40, 10).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            let pixel = |x: usize, y: usize| {
                let i = y * stride + x * 4;
                u32::from_ne_bytes(bytes[i..i + 4].try_into().unwrap()) & 0xffffff
            };
            assert_eq!(pixel(4, 3), 0x0000ff);
            assert_eq!(pixel(4, 8), 0xff0000);
            assert_eq!(pixel(18, 3), 0x000000);
            assert_eq!(pixel(28, 3), 0x00ff00);
        }
    }

    #[test]
    fn same_cell_cursor_confirmation_restarts_original_vim_blink_wait() {
        use jterm_core::vim9::Vim9CursorAppearance;
        let frame = Vim9RenderFrame {
            cursor: Vim9RenderCursor {
                visible: true,
                appearance: Some(Vim9CursorAppearance {
                    blinkwait: 100,
                    blinkon: 100,
                    blinkoff: 1000,
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let start = std::time::Instant::now();
        let mut state = PaintState::default();
        assert!(state.cursor_blink.sample(&frame, true, start).0);
        state.cursor_on = state
            .cursor_blink
            .sample(&frame, true, start + std::time::Duration::from_millis(101))
            .0;
        assert!(!state.cursor_on);
        state.restart_cursor_blink();
        assert!(
            state.cursor_on,
            "a same-cell click immediately reveals the caret"
        );
        assert!(
            state
                .cursor_blink
                .sample(&frame, true, start + std::time::Duration::from_millis(102))
                .0
        );
        assert!(
            state
                .cursor_blink
                .sample(&frame, true, start + std::time::Duration::from_millis(201))
                .0
        );
        assert!(
            !state
                .cursor_blink
                .sample(&frame, true, start + std::time::Duration::from_millis(203))
                .0,
            "confirmation restarts rather than disables Vim's blink timing"
        );
    }

    #[test]
    #[ignore = "requires GTK display; verifies native body focus and same-cell cursor confirmation"]
    fn native_body_press_focuses_editor_and_reveals_hidden_cursor() {
        if !jterm_core::child_env::inherited_environment_is_captured() {
            jterm_core::child_env::capture_inherited_environment().unwrap();
        }
        gtk::init().unwrap();
        let session = Vim9Session::start(jterm_core::vim9::Vim9EntryRequest::user_action(
            std::env::temp_dir(),
        ))
        .unwrap();
        let terminal = EditorTerminal::start(&jterm_core::vim9::Vim9Launch {
            program: "/bin/cat".into(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: session.root().to_path_buf(),
        })
        .unwrap();
        let native = NativeBuffer::new(&session, &terminal, true, true);
        let field = gtk::Entry::new();
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
        layout.append(&native.widget);
        layout.append(&field);
        let window = gtk::Window::new();
        window.set_default_size(320, 160);
        window.set_child(Some(&layout));
        window.present();
        while glib::MainContext::default().pending() {
            glib::MainContext::default().iteration(false);
        }
        field.grab_focus();
        assert!(!terminal.is_focus());
        {
            let mut state = native.surface.imp().state.borrow_mut();
            state.frame = Some(Arc::new(Vim9RenderFrame {
                supported: true,
                view: Vim9RenderRect {
                    rows: 2,
                    columns: 10,
                    ..Default::default()
                },
                ..Default::default()
            }));
            state.metrics = Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 20.0,
            };
        }
        let snapshot = gtk::Snapshot::new();
        native.surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        let controllers = native.widget.observe_controllers();
        let click = (0..controllers.n_items())
            .find_map(|index| {
                controllers
                    .item(index)?
                    .downcast::<gtk::GestureClick>()
                    .ok()
                    .filter(|controller| controller.name().as_deref() == Some("vim9-buffer-click"))
            })
            .unwrap();
        for _ in 0..2 {
            native.surface.imp().state.borrow_mut().cursor_on = false;
            click.emit_by_name::<()>("pressed", &[&1_i32, &4.0_f64, &4.0_f64]);
            assert!(terminal.is_focus());
            assert!(native.surface.imp().state.borrow().cursor_on);
        }
        window.close();
    }

    #[test]
    fn render_only_policy_preserves_legacy_and_supported_native_inputs() {
        let mut window = Vim9RenderWindow::default();
        assert!(!render_only_window(&window));
        window.line_count = 1;
        assert!(
            !render_only_window(&window),
            "metadata must be complete before routing changes"
        );
        window.line_lengths = vec![0];
        assert!(
            render_only_window(&window),
            "an empty modern buffer still has an explicit line"
        );
        window.native_pointer = true;
        assert!(
            !render_only_window(&window),
            "Visual pointer ownership keeps its frozen pixel image"
        );
        window.native_pointer = false;
        window.native_scroll = true;
        assert!(
            !render_only_window(&window),
            "Insert/custom-mouse windows keep native scrolling"
        );
        window.native_scroll = false;
        window.line_count = 0;
        assert!(
            !render_only_window(&window),
            "old metadata does not opt into render-only input"
        );
    }

    #[test]
    fn render_only_transition_discards_queued_legacy_scroll_without_touching_peers() {
        let render_only = Vim9RenderWindow {
            window: 10,
            line_count: 1,
            line_lengths: vec![0],
            ..Default::default()
        };
        let native = Vim9RenderWindow {
            window: 20,
            native_scroll: true,
            ..render_only.clone()
        };
        let legacy = Vim9RenderWindow {
            window: 30,
            ..Default::default()
        };
        let frame = Vim9RenderFrame {
            windows: vec![render_only.clone(), native, legacy],
            ..Default::default()
        };
        let mut input = ScrollInput::default();
        for window in [10, 20, 30] {
            input.pending.insert(window, 3);
            input.requested.insert(window, 1.0);
            assert_eq!(input.fractions.add(window, 0.6), 0);
        }
        input.retire_render_only(&frame);
        assert!(!input.pending.contains_key(&10));
        assert!(!input.requested.contains_key(&10));
        assert_eq!(input.fractions.add(10, 0.6), 0);
        assert!(
            !legacy_scroll_target(&frame, 10),
            "the final command-send gate also refuses this window"
        );
        for window in [20, 30] {
            assert_eq!(input.pending.get(&window), Some(&3));
            assert_eq!(input.requested.get(&window), Some(&1.0));
            assert_eq!(input.fractions.add(window, 0.6), 1);
            assert!(legacy_scroll_target(&frame, window));
        }
        let mut previous_window = render_only.clone();
        previous_window.native_pointer = true;
        assert!(
            !same_scroll_window(&frame, &frame, &previous_window, &render_only),
            "render-only windows never inherit a legacy animation"
        );
    }

    #[test]
    fn window_normal_changes_retire_only_the_affected_scroll_history() {
        let previous = Vim9RenderFrame {
            window: 10,
            windows: vec![
                Vim9RenderWindow {
                    window: 10,
                    view: Vim9RenderRect {
                        rows: 2,
                        columns: 4,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderWindow {
                    window: 20,
                    view: Vim9RenderRect {
                        column: 5,
                        rows: 2,
                        columns: 4,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            runs: vec![
                Vim9RenderRun {
                    window: 10,
                    cells: 4,
                    style: Vim9RenderStyle {
                        background: Some(0x102030),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 20,
                    column: 5,
                    cells: 4,
                    style: Vim9RenderStyle {
                        background: Some(0xffeedd),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut next = previous.clone();
        // A normal acknowledgement may retain history across a topline move.
        next.windows[0].topline += 1;
        assert!(same_scroll_window(
            &previous,
            &next,
            &previous.windows[0],
            &next.windows[0]
        ));
        // A stationary peer's palette change still retires that peer's motion;
        // the comparison must happen before the equal-topline early return.
        next.runs[1].style.background = Some(0x334455);
        assert_eq!(window_normal_style(&next, 10).background, Some(0x102030));
        assert_eq!(window_normal_style(&next, 20).background, Some(0x334455));
        assert!(same_scroll_window(
            &previous,
            &next,
            &previous.windows[0],
            &next.windows[0]
        ));
        assert!(!same_scroll_window(
            &previous,
            &next,
            &previous.windows[1],
            &next.windows[1]
        ));
        next = previous.clone();
        next.runs[0].style.foreground = Some(0xffffff);
        assert!(!same_scroll_window(
            &previous,
            &next,
            &previous.windows[0],
            &next.windows[0]
        ));
        next = previous.clone();
        next.runs[0].style.bold = true;
        assert!(!same_scroll_window(
            &previous,
            &next,
            &previous.windows[0],
            &next.windows[0]
        ));
        assert!(same_scroll_window(
            &previous,
            &next,
            &previous.windows[1],
            &next.windows[1]
        ));
    }

    #[test]
    fn cursor_palette_resolves_blank_eol_and_glyph_styles_per_window() {
        use jterm_core::vim9::{Vim9CursorAppearance, Vim9RenderWindow};
        let light = Vim9RenderStyle {
            foreground: Some(0x102030),
            background: Some(0xffeedd),
            ..Default::default()
        };
        let dark = Vim9RenderStyle {
            foreground: Some(0xddeeff),
            background: Some(0x203040),
            ..Default::default()
        };
        let token = Vim9RenderStyle {
            foreground: Some(0xaa3300),
            ..light.clone()
        };
        let mut frame = Vim9RenderFrame {
            window: 10,
            default_style: Vim9RenderStyle {
                foreground: Some(0xffffff),
                background: Some(0),
                ..Default::default()
            },
            cursor: Vim9RenderCursor {
                row: 0,
                column: 3,
                visible: true,
                width: 1,
                ..Default::default()
            },
            windows: vec![
                Vim9RenderWindow {
                    window: 10,
                    view: Vim9RenderRect {
                        rows: 1,
                        columns: 4,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderWindow {
                    window: 20,
                    view: Vim9RenderRect {
                        column: 5,
                        rows: 1,
                        columns: 4,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            runs: vec![
                Vim9RenderRun {
                    window: 10,
                    cells: 4,
                    line: 0,
                    style: light.clone(),
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 10,
                    cells: 1,
                    line: 1,
                    text: "a".into(),
                    style: token.clone(),
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 20,
                    column: 5,
                    cells: 4,
                    line: 0,
                    style: dark.clone(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(window_normal_style(&frame, frame.window), &light);
        assert_eq!(
            cursor_under_style(&frame),
            &light,
            "blank/EOL must use its own full-row backdrop"
        );
        assert_eq!(
            Vim9CursorAppearance::default()
                .colors(cursor_under_style(&frame), &frame.default_style),
            (0xffeedd, 0x102030)
        );
        frame.cursor.column = 0;
        assert_eq!(
            window_normal_style(&frame, frame.window),
            &light,
            "IME Normal is independent of syntax"
        );
        assert_eq!(
            cursor_under_style(&frame),
            &token,
            "resolved glyph style wins over backdrop"
        );
        frame.window = 20;
        frame.cursor.column = 7;
        assert_eq!(cursor_under_style(&frame), &dark);
        assert_eq!(window_normal_style(&frame, frame.window), &dark);
        frame.cursor.row = 99;
        assert_eq!(
            window_normal_style(&frame, frame.window),
            &dark,
            "offscreen caret keeps its window Normal"
        );
        frame.cursor.row = 0;
        // A peer's source cannot supply the active palette, even if queried
        // during an inconsistent incoming frame before its geometry retires.
        frame.cursor.column = 0;
        assert_eq!(cursor_under_style(&frame), &frame.default_style);
        let mut legacy_palette = frame.clone();
        legacy_palette.window = 10;
        legacy_palette.runs.retain(|run| !run.text.is_empty());
        assert_eq!(
            window_normal_style(&legacy_palette, legacy_palette.window),
            &legacy_palette.default_style,
            "older producers preserve their global Normal overlay palette"
        );
        assert_eq!(cursor_under_style(&legacy_palette), &token);
        frame.windows.clear();
        assert_eq!(
            cursor_under_style(&frame),
            &token,
            "legacy single-view frames retain their palette"
        );
    }

    #[test]
    #[ignore = "requires GTK display and Pango"]
    fn native_preedit_follows_hanzi_inside_a_narrow_split() {
        gtk::init().unwrap();
        let surface = BufferSurface::new();
        let (mut frame, mut metrics) = navigation_frame();
        metrics.origin_x = 13.25;
        metrics.cell_width = 7.375;
        frame.mode = "i".into();
        let clip = metrics.rect(&frame.view).unwrap();
        {
            let mut state = surface.imp().state.borrow_mut();
            state.metrics = metrics;
            state.focused = true;
            state.frame = Some(Arc::new(frame));
        }
        surface.allocate(240, 190, -1, None);
        surface.imp().render_scale.set(1.5);
        let paint = |text: &str, cursor| {
            surface.set_preedit(Some(Preedit {
                text: text.into(),
                attributes: pango::AttrList::new(),
                cursor,
            }));
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
            surface.presented_cursor().unwrap()
        };
        let start = paint("中文ni", 0);
        let after_hanzi = paint("中文ni", 2);
        let end = paint("中文ni", 4);
        assert_eq!(start.x, metrics.origin_x + metrics.cell_width);
        assert!(start.x < after_hanzi.x && after_hanzi.x < end.x);
        assert_eq!(end.width, 1.0 / 1.5);
        surface.imp().render_scale.set(2.0);
        assert_eq!(paint("中文ni", 4), Vim9PixelRect { width: 0.5, ..end });
        let long = "中文shurufa".repeat(12);
        let right = paint(&long, long.chars().count() as i32);
        assert!((right.x + right.width - (clip.x + clip.width)).abs() < 0.001);
        assert_eq!(paint(&long, 0).x, clip.x);
        assert_eq!(surface.scene_build_count(), 1);
        surface.set_preedit(None);
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert_eq!(surface.presented_cursor(), surface.projected_cursor());
    }

    #[test]
    #[ignore = "requires GTK display; verifies per-window IME composition background"]
    fn native_preedit_uses_blank_window_backdrop() {
        gtk::init().unwrap();
        let surface = BufferSurface::new();
        let frame = Vim9RenderFrame {
            window: 10,
            view: Vim9RenderRect {
                rows: 1,
                columns: 4,
                ..Default::default()
            },
            default_style: Vim9RenderStyle {
                foreground: Some(0xffffff),
                background: Some(0),
                ..Default::default()
            },
            cursor: Vim9RenderCursor {
                column: 1,
                width: 1,
                visible: true,
                ..Default::default()
            },
            runs: vec![Vim9RenderRun {
                window: 10,
                cells: 4,
                line: 0,
                style: Vim9RenderStyle {
                    foreground: Some(0x102030),
                    background: Some(0xffeedd),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let state = PaintState {
            frame: Some(Arc::new(frame)),
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 20.0,
            },
            ..Default::default()
        };
        let preedit = Preedit {
            text: " ".into(),
            attributes: pango::AttrList::new(),
            cursor: 0,
        };
        let snapshot = gtk::Snapshot::new();
        snapshot.append_color(&rgb(0), &gtk::graphene::Rect::new(0.0, 0.0, 40.0, 20.0));
        let _ = paint_preedit(
            &surface,
            &snapshot,
            &state,
            &preedit,
            &gtk::graphene::Rect::new(8.0, 0.0, 8.0, 20.0),
            &gtk::graphene::Rect::new(0.0, 0.0, 40.0, 20.0),
        );
        let mut image =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 40, 20).unwrap();
        let cr = gtk::cairo::Context::new(&image).unwrap();
        snapshot.to_node().unwrap().draw(&cr);
        drop(cr);
        let stride = image.stride() as usize;
        let bytes = image.data().unwrap().to_vec();
        let i = 2 * stride + 9 * 4;
        assert_eq!(
            u32::from_ne_bytes(bytes[i..i + 4].try_into().unwrap()) & 0xffffff,
            0xffeedd
        );
    }

    #[test]
    fn undercurl_is_continuous_across_run_splits_at_fractional_origins_and_font_sizes() {
        fn points(x: f32, y: f32, width: f32, phase: f32) -> Vec<(f32, f32)> {
            let mut points = Vec::new();
            undercurl_path(x, y, width, phase, |x, y| points.push((x, y)));
            points
        }
        fn sample(points: &[(f32, f32)], x: f32) -> f32 {
            let edge = points
                .windows(2)
                .find(|edge| x >= edge[0].0 && x <= edge[1].0)
                .unwrap();
            let t = (x - edge[0].0) / (edge[1].0 - edge[0].0);
            edge[0].1 + t * (edge[1].1 - edge[0].1)
        }
        for cell_width in [6.75, 8.0, 10.5] {
            for origin in [-3.5, 0.0, 123.375] {
                let phase = cell_width * 1.25;
                let widths = [cell_width * 0.25, cell_width * 1.75, cell_width * 0.5];
                let width = widths.iter().sum();
                let whole = points(origin, 30.25, width, phase);
                let mut offset = 0.0;
                let mut previous = None;
                for width in widths {
                    let part = points(origin + offset, 30.25, width, phase + offset);
                    if let Some(previous) = previous {
                        assert_eq!(part[0], previous, "run boundary changed curl phase");
                    }
                    previous = part.last().copied();
                    for step in 0..=32 {
                        let x = origin + offset + width * step as f32 / 32.0;
                        assert!((sample(&whole, x) - sample(&part, x)).abs() < 0.0001);
                    }
                    offset += width;
                }
                let translated = points(origin + 17.5, 23.0, width, phase);
                assert_eq!(whole.len(), translated.len());
                for (a, b) in whole.iter().zip(translated) {
                    assert_eq!((a.0 + 17.5, a.1 - 7.25), b);
                }
            }
        }
    }

    #[test]
    fn undercurl_phase_follows_own_window_not_widget_or_peer_split_origin() {
        use jterm_core::vim9::Vim9RenderWindow;
        let metrics = Metrics {
            origin_x: 91.25,
            origin_y: 17.5,
            cell_width: 7.5,
            line_height: 20.0,
        };
        let mut frame = Vim9RenderFrame {
            windows: vec![
                Vim9RenderWindow {
                    window: 10,
                    view: Vim9RenderRect {
                        column: 2,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Vim9RenderWindow {
                    window: 20,
                    view: Vim9RenderRect {
                        column: 42,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let left = Vim9RenderRun {
            window: 10,
            column: 5,
            ..Default::default()
        };
        let mut right = Vim9RenderRun {
            window: 20,
            column: 45,
            ..Default::default()
        };
        assert_eq!(decoration_phase_x(&frame, &left, metrics), 22.5);
        assert_eq!(decoration_phase_x(&frame, &right, metrics), 22.5);
        frame.windows[1].view.column += 3;
        right.column += 3;
        assert_eq!(decoration_phase_x(&frame, &right, metrics), 22.5);
        assert_eq!(
            decoration_phase_x(
                &frame,
                &left,
                Metrics {
                    origin_x: 0.0,
                    ..metrics
                }
            ),
            22.5
        );
    }

    #[test]
    fn background_only_run_changes_invalidate_retained_scene() {
        let frame = Vim9RenderFrame {
            view: Vim9RenderRect {
                rows: 1,
                columns: 8,
                ..Default::default()
            },
            runs: vec![Vim9RenderRun {
                cells: 1,
                line: 0,
                text: String::new(),
                style: Vim9RenderStyle {
                    background: Some(0x102030),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut next = frame.clone();
        next.cursor.column = 1;
        assert!(same_text_content(&frame, &next));
        next.runs[0].style.background = Some(0x203040);
        assert!(!same_text_content(&frame, &next));
        next = frame.clone();
        next.runs[0].column += 1;
        assert!(!same_text_content(&frame, &next));
        let mut layers = frame.clone();
        layers.runs.push(Vim9RenderRun {
            style: Vim9RenderStyle {
                background: Some(0x304050),
                ..Default::default()
            },
            ..layers.runs[0].clone()
        });
        let mut swapped = layers.clone();
        swapped.runs.reverse();
        assert!(!same_text_content(&layers, &swapped));
    }

    #[test]
    fn styled_layout_cache_reuses_hits_and_keeps_font_variants_separate() {
        let mut cache = StyledCache::default();
        let builds = Cell::new(0);
        for bold in [false, true] {
            for italic in [false, true] {
                let expected = builds.get() + 1;
                for _ in 0..240 {
                    assert_eq!(
                        *cache.get_or_insert_with("中文 -> ligature", bold, italic, || {
                            builds.set(builds.get() + 1);
                            builds.get()
                        }),
                        expected
                    );
                }
            }
        }
        assert_eq!(builds.get(), 4);
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.get("中文 -> ligature", true, true), Some(&4));
        assert_eq!(cache.get("different source", true, true), None);
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert!(cache.get("中文 -> ligature", true, true).is_none());
    }

    #[test]
    fn fractional_cursor_paint_uses_full_row_before_viewport_clip() {
        use jterm_core::vim9::{Vim9CursorAppearance, Vim9CursorShape};
        let metrics = Metrics {
            origin_x: 2.0,
            origin_y: 10.0,
            cell_width: 8.0,
            line_height: 20.0,
        };
        let cursor = Vim9RenderCursor {
            visible: true,
            row: 0,
            column: 2,
            width: 1,
            ..Default::default()
        };
        let full = cursor_paint_cell(metrics, &cursor, -6.25).unwrap();
        assert_eq!(full.y, 3.75);
        assert_eq!(full.height, 20.0);
        let bar = Vim9CursorAppearance {
            shape: Vim9CursorShape::Horizontal,
            percentage: 20,
            ..Default::default()
        };
        let painted = bar.paint_rect(full, metrics.cell_width, 1.0);
        assert_eq!(painted.y, 19.75);
        assert_eq!(painted.height, 4.0);
        // Cropping belongs to the viewport, not to the shape input. A row
        // cut by the bottom edge must not move its underline into view.
        let bottom = cursor_paint_cell(metrics, &cursor, 6.25).unwrap();
        assert_eq!(bar.paint_rect(bottom, metrics.cell_width, 1.0).y, 32.25);
        assert!(cursor_paint_cell(metrics, &cursor, f32::NAN).is_none());
    }

    #[test]
    fn scroll_zoom_preserves_device_distance_and_modifier_ownership() {
        assert_eq!(scroll_zoom_step(1.0, gdk::ScrollUnit::Wheel), Some(-1.0));
        assert_eq!(
            scroll_zoom_step(0.125, gdk::ScrollUnit::Wheel),
            Some(-0.125)
        );
        assert_eq!(
            scroll_zoom_step(10.0, gdk::ScrollUnit::Surface),
            Some(-0.25)
        );
        assert_eq!(scroll_zoom_step(-40.0, gdk::ScrollUnit::Surface), Some(1.0));
        for invalid in [0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(scroll_zoom_step(invalid, gdk::ScrollUnit::Surface), None);
        }
        let control = gdk::ModifierType::CONTROL_MASK;
        assert!(owns_scroll_zoom(control, false));
        assert!(owns_scroll_zoom(
            control | gdk::ModifierType::SHIFT_MASK,
            false
        ));
        assert!(!owns_scroll_zoom(control, true));
        assert!(!owns_scroll_zoom(gdk::ModifierType::empty(), false));
        for modifier in [gdk::ModifierType::ALT_MASK, gdk::ModifierType::SUPER_MASK] {
            assert!(!owns_scroll_zoom(control | modifier, false));
        }
    }

    #[test]
    #[ignore = "requires GTK display; verifies actual active-split edge pixels"]
    fn native_active_split_outline_stays_inside_its_viewport() {
        gtk::init().expect("GTK display required");
        use jterm_core::vim9::Vim9RenderWindow;
        let surface = BufferSurface::new();
        let mut state = PaintState {
            focused: true,
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 10.0,
            },
            ..Default::default()
        };
        let mut frame = Vim9RenderFrame {
            window: 10,
            default_style: Vim9RenderStyle {
                foreground: Some(0xa0c0f0),
                background: Some(0x102030),
                ..Default::default()
            },
            windows: vec![
                Vim9RenderWindow {
                    window: 10,
                    view: Vim9RenderRect {
                        row: 1,
                        column: 1,
                        rows: 3,
                        columns: 3,
                    },
                    ..Default::default()
                },
                Vim9RenderWindow {
                    window: 20,
                    view: Vim9RenderRect {
                        row: 1,
                        column: 5,
                        rows: 3,
                        columns: 3,
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let render = |frame: &Vim9RenderFrame, state: &PaintState| {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(
                &rgb(0x102030),
                &gtk::graphene::Rect::new(0.0, 0.0, 80.0, 50.0),
            );
            paint_active_split(&surface, &snapshot, state, frame);
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 80, 50).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            let index = y * image.0 + x * 4;
            u32::from_ne_bytes(image.1[index..index + 4].try_into().unwrap()) & 0xffffff
        };
        let focused = render(&frame, &state);
        assert_ne!(pixel(&focused, 8, 10), 0x102030);
        for (x, y) in [(8, 9), (7, 10), (9, 11), (32, 20), (40, 10), (8, 40)] {
            assert_eq!(
                pixel(&focused, x, y),
                0x102030,
                "edge crossed the viewport at {x},{y}"
            );
        }
        state.focused = false;
        let unfocused = render(&frame, &state);
        assert!(pixel(&unfocused, 8, 10) < pixel(&focused, 8, 10));
        frame.window = 20;
        let switched = render(&frame, &state);
        assert_eq!(pixel(&switched, 8, 10), 0x102030);
        assert_ne!(pixel(&switched, 40, 10), 0x102030);
        frame.windows.remove(0);
        let single = render(&frame, &state);
        assert_eq!(pixel(&single, 40, 10), 0x102030);
    }

    #[test]
    fn retained_text_scene_ignores_cursor_but_invalidates_real_paint_changes() {
        let frame = Vim9RenderFrame {
            view: Vim9RenderRect {
                row: 0,
                column: 0,
                rows: 4,
                columns: 20,
            },
            runs: vec![jterm_core::vim9::Vim9RenderRun {
                row: 0,
                column: 0,
                text: "text".into(),
                cells: 4,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut moved = frame.clone();
        moved.revision += 1;
        moved.cursor.column = 2;
        moved.mode = "i".into();
        assert!(same_text_content(&frame, &moved));
        moved.completion = Some(jterm_core::vim9::Vim9RenderCompletion::default());
        assert!(
            same_text_content(&frame, &moved),
            "completion is a transient overlay"
        );
        moved.popups.push(Vim9RenderPopup::default());
        assert!(
            same_text_content(&frame, &moved),
            "popup changes must not rebuild the underlying buffer scene"
        );
        moved.runs[0].style.foreground = Some(0x123456);
        assert!(!same_text_content(&frame, &moved));
        moved = frame.clone();
        moved.view.column += 1;
        assert!(!same_text_content(&frame, &moved));
        moved = frame.clone();
        moved.default_style.background = Some(0x102030);
        assert!(!same_text_content(&frame, &moved));
    }

    #[test]
    fn retained_text_scene_accepts_equivalent_full_frame_and_row_delta_order() {
        use jterm_core::vim9::{Vim9RenderRun, Vim9RenderWindow};
        let mut frame = Vim9RenderFrame::default();
        for column in [0, 21] {
            frame.windows.push(Vim9RenderWindow {
                view: Vim9RenderRect {
                    row: 0,
                    column,
                    rows: 2,
                    columns: 20,
                },
                ..Default::default()
            });
            for row in 0..2 {
                frame.runs.push(Vim9RenderRun {
                    row,
                    column,
                    text: format!("{row}, {column}"),
                    cells: 5,
                    ..Default::default()
                });
            }
        }
        let mut delta = frame.clone();
        delta.runs.sort_by_key(|run| run.row);
        assert_ne!(frame.runs, delta.runs);
        assert!(same_text_content(&frame, &delta));
        delta.runs[0].style.background = Some(0x123456);
        assert!(!same_text_content(&frame, &delta));
    }

    #[test]
    fn background_elision_preserves_overlapping_layers_and_row_isolation() {
        let normal = 0x102030;
        let mut backgrounds = BackgroundRows::new(normal);
        let mut full = [[normal; 12]; 4];
        let mut reduced = full;
        let mut state = 41_u32;
        // Normal text, overlapping guides/selection, and a subsequent Normal
        // layer exercise restoration as well as the no-fill common case.
        for i in 0..300 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let row = (state as usize >> 8) % 4;
            let start = (state as usize >> 16) % 10;
            let end = (start + 1 + i % 4).min(12);
            let color = if i % 7 < 5 { normal } else { state & 0xffffff };
            full[row][start..end].fill(color);
            if backgrounds.needs_fill(row, color) {
                reduced[row][start..end].fill(color);
            }
            assert_eq!(full, reduced, "paint order changed at run {i}");
        }
        let mut backgrounds = BackgroundRows::new(normal);
        assert!(!backgrounds.needs_fill(0, normal));
        assert!(backgrounds.needs_fill(0, 0xabcdef));
        assert!(backgrounds.needs_fill(0, normal));
        assert!(!backgrounds.needs_fill(1, normal));
    }

    #[test]
    fn background_elision_removes_plain_syntax_fills_without_allocating() {
        let mut backgrounds = BackgroundRows::new(0x102030);
        let fills = (0..10000)
            .filter(|index| backgrounds.needs_fill(index / 100, 0x102030))
            .count();
        assert_eq!(fills, 0);
        assert_eq!(backgrounds.changed.capacity(), 0);
    }

    #[test]
    #[ignore = "requires GTK display; checks blank-run shaping and decoration pixels"]
    fn space_only_runs_skip_layouts_but_keep_decoration_pixels() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        let state = PaintState::default();
        let rect = Vim9PixelRect {
            x: 0.0,
            y: 0.0,
            width: 80.0,
            height: 24.0,
        };
        for text in ["        ", "   x   ", "·", "\u{a0}", "界", "e\u{301}"] {
            for decoration in 0..4 {
                let run = Vim9RenderRun {
                    text: text.into(),
                    cells: 8,
                    style: Vim9RenderStyle {
                        foreground: Some(0xffffff),
                        special: Some(0x00ff00),
                        underline: decoration == 1,
                        undercurl: decoration == 2,
                        strikethrough: decoration == 3,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let snapshot = gtk::Snapshot::new();
                snapshot.append_color(&rgb(0x102030), &graphene_rect(rect));
                let mut layouts = LayoutCache::default();
                paint_text_run(
                    &surface,
                    &snapshot,
                    &state,
                    &run,
                    &Vim9RenderStyle::default(),
                    rect,
                    16.0,
                    0.0,
                    &graphene_rect(rect),
                    &mut layouts,
                );
                assert_eq!(
                    layouts.len(),
                    usize::from(text != "        "),
                    "unexpected shaping for {text:?}"
                );
                let mut image =
                    gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 80, 24).unwrap();
                let cr = gtk::cairo::Context::new(&image).unwrap();
                snapshot.to_node().unwrap().draw(&cr);
                drop(cr);
                let pixels = image.data().unwrap();
                let (pixels, _) = pixels.as_chunks::<4>();
                let special = pixels
                    .iter()
                    .filter(|pixel| {
                        let rgb = u32::from_ne_bytes(**pixel);
                        let green = (rgb >> 8) & 255;
                        // Cairo antialiases the diagonal undercurl; its green
                        // ink still dominates both white glyphs and the backdrop.
                        green > ((rgb >> 16) & 255) && green > (rgb & 255)
                    })
                    .count();
                assert_eq!(
                    special > 0,
                    decoration != 0,
                    "decoration lost for {text:?}, style {decoration}"
                );
                assert!(pixels
                    .iter()
                    .any(|pixel| u32::from_ne_bytes(*pixel) & 0xffffff == 0x102030));
            }
        }
    }

    #[test]
    fn colors_keep_full_gui_rgb_and_inherit_before_reverse() {
        let normal = Vim9RenderStyle {
            foreground: Some(0x123456),
            background: Some(0x789abc),
            ..Default::default()
        };
        let syntax = Vim9RenderStyle {
            foreground: Some(0xd18cf7),
            special: Some(0x26a5d3),
            reverse: true,
            ..Default::default()
        };
        assert_eq!(colors(&syntax, &normal), (0x789abc, 0xd18cf7, 0x26a5d3));
        assert_eq!(
            colors(&Vim9RenderStyle::default(), &normal),
            (0x123456, 0x789abc, 0x123456)
        );
    }

    #[test]
    #[ignore = "requires GTK display; checks actual completion render pixels"]
    fn native_completion_elevation_preserves_rows_and_clips_to_widget() {
        gtk::init().expect("GTK display required");
        use jterm_core::vim9::Vim9RenderCompletion;

        let surface = BufferSurface::new();
        surface.measure(gtk::Orientation::Horizontal, -1);
        surface.measure(gtk::Orientation::Vertical, 96);
        surface.allocate(96, 72, -1, None);
        let state = PaintState {
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 12.0,
            },
            ..Default::default()
        };
        let normal = Vim9RenderStyle {
            foreground: Some(0xe0e0e0),
            background: Some(0x406080),
            ..Default::default()
        };
        let selected = Vim9RenderStyle {
            background: Some(0x80a0c0),
            ..normal.clone()
        };
        let mut frame = Vim9RenderFrame {
            completion: Some(Vim9RenderCompletion {
                view: Vim9RenderRect {
                    row: 1,
                    column: 2,
                    rows: 2,
                    columns: 4,
                },
                default_style: normal,
                runs: vec![Vim9RenderRun {
                    row: 2,
                    column: 2,
                    cells: 4,
                    style: selected,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        // Use a larger image than the widget so out-of-widget shadow paint
        // is observable, and a bright underlying surface to measure blending.
        let render = |frame: &Vim9RenderFrame| {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(
                &rgb(0xc0c0c0),
                &gtk::graphene::Rect::new(0.0, 0.0, 104.0, 80.0),
            );
            paint_completion(
                &surface,
                &snapshot,
                &state,
                frame,
                &mut LayoutCache::default(),
            );
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 104, 80).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            let index = y * image.0 + x * 4;
            u32::from_ne_bytes(image.1[index..index + 4].try_into().unwrap()) & 0xffffff
        };
        let image = render(&frame);
        assert_eq!(pixel(&image, 24, 18), 0x406080);
        assert_eq!(pixel(&image, 24, 30), 0x80a0c0);
        // The inside edge is one pixel; the next pixel retains Vim's color.
        assert_ne!(pixel(&image, 24, 12), 0x406080);
        assert_eq!(pixel(&image, 24, 13), 0x406080);
        assert!(pixel(&image, 14, 18) < 0xc0c0c0);
        assert_eq!(pixel(&image, 11, 18), 0xc0c0c0);
        assert_eq!(pixel(&image, 24, 6), 0xc0c0c0);

        // A selected row is gently rounded at the corner. The independently
        // sampled final column stays available to Vim's own scrollbar.
        assert_ne!(pixel(&image, 17, 24), 0x80a0c0);
        let mut scrolling = frame.clone();
        for (row, background) in [(1, 0x354555), (2, 0x90a0b0)] {
            scrolling
                .completion
                .as_mut()
                .unwrap()
                .runs
                .push(Vim9RenderRun {
                    row,
                    column: 5,
                    cells: 1,
                    text: " ".into(),
                    style: Vim9RenderStyle {
                        background: Some(background),
                        ..Default::default()
                    },
                    ..Default::default()
                });
        }
        let scrolled = render(&scrolling);
        assert_eq!(pixel(&scrolled, 44, 18), 0x354555);
        assert_eq!(pixel(&scrolled, 44, 30), 0x90a0b0);
        assert_eq!(pixel(&scrolled, 38, 30), 0x80a0c0);

        // A menu flush with the lower right edge still fills the exact Vim
        // rectangle, while the elevation cannot paint outside the widget.
        frame.completion.as_mut().unwrap().view.row = 4;
        frame.completion.as_mut().unwrap().view.column = 8;
        frame.completion.as_mut().unwrap().runs.clear();
        let edge_image = render(&frame);
        assert_eq!(pixel(&edge_image, 72, 60), 0x406080);
        assert_eq!(pixel(&edge_image, 97, 60), 0xc0c0c0);
        assert_eq!(pixel(&edge_image, 72, 73), 0xc0c0c0);

        frame.completion = None;
        let closed = render(&frame);
        for (x, y) in [(14, 18), (24, 12), (24, 18), (72, 60)] {
            assert_eq!(pixel(&closed, x, y), 0xc0c0c0);
        }
    }

    #[test]
    #[ignore = "requires GTK display; checks virtual text property repaint and removal"]
    fn native_virtual_text_repaints_without_a_source_edit() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        surface.measure(gtk::Orientation::Horizontal, -1);
        surface.measure(gtk::Orientation::Vertical, 200);
        surface.allocate(200, 80, -1, None);
        let mut frame = Vim9RenderFrame {
            revision: 1,
            supported: true,
            rows: 4,
            columns: 25,
            window: 10,
            buffer: 3,
            changedtick: 7,
            default_style: Vim9RenderStyle {
                foreground: Some(0xeeddaa),
                background: Some(0x182430),
                ..Default::default()
            },
            view: Vim9RenderRect {
                rows: 4,
                columns: 12,
                ..Default::default()
            },
            runs: vec![Vim9RenderRun {
                window: 10,
                text: "let".into(),
                cells: 3,
                line: 1,
                byte_end: 3,
                ..Default::default()
            }],
            ..Default::default()
        };
        frame.windows = vec![
            Vim9RenderWindow {
                window: 10,
                buffer: 3,
                changedtick: 7,
                view: frame.view.clone(),
                ..Default::default()
            },
            Vim9RenderWindow {
                window: 20,
                buffer: 4,
                view: Vim9RenderRect {
                    column: 13,
                    ..frame.view.clone()
                },
                ..Default::default()
            },
        ];
        surface.imp().state.borrow_mut().metrics = Metrics {
            origin_x: 0.0,
            origin_y: 0.0,
            cell_width: 8.0,
            line_height: 20.0,
        };
        let render = |frame: &Vim9RenderFrame| {
            surface.imp().state.borrow_mut().frame = Some(Arc::new(frame.clone()));
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 200, 80).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            let index = y * image.0 + x * 4;
            u32::from_ne_bytes(image.1[index..index + 4].try_into().unwrap()) & 0xffffff
        };
        let baseline = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 1);
        let source = frame.runs[0].clone();
        for (column, text, cells) in [(4, "参", 2), (6, "e\u{301}", 1)] {
            frame.runs.push(Vim9RenderRun {
                window: 10,
                column,
                text: text.into(),
                cells,
                style: Vim9RenderStyle {
                    foreground: Some(0x19c3a7),
                    background: Some(0x563412),
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        frame.revision += 1;
        let labeled = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 2);
        assert_eq!(frame.changedtick, 7);
        assert_eq!(frame.runs[0], source);
        let label_background_pixels = |image: &(usize, Vec<u8>), color: u32| {
            (0..20)
                .flat_map(|y| (32..48).map(move |x| (x, y)))
                .filter(|(x, y)| pixel(image, *x, *y) == color)
                .count()
        };
        // Fallback CJK glyphs may cover any particular sample with antialiasing.
        // Inspect the label's complete two-cell rectangle instead of assuming
        // the first scanline is blank for every installed font.
        assert!(label_background_pixels(&labeled, 0x563412) > 0);
        assert_eq!(pixel(&labeled, 105, 10), pixel(&baseline, 105, 10));
        assert!(surface
            .imp()
            .layouts
            .borrow()
            .get("参", false, false)
            .is_some());
        assert!(surface
            .imp()
            .layouts
            .borrow()
            .get("e\u{301}", false, false)
            .is_some());
        assert!(frame.anchor_at_cell(0, 4).is_none());

        // An asynchronous property update leaves the source changedtick alone.
        // It must still retire the retained GTK text scene, including its RGB.
        frame.runs[1].style.background = Some(0x235671);
        frame.revision += 1;
        let recolored = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 3);
        assert!(label_background_pixels(&recolored, 0x235671) > 0);
        assert_eq!(label_background_pixels(&recolored, 0x563412), 0);
        frame.runs.truncate(1);
        frame.revision += 1;
        let cleared = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 4);
        assert_eq!(
            cleared, baseline,
            "removed labels must leave no retained paint"
        );
        frame.revision += 1;
        assert_eq!(render(&frame), baseline);
        assert_eq!(surface.imp().scene_builds.get(), 4);
    }

    #[test]
    #[ignore = "requires GTK display; checks inline hint paint, caret, IME and removal"]
    fn native_inline_hints_keep_source_caret_and_ime_geometry() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        surface.measure(gtk::Orientation::Horizontal, -1);
        surface.measure(gtk::Orientation::Vertical, 360);
        surface.allocate(360, 120, -1, None);
        let normal = Vim9RenderStyle {
            foreground: Some(0xeeddaa),
            background: Some(0x182430),
            ..Default::default()
        };
        let source_style = Vim9RenderStyle {
            foreground: Some(0xabcde1),
            background: Some(0x384858),
            ..Default::default()
        };
        let mut frame = Vim9RenderFrame {
            revision: 1,
            supported: true,
            rows: 4,
            columns: 30,
            window: 10,
            buffer: 3,
            changedtick: 7,
            mode: "n".into(),
            default_style: normal.clone(),
            view: Vim9RenderRect {
                rows: 4,
                columns: 15,
                ..Default::default()
            },
            cursor: Vim9RenderCursor {
                column: 4,
                width: 1,
                visible: true,
                line: 1,
                byte_column: 4,
                appearance: Some(Default::default()),
                ..Default::default()
            },
            runs: vec![
                Vim9RenderRun {
                    window: 10,
                    text: "let ".into(),
                    cells: 4,
                    line: 1,
                    byte_end: 4,
                    style: normal.clone(),
                    ..Default::default()
                },
                Vim9RenderRun {
                    window: 10,
                    column: 4,
                    text: "value".into(),
                    cells: 5,
                    line: 1,
                    byte_start: 4,
                    byte_end: 9,
                    style: source_style.clone(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        frame.windows = vec![
            Vim9RenderWindow {
                window: 10,
                buffer: 3,
                changedtick: 7,
                view: frame.view.clone(),
                cursor: frame.cursor.clone(),
                topline: 1,
                botline: 1,
                line_count: 1,
                line_lengths: vec![9],
                native_pointer: true,
                native_scroll: true,
                ..Default::default()
            },
            Vim9RenderWindow {
                window: 20,
                buffer: 4,
                view: Vim9RenderRect {
                    column: 16,
                    columns: 14,
                    ..frame.view.clone()
                },
                ..Default::default()
            },
        ];
        let metrics = Metrics {
            origin_x: 0.0,
            origin_y: 0.0,
            cell_width: 8.0,
            line_height: 20.0,
        };
        {
            let mut state = surface.imp().state.borrow_mut();
            state.metrics = metrics;
            state.cursor_on = false;
        }
        let render = |frame: &Vim9RenderFrame| {
            surface.imp().state.borrow_mut().frame = Some(Arc::new(frame.clone()));
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 360, 120).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            let index = y * image.0 + x * 4;
            u32::from_ne_bytes(image.1[index..index + 4].try_into().unwrap()) & 0xffffff
        };
        let count_color = |image: &(usize, Vec<u8>), left: usize, right: usize, color| {
            (0..20)
                .flat_map(|y| (left..right).map(move |x| (x, y)))
                .filter(|(x, y)| pixel(image, *x, *y) == color)
                .count()
        };
        let original = frame.clone();
        let baseline = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 1);
        assert_eq!(surface.presented_cursor().unwrap().x, 32.0);

        // A provider changes display columns without inserting its hint into
        // the buffer. The right-hand source retains the original byte range.
        frame.runs[1].column = 7;
        for (column, text, cells) in [(4, "参", 2), (6, "e\u{301}", 1)] {
            frame.runs.push(Vim9RenderRun {
                window: 10,
                column,
                text: text.into(),
                cells,
                style: Vim9RenderStyle {
                    foreground: Some(0x19c3a7),
                    background: Some(0x563412),
                    italic: true,
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        frame.cursor.column = 7;
        frame.windows[0].cursor = frame.cursor.clone();
        frame.revision += 1;
        let labeled = render(&frame);
        assert_eq!(surface.imp().scene_builds.get(), 2);
        assert_eq!(frame.changedtick, original.changedtick);
        assert_eq!(frame.runs[0], original.runs[0]);
        assert_eq!(frame.runs[1].byte_start, 4);
        assert_eq!(frame.runs[1].byte_end, 9);
        assert_eq!(frame.runs[1].text, "value");
        assert!(frame.runs[2..]
            .iter()
            .all(|run| { run.line == 0 && run.byte_start == 0 && run.byte_end == 0 }));
        assert!(count_color(&labeled, 32, 56, 0x563412) > 0);
        assert!(count_color(&labeled, 56, 96, 0x384858) > 0);
        assert_eq!(pixel(&labeled, 130, 10), pixel(&baseline, 130, 10));
        assert_eq!(surface.presented_cursor().unwrap().x, 56.0);
        assert_eq!(surface.projected_cursor(), surface.presented_cursor());
        assert_eq!(cursor_under_style(&frame), &source_style);
        assert_eq!(surface.source_at(60.0, 10.0).unwrap().byte_column, 4);
        assert!(frame.anchor_at_cell(0, 4).is_none());

        // Cursor ink must use the shifted source's syntax palette, not the
        // adjacent hint palette. Transient caret/IME paint reuses the scene.
        {
            let mut state = surface.imp().state.borrow_mut();
            state.cursor_on = true;
            state.focused = true;
        }
        let caret = render(&frame);
        assert!(count_color(&caret, 56, 64, 0xabcde1) > 0);
        assert_eq!(surface.imp().scene_builds.get(), 2);
        surface.imp().state.borrow_mut().cursor_on = false;

        // The GUI cell geometry changes on font zoom. Both the painted caret
        // and the native input-method candidate rectangle move with it.
        surface.imp().state.borrow_mut().metrics = Metrics {
            cell_width: 10.0,
            line_height: 24.0,
            ..metrics
        };
        assert!(surface.presented_cursor().is_none());
        render(&frame);
        let zoomed_cursor = surface.presented_cursor().unwrap();
        assert_eq!(
            (zoomed_cursor.x, zoomed_cursor.width, zoomed_cursor.height),
            (70.0, 10.0, 24.0)
        );
        assert_eq!(surface.source_at(75.0, 10.0).unwrap().byte_column, 4);
        assert_eq!(surface.imp().scene_builds.get(), 3);
        surface.imp().state.borrow_mut().preedit = Some(Preedit {
            text: "文".into(),
            attributes: pango::AttrList::new(),
            cursor: 0,
        });
        let composed = render(&frame);
        assert_eq!(surface.projected_cursor(), Some(zoomed_cursor));
        assert_eq!(
            surface.presented_cursor(),
            Some(Vim9PixelRect {
                width: surface.render_scale().recip(),
                ..zoomed_cursor
            })
        );
        if surface.render_scale() == 1.0 {
            assert_eq!(pixel(&composed, 70, 2), 0xeeddaa);
        } else {
            assert_ne!(pixel(&composed, 70, 2), pixel(&composed, 69, 2));
        }
        assert_eq!(surface.imp().scene_builds.get(), 3);

        // Removing the provider's properties restores both source placement
        // and every pixel, although no source generation has changed.
        {
            let mut state = surface.imp().state.borrow_mut();
            state.metrics = metrics;
            state.preedit = None;
            state.focused = false;
        }
        frame = original;
        frame.revision += 10;
        assert!(
            render(&frame) == baseline,
            "cleared hints must restore every pixel"
        );
        assert_eq!(surface.presented_cursor().unwrap().x, 32.0);
        assert_eq!(surface.imp().scene_builds.get(), 4);
        frame.revision += 1;
        assert!(
            render(&frame) == baseline,
            "cleared hints must restore every pixel"
        );
        assert_eq!(surface.imp().scene_builds.get(), 4);
    }
    #[test]
    #[ignore = "requires GTK display; checks documentation card pixels"]
    fn documentation_card_rounds_corners_without_moving_popup_geometry() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        surface.allocate(160, 120, -1, None);
        let state = PaintState {
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 10.0,
                line_height: 20.0,
            },
            ..Default::default()
        };
        let popup: Vim9RenderPopup = serde_json::from_value(serde_json::json!({
            "id":5,"kind":"hover","zindex":50,
            "view":{"row":1,"column":2,"rows":3,"columns":8},
            "default_style":{"background":0x123456,"foreground":0xddeeff},
            "runs":[{"row":1,"column":2,"cells":8,"text":""}]
        }))
        .unwrap();
        let render = |popup: &Vim9RenderPopup| {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(
                &rgb(0xffffff),
                &gtk::graphene::Rect::new(0.0, 0.0, 160.0, 120.0),
            );
            paint_popup(
                &surface,
                &snapshot,
                &state,
                &Vim9RenderFrame::default(),
                popup,
                &mut LayoutCache::default(),
            );
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 160, 120).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let mut plain = popup.clone();
        plain.kind.clear();
        let card = render(&popup);
        let flat = render(&plain);
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            image.1[y * image.0 + x * 4..y * image.0 + x * 4 + 3].to_vec()
        };
        assert_ne!(
            pixel(&card, 20, 20),
            pixel(&flat, 20, 20),
            "card corner must reveal the underlying surface"
        );
        assert_eq!(
            pixel(&card, 50, 50),
            pixel(&flat, 50, 50),
            "opaque body retains the Vim GUI background"
        );
        assert_ne!(
            pixel(&card, 50, 82),
            pixel(&flat, 50, 82),
            "card shadow stays outside content geometry"
        );
        assert_eq!(popup.view, plain.view);
        assert_eq!(popup.runs, plain.runs);
    }

    #[test]
    #[ignore = "requires GTK display; checks popup layering and opaque render pixels"]
    fn native_popups_cover_split_gaps_and_obey_vim_zindex() {
        gtk::init().expect("GTK display required");
        use jterm_core::vim9::Vim9RenderCompletion;

        let surface = BufferSurface::new();
        surface.measure(gtk::Orientation::Horizontal, -1);
        surface.measure(gtk::Orientation::Vertical, 96);
        surface.allocate(96, 72, -1, None);
        let state = PaintState {
            metrics: Metrics {
                origin_x: 0.0,
                origin_y: 0.0,
                cell_width: 8.0,
                line_height: 12.0,
            },
            ..Default::default()
        };
        let style = |background| Vim9RenderStyle {
            foreground: Some(0xe0e0e0),
            background: Some(background),
            ..Default::default()
        };
        let upper = Vim9RenderPopup {
            kind: String::new(),
            id: 20,
            zindex: 100,
            view: Vim9RenderRect {
                row: 2,
                column: 4,
                rows: 3,
                columns: 5,
            },
            default_style: style(0xa060c0),
            runs: vec![Vim9RenderRun {
                row: 2,
                column: 4,
                cells: 5,
                style: style(0xd03040),
                ..Default::default()
            }],
        };
        let mut newer = upper.clone();
        newer.id = 21;
        newer.default_style = style(0x602080);
        newer.runs.clear();
        let mut frame = Vim9RenderFrame {
            // Two splits leave column 4 and row 3 Vim-owned. The popup must
            // still fill both gaps; clipping to buffer views would leak PTY.
            windows: vec![
                Vim9RenderWindow {
                    view: Vim9RenderRect {
                        row: 0,
                        column: 0,
                        rows: 3,
                        columns: 4,
                    },
                    ..Default::default()
                },
                Vim9RenderWindow {
                    view: Vim9RenderRect {
                        row: 0,
                        column: 5,
                        rows: 3,
                        columns: 7,
                    },
                    ..Default::default()
                },
            ],
            completion: Some(Vim9RenderCompletion {
                view: Vim9RenderRect {
                    row: 1,
                    column: 2,
                    rows: 3,
                    columns: 5,
                },
                default_style: style(0x204080),
                ..Default::default()
            }),
            // Deliberately unsorted so host ordering is independently tested.
            popups: vec![
                upper,
                Vim9RenderPopup {
                    id: 10,
                    zindex: 50,
                    view: Vim9RenderRect {
                        row: 0,
                        column: 1,
                        rows: 4,
                        columns: 9,
                    },
                    default_style: style(0x246824),
                    ..Default::default()
                },
                newer,
            ],
            ..Default::default()
        };
        let render = |frame: &Vim9RenderFrame| {
            let snapshot = gtk::Snapshot::new();
            snapshot.append_color(
                &rgb(0xc0c0c0),
                &gtk::graphene::Rect::new(0.0, 0.0, 104.0, 80.0),
            );
            paint_overlays(
                &surface,
                &snapshot,
                &state,
                frame,
                &mut LayoutCache::default(),
            );
            let mut image =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 104, 80).unwrap();
            let cr = gtk::cairo::Context::new(&image).unwrap();
            snapshot.to_node().unwrap().draw(&cr);
            drop(cr);
            let stride = image.stride() as usize;
            let bytes = image.data().unwrap().to_vec();
            (stride, bytes)
        };
        let pixel = |image: &(usize, Vec<u8>), x: usize, y: usize| {
            let index = y * image.0 + x * 4;
            u32::from_ne_bytes(image.1[index..index + 4].try_into().unwrap()) & 0xffffff
        };
        let image = render(&frame);
        assert_eq!(pixel(&image, 12, 6), 0x246824, "low popup is opaque");
        assert_eq!(pixel(&image, 24, 18), 0x204080, "menu covers z-index 50");
        assert_eq!(
            pixel(&image, 40, 30),
            0xd03040,
            "popup border run keeps GUI color"
        );
        assert_eq!(
            pixel(&image, 36, 42),
            0xa060c0,
            "popup covers split/status gaps"
        );
        assert_eq!(
            pixel(&image, 40, 42),
            0xa060c0,
            "z-index 100 and older id cover menu and equal-zindex popup"
        );
        assert_eq!(
            pixel(&image, 4, 6),
            0xc0c0c0,
            "popup does not invent a host border"
        );

        frame.completion = None;
        frame.popups.truncate(1);
        frame.popups[0].view = Vim9RenderRect {
            row: 4,
            column: 9,
            rows: 2,
            columns: 3,
        };
        frame.popups[0].runs.clear();
        let edge = render(&frame);
        assert_eq!(pixel(&edge, 80, 60), 0xa060c0);
        assert_eq!(
            pixel(&edge, 97, 60),
            0xc0c0c0,
            "widget clipping is preserved"
        );
        assert_eq!(pixel(&edge, 80, 73), 0xc0c0c0);
        frame.popups.clear();
        let closed = render(&frame);
        assert_eq!(
            pixel(&closed, 80, 60),
            0xc0c0c0,
            "closed popup leaves no stale paint"
        );
    }

    #[test]
    #[ignore = "requires GTK display; checks popup input remains Vim-owned"]
    fn native_popup_input_never_targets_underlying_source() {
        gtk::init().expect("GTK display required");
        let surface = BufferSurface::new();
        let metrics = Metrics {
            origin_x: 0.0,
            origin_y: 0.0,
            cell_width: 8.0,
            line_height: 12.0,
        };
        let mut frame = Vim9RenderFrame {
            supported: true,
            window: 10,
            buffer: 1,
            mode: "n".into(),
            windows: vec![Vim9RenderWindow {
                window: 10,
                buffer: 1,
                native_pointer: true,
                native_scroll: true,
                view: Vim9RenderRect {
                    row: 0,
                    column: 0,
                    rows: 4,
                    columns: 8,
                },
                ..Default::default()
            }],
            runs: vec![Vim9RenderRun {
                window: 10,
                row: 0,
                column: 0,
                line: 1,
                byte_start: 0,
                byte_end: 4,
                text: "text".into(),
                cells: 4,
                ..Default::default()
            }],
            ..Default::default()
        };
        let shown = Arc::new(frame.clone());
        surface.imp().state.borrow_mut().frame = Some(shown.clone());
        surface.imp().state.borrow_mut().metrics = metrics;
        *surface.imp().presented.borrow_mut() = Some(PresentedFrame {
            frame: shown,
            metrics,
            offsets: HashMap::new(),
            precision_windows: Vec::new(),
            cursor: None,
        });
        let source = surface.source_at(4.0, 6.0).unwrap();
        *surface.imp().source_gesture.borrow_mut() = Some(SourceGesture {
            gesture: 1,
            request: 1,
            last: source,
            pending: Some((source, Vim9PointerPhase::Drag)),
            released: false,
            edge: None,
        });
        surface
            .imp()
            .scroll_input
            .borrow_mut()
            .pending
            .insert(10, 3);
        frame.popups.push(Vim9RenderPopup {
            id: 12,
            zindex: 50,
            view: Vim9RenderRect {
                row: 0,
                column: 0,
                rows: 2,
                columns: 4,
            },
            ..Default::default()
        });
        let popup_frame = Arc::new(frame);
        surface.imp().state.borrow_mut().frame = Some(popup_frame.clone());
        assert!(surface.overlays_visible());
        assert!(surface.source_at(4.0, 6.0).is_none());
        assert!(!surface.enqueue_scroll(4.0, 6.0, 0.5, gdk::ScrollUnit::Surface));
        assert!(surface.imp().source_gesture.borrow().is_none());
        assert!(surface.imp().scroll_input.borrow().pending.is_empty());
        assert!(!surface.queue_source_pointer(4.0, 6.0, Vim9PointerPhase::Press));
        // The already-presented popup retains input ownership until GTK has
        // painted its disappearance, even if a newer frame has no popups.
        surface.imp().presented.borrow_mut().as_mut().unwrap().frame = popup_frame;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(Vim9RenderFrame::default()));
        assert!(surface.overlays_visible());
        assert!(!surface.enqueue_scroll(4.0, 6.0, 1.0, gdk::ScrollUnit::Wheel));
    }

    #[test]
    #[ignore = "requires GTK display and Vim; exercised by the native pixel integration CI"]
    fn native_pixel_snapshot_and_source_hit_round_trip() {
        gtk::init().expect("GTK display required");
        use jterm_core::vim9::{
            Vim9RenderCursor, Vim9RenderMarginRow, Vim9RenderRun, Vim9RenderWindow,
        };
        let surface = BufferSurface::new();
        let metrics = Metrics {
            origin_x: 0.0,
            origin_y: 0.0,
            cell_width: 8.0,
            line_height: 20.0,
        };
        let cursor = Vim9RenderCursor {
            appearance: None,
            row: 1,
            column: 0,
            width: 1,
            visible: true,
            line: 11,
            byte_column: 0,
        };
        let region = Vim9RenderRect {
            row: 0,
            column: 0,
            rows: 4,
            columns: 8,
        };
        let run = |row, line, text: &str| Vim9RenderRun {
            window: 10,
            row,
            column: 0,
            cells: text.len(),
            text: text.into(),
            line,
            byte_start: 0,
            byte_end: text.len(),
            ..Default::default()
        };
        let frame = Arc::new(Vim9RenderFrame {
            revision: 1,
            supported: true,
            rows: 6,
            columns: 8,
            window: 10,
            buffer: 1,
            changedtick: 3,
            mode: "n".into(),
            view: region.clone(),
            cursor: cursor.clone(),
            windows: vec![Vim9RenderWindow {
                window: 10,
                buffer: 1,
                changedtick: 3,
                view: region,
                cursor,
                topline: 10,
                botline: 13,
                line_count: 100,
                native_pointer: true,
                native_scroll: true,
                line_lengths: vec![2, 2, 2, 0],
                overscan: vec![
                    Vim9RenderMarginRow {
                        row: -1,
                        line: 9,
                        byte_length: 3,
                        fold_end: 0,
                        part: 0,
                        parts: 1,
                        runs: vec![run(0, 9, "pre")],
                    },
                    Vim9RenderMarginRow {
                        row: 4,
                        line: 14,
                        byte_length: 4,
                        fold_end: 0,
                        part: 0,
                        parts: 1,
                        runs: vec![run(0, 14, "post")],
                    },
                ],
                ..Default::default()
            }],
            runs: vec![run(0, 10, "AB"), run(1, 11, "CD"), run(2, 12, "EF")],
            ..Default::default()
        });
        {
            let mut state = surface.imp().state.borrow_mut();
            state.metrics = metrics;
            state.frame = Some(frame.clone());
        }
        surface.imp().pixel_enabled.set(true);
        // The GDK release belongs to the last finger-driven split only.
        // Use deterministic sampling times so this also works on slow CI.
        surface.imp().state.borrow_mut().focused = true;
        for (source, smooth, armed) in [
            (ScrollSource::WaylandTouchpad(0), true, true),
            (ScrollSource::WaylandTouchpad(0), false, false),
            (ScrollSource::Smooth, true, false),
        ] {
            surface.imp().wheel_animation.set(smooth);
            assert!(surface.enqueue_scroll_input(
                8.0,
                10.0,
                1.25,
                gdk::ScrollUnit::Surface,
                source
            ));
            assert_eq!(surface.imp().touchpad_window.get(), armed.then_some(10));
            let start = std::time::Instant::now();
            if armed {
                let mut pixels = surface.imp().pixels.borrow_mut();
                let scroll = pixels.get_mut(&10).unwrap();
                for ms in [10, 20, 30] {
                    scroll.push_touchpad(0.1, start + std::time::Duration::from_millis(ms));
                }
            }
            surface.release_touchpad(start + std::time::Duration::from_millis(31));
            assert_eq!(surface.imp().pixels.borrow()[&10].is_animating(), armed);
            let offset = surface.scroll_offset(10);
            surface.stop_touchpad();
            assert_eq!(surface.scroll_offset(10), offset);
            assert!(!surface.imp().pixels.borrow()[&10].is_animating());
            surface.cancel_scroll();
        }
        // The window controller cancels the fling before drag capture.
        // A full exposed margin row must remain the hit-test origin.
        assert!(surface.enqueue_scroll(8.0, 10.0, 24.5, gdk::ScrollUnit::Surface));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        surface.cancel_scroll();
        surface.freeze_drag_offset(10);
        assert_eq!(surface.scroll_offset(10), -20.0);
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().line, 14);
        surface.begin_keyboard(gdk::Key::j, gdk::ModifierType::empty(), 0.0);
        assert_eq!(surface.scroll_offset(10), -20.0);
        assert_eq!(surface.projected_cursor().unwrap().y, 0.0);
        surface.cancel_scroll();
        // A real GTK snapshot must submit each supplied logical pixel, even
        // while Vim's source viewport has not moved by a whole line.
        for (delta, expected) in [(1.0, -1.0), (0.25, -1.25)] {
            assert!(surface.enqueue_scroll(8.0, 10.0, delta, gdk::ScrollUnit::Surface));
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
            let presented = surface.imp().presented.borrow();
            let presented = presented.as_ref().unwrap();
            assert_eq!(presented.offsets[&10], expected);
            assert_eq!(presented.frame.windows[0].topline, 10);
            assert_eq!(presented.cursor.unwrap().y, 20.0 + expected);
        }
        assert!(surface.enqueue_scroll(8.0, 10.0, 5.0, gdk::ScrollUnit::Surface));
        assert_eq!(
            surface.presentation_offset(&surface.imp().state.borrow(), &frame, 10),
            -6.25
        );
        assert_eq!(surface.projected_cursor().unwrap().y, 13.75);
        assert_eq!(surface.presented_cursor().unwrap().y, 18.75);
        // Execute the actual GTK snapshot/Pango path, including a partly
        // exposed semantic margin. No GPU/hardware latency is asserted here.
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        assert_eq!(surface.presented_cursor().unwrap().y, 13.75);
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().line, 14);
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().byte_column, 1);
        // Key capture clears the old wheel controller first. Starting j
        // from the submitted offset must not jump back to a whole row.
        surface.imp().wheel_animation.set(true);
        surface.imp().state.borrow_mut().focused = true;
        surface.cancel_wheel();
        surface.begin_keyboard(gdk::Key::j, gdk::ModifierType::empty(), 0.0);
        assert_eq!(surface.projected_cursor().unwrap().y, 13.75);
        surface.imp().state.borrow_mut().time = 0.05;
        assert_eq!(surface.scroll_offset(10), -0.78125);
        assert_eq!(surface.projected_cursor().unwrap().y, 20.0 - 0.78125);
        surface.cancel_scroll();
        surface.freeze_drag_offset(10);
        assert_eq!(surface.scroll_offset(10), -6.25);
        assert!(surface.imp().pixels.borrow()[&10].command().is_none());
        let origin = surface.source_at(9.0, 10.0).unwrap();
        *surface.imp().source_gesture.borrow_mut() = Some(SourceGesture {
            gesture: 1,
            request: 1,
            last: origin,
            pending: None,
            released: false,
            edge: None,
        });
        surface.source_motion(9.0, 100.0, true);
        {
            let gesture = surface.imp().source_gesture.borrow();
            let gesture = gesture.as_ref().unwrap();
            assert_eq!(gesture.last.line, 14);
            assert!(gesture.edge.is_some());
        }
        surface.source_motion(9.0, 22.0, true);
        assert!(surface
            .imp()
            .source_gesture
            .borrow()
            .as_ref()
            .unwrap()
            .edge
            .is_none());
        surface.source_motion(-40.0, 22.0, true);
        surface.queue_source_pointer(300.0, 120.0, Vim9PointerPhase::Release);
        let gesture = surface.imp().source_gesture.borrow_mut().take().unwrap();
        assert!(gesture.released);
        assert_eq!(gesture.last.byte_column, 0);
        assert_eq!(
            gesture.pending,
            Some((gesture.last, Vim9PointerPhase::Release))
        );
        assert_eq!(
            surface.direct_source_at(9.0, 75.0),
            surface.source_at(9.0, 75.0)
        );
        assert_eq!(surface.source_at(45.0, 65.0).unwrap().line, 13);
        assert!(surface.source_at(65.0, 75.0).is_none());
        let mut visual = (*frame).clone();
        visual.mode = "v".into();
        visual.windows[0].native_scroll = false;
        {
            let mut pixels = surface.imp().pixels.borrow_mut();
            let scroll = pixels.get_mut(&10).unwrap();
            scroll.stop_animation();
            assert!(scroll.reconcile(&visual.windows[0], metrics, false));
        }
        if !jterm_core::child_env::inherited_environment_is_captured() {
            jterm_core::child_env::capture_inherited_environment().unwrap();
        }
        let session = Vim9Session::start(jterm_core::vim9::Vim9EntryRequest::user_action(
            std::env::temp_dir(),
        ))
        .unwrap();
        // Deliver Ctrl-E's new viewport between the wheel callback and
        // the next GTK tick. The wheel must follow the new first row,
        // but never a different source, edit or acknowledgement.
        for changed in ["top", "buffer", "edit", "ack"] {
            let rollover = BufferSurface::new();
            rollover.imp().state.borrow_mut().frame = Some(frame.clone());
            rollover.imp().state.borrow_mut().metrics = metrics;
            rollover.imp().pixel_enabled.set(true);
            rollover.begin_keyboard(
                gdk::Key::e,
                gdk::ModifierType::CONTROL_MASK,
                glib::monotonic_time() as f64 / 1_000_000.0,
            );
            // The preceding k may report a cursor change first. It is
            // a new frame, but it cannot acknowledge the Ctrl-E scroll.
            let mut cursor_only = (*frame).clone();
            cursor_only.revision += 1;
            cursor_only.cursor.row += 1;
            let cursor_only = Some(Arc::new(cursor_only));
            rollover.advance_native_input(
                &session,
                &Vim9InputSnapshot::default(),
                &cursor_only,
                metrics,
                true,
            );
            rollover.imp().state.borrow_mut().frame = cursor_only.clone();
            assert!(rollover.enqueue_scroll(8.0, 10.0, 2.5, gdk::ScrollUnit::Surface));
            assert!(rollover.enqueue_scroll(8.0, 10.0, 3.0, gdk::ScrollUnit::Surface));
            for _ in 0..2 {
                rollover.advance_native_input(
                    &session,
                    &Vim9InputSnapshot::default(),
                    &cursor_only,
                    metrics,
                    true,
                );
                assert!(rollover.imp().scroll_input.borrow().after_key.is_some());
            }
            let mut moved = (*frame).clone();
            moved.revision += 2;
            moved.windows[0].topline += 1;
            moved.windows[0].botline += 1;
            match changed {
                "buffer" => moved.windows[0].buffer += 1,
                "edit" => moved.windows[0].changedtick += 1,
                "ack" => moved.windows[0].scroll_ack += 1,
                _ => {}
            }
            let next = Some(Arc::new(moved));
            rollover.advance_native_input(
                &session,
                &Vim9InputSnapshot::default(),
                &next,
                metrics,
                true,
            );
            rollover.imp().state.borrow_mut().frame = next;
            assert_eq!(
                rollover.scroll_offset(10),
                if changed == "top" { -5.5 } else { 0.0 },
                "{changed}"
            );
            assert!(rollover.imp().scroll_input.borrow().after_key.is_none());
        }
        let visual = Some(Arc::new(visual));
        assert!(surface.imp().source_gesture.borrow().is_none());
        // Exercise a polling tick after the release transaction has retired.
        // Visual selection must keep its fractional image and hit mapping.
        surface.advance_native_input(
            &session,
            &Vim9InputSnapshot::default(),
            &visual,
            metrics,
            true,
        );
        surface.imp().state.borrow_mut().frame = visual;
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        assert_eq!(surface.scroll_offset(10), -6.25);
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().line, 14);
        surface.imp().state.borrow_mut().frame = Some(frame.clone());
        assert!(!surface.should_settle_press(9.0, 75.0, 1, 1, false));
        for (button, count, modified) in [(3, 1, false), (1, 2, false), (1, 1, true)] {
            assert!(surface.should_settle_press(9.0, 75.0, button, count, modified));
        }
        // Input must still hit the submitted image when a new frame is
        // received before GTK has submitted its replacement snapshot.
        let mut received = (*frame).clone();
        received.revision += 1;
        received.windows[0].topline += 1;
        received.windows[0].botline += 1;
        received.cursor.row += 1;
        received.windows[0].cursor.row += 1;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(received));
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().line, 14);
        assert_eq!(surface.presented_cursor().unwrap().y, 13.75);
        assert_ne!(surface.projected_cursor(), surface.presented_cursor());
        assert!(
            !surface.stale_scroll_source_at(9.0, 75.0),
            "a valid viewport acknowledgement may change topline before paint"
        );
        surface.imp().state.borrow_mut().frame = Some(frame.clone());

        // A lost release must not turn later hover movement into a drag. End
        // at the last accepted source position even when hovering elsewhere.
        let last = surface.source_at(9.0, 75.0).unwrap();
        *surface.imp().source_gesture.borrow_mut() = Some(SourceGesture {
            gesture: 1,
            request: 1,
            last,
            pending: None,
            released: false,
            edge: None,
        });
        surface.source_motion(9.0, 10.0, false);
        {
            let gesture = surface.imp().source_gesture.borrow();
            let gesture = gesture.as_ref().unwrap();
            assert!(gesture.released);
            assert_eq!(gesture.last, last);
            assert_eq!(gesture.pending, Some((last, Vim9PointerPhase::Release)));
        }
        surface.source_motion(9.0, 30.0, true);
        assert_eq!(
            surface.imp().source_gesture.borrow().as_ref().unwrap().last,
            last
        );
        surface.cancel_scroll();
        assert!(surface.imp().pixels.borrow().is_empty());
        assert!(surface.imp().source_gesture.borrow().is_none());
        assert_eq!(surface.presented_cursor().unwrap().y, 13.75);
        assert_eq!(
            surface.direct_source_at(9.0, 75.0),
            Some(last),
            "retiring input state must not remap an image GTK still displays"
        );
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        assert_eq!(surface.source_at(9.0, 75.0).unwrap().line, 13);
        assert_eq!(surface.presented_cursor().unwrap().y, 20.0);
        assert!(
            surface.direct_source_at(9.0, 75.0).is_none(),
            "stationary input remains Vim-owned"
        );
        assert!(!surface.stale_precision_at(9.0, 75.0));
        for (button, count, modified) in [(3, 1, false), (1, 2, false), (1, 1, true)] {
            assert!(!surface.should_settle_press(9.0, 75.0, button, count, modified));
        }
        assert!(surface.enqueue_scroll(8.0, 10.0, 6.25, gdk::ScrollUnit::Surface));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        let mut edited = (*frame).clone();
        edited.windows[0].changedtick += 1;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(edited));
        assert!(surface.source_at(9.0, 75.0).is_none());
        assert!(surface.stale_precision_at(9.0, 75.0));
        assert!(surface.should_settle_press(9.0, 75.0, 1, 1, false));
        for unit in [gdk::ScrollUnit::Surface, gdk::ScrollUnit::Wheel] {
            assert!(surface.enqueue_scroll(9.0, 75.0, 1.0, unit));
            assert!(surface.imp().pixels.borrow().is_empty());
            assert!(surface.imp().scroll_input.borrow().pending.is_empty());
        }
        let mut replaced = (*frame).clone();
        replaced.windows[0].buffer += 1;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(replaced));
        assert!(surface.stale_scroll_source_at(9.0, 75.0));
        let mut resized = (*frame).clone();
        resized.windows[0].view.columns -= 1;
        surface.imp().state.borrow_mut().frame = Some(Arc::new(resized));
        assert!(surface.stale_scroll_source_at(9.0, 75.0));
        assert!(
            surface.stale_precision_at(9.0, 75.0),
            "cancel has not replaced the visible image"
        );
        surface.imp().state.borrow_mut().frame = None;
        assert!(
            surface.stale_precision_at(9.0, 75.0),
            "an inactive pending frame still has an old visible image"
        );
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_none());
        assert!(!surface.stale_precision_at(9.0, 75.0));

        // A reversal while a bounded scroll request is in flight must fit
        // both source images. This fixture has only one real margin row:
        // receiving the acknowledgement may not snap its visible text/caret.
        surface.cancel_scroll();
        surface.imp().state.borrow_mut().frame = Some(frame.clone());
        assert!(surface.enqueue_scroll(8.0, 10.0, 200.0, gdk::ScrollUnit::Surface));
        {
            let mut pixels = surface.imp().pixels.borrow_mut();
            let scroll = pixels.get_mut(&10).unwrap();
            assert!(matches!(
                scroll.command(),
                Some(Vim9Command::ScrollView { lines: 1, .. })
            ));
            scroll.submitted(88);
        }
        assert!(surface.enqueue_scroll(8.0, 10.0, -200.0, gdk::ScrollUnit::Surface));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        let before_hit = surface.source_at(9.0, 10.0).unwrap();
        let before_caret = surface.presented_cursor().unwrap();
        assert_eq!(before_hit.line, 10);

        let mut acknowledged = (*frame).clone();
        acknowledged.revision += 1;
        acknowledged.cursor.row = 0;
        let window = &mut acknowledged.windows[0];
        window.topline = 11;
        window.botline = 14;
        window.scroll_ack = 88;
        window.cursor.row = 0;
        window.line_lengths = vec![2, 2, 0, 4];
        window.overscan = vec![
            Vim9RenderMarginRow {
                row: -1,
                line: 10,
                byte_length: 2,
                fold_end: 0,
                part: 0,
                parts: 1,
                runs: vec![run(0, 10, "AB")],
            },
            Vim9RenderMarginRow {
                row: 4,
                line: 15,
                byte_length: 4,
                fold_end: 0,
                part: 0,
                parts: 1,
                runs: vec![run(0, 15, "next")],
            },
        ];
        acknowledged.runs = vec![run(0, 11, "CD"), run(1, 12, "EF"), run(3, 14, "post")];
        assert!(surface
            .imp()
            .pixels
            .borrow_mut()
            .get_mut(&10)
            .unwrap()
            .reconcile(window, metrics, false));
        surface.imp().state.borrow_mut().frame = Some(Arc::new(acknowledged));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        assert_eq!(surface.source_at(9.0, 10.0), Some(before_hit));
        assert_eq!(surface.presented_cursor(), Some(before_caret));

        // Scroll eligibility is independent of Vim's mouse ownership. A
        // custom mapping/virtualedit or Insert mode must not quantize raw
        // device pixels, including when wheel animations are disabled.
        surface.imp().wheel_animation.set(false);
        for mode in ["n", "i"] {
            surface.cancel_scroll();
            let mut scroll_only = (*frame).clone();
            scroll_only.mode = mode.into();
            scroll_only.windows[0].native_pointer = false;
            surface.imp().state.borrow_mut().frame = Some(Arc::new(scroll_only));
            assert!(surface.enqueue_scroll(8.0, 10.0, 1.25, gdk::ScrollUnit::Surface));
            let snapshot = gtk::Snapshot::new();
            surface.imp().snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
            assert_eq!(
                surface.imp().presented.borrow().as_ref().unwrap().offsets[&10],
                -1.25
            );
            assert!(surface.direct_source_at(9.0, 10.0).is_none());
            assert!(surface.should_settle_press(9.0, 10.0, 1, 1, false));
            assert!(surface.enqueue_scroll(8.0, 10.0, 0.25, gdk::ScrollUnit::Wheel));
            assert_eq!(surface.scroll_offset(10), -16.25);
            assert!(!surface.imp().pixels.borrow()[&10].is_animating());
        }
        surface.imp().wheel_animation.set(true);
        for (delta, source) in [(0.125, ScrollSource::Discrete), (1.0, ScrollSource::Smooth)] {
            surface.cancel_scroll();
            surface.imp().state.borrow_mut().frame = Some(frame.clone());
            assert!(surface.enqueue_scroll_input(8.0, 10.0, delta, gdk::ScrollUnit::Wheel, source));
            assert_eq!(surface.scroll_offset(10), -(delta * 3.0 * 20.0).min(20.0));
            assert!(!surface.imp().pixels.borrow()[&10].is_animating());
        }
        // A normal source window can turn into display-only help/quickfix
        // without resizing its split. No queued native transaction survives.
        surface.cancel_scroll();
        surface.imp().state.borrow_mut().frame = Some(frame.clone());
        assert!(surface.enqueue_scroll(8.0, 10.0, 1.25, gdk::ScrollUnit::Surface));
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        assert!(surface.precision_image_at(8.0, 10.0));
        {
            let mut input = surface.imp().scroll_input.borrow_mut();
            input.pending.insert(10, 3);
            input.requested.insert(10, 1.0);
            input.fractions.add(10, 0.6);
        }
        surface
            .imp()
            .motions
            .borrow_mut()
            .insert(10, WindowMotion::default());
        *surface.imp().source_gesture.borrow_mut() = Some(SourceGesture {
            gesture: 999,
            request: 999,
            last,
            pending: None,
            released: false,
            edge: None,
        });
        let mut render_only = (*frame).clone();
        render_only.windows[0].native_pointer = false;
        render_only.windows[0].native_scroll = false;
        let render_only = Some(Arc::new(render_only));
        surface.advance_native_input(
            &session,
            &Vim9InputSnapshot::default(),
            &render_only,
            metrics,
            true,
        );
        assert!(surface.imp().pixels.borrow().is_empty());
        assert!(surface.imp().source_gesture.borrow().is_none());
        assert!(surface.imp().motions.borrow().is_empty());
        assert!(surface.imp().scroll_input.borrow().pending.is_empty());
        assert!(surface.imp().scroll_input.borrow().requested.is_empty());
        surface.imp().state.borrow_mut().frame = render_only;
        for unit in [gdk::ScrollUnit::Surface, gdk::ScrollUnit::Wheel] {
            assert!(
                surface.enqueue_scroll(8.0, 10.0, 1.0, unit),
                "the still-presented fractional image must settle before PTY handoff"
            );
            assert!(surface.imp().scroll_input.borrow().pending.is_empty());
        }
        let snapshot = gtk::Snapshot::new();
        surface.imp().snapshot(&snapshot);
        assert!(snapshot.to_node().is_some());
        for unit in [gdk::ScrollUnit::Surface, gdk::ScrollUnit::Wheel] {
            assert!(
                !surface.enqueue_scroll(8.0, 10.0, 1.0, unit),
                "VTE owns render-only wheel events after the new frame is submitted"
            );
        }
        assert!(
            !surface.should_settle_press(8.0, 10.0, 1, 2, false),
            "a stationary render-only double click remains Vim-owned"
        );
        assert!(surface.direct_source_at(8.0, 10.0).is_none());
    }
}
