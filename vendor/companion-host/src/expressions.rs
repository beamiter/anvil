//! Authored ASCII performances for the local expression picker.
use crate::atlas::{self, Mood, Motion, Pose, Skin};
use std::time::Duration;

pub const COLS: usize = 72;
pub const ROWS: usize = 27;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expression {
    Happy,
    Angry,
    Quiet,
    Sleepy,
}

impl Expression {
    pub const ALL: [Self; 4] = [Self::Happy, Self::Angry, Self::Quiet, Self::Sleepy];

    pub fn key(self) -> &'static str {
        match self {
            Self::Happy => "happy",
            Self::Angry => "angry",
            Self::Quiet => "quiet",
            Self::Sleepy => "sleepy",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Happy => "Happy dance",
            Self::Angry => "Angry stomp",
            Self::Quiet => "Quiet",
            Self::Sleepy => "Sleep",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|expression| expression.key() == key)
    }
}

#[derive(Debug)]
pub struct StageFrame {
    /// A fixed-size grid of printable single-cell ASCII glyphs.
    pub art: String,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
}

#[derive(Debug)]
pub struct Performance {
    expression: Expression,
    skin: Skin,
    motion: Motion,
    high_contrast: bool,
}

impl Performance {
    pub fn new(expression: Expression, skin: Skin, motion: Motion, high_contrast: bool) -> Self {
        Self {
            expression,
            skin,
            motion,
            high_contrast,
        }
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(match self.expression {
            Expression::Happy => DANCE.len() as u64 * BEAT_MS,
            Expression::Angry => STOMP.len() as u64 * BEAT_MS,
            Expression::Quiet => 4_500,
            Expression::Sleepy => 5_600,
        })
    }

    pub fn frame_interval(&self) -> Option<Duration> {
        let ms = match (self.motion, self.expression) {
            (Motion::Static, _) => return None,
            (Motion::Calm, Expression::Quiet | Expression::Sleepy) => 400,
            (Motion::Calm, _) => 200,
            (Motion::Full, Expression::Quiet | Expression::Sleepy) => 200,
            (Motion::Full, _) => 80,
        };
        Some(Duration::from_millis(ms))
    }

    /// Sample the stage at elapsed monotonic time. Skipped frames need no replay.
    pub fn sample(&self, elapsed: Duration) -> Option<StageFrame> {
        if elapsed >= self.duration() {
            return None;
        }
        let ms = if self.motion == Motion::Static {
            0
        } else {
            elapsed.as_millis() as u64
        };
        let mut stage = Stage::new();
        let (pose, mood, x, feet, phase) = match self.expression {
            Expression::Happy => {
                let beat = (ms / BEAT_MS) as usize;
                let (pose, x, lift) = DANCE[beat];
                let travel = if self.motion == Motion::Full {
                    x
                } else {
                    x / 5
                };
                stage.dance(beat, travel, self.motion == Motion::Full);
                (
                    pose,
                    Mood::Happy,
                    travel,
                    if self.motion == Motion::Full {
                        20 - lift
                    } else {
                        20
                    },
                    ms % BEAT_MS,
                )
            }
            Expression::Angry => {
                let beat = (ms / BEAT_MS) as usize;
                let (pose, x, lift) = STOMP[beat];
                let travel = if self.motion == Motion::Full { x } else { 0 };
                stage.stomp(beat, travel, self.motion == Motion::Full);
                (
                    pose,
                    Mood::Angry,
                    travel,
                    if self.motion == Motion::Full {
                        19 - lift
                    } else {
                        19
                    },
                    ms % BEAT_MS,
                )
            }
            Expression::Quiet => {
                let blink = (1_600..2_000).contains(&ms) || (3_600..4_000).contains(&ms);
                stage.quiet(ms / 800);
                (
                    if blink { Pose::Blink } else { Pose::Sit },
                    Mood::Neutral,
                    0,
                    21,
                    0,
                )
            }
            Expression::Sleepy => {
                let phase = (ms / 600 % 5) as isize;
                stage.sleep(phase);
                (Pose::CurlUp, Mood::Sleepy, 0, 19, 0)
            }
        };

        let mut request = atlas::Request::new(self.skin, pose);
        // The stage timeline owns placement and cadence. Sample a stable atlas
        // pose for gentle motion and for the authored sleep and blink holds.
        request.motion = if self.motion == Motion::Full
            && matches!(self.expression, Expression::Happy | Expression::Angry)
        {
            Motion::Full
        } else {
            Motion::Static
        };
        request.mood = mood;
        request.elapsed_ms = phase;
        let body = atlas::sample(request)?;
        stage.actor(&body, x, feet);

        let (mut foreground, mut background) = match self.expression {
            Expression::Happy => ([255, 226, 141], [16, 19, 37]),
            Expression::Angry => ([255, 170, 149], [35, 14, 25]),
            Expression::Quiet => ([174, 234, 212], [12, 27, 29]),
            Expression::Sleepy => ([204, 205, 255], [16, 17, 40]),
        };
        if self.high_contrast {
            foreground = [255, 255, 255];
            background = [0, 0, 0];
        }
        Some(StageFrame {
            art: stage.into_art(),
            foreground,
            background,
        })
    }
}

