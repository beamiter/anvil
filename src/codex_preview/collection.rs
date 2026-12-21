//! An in-memory collection owned by one terminal. New excerpts are staged
//! by the path transaction and admitted only after its restore was accepted.
use super::{source, Action, Feedback, Lines, Preview, Target};
use std::{collections::HashMap, fmt, path::PathBuf};

const MAX_ITEMS: usize = 8;
const MAX_BYTES: usize = 64 * 1024;
const EMPTY: &str = "No excerpts. Press a to add visible code.";
const STALE: &str =
    "Source changed or unavailable. Re-add the range or clear with z. Nothing copied.";
const STATUS: [&str; MAX_ITEMS + 1] = [
    "Collection cleared",
    "1/8 excerpts · w Copy all · u Undo · z Clear",
    "2/8 excerpts · w Copy all · u Undo · z Clear",
    "3/8 excerpts · w Copy all · u Undo · z Clear",
    "4/8 excerpts · w Copy all · u Undo · z Clear",
    "5/8 excerpts · w Copy all · u Undo · z Clear",
    "6/8 excerpts · w Copy all · u Undo · z Clear",
    "7/8 excerpts · w Copy all · u Undo · z Clear",
    "8/8 excerpts · w Copy all · u Undo · z Clear",
];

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
        let markdown = source::quote(&source, &path, lines)?;
        Some(Target::Collect(Excerpt {
            job,
            path,
            lines,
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
}

impl Collection {
    // Called only after a physical gesture on the focused local Codex pane.
    // These actions do not need the current path or a synthetic PTY key.
    pub(crate) fn local(&mut self, preview: &Preview) -> Option<Feedback> {
        if let Some(first) = self.items.first() {
            if Some(first.job) != Job::current(preview.foreground) {
                self.items.clear();
            }
        }
        match preview.action {
            Action::Bundle => Some(self.bundle()),
            Action::Undo => Some(Feedback::Notice(if self.items.pop().is_some() {
                STATUS[self.items.len()]
            } else {
                EMPTY
            })),
            Action::Clear => {
                self.items.clear();
                Some(Feedback::Notice(STATUS[0]))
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
        STATUS[self.items.len()]
    }

    fn bundle(&self) -> Feedback {
        if self.items.is_empty() {
            return Feedback::Notice(EMPTY);
        }
        // Recheck only explicitly collected lines. Read each file once, even
        // if several nonadjacent excerpts came from it. No partial writes.
        let mut sources = HashMap::new();
        let mut text = String::new();
        for item in &self.items {
            let file = sources
                .entry(&item.path)
                .or_insert_with(|| source::read_source(&item.path));
            if file
                .as_deref()
                .and_then(|src| source::quote(src, &item.path, item.lines))
                .as_ref()
                != Some(&item.markdown)
            {
                return Feedback::Notice(STALE);
            }
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&item.markdown);
        }
        Feedback::Copy {
            text,
            message: "Collected Markdown copied · z Clear",
        }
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
            job: job(),
            path: path.into(),
            lines,
            markdown,
        }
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
            let Feedback::Copy { text, .. } = items.bundle() else {
                panic!()
            };
            assert_eq!(text, expected);
        }
        // A single stale item invalidates the whole bundle. Re-adding
        // that same range refreshes its slot without losing the others.
        items.items[0].markdown.push('!');
        assert_eq!(items.bundle(), Feedback::Notice(STALE));
        items.add(sample(&file, 2));
        let Feedback::Copy { text, .. } = items.bundle() else {
            panic!()
        };
        assert_eq!(text, expected);
        assert!(!format!("{items:?}").contains("collection.rs"));
    }

    #[test]
    fn bounds_are_atomic_and_include_the_markdown_separators() {
        let file = Path::new(file!()).canonicalize().unwrap();
        let mut items = Collection::default();
        for n in 1..=MAX_ITEMS as u32 {
            items.add(sample(&file, n));
        }
        let full = items.bundle();
        assert!(matches!(full, Feedback::Copy { .. }));
        items.add(sample(&file, MAX_ITEMS as u32 + 1));
        assert_eq!(items.bundle(), full);
        let mut huge = sample(&file, 1);
        huge.markdown = "x".repeat(MAX_BYTES);
        items.add(huge);
        assert_eq!(items.bundle(), full);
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
