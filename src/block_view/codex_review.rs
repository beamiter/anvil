//! Cycle through indexed changes without changing which reference the
//! reader has selected for insertion, preview or their review draft.
use super::{chrome_label, gtk, FileMenu, Index, Version};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    path: String,
    version: Version,
}

impl Target {
    fn matches_note(&self, path: &str, version: Option<Version>) -> bool {
        self.path == path && Some(self.version) == version
    }
}

impl Index {
    fn mark_and_advance(&mut self, at: &Target, next: &Target) -> bool {
        // Resolve both endpoints before touching a mark. The normal "next"
        // action can wrap onto the only unread file, but this action cannot.
        if at.path == next.path
            || self.version(&at.path) != Some(at.version)
            || self.next_unread(Some(at)).as_ref() != Some(next)
        {
            return false;
        }
        let Some(file) = self
            .files
            .iter_mut()
            .find(|file| file.path == at.path && !file.reviewed)
        else {
            return false;
        };
        file.reviewed = true;
        true
    }

    fn next_unread(&self, after: Option<&Target>) -> Option<Target> {
        let offset = after
            .and_then(|cursor| self.files.iter().position(|file| file.path == cursor.path))
            .map_or(0, |i| i + 1);
        let (head, tail) = self.files.split_at(offset);
        tail.iter()
            .chain(head)
            .filter(|file| !file.reviewed)
            .find_map(|file| {
                let id = file.newest_change?;
                Some(Target {
                    path: file.path.clone(),
                    version: (id, *self.versions.get(&id)?),
                })
            })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Review {
    at: Target,
    marked: bool,
    next: Option<Target>,
    progress: (usize, usize),
}

pub(super) struct Reader {
    pub(super) launch: gtk::Box,
    row: gtk::Box,
    current: RefCell<Option<Review>>,
    note: gtk::glib::WeakRef<gtk::Button>,
}

impl Reader {
    pub(super) fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.set_visible(false);
        let launch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        Self {
            launch,
            row,
            current: RefCell::default(),
            note: gtk::glib::WeakRef::new(),
        }
    }

    pub(super) fn active(&self) -> bool {
        self.current.borrow().is_some()
    }

    pub(super) fn clear_launch(&self) {
        if let Some(button) = self.launch.first_child() {
            self.launch.remove(&button);
        }
    }

    fn detach(&self) {
        self.note.set(None);
        while let Some(child) = self.row.first_child() {
            self.row.remove(&child);
        }
    }
}

impl FileMenu {
    pub(in super::super) fn review_row(&self) -> &gtk::Box {
        &self.reader.row
    }

    fn next_target(&self) -> Option<Target> {
        self.index
            .borrow()
            .next_unread(self.reader.current.borrow().as_ref().map(|r| &r.at))
    }

    pub(super) fn update_launch(self: &Rc<Self>, total: usize) {
        self.reader.clear_launch();
        self.reader.launch.set_visible(total != 0);
        if total == 0 {
            return;
        }
        let button = self.next_button(self.next_target(), true);
        self.reader.launch.append(&button);
    }

