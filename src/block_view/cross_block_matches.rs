//! Cross-block results are line based. Preserve the same match order when
//! mapping a palette row back into a completed GTK document.

use super::prepared_search::{LinePattern, RepeatedLiteral};
use std::ops::Range;

const PREVIEW_CHARS: usize = 240;

/// Resume at a logical line without walking every preceding row individually.
/// A few million short rows can otherwise spend an entire idle slice in skip().
pub(super) fn lines_from(text: &str, start_line: usize) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    if start_line != 0 {
        let mut remaining = start_line;
        // Count delimiters in bulk. Chunks may split CRLF or UTF-8, but the
        // final string slice starts only after an LF or at the end of text.
        for bytes in text.as_bytes().chunks(4096) {
            let mut breaks = memchr::memchr_iter(b'\n', bytes);
            let count = breaks.clone().count();
            if count >= remaining {
                offset += breaks.nth(remaining - 1).expect("counted line break") + 1;
                break;
            }
            remaining -= count;
            offset += bytes.len();
        }
    }
    text[offset..]
        .lines()
        .enumerate()
        .map(move |(index, line)| (start_line + index, line))
}

fn is_word_character(character: char) -> bool {
    if character.is_ascii() {
        regex_syntax::is_word_byte(character as u8)
    } else {
        // Match the wrapped expression's \w plus non-decimal numbers.
        regex_syntax::is_word_character(character) || character.is_numeric()
    }
}

fn is_whole_word(line: &str, range: &Range<usize>) -> bool {
    !line[..range.start]
        .chars()
        .next_back()
        .is_some_and(is_word_character)
        && !line[range.end..]
            .chars()
            .next()
            .is_some_and(is_word_character)
}

pub(super) fn line_matches<'a>(
    expression: &'a dyn LinePattern,
    line: &'a str,
    whole_word: bool,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut fast = expression.fast().find_iter(line);
    let mut ascii: Option<AsciiMatches<'_>> = None;
    let mut unicode: Option<UnicodeMatches<'_>> = None;
    let mut numeric: Option<NumericMatches<'_>> = None;
    let mut last_end = None;
    std::iter::from_fn(move || loop {
        if !whole_word {
            return fast.next().map(|found| found.range());
        }
        if let Some(matches) = &mut ascii {
            return matches.next();
        }
        if let Some(matches) = &mut unicode {
            return matches.next();
        }
        if let Some(matches) = &mut numeric {
            return matches.next();
        }
        let range = fast.next()?.range();
        if is_whole_word(line, &range) {
            // Let the wrapped regex skip rows without a whole word. Only
            // switch to a literal matcher after a hit with text remaining.
            if last_end.is_none() && range.end < line.len() {
                match expression.repeated_literal(line) {
                    Some(RepeatedLiteral::Ascii { word, sensitive }) => {
                        ascii = Some(AsciiMatches {
                            line: line.as_bytes(),
                            word,
                            sensitive,
                            next: range.end,
                        });
                    }
                    Some(RepeatedLiteral::Unicode(regex)) => {
                        unicode = Some(UnicodeMatches {
                            regex,
                            line,
                            next: range.end,
                        });
                    }
                    None => {}
                }
            }
            last_end = Some(range.end);
            return Some(range);
        }

        // The fast search can choose a short alternative before a fraction
        // or skip a later start inside a rejected match. Switch only once per
        // line and start at this candidate, keeping the original anchor context.
        if let Some(regex) = expression.numeric() {
            numeric = Some(NumericMatches {
                regex,
                line,
                locations: regex.capture_locations(),
                next: range.start,
                last_end,
            });
        }
    })
}

struct UnicodeMatches<'a> {
    regex: &'a regex::Regex,
    line: &'a str,
    next: usize,
}

impl Iterator for UnicodeMatches<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let found = self.regex.find_at(self.line, self.next)?;
            if is_whole_word(self.line, &found.range()) {
                self.next = found.end();
                return Some(found.range());
            }
            // A rejected path can contain another valid start. Advance by
            // one matched scalar, whose byte length may differ from the query.
            self.next = found.start() + found.as_str().chars().next()?.len_utf8();
        }
    }
}

