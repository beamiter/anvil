// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Read-only physical scrollback. Never scroll the desktop or synthesize
//! terminal input. A continuation names retained rows, not their distance
//! from the live prompt, so appending output cannot move the reader.
use super::{Builder, CellGrapheme, Frame, NativeRichRow, Reply, RetainedHistory, ScrollbackLine};
use crate::terminal_remote::wire::{HistoryPage, MAX_COLS, PAGE_ROWS};
use jterm_engine::terminal::{HistoryPage as PhysicalPage, Terminal};
use jterm_engine::{RawRowId, ScrollbackContent, TerminalGrid};
use std::ops::Range;

impl Frame {
    /// Hosted engines expose stable physical ordinals. At a resize that
    /// reuses rows for the grid the engine retires the old ordinals too.
    pub(crate) fn hosted_cursor(&mut self, extent: Range<u64>, reverse: bool) {
        let before = extent.end.saturating_sub(self.history as u64);
        if !self.alternate && before > extent.start {
            self.history_cursor = format!("h{before:016x}{}", u8::from(reverse));
        }
    }
}

impl Builder {
    /// A page may end early. If this row would exhaust a byte or paint
    /// budget, put the entire row on the next page, including its styles.
    /// The very first row must make progress even at the configured caps.
    fn archive_row<'a>(
        &mut self,
        width: usize,
        glyphs: impl Iterator<Item = CellGrapheme<'a>>,
    ) -> bool {
        let clipped = self.frame.clipped;
        if (!self.push(glyphs, None) || self.runs_left == 0) && self.frame.rows.len() > 1 {
            self.frame.rows.pop();
            self.frame.clipped = clipped;
            return false;
        }
        self.archive_width(width);
        true
    }

    fn archive_width(&mut self, width: usize) {
        self.frame.clipped |= width > MAX_COLS;
        if self.frame.history + 1 == self.frame.rows.len() {
            // A standalone page may mix original widths after a resize. A
            // live frame, on the other hand, keeps its actual grid geometry.
            self.frame.cols = self.frame.cols.max(width.min(MAX_COLS));
        }
        self.frame.history += 1;
    }

    pub(super) fn hosted_rows(&mut self, page: &PhysicalPage) {
        for i in (0..page.row_count).rev() {
            let Some(line) = page.row(i) else {
                self.frame.clipped = true;
                break;
            };
            if page.row_clusters(i).next().is_none() && self.push_plain(&line.cells, |_| false) {
                self.archive_width(line.cells.len());
            } else if !self.archive_row(line.cells.len(), page.row_graphemes(i)) {
                break;
            }
        }
    }

    /// A native grid taller than the live projection can extend above the
    /// visible 160 rows. Treat the omitted grid and its retained rows as one
    /// physical sequence. Read only the ID above the boundary on a live poll.
    pub(super) fn native_rows(
        &mut self,
        grid: &TerminalGrid,
        history: &RetainedHistory<ScrollbackLine>,
        mut before: usize,
        limit: usize,
        shift: usize,
    ) {
        while before > 0 && self.frame.history < limit {
            let index = before - 1;
            let source = if let Some(line) = history.get(index) {
                // Storage kind is only a hint. Prove every decoded cell and
                // annotation plain before taking the same path as live text.
                if !self.reverse
                    && line.columns() <= MAX_COLS
                    && matches!(line.content(), ScrollbackContent::Plain(text, _) if text.is_ascii())
                    && self.push_plain(&line.decompress(), |col| {
                        NativeRichRow::retained_cluster(line, col).is_some()
                    })
                {
                    self.archive_width(line.columns());
                    before = index;
                    continue;
                }
                NativeRichRow::retained(line, jterm_engine::MAX_TERMINAL_COLS)
            } else {
                NativeRichRow::live(grid, index - history.len(), grid.cols())
            };
            let Ok(row) = source else {
                self.frame.clipped = true;
                break;
            };
            if !self.archive_row(row.columns(), row.graphemes()) {
                break;
            }
            before = index;
        }
        if let Some(index) = before.checked_sub(1) {
            if let Some(id) = native_id(grid, history, index).get() {
                // Keep the search hint in the original walk's coordinates.
                // Re-reading this page after eviction must generate the same
                // continuation for an adjacent cached page on the phone.
                let hint = index + shift;
                self.frame.history_cursor =
                    format!("n{id:016x}{hint:016x}{}", u8::from(self.reverse));
            } else {
                // Untracked rows must never silently become someone else's
                // row if the ring rotates.
                self.frame.clipped = true;
            }
        }
    }

    fn page(mut self) -> Reply {
        if self.frame.rows.is_empty() {
            return Reply::Expired;
        }
        self.frame.rows.reverse();
        Reply::History(HistoryPage {
            rows: self.frame.rows,
            cols: self.frame.cols,
            cursor: self.frame.history_cursor,
            clipped: self.frame.clipped,
        })
    }
}

