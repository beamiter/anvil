//! Three authored body rows and one receipt row. Keep the widest marker
//! intact and reserve a cell on each side of the face for movement.
use super::{
    compact::{put, sample_small},
    live::Beat,
};
use crate::{
    atlas::{Direction, Frame, Ink, Layer, Motion, Pose, Request, Skin},
    TaskStatus,
};

pub const MINI_COLS: usize = 9;
pub const MINI_ROWS: usize = 4;

pub fn sample_mini(request: Request, work: Option<TaskStatus>) -> Option<Frame> {
    sample_small(request, work, true)
}

fn portrait(skin: Skin) -> [&'static str; 3] {
    match skin {
        Skin::Cat => [r" /\_/\ ", "(     )", " (u u)'"],
        Skin::Fox => [r"/\   /\", r"\     /", r" 'v-v'/"],
        Skin::Robot => [" .-+-. ", "[|   |]", " [_|_] "],
        Skin::Ghost => [" .---. ", "(     )", r" 'v~v' "],
        Skin::Cursor => [r"  |\__ ", " [    >", r"  |_/  "],
        Skin::Beetle => [" o._.o ", "/|   |\\", r"\=v=v=/"],
        Skin::Night => [r" /\~/\.", "|     |", "  u~u '"],
        Skin::Stardust => [" .-*-. ", "*(   )*", "  '-*' "],
    }
}

pub(super) fn draw(
    f: &mut Frame,
    r: Request,
    work: Option<TaskStatus>,
    beat: Beat,
    index: usize,
    expression: &str,
) {
    let moving = r.motion == Motion::Full && !r.reduced_motion;
    let x = match r.pose {
        Pose::Walk if moving => [0, 1, 2, 1, 1][index],
        Pose::Retreat if moving => index,
        Pose::Peek if moving && index != 0 => {
            if r.direction == Direction::Right {
                2
            } else {
                0
            }
        }
        _ => 1,
    };
    let top = usize::from(beat != Beat::Breathe);
    let mut art = portrait(r.skin);
    match r.pose {
        Pose::Walk if index == 1 => art[2] = r" /_ \_ ",
        Pose::Walk if index == 3 => art[2] = r" _/ _\ ",
        Pose::Sit if index != 0 => art[2] = " '---' ",
        Pose::Stretch if index == 1 => art[2] = r" /_ _\ ",
        Pose::Stretch if index == 2 => art[2] = r"/__ __\",
        Pose::CurlUp if index != 0 => {
            art[1] = " (   ) ";
            art[2] = "(_____)";
        }
        _ => {}
    }
    for (i, line) in art.iter().enumerate() {
        debug_assert_eq!(line.len(), 7);
        put(
            f,
            x,
            top + i,
            line,
            if i == 2 { Ink::Accent } else { Ink::Outline },
            Layer::Body,
        );
    }
    let face = expression.as_bytes();
    debug_assert_eq!(face.len(), 5);
    for (i, byte) in [face[0], face[2], face[4]].into_iter().enumerate() {
        let eye = &mut f.cells[(top + 1) * MINI_COLS + x + 2 + i];
        eye.glyph = byte as char;
        eye.ink = Ink::Face;
        eye.layer = Layer::Face;
    }
    let mut mark = |x, y, text| put(f, x, y, text, Ink::Effect, Layer::Effect);
    match r.pose {
        Pose::Idle if matches!(beat, Beat::Gesture | Beat::Settle) => {
            let up = beat == Beat::Gesture;
            match r.skin {
                Skin::Cat => mark(8, if up { 2 } else { 3 }, ")"),
                Skin::Fox | Skin::Beetle => mark(0, 1, if up { "'" } else { "." }),
                Skin::Robot | Skin::Stardust => mark(4, 1, if up { "*" } else { "o" }),
                Skin::Ghost => mark(if up { 8 } else { 0 }, 3, "~"),
                Skin::Cursor => mark(8, 2, if up { ">" } else { "." }),
                Skin::Night => mark(7, 1, if up { "*" } else { "+" }),
            }
        }
        Pose::LookAt if work == Some(TaskStatus::NeedsReview) => mark(8, 1, "?"),
        Pose::GuardFailure => mark(8, 1, if index & 1 == 0 { "'" } else { "." }),
        Pose::CelebrateBriefly => {
            mark(0, if index == 1 { 1 } else { 2 }, "+");
            mark(8, if index == 2 { 1 } else { 2 }, "+");
        }
        Pose::CurlUp => mark(
            8,
            if index == 0 { 2 } else { 1 },
            if index < 2 { "z" } else { "Z" },
        ),
        Pose::Peek => mark(
            if r.direction == Direction::Left { 8 } else { 0 },
            2,
            ["|", ":", "?", ":"][index],
        ),
        Pose::Listen => {
            mark(0, 2, if index & 1 == 0 { "(" } else { "." });
            mark(8, 2, if index & 1 == 0 { ")" } else { "." });
        }
        Pose::Speak => mark(8, 1, if index & 1 == 0 { "~" } else { "." }),
        Pose::Sit if index != 0 => mark(0, 3, "_"),
        _ => {}
    }
}
