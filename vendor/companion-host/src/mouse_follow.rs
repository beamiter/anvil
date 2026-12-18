//! Window-local motion for the *existing* resident. Only the stationary play
//! area is a geometry offer. Pointer samples never enter the transport.
use crate::{atlas::Motion, Rect};
use std::time::{Duration, Instant};

#[derive(Default, Debug)]
pub struct MouseFollow {
    enabled: bool,
    pointer: Option<(f64, f64)>,
    last: Option<(f64, f64, Instant)>,
    left: bool,
    stride: f64,
    deadline: Option<Instant>,
}

impl MouseFollow {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            ..Self::default()
        };
    }

    /// Observe motion without grabbing the pointer or requesting input focus.
    pub fn observe(&mut self, pointer: Option<(f64, f64)>) -> bool {
        let pointer = pointer.filter(|(x, y)| self.enabled && x.is_finite() && y.is_finite());
        let changed = self.pointer != pointer;
        self.pointer = pointer;
        if pointer.is_none() {
            self.park();
        }
        changed
    }

    pub fn pointer(&self) -> Option<(f64, f64)> {
        self.pointer
    }

    /// Check before offering a play area, even if residence is still pending.
    pub fn inside(&self, area: Rect) -> bool {
        area.valid()
            && self.pointer.is_some_and(|(x, y)| {
                x >= area.x && x < area.x + area.width && y >= area.y && y < area.y + area.height
            })
    }

    pub fn park(&mut self) {
        self.last = None;
        self.deadline = None;
        self.stride = 0.;
        self.left = false;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Paint a compact, pointer-transparent body only after normal host admission.
    /// Coordinates are logical pixels. Keep the gap on the same side until the
    /// edge forces a switch, with hysteresis to avoid dancing at the boundary.
    pub fn step(
        &mut self,
        now: Instant,
        area: Rect,
        (width, height): (f64, f64),
        motion: Motion,
    ) -> Option<Rect> {
        let (min_x, min_y) = (area.x.ceil(), area.y.ceil());
        let max_x = (area.x + area.width - width).floor();
        let max_y = (area.y + area.height - height).floor();
        if !self.inside(area) || !(width > 0. && height > 0. && min_x <= max_x && min_y <= max_y) {
            self.park();
            return None;
        }
        let (px, py) = self.pointer?;
        let gap = 14.;
        if px + gap > max_x && px - gap - width >= min_x {
            self.left = true;
        } else if px + gap + 24. <= max_x || px - gap - width < min_x {
            self.left = false;
        }
        let target_x = (if self.left {
            px - gap - width
        } else {
            px + gap
        })
        .clamp(min_x, max_x);
        let target_y = (py - height * 0.45).clamp(min_y, max_y);
        let mut x = target_x;
        let mut y = target_y;
        let mut lift = 0.;
        let settled = self.deadline.take().is_none();
        if let Some((old_x, old_y, at)) = self.last {
            let dt = now.saturating_duration_since(at).as_secs_f64();
            // The first event after a rest starts a fresh chase. Time spent
            // waiting for the user doesn't count as time spent travelling.
            let dt = if settled { dt.min(0.016) } else { dt };
            // Direct positioning for Static/reduced motion. Skip missed beats
            // after suspension instead of replaying the pointer's path.
            if motion != Motion::Static && dt < 0.5 {
                let lag = if motion == Motion::Full { 0.085 } else { 0.125 };
                let remaining = (-dt / lag).exp();
                let dx = (old_x - target_x) * remaining;
                let dy = (old_y - target_y) * remaining;
                if dx.hypot(dy) > 0.6 {
                    x = (target_x + dx).clamp(min_x, max_x);
                    y = (target_y + dy).clamp(min_y, max_y);
                    let full = motion == Motion::Full;
                    if full {
                        self.stride = (self.stride + (x - old_x).hypot(y - old_y)) % 52.;
                        lift = 3.
                            * (self.stride * std::f64::consts::PI / 52.).sin()
                            * (dx.hypot(dy) / 16.).min(1.);
                    }
                    self.deadline = Some(now + Duration::from_millis(if full { 16 } else { 32 }));
                }
            }
        }
        self.last = Some((x, y, now));
        Some(Rect {
            x: x.round(),
            y: (y - lift).round().max(min_y),
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 10.5,
        y: 20.,
        width: 600.,
        height: 350.,
    };
    const SIZE: (f64, f64) = (88., 62.);

    #[test]
    fn opt_in_chase_settles_and_stops_waking() {
        let mut walk = MouseFollow::default();
        let now = Instant::now();
        assert!(!walk.observe(Some((100., 90.))));
        assert!(!walk.inside(AREA));
        walk.set_enabled(true);
        assert!(walk.observe(Some((100., 90.))));
        let start = walk.step(now, AREA, SIZE, Motion::Full).unwrap();
        assert!(start.x > 100.);
        walk.observe(Some((400., 290.)));
        let mut t = now + Duration::from_millis(16);
        let mut r = walk.step(t, AREA, SIZE, Motion::Full).unwrap();
        assert!(r.x > start.x && r.x < 400. && r.y > start.y);
        while let Some(next) = walk.deadline() {
            assert!(next > t && next < now + Duration::from_secs(1));
            t = next;
            let last = r;
            r = walk.step(t, AREA, SIZE, Motion::Full).unwrap();
            assert!(r.x >= last.x && AREA.contains(r));
        }
        assert_eq!(r.x, 414.);
        walk.observe(Some((120., 70.)));
        let restart = walk
            .step(now + Duration::from_secs(10), AREA, SIZE, Motion::Full)
            .unwrap();
        assert!(restart.x < r.x && restart.x > 134.);
        walk.set_enabled(false);
        assert!(walk.step(t, AREA, SIZE, Motion::Full).is_none());
        assert!(walk.pointer().is_none());
    }

    #[test]
    fn edges_resize_departure_and_reduced_motion() {
        let mut walk = MouseFollow::default();
        walk.set_enabled(true);
        let now = Instant::now();
        walk.observe(Some((610., 369.)));
        let edge = walk.step(now, AREA, SIZE, Motion::Full).unwrap();
        assert!(AREA.contains(edge) && edge.x + edge.width < 610.);
        walk.observe(Some((12., 20.)));
        let small = Rect {
            width: 100.,
            height: 64.,
            ..AREA
        };
        assert!(small.contains(walk.step(now, small, SIZE, Motion::Calm).unwrap()));
        assert!(walk.deadline().is_some());
        assert_eq!(walk.step(now, AREA, SIZE, Motion::Static).unwrap().x, 26.);
        assert!(walk.deadline().is_none());
        assert!(walk.step(now, AREA, (999., 62.), Motion::Full).is_none());
        for p in [Some((9., 20.)), Some((f64::NAN, 40.)), None] {
            walk.observe(p);
            assert!(walk.step(now, AREA, SIZE, Motion::Full).is_none());
            assert!(walk.deadline().is_none());
        }
    }
}
