//! Resolve complete logical lines from a leased cross-block search.
//! Byte positions belong to the exact retained field used by the scanner.
use super::{missing_output_edges, BackendRecordRef, CrossBlockHit};
use crate::block_view::{BackendRecords, CommandTextSource};

// Resolve one selected line without retaining a second copy of the transcript
// or walking every line before a hit near the end of a large capture.
pub(super) const MATCH_COPY_LIMIT: usize = 64 * 1024;
pub(super) const MATCH_CHANGED: &str = "Match no longer available. Refresh and try again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchedLine {
    pub(super) record_index: usize,
    bytes: std::ops::Range<usize>,
    // Short lines already have an exact copy in line_text. Check the hidden
    // part too when a clipped preview is all the row can retain.
    fingerprint: Option<u64>,
}

impl MatchedLine {
    fn fingerprint(line: &str) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let mut state = DefaultHasher::new();
        state.write(line.as_bytes());
        state.finish()
    }

    pub(super) fn new(record_index: usize, surface: &str, line: &str, preview: &str) -> Self {
        // lines_from yields borrowed subslices of this exact surface. Keep
        // only their relative byte positions, never an address or a borrow.
        let start = line.as_ptr().addr() - surface.as_ptr().addr();
        Self {
            record_index,
            bytes: start..start + line.len(),
            fingerprint: (line.len() <= MATCH_COPY_LIMIT && line != preview)
                .then(|| Self::fingerprint(line)),
        }
    }

    pub(crate) fn clipped(&self) -> bool {
        self.fingerprint.is_some() || self.bytes.len() > MATCH_COPY_LIMIT
    }

    /// Recheck the stable ID, clipped edges and hidden preview contents.
    /// The scanner lists each logical line once. Its first accepted match
    /// maps directly back to the original field, even among identical rows.
    #[cfg(any(test, anvil_shared_terminal))]
    pub(super) fn first_match_bytes(
        &self,
        record: BackendRecordRef<'_>,
        hit: &CrossBlockHit,
        expression: &dyn crate::block_view::prepared_search::LinePattern,
        whole_word: bool,
    ) -> Option<std::ops::Range<usize>> {
        let line = self.resolve(record, hit).ok()?;
        let first =
            crate::block_view::cross_block_matches::line_matches(expression, line, whole_word)
                .next()?;
        (!first.is_empty()).then_some(self.bytes.start + first.start..self.bytes.start + first.end)
    }

    pub(super) fn resolve<'a>(
        &self,
        record: BackendRecordRef<'a>,
        hit: &CrossBlockHit,
    ) -> Result<&'a str, &'static str> {
        if record.id() != hit.block_id {
            return Err(MATCH_CHANGED);
        }
        if self.bytes.len() > MATCH_COPY_LIMIT {
            return Err("Line is too long to copy (maximum 64 KiB).");
        }
        let surface = if hit.is_output {
            let surface = record.output().ok_or(MATCH_CHANGED)?;
            let (head_lost, tail_lost) = missing_output_edges(record);
            if head_lost && self.bytes.start == 0 {
                return Err("The beginning of this output line may be missing.");
            }
            if tail_lost && self.bytes.end == surface.len() {
                return Err("The end of this output line may be missing.");
            }
            surface
        } else {
            let truncated = match record {
                BackendRecordRef::Block(block) => block.command_truncated,
                BackendRecordRef::Metadata { record, .. } => {
                    record.command_source == CommandTextSource::ScreenAfterTruncation
                }
            };
            if truncated {
                return Err("The command was truncated.");
            }
            record.command()
        };
        let line = surface.get(self.bytes.clone()).ok_or(MATCH_CHANGED)?;
        let after = &surface[self.bytes.end..];
        if (self.bytes.start > 0 && surface.as_bytes()[self.bytes.start - 1] != b'\n')
            || !(after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n"))
            || match self.fingerprint {
                Some(expected) => Self::fingerprint(line) != expected,
                None => line != hit.line_text,
            }
        {
            return Err(MATCH_CHANGED);
        }
        if line.is_empty() {
            return Err("The matching line is empty.");
        }
        if unsafe_line(line) {
            return Err("Cannot copy a line containing unsafe control characters.");
        }
        Ok(line)
    }
}

