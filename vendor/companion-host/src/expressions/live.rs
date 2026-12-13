//! Idle beats are purely visual. The host still owns visibility, motion and pose.
use crate::atlas::{self, Frame, Layer, Mood, Motion, Pose, Request, Skin};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Beat {
    Rest,
    Breathe,
    Blink,
    Left,
    Right,
    Gesture,
    Settle,
}

// Long holds interspersed with two breaths, blinks and a pair of glances.
// Keep the first breath of the original atlas. No polling between beats.
const IDLE: &[(u64, Beat)] = &[
    (1800, Beat::Rest),
    (210, Beat::Breathe),
    (2390, Beat::Rest),
    (160, Beat::Blink),
    (3440, Beat::Rest),
    (560, Beat::Left),
    (410, Beat::Rest),
    (500, Beat::Right),
    (2530, Beat::Rest),
    (210, Beat::Breathe),
    (1150, Beat::Rest),
    (240, Beat::Gesture),
    (240, Beat::Settle),
    (2010, Beat::Rest),
    (150, Beat::Blink),
];

/// Sample a resident body. A transient glance must not add the target marker
/// of a real LookAt pose, change the accessible label or restart a work clip.
pub fn sample_live(mut request: Request) -> Option<Frame> {
    if !request.visible {
        return None;
    }
    if request.pose != Pose::Idle
        || request.mood != Mood::Neutral
        || request.reduced_motion
        || request.motion == Motion::Static
    {
        return atlas::sample(request);
    }
    if request.motion == Motion::Calm {
        // The daemon supplies discrete Calm gestures. In between, only
        // Stardust's particles actually change in the atlas's Calm idle.
        if request.skin != Skin::Stardust {
            request.motion = Motion::Static;
        }
        return atlas::sample(request);
    }
    let (beat, remaining, scale) = idle_beat(request);
    request.elapsed_ms = if matches!(beat, Beat::Breathe) {
        Pose::Idle.durations()[0] * scale
    } else {
        0
    };
    let mut frame = atlas::sample(request)?;
    match beat {
        Beat::Blink => set_eyes(&mut frame, '-'),
        Beat::Left => set_eyes(&mut frame, '<'),
        Beat::Right => set_eyes(&mut frame, '>'),
        Beat::Gesture | Beat::Settle => gesture(&mut frame, request.skin, beat == Beat::Gesture),
        _ => {}
    }
    // Galley caches key on the visual index, including both glances.
    frame.frame_index = beat as usize;
    frame.next_frame_in_ms = Some(remaining);
    Some(frame)
}

pub(super) fn idle_beat(request: Request) -> (Beat, u64, u64) {
    let scale = if request.skin == Skin::Night { 2 } else { 1 };
    let cycle = IDLE.iter().map(|(ms, _)| ms).sum::<u64>() * scale;
    let mut t = request.elapsed_ms % cycle;
    for &(length, beat) in IDLE {
        let duration = length * scale;
        if t >= duration {
            t -= duration;
            continue;
        }
        return (beat, duration - t, scale);
    }
    unreachable!("idle cycle is the sum of positive beat lengths")
}

