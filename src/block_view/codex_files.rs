//! An in-memory view of loaded conversation references. Resolving a reference
//! here is lexical only. Only an explicit preview may ask to read a file.
use super::{
    append_draft_text, chrome_label, find::MessageFind, gtk, NativePreview, RenderedEntry,
};
use crate::local_reference;
use gtk::prelude::*;
use jterm_core::codex_ide::Entry;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

#[path = "codex_note_keys.rs"]
mod note_keys;
#[path = "codex_review.rs"]
mod review;
#[path = "codex_review_cache.rs"]
mod review_cache;
#[path = "codex_timeline.rs"]
mod timeline;
#[path = "codex_timeline_view.rs"]
mod timeline_view;

const MAX_FILES: usize = 256;
const PAGE: usize = 48;

// Cache one fixed-size version per rendered change, shared by all its
// paths. A manual review only covers the evidence visible at that time.
pub(super) struct Change {
    pub(super) status: String,
    digest: [u8; 32],
    complete: bool,
}

impl Change {
    fn complete_details(entry: &Entry) -> bool {
        // Published activity details include the caption ahead of the patch.
        let details = entry
            .details
            .strip_prefix(&entry.text)
            .unwrap_or(&entry.details)
            .trim_start();
        // CRLF normalization after clipping may leave an ellipsis in the
        // middle of a multi-file patch without a size warning.
        if details.trim().is_empty() || details.contains('…') {
            return false;
        }
        // A path and operation alone provide no evidence of a version.
        !details.starts_with("--- ")
            || details.split("\n\n--- ").all(|section| {
                section
                    .split_once('\n')
                    .is_some_and(|(_, body)| !body.trim().is_empty())
            })
    }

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
            // A clipped preview cannot prove the hidden patch is unchanged
            // after history reload, even when its visible prefix matches.
            complete: entry.status == "completed"
                && Self::complete_details(entry)
                && !entry.text.contains("仅统计前 24 项")
                && !entry.text.contains("仅索引前 24 个路径")
                && !entry.text.contains("差异预览已达上限"),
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
    timeline: OnceCell<timeline::Timeline>,
    truncated: bool,
    last_turn_changes: HashSet<u64>,
    versions: HashMap<u64, [u8; 32]>,
    complete: HashSet<u64>,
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
        for row in rows {
            if let Some(change) = &row.change {
                index.versions.insert(row.id, change.digest);
                if change.complete {
                    index.complete.insert(row.id);
                }
            }
        }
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

    // Keep prompt normalization and the second lexical path pass off the
    // ordinary review/streaming path. Search and paging reuse the result.
    fn timeline(&self, project: &Path, rows: &[RenderedEntry]) -> &timeline::Timeline {
        self.timeline.get_or_init(|| {
            let indexed: HashSet<_> = self.files.iter().map(|file| file.path.as_str()).collect();
            timeline::Timeline::collect(
                rows.iter().map(|row| timeline::Row {
                    id: row.id,
                    kind: &row.kind,
                    item_type: &row.item_type,
                    text: &row.text,
                    paths: &row.source_paths,
                }),
                |raw| {
                    let (path, _) = relative(project, raw)?;
                    indexed.contains(path.as_str()).then_some(path)
                },
            )
        })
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
const NOTED: u32 = 5;
const TIMELINE: u32 = 6;
const MAX_NOTES: usize = 32;
const MAX_NOTE_CHARS: usize = 2_000;
const FOLLOW_UP: &str =
    "请逐项核对以下审查批注，说明相关代码依据和建议的处理方式。请先回复，不要修改文件。";

type Version = (u64, [u8; 32]);

impl Index {
    fn version(&self, path: &str) -> Option<Version> {
        let id = self.files.iter().find(|f| f.path == path)?.newest_change?;
        Some((id, *self.versions.get(&id)?))
    }
}

struct Note {
    path: String,
    text: String,
    // Losing the source retires this note even if an identical row reappears.
    // Keep the user's words available for copying or explicit revalidation.
    version: Option<Version>,
}

impl Note {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.path.to_lowercase().contains(query)
            || self.text.to_lowercase().contains(query)
    }

    fn is_current(&self, index: &Index) -> bool {
        self.version.is_some() && self.version == index.version(&self.path)
    }
}

#[derive(Default)]
struct Notes(Vec<Note>);

impl Notes {
    fn get(&self, path: &str) -> Option<&Note> {
        self.0.iter().find(|n| n.path == path)
    }

    fn reconcile(&mut self, index: &Index) {
        for note in &mut self.0 {
            if note.version != index.version(&note.path) {
                note.version = None;
            }
        }
    }

    fn save(&mut self, index: &Index, path: &str, version: Version, text: &str) -> bool {
        if index.version(path) != Some(version)
            || text.trim().is_empty()
            || text.chars().count() > MAX_NOTE_CHARS
        {
            return false;
        }
        let note = Note {
            path: path.into(),
            version: Some(version),
            text: text.into(),
        };
        if let Some(old) = self.0.iter_mut().find(|n| n.path == path) {
            *old = note;
        } else if self.0.len() < MAX_NOTES {
            self.0.push(note);
        } else {
            return false;
        }
        true
    }

    // Export the complete loaded change index in file-list order. Neither
    // a mention's line number nor the current filter is part of this report.
    fn checklist(&self, index: &Index) -> Option<String> {
        let (read, total) = index.progress();
        if total == 0 {
            return None;
        }
        let mut text = format!("### 审查清单 · 已阅 {read}/{total}\n");
        let mut skipped = self.0.len();
        for file in index.files.iter().filter(|f| f.newest_change.is_some()) {
            text.push_str(if file.reviewed {
                "\n- [x] "
            } else {
                "\n- [ ] "
            });
            // Choose a code span longer than every backtick run in the
            // filename. Padding keeps edge backticks clear of the delimiter.
            let path = &file.path;
            let ticks = path.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let delimiter = "`".repeat(ticks + 1);
            let space = if ticks == 0 { "" } else { " " };
            text.push_str(&format!("{delimiter}{space}{path}{space}{delimiter}"));
            if let Some(note) = self.get(path).filter(|n| n.is_current(index)) {
                skipped -= 1;
                // Two spaces for the list item and four for its code block.
                // Normalize line separators *before* indentation so even a
                // bare CR cannot start a link, image, fence or another task.
                let normalized = note
                    .text
                    .replace("\r\n", "\n")
                    .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n");
                let body = jterm_core::review_input::safe_multiline_display(
                    &normalized,
                    MAX_NOTE_CHARS * 4,
                );
                text.push('\n');
                for line in body.lines() {
                    text.push_str("\n      ");
                    text.push_str(line);
                }
                text.push('\n');
            }
        }
        if skipped != 0 {
            text.push_str(&format!("\n\n已跳过 {skipped} 条待核对批注。"));
        }
        Some(text)
    }