    fn next_button(self: &Rc<Self>, target: Option<Target>, popup: bool) -> gtk::Button {
        let button = gtk::Button::with_label("下一未阅");
        button.add_css_class("codex-chip");
        button.set_focus_on_click(false);
        let Some(target) = target else {
            button.set_sensitive(false);
            button.set_tooltip_text(Some("所有已索引的变更文件均已阅"));
            return button;
        };
        button.set_tooltip_text(Some(&format!(
            "查看下一未阅文件的最新变更 · {}\n遍历全部已索引的变更文件，不受筛选影响，不自动标为已阅。", target.path
        )));
        button.update_property(&[gtk::accessible::Property::Label(&format!(
            "下一未阅 · {}",
            target.path
        ))]);
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            let valid = if popup {
                files.browsing() && button.is_ancestor(&files.reader.launch)
            } else {
                files.live_review_button(button)
            };
            if !valid || files.next_target().as_ref() != Some(&target) {
                return;
            }
            if popup {
                files.button.popdown();
            }
            files.show_review(&target);
            files.reader.clear_launch();
            files.summary.set_text("");
            files.find.locate_reference(target.version.0);
        });
        button
    }

    fn live_review_button(&self, button: &gtk::Button) -> bool {
        !self.button.is_active()
            && button.is_sensitive()
            && button.is_mapped()
            && button.is_ancestor(&self.reader.row)
    }

    // A dismissed popover can still hold an unfinished note. Never replace
    // its buffer when the user moves on to another file in the review bar.
    pub(super) fn sync_review_note(&self) {
        let Some(button) = self.reader.note.upgrade() else {
            return;
        };
        let review = self.reader.current.borrow();
        let Some(review) = review.as_ref() else {
            return;
        };
        let path = &review.at.path;
        let editing = self.editing.borrow();
        let notes = self.notes.borrow();
        let blocked = if editing.as_ref().is_some_and(|e| &e.path != path) {
            Some("请先在会话文件中完成其他文件的批注")
        } else if notes.get(path).is_none() && notes.0.len() >= super::MAX_NOTES {
            Some("已达到 32 个文件的批注上限")
        } else {
            None
        };
        button.set_sensitive(blocked.is_none());
        let hint = blocked.unwrap_or(if editing.is_some() {
            "继续编辑未保存的批注"
        } else if notes.get(path).is_some() {
            "编辑此文件的批注"
        } else {
            "给此文件写批注，不会自动标为已阅"
        });
        button.set_tooltip_text(Some(&format!("{hint} · {path}")));
    }

    fn review_note_button(self: &Rc<Self>, target: &Target) -> gtk::Button {
        let button = gtk::Button::with_label("批注");
        button.add_css_class("codex-chip");
        button.set_focus_on_click(false);
        button.update_property(&[gtk::accessible::Property::Label(&format!(
            "批注 · {}",
            target.path
        ))]);
        self.reader.note.set(Some(&button));
        self.sync_review_note();
        let weak = Rc::downgrade(self);
        let target = target.clone();
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.live_review_button(button)
                || files.index.borrow().version(&target.path) != Some(target.version)
            {
                return;
            }
            if files.editing.borrow().is_none() {
                files.open_note(&target.path);
            }
            {
                let mut editing = files.editing.borrow_mut();
                let Some(edit) = editing.as_mut() else { return };
                if !target.matches_note(&edit.path, edit.version) {
                    return;
                }
                edit.review = Some(target.version);
            }
            // Prepare the editor before GTK measures and maps the popover.
            files.button.popup();
        });
        button
    }

    pub(super) fn editing_current_review(&self, edit: &super::NoteEdit) -> bool {
        self.reader
            .current
            .borrow()
            .as_ref()
            .is_some_and(|r| r.at.matches_note(&edit.path, edit.review))
    }

    pub(super) fn return_to_review(&self) {
        self.button.popdown();
        self.editing.take();
        self.clear_note_panel();
        // Refresh the hidden file list the next time it is opened. Leave
        // the transcript and the selected mention exactly where they are.
        self.summary.set_text("");
        self.sync_review_note();
        if !self.reader.note.upgrade().is_some_and(|b| b.grab_focus()) {
            self.button.grab_focus();
        }
    }

    pub(super) fn end_review(&self) {
        self.reset_return_label();
        if self.reader.row.focus_child().is_some() {
            self.button.grab_focus();
        }
        if self.reader.current.take().is_some() {
            self.reader.clear_launch();
            self.summary.set_text("");
        }
        self.reader.detach();
        self.reader.row.set_visible(false);
    }

    pub(super) fn reconcile_review(self: &Rc<Self>) {
        let target = self.reader.current.borrow().as_ref().map(|r| r.at.clone());
        if let Some(target) = target {
            self.show_review(&target);
        }
    }

    fn show_review(self: &Rc<Self>, target: &Target) {
        let index = self.index.borrow();
        if index.version(&target.path) != Some(target.version) {
            self.end_review();
            return;
        }
        let state = Review {
            at: target.clone(),
            marked: index
                .files
                .iter()
                .any(|file| file.path == target.path && file.reviewed),
            progress: index.progress(),
            next: index.next_unread(Some(target)),
        };
        drop(index);
        if self.reader.current.borrow().as_ref() == Some(&state) {
            return;
        }
        self.reader.current.replace(Some(state.clone()));
        let row = &self.reader.row;
        if row.focus_child().is_some() {
            self.button.grab_focus();
        }
        self.reader.detach();
        let title = chrome_label(&format!("审查 · {}", target.path));
        title.set_accessible_role(gtk::AccessibleRole::Status);
        title.set_tooltip_text(Some(&target.path));
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        title.set_wrap(false);
        row.append(&title);
        let (done, total) = state.progress;
        let progress = gtk::Label::new(Some(&format!("已阅 {done}/{total}")));
        progress.add_css_class("codex-badge");
        progress.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        progress.set_tooltip_text(Some(&format!("全部已索引变更 · 已阅 {done}/{total}")));
        row.append(&progress);
        row.append(&self.review_note_button(target));
        if let Some(next) = state
            .next
            .as_ref()
            .filter(|n| !state.marked && n.path != target.path)
        {
            let advance = gtk::Button::with_label("已阅并下一项");
            advance.add_css_class("codex-chip");
            advance.set_focus_on_click(false);
            let hint = format!(
                "仅标记 {} 为已阅，并展开下一未阅文件 {}，不影响审批",
                target.path, next.path
            );
            advance.set_tooltip_text(Some(&hint));
            advance.update_property(&[gtk::accessible::Property::Label(&hint)]);
            let weak = Rc::downgrade(self);
            let at = target.clone();
            let next = next.clone();
            advance.connect_clicked(move |button| {
                let Some(files) = weak.upgrade() else { return };
                if !files.live_review_button(button)
                    || !files.index.borrow_mut().mark_and_advance(&at, &next)
                {
                    return;
                }
                files.clear();
                files.clear_actions();
                files.show_review(&next);
                files.find.locate_reference(next.version.0);
            });
            row.append(&advance);
        }
        let mark = gtk::Button::with_label(if state.marked {
            "撤销已阅"
        } else {
            "标为已阅"
        });
        mark.add_css_class("codex-chip");
        mark.set_focus_on_click(false);
        mark.set_tooltip_text(Some(&format!(
            "只更新 {} 的个人审查进度，不影响审批",
            target.path
        )));
        let weak = Rc::downgrade(self);
        let expected = target.clone();
        mark.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.live_review_button(button) {
                return;
            }
            let mut index = files.index.borrow_mut();
            if index.version(&expected.path) != Some(expected.version) {
                return;
            }
            if let Some(file) = index.files.iter_mut().find(|f| f.path == expected.path) {
                file.reviewed = !file.reviewed;
            }
            drop(index);
            files.clear();
            files.clear_actions();
            files.reconcile_review();
        });
        row.append(&mark);
        row.append(&self.next_button(state.next, false));
        let exit = gtk::Button::with_label("退出");
        exit.set_tooltip_text(Some("收起文件审查栏，保留已阅标记"));
        exit.set_focus_on_click(false);
        exit.add_css_class("codex-chip");
        let weak = Rc::downgrade(self);
        exit.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if files.live_review_button(button) {
                files.end_review();
            }
        });
        row.append(&exit);
        row.set_visible(true);
    }
}

