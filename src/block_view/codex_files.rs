//! An in-memory view of loaded conversation references. Resolving a reference
//! here is lexical only. Only an explicit preview may ask to read a file.
use super::{
    append_draft_text, chrome_label, find::MessageFind, gtk, NativePreview, RenderedEntry,
};
use crate::local_reference;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

const MAX_FILES: usize = 256;
const PAGE: usize = 48;

#[derive(Debug, PartialEq, Eq)]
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
    change: bool,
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
        Self::from_mentions(project, mentions)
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
                    change: false,
                });
                i
            };
            let file = &mut index.files[i];
            file.change |= change;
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
            .filter_map(|f| f.selected.map(|id| (f.path.as_str(), id)))
            .collect();
        for file in &mut self.files {
            file.selected = choices
                .get(file.path.as_str())
                .copied()
                .filter(|id| file.mentions.iter().any(|m| m.message == *id));
        }
    }
}

pub(super) struct FileMenu {
    project: PathBuf,
    find: Rc<MessageFind>,
    preview: NativePreview,
    editor: gtk::TextView,
    overflow: gtk::Label,
    button: gtk::MenuButton,
    filter: gtk::SearchEntry,
    summary: gtk::Label,
    list: gtk::Box,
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
        body.append(&filter);
        let summary = chrome_label("");
        summary.set_accessible_role(gtk::AccessibleRole::Status);
        body.append(&summary);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(300)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        body.append(&scroll);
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
            list,
            index: RefCell::default(),
        });
        let weak = Rc::downgrade(&files);
        popup.connect_show(move |_| {
            let Some(files) = weak.upgrade() else { return };
            files.update();
            files.filter.grab_focus();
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
        files
    }

    pub(super) fn reset(&self) {
        self.button.popdown();
        self.index.take();
        self.filter.set_text("");
        self.clear();
    }

    pub(super) fn refresh(self: &Rc<Self>) {
        if self.button.is_active() {
            self.update();
        }
    }

    fn update(self: &Rc<Self>) {
        let mut index = Index::collect(&self.project, &self.find.rows.borrow());
        index.restore_choices(&self.index.borrow());
        if *self.index.borrow() != index || self.summary.text().is_empty() {
            *self.index.borrow_mut() = index;
            self.populate();
        }
    }

    fn clear(&self) {
        self.summary.set_text("");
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
                let mut index = files.index.borrow_mut();
                if let Some(file) = index.files.get_mut(i) {
                    file.step(delta);
                    show(file);
                }
            });
        }
        picker
    }

    fn populate(self: &Rc<Self>) {
        self.clear();
        let index = self.index.borrow();
        let query = self.filter.text().trim().to_lowercase();
        let mut count = 0;
        for (i, file) in index.files.iter().enumerate() {
            if !query.is_empty() && !file.path.to_lowercase().contains(&query) {
                continue;
            }
            count += 1;
            if count > PAGE {
                continue;
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let name = chrome_label(&file.path);
            name.set_wrap(false);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_tooltip_text(Some(&format!("{}{}", file.path, file.current().location)));
            title.append(&name);
            if file.change {
                let badge = gtk::Label::new(Some("fileChange"));
                badge.add_css_class("codex-badge");
                badge.set_tooltip_text(Some("来自 fileChange 操作，未核实磁盘状态"));
                title.append(&badge);
            }
            info.append(&title);
            if file.mentions.len() > 1 {
                info.append(&self.picker(i, file, &name));
            }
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
                            append_draft_text(&files.editor, &files.overflow, &file.path, false)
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
        } else if count == 0 {
            "没有匹配的路径，请调整筛选条件".to_owned()
        } else if count > PAGE {
            format!("匹配 {count} 个，仅显示前 {PAGE} 个，请缩小范围")
        } else {
            format!("共 {count} 个文件引用 · 最近提及优先")
        };
        if index.truncated {
            status.push_str(&format!(" · 最近 {MAX_FILES} 个文件"));
        }
        self.summary.set_text(&status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::codex_ide::Entry;
    use std::collections::HashSet;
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
        assert!(file.change);
        assert_eq!(file.mentions.len(), 3);
        assert_eq!(file.mentions[0].location, ":1");
        assert_eq!(file.mentions[1].location, ":5:4");
        assert_eq!(file.current().message, 3);
        assert!(file.current().location.is_empty());
        assert_eq!(index.files[1].path, "b.md");
        assert!(!index.files[1].change);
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
        assert!(a.change && a.current().location.is_empty());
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
        assert!(menu.index.borrow().files[1].change);
        assert!(!menu.index.borrow().files[0].change);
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
        assert_eq!(info().first_child(), info().last_child()); // one mention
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
        menu.reset();
        apply(&[]);
        menu.button.popup();
        assert!(menu.filter.text().is_empty());
        assert!(menu.summary.text().contains("还没有"));
        assert_eq!(opened.borrow().len(), 2);
        window.close();
    }
}