    fn draft(&self, index: &Index) -> String {
        let mut text = String::new();
        for note in &self.0 {
            if !note.is_current(index) {
                continue;
            }
            if text.is_empty() {
                text.push_str(FOLLOW_UP);
            }
            text.push_str("\n\n- ");
            text.push_str(&note.path);
            for line in note.text.lines() {
                text.push_str("\n  ");
                text.push_str(line);
            }
        }
        text
    }
}

// The editor lives outside the dynamic list. Streaming or reordering the
// transcript must not replace an IME preedit, selection or unsaved text.
struct NoteEdit {
    path: String,
    version: Option<Version>,
    input: gtk::TextView,
    notice: gtk::Label,
    buttons: gtk::Box,
    back: gtk::glib::WeakRef<gtk::Button>,
    review: Option<Version>,
    changed: Option<gtk::glib::SignalHandlerId>,
}

// When a page needs rebuilding, keep the visual position and control
// identity separate from the callbacks on the retired widgets.
struct FileRow {
    path: String,
    // One path can occur in many prompts. Do not restore keyboard focus
    // to another prompt or a new revision after a history refresh.
    source: Option<(u64, Version)>,
    root: gtk::Box,
    controls: Vec<(&'static str, gtk::Widget)>,
}

impl FileRow {
    fn new(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            source: None,
            root: gtk::Box::new(gtk::Orientation::Horizontal, 4),
            controls: Vec::new(),
        }
    }

