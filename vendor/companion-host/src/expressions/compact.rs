//! Small resident artwork with the same semantic pose and clock as the body.
//! Row zero is reserved for task facts. No cell comes from terminal content.
use super::{
    live::{idle_beat, set_eyes, Beat},
    work::{resident_label, settle_guard, work_badge},
};
use crate::{
    atlas::{Cell, Direction, Frame, Ink, Layer, Mood, Motion, Pose, Request, Skin},
    TaskStatus,
};

pub const COMPACT_COLS: usize = 16;
pub const COMPACT_ROWS: usize = 6;

// Each @@@@@ marks a five-cell face. Leave two cells on both sides for
// movement, voice, and short, skin-specific gestures.
fn portrait(skin: Skin) -> [&'static str; 5] {
    match skin {
        Skin::Cat => [
            r"  /\   /\",
            r" /  '-'  \",
            "(  @@@@@  )",
            r" \_     _/ )",
            "  (__)_(__)'",
        ],
        Skin::Fox => [
            r" /\     /\",
            r"/..'---'..\",
            r"\  @@@@@  /",
            r" '._ v _.' /",
            r"   /_V_\_.'",
        ],
        Skin::Robot => [
            "     o",
            "  .==|==.",
            "[| @@@@@ |]",
            "  '==+=='",
            "   [_] [_]",
        ],
        Skin::Ghost => [
            "   .----.",
            " .'      '.",
            "(  @@@@@  )",
            r"/|       |\",
            " '._/\\_.'",
        ],
        Skin::Cursor => [
            r"   |\",
            r"   | '---.",
            "  [@@@@@  >",
            r"   |  .--'",
            r"   |_/ \\",
        ],
        Skin::Beetle => [
            r" o.     .o",
            r"  \.___./",
            r"/| @@@@@ |\",
            r"\|==|:|==|/",
            " o-'   '-o",
        ],
        Skin::Night => [
            r"  /\   /\  .",
            r" /::'-'::\",
            "|  @@@@@  |",
            r" \_     _/ )",
            "  (_)~(_)_'",
        ],
        Skin::Stardust => [
            "     *",
            "   .-^-.",
            "*( @@@@@ )*",
            r"  \ . . /",
            "   '-*-'",
        ],
    }
}

/// Lower the head into the paws or chassis without shrinking the face.
fn tucked(skin: Skin) -> [&'static str; 5] {
    match skin {
        Skin::Cat => [
            "",
            r"   /\_/\",
            r" .(@@@@@)_.",
            r"/ (_____)  )",
            "'---------'",
        ],
        Skin::Fox => [
            "",
            r"  /\   /\",
            r" / @@@@@ \",
            r"(..'---'.. )",
            " '--------'",
        ],
        Skin::Robot => ["", "    .o.", "[| @@@@@ |]", r" \=======/", "  '-----'"],
        Skin::Ghost => ["", "   .---.", " .'@@@@@'.", "(  .   .  )", " '-._._.-'"],
        Skin::Cursor => ["", r"  |\___", "  |@@@@@'->", "  |  .---'", r"  |_/"],
        Skin::Beetle => ["", "  o.___.o", "[| @@@@@ |]", r" \==|:|==/", "  o-----o"],
        Skin::Night => ["", r"  /\___/\", r" /:@@@@@:\", "(  .---._ )", " '--.___.'"],
        Skin::Stardust => ["", "    .+.", " *(@@@@@)*", r"  \ . . /", "   '---'"],
    }
}

fn pose_phase(r: Request) -> (usize, Option<u64>) {
    if r.pose == Pose::LookAt || (r.pose == Pose::Retreat && r.motion == Motion::Calm) {
        return (0, None);
    }
    let durations = r.pose.durations();
    if r.reduced_motion || r.motion == Motion::Static {
        return (
            match r.pose {
                Pose::Blink | Pose::Stretch | Pose::CelebrateBriefly => 1,
                Pose::Walk => 2,
                Pose::Sit | Pose::CurlUp | Pose::Retreat => durations.len() - 1,
                _ => 0,
            },
            None,
        );
    }
    let scale =
        if r.skin == Skin::Night { 2 } else { 1 } * if r.motion == Motion::Calm { 2 } else { 1 };
    let cycle = durations.iter().sum::<u64>() * scale;
    let mut t = if r.pose.is_looping() {
        r.elapsed_ms % cycle
    } else {
        r.elapsed_ms
    };
    for (i, &length) in durations.iter().enumerate() {
        if t < length * scale {
            // Once the lids reopen or the paws settle, the last hold is
            // already the final drawing. Do not wake to paint it twice.
            let last = !r.pose.is_looping()
                && (i + 1 == durations.len()
                    || (r.pose == Pose::Blink && i >= 2)
                    || (r.pose == Pose::Sit && i >= 1));
            return (i, (!last).then_some(length * scale - t));
        }
        t -= length * scale;
    }
    (
        match r.pose {
            Pose::Blink => 2,
            Pose::Sit => 1,
            _ => durations.len() - 1,
        },
        None,
    )
}

/// Move the eyes of a portrait independently of its mouth. A fox keeps
/// its muzzle and a robot keeps its grille when they glance or blink.
fn neutral(skin: Skin) -> &'static str {
    match skin {
        Skin::Cat => "o w o",
        Skin::Fox => "> x <",
        Skin::Robot => "^ _ ^",
        Skin::Ghost => "o u o",
        Skin::Cursor => "^ v ^",
        Skin::Beetle => "o v o",
        Skin::Night => "= w =",
        Skin::Stardust => "o . o",
    }
}

