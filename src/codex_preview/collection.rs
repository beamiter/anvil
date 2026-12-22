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
    "1/4  h More · x Quote · r Code · y Link · e Edit · o Open · f Folder",
    "2/4  h More · a Add · i Check · w Copy all · l Links only · u Undo · z Clear",
    "3/4  h More · n Relocate · g Drop stale · v Actions · t Tree · s Files · b Blame · d Diff",
    "4/4  h Restart · Ctrl+X c Back to chat, then /agents for Command Center",
];

const MAX_ITEMS: usize = 8;
const MAX_BYTES: usize = 64 * 1024;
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
    "/8 collected · i Check · w Copy all · l Links only · u Remove last"
);
const VERIFIED: [&str; MAX_ITEMS] = numbered!(
    "All verified · ",
    "/8 collected · w Copy all · l Links only"
);
const STALE: [&str; MAX_ITEMS] = numbered!(
    "Excerpt ",
    " changed or unavailable. n Relocate · g Drop stale · a Re-add"
);
const KEPT: [&str; MAX_ITEMS] = numbered!(
    "Dropped stale excerpts · ",
    "/8 left · w Copy all · l Links only"
);
const CLEARED: &str = "Collection cleared";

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

pub(super) fn capture(preview: &Preview, path: PathBuf) -> Target {
    let verified = || {
        if !path.is_absolute() || !path.is_file() {
            return None;
        }
        let job = Job::current(preview.foreground)?;
        let source = source::read_source(&path)?;
        let lines = preview.location.as_ref()?.selected(&source)?;
        let code = source::code_lines(&source, lines)?;
        let markdown = source::format_quote(&code, &path, lines)?;
        Some(Target::Collect(Excerpt {
            job,
            path,
            lines,
            code,
            markdown,
        }))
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

// Pad both ends so only whole lines match, including an unterminated last
// line. Restart one byte after the leading newline to detect overlaps.
fn unique_range(source: &str, code: &str) -> Option<Lines> {
    if code.trim().is_empty() {
        return None;
    }
    let mut text = String::from("\n");
    for line in source.lines() {
        text.push_str(line);
        text.push('\n');
    }
    let needle = format!("\n{code}");
    let start = text.find(&needle)?;
    if text[start + 1..].contains(&needle) {
        return None;
    }
    let first = 1 + text[..start].bytes().filter(|b| *b == b'\n').count() as u32;
    Some(Lines {
        first,
        last: first + code.lines().count() as u32 - 1,
    })
}

const COLLISION: &str = "Two excerpts resolve to the same range. Nothing moved.";
const TOO_LARGE: &str = "Updated collection exceeds 64 KiB. Nothing moved.";
const MOVED: &str = "Relocated and verified · w Copy all · l Links only";
const UNRESOLVED: [&str; MAX_ITEMS] = numbered!(
    "No unique match for excerpt ",
    ". Nothing moved. Re-add it or press g to drop stale excerpts."
);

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
            let Some(src) = sources
                .entry(&item.path)
                .or_insert_with(|| source::read_source(&item.path))
                .as_deref()
            else {
                return Feedback::Notice(UNRESOLVED[index]);
            };
            let lines = if source::code_lines(src, item.lines).as_ref() == Some(&item.code) {
                bytes += item.markdown.len();
                item.lines
            } else {
                let Some(lines) = unique_range(src, &item.code) else {
                    return Feedback::Notice(UNRESOLVED[index]);
                };
                let Some(markdown) = source::quote(src, &item.path, lines) else {
                    return Feedback::Notice(UNRESOLVED[index]);
                };
                bytes += markdown.len();
                updates.push((index, lines, markdown));
                lines
            };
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
            Action::Bundle | Action::Links | Action::Check | Action::Prune => {
                Some(self.checked(preview.action))
            }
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
            return "Collection full. Press u to remove the last excerpt.";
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
                return "Already collected. Press w to copy all.";
            }
            self.items[index] = excerpt;
            return "Updated the collected range. Press w to copy all.";
        }
        self.items.push(excerpt);
        STATUS[self.items.len() - 1]
    }

    // Each gesture sees one snapshot per file, even for nonadjacent ranges.
    // Check again on prune: a file may have recovered since the last warning.
    fn stale_indices(&self) -> Vec<usize> {
        let mut sources = HashMap::new();
        let mut stale = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            let file = sources
                .entry(&item.path)
                .or_insert_with(|| source::read_source(&item.path));
            if file
                .as_deref()
                .and_then(|src| source::quote(src, &item.path, item.lines))
                .as_ref()
                != Some(&item.markdown)
            {
                stale.push(index);
            }
        }
        stale
    }

    fn checked(&mut self, action: Action) -> Feedback {
        if self.items.is_empty() {
            return Feedback::Notice(EMPTY);
        }
        let stale = self.stale_indices();
        if let Some(&first) = stale.first() {
            if action != Action::Prune {
                return Feedback::Notice(STALE[first]);
            }
            for index in stale.into_iter().rev() {
                self.items.remove(index);
            }
            return Feedback::Notice(if self.items.is_empty() {
                "All excerpts were stale. Collection cleared."
            } else {
                KEPT[self.items.len() - 1]
            });
        }

        // Build the clipboard payload only after every range passed. Construct
        // links from path and lines, never by slicing the stored source text.
        let mut text = String::new();
        let message = match action {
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
        let lines = Lines::single(n);
        let markdown = source::quote(&source::read_source(path).unwrap(), path, lines).unwrap();
        Excerpt {
            code: source::code_lines(&source::read_source(path).unwrap(), lines).unwrap(),
            job: job(),
            path: path.into(),
            lines,
            markdown,
        }
    }

    #[test]
    fn relocation_requires_unique_complete_lines_including_overlaps() {
        assert_eq!(
            unique_range("prefix中文\r\n中文\r\n\tend", "中文\n\tend\n"),
            Some(Lines { first: 2, last: 3 })
        );
        assert_eq!(unique_range("prefix中文\n中文!\n", "中文\n"), None);
        assert_eq!(unique_range("x\nx\nx\n", "x\nx\n"), None);
        assert_eq!(unique_range(" \n", " \n"), None);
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
        items.add(sample(&file, 2));
        items.add(sample(&other, 1));
        items.add(sample(&file, 1));
        items.add(sample(&file, 2));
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
        items.add(sample(&file, 2));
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
