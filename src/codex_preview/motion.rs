//! Detect an actual vertical translation. The current frame owns everything
//! outside this band, including sticky prompts and the bottom input area.
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shift {
    pub band: Range<usize>,
    pub rows: i32,
}

pub(super) fn detect(old: &str, new: &str, direction: i32) -> Option<Shift> {
    let from: Vec<_> = old.split('\n').collect();
    let to: Vec<_> = new.split('\n').collect();
    match_rows(&from, &to, direction)
}

// Physical columns of the moving pane. Divider cells always stay fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Columns {
    All,
    Left(usize),
    Between(usize, usize),
    Right(usize),
}

impl Columns {
    pub fn range(self, cols: usize) -> Range<usize> {
        match self {
            Self::All => 0..cols,
            Self::Left(n) => 0..n.min(cols),
            Self::Between(a, b) => (a + 1).min(cols)..b.min(cols),
            Self::Right(n) => (n + 1).min(cols)..cols,
        }
    }
}

// A divider may also occur inside a message or source file. Check its
// physical column, using grapheme-aware width for GTK and cells for grids.
pub(super) fn divider(row: &str, col: usize, width: impl Fn(&str) -> usize) -> Option<usize> {
    row.match_indices('│')
        .find_map(|(i, _)| (width(&row[..i]) == col).then_some(i))
}

pub(super) fn detect_columns(
    old: &str,
    new: &str,
    direction: i32,
    width: impl Fn(&str) -> usize + Copy,
) -> Option<(Shift, Columns)> {
    let header = |text: &str| {
        let first = text.split('\n').next()?;
        let Some((left, rest)) = first.split_once('│') else {
            return Some(Columns::All);
        };
        let center = left.trim_start().starts_with("Command Center");
        let file = rest.contains('×');
        if !center && !file {
            return Some(Columns::All);
        }
        let a = width(left);
        if a < 8 {
            return None;
        }
        match rest.split_once('│') {
            None => Some(Columns::Left(a)),
            Some((middle, right)) if center && right.contains('×') && !right.contains('│') => {
                let b = a + 1 + width(middle);
                (b > a + 1).then_some(Columns::Between(a, b))
            }
            _ => None,
        }
    };
    let layout = header(old)?;
    if header(new)? != layout {
        return None;
    }
    let (a, b) = match layout {
        Columns::All => return detect(old, new, direction).map(|s| (s, Columns::All)),
        Columns::Left(a) => (a, None),
        Columns::Between(a, b) => (a, Some(b)),
        Columns::Right(_) => return None,
    };
    fn split<'a>(
        text: &'a str,
        a: usize,
        b: Option<usize>,
        width: impl Fn(&str) -> usize + Copy,
    ) -> Option<[Vec<&'a str>; 3]> {
        let mut panes = [Vec::new(), Vec::new(), Vec::new()];
        for row in text.split('\n') {
            if panes[0].len() == 512 {
                return None;
            }
            let i = divider(row, a, width)?;
            panes[0].push(&row[..i]);
            let rest = &row[i + '│'.len_utf8()..];
            if let Some(b) = b {
                let j = divider(rest, b - a - 1, width)?;
                panes[1].push(&rest[..j]);
                panes[2].push(&rest[j + '│'.len_utf8()..]);
            } else {
                panes[1].push(rest);
            }
        }
        Some(panes)
    }
    let from = split(old, a, b, width)?;
    let to = split(new, a, b, width)?;
    // A single wheel response cannot scroll two independent panes.
    let mut moving = None;
    for (i, (before, after)) in from.iter().zip(&to).enumerate() {
        if let Some(shift) = match_rows(before, after, direction) {
            if moving.is_some() {
                return None;
            }
            let columns = match (i, b) {
                (0, _) => Columns::Left(a),
                (1, Some(b)) => Columns::Between(a, b),
                _ => Columns::Right(b.unwrap_or(a)),
            };
            moving = Some((shift, columns));
        }
    }
    moving
}

