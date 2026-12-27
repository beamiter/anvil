//! An in-memory collection owned by one terminal. New excerpts are staged
//! by the path transaction and admitted only after its restore was accepted.
use super::{reference, source, Action, Feedback, Lines, Preview, Target};
use std::{
    collections::HashMap,
    fmt,
    path::PathBuf,
    time::{Duration, Instant},
};

// Keep each page short enough for a status bar. No modal keyboard mode:
// only another explicit h advances the guide on this terminal.
const GUIDE: [&str; 4] = [
    "1/4  h More · o Open / HTML preview · e Edit · f Folder · x Quote · r Code · y Link",
    "2/4  h More · a Add · i Check · w Copy all · l Links · n Relocate · g Drop stale",
    "3/4  h More · 0 Copy merged · 1–8 Copy one · 9 Merge slots · u Drop last · z Clear",
    "4/4  v Actions · t Tree · s Files · b Blame · d Diff · Ctrl+X c Chat → /agents",
];

const MAX_ITEMS: usize = 8;
const MAX_BYTES: usize = 64 * 1024;
const MAX_MERGED_LINES: u32 = 256;
const EMPTY: &str = "No excerpts. Press a to add visible code.";
// The WebView receives only fixed notices. The slot number identifies the
// first problem in collection order without exposing file or source text.
macro_rules! numbered {
    ($before:literal, $after:literal) => {
        [
            concat!($before, "1", $after),
            concat!($before, "2", $after),
            concat!($before, "3", $after),
            concat!($before, "4", $after),
            concat!($before, "5", $after),
            concat!($before, "6", $after),
            concat!($before, "7", $after),
            concat!($before, "8", $after),
        ]
    };
}

const STATUS: [&str; MAX_ITEMS] = numbered!(
    "",
    "/8 collected · 0 Copy merged · 1–8 Copy one · w Full paths · h Help"
);
const VERIFIED: [&str; MAX_ITEMS] = numbered!(
    "All verified · ",
    "/8 collected · 0 Copy merged · w Full paths · l Links"
);
const DUPLICATE: [&str; MAX_ITEMS] = numbered!(
    "Already collected as excerpt ",
    " · Press its number to copy · 0 Copy merged"
);
const UPDATED: [&str; MAX_ITEMS] = numbered!(
    "Updated excerpt ",
    " · Press its number to copy · 0 Copy merged"
);
const STALE: [&str; MAX_ITEMS] = numbered!(
    "Excerpt ",
    " changed or unavailable. n Relocate · g Drop stale · a Re-add"
);
const KEPT: [&str; MAX_ITEMS] = numbered!(
    "Dropped stale excerpts · ",
    "/8 left · w Copy all · l Links only"
);
const MERGED: [&str; MAX_ITEMS] = numbered!("Merged and renumbered · ", "/8 slots used");
const SEPARATE: &str = "No overlapping or adjacent excerpts in the same file. Slots unchanged.";
const TOO_LONG: &str = "Merged range exceeds 256 lines. Slots unchanged. Press 0 to copy merged.";
const MERGE_FAILED: &str = "Cannot merge within 64 KiB. Slots unchanged.";
const CLEARED: &str = "Collection cleared";
const NO_SLOT: &str = "No excerpt in that slot. Press i to check the collection.";
const EXPORT_FAILED: &str = "Could not build Markdown within 64 KiB. Clipboard unchanged.";

// A shell can start several successive Codex processes on the same PTY.
// Check Linux process start time as well as the reusable process group ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Job {
    pid: i32,
    started: u64,
}

impl Job {
    fn current(pid: i32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Field 22. The command name in field 2 may contain spaces and ')'.
        let started = stat
            .rsplit_once(')')?
            .1
            .split_ascii_whitespace()
            .nth(19)?
            .parse()
            .ok()?;
        Some(Self { pid, started })
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct Excerpt {
    job: Job,
    path: PathBuf,
    lines: Lines,
    code: String,
    markdown: String,
}

impl fmt::Debug for Excerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Excerpt")
            .field("lines", &self.lines)
            .finish_non_exhaustive()
    }
}