#[cfg(test)]
pub(super) fn check_review(menu: &Rc<FileMenu>, apply: impl Fn(&[super::Entry])) {
    let mut change = super::Entry {
        id: 10,
        kind: "activity".into(),
        item_type: "fileChange".into(),
        status: "completed".into(),
        text: "变更".into(),
        details: "+ old".into(),
        paths: vec!["src/a.rs:7".into(), "src/b.rs:3".into()],
    };
    apply(std::slice::from_ref(&change));
    let label = || {
        menu.review_row()
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap()
            .text()
    };
    let start = || {
        menu.reader
            .launch
            .first_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked()
    };
    let exit = || {
        menu.review_row()
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let next = || exit().prev_sibling().and_downcast::<gtk::Button>().unwrap();
    let mark = || next().prev_sibling().and_downcast::<gtk::Button>().unwrap();
    let advance = || mark().prev_sibling().and_downcast::<gtk::Button>().unwrap();
    menu.filter.set_text("a.rs");
    let check = menu
        .list
        .first_child()
        .unwrap()
        .first_child()
        .unwrap()
        .first_child()
        .unwrap()
        .first_child()
        .and_downcast::<gtk::CheckButton>()
        .unwrap();
    check.set_active(true);
    let selection = menu.selection.borrow().draft(false);
    start();
    assert!(label().contains("src/b.rs"));
    assert_eq!(menu.index.borrow().progress(), (0, 2));
    let previous = mark();
    next().emit_clicked();
    assert!(label().contains("src/a.rs"));
    previous.emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (0, 2));
    mark().emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (1, 2));
    next().emit_clicked();
    assert!(label().contains("src/b.rs"));
    mark().emit_clicked();
    assert!(!next().is_sensitive());
    mark().emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (1, 2));
    assert_eq!(menu.selection.borrow().draft(false), selection);
    assert_eq!(menu.filter.text(), "a.rs");
    assert_eq!(menu.scope.selected(), super::PENDING);
    let stale = mark();
    exit().emit_clicked();
    stale.emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (1, 2));
    assert!(!menu.review_row().is_visible());
    menu.button.popup();
    start();
    let stale = mark();
    let stale_advance = advance();
    change.details.push_str("\n+ revised");
    apply(std::slice::from_ref(&change));
    assert!(!menu.review_row().is_visible());
    stale.emit_clicked();
    stale_advance.emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (0, 2));
    menu.button.popup();
    start();
    let stale = mark();
    menu.button.popup();
    let old = menu.rendered.borrow()[0]
        .controls
        .iter()
        .find(|(key, _)| *key == "change")
        .unwrap()
        .1
        .clone()
        .downcast::<gtk::Button>()
        .unwrap();
    old.emit_clicked();
    assert!(!menu.review_row().is_visible());
    stale.emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (0, 2));

    menu.button.popup();
    start();
    let first = advance();
    assert_eq!(first.label().as_deref(), Some("已阅并下一项"));
    first.emit_clicked();
    assert!(label().contains("src/a.rs"));
    first.emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (1, 2));
    assert_eq!(advance().label().as_deref(), Some("批注"));
    mark().emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (2, 2));
    assert!(!next().is_sensitive() && label().contains("src/a.rs"));
    assert_eq!(menu.selection.borrow().draft(false), selection);
    assert_eq!(menu.filter.text(), "a.rs");
    mark().emit_clicked();
    assert_eq!(menu.index.borrow().progress(), (1, 2));
}