fn match_rows(old: &[&str], new: &[&str], direction: i32) -> Option<Shift> {
    let (from, to) = match direction {
        1 => (old, new),
        -1 => (new, old),
        _ => return None,
    };
    let n = from.len();
    if n != to.len() || !(6..=512).contains(&n) {
        return None;
    }
    // Exclude any unchanged leading/trailing rows. Repeated blank lines
    // inside the overlap are fine, but cannot establish motion on their own.
    let top = (0..n).find(|&i| from[i] != to[i])?;
    let end = (top..n).rfind(|&i| from[i] != to[i])? + 1;
    let mut best = None;
    let mut score = 2;
    for distance in 1..=(n / 3).min(12) {
        let mut start = top;
        let mut weight = 0;
        let mut first = None;
        let mut distinct = false;
        for i in top..end.saturating_sub(distance) {
            if from[i] != to[i + distance] {
                start = i + 1;
                weight = 0;
                first = None;
                distinct = false;
                continue;
            }
            if !from[i].trim().is_empty() && from[i] != to[i] {
                weight += 1;
                distinct |= first.is_some_and(|line| line != from[i]);
                first.get_or_insert(from[i]);
            }
            if !distinct || weight < score {
                continue;
            }
            if weight == score
                && best.as_ref().is_none_or(|prev: &Shift| {
                    prev.rows.unsigned_abs() as usize != distance || prev.band.start != start
                })
            {
                best = None;
                continue;
            }
            score = weight;
            best = Some(Shift {
                band: start..i + distance + 1,
                rows: direction * distance as i32,
            });
        }
    }
    best
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Band {
    pub columns: Columns,
    pub top: i32,
    pub bottom: i32,
}

pub(super) struct Travel<T> {
    pub band: Band,
    pub old: T,
    pub delta: i32,
    anchor: i64,
    duration: i64,
    pixels: f64,
}

impl<T> Travel<T> {
    pub fn remaining(&self, now: i64) -> f64 {
        let t = (now.saturating_sub(self.anchor) as f64 / self.duration as f64).clamp(0.0, 1.0);
        self.pixels * (1.0 - t).powi(2)
    }

    pub fn advance(previous: Option<Self>, band: Band, delta: i32, now: i64, old: T) -> Self {
        let step = f64::from(delta);
        let tail = previous
            .filter(|p| p.band == band)
            .map_or(0., |p| p.remaining(now));
        // The PTY has already moved. Show part of that movement on the
        // first paint, then catch up faster during a burst. Bound latency to
        // one confirmed step so we never need a queue of historical frames.
        let (duration, pixels) = if tail.abs() < 0.5 {
            (64_000, step)
        } else if tail.signum() == step.signum() {
            (48_000, step + tail)
        } else {
            (44_000, step + tail.clamp(-step.abs(), step.abs()))
        };
        let lead = 8_000;
        let first = pixels * (1.0 - lead as f64 / duration as f64).powi(2);
        Self {
            band,
            old,
            delta,
            anchor: now,
            duration: duration - lead,
            pixels: first.clamp(-step.abs(), step.abs()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "prompt\na\nb\nc\nd\ne\nf\n\n› draft\nstatus";
    const B: &str = "prompt\nx\na\nb\nc\nd\ne\n\n› draft\nstatus";

    #[test]
    fn only_one_pane_can_move_with_command_center_open() {
        let screen = |left: &str, chat: &str, file: &str| {
            let mut lines = vec!["Command Center│chat    │ 文件.rs ×".to_owned()];
            for ((l, c), r) in left.chars().zip(chat.chars()).zip(file.chars()) {
                lines.push(format!("☁️ {l}          │文{c}     │ {r} │ fn"));
            }
            lines.push("esc back      │› draft │ status".into());
            lines.join("\n")
        };
        let width = |s: &str| {
            s.chars()
                .map(|c| match c {
                    '文' | '☁' => 2,
                    '\u{fe0f}' => 0,
                    _ => 1,
                })
                .sum()
        };
        let a = screen("abcdef", "123456", "ABCDEF");
        let b = screen("abcdef", "012345", "ABCDEF");
        let moving = |x: &str, y: &str| detect_columns(x, y, 1, width).map(|(_, c)| c.range(48));
        assert_eq!(moving(&a, &b), Some(15..23));
        assert_eq!(
            moving(&a, &screen("zabcde", "123456", "ABCDEF")),
            Some(0..14)
        );
        assert_eq!(
            moving(&a, &screen("abcdef", "123456", "ZABCDE")),
            Some(24..48)
        );
        assert!(moving(&a, &screen("zabcde", "012345", "ABCDEF")).is_none());
        assert!(moving(&a, &b.replace("│ B", "  B")).is_none());
        let close_file = |s: &str| {
            s.lines()
                .map(|row| {
                    row.rsplit_once('│')
                        .unwrap()
                        .0
                        .split('│')
                        .take(2)
                        .collect::<Vec<_>>()
                        .join("│")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let single = close_file(&a);
        assert_eq!(moving(&single, &close_file(&b)), Some(15..48));
        assert!(moving(&single, &b).is_none());
    }

    #[test]
    fn sidebar_motion_respects_wide_cells_and_a_stationary_divider() {
        let screen = |left: &str, right: &str| {
            let mut lines = vec!["中文    │ 文件.rs ×".to_string()];
            for (l, r) in left.chars().zip(right.chars()) {
                lines.push(format!("中{l}     │ {r} ┃"));
            }
            lines.push("› 输入  │ esc close".into());
            lines.join("\n")
        };
        let w = |s: &str| {
            s.chars()
                .map(|ch| if ch as u32 >= 0x4e00 { 2 } else { 1 })
                .sum()
        };
        let a = screen("123456", "abcdef");
        let b = screen("123456", "xabcde");
        let c = screen("234567", "xabcde");
        let (s, cols) = detect_columns(&a, &b, 1, w).unwrap();
        assert_eq!(cols.range(25), 9..25);
        assert_eq!(s.band, 1..7);
        assert_eq!(detect_columns(&b, &c, -1, w).unwrap().1.range(25), 0..8);
        assert!(detect_columns(&a, &b.replacen("│", " ", 1), 1, w).is_none());
        assert!(detect_columns(&a, &b.replace("│ b", "┃ b"), 1, w).is_none());
        assert!(detect_columns(&a, &screen("012345", "xabcde"), 1, w).is_none());
        assert!(detect_columns(&a, &b, -1, w).is_none());
    }

    #[test]
    fn only_the_moving_lines_slide() {
        assert_eq!(
            detect(A, B, 1),
            Some(Shift {
                band: 1..7,
                rows: 1
            })
        );
        assert_eq!(
            detect(B, A, -1),
            Some(Shift {
                band: 1..7,
                rows: -1
            })
        );
        assert_eq!(detect(B, A, 1), None);
        assert_eq!(detect(A, &A.replace("draft", "edit"), 1), None);
        assert_eq!(detect(A, &format!("{B}\n"), 1), None);
        assert_eq!(detect(A, A, 1), None);
        assert_eq!(
            detect("x\nx\nx\nx\nx\nx\ny", "y\nx\nx\nx\nx\nx\nx", 1),
            None
        );
    }

    #[test]
    fn paragraphs_and_coalesced_input_keep_whole_lines() {
        let from = "题\na\n\nb\n\nc\n\nd\n\ne\n\n\n›\nstatus";
        let to = "题\n0\n\na\n\nb\n\nc\n\nd\n\n\n›\nstatus";
        assert_eq!(
            detect(from, to, 1),
            Some(Shift {
                band: 1..10,
                rows: 2
            })
        );
    }

    #[test]
    fn retarget_is_bounded_and_reversal_discards_forward_motion() {
        let band = Band {
            columns: Columns::All,
            top: 20,
            bottom: 500,
        };
        let mut t = Travel::advance(None, band, 22, 0, ());
        assert!((t.remaining(0) - 22. * (7. / 8.) * (7. / 8.)).abs() < 0.01);
        assert_eq!(t.remaining(56_000), 0.);
        let mut last = 22.0;
        for now in (0..100_000).step_by(8_000) {
            assert!(t.remaining(now) < last || last == 0.0);
            last = t.remaining(now);
        }
        assert_eq!(last, 0.0);
        for tick in 0..20 {
            t = Travel::advance(Some(t), band, 22, tick * 10_000, ());
            assert!(t.remaining(tick * 10_000) <= 22.0);
        }
        assert_eq!(t.duration, 40_000);
        t = Travel::advance(Some(t), band, -22, 201_000, ());
        assert!(t.remaining(201_000) < 0.);
        assert!(t.remaining(240_000) <= 0.0);
        assert_eq!(t.duration, 36_000);
        assert_eq!(t.remaining(340_000), 0.0);
    }
}
