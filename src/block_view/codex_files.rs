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
struct File {
    path: String,
    location: String,
    message: u64,
    change: bool,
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
        for (message, raw, change) in mentions {
            let Some((path, location)) = relative(project, raw) else {
                continue;
            };
            if let Some(&i) = positions.get(&path) {
                let file = &mut index.files[i];
                file.change |= change;
                if file.location.is_empty() {
                    file.location = location;
                }
            } else if index.files.len() < MAX_FILES {
                positions.insert(path.clone(), index.files.len());
                index.files.push(File {
                    path,
                    location,
                    message,
                    change,
                });
            } else {
                index.truncated = true;
            }
        }
        index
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
        let index = Index::collect(&self.project, &self.find.rows.borrow());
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
            let name = chrome_label(&file.path);
            name.set_wrap(false);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_tooltip_text(Some(&format!("{}{}", file.path, file.location)));
            row.append(&name);
            if file.change {
                let badge = gtk::Label::new(Some("fileChange"));
                badge.add_css_class("codex-badge");
                badge.set_tooltip_text(Some("来自 fileChange 操作，未核实磁盘状态"));
                row.append(&badge);
            }
            for (label, tip) in [
                ("预览", "确认后预览本地文件"),
                ("插入", "将相对路径追加到草稿"),
                ("定位", "跳到最后提到此文件的消息"),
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
                            let path = files
                                .project
                                .join(format!("{}{}", file.path, file.location));
                            if let Some(path) = path.to_str() {
                                (files.preview)(files.button.upcast_ref(), path);
                            }
                        }
                        "插入" => {
                            append_draft_text(&files.editor, &files.overflow, &file.path, false)
                        }
                        _ => files.find.locate_reference(file.message),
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
        assert_eq!(
            index.files[0],
            File {
                path: "a.rs".into(),
                location: ":5:4".into(),
                message: 3,
                change: true
            }
        );
        assert_eq!(index.files[1].path, "b.md");
        assert!(!index.files[1].change);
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
        action(0).emit_clicked();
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
        assert_eq!(opened.borrow().len(), 1);
        window.close();
    }
}
