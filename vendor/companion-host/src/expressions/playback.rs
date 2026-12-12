//! One immutable rendered frame per open stage. Repaints and small resizes
//! can borrow the same ASCII and palette without touching the atlas.
use super::{Cue, Expression, Motion, Performance, Size, Skin, StageFrame};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

#[derive(Debug)]
pub struct Playback(Mutex<State>);

#[derive(Debug)]
struct State {
    show: Performance,
    last: Option<(Motion, Cue, Arc<StageFrame>)>,
    frozen: Option<Cue>,
}

impl Playback {
    pub fn new(expression: Expression, skin: Skin, motion: Motion, high_contrast: bool) -> Self {
        Self(Mutex::new(State {
            show: Performance::new(expression, skin, motion, high_contrast),
            last: None,
            frozen: None,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("Eva playback state")
    }

    pub fn duration(&self) -> Duration {
        self.state().show.duration()
    }

    pub fn background(&self) -> [u8; 3] {
        let state = self.state();
        if state.show.high_contrast {
            [0; 3]
        } else {
            state.show.expression.colors().1
        }
    }

    /// A reduction applies immediately. Never restart or speed up a playing
    /// scene. Freezing retains the last *painted* pose, even after resizing.
    pub fn restrict_motion(&self, limit: Motion) -> bool {
        let mut state = self.state();
        if state.frozen.is_some() {
            return false;
        }
        match (state.show.motion, limit) {
            (Motion::Static, _) | (_, Motion::Full) | (Motion::Calm, Motion::Calm) => false,
            (_, Motion::Static) => {
                if let Some((motion, cue, _)) = state.last.as_ref() {
                    // A second reduction may arrive before the queued Calm
                    // repaint. The source pose still uses the previous motion.
                    let (motion, cue) = (*motion, *cue);
                    state.show.motion = motion;
                    state.frozen = Some(cue);
                } else {
                    state.show.motion = Motion::Static;
                }
                true
            }
            (Motion::Full, Motion::Calm) => {
                state.show.motion = Motion::Calm;
                true
            }
        }
    }

    pub fn next_wake(&self, elapsed: Duration) -> Option<Duration> {
        let state = self.state();
        if state.frozen.is_some() {
            return state
                .show
                .duration()
                .checked_sub(elapsed)
                .filter(|d| !d.is_zero());
        }
        state.show.next_wake(elapsed)
    }

    /// Dimensions are the available content rectangle in logical pixels.
    /// Only switching grid sizes invalidates a held frame on window resize.
    pub fn frame_for(&self, elapsed: Duration, width: f32, height: f32) -> Option<Arc<StageFrame>> {
        let mut state = self.state();
        if elapsed >= state.show.duration() {
            return None;
        }
        let size = Size::fit(width, height);
        let cue = state.frozen.unwrap_or_else(|| state.show.cue_at(elapsed));
        if let Some((motion, previous, frame)) = &state.last {
            if *motion == state.show.motion && cue == *previous && size == frame.size {
                return Some(Arc::clone(frame));
            }
        }
        let frame = Arc::new(state.show.render(cue, size)?);
        state.last = Some((state.show.motion, cue, Arc::clone(&frame)));
        Some(frame)
    }
}