// Run on the display fixture's GTK thread, independently of earlier notes.
#[cfg(test)]
pub(super) fn check_review_note(menu: &Rc<FileMenu>, apply: impl Fn(&[super::Entry])) {
    menu.reset();
    let mut change = super::Entry {
        id: 24,
        kind: "activity".into(),
        item_type: "fileChange".into(),
        status: "completed".into(),
        text: "变更".into(),
        details: "+ initial".into(),
        paths: vec!["src/a.rs:7".into(), "src/b.rs:3".into()],
    };
    apply(std::slice::from_ref(&change));
    menu.button.popup();
    menu.filter.set_text("a.rs");
    menu.scope.set_selected(super::CHANGES);
    let selection = {
        let mut index = menu.index.borrow_mut();
        let file = index
            .files
            .iter_mut()
            .find(|f| f.path == "src/a.rs")
            .unwrap();
        menu.selection.borrow_mut().add(file);
        menu.selection.borrow().draft(false)
    };
    let draft = menu.editor.buffer().text(
        &menu.editor.buffer().start_iter(),
        &menu.editor.buffer().end_iter(),
        true,
    );
    menu.reader
        .launch
        .first_child()
        .and_downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    let annotate = || menu.reader.note.upgrade().unwrap();
    let input = || menu.editing.borrow().as_ref().unwrap().input.buffer();
    let save = || {
        menu.editing
            .borrow()
            .as_ref()
            .unwrap()
            .buttons
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let next = || {
        menu.review_row()
            .last_child()
            .unwrap()
            .prev_sibling()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let cancel = || save().prev_sibling().and_downcast::<gtk::Button>().unwrap();
    let text =
        |buffer: &gtk::TextBuffer| buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let saved = || menu.notes.borrow().get("src/b.rs").unwrap().text.clone();
    let check_return = || {
        assert!(menu.reader.active() && !menu.button.is_active());
        assert!(menu.editing.borrow().is_none());
        super::wait_for_layout(menu.review_row(), || annotate().has_focus());
        assert!(annotate().has_focus());
        assert_eq!(menu.filter.text(), "a.rs");
        assert_eq!(menu.scope.selected(), super::CHANGES);
        assert_eq!(menu.selection.borrow().draft(false), selection);
        assert_eq!(text(&menu.editor.buffer()), draft);
        assert_eq!(menu.index.borrow().progress(), (0, 2));
    };

    annotate().emit_clicked();
    assert!(menu.button.is_active());
    assert_eq!(menu.editing.borrow().as_ref().unwrap().path, "src/b.rs");
    input().set_text("仅对 b 的批注\n第二行");
    save().emit_clicked();
    check_return();
    assert_eq!(saved(), "仅对 b 的批注\n第二行");
    annotate().emit_clicked();
    assert_eq!(text(&input()), saved());
    input().set_text("unsaved");
    cancel().emit_clicked();
    check_return();
    assert_eq!(saved(), "仅对 b 的批注\n第二行");

    let old_button = annotate();
    old_button.emit_clicked();
    let buffer = input();
    buffer.set_text("retained");
    menu.button.popdown();
    next().emit_clicked();
    assert!(!annotate().is_sensitive());
    old_button.emit_clicked();
    assert!(!menu.button.is_active());
    next().emit_clicked();
    annotate().emit_clicked();
    assert_eq!(input(), buffer);
    let old_save = save();
    change.details.push_str("\n+ revised");
    apply(std::slice::from_ref(&change));
    old_save.emit_clicked();
    assert!(!menu.reader.active());
    assert_eq!(saved(), "仅对 b 的批注\n第二行");
    assert_eq!(text(&input()), "retained");
    assert_eq!(save().label().as_deref(), Some("确认并保存"));
    assert!(menu
        .notes
        .borrow()
        .get("src/b.rs")
        .unwrap()
        .version
        .is_none());
    cancel().emit_clicked();
    menu.reset();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn advance_requires_both_live_versions_and_never_wraps_to_itself() {
        let mut index = Index::from_mentions(
            Path::new("/test"),
            [(9, "a.rs", true), (4, "b.rs", true)].into_iter(),
        );
        index.versions.extend([(9, [1; 32]), (4, [2; 32])]);
        let at = index.next_unread(None).unwrap();
        let next = index.next_unread(Some(&at)).unwrap();
        index.versions.insert(9, [3; 32]);
        assert!(!index.mark_and_advance(&at, &next));
        let current = index.next_unread(None).unwrap();
        index.versions.insert(4, [4; 32]);
        assert!(!index.mark_and_advance(&current, &next));
        assert_eq!(index.progress(), (0, 2));
        let live = index.next_unread(Some(&current)).unwrap();
        assert!(index.mark_and_advance(&current, &live));
        assert!(!index.mark_and_advance(&current, &live));
        assert!(!index.mark_and_advance(&live, &live));
        assert_eq!(index.progress(), (1, 2));
    }

    #[test]
    fn review_notes_follow_one_path_in_one_revision_of_a_multi_file_change() {
        let target = Target {
            path: "src/a.rs".into(),
            version: (7, [1; 32]),
        };
        assert!(target.matches_note("src/a.rs", Some(target.version)));
        assert!(!target.matches_note("src/b.rs", Some(target.version)));
        assert!(!target.matches_note("src/a.rs", Some((7, [2; 32]))));
        assert!(!target.matches_note("src/a.rs", Some((8, [1; 32]))));
        assert!(!target.matches_note("src/a.rs", None));
    }

    #[test]
    fn cycle_covers_hidden_paths_even_when_a_change_has_multiple_files() {
        let paths = (0..=super::super::PAGE)
            .map(|i| format!("file-{i}.rs"))
            .collect::<Vec<_>>();
        let mut index = Index::from_mentions(
            Path::new("/test"),
            [(9, "plain.rs", false), (5, "file-1.rs:21", false)]
                .into_iter()
                .chain(paths.iter().map(|p| (7, p.as_str(), true))),
        );
        index.versions.insert(7, [9; 32]);
        let first = index.next_unread(None).unwrap();
        assert_eq!(first.path, "file-1.rs");
        assert_eq!(first.version, (7, [9; 32]));
        let mut target = first.clone();
        for _ in 1..paths.len() {
            target = index.next_unread(Some(&target)).unwrap();
        }
        assert_eq!(target.path, *paths.last().unwrap());
        assert_eq!(index.next_unread(Some(&target)), Some(first));
        for file in &mut index.files {
            file.reviewed = file.path != target.path;
        }
        assert_eq!(index.next_unread(None), Some(target));
        index.versions.clear();
        assert!(index.next_unread(None).is_none());
    }
}
