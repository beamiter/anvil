//! Compact positions for literal searches in rendered conversation text.
//! The client bounds loaded text, but a one-letter query can still match
//! millions of times. Keep neither a GTK reference nor a range per result.
use regex::Regex;
use std::ops::Range;

const STRIDE: usize = 64;

pub(super) struct Spans {
    first: Range<usize>,
    checkpoints: Vec<usize>,
    count: usize,
}

impl Spans {
    pub(super) fn index(text: &str, pattern: &Regex, one: bool) -> Option<Self> {
        let mut matches = pattern.find_iter(text);
        let mut spans = Self {
            first: matches.next()?.range(),
            checkpoints: Vec::new(),
            count: 1,
        };
        if one {
            return Some(spans);
        }
        // Only case-insensitive literals reach this branch. A one-byte
        // match followed by ASCII lets us count dense labels in one pass.
        // Fall back to the full pattern for Unicode (e.g. k and K).
        let tail = &text[spans.first.end..];
        if spans.first.len() == 1 && tail.is_ascii() {
            let needle = text.as_bytes()[spans.first.start];
            for (offset, byte) in tail.bytes().enumerate() {
                if byte.eq_ignore_ascii_case(&needle) {
                    spans.push(spans.first.end + offset);
                }
            }
        } else {
            for found in matches {
                spans.push(found.start());
            }
        }
        Some(spans)
    }

    fn push(&mut self, start: usize) {
        if self.count.is_multiple_of(STRIDE) {
            self.checkpoints.push(start);
        }
        self.count += 1;
    }

    pub(super) fn len(&self) -> usize {
        self.count
    }

    pub(super) fn at<T: AsRef<str>>(
        &self,
        ordinal: usize,
        pattern: &Regex,
        text: impl FnOnce() -> T,
    ) -> Option<Range<usize>> {
        if ordinal >= self.count {
            return None;
        }
        // The common case needs no copy of GtkLabel's text on navigation.
        if ordinal == 0 {
            return Some(self.first.clone());
        }
        // Our expressions are non-empty literals without boundary assertions.
        // Starting at a known match preserves non-overlap even for "aa" in
        // "aaaaa". Unicode case folding can change the width of a match.
        let start = match ordinal / STRIDE {
            0 => self.first.start,
            block => self.checkpoints[block - 1],
        };
        let text = text();
        let hit = pattern
            .find_iter(text.as_ref().get(start..)?)
            .nth(ordinal % STRIDE)?;
        Some(start + hit.start()..start + hit.end())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Keep,
    NewTerm,
    Previous,
    Next,
    PreviousMessage,
    NextMessage,
    First,
    Last,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Cursor {
    pub row: usize,
    pub ordinal: usize,
    pub index: usize,
    pub total: usize,
}

// Preserve the entry and its local ordinal while earlier history is loaded.
// Never flatten the entire conversation into one element per occurrence.
pub(super) fn cursor(
    rows: impl IntoIterator<Item = (u64, usize)>,
    selected: Option<(u64, usize)>,
    step: Step,
) -> Option<Cursor> {
    let mut total = 0;
    let mut local = 0;
    let mut current = 0;
    let mut groups = Vec::new();
    for (row, (id, count)) in rows.into_iter().enumerate() {
        if count == 0 {
            continue;
        }
        if let Some((_, ordinal)) = selected.filter(|&(old, _)| old == id) {
            current = groups.len();
            local = ordinal.min(count - 1);
        }
        groups.push((row, total, count));
        total += count;
    }
    let (_, _, count) = *groups.get(current)?;
    let previous = (current + groups.len() - 1) % groups.len();
    let next = (current + 1) % groups.len();
    let (group, ordinal) = match step {
        Step::Keep => (current, local),
        Step::NewTerm => (current, 0),
        Step::Previous if local > 0 => (current, local - 1),
        Step::Previous => (previous, groups[previous].2 - 1),
        Step::Next if local + 1 < count => (current, local + 1),
        Step::Next => (next, 0),
        Step::PreviousMessage => (previous, 0),
        Step::NextMessage => (next, 0),
        Step::First => (0, 0),
        Step::Last => (groups.len() - 1, groups.last()?.2 - 1),
    };
    let (row, start, _) = groups[group];
    Some(Cursor {
        row,
        ordinal,
        index: start + ordinal,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::RegexBuilder;

    #[test]
    fn sparse_index_preserves_utf8_width_overlap_and_single_message_browsing() {
        for (text, term) in [
            ("... K kKK".repeat(90), "k"),
            (" KkkK ".repeat(120), "K"),
            (" sS ".repeat(120), "ſ"),
            ("...".repeat(180), "\\."),
            ("aaaaa-aa-aaaan ".repeat(120), "aa"),
            ("界界，界 界界".repeat(120), "界"),
        ] {
            let pattern = RegexBuilder::new(term)
                .case_insensitive(true)
                .build()
                .unwrap();
            let spans = Spans::index(&text, &pattern, false).unwrap();
            let expected: Vec<_> = pattern.find_iter(&text).map(|m| m.range()).collect();
            assert_eq!(spans.len(), expected.len());
            assert_eq!(spans.checkpoints.len(), (expected.len() - 1) / STRIDE);
            for (index, range) in expected.iter().enumerate().rev() {
                assert_eq!(spans.at(index, &pattern, || &text), Some(range.clone()));
            }
            assert!(spans.at(expected.len(), &pattern, || &text).is_none());
            let first = Spans::index(&text, &pattern, true).unwrap();
            assert_eq!(first.len(), 1);
            assert_eq!(
                first.at(0, &pattern, || -> &str { panic!("no reread") }),
                Some(expected[0].clone())
            );
            assert!(Spans::index("", &pattern, false).is_none());
        }
    }

    #[test]
    fn navigation_wraps_between_occurrences_and_can_skip_dense_messages() {
        use Step::*;
        let rows = [(6, 0), (1, 5), (9, 0), (0, 2), (7, 1)];
        let at = |selected, step| {
            let cursor = cursor(rows, selected, step).unwrap();
            assert_eq!(cursor.total, 8);
            (cursor.row, cursor.ordinal, cursor.index)
        };
        assert_eq!(at(None, Keep), (1, 0, 0));
        assert_eq!(at(Some((1, 3)), Next), (1, 4, 4));
        assert_eq!(at(Some((1, 4)), Next), (3, 0, 5));
        assert_eq!(at(Some((1, 2)), NextMessage), (3, 0, 5));
        assert_eq!(at(Some((0, 1)), PreviousMessage), (1, 0, 0));
        assert_eq!(at(Some((0, 0)), Previous), (1, 4, 4));
        assert_eq!(at(Some((0, 1)), Previous), (3, 0, 5));
        assert_eq!(at(Some((1, 0)), Previous), (4, 0, 7));
        assert_eq!(at(Some((7, 0)), Next), (1, 0, 0));
        assert_eq!(at(Some((1, 2)), Last), (4, 0, 7));
        assert_eq!(at(Some((1, 2)), First), (1, 0, 0));
        assert_eq!(at(Some((0, 1)), NewTerm), (3, 0, 5));
        assert_eq!(at(Some((1, 20)), Keep), (1, 4, 4));
        assert_eq!(at(Some((2, 1)), Keep), (1, 0, 0));
        assert_eq!(cursor([(1, 0)], None, Next), None);
        let dense = cursor([(3, 2_000_000)], Some((3, 0)), Previous).unwrap();
        assert_eq!(dense.index, 1_999_999);
    }
}