struct AsciiMatches<'a> {
    line: &'a [u8],
    word: &'a [u8],
    sensitive: bool,
    next: usize,
}

impl Iterator for AsciiMatches<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        let first = self.word[0];
        let is_word = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
        loop {
            let tail = &self.line[self.next..];
            let skip = if self.sensitive || !first.is_ascii_alphabetic() {
                memchr::memchr(first, tail)?
            } else {
                memchr::memchr2(first.to_ascii_lowercase(), first.to_ascii_uppercase(), tail)?
            };
            let start = self.next + skip;
            let end = start + self.word.len();
            let found = self.line.get(start..end)?;
            // Only accepted hits consume the entire word. A rejected
            // candidate can contain another valid start, e.g. xfoo.foo.foo.
            self.next = start + 1;
            if self.line[..start].last().is_some_and(is_word)
                || self.line.get(end).is_some_and(is_word)
            {
                continue;
            }
            let matches = if self.sensitive {
                found == self.word
            } else {
                found.eq_ignore_ascii_case(self.word)
            };
            if matches {
                self.next = end;
                return Some(start..end);
            }
        }
    }
}

struct NumericMatches<'a> {
    regex: &'a regex::Regex,
    line: &'a str,
    locations: regex::CaptureLocations,
    next: usize,
    last_end: Option<usize>,
}

impl Iterator for NumericMatches<'_> {
    type Item = Range<usize>;
    fn next(&mut self) -> Option<Self::Item> {
        while self.next <= self.line.len() {
            // Reuse one delimiter as left context, even between two hits.
            let from = self.next
                - self.line[..self.next]
                    .chars()
                    .next_back()
                    .map_or(0, char::len_utf8);
            self.regex
                .captures_read_at(&mut self.locations, self.line, from)?;
            let (a, b) = self.locations.get(1)?;
            let range = if a < self.next {
                // Only possible when replaying the first scalar re-matches
                // position zero via \A. Mask that anchor once for this line,
                // keeping the original first scalar as the left delimiter.
                debug_assert_eq!(from, 0);
                let guarded = format!("x{}", self.line);
                self.regex
                    .captures_read_at(&mut self.locations, &guarded, 1)?;
                let (a, b) = self.locations.get(1)?;
                a - 1..b - 1
            } else {
                a..b
            };
            self.next = range.end;
            if range.is_empty() {
                // Match regex::find_iter's UTF-8 advancement and suppression
                // of an empty match immediately following a non-empty one.
                self.next += self.line[range.end..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                if self.last_end == Some(range.end) {
                    continue;
                }
            }
            self.last_end = Some(range.end);
            return Some(range);
        }
        None
    }
}

/// One row per matching line, but the jump cursor counts every match.
pub(super) fn line_hit(
    expression: &dyn LinePattern,
    line: &str,
    whole_word: bool,
) -> Option<(String, usize)> {
    let (first, count) = if whole_word {
        let mut matches = line_matches(expression, line, true);
        (matches.next()?, 1 + matches.count())
    } else {
        // Only the first hit needs a start offset. Let regex count the
        // remainder directly without recovering every match's full span.
        let mut matches = expression.fast().find_iter(line);
        (matches.next()?.range(), 1 + matches.count())
    };
    Some((snippet(line, first), count))
}

