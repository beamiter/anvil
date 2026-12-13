//! Local ASCII animation. Only an explicit expression selection opens a stage.
mod compact;
mod live;
mod mini;
mod playback;
mod scenery;
mod sky;
mod work;
pub use compact::{sample_compact, COMPACT_COLS, COMPACT_ROWS};
pub use live::{sample_body, sample_grid, sample_live, BodyGrid, LiveBody};
pub use mini::{sample_mini, MINI_COLS, MINI_ROWS};
pub use playback::Playback;
pub use work::{display_label, sample_resident, work_label};

use crate::atlas::{self, Direction, Ink, Mood, Motion, Pose, Skin};
use std::time::Duration;

pub const COLS: usize = 72;
pub const ROWS: usize = 27;
type Color = [u8; 3];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Size {
    Wide,
    Compact,
}

impl Size {
    // Below an 11 px font the full stage loses detail. Keep all of Eva
    // and recompose the scenery instead of cropping a moving 72-cell grid.
    fn fit(width: f32, height: f32) -> Self {
        if width >= COLS as f32 * 0.62 * 11.0 && height >= ROWS as f32 * 1.2 * 11.0 {
            Self::Wide
        } else {
            Self::Compact
        }
    }

    fn dimensions(self) -> (usize, usize) {
        match self {
            Self::Wide => (COLS, ROWS),
            Self::Compact => (44, 20),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expression {
    Happy,
    Angry,
    Quiet,
    Sleepy,
    Curious,
    Affectionate,
    Surprised,
    Shy,
    PaperPlane,
    RainShelter,
}

impl Expression {
    pub const ALL: [Self; 10] = [
        Self::Happy,
        Self::Angry,
        Self::Quiet,
        Self::Sleepy,
        Self::Curious,
        Self::Affectionate,
        Self::Surprised,
        Self::Shy,
        Self::PaperPlane,
        Self::RainShelter,
    ];

    fn mood(self) -> Mood {
        match self {
            Self::Happy => Mood::Happy,
            Self::Angry => Mood::Angry,
            Self::Quiet | Self::RainShelter => Mood::Neutral,
            Self::Sleepy => Mood::Sleepy,
            Self::Curious | Self::PaperPlane => Mood::Curious,
            Self::Affectionate => Mood::Affectionate,
            Self::Surprised => Mood::Surprised,
            Self::Shy => Mood::Shy,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::PaperPlane => "paper_plane",
            Self::RainShelter => "rain_shelter",
            _ => self.mood().key(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Happy => "Happy dance",
            Self::Angry => "Angry stomp",
            Self::Quiet => "Quiet",
            Self::Sleepy => "Sleep",
            Self::Curious => "Firefly chase",
            Self::Affectionate => "Send love",
            Self::Surprised => "Star shower",
            Self::Shy => "Peekaboo",
            Self::PaperPlane => "Paper plane",
            Self::RainShelter => "Rain shelter",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == key)
    }

    fn colors(self) -> (Color, Color) {
        match self {
            Self::Happy => ([255, 226, 141], [16, 19, 37]),
            Self::Angry => ([255, 170, 149], [35, 14, 25]),
            Self::Quiet => ([174, 234, 212], [12, 27, 29]),
            Self::Sleepy => ([204, 205, 255], [16, 17, 40]),
            Self::Curious => ([221, 255, 135], [10, 26, 34]),
            Self::Affectionate => ([255, 147, 191], [38, 16, 37]),
            Self::Surprised => ([255, 219, 130], [16, 21, 50]),
            Self::Shy => ([223, 179, 255], [32, 20, 43]),
            Self::PaperPlane => ([255, 241, 198], [13, 31, 57]),
            Self::RainShelter => ([255, 193, 109], [12, 28, 42]),
        }
    }
}

#[derive(Debug)]
pub struct StageFrame {
    /// Plain-text fallback, including padding to the fixed character grid.
    pub art: String,
    pub foreground: Color,
    pub background: Color,
    inks: Box<[[Ink; COLS]; ROWS]>,
    palette: atlas::Palette,
    size: Size,
}

impl StageFrame {
    pub fn cols(&self) -> usize {
        self.size.dimensions().0
    }

    pub fn height(&self) -> usize {
        self.size.dimensions().1
    }

    /// Adjacent cells of one color, with spaces included for exact layout.
    /// Borrow directly from the plain-text grid. No per-cell string allocation.
    pub fn rows(&self) -> impl Iterator<Item = impl Iterator<Item = (&str, Color)>> {
        self.art
            .lines()
            .zip(self.inks.iter())
            .map(move |(line, inks)| {
                let mut col = 0;
                std::iter::from_fn(move || {
                    if col == line.len() {
                        return None;
                    }
                    let start = col;
                    while col + 1 < line.len() && line.as_bytes()[col] == b' ' {
                        col += 1;
                    }
                    let color = self.palette.color(inks[col]);
                    col += 1;
                    while col < line.len()
                        && (line.as_bytes()[col] == b' ' || self.palette.color(inks[col]) == color)
                    {
                        col += 1;
                    }
                    Some((&line[start..col], color))
                })
            })
    }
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
            Expression::Sleepy | Expression::RainShelter => 5_600,
            Expression::PaperPlane => 6_000,
            Expression::Curious | Expression::Surprised => 4_800,
            Expression::Affectionate | Expression::Shy => 4_000,
        })
    }

    /// Shortest timeline step. Hosts should schedule with next_wake to avoid drift.
    pub fn frame_interval(&self) -> Option<Duration> {
        let ms = match (self.motion, self.expression) {
            (Motion::Static, _) => return None,
            (Motion::Calm, Expression::PaperPlane) | (_, Expression::Sleepy) => 600,
            (Motion::Calm, Expression::RainShelter) => 700,
            (Motion::Full, Expression::PaperPlane) => 120,
            (Motion::Full, Expression::RainShelter) => 160,
            (_, Expression::Quiet) | (Motion::Calm, _) => BEAT_MS,
            (_, Expression::Happy | Expression::Angry) => 80,
            (_, Expression::Shy) => 200,
            _ => 100,
        };
        Some(Duration::from_millis(ms))
    }

    /// Delay to the next visually distinct step or expiry. Scan only the
    /// short local track. No intermediate frames are rendered or replayed.
    pub fn next_wake(&self, elapsed: Duration) -> Option<Duration> {
        let end = self.duration();
        if elapsed >= end {
            return None;
        }
        let Some(step) = self.frame_interval() else {
            return Some(end - elapsed);
        };
        let interval = step.as_millis() as u64;
        let at = elapsed.as_millis() as u64 / interval * interval;
        let current = self.cue(at);
        let mut next = at + interval;
        while next < end.as_millis() as u64 && self.cue(next) == current {
            next += interval;
        }
        Some(Duration::from_millis(next).min(end) - elapsed)
    }

    // Integer-cell interpolation can leave multiple samples on the same
    // pixel. Schedule and render from the same pose and scenery parameters.
    fn cue(&self, ms: u64) -> Cue {
        let full = self.motion == Motion::Full;
        match self.expression {
            Expression::Happy | Expression::Angry => {
                let track: &[_] = if self.expression == Expression::Happy {
                    &DANCE
                } else {
                    &STOMP
                };
                let beat = (ms / BEAT_MS) as usize;
                let (_, x, lift) = track[beat];
                let (_, end, height) = track[(beat + 1).min(track.len() - 1)];
                let phase = (ms % BEAT_MS) as isize;
                let tween = |a: isize, b: isize| {
                    if full {
                        a + (b - a) * phase / BEAT_MS as isize
                    } else {
                        0
                    }
                };
                Cue::Step {
                    beat,
                    travel: tween(x, end),
                    rise: tween(lift, height),
                }
            }
            Expression::Quiet => Cue::Quiet {
                ripples: ms / 800,
                blink: (1_600..2_000).contains(&ms) || (3_600..4_000).contains(&ms),
            },
            Expression::Sleepy => Cue::Sleep((ms / 600 % 5) as isize),
            Expression::Curious => {
                let phase = 12 - (ms as isize / 100 % 24 - 12).abs();
                Cue::Chase {
                    side: if ms < 2400 { -1 } else { 1 },
                    distance: if full { phase } else { 0 },
                    reach: phase >= 9,
                }
            }
            Expression::Affectionate => Cue::Hearts(ms),
            Expression::Surprised => Cue::Stars(ms),
            Expression::PaperPlane => Cue::Flight(ms / if full { 120 } else { 600 }),
            Expression::RainShelter => Cue::Rain(ms / if full { 160 } else { 700 }),
            Expression::Shy => {
                let t = (ms / 200) as isize;
                let pose = match t % 10 {
                    2..=5 => Pose::Peek,
                    6 => Pose::Blink,
                    _ => Pose::Sit,
                };
                Cue::Peek {
                    side: if t >= 10 && (full || pose == Pose::Peek) {
                        -1
                    } else {
                        1
                    },
                    sway: if full { (t % 10 - 5).abs() } else { 0 },
                    pose,
                }
            }
        }
    }

    pub fn sample(&self, elapsed: Duration) -> Option<StageFrame> {
        if elapsed >= self.duration() {
            return None;
        }
        self.render(self.cue_at(elapsed), Size::Wide)
    }

    fn cue_at(&self, elapsed: Duration) -> Cue {
        let ms = match self.frame_interval() {
            Some(step) => (elapsed.as_millis() / step.as_millis() * step.as_millis()) as u64,
            None => 0,
        };
        self.cue(ms)
    }

    fn render(&self, cue: Cue, size: Size) -> Option<StageFrame> {
        let mut stage = Stage::new(size);
        let full = self.motion == Motion::Full;
        let (pose, x, feet) = match cue {
            Cue::Step { beat, travel, rise } => {
                if self.expression == Expression::Happy {
                    stage.dance(beat, travel, full);
                    (DANCE[beat].0, travel, 20 - rise)
                } else {
                    stage.stomp(beat, travel, full);
                    (STOMP[beat].0, travel, 19 - rise)
                }
            }
            Cue::Quiet { ripples, .. } => {
                stage.quiet(ripples);
                (Pose::Sit, 0, 21)
            }
            Cue::Sleep(phase) => {
                stage.sleep(phase);
                (Pose::CurlUp, 0, 19)
            }
            Cue::Chase {
                side,
                distance,
                reach,
            } => {
                stage.fireflies(side, distance, full);
                (
                    if reach { Pose::Stretch } else { Pose::LookAt },
                    side * distance / 2,
                    21,
                )
            }
            Cue::Flight(t) => stage.flight(t, full),
            Cue::Rain(t) => stage.rain(t, full),
            Cue::Hearts(t) => stage.hearts(t, full),
            Cue::Stars(t) => stage.stars(t, full),
            Cue::Peek { side, sway, pose } => {
                stage.peek(sway, pose);
                (pose, if full { side * (sway * 2 - 5) } else { 0 }, 21)
            }
        };
        let mut request = atlas::Request::new(self.skin, pose);
        request.motion = Motion::Static;
        request.mood = self.expression.mood();
        if matches!(
            cue,
            Cue::Chase { side: -1, .. } | Cue::Peek { side: -1, .. }
        ) || matches!(cue, Cue::Flight(t) if full && sky::plane_position(t) < 12)
        {
            request.direction = Direction::Left;
        }
        let mut body = atlas::sample(request)?;
        if matches!(cue, Cue::Quiet { blink: true, .. })
            || matches!(cue, Cue::Rain(t) if full && (t == 7 || t == 23))
        {
            live::set_eyes(&mut body, '-');
        }
        let (x, feet) = match size {
            Size::Wide => (x, feet),
            Size::Compact => {
                let ground = match self.expression {
                    Expression::Happy => 20,
                    Expression::Angry | Expression::Sleepy => 19,
                    Expression::Surprised => 22,
                    _ => 21,
                };
                (x / 3, 17 - (ground - feet).min(3))
            }
        };
        stage.actor(&body, x, feet);
        stage.finish(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cue {
    Step {
        beat: usize,
        travel: isize,
        rise: isize,
    },
    Quiet {
        ripples: u64,
        blink: bool,
    },
    Sleep(isize),
    Chase {
        side: isize,
        distance: isize,
        reach: bool,
    },
    Flight(u64),
    Rain(u64),
    Hearts(u64),
    Stars(u64),
    Peek {
        side: isize,
        sway: isize,
        pose: Pose,
    },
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

struct Stage {
    size: Size,
    glyphs: [[u8; COLS]; ROWS],
    inks: Box<[[Ink; COLS]; ROWS]>,
}

impl Stage {
    fn new(size: Size) -> Self {
        Self {
            size,
            glyphs: [[b' '; COLS]; ROWS],
            inks: Box::new([[Ink::Effect; COLS]; ROWS]),
        }
    }

    fn actor(&mut self, body: &atlas::Frame, x: isize, feet: isize) {
        let (cols, height) = self.size.dimensions();
        let left = (cols - body.width) as isize / 2 + x;
        let rows = body.cells.chunks_exact(body.width);
        let visible = |cell: &atlas::Cell| cell.glyph != ' ' && cell.layer != atlas::Layer::Effect;
        let Some(last_row) = rows.clone().rposition(|row| row.iter().any(visible)) else {
            return;
        };
        let top = feet - last_row as isize;
        for (row, cells) in rows.enumerate() {
            let y = (top + row as isize) as usize;
            let Some(first) = cells.iter().position(visible) else {
                continue;
            };
            let last = cells.iter().rposition(visible).unwrap();
            // Mask scenery behind the body, including the empty space around the face.
            for (col, cell) in cells.iter().enumerate().take(last + 1).skip(first) {
                let x = (left + col as isize) as usize;
                debug_assert!(x < cols && y < height, "body outside stage at {x},{y}");
                self.glyphs[y][x] = if visible(cell) {
                    cell.glyph as u8
                } else {
                    b' '
                };
                self.inks[y][x] = cell.ink;
            }
        }
    }

    fn finish(self, performance: &Performance) -> Option<StageFrame> {
        let (mut foreground, mut background) = performance.expression.colors();
        let mut palette = performance.skin.palette(false);
        // Lift dark contours against the night sky without losing skin identity.
        for color in &mut palette.colors {
            for channel in color {
                *channel += (255 - *channel) / 4;
            }
        }
        palette.colors[Ink::Effect as usize] = foreground;
        palette.colors[Ink::Dim as usize] = match performance.expression {
            Expression::PaperPlane => [120, 171, 223],
            Expression::RainShelter => [123, 182, 212],
            _ => foreground.map(|c| c / 2 + 24),
        };
        if performance.high_contrast {
            foreground = [255; 3];
            background = [0; 3];
            palette.colors.fill(foreground);
        }
        let (cols, height) = self.size.dimensions();
        let mut art = Vec::with_capacity(height * (cols + 1) - 1);
        for (i, row) in self.glyphs[..height].iter().enumerate() {
            if i > 0 {
                art.push(b'\n');
            }
            art.extend_from_slice(&row[..cols]);
        }
        Some(StageFrame {
            art: String::from_utf8(art).ok()?,
            foreground,
            background,
            inks: self.inks,
            palette,
            size: self.size,
        })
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