// Position and height are offsets in character cells.
const BEAT_MS: u64 = 400;
const DANCE: [(Pose, isize, isize); 12] = [
    (Pose::CelebrateBriefly, -13, 0),
    (Pose::Walk, -11, 1),
    (Pose::Stretch, -7, 3),
    (Pose::Walk, -2, 1),
    (Pose::CelebrateBriefly, 4, 4),
    (Pose::Walk, 9, 1),
    (Pose::Stretch, 13, 2),
    (Pose::Walk, 10, 1),
    (Pose::CelebrateBriefly, 5, 4),
    (Pose::Walk, 1, 1),
    (Pose::Stretch, -3, 2),
    (Pose::Sit, 0, 0),
];

const STOMP: [(Pose, isize, isize); 10] = [
    (Pose::Idle, 0, 0),
    (Pose::Stretch, -4, 2),
    (Pose::Sit, -8, 0),
    (Pose::Walk, -4, 1),
    (Pose::Stretch, 4, 2),
    (Pose::Sit, 8, 0),
    (Pose::Walk, 4, 1),
    (Pose::Stretch, 0, 3),
    (Pose::Sit, 0, 0),
    (Pose::Idle, 0, 0),
];

struct Stage([[u8; COLS]; ROWS]);

impl Stage {
    fn new() -> Self {
        Self([[b' '; COLS]; ROWS])
    }

    fn text(&mut self, x: isize, y: isize, text: &str) {
        let Some(row) = self.0.get_mut(y as usize) else {
            return;
        };
        for (i, glyph) in text.bytes().enumerate() {
            if let Some(cell) = row.get_mut((x + i as isize) as usize) {
                *cell = glyph;
            }
        }
    }

    fn actor(&mut self, body: &atlas::Frame, x: isize, feet: isize) {
        let left = (COLS - atlas::WIDTH) as isize / 2 + x;
        let rows = body.cells.chunks_exact(body.width);
        let visible = |cell: &atlas::Cell| cell.glyph != ' ' && cell.layer != atlas::Layer::Effect;
        let Some(last_row) = rows.clone().rposition(|row| row.iter().any(visible)) else {
            return;
        };
        let top = feet - last_row as isize;
        for (row, cells) in rows.enumerate() {
            let Some(line) = self.0.get_mut((top + row as isize) as usize) else {
                continue;
            };
            for (col, cell) in cells.iter().enumerate() {
                // Choreography uses one consistent set of stage effects for all skins.
                if visible(cell) {
                    line[(left + col as isize) as usize] = cell.glyph as u8;
                }
            }
        }
    }

    fn dance(&mut self, beat: usize, travel: isize, full: bool) {
        let shift = if full { (beat % 4) as isize } else { 0 };
        for (x, y, note) in [(5, 6, "o'"), (19, 2, "o/"), (51, 3, "o'"), (64, 8, "o/")] {
            self.text(x, y + shift, note);
        }
        for (x, y) in [(9, 15), (28, 4), (44, 6), (60, 13)] {
            self.text(x + shift, y, "+");
        }
        self.text(
            8,
            22,
            ".------------------------------------------------------.",
        );
        self.text(29 + travel, 21, ".._.._.._..");
        self.text(12, 24, "'--'");
        self.text(56, 24, "'--'");
    }

