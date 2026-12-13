//! Short, local sky scenes. Positions are computed from the active clock,
//! so a missed frame or a resize never restarts the trajectory.
use super::{Pose, Size, Stage};

/// Two passes with 25 positions each. Turn the paper at both edges.
pub(super) fn plane_position(t: u64) -> isize {
    let position = t as isize % 25;
    if t < 25 {
        position
    } else {
        24 - position
    }
}

impl Stage {
    pub(super) fn flight(&mut self, t: u64, full: bool) -> (Pose, isize, isize) {
        let small = self.size == Size::Compact;
        let width = self.size.dimensions().0 as isize;
        let ground = if small { 18 } else { 22 };
        let position = if full { plane_position(t) } else { 22 };
        let x = 1 + (width - 9) * position / 24;
        let radius = (position - 12).abs();
        let y = 1 + radius * radius * if small { 3 } else { 7 } / 144;
        let heading = if full && t >= 25 { -1 } else { 1 };

        // Two banks of clouds below the arc. The dashed vapour trail is
        // short enough to disappear entirely at the turning point.
        for (cx, cy) in [(2, ground - 7), (width - 12, ground - 10)] {
            self.dim(cx + 2, cy, ".--.");
            self.dim(cx, cy + 1, "(_.__.__)");
        }
        for col in 2..width - 2 {
            self.dim(col, ground, if col % 13 == 1 { "." } else { "_" });
        }
        self.dim(4, ground - 1, r"\|/");
        self.dim(width - 7, ground - 1, r"\|/");
        if !small {
            self.dim(7, 18, r"  /\    /\ ");
            self.dim(7, 19, r" /  \__/  \");
            self.dim(7, 20, r"/          \_");
            self.dim(52, 19, r"      /\ ");
            self.dim(51, 20, r"  /\__/  \_");
            self.dim(10, ground + 2, "  ~~~    ~~                  ~~~~   ~~~~");
        }
        for (i, mark) in ["-", ".", "."].into_iter().enumerate() {
            let d = 5 + i as isize * 3;
            let at = x + 3 - heading * d;
            if (1..width - 1).contains(&at) {
                self.dim(
                    at,
                    y + 1 + (i / 2) as isize,
                    if !full && t % 2 == 1 { "'" } else { mark },
                );
            }
        }
        let paper = if heading > 0 {
            [r"\'-.__ ", " >---->", "/_.-'  "]
        } else {
            [r" __.-'/", "<----< ", r"  '-._\"]
        };
        for (row, text) in paper.into_iter().enumerate() {
            self.text(x, y + row as isize, text);
        }
        let reaches = if full {
            radius <= 2
        } else {
            matches!(t, 3 | 4 | 8)
        };
        let pose = if reaches { Pose::Stretch } else { Pose::LookAt };
        let travel = if full { (position - 12) / 3 } else { 0 };
        (pose, travel, 21 - isize::from(full && reaches))
    }

    pub(super) fn rain(&mut self, t: u64, full: bool) -> (Pose, isize, isize) {
        let small = self.size == Size::Compact;
        let width = self.size.dimensions().0 as isize;
        let center = width / 2;
        let ground = if small { 18 } else { 22 };
        let lanes = if small { 4 } else { 8 };
        let opening = if full { t.min(3) } else { 3 };

        // Rain runs outside the canopy. After hitting the pavement a drop
        // first splashes, then fades into a small ring. Calm only changes
        // the highlights at fixed locations.
        for side in [-1, 1] {
            for i in 0..lanes {
                let seed = 5 * i + if side < 0 { 3 } else { 0 };
                let phase = if full { seed + t as isize * 2 } else { seed };
                let y = 1 + phase % ground;
                let from_edge = 1 + 2 * i;
                let x = if side < 0 {
                    from_edge
                } else {
                    width - 1 - from_edge
                };
                if y >= ground - 1 && full {
                    self.dim(x - 1, ground - 1, if y == ground { ".o." } else { r"\|/" });
                } else {
                    let lit = (t + i as u64) & 1 == 0;
                    self.dim(x, y, if lit { "|" } else { "'" });
                    if full && y > 2 {
                        self.dim(x, y - 1, ".");
                    }
                }
            }
        }
        for col in 1..width - 1 {
            self.dim(col, ground, if (col + 3) % 9 < 3 { "~" } else { "_" });
        }
        let rib = if small { 1 } else { 2 };
        for y in rib..ground - 4 {
            self.dim(center, y, "|");
        }
        let canopy: &[&str] = match (opening, small) {
            (0, _) => &["  ^  ", r" /|\ ", r"/_|_\"],
            (1, _) => &["   _^_   ", r" .' | '. ", r"/___|___\"],
            (2, _) => &["  .--^--.  ", r" .'/ | \'. ", r"/____|____\"],
            (_, true) => &[
                "       __.--^--.__       ",
                r"   .--'   / | \   '--.   ",
                r" .'     .'  |  '.     '. ",
                "'--.__.----.^.----.__.--'",
            ],
            (_, false) => &[
                "               _^_               ",
                "         _.--'' | ''--._         ",
                r"     _.-'    .-'|'-.    '-._     ",
                r"  .-'      .'   |   '.      '-.  ",
                r" /       .'     |     '.       \ ",
                "'---.__.---.__.-^-.__.---.__.---'",
            ],
        };
        for (i, line) in canopy.iter().enumerate() {
            self.text(center - line.len() as isize / 2, rib + i as isize, line);
        }
        if !small {
            self.dim(
                6,
                24,
                "~   ~~~~   ~~~                           ~~~~~      ~~",
            );
        }
        let pose = if full && !(3..30).contains(&t) {
            Pose::Stretch
        } else {
            Pose::Sit
        };
        (pose, 0, 21)
    }
}