    fn track(&mut self, key: &'static str, widget: &impl IsA<gtk::Widget>) {
        self.controls.push((key, widget.as_ref().clone()));
    }
}

struct Anchor {
    path: String,
    source: Option<(u64, Version)>,
    action: Option<&'static str>,
    offset: f64,
    scroll: f64,
    focus_target: Option<f64>,
}

pub(super) struct FileMenu {
    project: PathBuf,
    find: Rc<MessageFind>,
    preview: NativePreview,
    editor: gtk::TextView,
    overflow: gtk::Label,
    button: gtk::MenuButton,
    filter: gtk::SearchEntry,
    note_filter: gtk::SearchEntry,
    timeline_filter: gtk::SearchEntry,
    timeline_page: Cell<usize>,
    timeline_jump_active: Cell<bool>,
    reader: review::Reader,
    checklist: gtk::Box,
    summary: gtk::Label,
    progress: gtk::Label,
    browser: gtk::Box,
    note_panel: gtk::Box,
    note_bar: gtk::Box,
    editing: RefCell<Option<NoteEdit>>,
    notes: RefCell<Notes>,
    history: RefCell<review_cache::History>,
    list: gtk::Box,
    scroll: gtk::ScrolledWindow,
    rendered: RefCell<Vec<FileRow>>,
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
        // Keep prompt, note and ordinary path queries independent.
        let note_filter = gtk::SearchEntry::new();
        note_filter.set_placeholder_text(Some("按批注正文或路径筛选…"));
        note_filter.update_property(&[gtk::accessible::Property::Label("筛选批注正文或路径")]);
        note_filter.set_visible(false);
        note_filter.set_hexpand(true);
        let timeline_filter = gtk::SearchEntry::new();
        timeline_filter.set_placeholder_text(Some("提问、路径或 #3 src/…"));
        timeline_filter.update_property(&[gtk::accessible::Property::Label(
            "筛选提问正文或路径，用 #3 限定第 3 问，后接空格和路径",
        )]);
        timeline_filter.set_visible(false);
        timeline_filter.set_hexpand(true);
        let search = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        filter.set_hexpand(true);
        let scope = gtk::DropDown::from_strings(&[
            "全部",
            "变更记录",
            "本轮变更",
            "已选位置",
            "待审查",
            "已批注",
            "按提问",
        ]);
        scope.update_property(&[gtk::accessible::Property::Label("会话文件范围")]);
        search.append(&filter);
        search.append(&note_filter);
        search.append(&timeline_filter);
        search.append(&scope);
        body.append(&search);
        let summary = chrome_label("");
        summary.set_max_width_chars(16);
        summary.set_accessible_role(gtk::AccessibleRole::Status);
        let status = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let progress = gtk::Label::new(None);
        progress.set_accessible_role(gtk::AccessibleRole::Status);
        progress.set_tooltip_text(Some("全部已收录的变更文件。已阅仅作个人记录，不影响审批。"));
        progress.add_css_class("codex-badge");
        status.append(&summary);
        status.append(&progress);
        let reader = review::Reader::new();
        status.append(&reader.launch);
        let checklist = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        status.append(&checklist);
        body.append(&status);
        let note_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        note_bar.set_visible(false);
        body.append(&note_bar);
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
        let note_panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
        note_panel.set_width_request(400);
        note_panel.set_visible(false);
        let panels = gtk::Box::new(gtk::Orientation::Vertical, 0);
        panels.append(&body);
        panels.append(&note_panel);
        popup.set_child(Some(&panels));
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
            note_filter,
            timeline_filter,
            timeline_page: Cell::new(0),
            timeline_jump_active: Cell::new(false),
            reader,
            checklist,
            summary,
            progress,
            browser: body,
            note_panel,
            note_bar,
            editing: RefCell::default(),
            notes: RefCell::default(),
            history: RefCell::default(),
            list,
            scroll,
            rendered: RefCell::default(),
            scope,
            actions,
            selection: RefCell::default(),
            index: RefCell::default(),
        });
        let weak = Rc::downgrade(&files);
        find.on_reader_navigation(move || {
            if let Some(files) = weak.upgrade() {
                files.end_review();
            }
        });
        // Size the filtered contents before GTK presents the popover. Resizing
        // an empty mapped popover on X11 can cause it to dismiss itself.
        let weak = Rc::downgrade(&files);
        files.button.set_create_popup_func(move |_| {
            if let Some(files) = weak.upgrade() {
                files.update(true);
            }
        });
        let weak = Rc::downgrade(&files);
        popup.connect_show(move |_| {
            let Some(files) = weak.upgrade() else { return };
            files.reset_return_label();
            if let Some(edit) = files.editing.borrow().as_ref() {
                edit.input.grab_focus();
            } else {
                files.focus_filter();
            };
        });
        for field in [&files.filter, &files.note_filter, &files.timeline_filter] {
            let close = files.button.downgrade();
            field.connect_stop_search(move |_| {
                if let Some(button) = close.upgrade() {
                    button.popdown();
                }
            });
            let weak = Rc::downgrade(&files);
            field.connect_notify_local(Some("text"), move |field, _| {
                if let Some(files) = weak.upgrade().filter(|m| m.browsing()) {
                    if field == &files.timeline_filter {
                        files.timeline_page.set(0);
                        files.scroll.vadjustment().set_value(0.0);
                    }
                    files.populate();
                }
            });
        }
        let weak = Rc::downgrade(&files);
        files.scope.connect_selected_notify(move |scope| {
            if let Some(files) = weak.upgrade() {
                // A programmatic scope change can hide GtkText before it
                // receives focus-out. Leave it while it is still mapped.
                let editing_filter = files.browsing()
                    && [&files.filter, &files.note_filter, &files.timeline_filter]
                        .iter()
                        .any(|entry| entry.focus_child().is_some());
                if editing_filter {
                    scope.grab_focus();
                }
                files
                    .filter
                    .set_sensitive(!matches!(scope.selected(), PICKED | NOTED | TIMELINE));
                files
                    .filter
                    .set_visible(!matches!(scope.selected(), NOTED | TIMELINE));
                files.note_filter.set_visible(scope.selected() == NOTED);
                files
                    .timeline_filter
                    .set_visible(scope.selected() == TIMELINE);
                if scope.selected() != TIMELINE {
                    files.index.borrow_mut().timeline.take();
                }
                if files.button.is_active() {
                    files.scroll.vadjustment().set_value(0.0);
                    files.populate();
                    if editing_filter {
                        files.focus_filter();
                    }
                }
            }
        });
        files
    }

    fn focus_filter(&self) {
        match self.scope.selected() {
            PICKED => self.scope.grab_focus(),
            NOTED => self.note_filter.grab_focus(),
            TIMELINE => self.timeline_filter.grab_focus(),
            _ => self.filter.grab_focus(),
        };
    }

    pub(super) fn has_notes(&self) -> bool {
        self.history.borrow().has_notes()
            || !self.notes.borrow().0.is_empty()
            || self
                .editing
                .borrow()
                .as_ref()
                .is_some_and(|edit| edit.input.buffer().char_count() != 0)
    }

    pub(super) fn reset(&self) {
        self.button.popdown();
        self.end_review();
        self.index.take();
        self.editing.take();
        self.notes.take();
        self.clear_note_panel();
        self.note_bar.set_visible(false);
        while let Some(child) = self.note_bar.first_child() {
            self.note_bar.remove(&child);
        }
        self.selection.take();
        self.scope.set_selected(0);
        self.clear_actions();
        self.filter.set_text("");
        self.note_filter.set_text("");
        self.timeline_filter.set_text("");
        self.timeline_page.set(0);
        self.clear();
    }

    pub(super) fn refresh(self: &Rc<Self>) {
        // Do not resurrect a reviewed version that was evicted or
        // temporarily superseded while the menu was closed.
        let active = self.button.is_active();
        if active
            || self.reader.active()
            || self.editing.borrow().is_some()
            || !self.notes.borrow().0.is_empty()
            || self.index.borrow().files.iter().any(|f| f.reviewed)
        {
            self.update(active);
        }
    }

    fn update(self: &Rc<Self>, visible: bool) {
        let mut index = Index::collect(&self.project, &self.find.rows.borrow());
        if visible && self.scope.selected() == TIMELINE {
            index.timeline(&self.project, &self.find.rows.borrow());
        }
        index.restore_choices(&self.index.borrow());
        if *self.index.borrow() != index || (visible && self.summary.text().is_empty()) {
            self.selection.borrow_mut().reconcile(&index);
            self.notes.borrow_mut().reconcile(&index);
            if let Some(edit) = self.editing.borrow_mut().as_mut() {
                let current = index.version(&edit.path);
                if edit.version != current {
                    edit.version = current;
                    self.edit_buttons(edit, true);
                }
            }
            // A timeline action targets a question or a change ID, never the
            // patch text. Keep its focused/pressed widget across output deltas,
            // but always reconcile version-sensitive review state.
            let retain = self.retain_timeline(&index);
            let anchor = if retain { None } else { self.anchor(&index) };
            *self.index.borrow_mut() = index;
            self.reconcile_review();
            if retain {
                return;
            }
            if visible {
                self.populate();
                if let Some(anchor) = anchor {
                    self.restore_anchor(anchor);
                }
            } else {
                self.clear();
                self.clear_actions();
            }
        }
    }

    // Preserve the focused control, or the first visible file when the user
    // is scrolling with focus in the search field. Never focus a replacement
    // action if its evidence or the selected line/column has changed.
    fn anchor(&self, incoming: &Index) -> Option<Anchor> {
        if !self.browsing() || !self.list.is_mapped() {
            return None;
        }
        let rows = self.rendered.borrow();
        let scroll = self.scroll.vadjustment().value();
        let focused = rows.iter().find(|row| row.root.focus_child().is_some());
        let action = focused.and_then(|row| {
            let previous = self.index.borrow();
            let before = previous.files.iter().find(|f| f.path == row.path)?;
            let after = incoming.files.iter().find(|f| f.path == row.path)?;
            if before != after || previous.version(&row.path) != incoming.version(&row.path) {
                return None;
            }
            row.controls
                .iter()
                .find(|(_, w)| w.has_focus())
                .map(|(key, _)| *key)
        });
        // GTK scrolls a newly focused control into view over several frames.
        // Capture the edge it is heading for before detaching the old row.
        let focus_target = focused.and_then(|row| {
            let (_, button) = row.controls.iter().find(|(key, _)| Some(*key) == action)?;
            let bounds = button.compute_bounds(&self.scroll)?;
            let overflow = bounds.y() + bounds.height() - self.scroll.height() as f32;
            if bounds.y() < 0.0 {
                Some(scroll + f64::from(bounds.y()))
            } else if overflow > 0.0 {
                Some(scroll + f64::from(overflow))
            } else {
                None
            }
        });
        if focused.is_some()
            || self.actions.focus_child().is_some()
            || self.reader.launch.focus_child().is_some()
            || self.checklist.focus_child().is_some()
            || self.note_bar.focus_child().is_some()
        {
            self.scope.grab_focus();
        }
        let row = focused.or_else(|| {
            rows.iter().find(|row| {
                row.root
                    .compute_bounds(&self.scroll)
                    .is_some_and(|r| r.y() + r.height() > 0.0)
            })
        })?;
        Some(Anchor {
            path: row.path.clone(),
            source: row.source,
            action,
            offset: f64::from(row.root.compute_bounds(&self.scroll)?.y()),
            scroll,
            focus_target,
        })
    }

    fn restore_anchor(&self, anchor: Anchor) {
        let rows = self.rendered.borrow();
        let Some(row) = rows
            .iter()
            .find(|row| row.path == anchor.path && row.source == anchor.source)
        else {
            return;
        };
        let action = row
            .controls
            .iter()
            .find(|(key, _)| Some(*key) == anchor.action)
            .map(|(_, button)| button.downgrade());
        // Focusing a still-unallocated replacement scrolls GTK to the top.
        // Wait for the new layout and leave later focus or scroll input alone.
        let root = row.root.downgrade();
        let scope = self.scope.downgrade();
        let first = std::cell::Cell::new(true);
        self.scroll.add_tick_callback(move |scroll, _| {
            if first.replace(false) {
                return gtk::glib::ControlFlow::Continue;
            }
            if let Some(bounds) = root
                .upgrade()
                .filter(|row| row.is_mapped() && row.is_ancestor(scroll))
                .and_then(|row| row.compute_bounds(scroll))
            {
                let adjustment = scroll.vadjustment();
                if let Some(target) = anchor.focus_target {
                    // Continue the focus scroll on the live control. Restoring
                    // the intermediate offset here would leave it off screen.
                    let value = adjustment.value();
                    if value >= anchor.scroll.min(target) - 1.0
                        && value <= anchor.scroll.max(target) + 1.0
                        && scope.upgrade().is_some_and(|s| s.focus_child().is_some())
                    {
                        if let Some(button) = action
                            .as_ref()
                            .and_then(|w| w.upgrade())
                            .filter(|w| w.is_sensitive())
                        {
                            button.grab_focus();
                        }
                    }
                } else if (adjustment.value() - anchor.scroll).abs() < 1.0 {
                    let position = adjustment.value() + f64::from(bounds.y()) - anchor.offset;
                    if let Some(button) = action.as_ref().and_then(|w| w.upgrade()) {
                        if button.is_sensitive()
                            && scope.upgrade().is_some_and(|s| s.focus_child().is_some())
                        {
                            button.grab_focus();
                        }
                    }
                    adjustment.set_value(position);
                }
            }
            gtk::glib::ControlFlow::Break
        });
    }

    fn clear(&self) {
        self.rendered.borrow_mut().clear();
        self.summary.set_text("");
        self.progress.set_visible(false);
        self.reader.clear_launch();
        if let Some(button) = self.checklist.first_child() {
            self.checklist.remove(&button);
        }
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
    }

    fn picker(
        self: &Rc<Self>,
        i: usize,
        file: &File,
        name: &gtk::Label,
        row: &mut FileRow,
    ) -> gtk::Box {
        let picker = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let previous = gtk::Button::with_label("上一处");
        let next = gtk::Button::with_label("下一处");
        let position = gtk::Label::new(None);
        position.set_accessible_role(gtk::AccessibleRole::Status);
        row.track("previous", &previous);
        row.track("next", &next);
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
                if !files.browsing() || !button.is_ancestor(&files.list) {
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
        let note_query = self.note_filter.text().trim().to_lowercase();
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
                NOTED => {
                    file.newest_change.is_some()
                        && self
                            .notes
                            .borrow()
                            .get(&file.path)
                            .is_some_and(|n| n.matches(&note_query))
                }
                _ => true,
            };
            if in_scope
                && (matches!(scope, PICKED | NOTED)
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
                if !files.browsing()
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

    fn browsing(&self) -> bool {
        self.button.is_active() && self.browser.is_visible()
    }

    fn note_button(self: &Rc<Self>, path: &str) -> gtk::Button {
        let notes = self.notes.borrow();
        let note = notes.get(path);
        let label = match note {
            Some(n) if n.version.is_none() => "待核对",
            Some(_) => "已批注",
            None => "批注",
        };
        let button = gtk::Button::with_label(label);
        button.add_css_class("codex-chip");
        button.update_property(&[gtk::accessible::Property::Label(&format!(
            "{label} · {path}"
        ))]);
        if note.is_none() && notes.0.len() >= MAX_NOTES {
            button.set_sensitive(false);
            button.set_tooltip_text(Some("已达到 32 个文件的批注上限，请先删除一条批注"));
        } else {
            button.set_tooltip_text(Some(
                note.map_or("给此变更写一条本地批注", |n| n.text.as_str()),
            ));
        }
        if let Some(edit) = self
            .editing
            .borrow()
            .as_ref()
            .filter(|edit| edit.path == path)
        {
            edit.back.set(Some(&button));
        }
        let weak = Rc::downgrade(self);
        let path = path.to_owned();
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if files.browsing() && button.is_sensitive() && button.is_ancestor(&files.list) {
                files.open_note(&path);
            }
        });
        button
    }

    fn open_note(self: &Rc<Self>, path: &str) {
        let version = self.index.borrow().version(path);
        let notes = self.notes.borrow();
        let note = notes.get(path);
        if note.is_none() && (version.is_none() || notes.0.len() >= MAX_NOTES) {
            return;
        }
        let name = chrome_label(&format!("批注 · {path}"));
        name.set_wrap(false);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_tooltip_text(Some(path));
        let notice = chrome_label("");
        let input = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .build();
        input.update_property(&[gtk::accessible::Property::Label(&format!(
            "审查批注 · {path}"
        ))]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(110)
            .child(&input)
            .build();
        if let Some(note) = note {
            input.buffer().set_text(&note.text);
        }
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        note_keys::install(&input, &buttons, &self.button);
        self.note_panel.append(&name);
        self.note_panel.append(&notice);
        self.note_panel.append(&scroll);
        self.note_panel.append(&buttons);
        let mut edit = NoteEdit {
            path: path.to_owned(),
            version,
            input,
            notice,
            buttons,
            back: gtk::glib::WeakRef::new(),
            review: None,
            changed: None,
        };
        self.edit_buttons(&mut edit, note.is_some_and(|n| n.version.is_none()));
        self.browser.set_visible(false);
        self.note_panel.set_visible(true);
        edit.input.grab_focus();
        *self.editing.borrow_mut() = Some(edit);
        self.sync_review_note();
    }

    fn edit_buttons(self: &Rc<Self>, edit: &mut NoteEdit, stale: bool) {
        // A queued click must never confirm a different revision. Detach
        // controls on each revision, keeping the original text buffer alive.
        while let Some(child) = edit.buttons.first_child() {
            edit.buttons.remove(&child);
        }
        edit.notice.set_text(if edit.version.is_none() {
            "变更已移出记录。可复制批注，不会加入追问。"
        } else if stale {
            "变更已更新。请核对批注是否仍适用，再确认保存。"
        } else {
            "仅保存在本会话，生成追问前可随时修改。"
        });
        let count = chrome_label("");
        count.set_wrap(false);
        count.set_width_chars(9);
        edit.buttons.append(&count);
        let buffer = edit.input.buffer();
        let save = gtk::Button::with_label(if stale { "确认并保存" } else { "保存" });
        let live = edit.version.is_some();
        edit.input.set_editable(live);
        let update_count = {
            let count = count.downgrade();
            let save = save.downgrade();
            move |buffer: &gtk::TextBuffer| {
                let (Some(count), Some(save)) = (count.upgrade(), save.upgrade()) else {
                    return;
                };
                let len = buffer.char_count() as usize;
                count.set_text(&format!("{len}/{MAX_NOTE_CHARS}"));
                save.set_sensitive(
                    live && len <= MAX_NOTE_CHARS
                        && !buffer
                            .text(&buffer.start_iter(), &buffer.end_iter(), true)
                            .trim()
                            .is_empty(),
                );
            }
        };
        update_count(&buffer);
        if let Some(previous) = edit.changed.replace(buffer.connect_changed(update_count)) {
            buffer.disconnect(previous);
        }
        let delete = gtk::Button::with_label("删除批注");
        delete.set_visible(self.notes.borrow().get(&edit.path).is_some());
        let cancel = gtk::Button::with_label("取消");
        enum Action {
            Delete,
            Cancel,
            Save,
        }
        for (button, action) in [
            (delete, Action::Delete),
            (cancel, Action::Cancel),
            (save, Action::Save),
        ] {
            button.add_css_class("codex-chip");
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |button| {
                let Some(files) = weak.upgrade() else { return };
                if !files.button.is_active()
                    || !button.is_ancestor(&files.note_panel)
                    || !button.is_sensitive()
                    || !button.is_visible()
                {
                    return;
                }
                let current = files.editing.borrow();
                let Some(edit) = current.as_ref() else { return };
                match action {
                    Action::Cancel => {}
                    Action::Delete => files.notes.borrow_mut().0.retain(|n| n.path != edit.path),
                    Action::Save => {
                        let Some(version) = edit.version else { return };
                        let buffer = edit.input.buffer();
                        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
                        if !files.notes.borrow_mut().save(
                            &files.index.borrow(),
                            &edit.path,
                            version,
                            &text,
                        ) {
                            return;
                        }
                    }
                }
                let review = files.editing_current_review(edit);
                drop(current);
                if review {
                    files.return_to_review();
                    return;
                }
                files.browser.set_visible(true);
                files.populate();
                let back = files.editing.take().and_then(|edit| edit.back.upgrade());
                files.clear_note_panel();
                files.sync_review_note();
                if !back.is_some_and(|button| button.grab_focus()) {
                    files.scope.grab_focus();
                }
            });
            edit.buttons.append(&button);
        }
    }

    fn clear_note_panel(&self) {
        self.note_panel.set_visible(false);
        self.browser.set_visible(true);
        while let Some(child) = self.note_panel.first_child() {
            self.note_panel.remove(&child);
        }
    }

    fn update_notes(self: &Rc<Self>) {
        while let Some(child) = self.note_bar.first_child() {
            self.note_bar.remove(&child);
        }
        let notes = self.notes.borrow();
        let total = notes.0.len();
        self.note_bar.set_visible(total != 0);
        if total == 0 {
            return;
        }
        let pending = notes.0.iter().filter(|note| note.version.is_none()).count();
        let ready = total - pending;
        let mut count = format!("批注 {total}/{MAX_NOTES}");
        if pending != 0 {
            count.push_str(&format!(" · 待核对 {pending}"));
        }
        self.note_bar.append(&chrome_label(&count));
        let button = gtk::Button::with_label(&format!("批注追问 ({ready})"));
        button.add_css_class("codex-chip");
        button.set_tooltip_text(Some(
            "追加全部有效批注到草稿，包括筛选外的文件。不自动发送。",
        ));
        if ready == 0 {
            button.set_sensitive(false);
        } else {
            self.editor
                .bind_property("editable", &button, "sensitive")
                .sync_create()
                .build();
        }
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.browsing() || !button.is_ancestor(&files.note_bar) || !button.is_sensitive() {
                return;
            }
            let text = files.notes.borrow().draft(&files.index.borrow());
            if !text.is_empty() {
                files.button.popdown();
                append_draft_text(&files.editor, &files.overflow, &text, false);
            }
        });
        self.note_bar.append(&button);
    }

    fn update_progress(self: &Rc<Self>) {
        let (reviewed, total) = self.index.borrow().progress();
        self.progress.set_text(&format!("已阅 {reviewed}/{total}"));
        self.progress.set_visible(total != 0);
        self.update_launch(total);
        // Retire queued clicks when the set of files, notes or marks changes.
        if let Some(old) = self.checklist.first_child() {
            self.checklist.remove(&old);
        }
        self.checklist.set_visible(total != 0);
        if total == 0 {
            return;
        }
        let button = gtk::Button::with_label("复制清单");
        button.add_css_class("codex-chip");
        button.set_focus_on_click(false);
        button.set_tooltip_text(Some(&format!(
            "复制全部 {total} 个已索引变更文件的审查清单和有效批注（Markdown），不受筛选影响"
        )));
        button.update_property(&[gtk::accessible::Property::Label(
            "复制全部审查清单和有效批注",
        )]);
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |button| {
            let Some(files) = weak.upgrade() else { return };
            if !files.browsing() || !button.is_ancestor(&files.checklist) {
                return;
            }
            let Some(text) = files.notes.borrow().checklist(&files.index.borrow()) else {
                return;
            };
            let content = gtk::gdk::ContentProvider::for_value(&text.to_value());
            if button.clipboard().set_content(Some(&content)).is_ok() {
                button.set_label("已复制");
            } else {
                button.set_label("复制失败");
            }
            let weak = button.downgrade();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
                if let Some(button) = weak.upgrade() {
                    button.set_label("复制清单");
                }
            });
        });
        self.checklist.append(&button);
    }

    fn review_controls(
        self: &Rc<Self>,
        i: usize,
        file: &File,
        change: u64,
        row: &mut FileRow,
    ) -> gtk::Box {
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
            if !files.browsing() || !button.is_ancestor(&files.list) {
                return;
            }
            files.button.popdown();
            files.end_review();
            files.find.locate_reference(change);
        });
        row.track("change", &jump);
        controls.append(&jump);
        let note = self.note_button(&file.path);
        row.track("note", &note);
        controls.append(&note);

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
            if !files.browsing() || !button.is_ancestor(&files.list) {
                return;
            }
            let reviewed = button.is_active();
            files.index.borrow_mut().files[i].reviewed = reviewed;
            files.reconcile_review();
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
        row.track("mark", &mark);
        controls.append(&mark);
        controls
    }

    fn populate(self: &Rc<Self>) {
        self.clear();
        if self.scope.selected() == TIMELINE {
            self.populate_timeline();
            return;
        }
        let index = self.index.borrow();
        let matches = self.matches(&index);
        let mut count = matches.len();
        if self.scope.selected() == NOTED {
            // Retain detached notes for copying/deletion, without reusing
            // an unrelated mention or offering a preview of a missing row.
            let query = self.note_filter.text().trim().to_lowercase();
            for note in &self.notes.borrow().0 {
                if index.version(&note.path).is_none() && note.matches(&query) {
                    let row = FileRow::new(&note.path);
                    let name = chrome_label(&format!("记录已移出 · {}", note.path));
                    name.set_wrap(false);
                    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                    name.set_tooltip_text(Some(&note.path));
                    row.root.append(&name);
                    row.root.append(&self.note_button(&note.path));
                    self.list.append(&row.root);
                    self.rendered.borrow_mut().push(row);
                    count += 1;
                }
            }
        }
        for i in matches.into_iter().take(PAGE) {
            let file = &index.files[i];
            let mut row = FileRow::new(&file.path);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let check = gtk::CheckButton::new();
            check.set_active(self.selection.borrow().position(&file.path).is_some());
            check.set_tooltip_text(Some("选中后锁定当前引用，取消勾选可换到其他位置"));
            check.update_property(&[gtk::accessible::Property::Label(&format!(
                "选择 {}",
                file.path
            ))]);
            row.track("select", &check);
            title.append(&check);
            let name = chrome_label(&format!("{}{}", file.path, file.current().location));
            name.set_wrap(false);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_tooltip_text(Some(&format!("{}{}", file.path, file.current().location)));
            title.append(&name);
            info.append(&title);
            if let Some(change) = file.newest_change {
                info.append(&self.review_controls(i, file, change, &mut row));
            }
            if file.mentions.len() > 1 {
                let picker = self.picker(i, file, &name, &mut row);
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
                if !files.browsing() || !check.is_ancestor(&files.list) {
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
            row.root.append(&info);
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
                    if !files.browsing() || !button.is_ancestor(&files.list) {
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
                        _ => {
                            files.end_review();
                            files.find.locate_reference(file.current().message);
                        }
                    }
                });
                row.track(label, &button);
                row.root.append(&button);
            }
            self.list.append(&row.root);
            self.rendered.borrow_mut().push(row);
        }
        let mut status = if self.scope.selected() == NOTED {
            if self.notes.borrow().0.is_empty() {
                "尚无批注。请在变更记录里选择批注。".to_owned()
            } else if count == 0 {
                "没有匹配的批注或路径".to_owned()
            } else {
                format!("匹配 {count} 个已批注文件")
            }
        } else if index.files.is_empty() {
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
        self.update_notes();
        self.update_actions();
    }
}