/// Keep the first match near the front of a long subtitle. Look behind the
/// byte offset by at most 24 characters, even for a multi-megabyte log line.
pub(super) fn snippet(line: &str, first: Range<usize>) -> String {
    if line.len() <= PREVIEW_CHARS || line.chars().nth(PREVIEW_CHARS).is_none() {
        return line.to_owned();
    }
    let context = 24.min(PREVIEW_CHARS - line[first.clone()].chars().take(PREVIEW_CHARS).count());
    let start = line[..first.start]
        .char_indices()
        .rev()
        .nth(context)
        .map_or(0, |(offset, ch)| offset + ch.len_utf8());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    let mut chars = line[start..].chars();
    out.extend(chars.by_ref().take(PREVIEW_CHARS));
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

#[cfg(any(test, anvil_shared_terminal))]
pub(super) struct Activation {
    pub(super) selected: Range<usize>,
    pub(super) highlights: Vec<Range<usize>>,
}

#[cfg(any(test, anvil_shared_terminal))]
pub(super) fn activation(
    expression: &dyn LinePattern,
    text: &str,
    whole_word: bool,
    occurrence: usize,
    paint_limit: usize,
) -> Option<Activation> {
    // Match str::lines(), keeping each original delimiter's byte length.
    // A document-wide regex could otherwise span two rows or interpret
    // absolute anchors differently from the line-by-line result scan.
    let mut offset = 0;
    let mut matches = text.split_inclusive('\n').flat_map(|raw| {
        let base = offset;
        offset += raw.len();
        let line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        line_matches(expression, line, whole_word)
            .map(move |range| base + range.start..base + range.end)
    });
    // GTK can paint adjacent hits with one tag. Count the original matches
    // for both the paint budget and the jump, even inside a merged span.
    let mut highlights: Vec<Range<usize>> = Vec::new();
    let mut selected = None;
    for (ordinal, range) in matches.by_ref().take(paint_limit).enumerate() {
        if ordinal == occurrence {
            selected = Some(range.clone());
        }
        if let Some(last) = highlights.last_mut().filter(|last| last.end == range.start) {
            last.end = range.end;
        } else {
            highlights.push(range);
        }
    }
    if occurrence >= paint_limit {
        selected = matches.nth(occurrence - paint_limit);
    }
    Some(Activation {
        selected: selected?,
        highlights,
    })
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn long_preview_tracks_the_first_accepted_match_and_counts_duplicates() {
        let line = format!(
            "{}超测试 (测试) 测试 {}",
            "🙂界".repeat(4096),
            "x".repeat(300)
        );
        let re = regex::Regex::new("测试").unwrap();
        let (text, count) = line_hit(&re, &line, true).unwrap();
        assert_eq!(count, 2);
        assert!(text.starts_with('…') && text.ends_with('…'));
        assert!(text.contains("(测试) 测试"));
        assert_eq!(text.chars().count(), PREVIEW_CHARS + 2);
        assert_eq!(line_hit(&re, "超测试", true), None);
    }

    #[test]
    fn tail_and_oversized_matches_keep_the_start_of_the_hit() {
        let re = regex::Regex::new("界+").unwrap();
        let (tail, _) = line_hit(&re, &format!("{}界", "a".repeat(500)), false).unwrap();
        assert!(tail.starts_with('…') && tail.ends_with('界'));
        let (wide, _) = line_hit(&re, &format!("prefix{}", "界".repeat(500)), false).unwrap();
        assert_eq!(wide, format!("…{}…", "界".repeat(PREVIEW_CHARS)));
        assert_eq!(line_hit(&re, "🙂界", false), Some(("🙂界".into(), 1)));
    }

    #[test]
    fn document_activation_keeps_line_anchors_crlf_and_utf8_offsets() {
        let re = regex::Regex::new(r"\A界|a\s+b").unwrap();
        let text = "a\nb\r\n界 a b\n界";
        let hit = activation(&re, text, false, 2, 10).unwrap();
        assert_eq!(hit.highlights, vec![5..8, 9..12, 13..16]);
        assert_eq!(hit.selected, 13..16);
        assert!(activation(&re, text, false, 3, 10).is_none());
    }

    #[test]
    fn empty_lines_and_terminal_newlines_follow_the_scanners_line_boundaries() {
        let re = regex::Regex::new("^$").unwrap();
        let text = "\r\n界\n\n";
        let hit = activation(&re, text, false, 1, 3).unwrap();
        assert_eq!(hit.highlights, vec![0..0, 6..6]);
        assert_eq!(hit.selected, 6..6);
        assert!(activation(&re, text, false, 2, 3).is_none());
        assert!(activation(&re, "", false, 0, 3).is_none());
    }

    #[test]
    fn paint_cap_does_not_change_the_jump_ordinal_or_whole_word_filter() {
        let re = regex::Regex::new("ab").unwrap();
        let text = "abc ab ab\n界ab (ab)\n";
        let hit = activation(&re, text, true, 2, 1).unwrap();
        assert_eq!(hit.highlights, vec![4..6]);
        assert_eq!(hit.selected, 17..19);
        assert_eq!(&text[hit.selected], "ab");
    }
}
