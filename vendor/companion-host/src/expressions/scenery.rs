//! Scenery is painted before the single actor and masked by its silhouette.
use super::{Ink, Pose, Size, Stage};

impl Stage {
    pub(super) fn text(&mut self, x: isize, y: isize, text: &str) {
        self.paint(x, y, text, Ink::Effect);
    }

    pub(super) fn dim(&mut self, x: isize, y: isize, text: &str) {
        self.paint(x, y, text, Ink::Dim);
    }

    fn paint(&mut self, x: isize, y: isize, text: &str, ink: Ink) {
        let Some(row) = self.glyphs.get_mut(y as usize) else {
            return;
        };
        for (i, glyph) in text.bytes().enumerate() {
            let col = (x + i as isize) as usize;
            if let Some(cell) = row.get_mut(col) {
                *cell = glyph;
                self.inks[y as usize][col] = ink;
            }
        }
    }

    pub(super) fn fireflies(&mut self, side: isize, distance: isize, full: bool) {
        if self.size == Size::Compact {
            let x = 22 + side * if full { distance + 6 } else { 17 };
            let y = if full { 2 + distance / 2 } else { 7 };
            self.dim(2, 18, r"__\|/______.___________________.___\|/___");
            self.dim(5, 3, ".");
            self.dim(35, 2, ".");
            self.dim(x - side * 3, y + 1, ".");
            self.text(x - 1, y, if distance % 4 < 2 { "(*)" } else { " * " });
            self.text(x, y - 1, if distance % 4 < 2 { "." } else { "+" });
            return;
        }
        for (x, y) in [(8, 6), (23, 3), (49, 5), (62, 8), (37, 2)] {
            self.dim(x, y, ".");
        }
        self.dim(
            5,
            22,
            r"__\|/____\|/___________.._____________..__________\|/___\|/___",
        );
        self.dim(9, 21, r"\|/  ,");
        self.dim(54, 21, r",  \|/");
        self.dim(18, 24, "~~     ~~~              ~~    ~~~");
        let x = if full {
            36 + side * (2 * distance + 2)
        } else {
            36 + side * 21
        };
        let y = if full { 4 + distance * 2 / 3 } else { 10 };
        let bright = distance % 4 < 2;
        self.text(x - 1, y, if bright { "(*)" } else { " * " });
        self.text(x, y - 1, if bright { "." } else { "+" });
        self.dim(x - side * 3, y + 1, ".");
        self.dim(x - side * 6, y + 1, ".");
    }

    pub(super) fn hearts(&mut self, ms: u64, full: bool) -> (Pose, isize, isize) {
        let t = (ms / 100) as isize;
        if self.size == Size::Compact {
            for (i, x) in [2, 38].into_iter().enumerate() {
                let phase = (t + i as isize * 10) % 20;
                let y = if full { 16 - phase * 3 / 4 } else { 7 };
                self.text(x, y, if phase < 15 { "<3" } else { "+ ." });
            }
            self.text(19, 2, if t % 10 < 5 { "  <3" } else { "+ <3 +" });
            self.dim(9, 18, "'-.._________________..-'");
        } else {
            self.dim(16, 22, "._______.______________________._______.");
            self.dim(22, 23, "'-.______________________.-'");
            for (i, x) in [12, 52, 3, 61].into_iter().enumerate() {
                let phase = (t + i as isize * 7) % 20;
                let y = if full {
                    21 - phase
                } else {
                    17 - i as isize * 4
                };
                if phase < 7 {
                    self.text(x + 3, y, "<3");
                } else if phase < 17 {
                    self.text(x, y, " .-. .-.");
                    self.text(x, y + 1, "(   '   )");
                    self.text(x, y + 2, " '.   .'");
                    self.text(x, y + 3, "   'v'");
                } else {
                    self.text(x, y, ".  +  .");
                }
            }
            self.text(32, 4, if t % 10 < 5 { "   <3   " } else { "+  <3  +" });
        }
        let pose = match t % 20 {
            4..=7 => Pose::Blink,
            8..=15 => Pose::Stretch,
            _ => Pose::Sit,
        };
        (
            pose,
            0,
            if full && (10..14).contains(&(t % 20)) {
                18
            } else {
                21
            },
        )
    }

