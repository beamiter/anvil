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
        if line.chars().any(|ch| {
            ch != '\t'
                && (ch.is_control()
                    || jterm_core::review_input::is_terminal_visual_spoofing_character(ch))
        }) {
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
