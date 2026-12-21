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

// A file preview and the conversation share a terminal row, but they have
// separate scroll positions. The divider cell itself always stays fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Columns {
    All,
    Left(usize),
    Right(usize),
}

impl Columns {
    pub fn range(self, cols: usize) -> Range<usize> {
        match self {
            Self::All => 0..cols,
            Self::Left(n) => 0..n.min(cols),
            Self::Right(n) => (n + 1).min(cols)..cols,
        }
    }
}

// GTK supplies Unicode text with wide continuations omitted. Native grids
// supply a scalar per cell, including continuations. Never split by byte.
pub(super) fn detect_columns(
    old: &str,
    new: &str,
    direction: i32,
    width: impl Fn(char) -> usize + Copy,
) -> Option<(Shift, Columns)> {
    let header = |text: &str| {
        let first = text.lines().next()?;
        let (left, right) = first.split_once('│')?;
        if !right.contains('×') {
            return None;
        }
        Some(left.chars().map(width).sum::<usize>())
    };
    let col = match (header(old), header(new)) {
        (None, None) => return detect(old, new, direction).map(|s| (s, Columns::All)),
        (Some(a), Some(b)) if a == b && a >= 8 => a,
        _ => return None,
    };
    fn split<'a>(
        s: &'a str,
        col: usize,
        width: impl Fn(char) -> usize,
    ) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
        let mut left = Vec::new();
        let mut right = Vec::new();
        for row in s.split('\n') {
            if left.len() == 512 {
                return None;
            }
            let mut x = 0;
            let (i, _) = row.char_indices().find(|&(_, c)| {
                let hit = x == col && c == '│';
                x += width(c);
                hit
            })?;
            left.push(&row[..i]);
            right.push(&row[i + '│'.len_utf8()..]);
        }
        Some((left, right))
    }
    let (a, b) = split(old, col, width)?;
    let (c, d) = split(new, col, width)?;
    // Never combine two unrelated movements, such as a tab switch and
    // a redraw in the conversation. A stable column has no translation.
    match (match_rows(&a, &c, direction), match_rows(&b, &d, direction)) {
        (Some(s), None) => Some((s, Columns::Left(col))),
        (None, Some(s)) => Some((s, Columns::Right(col))),
        _ => None,
    }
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
    // Newest first. Keep only raw GTK nodes, never a nested animated frame.
    pub edges: Vec<(i32, T)>,
    anchor: i64,
    pixels: f64,
}

impl<T> Travel<T> {
    pub fn remaining(&self, now: i64) -> f64 {
        let t = (now.saturating_sub(self.anchor) as f64 / 82_000.0).clamp(0.0, 1.0);
        self.pixels * (1.0 - t).powi(2)
    }

    pub fn advance(previous: Option<Self>, band: Band, delta: i32, now: i64, old: T) -> Self {
        let mut edges = vec![(delta, old)];
        let mut pixels = f64::from(delta);
        if let Some(prior) = previous.filter(|p| p.band == band) {
            let tail = prior.remaining(now);
            if tail.signum() == pixels.signum() {
                pixels += tail;
                let mut available = delta.abs();
                for (step, node) in prior.edges.into_iter().take(3) {
                    if f64::from(available) >= pixels.abs() {
                        break;
                    }
                    available += step.abs();
                    edges.push((step, node));
                }
                pixels = pixels.clamp(-f64::from(available), f64::from(available));
            } else {
                // A reversal starts at the visible position. Never keep
                // animating toward the old destination after reversal.
                pixels += tail.clamp(-pixels.abs(), pixels.abs());
            }
        }
        Self {
            band,
            edges,
            anchor: now - 6_000,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "prompt\na\nb\nc\nd\ne\nf\n\n› draft\nstatus";
    const B: &str = "prompt\nx\na\nb\nc\nd\ne\n\n› draft\nstatus";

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
        let w = |ch: char| if ch as u32 >= 0x4e00 { 2 } else { 1 };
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
        let mut last = 22.0;
        for now in (0..100_000).step_by(8_000) {
            assert!(t.remaining(now) < last || last == 0.0);
            last = t.remaining(now);
        }
        assert_eq!(last, 0.0);
        for tick in 0..20 {
            t = Travel::advance(Some(t), band, 22, tick * 10_000, ());
            assert!(t.edges.len() <= 4 && t.remaining(tick * 10_000) <= 88.0);
        }
        t = Travel::advance(Some(t), band, -22, 240_000, ());
        assert!(t.remaining(240_000) <= 0.0);
        assert_eq!(t.edges.len(), 1);
        assert_eq!(t.remaining(340_000), 0.0);
    }
}
