// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Block and Chat move completed commands off the live grid. Keep only a
//! bounded, already masked tail while the local broker is connected. Never
//! read persisted cards, shell metadata or command strings from the host.
use crate::terminal_remote::{
    wire::{
        HistoryPage, Run, CARD_BYTES, CARD_RUNS, HISTORY, MAX_ROWS, MAX_RUNS, MAX_TEXT, PAGE_ROWS,
    },
    Reply,
};
use jterm_engine::terminal::Terminal;
use std::collections::VecDeque;
use std::ops::Range;

// The wire tail is still at most 48 rows. Extra rows only travel on demand.
const CACHE_ROWS: usize = 4 * PAGE_ROWS;
const CACHE_BYTES: usize = 4 * CARD_BYTES;
const CACHE_RUNS: usize = 4 * CARD_RUNS;
const CACHE_CARDS: usize = 48;

struct Card {
    visible: Box<dyn Fn() -> bool>,
    rows: Vec<Vec<Run>>,
    cols: usize,
    clipped: bool,
    first: u64,
    // Source ordinals let an in-progress walk survive command completion
    // and the host's automatic grid reset. No lookup by text or distance.
    source: Range<u64>,
    reverse: bool,
}

#[derive(Default)]
pub(super) struct Cards {
    next: u64,
    cards: VecDeque<Card>,
}

impl Cards {
    pub(super) fn clear(&mut self) {
        self.cards.clear();
        // Keep monotonically increasing IDs even across clears.
    }

    pub(super) fn capture(&mut self, t: &Terminal, visible: impl Fn() -> bool + 'static) {
        if t.publication_held() || t.alternate_screen_active() {
            return;
        }
        let Ok(grid) = t.frame() else { return };
        let Reply::Frame { mut frame } = Reply::hosted_with_history(&grid, Some(t)) else {
            return;
        };
        // At most three additional bounded captures, and only at the point
        // where the underlying engine would discard this command's output.
        for _ in 0..3 {
            if frame.history_cursor.is_empty() || frame.rows.len() >= CACHE_ROWS {
                break;
            }
            let Reply::History(page) = Reply::hosted_history(t, &frame.history_cursor) else {
                break;
            };
            frame.cols = frame.cols.max(page.cols);
            frame.clipped |= page.clipped;
            frame.history_cursor = page.cursor;
            frame.history += page.rows.len();
            frame.rows.splice(0..0, page.rows);
        }
        if !frame.history_cursor.is_empty() {
            // Do not join an older command across a gap in this one.
            self.clear();
            frame.clipped = true;
        }
        let cols = frame.cols;
        let clipped = frame.clipped;
        let history = frame.history;
        let rows = frame.into_card_rows();
        if rows.is_empty() {
            return;
        }
        let Some(next) = self.next.checked_add(rows.len() as u64) else {
            self.clear();
            return;
        };
        let start = t.history_extent().end.saturating_sub(history as u64);
        self.cards.push_back(Card {
            first: self.next,
            source: start..start + history.min(rows.len()) as u64,
            reverse: grid.reverse_video(),
            visible: Box::new(visible),
            rows,
            cols,
            clipped,
        });
        self.next = next;
        self.trim();
    }

    fn trim(&mut self) {
        let (mut lines, mut bytes, mut runs) = (0, 0, 0);
        let mut keep = 0;
        for card in self.cards.iter_mut().rev().take(CACHE_CARDS) {
            let count = card
                .rows
                .iter()
                .rev()
                .take_while(|row| {
                    lines += 1;
                    bytes += row.iter().map(|run| run.0.len()).sum::<usize>();
                    runs += row.len();
                    lines <= CACHE_ROWS && bytes <= CACHE_BYTES && runs <= CACHE_RUNS
                })
                .count();
            if count == 0 {
                break;
            }
            keep += 1;
            let skip = card.rows.len() - count;
            if skip > 0 {
                card.rows.drain(..skip);
                card.rows.shrink_to_fit();
                card.first += skip as u64;
                card.source.start = (card.source.start + skip as u64).min(card.source.end);
                card.clipped = true;
                break;
            }
        }
        if keep < self.cards.len() {
            self.cards.drain(..self.cards.len() - keep);
            if let Some(first) = self.cards.front_mut() {
                first.clipped = true;
            }
        }
    }

