//! Restrict a literal conversation search to a confirmed question and its
//! following messages. Entry IDs are local to a loaded snapshot, not ordinals.
use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Turn {
    #[default]
    All,
    Number(usize),
    Last,
}

impl Turn {
    pub(super) fn parse(query: &str) -> (Self, &str) {
        let query = query.trim();
        let (head, rest) = query.split_once(char::is_whitespace).unwrap_or((query, ""));
        let selector = |text: &str| {
            if text.eq_ignore_ascii_case("last") {
                Some(Self::Last)
            } else if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
                // Overflow is a non-existent question, like #0.
                Some(Self::Number(text.parse().unwrap_or(0)))
            } else {
                None
            }
        };
        if let Some(turn) = head.strip_prefix('#').and_then(selector) {
            (turn, rest.trim_start())
        } else if head.strip_prefix("##").and_then(selector).is_some() {
            (Self::All, &query[1..])
        } else {
            (Self::All, query)
        }
    }

    // A bare selector gives one short, nonempty anchor per matching message.
    // This also skips the empty assistant item preceding its first stream delta.
    pub(super) fn pattern(self, term: &str) -> Option<Regex> {
        if term.is_empty() {
            return (self != Self::All).then(|| Regex::new(r"\S{1,24}").unwrap());
        }
        RegexBuilder::new(&regex::escape(term))
            .case_insensitive(true)
            .build()
            .ok()
    }

    pub(super) fn bounds<T>(
        self,
        rows: &[T],
        question: impl Fn(&T) -> bool,
    ) -> std::ops::Range<usize> {
        let mut starts = rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| question(row).then_some(i));
        match self {
            Self::All => 0..rows.len(),
            Self::Last => starts.next_back().unwrap_or(rows.len())..rows.len(),
            Self::Number(0) => 0..0,
            Self::Number(n) => {
                let start = starts.nth(n - 1).unwrap_or(rows.len());
                start..starts.next().unwrap_or(rows.len())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_is_a_whole_word_and_supports_literal_issue_numbers() {
        assert_eq!(Turn::parse(" #003\t A  B "), (Turn::Number(3), "A  B"));
        assert_eq!(Turn::parse("#LAST  路径"), (Turn::Last, "路径"));
        for (query, literal) in [
            ("##3", "#3"),
            ("##last x", "#last x"),
            ("#3rd", "#3rd"),
            ("#lastly", "#lastly"),
            ("#1.rs", "#1.rs"),
        ] {
            assert_eq!(Turn::parse(query), (Turn::All, literal));
        }
        assert!(Turn::Last.pattern("").unwrap().find("").is_none());
        assert!(Turn::Last.pattern("src/a.rs").unwrap().is_match("SRC/A.RS"));
        assert!(!Turn::Last.pattern("a.rs").unwrap().is_match("axrs"));
    }

    #[test]
    fn history_order_defines_turns_even_with_gaps_and_pending_echoes() {
        let rows = [None, Some(11), None, Some(2), None, Some(0)];
        let bounds = |query| {
            Turn::parse(query)
                .0
                .bounds(&rows, |id| id.is_some_and(|id| id > 0))
        };
        assert_eq!(bounds("#1"), 1..3);
        assert_eq!(bounds("#last"), 3..6);
        assert_eq!(bounds("#2"), 3..6);
        assert_eq!(bounds("literal"), 0..6);
        for query in ["#0", "#3", "#99999999999999999999999999999"] {
            assert!(bounds(query).is_empty());
        }
        assert!(Turn::Last.bounds(&rows[..1], |_| false).is_empty());
    }
}
