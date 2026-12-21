//! An in-memory view of loaded conversation references. Resolving a reference
//! here is lexical only. Only an explicit preview may ask to read a file.
use super::{
    append_draft_text, chrome_label, find::MessageFind, gtk, NativePreview, RenderedEntry,
};
use crate::local_reference;
use gtk::prelude::*;
use jterm_core::codex_ide::Entry;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

const MAX_FILES: usize = 256;
const PAGE: usize = 48;

// Cache one fixed-size version per rendered change, shared by all its
// paths. A manual review only covers the evidence visible at that time.
pub(super) struct Change {
    pub(super) status: String,
    digest: [u8; 32],
}

impl Change {
    pub(super) fn from_entry(entry: &Entry) -> Option<Self> {
        if entry.id == 0 || entry.item_type != "fileChange" || entry.paths.is_empty() {
            return None;
        }
        let mut sum = gtk::glib::Checksum::new(gtk::glib::ChecksumType::Sha256)
            .expect("GLib supports SHA-256");
        for part in [&entry.status, &entry.text, &entry.details]
            .into_iter()
            .chain(&entry.paths)
        {
            sum.update(&part.len().to_le_bytes());
            sum.update(part.as_bytes());
        }
        Some(Self {
            status: entry.status.clone(),
            digest: sum.digest().try_into().expect("SHA-256 digest length"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mention {
    message: u64,
    location: String,
}

#[derive(Debug, PartialEq, Eq)]
struct File {
    path: String,
    mentions: Vec<Mention>,
    // None follows the newest reference. Explicit choices survive new rows.
    selected: Option<u64>,
    newest_change: Option<u64>,
    reviewed: bool,
}

impl File {
    fn cursor(&self) -> usize {
        self.selected
            .and_then(|id| self.mentions.iter().position(|m| m.message == id))
            .unwrap_or(self.mentions.len() - 1)
    }

    fn current(&self) -> &Mention {
        &self.mentions[self.cursor()]
    }

    fn step(&mut self, delta: isize) {
        if let Some(mention) = self
            .cursor()
            .checked_add_signed(delta)
            .and_then(|index| self.mentions.get(index))
        {
            self.selected = Some(mention.message);
        }
    }
}

pub(super) fn relative(project: &Path, raw: &str) -> Option<(String, String)> {
    if !project.is_absolute()
        || project.parent().is_none()
        || raw.len() > 2048
        || raw.contains(['$', '<', '>', '|', '?', '#'])
    {
        return None;
    }
    let parsed = local_reference::parse_candidate(raw)?;
    let name = parsed
        .source_location
        .as_ref()
        .map_or(raw, |pos| pos.path.as_str());
    if name.contains(':') || name.ends_with('/') || name.ends_with("/.") {
        return None;
    }
    let path = Path::new(name);
    let path = if path.is_absolute() {
        path.strip_prefix(project).ok()?
    } else {
        path
    };
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) if part != ".git" => clean.push(part),
            _ => return None,
        }
    }
    let path = clean.to_str()?;
    if path.is_empty() || path.trim() != path || path.starts_with(['-', '~']) {
        return None;
    }
    let suffix = &raw[name.len()..];
    let resolved = project.join(path);
    let absolute = resolved.to_str()?;
    if absolute.contains('$')
        || resolved
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        || absolute.chars().any(|c| {
            c.is_control() || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
        })
        || absolute.len() + suffix.len() > local_reference::MAX_REFERENCE_BYTES
    {
        return None;
    }
    Some((path.to_owned(), suffix.to_owned()))
}

#[derive(Default, PartialEq, Eq)]
struct Index {
    files: Vec<File>,
    truncated: bool,
    last_turn_changes: HashSet<u64>,
    versions: HashMap<u64, [u8; 32]>,
}

impl Index {
    fn collect(project: &Path, rows: &[RenderedEntry]) -> Self {
        // The core can expose more source paths than fit in the inline chips.
        // Consume both without rescanning Markdown on each revision.
        let mentions = rows.iter().rev().filter(|row| row.id != 0).flat_map(|row| {
            row.paths
                .iter()
                .rev()
                .filter(|p| !row.source_paths.contains(p))
                .map(|p| (row.id, p.as_str(), false))
                .chain(
                    row.source_paths
                        .iter()
                        .rev()
                        .map(|p| (row.id, p.as_str(), row.item_type == "fileChange")),
                )
        });
        let mut index = Self::from_mentions(project, mentions);
        index.versions.extend(
            rows.iter()
                .filter_map(|row| row.change.as_ref().map(|change| (row.id, change.digest))),
        );
        // IDs can run backwards across pages. A pending prompt (id 0)
        // must not start a new turn or hide the previous review targets.
        if let Some(start) = rows
            .iter()
            .rposition(|row| row.kind == "user" && row.id != 0)
        {
            index.last_turn_changes.extend(
                rows[start + 1..]
                    .iter()
                    .filter(|row| row.item_type == "fileChange" && row.id != 0)
                    .map(|row| row.id),
            );
        }
        index
    }

    fn from_mentions<'a>(
        project: &Path,
        mentions: impl Iterator<Item = (u64, &'a str, bool)>,
    ) -> Self {
        let mut positions = HashMap::<String, usize>::new();
        let mut index = Self::default();
        let mut seen = HashMap::new();
        for (message, raw, change) in mentions {
            if message == 0 {
                continue;
            }
            let Some((path, location)) = relative(project, raw) else {
                continue;
            };
            let i = if let Some(&i) = positions.get(&path) {
                i
            } else {
                if index.files.len() == MAX_FILES {
                    index.truncated = true;
                    continue;
                }
                let i = index.files.len();
                positions.insert(path.clone(), i);
                index.files.push(File {
                    path,
                    mentions: Vec::new(),
                    selected: None,
                    newest_change: None,
                    reviewed: false,
                });
                i
            };
            let file = &mut index.files[i];
            if change {
                file.newest_change.get_or_insert(message);
            }
            // An inline link and a tool path in the same message are one
            // stop. Only that message may supply its missing line/column.
            let at = *seen.entry((i, message)).or_insert_with(|| {
                file.mentions.push(Mention {
                    message,
                    location: String::new(),
                });
                file.mentions.len() - 1
            });
            if file.mentions[at].location.is_empty() {
                file.mentions[at].location = location;
            }
        }
        // Files are ranked newest first, but each file's stops follow
        // transcript order. History prepends can have higher message IDs.
        for file in &mut index.files {
            file.mentions.reverse();
        }
        index
    }

    fn restore_choices(&mut self, previous: &Self) {
        let choices: HashMap<_, _> = previous
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        for file in &mut self.files {
            let Some(old) = choices.get(file.path.as_str()) else {
                continue;
            };
            file.selected = old
                .selected
                .filter(|id| file.mentions.iter().any(|m| m.message == *id));
            file.reviewed = old.reviewed
                && file.newest_change.is_some_and(|id| {
                    old.newest_change == Some(id)
                        && self
                            .versions
                            .get(&id)
                            .is_some_and(|v| previous.versions.get(&id) == Some(v))
                });
        }
    }

    fn progress(&self) -> (usize, usize) {
        let changes = self.files.iter().filter(|f| f.newest_change.is_some());
        (
            changes.clone().filter(|f| f.reviewed).count(),
            changes.count(),
        )
    }
}

const MAX_SELECTED: usize = 32;
const REVIEW: &str = "请只读审查以下位置涉及的改动，重点检查正确性、回归风险和缺失的测试。按严重程度列出有依据的问题，注明文件、行号和触发条件。若未发现问题，请说明剩余风险。不要修改文件。";

// Store the exact source, not a cursor or a row index. A new mention must
// never redirect an already checked reference, even while the menu is closed.
#[derive(Default)]
struct Selection(Vec<(String, Mention)>);

impl Selection {
    fn position(&self, path: &str) -> Option<usize> {
        self.0.iter().position(|(p, _)| p == path)
    }

    fn add(&mut self, file: &mut File) {
        if self.0.len() < MAX_SELECTED && self.position(&file.path).is_none() {
            file.selected = Some(file.current().message);
            self.0.push((file.path.clone(), file.current().clone()));
        }
    }

    fn reconcile(&mut self, index: &Index) {
        self.0.retain(|(path, source)| {
            index
                .files
                .iter()
                .any(|f| &f.path == path && f.current() == source)
        });
    }

    fn draft(&self, review: bool) -> String {
        let mut text = String::new();
        if review && !self.0.is_empty() {
            text.push_str(REVIEW);
            text.push('\n');
        }
        for (path, source) in &self.0 {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("- ");
            text.push_str(path);
            text.push_str(&source.location);
        }
        text
    }
}

const CHANGES: u32 = 1;
const LAST_TURN: u32 = 2;
const PICKED: u32 = 3;
const PENDING: u32 = 4;

pub(super) struct FileMenu {
    project: PathBuf,
    find: Rc<MessageFind>,
    preview: NativePreview,
    editor: gtk::TextView,
    overflow: gtk::Label,
    button: gtk::MenuButton,
    filter: gtk::SearchEntry,
    summary: gtk::Label,
    progress: gtk::Label,
    list: gtk::Box,
    scope: gtk::DropDown,
    actions: gtk::Box,
    selection: RefCell<Selection>,
    index: RefCell<Index>,
}

impl FileMenu {
    pub(super) fn install(
        header: &gtk::Box,
        find: &Rc<MessageFind>,
        editor: &gtk::TextView,
        overflow: &gtk::Label,
        preview: &NativePreview,
        project: &Path,
    ) -> Rc<Self> {
        let button = gtk::MenuButton::builder()
            .label("会话文件")
            .tooltip_text("筛选已加载消息中的项目文件引用")
            .build();
        let popup = gtk::Popover::new();
        popup.add_css_class("codex-directory");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_width_request(400);
        let filter = gtk::SearchEntry::new();
        filter.set_placeholder_text(Some("按项目相对路径筛选…"));
        filter.update_property(&[gtk::accessible::Property::Label("筛选会话文件")]);
        let search = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        filter.set_hexpand(true);
        let scope =
            gtk::DropDown::from_strings(&["全部", "变更记录", "本轮变更", "已选位置", "待审查"]);
        scope.update_property(&[gtk::accessible::Property::Label("会话文件范围")]);
        search.append(&filter);
        search.append(&scope);
        body.append(&search);
        let summary = chrome_label("");
        summary.set_accessible_role(gtk::AccessibleRole::Status);
        let status = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let progress = gtk::Label::new(None);
        progress.set_accessible_role(gtk::AccessibleRole::Status);
        progress.set_tooltip_text(Some("全部已收录的变更文件。已阅仅作个人记录，不影响审批。"));
        progress.add_css_class("codex-badge");
        status.append(&summary);
        status.append(&progress);
        body.append(&status);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(300)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        body.append(&scroll);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        body.append(&actions);
        popup.set_child(Some(&body));
        button.set_popover(Some(&popup));
        super::restore_input_after_popup(&button, &popup);
        header.append(&button);
        let files = Rc::new(Self {
            project: project.to_owned(),
            find: find.clone(),
            preview: preview.clone(),
            editor: editor.clone(),
            overflow: overflow.clone(),
            button,
            filter,
            summary,
            progress,
            list,
            scope,
            actions,
            selection: RefCell::default(),
            index: RefCell::default(),
        });
        let weak = Rc::downgrade(&files);
        popup.connect_show(move |_| {
            let Some(files) = weak.upgrade() else { return };
            files.update(true);
            if files.scope.selected() == PICKED {
                files.scope.grab_focus();
            } else {
                files.filter.grab_focus();
            }
        });
        let close = files.button.downgrade();
        files.filter.connect_stop_search(move |_| {
            if let Some(button) = close.upgrade() {
                button.popdown();
            }
        });
        let weak = Rc::downgrade(&files);
        files
            .filter
            .connect_notify_local(Some("text"), move |_, _| {
                if let Some(files) = weak.upgrade().filter(|m| m.button.is_active()) {
                    files.populate();
                }
            });
        let weak = Rc::downgrade(&files);
        files.scope.connect_selected_notify(move |scope| {
            if let Some(files) = weak.upgrade() {
                files.filter.set_sensitive(scope.selected() != PICKED);
                if files.button.is_active() {
                    files.populate();
                }
            }
        });
        files
    }

    pub(super) fn reset(&self) {
        self.button.popdown();
        self.index.take();
        self.selection.take();
        self.scope.set_selected(0);
        self.clear_actions();
        self.filter.set_text("");
        self.clear();
    }

    pub(super) fn refresh(self: &Rc<Self>) {
        // Do not resurrect a reviewed version that was evicted or
        // temporarily superseded while the menu was closed.
        let active = self.button.is_active();
        if active || self.index.borrow().files.iter().any(|f| f.reviewed) {
            self.update(active);
        }
    }

    fn update(self: &Rc<Self>, visible: bool) {
        let mut index = Index::collect(&self.project, &self.find.rows.borrow());
        index.restore_choices(&self.index.borrow());
        if *self.index.borrow() != index || self.summary.text().is_empty() {
            self.selection.borrow_mut().reconcile(&index);
            *self.index.borrow_mut() = index;
            if visible {
                self.populate();
            } else {
                self.clear();
                self.clear_actions();
            }
        }
    }

    fn clear(&self) {
        self.summary.set_text("");
        self.progress.set_visible(false);
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
    }

    fn picker(self: &Rc<Self>, i: usize, file: &File, name: &gtk::Label) -> gtk::Box {
        let picker = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let previous = gtk::Button::with_label("上一处");
        let next = gtk::Button::with_label("下一处");
        let position = gtk::Label::new(None);
        position.set_accessible_role(gtk::AccessibleRole::Status);
        picker.append(&previous);
        picker.append(&position);
        picker.append(&next);

        // Change only this row, keeping the popover, filter and scroll intact.
        let name = name.clone();
        let back = previous.downgrade();
        let forward = next.downgrade();
        let show = Rc::new(move |file: &File| {
            let (Some(back), Some(forward)) = (back.upgrade(), forward.upgrade()) else {
                return;
            };
            let cursor = file.cursor();
            let total = file.mentions.len();
            let reference = format!("{}{}", file.path, file.mentions[cursor].location);
            name.set_text(&reference);
            name.set_tooltip_text(Some(&reference));
            position.set_text(&format!("{} / {total}", cursor + 1));
            back.set_sensitive(cursor > 0);
            forward.set_sensitive(cursor + 1 < total);
        });
        show(file);
        for (button, delta, hint) in [
            (previous, -1, "选择上一条提及此文件的消息"),
            (next, 1, "选择下一条提及此文件的消息"),
        ] {
            button.add_css_class("codex-chip");
            button.set_focus_on_click(false);
            button.set_tooltip_text(Some(hint));
            button.update_property(&[gtk::accessible::Property::Label(&format!(
                "{hint} · {}",
                file.path
            ))]);
            let weak = Rc::downgrade(self);
            let show = show.clone();
            button.connect_clicked(move |button| {
                let Some(files) = weak.upgrade() else { return };
                if !files.button.is_active() || !button.is_ancestor(&files.list) {
                    return;
                }
                if !button.is_sensitive() {
                    return;
                }
                let mut index = files.index.borrow_mut();
                if let Some(file) = index.files.get_mut(i) {
                    file.step(delta);
                    show(file);
                }
                drop(index);
                files.update_actions();
            });
        }
        picker
    }

    fn matches(&self, index: &Index) -> Vec<usize> {
        let query = self.filter.text().trim().to_lowercase();
        let scope = self.scope.selected();
        let selection = self.selection.borrow();
        // Inspect the whole batch even if a path filter hid earlier choices.
        let mut matches = Vec::new();
        for (i, file) in index.files.iter().enumerate() {
            let in_scope = match scope {
                CHANGES => file.newest_change.is_some(),
                PENDING => file.newest_change.is_some() && !file.reviewed,
                LAST_TURN => file
                    .newest_change
                    .is_some_and(|id| index.last_turn_changes.contains(&id)),
                PICKED => selection.position(&file.path).is_some(),
                _ => true,
            };
            if in_scope
                && (scope == PICKED
                    || query.is_empty()
                    || file.path.to_lowercase().contains(&query))
            {
                matches.push(i);
            }
        }
        if scope == PICKED {
            matches.sort_by_key(|&i| selection.position(&index.files[i].path));
        }
        matches
    }

    fn clear_actions(&self) {
        while let Some(child) = self.actions.first_child() {
            self.actions.remove(&child);
        }
    }

    // Retire delayed keyboard activations along with the selection or
    // visible results that the user saw when pressing the button.
    fn update_actions(self: &Rc<Self>) {
        self.clear_actions();
        let selection = self.selection.borrow();
        let count = selection.0.len();
        let status = chrome_label(&format!("已选 {count}/{MAX_SELECTED}"));
        status.set_accessible_role(gtk::AccessibleRole::Status);
        status.set_wrap(false);
        status.set_width_chars(8);
        self.actions.append(&status);
        let index = self.index.borrow();
        let available = self
            .matches(&index)
            .into_iter()
            .take(PAGE)
            .filter(|&i| selection.position(&index.files[i].path).is_none())
            .take(MAX_SELECTED - count)
            .count();
        for (label, tip) in [
            (
                "选本页",
                format!("按显示顺序再选 {available} 个，最多 {MAX_SELECTED} 个"),
            ),
            ("清空", "取消全部选择，保留草稿".into()),
            (
                "插入所选",
                "把所有已选位置按选择顺序追加到草稿，包含筛选外的文件".into(),
            ),
            (
                "审查草稿",
                format!("{REVIEW}（追加全部已选位置，不自动发送或更改权限）"),
            ),
        ] {
            let button = gtk::Button::with_label(label);
            button.add_css_class("codex-chip");
            button.set_tooltip_text(Some(&tip));
            match label {
                "选本页" => button.set_sensitive(available > 0),
                "清空" => button.set_sensitive(count > 0),
                _ if count == 0 => button.set_sensitive(false),
                _ => {
                    self.editor
                        .bind_property("editable", &button, "sensitive")
                        .sync_create()
                        .build();
                }
            }
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |button| {
                let Some(files) = weak.upgrade() else { return };
                if !files.button.is_active()
                    || !button.is_ancestor(&files.actions)
                    || !button.is_sensitive()
                {
                    return;
                }
                match label {
                    "选本页" => {
                        let mut index = files.index.borrow_mut();
                        let visible = files.matches(&index);
                        let mut selection = files.selection.borrow_mut();
                        for i in visible.into_iter().take(PAGE) {
                            selection.add(&mut index.files[i]);
                        }
                    }
                    "清空" => {
                        files.selection.take();
                    }
                    _ => {
                        let text = files.selection.borrow().draft(label == "审查草稿");
                        files.button.popdown();
                        if append_draft_text(&files.editor, &files.overflow, &text, false) {
                            files.selection.take();
                            files.clear();
                            files.clear_actions();
                            if files.scope.selected() == PICKED {
                                files.scope.set_selected(0);
                            }
                        }
                        return;
                    }
                }
                files.populate();
            });
            self.actions.append(&button);
        }
    }

    fn update_progress(&self) {
        let (reviewed, total) = self.index.borrow().progress();
        self.progress.set_text(&format!("已阅 {reviewed}/{total}"));
        self.progress.set_visible(total != 0);
    }

    fn review_controls(self: &Rc<Self>, i: usize, file: &File, change: u64) -> gtk::Box {
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let jump = gtk::Button::with_label("看变更");
        jump.add_css_class("codex-chip");
        jump.set_tooltip_text(Some("展开最近一次变更记录，不切换已选位置或标为已阅"));
        jump.update_property(&[gtk::accessible::Property::Label(&format!(
            "查看最近一次变更 · {}",
            file.path
        ))]);
        let weak = Rc::downgrade(self);
        jump.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.button.is_active() || !button.is_ancestor(&files.list) {
                return;
            }
            files.button.popdown();
            files.find.locate_reference(change);
        });
        controls.append(&jump);

