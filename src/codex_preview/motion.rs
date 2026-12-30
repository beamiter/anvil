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
    // Most rows are padded ASCII. Check that physical cell directly. On
    // mixed rows measure each run once, even for dense box-drawing tables.
    if row.as_bytes().get(..col)?.is_ascii() {
        return row[col..].starts_with('│').then_some(col);
    }
    let mut start = 0;
    let mut x = 0;
    for (i, _) in row.match_indices('│') {
        x += width(&row[start..i]);
        if x >= col {
            return (x == col).then_some(i);
        }
        x += 1;
        start = i + '│'.len_utf8();
    }
    None
}

pub(super) fn detect_columns(
    old: &str,
    new: &str,
    direction: i32,
    width: impl Fn(&str) -> usize + Copy,
) -> Option<(Shift, Columns)> {
    // A new tab can share the previous tab's divider and much of its
    // source. Only compare fixed headers, never the scrolling chat title.
    fn header(first: &str, width: impl Fn(&str) -> usize) -> Option<(Columns, &str, &str)> {
        let Some((left, rest)) = first.split_once('│') else {
            return Some((Columns::All, "", ""));
        };
        let center = left.trim_start().starts_with("Command Center");
        let file = rest.contains('×');
        if !center && !file {
            return Some((Columns::All, "", ""));
        }
        let a = width(left);
        if a < 8 {
            return None;
        }
        match rest.split_once('│') {
            None if center => Some((Columns::Left(a), left, "")),
            None => Some((Columns::Left(a), "", rest)),
            Some((middle, right)) if center && right.contains('×') && !right.contains('│') => {
                let b = a + 1 + width(middle);
                (b > a + 1).then_some((Columns::Between(a, b), left, right))
            }
            _ => None,
        }
    }
    let old_header = old.split_once('\n')?.0;
    let new_header = new.split_once('\n')?.0;
    let layout = header(old_header, width)?;
    if old_header != new_header && header(new_header, width)? != layout {
        return None;
    }
    let (a, b) = match layout.0 {
        Columns::All => return detect(old, new, direction).map(|s| (s, Columns::All)),
        Columns::Left(a) => (a, None),
        Columns::Between(a, b) => (a, Some(b)),
        Columns::Right(_) => return None,
    };
    fn split(
        text: &str,
        a: usize,
        b: Option<usize>,
        width: impl Fn(&str) -> usize + Copy,
    ) -> Option<[Vec<&str>; 3]> {
        // Estimate from the last divider without making a second grid pass.
        // Padding and multi-byte characters can only raise this estimate.
        let rows = (text.len() / (b.unwrap_or(a) + 1)).min(512);
        let mut panes = [
            Vec::with_capacity(rows),
            Vec::with_capacity(rows),
            Vec::with_capacity(if b.is_some() { rows } else { 0 }),
        ];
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
    // The score depends only on the source row and the unshifted
    // destination. Ignore unchanged rows before scanning whitespace.
    // Padded terminal rows need only a leading trim to establish ink.
    let votes = |i: usize| from[i] != to[i] && !from[i].trim_start().is_empty();
    let mut best = None;
    let mut score = 2;
    for distance in 1..=(n / 3).min(12) {
        // A longer shift cannot even tie the current overlap. Equal scores
        // must still be evaluated because they can cancel ambiguous motion.
        if end - top < distance + score {
            break;
        }
        let mut start = top;
        let mut weight = 0;
        let mut first = None;
        let mut distinct = false;
        let limit = end - distance;
        for i in top..limit {
            if from[i] != to[i + distance] {
                start = i + 1;
                if limit - start < score {
                    break;
                }
                weight = 0;
                first = None;
                distinct = false;
                continue;
            }
            if votes(i) {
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
        // A complete translation already accounts for all possible
        // votes. Every larger shift loses the last source row, so only
        // stop if that row voted. Otherwise a tie can still cancel it.
        if start == top && weight == score && votes(limit - 1) {
            break;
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
    fn divider_skips_ascii_measurement_and_bounds_work_on_tables() {
        assert_eq!(divider("abc     │ chat", 8, |_| panic!()), Some(8));
        let table = "│a".repeat(100);
        let scanned = std::cell::Cell::new(0);
        assert_eq!(
            divider(&table, 160, |s| {
                scanned.set(scanned.get() + s.len());
                s.chars().count()
            }),
            Some(320)
        );
        assert!(scanned.get() <= table.len());
        assert_eq!(divider("│a│b", 1, str::len), None);
    }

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
        assert!(moving(&a, &b.replace("文件.rs", "别名.rs")).is_none());
        assert!(moving(&a, &b.replace("Command Center", "Command Picker")).is_none());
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
        assert!(detect_columns(&a, &b.replace("文件.rs", "别名.rs"), 1, w).is_none());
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
    fn pruned_motion_matches_exhaustive_runs_in_both_directions() {
        // Enumerate entire runs before scoring, without pruning or relying
        // on the order in which equal candidates are encountered.
        fn exhaustive(from: &[&str], to: &[&str]) -> Option<Shift> {
            let top = (0..from.len()).find(|&i| from[i] != to[i])?;
            let end = (top..from.len()).rfind(|&i| from[i] != to[i])? + 1;
            let mut candidates = Vec::new();
            for distance in 1..=(from.len() / 3).min(12) {
                let mut i = top;
                while i + distance < end {
                    let start = i;
                    let mut votes = Vec::new();
                    while i + distance < end && from[i] == to[i + distance] {
                        if !from[i].trim().is_empty() && from[i] != to[i] {
                            votes.push(from[i]);
                        }
                        i += 1;
                    }
                    if votes.len() >= 3 && votes.iter().any(|row| *row != votes[0]) {
                        candidates.push((
                            votes.len(),
                            Shift {
                                band: start..i + distance,
                                rows: distance as i32,
                            },
                        ));
                    }
                    i += 1;
                }
            }
            candidates.sort_unstable_by_key(|(score, _)| *score);
            let (score, winner) = candidates.pop()?;
            candidates
                .last()
                .is_none_or(|other| other.0 != score)
                .then_some(winner)
        }

        let lines = ["", "   ", "\u{3000}", "a   ", "b", "c", "中文", "👩‍💻"];
        let mut seed = 137u32;
        let mut pick = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            lines[(seed >> 29) as usize]
        };
        for n in [6, 9, 27, 48, 512] {
            for step in 0..96 {
                let from: Vec<_> = (0..n).map(|_| pick()).collect();
                let distance = 1 + step % (n / 3).min(12);
                let mut to = from.clone();
                to.rotate_right(distance);
                if step % 3 == 0 {
                    to[n / 2] = pick();
                    to[n - 1] = from[n - 1];
                }
                let mut expected = exhaustive(&from, &to);
                assert_eq!(match_rows(&from, &to, 1), expected);
                if let Some(shift) = &mut expected {
                    shift.rows = -shift.rows;
                }
                assert_eq!(match_rows(&to, &from, -1), expected);
            }
        }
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
