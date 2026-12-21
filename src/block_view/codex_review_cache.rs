//! Per-window review history. The window has one immutable project root.
//! Never retain GTK controls, the file index or patch text across a switch.
use super::{FileMenu, Index, Notes};
use jterm_core::codex_ide::Snapshot;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;

const MAX_INACTIVE: usize = 8;

#[derive(Default)]
struct Review {
    notes: Notes,
    read: HashMap<String, [u8; 32]>,
}

impl Review {
    fn capture(index: &Index, mut notes: Notes) -> Self {
        // Once invalid, a note stays invalid even if the same patch returns.
        for note in &mut notes.0 {
            if !note.is_current(index)
                || !note
                    .version
                    .is_some_and(|(id, _)| index.complete.contains(&id))
            {
                note.version = None;
            }
        }
        let mut read = HashMap::new();
        for file in index.files.iter().filter(|file| file.reviewed) {
            if let Some(digest) = file
                .newest_change
                .filter(|id| index.complete.contains(id))
                .and_then(|id| index.versions.get(&id))
            {
                read.insert(file.path.clone(), *digest);
            }
        }
        Self { notes, read }
    }

    fn is_empty(&self) -> bool {
        self.read.is_empty() && self.notes.0.is_empty()
    }

    fn restore(mut self, index: &mut Index) -> Notes {
        // Resume reallocates row ids. Compare the complete visible evidence
        // for this path, then bind to the new id for normal live updates.
        for note in &mut self.notes.0 {
            note.version = note.version.and_then(|(_, digest)| {
                index
                    .version(&note.path)
                    .filter(|(id, incoming)| index.complete.contains(id) && *incoming == digest)
            });
        }
        for file in &mut index.files {
            file.reviewed = file.newest_change.is_some_and(|id| {
                index.complete.contains(&id)
                    && self
                        .read
                        .get(&file.path)
                        .is_some_and(|digest| index.versions.get(&id) == Some(digest))
            });
        }
        self.notes
    }
}

#[derive(Default)]
pub(super) struct History {
    inactive: VecDeque<(String, Review)>,
    // Paginated resume can publish the new owner with empty entries before
    // its first history page. Do not invalidate or activate anything yet.
    incoming: Option<Review>,
}

impl History {
    pub(super) fn has_notes(&self) -> bool {
        self.inactive
            .iter()
            .map(|(_, review)| review)
            .chain(&self.incoming)
            .any(|review| !review.notes.0.is_empty())
    }

    fn remove(&mut self, thread: &str) -> Option<Review> {
        let position = self.inactive.iter().position(|(id, _)| id == thread)?;
        self.inactive.remove(position).map(|(_, review)| review)
    }

    fn switch(&mut self, from: Option<&str>, to: Option<&str>, archived: bool, current: Review) {
        // Take the target first: it may be the oldest entry in a full cache.
        let outgoing = self.incoming.take().unwrap_or(current);
        self.incoming = to.and_then(|id| self.remove(id));
        if let Some(id) = from.filter(|id| !id.is_empty() && id.len() <= 128) {
            self.remove(id);
            if !archived && !outgoing.is_empty() {
                self.inactive.push_back((id.to_owned(), outgoing));
                if self.inactive.len() > MAX_INACTIVE {
                    self.inactive.pop_front();
                }
            }
        }
    }
}

impl FileMenu {
    pub(in super::super) fn parked_review(&self, thread: &str) -> bool {
        self.history
            .borrow()
            .inactive
            .iter()
            .any(|(id, _)| id == thread)
    }

    pub(in super::super) fn switch_review_thread(
        &self,
        from: Option<&str>,
        snapshot: &Snapshot,
        archived: bool,
    ) {
        if self.project == Path::new(&snapshot.root) {
            let current = Review::capture(&self.index.borrow(), self.notes.take());
            self.history.borrow_mut().switch(
                from,
                snapshot.thread_id.as_deref(),
                archived,
                current,
            );
        } else {
            self.history.take();
        }
        self.reset();
    }