// The popover has its own frame clock. Its animated viewport can still
// be moving after a focused button first becomes visible.
#[cfg(test)]
fn wait_for_layout(widget: &impl IsA<gtk::Widget>, ready: impl Fn() -> bool) {
    use std::time::{Duration, Instant};
    let frames = Rc::new(std::cell::Cell::new(0));
    let count = frames.clone();
    let callback = widget.add_tick_callback(move |_, _| {
        count.set(count.get() + 1);
        gtk::glib::ControlFlow::Continue
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut since = 0;
    while Instant::now() < deadline {
        gtk::glib::MainContext::default()
            .block_on(gtk::glib::timeout_future(Duration::from_millis(16)));
        if !ready() {
            since = frames.get();
        } else if frames.get() >= since + 4 {
            break;
        }
    }
    callback.remove();
    assert!(frames.get() >= since + 4, "GTK menu did not settle");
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
    fn checklist_uses_only_relative_change_paths_and_verified_notes_as_literal_code() {
        let mut notes = Notes::default();
        assert!(notes.checklist(&Index::default()).is_none());
        let mut index = Index::from_mentions(
            Path::new(ROOT),
            [
                (2, "a.rs:9:2", false),
                (3, "mention.md", false),
                (7, "``b`.rs`", true),
                (5, "/nonexistent/project/a.rs:1", true),
                (4, "gone.rs", true),
            ]
            .into_iter(),
        );
        index
            .versions
            .extend([(4, [4; 32]), (5, [5; 32]), (7, [7; 32])]);
        index.files[0].reviewed = true;
        for (path, text) in [
            ("gone.rs", "detached secret"),
            ("``b`.rs`", "expired secret"),
            (
                "a.rs",
                "测试\r\n```\r![x](https://example.org/p)\n\n- [x] injected\n<img src=x>",
            ),
        ] {
            assert!(notes.save(&index, path, index.version(path).unwrap(), text));
        }
        index.versions.insert(7, [8; 32]);
        index.files.pop();
        // Recheck at export even before a UI reconciliation has run.
        let expected = concat!(
            "### 审查清单 · 已阅 1/2\n\n- [x] `a.rs`\n\n",
            "      测试\n      ```\n      ![x](https://example.org/p)\n      \n",
            "      - [x] injected\n      <img src=x>\n\n",
            "- [ ] ``` ``b`.rs` ```\n\n已跳过 2 条待核对批注。"
        );
        assert_eq!(notes.checklist(&index).unwrap(), expected);
        assert_eq!(index.progress(), (1, 2));
        assert_eq!(notes.0.len(), 3);
    }

    #[test]
    fn notes_are_ordered_bounded_and_cannot_silently_follow_a_replaced_patch() {
        let paths: Vec<_> = (0..=MAX_NOTES).map(|i| format!("src/文件{i}.rs")).collect();
        let mut index = Index::from_mentions(
            Path::new(ROOT),
            paths
                .iter()
                .map(|p| (8, p.as_str(), true))
                .chain([(12, "plain.rs", false)]),
        );
        index.versions.insert(8, [1; 32]);
        let mut notes = Notes::default();
        let version = index.version(&paths[0]).unwrap();
        assert!(!notes.save(&index, "plain.rs", version, "plain"));
        assert!(!notes.save(&index, &paths[0], version, "   \n"));
        assert!(!notes.save(&index, &paths[0], version, &"字".repeat(MAX_NOTE_CHARS + 1)));
        for path in paths.iter().take(MAX_NOTES).rev() {
            assert!(notes.save(&index, path, version, "检查\n多行"));
        }
        assert!(!notes.save(&index, &paths[MAX_NOTES], version, "overflow"));
        assert!(notes.save(&index, &paths[0], version, &"字".repeat(MAX_NOTE_CHARS)));
        let text = notes.draft(&index);
        assert!(text.starts_with(&format!("{FOLLOW_UP}\n\n- src/文件31.rs\n  检查\n  多行")));
        assert!(text.ends_with(&"字".repeat(MAX_NOTE_CHARS)));
        index.versions.insert(8, [2; 32]);
        assert!(notes.draft(&index).is_empty());
        assert!(!notes.save(&index, &paths[0], version, "new"));
        notes.reconcile(&index);
        index.versions.insert(8, [1; 32]);
        notes.reconcile(&index);
        assert!(notes.draft(&index).is_empty());
        assert!(notes.save(&index, &paths[0], version, "已核对"));
        assert_eq!(
            notes.draft(&index),
            format!("{FOLLOW_UP}\n\n- src/文件0.rs\n  已核对")
        );
    }

    fn refresh_preserves_file_focus(menu: &Rc<FileMenu>, apply: impl Fn(&[Entry])) {
        let change = |id| Entry {
            id,
            kind: "activity".into(),
            item_type: "fileChange".into(),
            status: "completed".into(),
            text: "更新".into(),
            details: "+ row".into(),
            paths: vec![format!("src/item-{id}.rs:7")],
        };
        let mut entries = (10..36).map(change).collect::<Vec<_>>();
        apply(&entries);
        menu.scope.set_selected(PENDING);
        wait_for_layout(&menu.scroll, || menu.scroll.height() > 0);
        let mark = || {
            let rows = menu.rendered.borrow();
            let row = rows.iter().find(|r| r.path == "src/item-23.rs").unwrap();
            row.controls
                .iter()
                .find(|(key, _)| *key == "mark")
                .unwrap()
                .1
                .clone()
                .downcast::<gtk::ToggleButton>()
                .unwrap()
        };
        let y = || mark().compute_bounds(&menu.scroll).unwrap().y();
        // Refresh immediately after keyboard focus starts its scroll, then
        // refresh once more after the animated adjustment has settled.
        assert!(mark().grab_focus());
        entries.push(change(36));
        apply(&entries);
        let retired = mark();
        let previous = std::cell::Cell::new(-1.0);
        wait_for_layout(&menu.scroll, || {
            let scroll = menu.scroll.vadjustment().value();
            previous.replace(scroll) == scroll
                && retired.has_focus()
                && menu.scroll.vadjustment().value() > 0.0
                && y() + retired.height() as f32 <= menu.scroll.height() as f32
        });
        assert!(retired.has_focus());
        let before = y();
        assert!(menu.scroll.vadjustment().value() > 0.0);
        assert!(before >= 0.0 && before + retired.height() as f32 <= menu.scroll.height() as f32);
        entries.push(change(37));
        apply(&entries);
        wait_for_layout(&menu.scroll, || {
            mark().has_focus() && (y() - before).abs() < 2.0
        });
        assert!(mark().has_focus());
        assert!((y() - before).abs() < 2.0, "before={before}, after={}", y());
        retired.set_active(true);
        assert!(!mark().is_active());
        entries[13].details.push_str("\n+ replacement");
        apply(&entries);
        wait_for_layout(&menu.scroll, || menu.scope.focus_child().is_some());
        assert!(menu.scope.focus_child().is_some());
        assert!(!mark().is_active());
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
        outer.insert_child_after(menu.review_row(), Some(&header));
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
        // Notes follow the change, independently of an older or later pick.
        menu.filter.set_text("a.rs");
        menu.scope.set_selected(CHANGES);
        picker().2.emit_clicked();
        check().set_active(true);
        let picked = menu.selection.borrow().draft(false);
        let annotate = || {
            review()
                .0
                .next_sibling()
                .and_downcast::<gtk::Button>()
                .unwrap()
        };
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
        let input = || menu.editing.borrow().as_ref().unwrap().input.buffer();
        let follow = || {
            menu.note_bar
                .last_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
        };
        let inactive = action(2);
        annotate().emit_clicked();
        inactive.emit_clicked();
        assert!(!menu.has_notes());
        assert!(!save().is_sensitive());
        input().set_text(&"测".repeat(MAX_NOTE_CHARS + 1));
        menu.button.popdown();
        assert!(menu.has_notes());
        menu.button.popup();
        assert!(!save().is_sensitive());
        input().set_text("第一行\n第二行");
        assert!(save().is_sensitive());
        save().emit_clicked();
        assert!(menu.editing.borrow().is_none());
        assert!(menu.has_notes());
        let base = text().to_string();
        let copy = || {
            menu.checklist
                .first_child()
                .and_downcast::<gtk::Button>()
                .unwrap()
        };
        let clipboard = window.clipboard();
        let read = || {
            gtk::glib::MainContext::default()
                .block_on(clipboard.read_text_future())
                .unwrap()
                .unwrap()
        };
        clipboard.set_text("existing");
        let detached_copy = copy();
        review().1.set_active(true);
        detached_copy.emit_clicked();
        assert_eq!(read(), "existing");
        let old_follow = follow();
        menu.filter.set_text("other");
        menu.scope.set_selected(NOTED);
        assert_eq!(annotate().label().as_deref(), Some("已批注"));
        assert!(!menu.filter.is_sensitive());
        menu.note_filter.set_text("第二行");
        assert!(menu.list.first_child().is_some());
        menu.note_filter.set_text("A.RS");
        assert!(menu.list.first_child().is_some());
        menu.note_filter.set_text("non-matching");
        assert!(menu.list.first_child().is_none());
        copy().emit_clicked();
        let report = read();
        assert!(report.contains("已阅 1/2"));
        assert!(report.contains("- [x] `a.rs`\n\n      第一行\n      第二行"));
        assert!(report.contains("- [ ] `older.rs`"));
        assert!(!report.contains(ROOT) && !report.contains("related.md"));
        assert_eq!(menu.selection.borrow().draft(false), picked);
        assert_eq!(menu.filter.text(), "other");
        assert_eq!(menu.index.borrow().progress(), (1, 2));
        assert_eq!(menu.notes.borrow().0.len(), 1);
        assert!(menu.button.is_active());
        menu.note_filter.set_text("");
        old_follow.emit_clicked();
        assert_eq!(text(), base);
        editor.set_editable(false);
        assert!(!follow().is_sensitive());
        editor.set_editable(true);
        follow().emit_clicked();
        assert_eq!(
            text(),
            format!("{base}\n\n{FOLLOW_UP}\n\n- a.rs\n  第一行\n  第二行")
        );
        assert_eq!(menu.selection.borrow().draft(false), picked);
        buffer.undo();
        assert_eq!(text(), base);
        menu.button.popup();
        annotate().emit_clicked();
        let old_input = input();
        old_input.set_text("重新编辑");
        let stale_save = save();
        entries[2].details.push_str("\n+ new");
        apply(&entries);
        assert_eq!(input(), old_input);
        stale_save.emit_clicked();
        assert!(menu.editing.borrow().is_some());
        assert!(!follow().is_sensitive());
        save().emit_clicked();
        assert_eq!(menu.notes.borrow().get("a.rs").unwrap().text, "重新编辑");
        assert!(follow().is_sensitive());
        buffer.set_text(&"x".repeat(128 * 1024));
        follow().emit_clicked();
        assert_eq!(text().len(), 128 * 1024);
        assert!(overflow.is_visible());
        assert_eq!(menu.notes.borrow().0.len(), 1);
        buffer.set_text(&base);
        menu.button.popdown();
        let removed = entries.remove(2);
        apply(&entries);
        menu.button.popup();
        assert!(!follow().is_sensitive());
        menu.note_filter.set_text("重新编辑");
        copy().emit_clicked();
        let report = read();
        assert!(report.contains("跳过 1 条") && !report.contains("重新编辑"));
        assert!(!report.contains("a.rs"));
        menu.list
            .first_child()
            .unwrap()
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        assert!(!save().is_sensitive());
        assert_eq!(
            input().text(&input().start_iter(), &input().end_iter(), true),
            "重新编辑"
        );
        entries.insert(2, removed);
        apply(&entries);
        assert!(save().is_sensitive());
        let remove = menu
            .editing
            .borrow()
            .as_ref()
            .unwrap()
            .buttons
            .first_child()
            .unwrap()
            .next_sibling()
            .and_downcast::<gtk::Button>()
            .unwrap();
        remove.emit_clicked();
        assert!(!menu.has_notes());
        assert!(menu.notes.borrow().0.is_empty());
        assert!(menu.list.first_child().is_none());
        menu.filter.set_text("a.rs");
        menu.scope.set_selected(CHANGES);
        annotate().emit_clicked();
        input().set_text("private");
        save().emit_clicked();
        let detached = follow();
        annotate().emit_clicked();
        let stale_save = save();
        menu.reset();
        menu.button.popup();
        detached.emit_clicked();
        stale_save.emit_clicked();
        assert!(!menu.has_notes());
        assert!(menu.notes.borrow().0.is_empty() && menu.editing.borrow().is_none());
        assert!(menu.note_filter.text().is_empty());
        assert_eq!(text(), base);
        assert_eq!(opened.borrow().len(), 2);
        refresh_preserves_file_focus(&menu, apply);
        review::check_review(&menu, apply);
        review::check_review_note(&menu, apply);
        review_cache::tests::check_switch(&menu, apply);
        timeline_view::check_timeline(&menu, apply, &expanded);
        assert_eq!(text(), base);
        assert_eq!(opened.borrow().len(), 2);
        window.close();
    }
}