fn native_id(
    grid: &TerminalGrid,
    history: &RetainedHistory<ScrollbackLine>,
    index: usize,
) -> RawRowId {
    history.get(index).map_or_else(
        || grid.row_id(index - history.len()),
        ScrollbackLine::raw_row_id,
    )
}

fn parse_cursor(cursor: &str, kind: char, digits: usize) -> Option<(&str, bool)> {
    let tail = cursor.strip_prefix(kind)?;
    if !tail.is_ascii() || tail.len() != digits + 1 {
        return None;
    }
    let (body, flag) = tail.split_at(digits);
    match flag {
        "0" => Some((body, false)),
        "1" => Some((body, true)),
        _ => None,
    }
}

impl Reply {
    pub(crate) fn hosted_endpoint(cursor: &str) -> Option<(u64, bool)> {
        let (hex, reverse) = parse_cursor(cursor, 'h', 16)?;
        Some((u64::from_str_radix(hex, 16).ok()?, reverse))
    }

    /// The owner validates the requested exclusive endpoint against a single
    /// snapshot and returns that snapshot's oldest physical row plus its page.
    #[allow(dead_code)] // GTK runtime shells own their terminal on a worker.
    pub(crate) fn observed_history(
        cursor: &str,
        read: impl FnOnce(u64, usize) -> Result<Option<(u64, PhysicalPage)>, String>,
    ) -> Self {
        let Some((before, reverse)) = Self::hosted_endpoint(cursor) else {
            return Self::Expired;
        };
        let (oldest, page) = match read(before, PAGE_ROWS) {
            Ok(Some(page)) => page,
            Ok(None) => return Self::Expired,
            Err(_) => return Self::Busy,
        };
        let mut b = Builder::new(1, false, reverse);
        b.hosted_rows(&page);
        b.frame.hosted_cursor(oldest..before, reverse);
        b.page()
    }

    #[allow(dead_code)] // Aether and GTK embedded panes.
    pub(crate) fn hosted_history(terminal: &Terminal, cursor: &str) -> Self {
        if terminal.publication_held() {
            return Self::Busy;
        }
        Self::observed_history(cursor, |before, limit| {
            let extent = terminal.history_extent();
            if before <= extent.start || before > extent.end {
                return Ok(None);
            }
            let page = terminal.history_page((extent.end - before) as usize, limit)?;
            Ok(Some((extent.start, page)))
        })
    }