    // The target, if present, is the exact next row. If it was removed or
    // collapsed a previously issued continuation must not silently jump.
    fn older(
        &self,
        mut target: Option<u64>,
        limit: usize,
        mut bytes: usize,
        mut runs: usize,
    ) -> Option<HistoryPage> {
        let mut page = HistoryPage {
            rows: Vec::new(),
            cursor: String::new(),
            cols: 1,
            clipped: false,
        };
        'cards: for card in self.cards.iter().rev() {
            let take = if let Some(id) = target {
                if card.first > id {
                    continue;
                }
                let index = usize::try_from(id - card.first).ok()?;
                if index >= card.rows.len() || !(card.visible)() {
                    return None;
                }
                target = None;
                index + 1
            } else if (card.visible)() {
                card.rows.len()
            } else {
                continue;
            };
            for (index, row) in card.rows[..take].iter().enumerate().rev() {
                let len = row.iter().map(|run| run.0.len()).sum::<usize>();
                if page.rows.len() >= limit || len > bytes || row.len() > runs {
                    page.cursor = format!("c{:016x}", card.first + index as u64);
                    break 'cards;
                }
                bytes -= len;
                runs -= row.len();
                page.cols = page.cols.max(card.cols);
                page.clipped |= card.clipped;
                page.rows.push(row.clone());
            }
        }
        page.rows.reverse();
        target.is_none().then_some(page)
    }

    pub(super) fn prepend(&self, mut reply: Reply) -> Reply {
        if let Reply::Frame { frame } = &mut reply {
            if frame.alternate || !frame.history_cursor.is_empty() {
                return reply;
            }
            let limit = MAX_ROWS
                .saturating_sub(frame.rows.len())
                .min(HISTORY.saturating_sub(frame.history));
            if let Some(page) = self.older(None, limit, CARD_BYTES, CARD_RUNS) {
                frame.history_cursor = page.cursor;
                frame.history += page.rows.len();
                frame.clipped |= page.clipped;
                frame.rows.splice(0..0, page.rows);
            }
        }
        reply
    }

    pub(super) fn history(&self, t: &Terminal, cursor: &str) -> Reply {
        if t.publication_held() {
            return Reply::Busy;
        }
        if t.alternate_screen_active() {
            return Reply::Expired;
        }
        let target = if let Some((before, reverse)) = Reply::hosted_endpoint(cursor) {
            match Reply::hosted_history(t, cursor) {
                Reply::History(mut page) => {
                    // The oldest active row may border a completed command.
                    if page.cursor.is_empty() {
                        if let Some(previous) = self.older(None, 0, 0, 0) {
                            page.cursor = previous.cursor;
                        }
                    }
                    return Reply::History(page);
                }
                Reply::Expired => {
                    let Some(row) = before.checked_sub(1) else {
                        return Reply::Expired;
                    };
                    self.cards
                        .iter()
                        .rev()
                        .find(|card| card.reverse == reverse && card.source.contains(&row))
                        .map(|card| card.first + (row - card.source.start))
                }
                other => return other,
            }
        } else {
            cursor
                .strip_prefix('c')
                .filter(|id| id.len() == 16)
                .and_then(|id| u64::from_str_radix(id, 16).ok())
        };
        let Some(id) = target else {
            return Reply::Expired;
        };
        match self.older(Some(id), PAGE_ROWS, MAX_TEXT, MAX_RUNS) {
            Some(page) if !page.rows.is_empty() => Reply::History(page),
            _ => Reply::Expired,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_remote::wire::Frame;
    use std::{cell::Cell, rc::Rc};

    fn output(t: &mut Terminal, indices: std::ops::Range<usize>) {
        for n in indices {
            t.feed(format!("\x1b[31m{n:04} 早\x1b[0;8mSECRET\x1b[0m\r\n").as_bytes())
                .unwrap();
        }
    }

    fn live(cards: &Cards, t: &Terminal) -> Frame {
        let reply = Reply::hosted_with_history(&t.frame().unwrap(), Some(t));
        let Reply::Frame { frame } = cards.prepend(reply) else {
            panic!()
        };
        assert!(!serde_json::to_string(&frame).unwrap().contains("SECRET"));
        frame
    }

    fn page(cards: &Cards, t: &Terminal, cursor: &str) -> HistoryPage {
        let reply = cards.history(t, cursor);
        let Reply::History(p) = reply else {
            panic!("no page for {cursor}")
        };
        assert!(p.valid());
        assert!(!serde_json::to_string(&p).unwrap().contains("SECRET"));
        p
    }

    fn older(cards: &Cards, t: &Terminal, mut cursor: String) -> Vec<String> {
        let mut rows = Vec::new();
        while !cursor.is_empty() {
            let p = page(cards, t, &cursor);
            assert_ne!(cursor, p.cursor);
            cursor = p.cursor;
            rows.splice(0..0, p.rows.iter().map(|r| r[0].0.clone()));
            assert!(rows.len() <= 1000);
        }
        rows
    }

    fn expected(range: std::ops::Range<usize>) -> Vec<String> {
        range.map(|n| format!("{n:04} 早")).collect()
    }

    #[test]
    fn history_continues_across_live_output_and_grid_reset_without_skips() {
        let mut t = Terminal::new(4, 40).unwrap();
        let mut cards = Cards::default();
        output(&mut t, 0..123);
        let before = live(&cards, &t);
        assert!(before.history_cursor.starts_with('h'));
        assert_eq!(
            older(&cards, &t, before.history_cursor.clone()),
            expected(0..72)
        );
        // A new command has taken over the very same embedded grid.
        output(&mut t, 123..145);
        cards.capture(&t, || true);
        t.feed(b"\x1bc").unwrap();
        output(&mut t, 145..260);
        assert_eq!(older(&cards, &t, before.history_cursor), expected(0..72));
        let after = live(&cards, &t);
        assert_eq!(after.history, HISTORY);
        assert_eq!(after.rows[0][0].0, "0209 早");
        assert_eq!(older(&cards, &t, after.history_cursor), expected(0..209));
        cards.capture(&t, || true);
        t.feed(b"\x1bc").unwrap();
        let reset = live(&cards, &t);
        assert!(reset.history_cursor.starts_with('c'));
        assert_eq!(reset.rows[0][0].0, "0212 早");
        assert_eq!(older(&cards, &t, reset.history_cursor), expected(0..212));
    }

    #[test]
    fn hidden_cleared_or_evicted_cards_cannot_be_read_through_previous_cursors() {
        let mut t = Terminal::new(4, 40).unwrap();
        let mut cards = Cards::default();
        let visible = Rc::new(Cell::new(true));
        let shown = visible.clone();
        output(&mut t, 0..128);
        cards.capture(&t, move || shown.get());
        t.feed(b"\x1bc").unwrap();
        let cursor = live(&cards, &t).history_cursor;
        assert!(!cursor.is_empty());
        visible.set(false);
        assert!(matches!(cards.history(&t, &cursor), Reply::Expired));
        let hidden = live(&cards, &t);
        assert!(hidden.history_cursor.is_empty() && hidden.history == 0);
        visible.set(true);
        assert_eq!(older(&cards, &t, cursor.clone()), expected(0..80));
        t.feed(b"\x1b[?1049h").unwrap();
        assert!(matches!(cards.history(&t, &cursor), Reply::Expired));
        assert_eq!(live(&cards, &t).history, 0);
        t.feed(b"\x1b[?1049l").unwrap();
        cards.clear();
        output(&mut t, 128..256);
        cards.capture(&t, || true);
        t.feed(b"\x1bc").unwrap();
        assert!(matches!(cards.history(&t, &cursor), Reply::Expired));
        let cursor = live(&cards, &t).history_cursor;
        for start in [256, 384, 512] {
            output(&mut t, start..start + 128);
            cards.capture(&t, || true);
            t.feed(b"\x1bc").unwrap();
        }
        assert!(matches!(cards.history(&t, &cursor), Reply::Expired));
        let live = live(&cards, &t);
        assert_eq!(older(&cards, &t, live.history_cursor), expected(256..592));
        assert_eq!(
            cards.cards.iter().map(|c| c.rows.len()).sum::<usize>(),
            CACHE_ROWS
        );
    }

    #[test]
    fn retention_is_bounded_even_for_many_tiny_cards_or_one_large_command() {
        let mut cards = Cards::default();
        let mut t = Terminal::new(4, 40).unwrap();
        t.set_history_row_limit(1200);
        for n in 0..100 {
            output(&mut t, n..n + 1);
            cards.capture(&t, || true);
            t.feed(b"\x1bc").unwrap();
        }
        assert_eq!(cards.cards.len(), CACHE_CARDS);
        output(&mut t, 100..1100);
        cards.capture(&t, || true);
        t.feed(b"\x1bc").unwrap();
        assert_eq!(cards.cards.len(), 1);
        assert!(cards.cards[0].clipped);
        let live = live(&cards, &t);
        assert!(live.clipped);
        let rows = older(&cards, &t, live.history_cursor);
        assert_eq!(rows, expected(1100 - HISTORY - rows.len()..1100 - HISTORY));
        assert!(rows.len() <= CACHE_ROWS - HISTORY);
    }
}