/// Two follow-through poses for each skin. Move only the tip of a limb or
/// an accent on the neutral silhouette. Never touch the face or work badge.
fn gesture(frame: &mut Frame, skin: Skin, peak: bool) {
    use atlas::{Cell, Ink, Layer};
    let mut shift = |row: usize, start: usize, end: usize, right: bool| {
        let line = &mut frame.cells[row * frame.width..][..frame.width];
        let (blank, source) = if right {
            (end, start)
        } else {
            (start - 1, end - 1)
        };
        debug_assert_eq!(line[blank].glyph, ' ');
        if right {
            line[start..=end].rotate_right(1);
        } else {
            line[start - 1..end].rotate_left(1);
        }
        debug_assert_eq!(line[source].glyph, ' ');
    };
    match skin {
        Skin::Cat => {
            shift(8, 30, 34, true);
            if peak {
                shift(9, 29, 34, true);
            }
        }
        Skin::Fox => {
            shift(5, 8, 10, true);
            if peak {
                shift(5, 21, 23, false);
            }
        }
        Skin::Robot => {
            let light = &mut frame.cells[5 * frame.width + 16];
            light.glyph = if peak { '*' } else { '+' };
            light.ink = Ink::Effect;
        }
        Skin::Ghost => {
            // A ripple travels across the scalloped hem.
            for x in if peak { [11, 17] } else { [14, 20] } {
                frame.cells.swap(15 * frame.width + x, 14 * frame.width + x);
            }
        }
        Skin::Cursor => {
            let idx = 11 * frame.width + if peak { 23 } else { 25 };
            frame.cells[idx] = Cell {
                glyph: if peak { '*' } else { '.' },
                ink: Ink::Effect,
                layer: Layer::Effect,
            };
        }
        Skin::Beetle => {
            // Both antenna tips lift, one settling a beat after the other.
            frame.cells.swap(6 * frame.width + 8, 5 * frame.width + 8);
            if peak {
                frame.cells.swap(6 * frame.width + 24, 5 * frame.width + 24);
            }
        }
        Skin::Night => {
            shift(8, 29, 34, false);
            if peak {
                shift(9, 28, 35, false);
            }
        }
        Skin::Stardust => {
            let idx = if peak {
                3 * frame.width + 16
            } else {
                4 * frame.width + 19
            };
            frame.cells[idx] = Cell {
                glyph: '*',
                ink: Ink::Effect,
                layer: Layer::Effect,
            };
            frame.cells[5 * frame.width + 16].glyph = if peak { '.' } else { '*' };
        }
    }
}

/// Keep the skin's own mouth and silhouette. Round eyes have a second
/// face-layer pixel above each pupil, which disappears as the lids close.
pub(super) fn set_eyes(frame: &mut Frame, glyph: char) {
    for row in frame.cells.chunks_exact_mut(frame.width) {
        let face = |cell: &atlas::Cell| cell.layer == Layer::Face;
        let Some(left) = row.iter().position(face) else {
            continue;
        };
        let right = row.iter().rposition(face).unwrap();
        let mark = if row[left].glyph == '#' { ' ' } else { glyph };
        row[left].glyph = mark;
        row[right].glyph = mark;
    }
}

/// The same action clock and work facts can be presented at three
/// resolutions. A grid change must never grant, retire or move a body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyGrid {
    Full,
    Compact,
    Mini,
}

impl BodyGrid {
    pub const ALL: [Self; 3] = [Self::Full, Self::Compact, Self::Mini];

    pub const fn dimensions(self) -> (usize, usize) {
        match self {
            Self::Full => (atlas::WIDTH, atlas::HEIGHT),
            Self::Compact => (super::COMPACT_COLS, super::COMPACT_ROWS),
            Self::Mini => (super::MINI_COLS, super::MINI_ROWS),
        }
    }

    fn legacy(compact: bool) -> Self {
        if compact {
            Self::Compact
        } else {
            Self::Full
        }
    }
}

pub fn sample_body(
    request: Request,
    work: Option<crate::TaskStatus>,
    compact: bool,
    local_calm_idle: bool,
) -> Option<Frame> {
    sample_grid(request, work, BodyGrid::legacy(compact), local_calm_idle)
}

/// Sample an owned resident at the active size. Only a negotiated neutral
/// Calm idle moves its blink onto the local clock. Explicit poses, including
/// an authored Blink in a Wave, always keep their own timing and label.
pub fn sample_grid(
    mut request: Request,
    work: Option<crate::TaskStatus>,
    grid: BodyGrid,
    local_calm_idle: bool,
) -> Option<Frame> {
    let renderer = match grid {
        BodyGrid::Full => super::sample_resident,
        BodyGrid::Compact => super::sample_compact,
        BodyGrid::Mini => super::sample_mini,
    };
    if !local_calm_idle
        || request.pose != Pose::Idle
        || request.mood != Mood::Neutral
        || request.motion != Motion::Calm
        || request.reduced_motion
    {
        return renderer(request, work);
    }
    // Leave the body, its mouth, and the accessible idle label in place.
    // Night runs at half speed. No separate particle timer for Stardust.
    let scale = if request.skin == Skin::Night { 2 } else { 1 };
    let cycle = 8_000 * scale;
    let close = 5_200 * scale;
    let open = close + 240 * scale;
    let t = request.elapsed_ms % cycle;
    request.motion = Motion::Static;
    let mut frame = renderer(request, work)?;
    let next = if t < close {
        close
    } else if t < open {
        set_eyes(&mut frame, '-');
        frame.frame_index = 1;
        open
    } else {
        cycle + close
    };
    frame.next_frame_in_ms = Some(next - t);
    Some(frame)
}

