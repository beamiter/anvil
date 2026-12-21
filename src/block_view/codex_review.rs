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

impl Index {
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
}

impl Reader {
    pub(super) fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.set_visible(false);
        let launch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        Self {
            launch,
            row,
            current: RefCell::default(),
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

    pub(super) fn end_review(&self) {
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
        row.append(&progress);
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
    change.details.push_str("\n+ revised");
    apply(std::slice::from_ref(&change));
    assert!(!menu.review_row().is_visible());
    stale.emit_clicked();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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