    pub(super) fn stars(&mut self, ms: u64, full: bool) -> (Pose, isize, isize) {
        let t = (ms / 100) as isize;
        if self.size == Size::Compact {
            for (i, x) in [2, 10, 29, 37].into_iter().enumerate() {
                let phase = (t + i as isize * 5) % 18;
                let y = if full { phase } else { 2 + i as isize };
                let x = if full { x + (17 - phase) / 4 } else { x };
                self.dim(x + 1, y - 1, "/");
                self.text(x, y, if phase % 3 == 0 { "+" } else { "*" });
            }
            self.dim(2, 18, r"__/\____/\__________/\________/\____/\__");
        } else {
            for (i, x) in [4, 16, 29, 42, 51, 61].into_iter().enumerate() {
                let phase = (t + i as isize * 5) % 22;
                let y = if full { phase } else { 3 + i as isize * 3 };
                let x = if full { x + (21 - phase) / 3 } else { x };
                self.dim(x + 1, y - 1, "/");
                self.dim(x + 2, y - 2, ".");
                self.text(x, y, if phase % 3 == 0 { "+" } else { "*" });
            }
            self.dim(
                4,
                23,
                r"__/\____/\_____________/\___________________/\________/\____/\_",
            );
            self.dim(9, 24, "'   .         '             .          '          .");
        }
        let pose = match t % 16 {
            8..=11 => Pose::Stretch,
            12..=15 => Pose::Sit,
            _ => Pose::Idle,
        };
        (
            pose,
            0,
            if full && (8..=11).contains(&(t % 16)) {
                19
            } else {
                22
            },
        )
    }

    pub(super) fn peek(&mut self, sway: isize, pose: Pose) {
        if self.size == Size::Compact {
            self.dim(3, 1, "'-.___.-' '-.___.-' '-.___.-' '-.___.-'");
            for y in 2isize..18 {
                let fold = ((y - 10).abs() + 2 * sway) / 4;
                self.dim(1, y, "|");
                self.dim(42, y, "|");
                self.text(2 + fold, y, ")");
                self.text(41 - fold, y, "(");
            }
            self.text(19, 3, if pose == Pose::Peek { "...?" } else { "..." });
            self.dim(3, 18, "~~~~______________________________~~~~");
            return;
        }
        self.dim(
            4,
            2,
            ".______________________________________________________________.",
        );
        self.dim(17, 3, "'-.___.-' '-.___.-' '-.___.-' '-.___.-'");
        for y in 3isize..22 {
            let fold = (y - 12).abs() / 3;
            self.dim(4, y, "|  :  |");
            self.dim(61, y, "|  :  |");
            self.text(11 + fold + sway, y, ")");
            self.text(60 - fold - sway, y, "(");
        }
        self.text(5, 12, "<===>");
        self.text(62, 12, "<===>");
        self.dim(
            5,
            22,
            "~~~~~~~____________________________________________~~~~~~~",
        );
        self.text(
            31,
            6,
            if pose == Pose::Peek {
                "   ...?  "
            } else {
                "   ...   "
            },
        );
    }

    pub(super) fn dance(&mut self, beat: usize, travel: isize, full: bool) {
        if self.size == Size::Compact {
            let shift = if full { beat as isize % 3 } else { 0 };
            self.text(3, 2 + shift, "o/");
            self.text(38, 4 - shift, "o'");
            self.dim(2, 18, ".--------------------------------------.");
            self.text(19 + travel, 18, "_.._..");
            self.text(21 - travel, 1, "+");
            return;
        }
        let shift = if full { (beat % 4) as isize } else { 0 };
        for (x, y, note) in [(5, 6, "o'"), (19, 2, "o/"), (51, 3, "o'"), (64, 8, "o/")] {
            self.text(x, y + shift, note);
        }
        for (x, y) in [(9, 15), (28, 4), (44, 6), (60, 13)] {
            self.text(x + shift, y, "+");
        }
        self.dim(
            8,
            22,
            ".------------------------------------------------------.",
        );
        self.text(29 + travel, 21, ".._.._.._..");
        for x in [9, 57] {
            self.dim(x, 19, ".----.");
            self.text(x, 20, if shift % 2 == 0 { "|(oo)|" } else { "|(OO)|" });
            self.dim(x, 21, "'----'");
        }
        self.dim(14, 24, "'--'        '--'        '--'        '--'");
    }