impl Excerpt {
    fn from_lines(job: Job, path: PathBuf, src: &str, lines: Lines) -> Option<Self> {
        let code = source::code_lines(src, lines)?;
        let markdown = source::format_quote(&code, &path, lines)?;
        Some(Self {
            job,
            path,
            lines,
            code,
            markdown,
        })
    }
}

pub(super) fn capture(preview: &Preview, path: PathBuf) -> Target {
    let verified = || {
        if !path.is_absolute() || !path.is_file() {
            return None;
        }
        let job = Job::current(preview.foreground)?;
        let source = source::read_source(&path)?;
        let lines = preview.location.as_ref()?.selected(&source)?;
        Excerpt::from_lines(job, path, &source, lines).map(Target::Collect)
    };
    verified().unwrap_or(Target::Notice(
        "Could not verify complete visible lines. Nothing added.",
    ))
}

#[derive(Debug, Default)]
pub(crate) struct Collection {
    items: Vec<Excerpt>,
    guide: Option<(i32, Instant, usize)>,
}

// Normalize CRLF and pad both ends so only whole lines match, including an
// unterminated last line. Build this once per file with shifted excerpts.
fn search_text(source: &str) -> String {
    let mut text = String::with_capacity(source.len() + 2);
    text.push('\n');
    if source.contains("\r\n") {
        for line in source.lines() {
            text.push_str(line);
            text.push('\n');
        }
    } else {
        text.push_str(source);
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

fn unique_range(text: &str, code: &str, slot: usize) -> Result<Lines, &'static str> {
    if code.trim().is_empty() {
        return Err(UNRESOLVED[slot]);
    }
    let needle = format!("\n{code}");
    let start = text.find(&needle).ok_or(UNRESOLVED[slot])?;
    // Restart just after the leading newline to detect overlapping matches.
    if text[start + 1..].contains(&needle) {
        return Err(AMBIGUOUS[slot]);
    }
    let first = 1 + text[..start].bytes().filter(|b| *b == b'\n').count() as u32;
    Ok(Lines {
        first,
        last: first + code.lines().count() as u32 - 1,
    })
}

const COLLISION: &str = "Two excerpts resolve to the same range. Nothing moved.";
const TOO_LARGE: &str = "Updated collection exceeds 64 KiB. Nothing moved.";
const MOVED: &str = "Relocated and verified · w Copy all · l Links only";
const UNRESOLVED: [&str; MAX_ITEMS] = numbered!(
    "Cannot locate excerpt ",
    ". Nothing moved. Check the file or re-add it."
);
const AMBIGUOUS: [&str; MAX_ITEMS] = numbered!(
    "Multiple matches for excerpt ",
    ". Nothing moved. Re-add with more context."
);

// Shared by merged export and explicit slot compaction. Keep files in first
// appearance order and ranges in source order. Track each group's earliest
// slot independently so compaction can retain the original collection order.
fn merged_ranges(items: &[Excerpt]) -> Vec<(usize, Lines)> {
    let mut groups = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let path = &item.path;
        if items[..index].iter().any(|prior| prior.path == *path) {
            continue;
        }
        let mut ranges: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.path == *path)
            .map(|(slot, entry)| (slot, entry.lines))
            .collect();
        ranges.sort_unstable_by_key(|(_, lines)| lines.first);
        let mut ranges = ranges.into_iter().peekable();
        while let Some((mut slot, mut span)) = ranges.next() {
            // Never fill a gap with unselected source text.
            while let Some((other, next)) =
                ranges.next_if(|(_, next)| next.first <= span.last.saturating_add(1))
            {
                slot = slot.min(other);
                span.last = span.last.max(next.last);
            }
            groups.push((slot, span));
        }
    }
    groups
}

