//! Cross-block results are line based. Preserve the same match order when
//! mapping a palette row back into a completed GTK document.

use std::ops::Range;

const PREVIEW_CHARS: usize = 240;

fn is_word_character(character: char) -> bool {
    character == '_' || character.is_alphanumeric()
}

pub(super) fn line_matches<'a>(
    expression: &'a regex::Regex,
    line: &'a str,
    whole_word: bool,
) -> impl Iterator<Item = Range<usize>> + 'a {
    expression.find_iter(line).filter_map(move |found| {
        let range = found.range();
        if whole_word
            && (line[..range.start]
                .chars()
                .next_back()
                .is_some_and(is_word_character)
                || line[range.end..]
                    .chars()
                    .next()
                    .is_some_and(is_word_character))
        {
            return None;
        }
        Some(range)
    })
}

/// One row per matching line, but the jump cursor counts every match.
pub(super) fn line_hit(
    expression: &regex::Regex,
    line: &str,
    whole_word: bool,
) -> Option<(String, usize)> {
    let mut matches = line_matches(expression, line, whole_word);
    let first = matches.next()?;
    Some((snippet(line, first), 1 + matches.count()))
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
    expression: &regex::Regex,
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