    pub(super) fn native_history(
        grid: &TerminalGrid,
        history: &RetainedHistory<ScrollbackLine>,
        cursor: &str,
    ) -> Self {
        let Some((hex, reverse)) = parse_cursor(cursor, 'n', 32) else {
            return Self::Expired;
        };
        let (id, index) = hex.split_at(16);
        let (Ok(id), Ok(index)) = (
            u64::from_str_radix(id, 16),
            usize::from_str_radix(index, 16),
        ) else {
            return Self::Expired;
        };
        // A retained prefix eviction only shifts the target toward the
        // front. Bound the number of cheap ID comparisons independently of
        // terminal size. No other rows need to be decoded during the lookup.
        const MAX_SHIFT: usize = 65_536;
        let ceiling = (history.len() + grid.rows()).min(index.saturating_add(1));
        let Some(found) = (0..ceiling)
            .rev()
            .take(MAX_SHIFT)
            .find(|&row| native_id(grid, history, row).get() == Some(id))
        else {
            return Self::Expired;
        };
        let mut b = Builder::new(1, false, reverse);
        b.native_rows(grid, history, found + 1, PAGE_ROWS, index - found);
        b.page()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_remote::wire::{Run, HISTORY, MAX_REPLY};
    use jterm_engine::TerminalCell;

    fn frame(t: &Terminal) -> Frame {
        let Reply::Frame { frame } = Reply::hosted_with_history(&t.frame().unwrap(), Some(t))
        else {
            panic!("expected live frame");
        };
        frame
    }

    fn page(reply: Reply) -> HistoryPage {
        let bytes = serde_json::to_string(&reply).unwrap();
        assert!(bytes.len() <= MAX_REPLY);
        assert!(!bytes.contains("SECRET"));
        assert!(!bytes.contains("private.invalid"));
        let Reply::History(p) = reply else {
            panic!("expected history, got {bytes}");
        };
        assert!(p.valid());
        p
    }

    fn text(row: &[Run]) -> String {
        row.iter().map(|r| r.0.as_str()).collect()
    }

    #[test]
    fn hosted_pages_keep_physical_rows_styles_and_clusters_while_output_appends() {
        let mut t = Terminal::new(4, 80).unwrap();
        t.enable_grapheme_clusters();
        t.set_history_row_limit(500);
        for n in 0..290 {
            let line = format!("\x1b[31;1m{n:03} 真e\u{301}👩‍💻\x1b[0;8mSECRET\x1b[0m\x1b]8;;https://private.invalid\x07!\x1b]8;;\x07\r\n");
            t.feed(line.as_bytes()).unwrap();
        }
        let live = frame(&t);
        assert_eq!(live.history, HISTORY);
        assert_eq!(live.rows.len(), HISTORY + 4);
        assert!(!live.history_cursor.is_empty());
        let frozen =
            serde_json::to_string(&Reply::hosted_history(&t, &live.history_cursor)).unwrap();
        // Both immutable scrollback and the live grid have changed.
        t.feed(b"MORE\r\nMORE\r\nMORE\r\nMORE\r\nMORE\r\n").unwrap();
        assert_eq!(
            frozen,
            serde_json::to_string(&Reply::hosted_history(&t, &live.history_cursor)).unwrap()
        );
        let mut rows = live.rows;
        let mut cursor = live.history_cursor;
        let mut lengths = Vec::new();
        while !cursor.is_empty() {
            let p = page(Reply::hosted_history(&t, &cursor));
            assert_ne!(cursor, p.cursor);
            assert!(!p.clipped);
            cursor = p.cursor;
            lengths.push(p.rows.len());
            rows.splice(0..0, p.rows);
        }
        assert_eq!(lengths, [96, 96, 47]);
        assert_eq!(rows.len(), 291);
        for (n, row) in rows.iter().take(290).enumerate() {
            assert_eq!(text(row), format!("{n:03} 真e\u{301}👩‍💻      !"));
            assert_eq!((row[0].1, row[0].3), (1, 1));
        }
    }

    #[test]
    fn hosted_cursor_expires_on_clear_trim_or_alternate_and_pauses_while_held() {
        let mut t = Terminal::new(4, 40).unwrap();
        t.set_history_row_limit(160);
        t.feed(&b"same text\r\n".repeat(120)).unwrap();
        let cursor = frame(&t).history_cursor;
        assert!(!cursor.is_empty());
        t.feed(b"\x1b[?2026h").unwrap();
        assert!(matches!(Reply::hosted_history(&t, &cursor), Reply::Busy));
        t.feed(b"\x1b[?2026l\x1b[?1049h").unwrap();
        assert!(frame(&t).history_cursor.is_empty());
        assert!(matches!(Reply::hosted_history(&t, &cursor), Reply::Expired));
        t.feed(b"\x1b[?1049l").unwrap();
        let older = page(Reply::hosted_history(&t, &cursor));
        assert_eq!(older.rows.len(), 69);
        assert!(older.cursor.is_empty());
        t.feed(b"\x1b[3J").unwrap();
        t.feed(&b"same text\r\n".repeat(120)).unwrap();
        assert!(matches!(Reply::hosted_history(&t, &cursor), Reply::Expired));
        let cursor = frame(&t).history_cursor;
        assert!(!cursor.is_empty());
        t.feed(&b"same text\r\n".repeat(200)).unwrap();
        assert!(matches!(Reply::hosted_history(&t, &cursor), Reply::Expired));
    }

    #[test]
    fn costly_paint_starts_a_new_page_before_losing_any_row_or_style() {
        let mut t = Terminal::new(2, 200).unwrap();
        t.set_history_row_limit(200);
        let line = format!("{}\x1b[0m\r\n", "\x1b[31mA\x1b[32mB".repeat(99));
        for _ in 0..127 {
            t.feed(line.as_bytes()).unwrap();
        }
        let live = frame(&t);
        assert!(live.history > 0 && live.history < HISTORY);
        let mut cursor = live.history_cursor;
        let mut rows = live.rows;
        while !cursor.is_empty() {
            let p = page(Reply::hosted_history(&t, &cursor));
            assert!(!p.clipped);
            cursor = p.cursor;
            rows.splice(0..0, p.rows);
        }
        assert_eq!(rows.len(), 128);
        for row in rows.iter().take(127) {
            assert_eq!(row.len(), 198);
            for (i, run) in row.iter().enumerate() {
                let (ch, fg) = if i % 2 == 0 { ("A", 1) } else { ("B", 2) };
                assert_eq!((run.0.as_str(), run.1), (ch, fg));
            }
        }
    }

    fn add_line(history: &mut RetainedHistory<ScrollbackLine>, n: u64) {
        let cells = format!("row {n}")
            .chars()
            .map(|character| TerminalCell {
                character,
                ..TerminalCell::default()
            })
            .collect::<Vec<_>>();
        let mut line = ScrollbackLine::compress(&cells, false);
        line.set_raw_row_id(RawRowId::new(n));
        assert!(history.push_back(line));
    }

    #[test]
    fn native_plain_preflight_matches_masked_graphemes_for_mixed_retained_rows() {
        let grid = TerminalGrid::new(1, 1);
        let mut history = RetainedHistory::with_byte_limit(1 << 20);
        for width in [96, MAX_COLS, MAX_COLS + 2] {
            for kind in 0..6 {
                let mut cells = vec![TerminalCell::default(); width];
                for (i, ch) in "simple log".chars().enumerate() {
                    cells[i].character = ch;
                }
                match kind {
                    0 => (),
                    1 => {
                        for (i, ch) in "SECRET".chars().enumerate() {
                            cells[12 + i].character = ch;
                            cells[12 + i].flags.set_concealed(true);
                        }
                    }
                    2 => cells[0].foreground = jterm_engine::Color::Rgb(3, 5, 7),
                    3 => cells[0].character = '\u{001f}',
                    4 => {
                        cells[width - 2].character = '宽';
                        cells[width - 2].flags.set_wide(true);
                        cells[width - 1].flags.set_wide_continuation(true);
                    }
                    _ => cells[width - 1].character = '!',
                }
                assert!(history.push_back(ScrollbackLine::compress(&cells, false)));
            }
        }
        for reverse in [false, true] {
            let mut reference = Builder::new(1, false, reverse);
            for line in history.iter().rev() {
                let row = NativeRichRow::retained(line, jterm_engine::MAX_TERMINAL_COLS).unwrap();
                assert!(reference.archive_row(row.columns(), row.graphemes()));
            }
            let mut actual = Builder::new(1, false, reverse);
            actual.native_rows(&grid, &history, history.len(), PAGE_ROWS, 0);
            let actual = page(actual.page());
            assert!(actual.clipped);
            let expected = page(reference.page());
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
    }

    #[test]
    fn native_pages_recover_after_rotation_and_expire_instead_of_reusing_indices() {
        let grid = TerminalGrid::new(1, 1);
        let mut history = RetainedHistory::with_byte_limit(1 << 20);
        for n in 1..=240 {
            add_line(&mut history, n);
        }
        let mut b = Builder::new(80, false, false);
        b.native_rows(&grid, &history, history.len(), HISTORY, 0);
        let cursor = b.frame.history_cursor;
        let p = page(Reply::native_history(&grid, &history, &cursor));
        assert_eq!(text(p.rows.first().unwrap()), "row 97");
        assert_eq!(text(p.rows.last().unwrap()), "row 192");
        history.discard_prefix(21);
        for n in 241..=300 {
            add_line(&mut history, n);
        }
        let q = page(Reply::native_history(&grid, &history, &cursor));
        assert_eq!(
            p.cursor, q.cursor,
            "returning to this page must reconnect to the same older page"
        );
        assert_eq!(text(q.rows.first().unwrap()), "row 97");
        assert_eq!(text(q.rows.last().unwrap()), "row 192");
        let oldest = page(Reply::native_history(&grid, &history, &p.cursor));
        assert_eq!(oldest.rows.len(), 75);
        assert_eq!(text(oldest.rows.first().unwrap()), "row 22");
        assert!(oldest.cursor.is_empty());
        history.discard_prefix(180);
        assert!(matches!(
            Reply::native_history(&grid, &history, &cursor),
            Reply::Expired
        ));
        assert!(matches!(
            Reply::native_history(&grid, &history, &p.cursor),
            Reply::Expired
        ));
    }

    #[test]
    fn tall_native_grids_page_through_omitted_rows_even_after_they_scroll_out() {
        let grid = |start: u64| {
            let mut grid = TerminalGrid::new(300, 12);
            for row in 0..grid.rows() {
                let id = start + row as u64;
                grid.row_ids_mut()[row] = RawRowId::new(id);
                for (col, ch) in format!("row {id}").chars().enumerate() {
                    grid.get_mut(row, col).character = ch;
                }
            }
            grid
        };
        let mut history = RetainedHistory::with_byte_limit(1 << 20);
        for n in 1..=240 {
            add_line(&mut history, n);
        }
        let mut b = Builder::new(12, false, false);
        b.native_rows(&grid(241), &history, history.len() + 140, 0, 0);
        assert!(b.frame.rows.is_empty());
        let cursor = b.frame.history_cursor;
        assert!(!cursor.is_empty());
        let mut previous = None;
        // The target moves from live rows, to a split page, to history.
        for end in [240, 315, 415] {
            let first = history.back().unwrap().raw_row_id().get().unwrap() + 1;
            for n in first..=end {
                add_line(&mut history, n);
            }
            history.trim_oldest(240);
            let grid = grid(end + 1);
            let p = page(Reply::native_history(&grid, &history, &cursor));
            let q = page(Reply::native_history(&grid, &history, &p.cursor));
            let chain = (p.cursor, q.cursor);
            assert_eq!(previous.get_or_insert_with(|| chain.clone()), &chain);
            let rows = q
                .rows
                .iter()
                .chain(&p.rows)
                .map(|row| text(row))
                .collect::<Vec<_>>();
            assert_eq!(
                rows,
                (189..=380)
                    .map(|id| format!("row {id}"))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn malformed_cursors_never_trigger_a_page_capture() {
        for cursor in [
            "",
            "h",
            "h00000000000000001x",
            "h00000000000000002",
            "h000000000000000z0",
            "h00000000000000真",
            "n00000000000000000",
        ] {
            assert!(matches!(
                Reply::observed_history(cursor, |_, _| unreachable!()),
                Reply::Expired
            ));
        }
    }
}