fn face(r: Request, index: usize) -> &'static str {
    match r.pose {
        Pose::LookAt | Pose::Peek | Pose::Blink | Pose::CurlUp => return neutral(r.skin),
        Pose::Listen => return "o . o",
        Pose::Speak => return if index & 1 == 0 { "o O o" } else { "o . o" },
        Pose::CelebrateBriefly => return "^ w ^",
        Pose::GuardFailure => return "' _ '",
        Pose::Retreat => return "v . v",
        _ => {}
    }
    match r.mood {
        Mood::Neutral => neutral(r.skin),
        Mood::Sleepy => "- . -",
        Mood::Curious => "o . O",
        Mood::Surprised => "O o O",
        Mood::Happy | Mood::Affectionate => "^ w ^",
        Mood::Tense => "| _ |",
        Mood::Angry => "> ^ <",
        Mood::Shy => "v w v",
    }
}

fn gaze(r: Request, index: usize, beat: Beat, work: Option<TaskStatus>) -> Option<char> {
    match r.pose {
        Pose::LookAt if work == Some(TaskStatus::NeedsReview) => Some('O'),
        Pose::LookAt | Pose::Peek => Some(if r.direction == Direction::Right {
            '>'
        } else {
            '<'
        }),
        Pose::Blink if index == 1 => Some('-'),
        Pose::CurlUp => Some('-'),
        _ => match beat {
            Beat::Blink => Some('-'),
            Beat::Left => Some('<'),
            Beat::Right => Some('>'),
            _ => None,
        },
    }
}

/// Topology follows the skin even in the narrowest animated grid.
/// Each gait has a planted beat and a left/right or lift/settle beat.
fn stance(skin: Skin, pose: Pose, index: usize) -> Option<&'static str> {
    let phase = match (pose, index) {
        (Pose::Sit, 1..) => 0,
        (Pose::Walk, 1) => 1,
        (Pose::Walk, 3) => 2,
        (Pose::Stretch, 1) => 3,
        (Pose::Stretch, 2) => 4,
        _ => return None,
    };
    let feet = match skin {
        Skin::Cat => [
            "  (__)_(__)",
            r"  (_/  \__)",
            r"  (__)  \_)",
            r"  /_)  (_\ ",
            r" /__)  (__\ ",
        ],
        Skin::Fox => [
            r"  (_\V/_)_.",
            r"  /_ V_\_.'",
            r"   /_V _\_/",
            r"  /__V__\_.",
            r" /___V___\_.",
        ],
        Skin::Robot => [
            "  [__=__]",
            "  [__] [>]",
            "   [<] [__]",
            "  [==] [==]",
            " [===] [===]",
        ],
        Skin::Ghost => [
            "  '.___.'",
            r"  ~_/\/\_.'",
            r" '._/\/\_~",
            r" ~._/\/\_.~",
            r"~.__/\/\__.~",
        ],
        Skin::Cursor => [
            r"   |___/",
            r"  <|_/ \",
            r"   |_/ \ >",
            r"  /|_/ \_",
            r" /_|_/ \__",
        ],
        Skin::Beetle => [
            "  o-===-o",
            "o--'   '-o",
            " o-'   '--o",
            "o--'   '--o",
            "o---'  '---o",
        ],
        Skin::Night => [
            "  (_)~(_)",
            "  (_/~(__)'",
            r"  (_)~\_)_'",
            r"  /_)~(_\_'",
            r" /__)~(__\_'",
        ],
        Skin::Stardust => [
            "   '-+-'",
            "  .-*-'.",
            "   .'-*-.",
            "  .- * -.",
            " .-- * --.",
        ],
    };
    Some(feet[phase])
}

pub(super) fn put(f: &mut Frame, x: usize, y: usize, text: &str, ink: Ink, layer: Layer) {
    debug_assert!(x + text.len() <= f.width && y < f.height && text.is_ascii());
    for (cell, glyph) in f.cells[y * f.width + x..].iter_mut().zip(text.chars()) {
        *cell = Cell { glyph, ink, layer };
    }
}

pub fn sample_compact(request: Request, work: Option<TaskStatus>) -> Option<Frame> {
    sample_small(request, work, false)
}

