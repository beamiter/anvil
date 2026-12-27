use std::fmt;

const MATCH_LIMIT: usize = 4096;

/// Convert half-open, zero-based source positions to inclusive line numbers.
/// A selected line break belongs to the preceding line, including a blank one.
pub(crate) fn selected_source_lines(
    anchor: (usize, usize),
    cursor: (usize, usize),
) -> Option<(usize, usize)> {
    if anchor == cursor {
        return None;
    }
    let (first, last) = (anchor.min(cursor), anchor.max(cursor));
    Some((first.0 + 1, last.0 + usize::from(last.1 != 0)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Occurrence {
    /// One-based source line and UTF-8 byte offsets within that line.
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Default)]
pub(crate) struct SourceMatches {
    hits: Vec<Occurrence>,
    current: Option<usize>,
    truncated: bool,
}

fn is_word_char(c: char) -> bool {
    // Include combining marks and connector punctuation, and keep the
    // non-decimal numbers recognised by cross-block search.
    regex_syntax::is_word_character(c) || c.is_numeric()
}

impl SourceMatches {
    #[allow(dead_code)]
    pub fn update(&mut self, source: &str, query: &str, match_case: bool) {
        self.update_with_options(source, query, match_case, false);
    }

    pub fn update_with_options(
        &mut self,
        source: &str,
        query: &str,
        match_case: bool,
        whole_word: bool,
    ) {
        let previous = self.active();
        self.hits.clear();
        self.clear_active();
        self.truncated = false;
        if query.is_empty() || query.contains(['\r', '\n']) {
            return;
        }
        // Single-line literals can scan the complete buffer. Avoid compiling
        // a regex on every keystroke in the default case-sensitive mode.
        if match_case {
            let literal = memchr::memmem::Finder::new(query.as_bytes());
            self.collect(source, query, whole_word, |at| {
                let start = at + literal.find(&source.as_bytes()[at..])?;
                Some(start..start + query.len())
            });
        } else if let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .build()
        {
            self.collect(source, query, whole_word, |at| {
                pattern.find_at(source, at).map(|hit| hit.range())
            });
        }
        self.current = previous.and_then(|hit| self.hits.binary_search(&hit).ok());
    }

    fn collect(
        &mut self,
        source: &str,
        query: &str,
        whole_word: bool,
        find: impl Fn(usize) -> Option<std::ops::Range<usize>>,
    ) {
        // A query such as ".rs" only requires a boundary on its word side.
        let left = whole_word && query.chars().next().is_some_and(is_word_char);
        let right = whole_word && query.chars().next_back().is_some_and(is_word_char);
        let retry_inside = whole_word && !query.chars().all(is_word_char);
        let (mut line, mut line_start, mut scanned) = (1, 0, 0);
        let mut next = 0;
        while let Some(hit) = find(next) {
            next = hit.end;
            if (left
                && source[..hit.start]
                    .chars()
                    .next_back()
                    .is_some_and(is_word_char))
                || (right && source[hit.end..].chars().next().is_some_and(is_word_char))
            {
                // The rejected first hit in "xfoo.foo.foo" hides "foo.foo".
                // Skip overlapping starts that already fail a boundary. This
                // avoids repeatedly comparing long runs such as "aa.aa.aa".
                // Simple folding (K vs k) preserves scalar count, not bytes.
                if retry_inside {
                    let mut tail = source[hit.end..].chars().peekable();
                    for (offset, before) in source[hit.clone()].char_indices() {
                        if tail.next().is_none() {
                            break;
                        }
                        if (left && is_word_char(before))
                            || (right && tail.peek().is_some_and(|&c| is_word_char(c)))
                        {
                            continue;
                        }
                        next = hit.start + offset + before.len_utf8();
                        break;
                    }
                }
                continue;
            }
            if self.hits.len() == MATCH_LIMIT {
                self.truncated = true;
                break;
            }
            for newline in memchr::memchr_iter(b'\n', &source.as_bytes()[scanned..hit.start]) {
                line += 1;
                line_start = scanned + newline + 1;
            }
            scanned = hit.end;
            self.hits.push(Occurrence {
                line,
                start: hit.start - line_start,
                end: hit.end - line_start,
            });
        }
    }

    pub fn hits(&self, line: Option<usize>) -> &[Occurrence] {
        let Some(line) = line else {
            return &self.hits;
        };
        let start = self.hits.partition_point(|hit| hit.line < line);
        let end = self.hits.partition_point(|hit| hit.line <= line);
        &self.hits[start..end]
    }

    pub fn active(&self) -> Option<Occurrence> {
        self.current.map(|index| self.hits[index])
    }

    /// A selection excluded by whole-word matching or the retained result
    /// limit must not activate a different occurrence of the same text.
    pub fn select(&mut self, hit: Occurrence) -> bool {
        self.current = self.hits.binary_search(&hit).ok();
        self.current.is_some()
    }

    pub fn clear_active(&mut self) {
        self.current = None;
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// An explicit boundary jump uses no origin and ignores the active hit.
    pub fn edge(&mut self, last: bool) -> Option<Occurrence> {
        self.clear_active();
        self.step(None, last)
    }

    /// Without an active match, start at the given (line, display byte).
    pub fn step(&mut self, origin: Option<(usize, usize)>, previous: bool) -> Option<Occurrence> {
        let count = self.hits.len();
        if count == 0 {
            return None;
        }
        let index = match (self.current, previous) {
            (Some(index), true) => index.checked_sub(1).unwrap_or(count - 1),
            (Some(index), false) => (index + 1) % count,
            (None, true) => origin
                .map_or(count, |position| {
                    self.hits
                        .partition_point(|hit| (hit.line, hit.start) <= position)
                })
                .checked_sub(1)
                .unwrap_or(count - 1),
            (None, false) => {
                origin.map_or(0, |position| {
                    self.hits
                        .partition_point(|hit| (hit.line, hit.start) < position)
                }) % count
            }
        };
        self.current = Some(index);
        self.active()
    }

    pub fn status(&self) -> String {
        let count = self.hits.len();
        let suffix = if self.truncated { "+" } else { "" };
        match (self.current, count) {
            (_, 0) => "No matches".into(),
            (Some(index), _) => format!("Match {} of {count}{suffix}", index + 1),
            (None, 1) => "1 match".into(),
            (None, _) => format!("{count}{suffix} matches"),
        }
    }
}

#[allow(dead_code)]
pub(crate) fn match_background(active: bool) -> [u8; 3] {
    match_background_themed(active, false)
}

#[allow(dead_code)]
pub(crate) fn match_background_themed(active: bool, light: bool) -> [u8; 3] {
    match (active, light) {
        (true, false) => [248, 169, 47],
        (false, false) => [246, 216, 126],
        (true, true) => [245, 158, 11],
        (false, true) => [253, 224, 130],
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ImageZoom {
    #[default]
    Fit,
    Percent(u16),
}

impl ImageZoom {
    pub const OPTIONS: [Self; 9] = [
        Self::Fit,
        Self::Percent(25),
        Self::Percent(50),
        Self::Percent(75),
        Self::Percent(100),
        Self::Percent(125),
        Self::Percent(150),
        Self::Percent(200),
        Self::Percent(400),
    ];

    pub fn scale(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Percent(percent) => Some(f32::from(percent) / 100.0),
        }
    }

    #[allow(dead_code)]
    pub fn index(self) -> usize {
        Self::OPTIONS
            .iter()
            .position(|option| *option == self)
            .unwrap_or(0)
    }

    pub fn zoom_in(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p > current))
                .unwrap_or(Self::Percent(400)),
        }
    }

    pub fn zoom_out(self) -> Self {
        match self {
            Self::Fit => Self::Percent(75),
            Self::Percent(current) => Self::OPTIONS
                .iter()
                .rev()
                .copied()
                .find(|opt| matches!(opt, Self::Percent(p) if *p < current))
                .unwrap_or(Self::Fit),
        }
    }

    #[allow(dead_code)]
    pub fn toggle_fit_actual(self) -> Self {
        match self {
            Self::Fit => Self::Percent(100),
            Self::Percent(_) => Self::Fit,
        }
    }

    #[allow(dead_code)]
    pub fn is_pixelated(self) -> bool {
        matches!(self, Self::Percent(p) if p >= 200)
    }
}

impl fmt::Display for ImageZoom {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fit => out.write_str("Fit image"),
            Self::Percent(100) => out.write_str("100% (actual size)"),
            Self::Percent(percent) => write!(out, "{percent}%"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_line_spans_are_inclusive_in_either_drag_direction() {
        for (start, end, lines) in [
            ((11, 0), (15, 4), (12, 16)),
            ((11, 3), (16, 0), (12, 16)),
            ((0, 0), (1, 0), (1, 1)),
            ((1, 0), (3, 0), (2, 3)),
            ((7, 3), (7, 11), (8, 8)),
        ] {
            assert_eq!(selected_source_lines(start, end), Some(lines));
            assert_eq!(selected_source_lines(end, start), Some(lines));
        }
        assert_eq!(selected_source_lines((9, 0), (9, 0)), None);
    }

    #[test]
    fn source_search_indexes_literal_unicode_occurrences_by_byte_range() {
        let mut matches = SourceMatches::default();
        let source = "Σ [word] σ [WORD]\r\n雪 [Word]\r\n";
        matches.update(source, "[word]", true);
        assert_eq!(matches.status(), "1 match");
        matches.update(source, "[word]", false);
        let first = Occurrence {
            line: 1,
            start: 3,
            end: 9,
        };
        let second = Occurrence {
            line: 1,
            start: 13,
            end: 19,
        };
        let third = Occurrence {
            line: 2,
            start: 4,
            end: 10,
        };
        assert_eq!(matches.hits(Some(1)), &[first, second]);
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(Some((1, 0)), false), Some(second));
        assert_eq!(matches.step(None, false), Some(third));
        assert_eq!(matches.step(None, false), Some(first));
        assert_eq!(matches.step(None, true), Some(third));
        matches.update(source, "[word]", false);
        assert_eq!(matches.active(), Some(third));
        assert_eq!(matches.status(), "Match 3 of 3");
        matches.clear_active();
        assert_eq!(matches.step(Some((1, usize::MAX)), true), Some(second));
        matches.update(source, "σ", false);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.active(), None);
    }

    #[test]
    fn whole_word_search_respects_identifier_boundaries() {
        let mut matches = SourceMatches::default();
        let source = "cat catalog _cat cat-1";
        matches.update_with_options(source, "cat", true, false);
        assert_eq!(matches.hits(None).len(), 4);
        matches.update_with_options(source, "cat", true, true);
        assert_eq!(matches.hits(None).len(), 2);
        assert_eq!(matches.hits(None)[0].start, 0);
        assert_eq!(matches.hits(None)[1].start, 17);
        assert!(matches.select(Occurrence {
            line: 1,
            start: 17,
            end: 20
        }));
        assert!(!matches.select(Occurrence {
            line: 1,
            start: 4,
            end: 7
        }));
        assert_eq!(matches.active(), None);
    }

    #[test]
    fn word_search_retries_overlaps_and_preserves_source_byte_ranges() {
        let mut matches = SourceMatches::default();
        for case in [true, false] {
            let source = "xfoo.foo.foo\r\n\n雪 foo.foo";
            matches.update_with_options(source, "foo.foo", case, true);
            assert_eq!(
                matches.hits(None),
                &[
                    Occurrence {
                        line: 1,
                        start: 5,
                        end: 12
                    },
                    Occurrence {
                        line: 3,
                        start: 4,
                        end: 11
                    },
                ]
            );
            matches.update_with_options("e\u{301} e‿x e² e_ e中 e", "e", case, true);
            assert_eq!(matches.status(), "1 match");
            matches.update_with_options("a.rs b.rst .rs", ".rs", case, true);
            assert_eq!(matches.status(), "2 matches");
            matches.update_with_options("aa.aa.aa.aa.a", "aa.aa.a", case, true);
            assert_eq!(matches.hits(None)[0].start, 6);
        }
        matches.update_with_options("xK.k.K", "k.k", false, true);
        assert_eq!(
            matches.hits(None),
            &[Occurrence {
                line: 1,
                start: 5,
                end: 10
            }]
        );
        matches.update_with_options("旧日本/日本/日本", "日本/日本", true, true);
        assert_eq!(matches.hits(None)[0].start, "旧日本/".len());
    }

    #[test]
    fn navigation_uses_start_columns_and_keeps_surviving_hits_when_filters_change() {
        let mut matches = SourceMatches::default();
        let source = "猫 cat CAT cat catalog\ncat";
        matches.update(source, "cat", false);
        let hit = matches.step(Some((1, 9)), false).unwrap();
        assert_eq!(hit.start, 12);
        matches.update_with_options(source, "cat", true, true);
        assert_eq!(matches.active(), Some(hit));
        assert_eq!(matches.status(), "Match 2 of 3");
        assert_eq!(matches.edge(true).unwrap().line, 2);
        assert_eq!(matches.edge(false).unwrap().start, 4);
        matches.clear_active();
        assert_eq!(matches.step(Some((1, 9)), true).unwrap().start, 4);
        matches.clear_active();
        assert_eq!(matches.step(Some((1, 12)), true), Some(hit));
        matches.clear_active();
        assert_eq!(matches.step(Some((1, 0)), true).unwrap().line, 2);
        matches.clear_active();
        assert_eq!(matches.step(Some((2, 1)), false).unwrap().start, 4);
        matches.update(source, "", true);
        assert_eq!(matches.edge(true), None);
    }

    #[test]
    fn broad_search_reports_the_retained_match_limit() {
        let mut matches = SourceMatches::default();
        matches.update(&"a".repeat(MATCH_LIMIT + 1), "a", true);
        assert_eq!(matches.hits(None).len(), MATCH_LIMIT);
        assert_eq!(matches.status(), format!("{MATCH_LIMIT}+ matches"));
        assert_eq!(matches.step(None, true).unwrap().end, MATCH_LIMIT);
        assert!(!matches.select(Occurrence {
            line: 1,
            start: MATCH_LIMIT,
            end: MATCH_LIMIT + 1,
        }));
        assert_eq!(matches.active(), None);
        matches.update("a", "", true);
        assert!(matches.is_empty());
        assert_eq!(matches.step(None, false), None);
    }

    #[test]
    fn image_zoom_steps_and_toggles_cleanly() {
        assert_eq!(ImageZoom::Fit.scale(), None);
        assert_eq!(ImageZoom::Percent(150).scale(), Some(1.5));
        assert_eq!(ImageZoom::Fit.zoom_in(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Fit.zoom_out(), ImageZoom::Percent(75));
        assert_eq!(ImageZoom::Percent(25).zoom_out(), ImageZoom::Fit);
        assert_eq!(ImageZoom::Percent(400).zoom_in(), ImageZoom::Percent(400));
        assert_eq!(ImageZoom::Fit.toggle_fit_actual(), ImageZoom::Percent(100));
        assert_eq!(ImageZoom::Percent(150).toggle_fit_actual(), ImageZoom::Fit);
        assert!(!ImageZoom::Percent(150).is_pixelated());
        assert!(ImageZoom::Percent(200).is_pixelated());
    }
}