/// The rows contain previews. Budget the original UTF-8 bytes and separators
/// before fetching any text, then resolve every row against one retained view.
/// A failure in even the last row must leave the previous clipboard intact.
pub(super) fn matching_lines_text(
    records: &BackendRecords<'_>,
    hits: &[CrossBlockHit],
) -> Result<String, &'static str> {
    if hits.is_empty() {
        return Err("No matching lines to copy.");
    }
    let mut bytes = hits.len() - 1;
    for hit in hits {
        let location = hit
            .matched_line
            .as_ref()
            .ok_or("Type a query to copy a matching line.")?;
        bytes = bytes.saturating_add(location.bytes.len());
        if bytes > MATCH_COPY_LIMIT {
            return Err(if hits.len() == 1 {
                "Line is too long to copy (maximum 64 KiB)."
            } else {
                "Matching lines exceed 64 KiB. Narrow the search before copying."
            });
        }
    }
    let mut text = String::with_capacity(bytes);
    for hit in hits {
        let location = hit.matched_line.as_ref().ok_or(MATCH_CHANGED)?;
        let record = records.get(location.record_index).ok_or(MATCH_CHANGED)?;
        let line = location.resolve(record, hit)?;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    Ok(text)
}

/// A small, immutable excerpt for reviewing a result while the terminal
/// continues. It contains only complete lines of one command or one output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchContext {
    pub(crate) text: String,
    pub(crate) first_line: usize,
    pub(crate) selected_line: usize,
    pub(crate) last_line: usize,
    pub(crate) is_output: bool,
    pub(crate) omitted_edges: bool,
}

const CONTEXT_RADIUS: usize = 2;
const CONTEXT_TOO_LARGE: &str =
    "Context exceeds 64 KiB. Use Copy match to copy just the matching line.";
const CONTEXT_UNSAFE: &str = "Context contains unsafe control characters.";

fn unsafe_line(line: &str) -> bool {
    line.chars().any(|ch| {
        ch != '\t'
            && (ch.is_control()
                || jterm_core::review_input::is_terminal_visual_spoofing_character(ch))
    })
}

/// Avoid a full scan to the beginning of a large transcript. Each window
/// includes enough slack for CRLF delimiters. Even if the window cuts a
/// very long neighboring line, the byte budget below rejects it in full.
fn excerpt(
    surface: &str,
    bytes: std::ops::Range<usize>,
    selected_line: usize,
    is_output: bool,
    (head_lost, tail_lost): (bool, bool),
) -> Result<MatchContext, &'static str> {
    const WINDOW: usize = MATCH_COPY_LIMIT + 2 * CONTEXT_RADIUS + 1;
    let left = surface.floor_char_boundary(bytes.start.saturating_sub(WINDOW));
    let after = &surface[bytes.end..];
    let after = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
        .unwrap_or(after);
    let mut before = Vec::with_capacity(CONTEXT_RADIUS);
    let mut omitted_edges = false;
    for line in surface[left..bytes.start]
        .lines()
        .rev()
        .take(CONTEXT_RADIUS)
    {
        if head_lost && selected_line == before.len() + 2 {
            omitted_edges = true;
            break;
        }
        before.push(line);
    }
    let first_line = selected_line
        .checked_sub(before.len())
        .filter(|n| *n > 0)
        .ok_or(MATCH_CHANGED)?;
    before.reverse();
    let mut lines = before;
    lines.push(&surface[bytes]);
    for line in after[..after.ceil_char_boundary(WINDOW)]
        .lines()
        .take(CONTEXT_RADIUS)
    {
        // A trailing LF proves even the last retained line was complete.
        if tail_lost && line.as_bytes().as_ptr_range().end == surface.as_bytes().as_ptr_range().end
        {
            omitted_edges = true;
            break;
        }
        lines.push(line);
    }
    let bytes = lines.iter().map(|line| line.len()).sum::<usize>() + lines.len() - 1;
    if bytes > MATCH_COPY_LIMIT {
        return Err(CONTEXT_TOO_LARGE);
    }
    if lines.iter().any(|line| unsafe_line(line)) {
        return Err(CONTEXT_UNSAFE);
    }
    Ok(MatchContext {
        text: lines.join("\n"),
        first_line,
        selected_line,
        last_line: first_line + lines.len() - 1,
        is_output,
        omitted_edges,
    })
}