type Sources<'a> = HashMap<&'a PathBuf, Option<String>>;

fn portable(items: &[Excerpt], sources: &Sources<'_>) -> Option<String> {
    let mut text = String::new();
    let mut file_number = 0;
    let mut previous = None;
    for (slot, span) in merged_ranges(items) {
        let path = &items[slot].path;
        if previous != Some(path) {
            file_number += 1;
            previous = Some(path);
        }
        let src = sources.get(path)?.as_deref()?;
        // A code span protects Markdown syntax in filenames. The ordinal
        // distinguishes same-named files without disclosing their parents.
        let name = path.file_name()?.to_str()?;
        let ticks = name.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let delimiter = "`".repeat(ticks + 1);
        let code = source::code_lines(src, span)?;
        let mut label = format!("{name}:{}", span.first);
        if span.last != span.first {
            label.push_str(&format!("-{}", span.last));
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        if items.len() > 1 {
            text.push_str(&format!("File {file_number} · "));
        }
        text.push_str(&format!("{delimiter} {label} {delimiter}\n\n"));
        text.push_str(&source::fenced_code(&code, path));
        if text.len() > MAX_BYTES {
            return None;
        }
    }
    Some(text)
}

// Build the complete replacement from the same snapshots checked by this
// gesture. No slot is changed if even the last group exceeds a limit.
fn compact(items: &[Excerpt], sources: &Sources<'_>) -> Result<Vec<Excerpt>, &'static str> {
    let mut groups = merged_ranges(items);
    if groups.len() == items.len() {
        return Err(SEPARATE);
    }
    groups.sort_unstable_by_key(|(slot, _)| *slot);
    let mut merged = Vec::with_capacity(groups.len());
    let mut bytes = 2 * (groups.len() - 1);
    for (slot, lines) in groups {
        if lines.last - lines.first >= MAX_MERGED_LINES {
            return Err(TOO_LONG);
        }
        let item = &items[slot];
        let src = sources
            .get(&item.path)
            .and_then(Option::as_deref)
            .ok_or(MERGE_FAILED)?;
        let excerpt =
            Excerpt::from_lines(item.job, item.path.clone(), src, lines).ok_or(MERGE_FAILED)?;
        bytes += excerpt.markdown.len();
        if bytes > MAX_BYTES {
            return Err(MERGE_FAILED);
        }
        merged.push(excerpt);
    }
    Ok(merged)
}

impl Collection {
    // Stage every replacement before committing. A failed search must not
    // silently change any of the user's references or touch the clipboard.
    fn relocate(&mut self) -> Feedback {
        if self.items.is_empty() {
            return Feedback::Notice(EMPTY);
        }
        let mut sources = HashMap::new();
        let mut updates = Vec::new();
        let mut ranges = Vec::new();
        let mut bytes = 2 * (self.items.len() - 1);
        for (index, item) in self.items.iter().enumerate() {
            let Some((src, normalized)) = sources
                .entry(&item.path)
                .or_insert_with(|| source::read_source(&item.path).map(|src| (src, None)))
                .as_mut()
            else {
                return Feedback::Notice(UNRESOLVED[index]);
            };
            let lines = if source::code_lines(src, item.lines).as_ref() == Some(&item.code) {
                bytes += item.markdown.len();
                item.lines
            } else {
                let text = normalized.get_or_insert_with(|| search_text(src));
                let lines = match unique_range(text, &item.code, index) {
                    Ok(lines) => lines,
                    Err(notice) => return Feedback::Notice(notice),
                };
                let Some(markdown) = source::quote(src, &item.path, lines) else {
                    return Feedback::Notice(UNRESOLVED[index]);
                };
                bytes += markdown.len();
                updates.push((index, lines, markdown));
                lines
            };
            // Discard both buffers after the last slot referencing this file.
            if !self.items[index + 1..]
                .iter()
                .any(|next| next.path == item.path)
            {
                sources.remove(&item.path);
            }
            if ranges.contains(&(&item.path, lines)) {
                return Feedback::Notice(COLLISION);
            }
            ranges.push((&item.path, lines));
        }
        if bytes > MAX_BYTES {
            return Feedback::Notice(TOO_LARGE);
        }
        if updates.is_empty() {
            return Feedback::Notice(VERIFIED[self.items.len() - 1]);
        }
        for (index, lines, markdown) in updates {
            self.items[index].lines = lines;
            self.items[index].markdown = markdown;
        }
        Feedback::Notice(MOVED)
    }

    // Called only after a physical gesture on the focused local Codex pane.
    // These actions do not need the current path or a synthetic PTY key.
    pub(crate) fn local(&mut self, preview: &Preview) -> Option<Feedback> {
        if let Some(first) = self.items.first() {
            if Some(first.job) != Job::current(preview.foreground) {
                self.items.clear();
            }
        }
        let previous = self.guide.take();
        if preview.action == Action::Help {
            let page = previous
                .filter(|(pid, at, _)| {
                    *pid == preview.foreground
                        && preview.started.saturating_duration_since(*at) < Duration::from_secs(8)
                })
                .map_or(0, |(_, _, i)| (i + 1) % GUIDE.len());
            self.guide = Some((preview.foreground, preview.started, page));
            return Some(Feedback::Notice(GUIDE[page]));
        }
        match preview.action {
            Action::Bundle
            | Action::Links
            | Action::Portable(_)
            | Action::Check
            | Action::Merge
            | Action::Prune => Some(self.checked(preview.action)),
            Action::Relocate => Some(self.relocate()),
            Action::Undo => Some(Feedback::Notice(match self.items.pop() {
                None => EMPTY,
                Some(_) if self.items.is_empty() => CLEARED,
                Some(_) => STATUS[self.items.len() - 1],
            })),
            Action::Clear => {
                self.items.clear();
                Some(Feedback::Notice(CLEARED))
            }
            _ => preview.notice().map(Feedback::Notice),
        }
    }

    pub(crate) fn add(&mut self, excerpt: Excerpt) -> &'static str {
        if self
            .items
            .first()
            .is_some_and(|item| item.job != excerpt.job)
        {
            self.items.clear();
        }
        let previous = self
            .items
            .iter()
            .position(|item| item.path == excerpt.path && item.lines == excerpt.lines);
        if previous.is_none() && self.items.len() == MAX_ITEMS {
            return "Collection full. 9 Merge touching ranges · u Drop last";
        }
        let retained: usize = self
            .items
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != previous)
            .map(|(_, item)| item.markdown.len() + 2)
            .sum();
        if retained + excerpt.markdown.len() > MAX_BYTES {
            return "Collection exceeds 64 KiB. Nothing added.";
        }
        if let Some(index) = previous {
            if self.items[index] == excerpt {
                return DUPLICATE[index];
            }
            self.items[index] = excerpt;
            return UPDATED[index];
        }
        self.items.push(excerpt);
        STATUS[self.items.len() - 1]
    }

    // Each gesture sees one snapshot per file, even for nonadjacent ranges.
    // Check again on prune: a file may have recovered since the last warning.
    fn checked(&mut self, action: Action) -> Feedback {
        if self.items.is_empty() {
            return Feedback::Notice(EMPTY);
        }
        // A single-slot copy must neither read nor be blocked by other files.
        let (items, offset) = match action {
            Action::Portable(Some(index)) => match self.items.get(index) {
                Some(item) => (std::slice::from_ref(item), index),
                None => return Feedback::Notice(NO_SLOT),
            },
            _ => (self.items.as_slice(), 0),
        };
        let mut sources = HashMap::new();
        let mut stale = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let file = sources
                .entry(&item.path)
                .or_insert_with(|| source::read_source(&item.path));
            if file
                .as_deref()
                .and_then(|src| source::quote(src, &item.path, item.lines))
                .as_ref()
                != Some(&item.markdown)
            {
                if action != Action::Prune {
                    return Feedback::Notice(STALE[offset + index]);
                }
                stale.push(index);
            }
        }
        if !stale.is_empty() {
            for index in stale.into_iter().rev() {
                self.items.remove(index);
            }
            return Feedback::Notice(if self.items.is_empty() {
                "All excerpts were stale. Collection cleared."
            } else {
                KEPT[self.items.len() - 1]
            });
        }

        if action == Action::Merge {
            self.items = match compact(items, &sources) {
                Ok(merged) => merged,
                Err(notice) => return Feedback::Notice(notice),
            };
            return Feedback::Notice(MERGED[self.items.len() - 1]);
        }

        // Build the clipboard payload only after every range passed. Construct
        // links from path and lines, never by slicing the stored source text.
        let mut text = String::new();
        let message = match action {
            Action::Portable(slot) => {
                let Some(text) = portable(items, &sources) else {
                    return Feedback::Notice(EXPORT_FAILED);
                };
                let message = if slot.is_some() {
                    "Excerpt copied without folder names"
                } else {
                    "Merged Markdown copied without folder names"
                };
                return Feedback::Copy { text, message };
            }
            Action::Bundle => {
                for item in &self.items {
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(&item.markdown);
                }
                "Collected Markdown copied · z Clear"
            }
            Action::Links => {
                for item in &self.items {
                    let Some(link) = reference(&item.path, Some(item.lines)) else {
                        return Feedback::Notice("Cannot format all links. Nothing copied.");
                    };
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&link);
                }
                "Collected links copied without code · z Clear"
            }
            _ => return Feedback::Notice(VERIFIED[self.items.len() - 1]),
        };
        Feedback::Copy { text, message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn job() -> Job {
        Job::current(std::process::id() as i32).unwrap()
    }

    fn sample(path: &Path, n: u32) -> Excerpt {
        sample_range(path, n, n)
    }

    fn sample_range(path: &Path, first: u32, last: u32) -> Excerpt {
        let lines = Lines { first, last };
        let src = source::read_source(path).unwrap();
        let markdown = source::quote(&src, path, lines).unwrap();
        Excerpt {
            code: source::code_lines(&src, lines).unwrap(),
            job: job(),
            path: path.into(),
            lines,
            markdown,
        }
    }

    #[test]
    fn merge_frees_slots_without_filling_gaps_or_reordering_early_groups() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let other = file.with_file_name("source.rs");
        let mut items = Collection::default();
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(EMPTY));
        for item in [
            sample_range(&file, 9, 10),
            sample(&other, 4),
            sample_range(&file, 1, 2),
            sample_range(&file, 5, 6),
            sample_range(&other, 3, 4),
            sample_range(&file, 7, 9),
            sample(&file, 2),
            sample(&file, 3),
        ] {
            items.add(item);
        }
        let portable = items.checked(Action::Portable(None));
        assert_eq!(items.items.len(), MAX_ITEMS);
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(MERGED[2]));
        assert_eq!(
            items.items,
            [
                sample_range(&file, 5, 10),
                sample_range(&other, 3, 4),
                sample_range(&file, 1, 3)
            ]
        );
        assert_eq!(items.checked(Action::Portable(None)), portable);
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(SEPARATE));
        assert_eq!(items.checked(Action::Check), Feedback::Notice(VERIFIED[2]));
        assert_eq!(items.add(sample(&file, 12)), STATUS[3]);
    }

    #[test]
    fn merge_checks_all_sources_and_applies_the_line_limit_atomically() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let other = file.with_file_name("source.rs");
        let mut items = Collection::default();
        for item in [
            sample(&other, 1),
            sample(&other, 2),
            sample_range(&file, 1, MAX_MERGED_LINES),
            sample(&file, MAX_MERGED_LINES + 1),
        ] {
            items.add(item);
        }
        let full = items.checked(Action::Bundle);
        assert!(matches!(full, Feedback::Copy { .. }));
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(TOO_LONG));
        assert_eq!(items.checked(Action::Bundle), full);
        items.items[3].markdown.push('!');
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(STALE[3]));
        items.items[3].markdown.pop();
        assert_eq!(items.checked(Action::Bundle), full);
        items.items.pop();
        items.add(sample(&file, MAX_MERGED_LINES));
        assert_eq!(items.checked(Action::Merge), Feedback::Notice(MERGED[1]));
        assert_eq!(items.items[1], sample_range(&file, 1, MAX_MERGED_LINES));
    }

    #[test]
    fn merged_markdown_budget_counts_labels_and_fences() {
        let file = Path::new(file!());
        let items = [sample(file, 1), sample(file, 2)];
        let text = "a".repeat(MAX_BYTES - 3) + "\nb";
        let sources = HashMap::from([(&items[0].path, Some(text))]);
        assert_eq!(compact(&items, &sources), Err(MERGE_FAILED));
    }

    #[test]
    fn portable_export_joins_only_covered_lines_and_preserves_slots_and_undo_order() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let other = file.with_file_name("source.rs");
        let mut items = Collection::default();
        for item in [
            sample_range(&file, 5, 7),
            sample(&other, 1),
            sample_range(&file, 1, 3),
            sample(&file, 2),
            sample(&file, 9),
            sample_range(&file, 3, 4),
        ] {
            items.add(item);
        }
        let full = items.checked(Action::Bundle);
        let links = items.checked(Action::Links);
        let Feedback::Copy { text, .. } = items.checked(Action::Portable(None)) else {
            panic!()
        };
        assert_eq!(text, format!(
            "File 1 · ` collection.rs:1-7 `\n\n{}\n\nFile 1 · ` collection.rs:9 `\n\n{}\n\nFile 2 · ` source.rs:1 `\n\n{}",
            source::fenced_code(&sample_range(&file, 1, 7).code, &file),
            source::fenced_code(&sample(&file, 9).code, &file),
            source::fenced_code(&sample(&other, 1).code, &other),
        ));
        assert_eq!(items.checked(Action::Bundle), full);
        assert_eq!(items.checked(Action::Links), links);
        assert_eq!(items.items.pop(), Some(sample_range(&file, 3, 4)));
    }

    #[test]
    fn portable_slot_checks_only_that_range_and_keeps_its_original_error_number() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        items.add(sample(&file, 1));
        items.add(sample(&file, 2));
        items.items[0].path = file.join("unavailable");
        let all = Action::Portable(None);
        let second = Action::Portable(Some(1));
        assert_eq!(items.checked(all), Feedback::Notice(STALE[0]));
        let Feedback::Copy { text, .. } = items.checked(second) else {
            panic!()
        };
        assert_eq!(
            text,
            format!(
                "` collection.rs:2 `\n\n{}",
                source::fenced_code(&items.items[1].code, &file)
            )
        );
        items.items[1].markdown.push('!');
        assert_eq!(items.checked(second), Feedback::Notice(STALE[1]));
        assert_eq!(
            items.checked(Action::Portable(Some(7))),
            Feedback::Notice(NO_SLOT)
        );
        assert_eq!(items.items.len(), 2);
    }

    #[test]
    fn portable_labels_disambiguate_same_names_and_fence_markdown_without_directories() {
        let mut one = sample(Path::new(file!()), 1);
        let mut two = sample(Path::new(file!()), 1);
        one.path = "/private/a/`[示例]`.rs".into();
        two.path = "/private/b/`[示例]`.rs".into();
        let items = [one, two];
        let mut sources = HashMap::from([
            (&items[0].path, Some("```".to_string())),
            (&items[1].path, Some("代码".to_string())),
        ]);
        assert_eq!(
            portable(&items, &sources).unwrap(),
            concat!(
                "File 1 · `` `[示例]`.rs:1 ``\n\n````rust\n```\n````\n\n",
                "File 2 · `` `[示例]`.rs:1 ``\n\n```rust\n代码\n```"
            )
        );
        sources.insert(&items[0].path, Some("x".repeat(MAX_BYTES - 1)));
        assert!(portable(&items, &sources).is_none());
    }

    #[test]
    fn relocation_requires_unique_complete_lines_including_overlaps() {
        assert_eq!(
            unique_range(
                &search_text("prefix中文\r\n中文\r\n\tend"),
                "中文\n\tend\n",
                0
            ),
            Ok(Lines { first: 2, last: 3 })
        );
        assert_eq!(
            unique_range(&search_text("prefix中文\n中文!\n"), "中文\n", 0),
            Err(UNRESOLVED[0])
        );
        assert_eq!(
            unique_range(&search_text("x\nx\nx\n"), "x\nx\n", 1),
            Err(AMBIGUOUS[1])
        );
        assert_eq!(
            unique_range(&search_text(" \n"), " \n", 2),
            Err(UNRESOLVED[2])
        );
    }

    #[test]
    fn relocation_is_atomic_and_rebuilds_both_exports() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        assert_eq!(items.relocate(), Feedback::Notice(EMPTY));
        for n in [1, 2] {
            let mut item = sample(&file, n);
            item.lines = Lines::single(n + 10);
            item.markdown = source::format_quote(&item.code, &file, item.lines).unwrap();
            items.add(item);
        }
        let original = items.items[0].markdown.clone();
        items.items[1].code.push_str("missing\n");
        assert_eq!(items.relocate(), Feedback::Notice(UNRESOLVED[1]));
        assert_eq!(items.items[0].lines, Lines::single(11));
        assert_eq!(items.items[0].markdown, original);
        items.items[1].code = sample(&file, 2).code;
        assert_eq!(items.checked(Action::Links), Feedback::Notice(STALE[0]));
        assert_eq!(items.relocate(), Feedback::Notice(MOVED));
        assert_eq!(items.relocate(), Feedback::Notice(VERIFIED[1]));
        assert_eq!(items.items, [sample(&file, 1), sample(&file, 2)]);
        for action in [Action::Links, Action::Bundle] {
            let Feedback::Copy { text, .. } = items.checked(action) else {
                panic!()
            };
            assert!(text.contains("#L1)"));
            assert!(text.contains("#L2)"));
            assert!(!text.contains("#L11)"));
        }
    }

    #[test]
    fn relocation_rejects_collisions_and_oversized_exports() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        items.add(sample(&file, 1));
        let mut moved = sample(&file, 1);
        moved.lines = Lines::single(3);
        moved.markdown = source::format_quote(&moved.code, &file, moved.lines).unwrap();
        items.add(moved);
        assert_eq!(items.relocate(), Feedback::Notice(COLLISION));
        assert_eq!(items.items[1].lines, Lines::single(3));

        items.items[0] = sample(&file, 2);
        items.items[0].markdown = "x".repeat(MAX_BYTES - items.items[1].markdown.len() - 1);
        assert_eq!(items.relocate(), Feedback::Notice(TOO_LARGE));
        assert_eq!(items.items[1].lines, Lines::single(3));
    }

    #[test]
    fn duplicate_ranges_and_replacements_preserve_insertion_order() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let other = file.with_file_name("source.rs");
        let mut items = Collection::default();
        assert_eq!(items.add(sample(&file, 2)), STATUS[0]);
        items.add(sample(&other, 1));
        items.add(sample(&file, 1));
        assert_eq!(items.add(sample(&file, 2)), DUPLICATE[0]);
        let expected = [
            sample(&file, 2).markdown,
            sample(&other, 1).markdown,
            sample(&file, 1).markdown,
        ]
        .join("\n\n");
        for _ in 0..2 {
            let Feedback::Copy { text, .. } = items.checked(Action::Bundle) else {
                panic!()
            };
            assert_eq!(text, expected);
        }
        // A single stale item invalidates the whole bundle. Re-adding
        // that same range refreshes its slot without losing the others.
        items.items[0].markdown.push('!');
        assert_eq!(items.checked(Action::Bundle), Feedback::Notice(STALE[0]));
        assert_eq!(items.add(sample(&file, 2)), UPDATED[0]);
        let Feedback::Copy { text, .. } = items.checked(Action::Bundle) else {
            panic!()
        };
        assert_eq!(text, expected);
        assert!(!format!("{items:?}").contains("collection.rs"));
    }

    #[test]
    fn stale_slots_block_both_formats_and_pruning_preserves_valid_ranges_in_order() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let other = file.with_file_name("source.rs");
        let mut items = Collection::default();
        items.add(sample(&file, 1));
        items.add(sample(&file, 3));
        items.add(sample(&other, 1));
        items.add(sample(&file, 2));
        items.items[1].markdown.push('!');
        items.items[3].path = file.join("unreadable");
        for action in [Action::Check, Action::Bundle, Action::Links] {
            assert_eq!(items.checked(action), Feedback::Notice(STALE[1]));
            assert_eq!(items.items.len(), 4);
        }
        assert_eq!(items.checked(Action::Prune), Feedback::Notice(KEPT[1]));
        assert_eq!(items.items, [sample(&file, 1), sample(&other, 1)]);
        assert_eq!(items.checked(Action::Check), Feedback::Notice(VERIFIED[1]));
        let Feedback::Copy { text, .. } = items.checked(Action::Links) else {
            panic!()
        };
        let links = [&file, &other].map(|path| reference(path, Some(Lines::single(1))).unwrap());
        assert_eq!(text, links.join("\n"));
        assert!(matches!(
            items.checked(Action::Bundle),
            Feedback::Copy { .. }
        ));
    }

    #[test]
    fn prune_rechecks_recovered_sources_and_can_empty_the_collection() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        items.add(sample(&file, 1));
        items.items[0].markdown.push('!');
        assert_eq!(items.checked(Action::Check), Feedback::Notice(STALE[0]));
        items.items[0].markdown.pop();
        assert_eq!(items.checked(Action::Prune), Feedback::Notice(VERIFIED[0]));
        assert_eq!(items.items, [sample(&file, 1)]);
        items.items[0].markdown.push('!');
        assert!(matches!(items.checked(Action::Prune), Feedback::Notice(_)));
        for action in [Action::Check, Action::Prune, Action::Bundle, Action::Links] {
            assert_eq!(items.checked(action), Feedback::Notice(EMPTY));
        }
    }

    #[test]
    fn bounds_are_atomic_and_include_the_markdown_separators() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        for n in 1..=MAX_ITEMS as u32 {
            items.add(sample(&file, n));
        }
        let full = items.checked(Action::Bundle);
        assert!(matches!(full, Feedback::Copy { .. }));
        items.add(sample(&file, MAX_ITEMS as u32 + 1));
        assert_eq!(items.checked(Action::Bundle), full);
        let mut huge = sample(&file, 1);
        huge.markdown = "x".repeat(MAX_BYTES);
        items.add(huge);
        assert_eq!(items.checked(Action::Bundle), full);
    }

    #[test]
    fn a_new_job_cannot_reuse_a_previous_collection_even_with_the_same_pid() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        let mut stale = sample(&file, 1);
        stale.job.started += 1;
        items.add(stale);
        items.add(sample(&file, 2));
        assert_eq!(items.items, [sample(&file, 2)]);
    }
}