    pub(in super::super) fn refresh_review_thread(self: &Rc<Self>, ready: bool, changed: bool) {
        let incoming = if ready {
            self.history.borrow_mut().incoming.take()
        } else {
            None
        };
        if let Some(review) = incoming {
            // Consume exactly the first ready page. Loading older history
            // later must not silently revalidate a missing change.
            let mut index = Index::collect(&self.project, &self.find.rows.borrow());
            *self.notes.borrow_mut() = review.restore(&mut index);
            *self.index.borrow_mut() = index;
            if self.button.is_active() {
                self.populate();
            }
        } else if changed {
            self.refresh();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{gtk::prelude::*, Change};
    use super::*;
    use jterm_core::codex_ide::Entry;

    fn entry() -> Entry {
        Entry {
            id: 1,
            kind: "activity".into(),
            item_type: "fileChange".into(),
            status: "completed".into(),
            text: "文件 1 · completed".into(),
            details: "文件 1 · completed\n--- a.rs\n+first".into(),
            paths: vec!["a.rs".into()],
        }
    }

    #[test]
    fn clipped_missing_or_unfinished_diffs_are_never_reused() {
        let mut patch = entry();
        let complete = |patch: &Entry| Change::from_entry(patch).unwrap().complete;
        assert!(complete(&patch));
        for hint in ["仅统计前 24 项", "仅索引前 24 个路径", "差异预览已达上限"]
        {
            patch.text = format!("文件 1 · completed · {hint}");
            assert!(!complete(&patch));
        }
        patch = entry();
        patch.status = "inProgress".into();
        assert!(!complete(&patch));
        patch = entry();
        for details in [
            "+first…\n",
            "…\n\n--- b.rs\n+small",
            "",
            "文件 1 · completed",
            "--- a.rs [update]",
            "文件 1 · completed\n--- a.rs [update]",
            "--- a.rs\n+first\n\n--- b.rs [update]",
            "--- a.rs [update]\n\n--- b.rs\n+second",
        ] {
            patch.details = details.into();
            assert!(!complete(&patch));
        }
    }

    fn files(id: u64, digest: u8) -> Index {
        let mut index = Index::from_mentions(
            Path::new("/work"),
            [(id, "a.rs", true), (id, "b.rs", true)].into_iter(),
        );
        index.versions.insert(id, [digest; 32]);
        index.complete.insert(id);
        index
    }

    fn saved(complete: bool) -> Review {
        let mut index = files(1, 7);
        if !complete {
            index.complete.clear();
        }
        index.files[0].reviewed = true;
        let mut notes = Notes::default();
        for path in ["a.rs", "b.rs"] {
            assert!(notes.save(&index, path, index.version(path).unwrap(), path));
        }
        notes.0[1].version = None;
        Review::capture(&index, notes)
    }

    #[test]
    fn restoring_matches_version_and_path_but_never_revives_a_stale_note() {
        let mut index = files(77, 7);
        let notes = saved(true).restore(&mut index);
        assert_eq!(index.progress(), (1, 2));
        assert!(index.files[0].reviewed);
        assert_eq!(notes.0[0].version, Some((77, [7; 32])));
        assert_eq!(notes.0[1].version, None);
        let mut partial = files(1, 7);
        partial.complete.clear();
        for (mut returned, was_complete) in
            [(files(1, 9), true), (partial, true), (files(2, 7), false)]
        {
            let notes = saved(was_complete).restore(&mut returned);
            assert_eq!(returned.progress(), (0, 2));
            let notes = Review::capture(&returned, notes).restore(&mut index);
            assert_eq!(index.progress(), (0, 2));
            assert_eq!(notes.0.len(), 2);
            assert!(notes.0.iter().all(|n| n.version.is_none()));
        }
    }

    #[test]
    fn history_excludes_the_active_thread_and_keeps_only_the_eight_most_recent() {
        let mut history = History::default();
        for id in [None, Some("")] {
            history.switch(id, None, false, saved(true));
        }
        assert!(history.inactive.is_empty());
        for n in 0..8 {
            history.switch(Some(&n.to_string()), None, false, saved(true));
        }
        history.switch(Some("8"), Some("0"), false, saved(true));
        assert!(history.incoming.is_some());
        assert_eq!(history.inactive.len(), 8);
        // Even a second switch before the first history page must preserve 0.
        history.switch(Some("0"), Some("9"), false, Review::default());
        assert!(history.incoming.is_none());
        assert!(history.remove("1").is_none());
        assert!(history.remove("0").is_some());
        history.switch(Some("9"), None, true, saved(true));
        assert!(history.remove("9").is_none());
    }

    pub(in super::super) fn check_switch(menu: &Rc<FileMenu>, apply: impl Fn(&[Entry])) {
        menu.reset();
        let mut patch = entry();
        apply(std::slice::from_ref(&patch));
        menu.update(false);
        {
            let mut index = menu.index.borrow_mut();
            index.files[0].reviewed = true;
            menu.selection.borrow_mut().add(&mut index.files[0]);
            let version = index.version("a.rs").unwrap();
            assert!(menu
                .notes
                .borrow_mut()
                .save(&index, "a.rs", version, "first"));
        }
        menu.open_note("a.rs");
        menu.editing
            .borrow()
            .as_ref()
            .unwrap()
            .input
            .buffer()
            .set_text("unsaved");
        let state = |id: &str| Snapshot {
            thread_id: Some(id.into()),
            root: menu.project.to_str().unwrap().into(),
            ..Default::default()
        };
        menu.switch_review_thread(Some("a"), &state("b"), false);
        assert!(menu.parked_review("a") && menu.has_notes());
        assert!(menu.editing.borrow().is_none());
        assert!(menu.selection.borrow().0.is_empty());
        assert!(menu.notes.borrow().0.is_empty());
        menu.switch_review_thread(Some("b"), &state("a"), false);
        apply(&[]);
        menu.refresh_review_thread(false, true);
        assert!(menu.has_notes() && menu.notes.borrow().0.is_empty());
        patch.id = 77;
        apply(std::slice::from_ref(&patch));
        menu.refresh_review_thread(true, true);
        assert_eq!(menu.index.borrow().progress(), (1, 1));
        assert_eq!(menu.notes.borrow().0[0].text, "first");
        assert_eq!(menu.notes.borrow().0[0].version.unwrap().0, 77);
        assert!(menu
            .notes
            .borrow()
            .draft(&menu.index.borrow())
            .contains("first"));

        menu.switch_review_thread(Some("a"), &state("b"), false);
        menu.switch_review_thread(Some("b"), &state("a"), false);
        apply(&[]);
        menu.refresh_review_thread(true, false);
        assert_eq!(menu.notes.borrow().0[0].version, None);
        apply(&[patch]);
        menu.refresh_review_thread(true, true);
        assert_eq!(menu.notes.borrow().0[0].version, None);
        assert_eq!(menu.index.borrow().progress(), (0, 1));
        menu.switch_review_thread(Some("a"), &state("b"), false);
        let mut other = state("a");
        other.root = "/another-project".into();
        menu.switch_review_thread(Some("b"), &other, false);
        assert!(!menu.has_notes());
    }
}