/// Both small grids share the pose, timing, label, gaze and badge logic.
pub(super) fn sample_small(
    request: Request,
    work: Option<TaskStatus>,
    mini: bool,
) -> Option<Frame> {
    if !request.visible {
        return None;
    }
    let request = settle_guard(request);
    let work = work.filter(|status| status.matches_pose(request.pose.key()));
    let idle = request.pose == Pose::Idle && request.mood == Mood::Neutral;
    let full = request.motion == Motion::Full && !request.reduced_motion;
    let (beat, index, next) = if idle && full {
        let (beat, remaining, _) = idle_beat(request);
        (beat, beat as usize, Some(remaining))
    } else if request.pose == Pose::Idle {
        (Beat::Rest, 0, None)
    } else {
        let (index, next) = pose_phase(request);
        (Beat::Rest, index, next)
    };
    let (width, height) = if mini {
        (super::MINI_COLS, super::MINI_ROWS)
    } else {
        (COMPACT_COLS, COMPACT_ROWS)
    };
    let mut f = Frame {
        width,
        height,
        cells: vec![
            Cell {
                glyph: ' ',
                ink: Ink::Outline,
                layer: Layer::Body
            };
            width * height
        ],
        frame_index: index,
        next_frame_in_ms: next,
        accessible_label: resident_label(request, work),
    };
    let expression = face(request, index);
    if mini {
        super::mini::draw(&mut f, request, work, beat, index, expression);
    } else {
        draw_compact(&mut f, request, work, beat, index, expression);
    }
    if let Some(eyes) = gaze(request, index, beat, work) {
        set_eyes(&mut f, eyes);
    }
    if let Some(status) = work {
        let badge = work_badge(request, status, &mut f);
        put(
            &mut f,
            (width - badge.len()) / 2,
            0,
            badge,
            Ink::Effect,
            Layer::Effect,
        );
    }
    Some(f)
}

fn draw_compact(
    f: &mut Frame,
    request: Request,
    work: Option<TaskStatus>,
    beat: Beat,
    index: usize,
    expression: &str,
) {
    let full = request.motion == Motion::Full && !request.reduced_motion;
    let offset = match request.pose {
        Pose::Walk if full => [1, 2, 3, 2, 2][index],
        Pose::Retreat if full => 2 + index,
        Pose::Peek if index != 0 => 3,
        _ => 2,
    };
    let lift = usize::from(beat == Beat::Breathe);
    let mut portrait = if request.pose == Pose::CurlUp && index >= 1 {
        tucked(request.skin)
    } else {
        portrait(request.skin)
    };
    if let Some(feet) = stance(request.skin, request.pose, index) {
        portrait[4] = feet;
    }
    for (y, line) in portrait.iter().enumerate() {
        debug_assert!(line.len() <= 12);
        for (col, c) in line.bytes().enumerate() {
            if c == b'@' && (col == 0 || line.as_bytes()[col - 1] != b'@') {
                put(
                    f,
                    offset + col,
                    1 + y - lift,
                    expression,
                    Ink::Face,
                    Layer::Face,
                );
            } else if !matches!(c, b'@' | b' ') {
                let ink = match c {
                    b'=' | b'o' | b'*' | b'+' => Ink::Highlight,
                    b':' | b'.' | b'_' => Ink::Accent,
                    _ => Ink::Outline,
                };
                f.cells[(1 + y - lift) * COMPACT_COLS + offset + col] = Cell {
                    glyph: c as char,
                    ink,
                    layer: Layer::Body,
                };
            }
        }
    }
    let mut mark = |x, y, text| put(f, x, y, text, Ink::Effect, Layer::Effect);
    match request.pose {
        Pose::Idle if matches!(beat, Beat::Gesture | Beat::Settle) => {
            let up = beat == Beat::Gesture;
            match request.skin {
                Skin::Cat => mark(13, 3, if up { "/" } else { "~" }),
                Skin::Fox => mark(1, 1, if up { "'" } else { "." }),
                Skin::Robot => mark(7, 1, if up { "*" } else { "+" }),
                Skin::Ghost => mark(14, if up { 2 } else { 3 }, "~"),
                Skin::Cursor => mark(14, 3, if up { ">" } else { "." }),
                Skin::Beetle => mark(2, 1, if up { "'" } else { "." }),
                Skin::Night => mark(13, 2, if up { "*" } else { "+" }),
                Skin::Stardust => mark(if up { 11 } else { 13 }, 2, "+"),
            }
        }
        Pose::LookAt if work == Some(TaskStatus::NeedsReview) => mark(14, 2, "?"),
        Pose::GuardFailure => mark(13, 2, if index & 1 == 0 { ".." } else { ". " }),
        Pose::CelebrateBriefly => {
            mark(0, if index == 1 { 1 } else { 2 }, "+");
            mark(14, if index == 2 { 1 } else { 3 }, "+");
        }
        Pose::CurlUp => mark(
            13,
            if index == 0 { 3 } else { 2 },
            if index < 2 { "z" } else { "zZ" },
        ),
        Pose::Peek => mark(0, 3, if index == 2 { "?" } else { "|" }),
        Pose::Listen => {
            mark(0, 3, if index & 1 == 0 { "((" } else { " (" });
            mark(14, 3, if index & 1 == 0 { "))" } else { ") " });
        }
        Pose::Speak => mark(13, 1, if index & 1 == 0 { "..." } else { ".." }),
        Pose::Stretch => mark(
            0,
            if index == 1 { 1 } else { 2 },
            if index == 2 { "//" } else { "/" },
        ),
        Pose::Sit if index != 0 => mark(1, 5, "_"),
        _ => {}
    }
}