pub(super) fn match_context(
    records: &BackendRecords<'_>,
    hit: &CrossBlockHit,
) -> Result<MatchContext, &'static str> {
    let location = hit
        .matched_line
        .as_ref()
        .ok_or("Type a query to review a match.")?;
    let record = records.get(location.record_index).ok_or(MATCH_CHANGED)?;
    location.resolve(record, hit)?;
    let (surface, missing) = if hit.is_output {
        (
            record.output().ok_or(MATCH_CHANGED)?,
            missing_output_edges(record),
        )
    } else {
        (record.command(), (false, false))
    };
    excerpt(
        surface,
        location.bytes.clone(),
        hit.line_no,
        hit.is_output,
        missing,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(text: &str, missing: (bool, bool)) -> Result<MatchContext, &'static str> {
        let start = text.find("needle").unwrap();
        let end = start + text[start..].lines().next().unwrap().len();
        let line = text[..start].lines().count() + 1;
        excerpt(text, start..end, line, true, missing)
    }

    #[test]
    fn context_uses_physical_line_numbers_and_normalizes_only_line_endings() {
        let excerpt = context(
            "hidden\r\n  α  \r\n\r\nneedle\t中\r\nafter\r\n\r\nskipped",
            (false, false),
        )
        .unwrap();
        assert_eq!(excerpt.text, "  α  \n\nneedle\t中\nafter\n");
        assert_eq!(
            (excerpt.first_line, excerpt.selected_line, excerpt.last_line),
            (2, 4, 6)
        );
        assert!(!excerpt.omitted_edges);
        for text in ["needle", "needle\n", "needle\r\n"] {
            let one = context(text, (false, false)).unwrap();
            assert_eq!(one.text, "needle");
            assert_eq!((one.first_line, one.last_line), (1, 1));
        }
    }

    #[test]
    fn context_excludes_torn_neighbors_but_preserves_a_complete_final_line() {
        let excerpt = context("cut\nbefore\nneedle\nafter\ncut", (true, true)).unwrap();
        assert_eq!(excerpt.text, "before\nneedle\nafter");
        assert_eq!((excerpt.first_line, excerpt.last_line), (2, 4));
        assert!(excerpt.omitted_edges);
        let complete = context("before\nneedle\nafter\n", (false, true)).unwrap();
        assert_eq!(complete.text, "before\nneedle\nafter");
        assert!(!complete.omitted_edges);
    }

    #[test]
    fn context_budget_includes_utf8_and_delimiters_and_never_splits_a_line() {
        let suffix = "界".repeat((MATCH_COPY_LIMIT - "needle\n".len()) / 3);
        let at_limit = format!("needle\n{suffix}");
        assert_eq!(at_limit.len(), MATCH_COPY_LIMIT);
        assert_eq!(context(&at_limit, (false, false)).unwrap().text, at_limit);
        for text in [
            format!("{at_limit}a"),
            format!("{}\nneedle", suffix.repeat(4)),
            format!("needle\r\n{}", suffix.repeat(4)),
        ] {
            assert_eq!(context(&text, (false, false)), Err(CONTEXT_TOO_LARGE));
        }
        for text in [
            "unsafe\u{202e}\nneedle",
            "needle\nother\rtext",
            "needle\n\u{1b}",
        ] {
            assert_eq!(context(text, (false, false)), Err(CONTEXT_UNSAFE));
        }
    }
}