    pub(super) fn stomp(&mut self, beat: usize, travel: isize, full: bool) {
        if self.size == Size::Compact {
            self.text(2, 4, r"\ !");
            self.text(39, 4, "! /");
            self.text(20 + travel, 2, "! !");
            self.dim(2, 18, "-----^-----------------------v----------");
            if beat % 3 == 2 {
                self.text(16 + travel, 18, "<==  *  ==>");
            }
            return;
        }
        let impact = beat % 3 == 2;
        let offset = if full && impact { 2 } else { 0 };
        self.text(9 - offset, 6, "\\ !");
        self.text(60 + offset, 6, "! /");
        self.text(12 - offset, 8, ">>");
        self.text(58 + offset, 8, "<<");
        self.text(33 + travel, 5, "! !");
        for (x, y) in [(6, 14), (57, 13)] {
            self.dim(x - offset, y, r"  _/  /");
            self.dim(x - offset, y + 1, r" /__ /");
            self.dim(x - offset, y + 2, r"   /");
        }
        self.dim(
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

    pub(super) fn quiet(&mut self, phase: u64) {
        if self.size == Size::Compact {
            self.dim(4, 4, " .--.");
            self.dim(2, 5, "(__.____)");
            self.dim(31, 2, " .--.");
            self.dim(29, 3, "(__.____)");
            self.text(2 + (phase % 3) as isize, 15, "~ ~");
            self.text(38 - (phase % 3) as isize, 16, "~ ~");
            self.dim(3, 18, r"\|/_______.____________________.___\|/");
            return;
        }
        self.dim(8, 7, "     .--.");
        self.dim(8, 8, "  .-(    )-.");
        self.dim(8, 9, " (___.__)___)");
        self.dim(53, 5, "   .--.");
        self.dim(53, 6, ".-(    )-.");
        self.dim(53, 7, "(___._____)");
        self.dim(10, 20, r"  /|");
        self.dim(10, 21, r" \|/   ,");
        self.dim(54, 21, r",   \|/");
        self.text(10, 17, "~ ~");
        self.text(59, 16, "~ ~");
        self.dim(17, 24, "~  ~           ~~             ~  ~");
        self.dim(
            9,
            22,
            "___________._________________________.______________",
        );
        self.text(13 + (phase % 3) as isize, 20, ".");
        self.text(53 - (phase % 3) as isize, 20, ".");
    }

    pub(super) fn sleep(&mut self, phase: isize) {
        if self.size == Size::Compact {
            self.dim(5, 5, "+");
            self.dim(11, 2, ".");
            self.text(35, 3, " .-.");
            self.text(35, 4, "(  _)");
            self.text(36, 5, "'-'");
            self.text(25 + phase, 8 - phase, "z");
            self.text(27 + phase, 6 - phase, "Z");
            self.text(8, 18, "(__________________________)");
            return;
        }
        for (x, y) in [(9, 5), (23, 8), (31, 3), (41, 7), (17, 12), (60, 14)] {
            self.dim(x, y, ".");
        }
        self.text(16, 9, "+");
        self.text(56, 5, "  .--.");
        self.text(56, 6, " /  .'");
        self.text(56, 7, "|  (");
        self.text(56, 8, r" \  '--.");
        self.text(56, 9, "  '---'");
        self.dim(16, 22, " . - - - - - - - - - - - - - - - - - - .");
        self.dim(17, 23, "'-..______________________________..-'");
        self.text(47 + phase, 11 - phase, "z");
        self.text(48 + phase, 8 - phase, "Z");
        self.text(23, 20, "(________________________)");
        self.text(24, 21, " '----------------------'");
    }
}