    fn stomp(&mut self, beat: usize, travel: isize, full: bool) {
        let impact = beat % 3 == 2;
        let offset = if full && impact { 2 } else { 0 };
        self.text(9 - offset, 6, "\\ !");
        self.text(60 + offset, 6, "! /");
        self.text(12 - offset, 8, ">>");
        self.text(58 + offset, 8, "<<");
        self.text(33 + travel, 5, "! !");
        self.text(
            6,
            22,
            "-------^------------------v-------^-----------------------",
        );
        if impact {
            self.text(23 + travel, 20, "\\\\   \\  |  /   //");
            self.text(29 + travel, 23, "<==  *  ==>");
        } else {
            self.text(30 + travel, 21, "_.._.._..");
        }
    }

    fn quiet(&mut self, phase: u64) {
        self.text(10, 17, "~ ~");
        self.text(59, 16, "~ ~");
        self.text(
            9,
            22,
            "___________._________________________.______________",
        );
        self.text(13 + (phase % 3) as isize, 20, ".");
        self.text(53 - (phase % 3) as isize, 20, ".");
    }

    fn sleep(&mut self, phase: isize) {
        self.text(10, 5, ".");
        self.text(16, 9, "+");
        self.text(56, 6, " .-.");
        self.text(56, 7, "(  _)");
        self.text(57, 8, "'-'");
        self.text(47 + phase, 11 - phase, "z");
        self.text(48 + phase, 8 - phase, "Z");
        self.text(23, 20, "(________________________)");
        self.text(24, 21, " '----------------------'");
    }

    fn into_art(self) -> String {
        let mut art = String::with_capacity(ROWS * (COLS + 1) - 1);
        for (i, row) in self.0.into_iter().enumerate() {
            if i != 0 {
                art.push('\n');
            }
            art.extend(row.into_iter().map(char::from));
        }
        art
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_skin_and_expression_fits_the_stage_at_every_update() {
        for expression in Expression::ALL {
            assert_eq!(Expression::from_key(expression.key()), Some(expression));
            for skin in Skin::ALL {
                for motion in [Motion::Full, Motion::Calm, Motion::Static] {
                    let performance = Performance::new(expression, skin, motion, false);
                    let interval = performance
                        .frame_interval()
                        .unwrap_or(performance.duration());
                    let initial = performance.sample(Duration::ZERO).unwrap();
                    let mut elapsed = Duration::ZERO;
                    let mut changed = false;
                    while elapsed < performance.duration() {
                        let art = performance.sample(elapsed).unwrap().art;
                        assert_eq!(art.lines().count(), ROWS);
                        assert!(art.lines().all(|line| line.len() == COLS
                            && line.bytes().all(|byte| (b' '..=b'~').contains(&byte))));
                        changed |= art != initial.art;
                        elapsed += interval;
                    }
                    assert_eq!(changed, motion != Motion::Static, "{expression:?} {skin:?}");
                    assert!(performance.sample(performance.duration()).is_none());
                    assert!(performance.sample(Duration::MAX).is_none());
                    if motion == Motion::Static {
                        assert_eq!(performance.sample(interval / 2).unwrap().art, initial.art);
                    }
                }
            }
        }
    }

    #[test]
    fn the_dance_travels_and_each_mood_has_distinct_stage_effects() {
        let art = |expression, ms| {
            Performance::new(expression, Skin::Cat, Motion::Full, false)
                .sample(Duration::from_millis(ms))
                .unwrap()
                .art
        };
        let smile_column = |frame: &str| frame.find("^  w  ^").unwrap() % (COLS + 1);
        let left = smile_column(&art(Expression::Happy, 400));
        let right = smile_column(&art(Expression::Happy, 2000));
        assert!(right >= left + 16);
        assert!(!art(Expression::Angry, 400).contains("<==  *  ==>"));
        let impact = art(Expression::Angry, 800);
        assert!(impact.contains(">  ^  <") && impact.contains("<==  *  ==>"));
        assert!(art(Expression::Quiet, 1600).contains("-  w  -"));
        let sleep = art(Expression::Sleepy, 400);
        assert!(sleep.contains("-  w  -") && sleep.contains('Z'));
    }
}