        let mark = gtk::ToggleButton::new();
        mark.add_css_class("codex-chip");
        mark.set_label(if file.reviewed { "已阅" } else { "未阅" });
        mark.set_active(file.reviewed);
        mark.set_tooltip_text(Some("切换此文件的已阅状态，仅本会话可见，不会批准操作"));
        mark.update_property(&[gtk::accessible::Property::Label(&format!(
            "标为已阅 · {}",
            file.path
        ))]);
        let weak = Rc::downgrade(self);
        mark.connect_toggled(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.button.is_active() || !button.is_ancestor(&files.list) {
                return;
            }
            let reviewed = button.is_active();
            files.index.borrow_mut().files[i].reviewed = reviewed;
            if files.scope.selected() == PENDING {
                let focused = button.has_focus();
                files.populate();
                if focused {
                    files.scope.grab_focus();
                }
            } else {
                button.set_label(if reviewed { "已阅" } else { "未阅" });
                files.update_progress();
            }
        });
        controls.append(&mark);
        controls
    }

    fn populate(self: &Rc<Self>) {
        self.clear();
        let index = self.index.borrow();
        let matches = self.matches(&index);
        let count = matches.len();
        for i in matches.into_iter().take(PAGE) {
            let file = &index.files[i];
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let check = gtk::CheckButton::new();
            check.set_active(self.selection.borrow().position(&file.path).is_some());
            check.set_tooltip_text(Some("选中后锁定当前引用，取消勾选可换到其他位置"));
            check.update_property(&[gtk::accessible::Property::Label(&format!(
                "选择 {}",
                file.path
            ))]);
            title.append(&check);
            let name = chrome_label(&format!("{}{}", file.path, file.current().location));
            name.set_wrap(false);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_tooltip_text(Some(&format!("{}{}", file.path, file.current().location)));
            title.append(&name);
            info.append(&title);
            if let Some(change) = file.newest_change {
                info.append(&self.review_controls(i, file, change));
            }
            if file.mentions.len() > 1 {
                let picker = self.picker(i, file, &name);
                check
                    .bind_property("active", &picker, "sensitive")
                    .invert_boolean()
                    .sync_create()
                    .build();
                info.append(&picker);
            }
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                let Some(files) = weak.upgrade() else { return };
                if !files.button.is_active() || !check.is_ancestor(&files.list) {
                    return;
                }
                let mut index = files.index.borrow_mut();
                let file = &mut index.files[i];
                let mut selection = files.selection.borrow_mut();
                if check.is_active() {
                    if selection.0.len() == MAX_SELECTED {
                        drop(selection);
                        drop(index);
                        check.set_active(false);
                        return;
                    }
                    selection.add(file);
                } else if let Some(n) = selection.position(&file.path) {
                    selection.0.remove(n);
                }
                drop(selection);
                drop(index);
                if files.scope.selected() == PICKED {
                    files.populate();
                } else {
                    files.update_actions();
                }
            });
            row.append(&info);
            for (label, tip) in [
                ("预览", "确认后预览本地文件"),
                ("插入", "将相对路径追加到草稿"),
                ("定位", "跳到所选的文件引用消息"),
            ] {
                let button = gtk::Button::with_label(label);
                button.add_css_class("codex-chip");
                button.set_tooltip_text(Some(tip));
                if label == "插入" {
                    self.editor
                        .bind_property("editable", &button, "sensitive")
                        .sync_create()
                        .build();
                }
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |button| {
                    let Some(files) = weak.upgrade() else { return };
                    // A queued activation cannot target a recycled index after
                    // filtering, changing threads or replacing a streamed link.
                    if !files.button.is_active() || !button.is_ancestor(&files.list) {
                        return;
                    }
                    let index = files.index.borrow();
                    let Some(file) = index.files.get(i) else {
                        return;
                    };
                    files.button.popdown();
                    match label {
                        "预览" => {
                            let path = files.project.join(format!(
                                "{}{}",
                                file.path,
                                file.current().location
                            ));
                            if let Some(path) = path.to_str() {
                                (files.preview)(files.button.upcast_ref(), path);
                            }
                        }
                        "插入" => {
                            append_draft_text(&files.editor, &files.overflow, &file.path, false);
                        }
                        _ => files.find.locate_reference(file.current().message),
                    }
                });
                row.append(&button);
            }
            self.list.append(&row);
        }
        let mut status = if index.files.is_empty() {
            "已加载的消息中还没有项目文件引用".to_owned()
        } else if self.scope.selected() == PICKED && self.selection.borrow().0.is_empty() {
            "勾选文件即可锁定当前行列位置".to_owned()
        } else if self.scope.selected() == LAST_TURN && count == 0 {
            "最近一次已确认的提问后没有匹配的文件变更记录".to_owned()
        } else if self.scope.selected() == PENDING
            && count == 0
            && self.filter.text().trim().is_empty()
        {
            "当前没有待审查的变更记录".to_owned()
        } else if count == 0 {
            "没有匹配的路径，请调整筛选条件".to_owned()
        } else if count > PAGE {
            format!("匹配 {count} 个，仅显示前 {PAGE} 个，请缩小范围")
        } else if self.scope.selected() == PICKED {
            format!("显示 {count} 个位置 · 按选择顺序")
        } else {
            format!("共 {count} 个文件引用 · 最近提及优先")
        };
        if index.truncated {
            status.push_str(&format!(" · 最近 {MAX_FILES} 个文件"));
        }
        self.summary.set_text(&status);
        self.update_progress();
        self.update_actions();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROOT: &str = "/nonexistent/project";

    #[test]
    fn lexical_paths_require_safe_project_names_without_io() {
        let project = Path::new(ROOT);
        for raw in [
            "../secret.md",
            "sub/../x.rs",
            "/nonexistent/project2/x.rs",
            "/nonexistent/project",
            "/nonexistent/project/../secret",
            "a/.git/x",
            ".git/config",
            "file:///nonexistent/project/a",
            "https://x/a",
            "data:test",
            "//host/foo",
            "\\remote",
            "~/secret",
            "-foo",
            "a.md:0",
            "bar.cs:45:0",
            "bar.cs:1:2:3",
            "foo\nbar",
            "a\0",
            "foo\u{202e}bar",
            "foo\u{200b}bar",
            "foo\u{fff9}bar",
            "/nonexistent/project/./~user/x.rs",
            "/nonexistent/project/./-x.rs",
            "/nonexistent/project/./x.rs :10",
            "/nonexistent/project/./a/.git:2",
            "./~user/x.rs",
            "./-x.rs",
            "./x.rs :10",
            "dir/",
            "$HOME/x",
            "foo\tbar",
            "./",
            "./ a.rs",
            "unsafe<em>",
            &"a".repeat(2049),
        ] {
            assert!(relative(project, raw).is_none(), "{raw:?}");
        }
        for unsafe_root in ["/", "/x/../y", "/x\u{fff9}", "relative"] {
            assert!(relative(Path::new(unsafe_root), "x.rs").is_none());
        }
        assert_eq!(
            relative(project, "./src//./文章 & 1.md:3:8").unwrap(),
            ("src/文章 & 1.md".to_string(), ":3:8".to_string())
        );
    }

    #[test]
    fn newest_mention_location_and_change_metadata_are_independent_and_bounded() {
        let names = (0..MAX_FILES)
            .map(|i| format!("test{i}.rs"))
            .collect::<Vec<_>>();
        let mut mentions = vec![
            (3, "a.rs", false),
            (2, "b.md", false),
            (1, "./a.rs:5:4", false),
        ];
        mentions.extend(names.iter().map(|name| (4, name.as_str(), false)));
        mentions.push((10, "/nonexistent/project/a.rs:1", true));
        let index = Index::from_mentions(Path::new(ROOT), mentions.into_iter());
        assert_eq!(index.files.len(), MAX_FILES);
        assert!(index.truncated);
        let file = &index.files[0];
        assert_eq!(file.path, "a.rs");
        assert_eq!(file.newest_change, Some(10));
        assert_eq!(file.mentions.len(), 3);
        assert_eq!(file.mentions[0].location, ":1");
        assert_eq!(file.mentions[1].location, ":5:4");
        assert_eq!(file.current().message, 3);
        assert!(file.current().location.is_empty());
        assert_eq!(index.files[1].path, "b.md");
        assert!(index.files[1].newest_change.is_none());
    }

    #[test]
    fn references_follow_document_order_and_restore_only_the_selected_file_and_message() {
        // The iterator is newest-first. IDs do not sort like loaded history.
        let newest = [
            (0, "a.rs:999", false),
            (6, "b.rs", false),
            (6, "a.rs", false),
            (4, "a.rs", false),
            (4, "./a.rs:4:2", true),
            (91, "a.rs:1", false),
            (4, "/nonexistent/project/a.rs:66", false),
        ];
        let build = |start| Index::from_mentions(Path::new(ROOT), newest[start..].iter().copied());
        let mut old = build(3);
        let mut current = build(0);
        current.restore_choices(&old);
        assert_eq!(current.files.len(), 2);
        let a = &current.files[1];
        assert_eq!(
            a.mentions.iter().map(|m| m.message).collect::<Vec<_>>(),
            [91, 4, 6]
        );
        assert!(a.newest_change == Some(4) && a.current().location.is_empty());
        assert_eq!(a.current().message, 6);
        old.files[0].step(-1);
        old.files[0].step(-1);
        assert_eq!(old.files[0].current().message, 91);
        old.files[0].step(1);
        old.files[0].step(1);
        current.restore_choices(&old);
        let a = &current.files[1];
        assert_eq!(a.current().message, 4);
        assert_eq!(a.current().location, ":4:2");
        assert_eq!(current.files[0].selected, None);

        let mut trimmed = Index::from_mentions(Path::new(ROOT), newest[..3].iter().copied());
        trimmed.restore_choices(&current);
        assert_eq!(trimmed.files[1].selected, None);
        assert_eq!(trimmed.files[1].current().message, 6);
        assert!(trimmed.files[1].current().location.is_empty());
    }

    #[test]
    fn batch_is_bounded_ordered_and_never_follows_a_replaced_location() {
        let project = Path::new(ROOT);
        let mut selection = Selection::default();
        assert!(selection.draft(true).is_empty());
        let mut source = Index::from_mentions(
            project,
            [
                (6, "src/测试.rs:9:4", true),
                (2, "b.md", false),
                (91, "src/测试.rs:1", false),
            ]
            .into_iter(),
        );
        selection.add(&mut source.files[1]);
        selection.add(&mut source.files[0]);
        selection.add(&mut source.files[1]);
        let expected = "- b.md\n- src/测试.rs:9:4";
        assert_eq!(selection.draft(false), expected);
        assert_eq!(selection.draft(true), format!("{REVIEW}\n\n{expected}"));

        let mut updated = |mentions: &[(u64, &str, bool)]| {
            let mut index = Index::from_mentions(project, mentions.iter().copied());
            index.restore_choices(&source);
            selection.reconcile(&index);
            selection.draft(false)
        };
        assert_eq!(
            updated(&[
                (1, "src/测试.rs:32", false),
                (6, "src/测试.rs:9:4", true),
                (2, "b.md", false)
            ]),
            expected
        );
        assert_eq!(
            updated(&[(6, "src/测试.rs:9:5", true), (2, "b.md", false)]),
            "- b.md"
        );
        assert!(updated(&[(3, "b.md", false)]).is_empty());

        let names: Vec<_> = (0..PAGE).map(|i| format!("item{i}.rs")).collect();
        let mut page =
            Index::from_mentions(project, names.iter().map(|name| (1, name.as_str(), false)));
        for file in &mut page.files {
            selection.add(file);
        }
        assert_eq!(selection.0.len(), MAX_SELECTED);
        assert_eq!(selection.draft(false).lines().last(), Some("- item31.rs"));
    }

    #[test]
    fn review_follows_a_files_latest_change_not_its_latest_mention() {
        let mut entry = Entry {
            id: 21,
            kind: "activity".into(),
            item_type: "fileChange".into(),
            status: "completed".into(),
            text: "文件 2".into(),
            details: "+ old".into(),
            paths: vec!["a.rs".into(), "b.rs".into()],
        };
        let build = |entry: &Entry| {
            let mut index = Index::from_mentions(
                Path::new(ROOT),
                [
                    (3, "a.rs:14", false),
                    (entry.id, "a.rs", true),
                    (21, "b.rs", true),
                    (91, "a.rs:1", true),
                ]
                .into_iter(),
            );
            index
                .versions
                .insert(entry.id, Change::from_entry(entry).unwrap().digest);
            index
        };
        let mut first = build(&entry);
        first.files[0].reviewed = true;
        let mut next = build(&entry);
        next.restore_choices(&first);
        assert_eq!(next.files[0].current().message, 3);
        assert_eq!(next.files[0].newest_change, Some(21));
        assert_eq!(next.progress(), (1, 2));
        assert!(next.files[0].reviewed && !next.files[1].reviewed);

        // A lower id may be a newer edit. Identical displayed content is
        // insufficient to carry review across distinct changes.
        entry.id = 4;
        let mut replaced = build(&entry);
        replaced.restore_choices(&first);
        assert_eq!(replaced.progress(), (0, 2));
        entry.id = 21;
        entry.details.push_str("\n+ more");
        let mut streamed = build(&entry);
        streamed.restore_choices(&first);
        assert_eq!(streamed.progress(), (0, 2));
        entry.details = "+ old".into();
        entry.status = "failed".into();
        let mut failed = build(&entry);
        failed.restore_choices(&first);
        assert_eq!(failed.progress(), (0, 2));
        entry.item_type = "activityGroup".into();
        assert!(Change::from_entry(&entry).is_none());
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn file_menu_filters_revalidates_and_acts_only_on_current_references() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&outer));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let document = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroll = gtk::ScrolledWindow::builder().child(&document).build();
        let editor = gtk::TextView::new();
        let overflow = gtk::Label::new(None);
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let find = MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &gtk::Stack::new(),
            expanded.clone(),
        );
        let opened = Rc::new(RefCell::new(Vec::new()));
        let observed = opened.clone();
        let preview: NativePreview =
            Rc::new(move |_, path| observed.borrow_mut().push(path.to_owned()));
        let root = Path::new(ROOT);
        let menu = FileMenu::install(&header, &find, &editor, &overflow, &preview, root);
        let mut entries = vec![
            Entry {
                id: 8,
                kind: "activity".into(),
                item_type: "fileChange".into(),
                status: String::new(),
                text: "操作".into(),
                details: "related.md".into(),
                paths: vec!["a.rs:5:2".into()],
            },
            Entry {
                id: 0,
                kind: "user".into(),
                item_type: "userMessage".into(),
                status: String::new(),
                text: "ignore.md".into(),
                details: String::new(),
                paths: Vec::new(),
            },
        ];
        let apply = |entries: &[Entry]| {
            if super::super::update_entries(
                &find, &document, entries, false, &expanded, &preview, root,
            ) {
                menu.refresh();
            }
        };
        apply(&entries);
        window.set_default_size(710, 540);
        window.present();
        let buffer = editor.buffer();
        buffer.set_text("draft ");
        let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let action = |index: i32| {
            let mut action = menu.list.first_child().unwrap().last_child().unwrap();
            for _ in 0..index {
                action = action.prev_sibling().unwrap();
            }
            action.downcast::<gtk::Button>().unwrap()
        };
        menu.button.popup();
        assert_eq!(menu.index.borrow().files.len(), 2);
        let removed = action(1);
        menu.filter.set_text("A.RS");
        removed.emit_clicked();
        assert_eq!(text(), "draft ");
        assert_eq!(menu.list.first_child(), menu.list.last_child());
        assert_eq!(menu.index.borrow().files[1].newest_change, Some(8));
        assert!(menu.index.borrow().files[0].newest_change.is_none());
        assert!(opened.borrow().is_empty());
        action(2).emit_clicked();
        assert_eq!(
            opened.borrow().as_slice(),
            ["/nonexistent/project/a.rs:5:2"]
        );
        assert_eq!(text(), "draft ");
        menu.button.popup();
        editor.set_editable(false);
        assert!(!action(1).is_sensitive());
        editor.set_editable(true);
        action(1).emit_clicked();
        assert_eq!(text(), "draft \n\na.rs");
        menu.button.popup();
        let info = || menu.list.first_child().unwrap().first_child().unwrap();
        assert_eq!(
            info().first_child().unwrap().next_sibling(),
            info().last_child()
        ); // one mention, no picker
        let mut newer = entries[0].clone();
        newer.id = 3;
        newer.paths = vec!["a.rs:24:9".into(), "./a.rs".into()];
        entries.insert(1, newer);
        apply(&entries);
        let picker = || {
            let controls = info().last_child().unwrap();
            let prev = controls
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let count = prev.next_sibling().and_downcast::<gtk::Label>().unwrap();
            let next = controls.last_child().and_downcast::<gtk::Button>().unwrap();
            (prev, count, next)
        };
        let (prev, count, next) = picker();
        assert_eq!(count.text(), "2 / 2");
        assert!(prev.is_sensitive() && !next.is_sensitive());
        prev.emit_clicked();
        assert_eq!(count.text(), "1 / 2");
        assert!(!prev.is_sensitive() && next.is_sensitive());
        assert!(menu.button.is_active() && expanded.borrow().is_empty());
        assert_eq!(text(), "draft \n\na.rs");
        let stale_action = action(0);
        menu.filter.set_text("no match");
        menu.filter.set_text("a.rs");
        next.emit_clicked();
        stale_action.emit_clicked();
        assert!(menu.button.is_active() && expanded.borrow().is_empty());
        assert_eq!(picker().1.text(), "1 / 2");

        // Retain the chosen message, but use its updated source location.
        entries[0].paths = vec!["a.rs:6:3".into()];
        let mut oldest = entries[0].clone();
        oldest.id = 41;
        oldest.paths = vec!["a.rs:1".into()];
        entries.insert(0, oldest);
        apply(&entries);
        assert_eq!(picker().1.text(), "2 / 3");
        action(2).emit_clicked();
        assert_eq!(
            opened.borrow().last().unwrap(),
            "/nonexistent/project/a.rs:6:3"
        );
        menu.button.popup();
        action(0).emit_clicked();
        assert_eq!(*expanded.borrow(), HashSet::from([8]));
        entries.remove(0);
        entries.remove(1);
        apply(&entries);
        assert!(expanded.borrow().contains(&8));
        assert!(find.rows.borrow()[0].fold.as_ref().unwrap().0.is_expanded());
        menu.button.popup();
        let stale = action(1);
        entries[0].paths.clear();
        apply(&entries);
        assert!(menu.list.first_child().is_none());
        assert!(menu.summary.text().contains("没有匹配"));
        stale.emit_clicked();
        assert_eq!(text(), "draft \n\na.rs");
        // A batch spans filters. Stale actions cannot append a replacement,
        // failed edits preserve the selection, and success is a single undo.
        entries[0].paths = vec!["a.rs:5:2".into()];
        apply(&entries);
        let check = || {
            info()
                .first_child()
                .unwrap()
                .first_child()
                .and_downcast::<gtk::CheckButton>()
                .unwrap()
        };
        let batch = |index: i32| {
            let mut action = menu.actions.last_child().unwrap();
            for _ in 0..index {
                action = action.prev_sibling().unwrap();
            }
            action.downcast::<gtk::Button>().unwrap()
        };
        check().set_active(true);
        let obsolete = batch(0);
        menu.filter.set_text("");
        menu.scope.set_selected(1);
        assert_eq!(menu.list.first_child(), menu.list.last_child());
        menu.scope.set_selected(0);
        batch(3).emit_clicked();
        assert_eq!(
            menu.selection.borrow().draft(false),
            "- a.rs:5:2\n- related.md"
        );
        obsolete.emit_clicked();
        assert_eq!(text(), "draft \n\na.rs");
        menu.filter.set_text("related");
        menu.scope.set_selected(PICKED);
        assert!(!menu.filter.is_sensitive());
        assert_ne!(menu.list.first_child(), menu.list.last_child());
        assert!(check().is_active());
        editor.set_editable(false);
        assert!(!batch(0).is_sensitive() && !batch(1).is_sensitive());
        editor.set_editable(true);
        buffer.set_text(&"a".repeat(128 * 1024));
        batch(0).emit_clicked();
        assert_eq!(text().len(), 128 * 1024);
        assert_eq!(menu.selection.borrow().0.len(), 2);
        buffer.set_text("draft");
        menu.button.popup();
        batch(0).emit_clicked();
        assert_eq!(
            text(),
            format!("draft\n\n{REVIEW}\n\n- a.rs:5:2\n- related.md")
        );
        assert!(menu.selection.borrow().0.is_empty());
        buffer.undo();
        assert_eq!(text(), "draft");
        menu.button.popup();
        menu.filter.set_text("");
        batch(3).emit_clicked();
        let obsolete = batch(1);
        entries[0].paths = vec!["a.rs:6:2".into()];
        apply(&entries);
        assert_eq!(menu.selection.borrow().draft(false), "- related.md");
        obsolete.emit_clicked();
        assert_eq!(text(), "draft");
        menu.reset();
        assert!(menu.selection.borrow().0.is_empty());
        apply(&[]);
        menu.button.popup();
        assert!(menu.filter.text().is_empty());
        assert!(menu.summary.text().contains("还没有"));
        // Last-turn membership follows transcript order, including an
        // earlier page with larger ids and a pending question at the end.
        menu.scope.set_selected(LAST_TURN);
        let mut question = entries[1].clone();
        question.id = 73;
        let mut earlier = entries[0].clone();
        earlier.id = 94;
        earlier.paths = vec!["older.rs".into()];
        apply(&entries);
        assert!(menu.list.first_child().is_none());
        entries.insert(0, question.clone());
        entries.insert(0, earlier);
        apply(&entries);
        batch(3).emit_clicked();
        assert_eq!(menu.selection.borrow().draft(false), "- a.rs:6:2");
        question.id = 77;
        entries.push(question);
        apply(&entries);
        assert!(menu.list.first_child().is_none());
        menu.scope.set_selected(PICKED);
        batch(1).emit_clicked();
        assert_eq!(text(), "draft\n\n- a.rs:6:2");
        // Reviewing and selecting a historical mention are independent.
        // Jumping opens the change even with a newer prose reference.
        let mut prose = entries[1].clone();
        prose.id = 99;
        prose.kind = "assistant".into();
        prose.item_type = "agentMessage".into();
        prose.paths = vec!["a.rs:9".into()];
        entries.push(prose);
        apply(&entries);
        menu.button.popup();
        menu.scope.set_selected(PENDING);
        menu.filter.set_text("a.rs");
        let review = || {
            let controls = info().first_child().unwrap().next_sibling().unwrap();
            let jump = controls
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap();
            let mark = controls
                .last_child()
                .and_downcast::<gtk::ToggleButton>()
                .unwrap();
            (jump, mark)
        };
        let (stale_jump, stale_mark) = review();
        assert_eq!(menu.progress.text(), "已阅 0/2");
        picker().2.emit_clicked();
        assert_eq!(picker().1.text(), "2 / 2");
        check().set_active(true);
        assert_eq!(menu.selection.borrow().draft(false), "- a.rs:9");
        stale_mark.set_active(true);
        assert!(menu.list.first_child().is_none());
        assert_eq!(menu.progress.text(), "已阅 1/2");
        stale_jump.emit_clicked();
        assert!(menu.button.is_active());
        menu.scope.set_selected(CHANGES);
        assert!(review().1.is_active());
        entries[2].details = "+ revision".into();
        apply(&entries);
        assert_eq!(menu.progress.text(), "已阅 0/2");
        stale_mark.set_active(false);
        stale_mark.set_active(true);
        assert!(!review().1.is_active());
        review().1.set_active(true);
        entries[2].status = "completed".into();
        apply(&entries);
        assert!(!review().1.is_active());
        let (jump, mark) = review();
        mark.set_active(true);
        mark.set_active(false);
        assert_eq!(menu.progress.text(), "已阅 0/2");
        mark.set_active(true);
        expanded.borrow_mut().clear();
        jump.emit_clicked();
        assert!(!menu.button.is_active());
        assert_eq!(*expanded.borrow(), HashSet::from([8]));
        assert_eq!(menu.selection.borrow().draft(false), "- a.rs:9");
        menu.button.popup();
        assert!(review().1.is_active());
        menu.button.popdown();
        // Once evicted while closed, an old version cannot reappear as read.
        let removed = entries.remove(2);
        apply(&entries);
        entries.insert(2, removed);
        apply(&entries);
        menu.button.popup();
        assert!(!review().1.is_active());
        review().1.set_active(true);
        menu.reset();
        menu.button.popup();
        assert_eq!(menu.progress.text(), "已阅 0/2");
        assert_eq!(text(), "draft\n\n- a.rs:6:2");
        assert_eq!(opened.borrow().len(), 2);
        window.close();
    }
}
