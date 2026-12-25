//! A read-only view: a historical change must never inherit actions for
//! the latest version of the same path.
use super::{chrome_label, gtk, FileMenu, FileRow, Index, MAX_FILES, PAGE, TIMELINE};
use gtk::prelude::*;
use std::rc::Rc;

impl FileMenu {
    pub(in super::super) fn return_to_timeline(&self) -> bool {
        if !self.timeline_jump_active.get() {
            return false;
        }
        self.button.popup();
        true
    }

    pub(super) fn reset_return_label(&self) {
        if self.timeline_jump_active.replace(false) {
            self.button.set_label("会话文件");
            self.button
                .set_tooltip_text(Some("筛选已加载消息中的项目文件引用"));
        }
    }

    fn timeline_jump(self: &Rc<Self>, label: &str, hint: &str, id: u64) -> gtk::Button {
        let jump = gtk::Button::with_label(label);
        jump.add_css_class("codex-chip");
        jump.set_tooltip_text(Some(hint));
        jump.update_property(&[gtk::accessible::Property::Label(hint)]);
        let weak = Rc::downgrade(self);
        jump.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            // Refresh retires the whole rendered page. A delayed click
            // must not target a replacement after a filter or thread switch.
            if !files.browsing()
                || files.scope.selected() != TIMELINE
                || !button.is_ancestor(&files.list)
            {
                return;
            }
            files.button.popdown();
            files.end_review();
            files.find.locate_reference(id);
            files.timeline_jump_active.set(true);
            files.button.set_label("返回变更");
            files
                .button
                .set_tooltip_text(Some("返回按提问浏览的变更列表，保留筛选和页码（Esc）"));
        });
        jump
    }

    fn timeline_review(
        self: &Rc<Self>,
        group: &super::timeline::Group<'_>,
        matches_only: bool,
    ) -> gtk::Button {
        let (label, hint) = if matches_only {
            (
                format!("审查匹配 {}", group.matches),
                format!(
                    "只把第 {} 问匹配的 {} 个文件加入只读审查草稿，跨页汇总，不发送",
                    group.number, group.matches
                ),
            )
        } else {
            (
                format!("整组审查 {}", group.total),
                format!(
                    "把第 {} 问全部 {} 个文件加入只读审查草稿，包含其他页和筛选隐藏的路径，不发送",
                    group.number, group.total
                ),
            )
        };
        let button = gtk::Button::with_label(&label);
        button.add_css_class("codex-chip");
        button.set_tooltip_text(Some(&hint));
        button.update_property(&[gtk::accessible::Property::Label(&hint)]);
        self.editor
            .bind_property("editable", &button, "sensitive")
            .sync_create()
            .build();
        let weak = Rc::downgrade(self);
        let question = group.question_id;
        let filter = matches_only.then(|| self.timeline_filter.text());
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.browsing()
                || files.scope.selected() != TIMELINE
                || !button.is_ancestor(&files.list)
                || !button.is_sensitive()
                || !files.editor.is_sensitive()
                || filter
                    .as_ref()
                    .is_some_and(|q| *q != files.timeline_filter.text())
            {
                return;
            }
            let buffer = files.editor.buffer();
            let draft = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
            let addition = files
                .index
                .borrow()
                .timeline(&files.project, &files.find.rows.borrow())
                .review_draft(question, filter.as_deref(), super::REVIEW, &draft);
            match addition {
                Ok(body) => {
                    files.button.popdown();
                    super::append_draft_text(&files.editor, &files.overflow, &body, false);
                }
                Err(reason) => files.summary.set_text(reason),
            }
        });
        button
    }

    pub(super) fn retain_timeline(&self, incoming: &Index) -> bool {
        // Only a visible timeline has been collected on the incoming index.
        let Some(timeline) = incoming.timeline.get() else {
            return false;
        };
        let previous = self.index.borrow();
        // Compare all questions and paths, including those hidden by a filter
        // or another page. They still contribute to a whole-group review.
        if !self.browsing()
            || self.summary.text().is_empty()
            || previous.truncated != incoming.truncated
            || previous.timeline.get() != Some(timeline)
        {
            return false;
        }
        // A later structural refresh must anchor against the latest evidence.
        for row in self.rendered.borrow_mut().iter_mut() {
            let Some((_, (id, digest))) = &mut row.source else {
                return false;
            };
            let Some(version) = incoming.versions.get(id) else {
                return false;
            };
            *digest = *version;
        }
        true
    }

    pub(super) fn populate_timeline(self: &Rc<Self>) {
        self.clear_actions();
        self.reader.launch.set_visible(false);
        self.checklist.set_visible(false);
        self.note_bar.set_visible(false);
        while let Some(child) = self.note_bar.first_child() {
            self.note_bar.remove(&child);
        }
        let index = self.index.borrow();
        let query = self.timeline_filter.text();
        let result = index
            .timeline(&self.project, &self.find.rows.borrow())
            .page(&query, self.timeline_page.get(), PAGE);
        let count = result.locations;
        let mut status = if count == 0 {
            if query.trim().is_empty() {
                "已加载的提问中还没有可定位的文件变更记录".to_owned()
            } else {
                "没有匹配的提问或路径".to_owned()
            }
        } else {
            format!(
                "{} 个提问 · {count} 条变更位置 · 最近提问优先",
                result.questions
            )
        };
        if index.truncated {
            status.push_str(&format!(" · 限最近 {MAX_FILES} 个文件"));
        }
        self.summary.set_text(&status);

        let pages = result.pages;
        let page = result.index;
        self.timeline_page.set(page);
        for group in result.groups {
            let title = format!("第 {} 问 · {}", group.number, group.preview);
            // Keep the title independent of the action widths. In a narrow
            // popover, fallback glyphs can make the buttons wider than
            // the space left for even a short question.
            let header = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let caption = chrome_label(&title);
            caption.add_css_class("heading");
            caption.set_lines(2);
            caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
            caption.set_tooltip_text(Some(&title));
            heading.append(&caption);
            let total = if group.matches == group.total {
                format!("{} 个文件", group.total)
            } else {
                format!("匹配 {}/{} 个文件", group.matches, group.total)
            };
            let badge = gtk::Label::new(Some(&total));
            badge.add_css_class("codex-badge");
            heading.append(&badge);
            header.append(&heading);
            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            controls.set_halign(gtk::Align::End);
            controls.append(&self.timeline_review(&group, false));
            if group.matches < group.total {
                controls.append(&self.timeline_review(&group, true));
            }
            controls.append(&self.timeline_jump(
                "看提问",
                &format!("定位到{title}"),
                group.question_id,
            ));
            header.append(&controls);
            header.set_margin_top(5);
            self.list.append(&header);

            for (path, id) in group.files {
                let Some(&digest) = index.versions.get(&id) else {
                    continue;
                };
                let mut row = FileRow::new(path);
                row.source = Some((group.question_id, (id, digest)));
                let name = chrome_label(path);
                name.set_margin_start(12);
                name.set_wrap(false);
                name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                name.set_tooltip_text(Some(path));
                row.root.append(&name);
                let hint = format!(
                    "展开第 {} 问中此文件的最后一条变更记录 · {path}",
                    group.number
                );
                let jump = self.timeline_jump("看变更", &hint, id);
                row.track("timeline", &jump);
                row.root.append(&jump);
                self.list.append(&row.root);
                self.rendered.borrow_mut().push(row);
            }
        }
        if pages > 1 {
            let position = chrome_label(&format!("第 {} / {pages} 页", page + 1));
            self.actions.append(&position);
            for (label, destination) in [
                ("上一页", page.checked_sub(1)),
                ("下一页", (page + 1 < pages).then_some(page + 1)),
            ] {
                let button = gtk::Button::with_label(label);
                button.add_css_class("codex-chip");
                button.set_sensitive(destination.is_some());
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |button| {
                    let (Some(files), Some(page)) = (weak.upgrade(), destination) else {
                        return;
                    };
                    if !files.browsing() || !button.is_ancestor(&files.actions) {
                        return;
                    }
                    files.timeline_filter.grab_focus();
                    files.timeline_page.set(page);
                    files.scroll.vadjustment().set_value(0.0);
                    files.populate();
                });
                self.actions.append(&button);
            }
        }
    }
}