/// One frame per live body for hosts that repaint on unrelated terminal traffic.
/// Hosts still check residence and placement before every presentation.
#[derive(Default)]
pub struct LiveBody {
    current: Option<(Request, Option<crate::TaskStatus>, Frame)>,
    glyph_revision: u64,
    local_calm_idle: bool,
}

impl LiveBody {
    pub fn clear(&mut self) {
        if self.current.take().is_some() {
            self.glyph_revision = self.glyph_revision.wrapping_add(1);
        }
    }

    /// Invalidate a shaped body only when the grid, ink or skin changes.
    /// Label-only and deadline-only updates retain the same glyph layout.
    pub fn glyph_revision(&self) -> u64 {
        self.glyph_revision
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.current.as_ref().map(|(_, _, frame)| frame)
    }

    /// Reuse a held frame without allocating cells or rebuilding its label.
    /// The returned flag reports a change to the painted body or its label.
    pub fn update(&mut self, request: Request) -> bool {
        self.update_resident(request, None)
    }

    pub fn update_resident(&mut self, request: Request, work: Option<crate::TaskStatus>) -> bool {
        self.update_body(request, work, false, false)
    }

    pub fn update_compact(&mut self, request: Request, work: Option<crate::TaskStatus>) -> bool {
        self.update_body(request, work, true, false)
    }

    pub fn update_body(
        &mut self,
        request: Request,
        work: Option<crate::TaskStatus>,
        compact: bool,
        local_calm_idle: bool,
    ) -> bool {
        self.update_grid(request, work, BodyGrid::legacy(compact), local_calm_idle)
    }

    /// A resize or a fresh negotiation can change the grid or clock policy
    /// without changing the pose or its age. Invalidate even a static hold.
    pub fn update_grid(
        &mut self,
        request: Request,
        work: Option<crate::TaskStatus>,
        grid: BodyGrid,
        local_calm_idle: bool,
    ) -> bool {
        if !request.visible {
            let changed = self.current.is_some();
            self.clear();
            return changed;
        }
        if let Some((previous, old_work, frame)) = &mut self.current {
            let same_scene = Request {
                elapsed_ms: request.elapsed_ms,
                ..*previous
            } == request;
            if same_scene
                && self.local_calm_idle == local_calm_idle
                && *old_work == work
                && grid.dimensions() == (frame.width, frame.height)
                && request.elapsed_ms >= previous.elapsed_ms
            {
                let elapsed = request.elapsed_ms - previous.elapsed_ms;
                if frame.next_frame_in_ms.is_none_or(|ms| elapsed < ms) {
                    frame.next_frame_in_ms = frame.next_frame_in_ms.map(|ms| ms - elapsed);
                    *previous = request;
                    return false;
                }
            }
        }
        self.local_calm_idle = local_calm_idle;
        let Some(frame) = sample_grid(request, work, grid, local_calm_idle) else {
            let changed = self.current.is_some();
            self.clear();
            return changed;
        };
        let glyphs_changed = self.current.as_ref().is_none_or(|(previous, _, old)| {
            previous.skin != request.skin || old.width != frame.width || old.cells != frame.cells
        });
        let label_changed = self
            .frame()
            .is_none_or(|old| old.accessible_label != frame.accessible_label);
        if glyphs_changed {
            self.glyph_revision = self.glyph_revision.wrapping_add(1);
        }
        self.current = Some((request, work, frame));
        glyphs_changed || label_changed
    }
}