// Keep this exercise on the existing display fixture's GTK thread.
#[cfg(test)]
pub(super) fn check_timeline(
    menu: &Rc<FileMenu>,
    apply: impl Fn(&[super::Entry]),
    expanded: &std::cell::RefCell<std::collections::HashSet<u64>>,
) {
    use super::{Entry, HashSet};
    menu.reset();
    expanded.borrow_mut().clear();
    let ask = |id, text: &str| Entry {
        id,
        kind: "user".into(),
        item_type: "userMessage".into(),
        status: String::new(),
        text: text.into(),
        details: String::new(),
        paths: vec![],
    };
    let change = |id| Entry {
        id,
        kind: "activity".into(),
        item_type: "fileChange".into(),
        status: "completed".into(),
        text: "变更".into(),
        details: "+ old".into(),
        paths: vec!["src/a.rs:9".into(), "../outside.rs".into()],
    };
    let mut entries = vec![
        ask(87, "First pass"),
        change(88),
        change(89),
        ask(3, "最新版本"),
        change(4),
        ask(0, "尚未确认"),
    ];
    apply(&entries);
    menu.button.popup();
    let picked = {
        let mut index = menu.index.borrow_mut();
        let file = &mut index.files[0];
        file.reviewed = true;
        menu.selection.borrow_mut().add(file);
        menu.selection.borrow().draft(false)
    };
    menu.filter.set_text("not-a-path");
    menu.scope.set_selected(TIMELINE);
    let jump = |i: usize| {
        menu.rendered.borrow()[i].controls[0]
            .1
            .clone()
            .downcast::<gtk::Button>()
            .unwrap()
    };
    assert!(menu.timeline_filter.is_visible());
    assert_eq!(menu.rendered.borrow().len(), 2);
    assert!(!menu.reader.launch.is_visible() && !menu.note_bar.is_visible());
    assert_eq!(menu.rendered.borrow()[0].source.unwrap().0, 3);
    super::wait_for_layout(&menu.scroll, || jump(0).width() > 0);
    let header = || menu.list.first_child().unwrap();
    let controls = || header().last_child().unwrap();
    let review = || {
        controls()
            .first_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let question = || {
        controls()
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let retired = review();
    let buffer = menu.editor.buffer();
    let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let original = text();
    let heading = header().first_child().unwrap();
    let caption = heading.first_child().and_downcast::<gtk::Label>().unwrap();
    assert_eq!(caption.text(), "第 2 问 · 最新版本");
    assert!(caption.width() > 0 && !caption.layout().is_ellipsized());
    let badge = heading.last_child().and_downcast::<gtk::Label>().unwrap();
    assert_eq!(badge.text(), "1 个文件");
    assert!(badge.width() > 0 && !badge.layout().is_ellipsized());
    assert!(controls().width() <= menu.scroll.width());
    assert!(retired.width() > 0 && question().width() > 0);
    question().emit_clicked();
    assert!(!menu.button.is_active() && expanded.borrow().is_empty());
    menu.button.popup();
    let stale = jump(0);
    let stale_question = question();
    menu.timeline_filter.set_text("FIRST");
    retired.emit_clicked();
    stale_question.emit_clicked();
    assert_eq!(text(), original);
    stale.emit_clicked();
    assert!(menu.button.is_active() && expanded.borrow().is_empty());
    assert_eq!(menu.rendered.borrow().len(), 1);
    assert_eq!(menu.rendered.borrow()[0].controls.len(), 1);
    let stale = jump(0);
    entries[0].text = "Old change".into();
    apply(&entries);
    assert!(menu.rendered.borrow().is_empty());
    stale.emit_clicked();
    assert!(menu.button.is_active() && expanded.borrow().is_empty());
    menu.timeline_filter.set_text("A.RS");
    jump(1).emit_clicked();
    assert_eq!(*expanded.borrow(), HashSet::from([89]));
    assert!(!menu.button.is_active() && !menu.review_row().is_visible());
    assert_eq!(menu.button.label().as_deref(), Some("返回变更"));
    assert!(menu.return_to_timeline());
    assert!(!menu.return_to_timeline());
    assert_eq!(menu.timeline_filter.text(), "A.RS");
    assert_eq!(menu.filter.text(), "not-a-path");
    assert_eq!(menu.selection.borrow().draft(false), picked);
    assert_eq!(menu.index.borrow().progress(), (1, 1));
    let stale = jump(0);
    let many: Vec<_> = (0..=PAGE as u64)
        .flat_map(|i| [ask(100 + i * 2, "new"), change(101 + i * 2)])
        .collect();
    apply(&many);
    stale.emit_clicked();
    assert!(menu.button.is_active());
    assert_eq!(menu.rendered.borrow().len(), PAGE);
    let next = menu
        .actions
        .last_child()
        .and_downcast::<gtk::Button>()
        .unwrap();
    next.emit_clicked();
    assert_eq!(menu.rendered.borrow().len(), 1);
    jump(0).emit_clicked();
    menu.button.popup();
    assert_eq!(menu.timeline_page.get(), 1);
    assert_eq!(*expanded.borrow(), HashSet::from([89, 101]));
    let old_page = jump(0);
    assert_eq!(menu.rendered.borrow()[0].source.unwrap().0, 100);
    menu.timeline_filter.set_text("new");
    old_page.emit_clicked();
    assert!(menu.button.is_active());
    assert_eq!(menu.timeline_page.get(), 0);
    assert_eq!(menu.rendered.borrow().len(), PAGE);
    // Filter to one matching path but compose the complete original group.
    let mut group = change(65);
    group.paths.push("src/b.rs".into());
    let mut turn = [ask(64, "private prompt"), group];
    apply(&turn);
    menu.timeline_filter.set_text("b.rs");
    assert_eq!(menu.rendered.borrow().len(), 1);
    assert_eq!(review().label().as_deref(), Some("整组审查 2"));
    super::wait_for_layout(&menu.scroll, || review().width() > 0);
    let held = review();
    let held_question = question();
    let location = jump(0);
    assert!(held.grab_focus());
    menu.index.borrow_mut().files[0].reviewed = true;
    for n in 1..=4 {
        turn[1].details = format!("+ output {n}");
        apply(&turn);
        assert_eq!(held, review());
        assert!(held.has_focus());
        assert_eq!(question(), held_question);
        assert_eq!(location, jump(0));
        let index = menu.index.borrow();
        assert_eq!(index.progress(), (0, 2));
        assert_eq!(
            menu.rendered.borrow()[0].source,
            Some((64, (65, index.versions[&65])))
        );
    }
    menu.editor.set_editable(false);
    held.emit_clicked();
    assert_eq!(text(), original);
    menu.editor.set_editable(true);
    held.emit_clicked();
    let draft = text();
    assert!(draft.starts_with(original.as_str()) && draft.contains("第 1 问 · 2 个变更文件"));
    assert!(draft.contains("`src/a.rs`") && draft.contains("`src/b.rs`"));
    assert!(!draft.contains("private prompt") && !draft.contains("+ old"));
    assert!(!menu.button.is_active());
    menu.button.popup();
    review().emit_clicked();
    assert_eq!(text(), draft);
    assert!(menu.summary.text().contains("已有"));
    buffer.undo();
    assert_eq!(text(), original);
    let matching = || {
        review()
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let retired_match = matching();
    assert_eq!(retired_match.label().as_deref(), Some("审查匹配 1"));
    menu.timeline_filter.set_text("#1 a.rs");
    retired_match.emit_clicked();
    assert_eq!(text(), original);
    matching().emit_clicked();
    let subset = text();
    assert!(subset.contains("第 1 问 · 1 个变更文件") && subset.contains("`src/a.rs`"));
    assert!(!subset.contains("src/b.rs"));
    buffer.undo();
    assert_eq!(text(), original);
    menu.button.popup();
    menu.timeline_filter.set_text("b.rs");
    // A hidden path changes the draft even if the filtered row and count
    // stay identical. A new change ID also retires both old controls.
    for replace_id in [false, true] {
        let old_group = review();
        let old_question = question();
        let old_location = jump(0);
        if replace_id {
            turn[1].id = 66;
        } else {
            turn[1].paths[0] = "src/other.rs".into();
        }
        apply(&turn);
        assert_ne!(review(), old_group);
        assert_ne!(question(), old_question);
        assert_ne!(jump(0), old_location);
        old_group.emit_clicked();
        old_question.emit_clicked();
        old_location.emit_clicked();
        assert_eq!(text(), original);
        assert!(menu.button.is_active());
        assert!(!expanded.borrow().contains(&65));
    }
    let old_thread = jump(0);
    let old_review = review();
    menu.reset();
    menu.button.popup();
    menu.scope.set_selected(TIMELINE);
    old_thread.emit_clicked();
    old_review.emit_clicked();
    assert_eq!(text(), original);
    assert!(!menu.return_to_timeline());
    assert!(menu.timeline_filter.text().is_empty());
    assert!(menu.button.is_active());
    assert_eq!(*expanded.borrow(), HashSet::from([89, 101]));
    menu.reset();
}
