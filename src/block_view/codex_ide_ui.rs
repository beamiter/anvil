//! A project-scoped native Codex app-server conversation, independent of terminal input.
use crate::codex_presentation::can_send;
use crate::preview_syntax::{
    parse_markdown_blocks, parse_markdown_inlines, tokenize_line_stateful, Language, LineLexState,
    MdBlock, MdInline,
};
use gtk::glib;
use gtk::prelude::*;
use jterm_core::codex_ide::{Approval, Client, Entry, ModelOption};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

#[path = "codex_drafts.rs"]
mod drafts;
#[path = "codex_find.rs"]
mod find;

pub(super) fn install(root: &gtk::Box, initial_directory: Option<&str>) {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.set_halign(gtk::Align::End);
    let launch = gtk::Button::with_label("Codex IDE…");
    launch.set_tooltip_text(Some("选择项目目录，打开原生 Codex 对话"));
    bar.append(&launch);
    root.prepend(&bar);
    let initial = initial_directory.map(PathBuf::from);
    launch.connect_clicked(move |launch| choose_project(launch.upcast_ref(), initial.as_deref()));
}

fn choose_project(origin: &gtk::Widget, initial: Option<&Path>) {
    let dialog = gtk::Window::builder()
        .title("Codex IDE · 选择项目")
        .modal(true)
        .default_width(620)
        .build();
    dialog.add_css_class("codex-surface");
    if let Some(parent) = origin.root().and_downcast::<gtk::Window>() {
        dialog.set_transient_for(Some(&parent));
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    dialog.set_child(Some(&content));
    content.set_spacing(10);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.append(&chrome_label("选择本机项目目录，或粘贴绝对路径。"));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_text(
        &initial
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
            .display()
            .to_string(),
    );
    let browse = gtk::Button::with_label("选择文件夹…");
    row.append(&entry);
    row.append(&browse);
    content.append(&row);
    let message = chrome_label("");
    message.add_css_class("error");
    content.append(&message);
    {
        let dialog = dialog.downgrade();
        let entry = entry.downgrade();
        let message = message.clone();
        browse.connect_clicked(move |_| {
            let (Some(dialog), Some(entry)) = (dialog.upgrade(), entry.upgrade()) else {
                return;
            };
            let chooser = gtk::FileDialog::builder()
                .title("选择本机项目目录")
                .accept_label("选择项目")
                .modal(true)
                .build();
            let path = PathBuf::from(entry.text().as_str());
            if path.is_dir() {
                chooser.set_initial_folder(Some(&gtk::gio::File::for_path(path)));
            }
            let message = message.clone();
            chooser.select_folder(
                Some(&dialog),
                None::<&gtk::gio::Cancellable>,
                move |result| match result {
                    Ok(folder) => {
                        if let Some(path) = folder.path() {
                            entry.set_text(&path.display().to_string());
                        }
                    }
                    Err(error)
                        if error.matches(gtk::DialogError::Dismissed)
                            || error.matches(gtk::DialogError::Cancelled) => {}
                    Err(error) => {
                        message.set_text(&format!("文件夹选择器不可用，请直接输入目录：{error}"))
                    }
                },
            );
        });
    }
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("取消");
    let accept = gtk::Button::with_label("打开项目");
    accept.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&accept);
    content.append(&buttons);
    dialog.set_default_widget(Some(&accept));
    entry.set_activates_default(true);
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let origin = origin.downgrade();
    let weak = dialog.downgrade();
    accept.connect_clicked(move |_| {
        let raw = PathBuf::from(entry.text().as_str().trim());
        if !raw.is_absolute() || !raw.is_dir() {
            message.set_text("请输入存在的本机绝对目录路径。");
            return;
        }
        let Ok(path) = raw.canonicalize() else {
            message.set_text("无法解析该项目目录路径。");
            return;
        };
        if path.parent().is_none() {
            message.set_text("不能直接以文件系统根目录作为项目目录。");
            return;
        }
        if let Some(origin) = origin.upgrade() {
            confirm_project(path, &origin);
        }
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    dialog.present();
}

fn confirm_project(path: PathBuf, origin: &gtk::Widget) {
    let confirmation = gtk::AlertDialog::builder()
        .message("在所选项目内启动 Codex IDE？")
        .detail(format!("项目：{}\n\nCodex 可以读取并修改此项目内的文件（workspace-write）。需要授权的操作会逐次请求批准（on-request）。关闭 IDE 窗口结束独立服务。", path.display()))
        .buttons(["取消", "启动 Codex"])
        .cancel_button(0)
        .default_button(0)
        .modal(true)
        .build();
    let parent = origin.root().and_downcast::<gtk::Window>();
    confirmation.choose(
        parent.as_ref(),
        None::<&gtk::gio::Cancellable>,
        move |answer| {
            if matches!(answer, Ok(1)) {
                open(path);
            }
        },
    );
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_selectable(true);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_width_chars(1);
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label
}

fn chrome_label(text: &str) -> gtk::Label {
    let label = label(text);
    label.set_selectable(false);
    label
}

fn inline_pango(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    for span in parse_markdown_inlines(text) {
        match span {
            MdInline::Plain(s) => out.push_str(&glib::markup_escape_text(&s)),
            MdInline::Bold(s) => {
                out.push_str("<b>");
                out.push_str(&glib::markup_escape_text(&s));
                out.push_str("</b>");
            }
            MdInline::Italic(s) => {
                out.push_str("<i>");
                out.push_str(&glib::markup_escape_text(&s));
                out.push_str("</i>");
            }
            MdInline::Code(s) => {
                out.push_str("<tt>");
                out.push_str(&glib::markup_escape_text(&s));
                out.push_str("</tt>");
            }
            MdInline::Strike(s) => {
                out.push_str("<s>");
                out.push_str(&glib::markup_escape_text(&s));
                out.push_str("</s>");
            }
        }
    }
    out
}

fn highlight_code_pango(code: &str, lang: Language) -> String {
    if lang == Language::Plain || code.len() > 64 * 1024 {
        return glib::markup_escape_text(code).to_string();
    }
    let mut out = String::with_capacity(code.len() + 128);
    let mut state = LineLexState::default();
    for (idx, line) in code.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let spans = tokenize_line_stateful(line, lang, &mut state);
        let mut cursor = 0usize;
        for span in spans {
            if span.range.start > cursor {
                out.push_str(&glib::markup_escape_text(&line[cursor..span.range.start]));
            }
            let [r, g, b] = span.kind.rgb_for_theme(false);
            out.push_str(&format!("<span foreground=\"#{r:02x}{g:02x}{b:02x}\">"));
            out.push_str(&glib::markup_escape_text(&line[span.range.clone()]));
            out.push_str("</span>");
            cursor = span.range.end;
        }
        if cursor < line.len() {
            out.push_str(&glib::markup_escape_text(&line[cursor..]));
        }
    }
    out
}

fn render_markdown_into(container: &gtk::Box, source: &str) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let blocks = parse_markdown_blocks(source);
    if blocks.is_empty() {
        container.append(&label(source));
        return;
    }
    for block in blocks {
        match block {
            MdBlock::Heading { level, text } => {
                let lbl = label("");
                let size = match level {
                    1 => "x-large",
                    2 => "large",
                    _ => "medium",
                };
                lbl.set_markup(&format!(
                    "<span size=\"{size}\"><b>{}</b></span>",
                    inline_pango(&text)
                ));
                container.append(&lbl);
            }
            MdBlock::Paragraph(text) => {
                let lbl = label("");
                lbl.set_markup(&inline_pango(&text));
                container.append(&lbl);
            }
            MdBlock::Bullet(text) => {
                let lbl = label("");
                lbl.set_markup(&format!("• {}", inline_pango(&text)));
                lbl.set_margin_start(8);
                container.append(&lbl);
            }
            MdBlock::Task { checked, text } => {
                let lbl = label("");
                let mark = if checked { "☑" } else { "☐" };
                lbl.set_markup(&format!("{mark} {}", inline_pango(&text)));
                lbl.set_margin_start(8);
                container.append(&lbl);
            }
            MdBlock::Ordered { marker, text } => {
                let lbl = label("");
                lbl.set_markup(&format!(
                    "{} {}",
                    glib::markup_escape_text(&marker),
                    inline_pango(&text)
                ));
                lbl.set_margin_start(8);
                container.append(&lbl);
            }
            MdBlock::Quote(text) => {
                let quote = gtk::Box::new(gtk::Orientation::Vertical, 2);
                quote.add_css_class("codex-quote");
                let lbl = label("");
                lbl.set_markup(&inline_pango(&text));
                quote.append(&lbl);
                container.append(&quote);
            }
            MdBlock::Code { lang, code } => {
                let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
                card.add_css_class("codex-code-block");
                let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let badge = chrome_label(if lang.is_empty() { "code" } else { &lang });
                badge.add_css_class("dim-label");
                let copy = gtk::Button::with_label("复制代码");
                copy.add_css_class("codex-chip");
                let code_copy = code.clone();
                copy.connect_clicked(move |button| {
                    button.clipboard().set_text(&code_copy);
                });
                header.append(&badge);
                header.append(&copy);
                card.append(&header);
                let code_lbl = label("");
                code_lbl.add_css_class("monospace");
                let detected = Language::from_fence_tag(&lang).unwrap_or(Language::Plain);
                code_lbl.set_markup(&highlight_code_pango(&code, detected));
                card.append(&code_lbl);
                container.append(&card);
            }
            MdBlock::Table { headers, rows } => {
                let mut lines = Vec::with_capacity(rows.len() + 2);
                lines.push(headers.join(" | "));
                lines.push(
                    headers
                        .iter()
                        .map(|_| "---")
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
                for row in rows {
                    lines.push(row.join(" | "));
                }
                let tbl = label(&lines.join("\n"));
                tbl.add_css_class("monospace");
                container.append(&tbl);
            }
            MdBlock::Rule => {
                container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
        }
    }
}

fn diff_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    for (idx, line) in text.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let escaped = glib::markup_escape_text(line);
        if line.starts_with("+++ ") || line.starts_with("--- ") {
            out.push_str("<b>");
            out.push_str(&escaped);
            out.push_str("</b>");
        } else if line.starts_with("@@") {
            out.push_str("<span foreground=\"#60a5fa\">");
            out.push_str(&escaped);
            out.push_str("</span>");
        } else if line.starts_with('+') && !line.starts_with("+++") {
            out.push_str("<span foreground=\"#4ade80\">");
            out.push_str(&escaped);
            out.push_str("</span>");
        } else if line.starts_with('-') && !line.starts_with("---") {
            out.push_str("<span foreground=\"#f87171\">");
            out.push_str(&escaped);
            out.push_str("</span>");
        } else {
            out.push_str(&escaped);
        }
    }
    out
}

fn set_activity_text(target: &gtk::Label, text: &str) {
    let looks_diff = text.lines().any(|l| {
        l.starts_with("--- ")
            || l.starts_with("@@")
            || (l.starts_with('+') && !l.starts_with("+++"))
    });
    if looks_diff {
        target.set_markup(&diff_markup(text));
    } else {
        target.set_text(text);
    }
}

fn format_approval(approval: &Approval) -> String {
    let mut parts = Vec::new();
    if !approval.summary.is_empty() {
        parts.push(approval.summary.clone());
    }
    if !approval.cwd.is_empty() {
        parts.push(format!("目录：{}", approval.cwd));
    }
    if !approval.command.is_empty() {
        parts.push(format!("$ {}", approval.command));
    }
    if !approval.diff.is_empty() {
        parts.push(approval.diff.clone());
    }
    if parts.is_empty() {
        format!("{}\n{}", approval.kind, approval.text)
    } else {
        parts.join("\n\n")
    }
}

type NativePreview = Rc<dyn Fn(&gtk::Widget, &str)>;

struct RenderedEntry {
    id: u64,
    root: gtk::Widget,
    question: Option<gtk::Label>,
    kind: String,
    item_type: String,
    text: String,
    details: String,
    paths: Vec<String>,
    source_paths: Vec<String>,
    raw_text: Rc<RefCell<String>>,
    body_label: Option<gtk::Label>,
    body_box: Option<gtk::Box>,
    caption: Option<gtk::Label>,
    fold: Option<(gtk::Expander, glib::SignalHandlerId)>,
    hit: Option<find::Hit>,
}

fn collect_paths(entry: &Entry) -> Vec<String> {
    let mut paths = entry.paths.clone();
    for link in crate::codex_conversation::links(&format!("{}\n{}", entry.text, entry.details)) {
        if !paths.contains(&link.target) {
            paths.push(link.target);
        }
    }
    paths.truncate(16);
    paths
}

fn append_entry(
    document: &gtk::Box,
    entry: &Entry,
    expanded: &Rc<RefCell<HashSet<u64>>>,
    preview: &NativePreview,
    project: &Path,
) -> RenderedEntry {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if entry.kind == "user" {
        content.add_css_class("codex-user");
        content.set_halign(gtk::Align::End);
    } else if entry.kind == "activity" {
        content.add_css_class("codex-details");
    }
    let raw_text = Rc::new(RefCell::new(entry.text.clone()));
    let mut body_label = None;
    let mut body_box = None;
    let mut question = None;

    if entry.kind != "activity" {
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let role_text = match entry.kind.as_str() {
            "user" => "你",
            "assistant" if entry.item_type == "plan" => "Codex · 计划",
            "assistant" => "Codex",
            _ => "状态",
        };
        let role = chrome_label(role_text);
        role.add_css_class("heading");
        header.append(&role);
        if entry.kind == "user" && entry.id != 0 {
            question = Some(role);
        }
        if entry.kind == "assistant" {
            let copy = gtk::Button::with_label("复制");
            copy.add_css_class("codex-chip");
            copy.set_tooltip_text(Some("复制本条完整回复"));
            let copy_src = raw_text.clone();
            copy.connect_clicked(move |button| {
                button.clipboard().set_text(&copy_src.borrow());
            });
            header.append(&copy);
        }
        content.append(&header);
        if entry.kind == "assistant" {
            let md_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
            render_markdown_into(&md_box, &entry.text);
            content.append(&md_box);
            body_box = Some(md_box);
        } else {
            let lbl = label(&entry.text);
            content.append(&lbl);
            body_label = Some(lbl);
        }
    } else {
        let lbl = label("");
        lbl.add_css_class("monospace");
        set_activity_text(&lbl, &entry.details);
        content.append(&lbl);
        body_label = Some(lbl);
    }

    let paths = collect_paths(entry);
    if !paths.is_empty() {
        let chips = gtk::FlowBox::new();
        chips.set_selection_mode(gtk::SelectionMode::None);
        chips.set_homogeneous(false);
        chips.set_row_spacing(4);
        chips.set_column_spacing(6);
        chips.set_max_children_per_line(6);
        for raw_path in &paths {
            let resolved = if Path::new(raw_path).is_absolute() {
                raw_path.clone()
            } else {
                project.join(raw_path).to_string_lossy().into_owned()
            };
            let title = jterm_core::review_input::safe_inline_display(
                resolved.rsplit('/').next().unwrap_or(&resolved),
                64,
            );
            let preview_button = gtk::Button::with_label(&format!("↗ {title}"));
            preview_button.add_css_class("codex-chip");
            preview_button.set_halign(gtk::Align::Start);
            preview_button.set_tooltip_text(Some(&jterm_core::review_input::safe_inline_display(
                &resolved, 512,
            )));
            let open_preview = preview.clone();
            preview_button
                .connect_clicked(move |button| open_preview(button.upcast_ref(), &resolved));
            chips.insert(&preview_button, -1);
        }
        content.append(&chips);
    }

    let (caption, fold) = if entry.kind == "activity" {
        let fold = gtk::Expander::new(None);
        let caption_label = chrome_label(&entry.text);
        caption_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption_label.set_wrap(false);
        fold.set_label_widget(Some(&caption_label));
        fold.set_tooltip_text(Some(&entry.text));
        fold.set_child(Some(&content));
        fold.set_expanded(expanded.borrow().contains(&entry.id));
        let expanded = expanded.clone();
        let id = entry.id;
        let handler = fold.connect_expanded_notify(move |fold| {
            if fold.is_expanded() {
                expanded.borrow_mut().insert(id);
            } else {
                expanded.borrow_mut().remove(&id);
            }
        });
        document.append(&fold);
        (Some(caption_label), Some((fold, handler)))
    } else {
        document.append(&content);
        (None, None)
    };

    RenderedEntry {
        id: entry.id,
        root: fold
            .as_ref()
            .map(|(fold, _)| fold.clone().upcast())
            .unwrap_or_else(|| content.upcast()),
        question,
        source_paths: entry.paths.clone(),
        kind: entry.kind.clone(),
        item_type: entry.item_type.clone(),
        text: entry.text.clone(),
        details: entry.details.clone(),
        paths,
        raw_text,
        body_label,
        body_box,
        caption,
        fold,
        hit: None,
    }
}

type ClientLaunch = mpsc::Receiver<Result<Client, String>>;

fn spawn_client(project: PathBuf) -> ClientLaunch {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(Client::launch(&project));
    });
    rx
}

type ComposerDrafts = Rc<RefCell<drafts::Drafts<gtk::TextBuffer>>>;

fn shortcut_modifiers(mods: gtk::gdk::ModifierType) -> gtk::gdk::ModifierType {
    use gtk::gdk::ModifierType as Mods;
    mods & (Mods::CONTROL_MASK
        | Mods::META_MASK
        | Mods::SHIFT_MASK
        | Mods::ALT_MASK
        | Mods::SUPER_MASK
        | Mods::HYPER_MASK)
}

fn send_shortcut(key: gtk::gdk::Key, mods: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType as Mods};
    let held = shortcut_modifiers(mods);
    matches!(key, Key::Return | Key::KP_Enter)
        && (held == Mods::CONTROL_MASK || held == Mods::META_MASK)
}

fn latest_user_id(entries: &[Entry]) -> u64 {
    entries
        .iter()
        .filter(|e| e.kind == "user")
        .map(|e| e.id)
        .max()
        .unwrap_or(0)
}

fn rebuild_attachment_chips(bar: &gtk::FlowBox, drafts: &ComposerDrafts) {
    while let Some(child) = bar.first_child() {
        bar.remove(&child);
    }
    let generation = drafts.borrow().generation();
    let items = drafts.borrow().active.images.clone();
    bar.set_visible(!items.is_empty());
    for path in items {
        let name = path.rsplit('/').next().unwrap_or(&path);
        let chip = gtk::Button::with_label(&format!("▧ {name} ×"));
        chip.add_css_class("codex-chip");
        chip.set_tooltip_text(Some(&format!("移除附图：{path}")));
        let bar_weak = bar.downgrade();
        let drafts = drafts.clone();
        chip.connect_clicked(move |_| {
            if drafts.borrow().generation() != generation || drafts.borrow().sending() {
                return;
            }
            drafts.borrow_mut().active.images.retain(|p| p != &path);
            if let Some(bar) = bar_weak.upgrade() {
                rebuild_attachment_chips(&bar, &drafts);
            }
        });
        bar.insert(&chip, -1);
    }
}

type Decide = Rc<dyn Fn(u64, bool) -> bool>;

fn sync_decisions(
    controls: &gtk::Box,
    displayed: &Cell<Option<u64>>,
    token: Option<u64>,
    decide: &Decide,
) {
    if displayed.replace(token) == token {
        return;
    }
    // A keyboard activation may emit clicked after the next request arrives.
    // Retire both old buttons instead of retargeting an in-flight activation.
    while let Some(child) = controls.first_child() {
        controls.remove(&child);
    }
    let Some(token) = token else { return };
    controls.set_sensitive(true);
    for (label, class, allow) in [
        ("拒绝", "destructive-action", false),
        ("仅允许本次", "suggested-action", true),
    ] {
        let button = gtk::Button::with_label(label);
        button.add_css_class(class);
        let decide = decide.clone();
        button.connect_clicked(move |button| {
            let Some(parent) = button.parent() else {
                return;
            };
            if parent.is_sensitive() && decide(token, allow) {
                parent.set_sensitive(false);
            }
        });
        controls.append(&button);
    }
}

// Update streaming entries in place to preserve text selection.
fn update_entries(
    find: &Rc<find::MessageFind>,
    document: &gtk::Box,
    entries: &[Entry],
    switched: bool,
    expanded: &Rc<RefCell<HashSet<u64>>>,
    preview: &NativePreview,
    preview_project: &Path,
) {
    let mut current = find.rows.borrow_mut();
    let mut changed_layout = false;
    let incoming = !switched
        && entries.last().is_some_and(|new| {
            current.last().is_none_or(|old| {
                old.id != new.id
                    || old.text != new.text
                    || old.details != new.details
                    || old.source_paths != new.paths
            })
        });
    // Avoid scanning the full Markdown history for links on each new token.
    let same_prefix = !switched
        && current.len() <= entries.len()
        && current.iter().zip(entries).all(|(old, new)| {
            old.id == new.id
                && old.kind == new.kind
                && old.item_type == new.item_type
                && old.source_paths == new.paths
                && ((old.text == new.text && old.details == new.details)
                    || old.paths == collect_paths(new))
        });
    let anchor = if switched || same_prefix {
        None
    } else {
        find.anchor(&current)
    };
    if same_prefix {
        for (old, new) in current.iter_mut().zip(entries) {
            if old.text == new.text && old.details == new.details {
                continue;
            }
            if old.kind == "activity" {
                if old.text != new.text {
                    if let Some(cap) = &old.caption {
                        cap.set_text(&new.text);
                    }
                    if let Some((fold, _)) = &old.fold {
                        fold.set_tooltip_text(Some(&new.text));
                    }
                    old.text.clone_from(&new.text);
                }
                if old.details != new.details {
                    if let Some(lbl) = &old.body_label {
                        set_activity_text(lbl, &new.details);
                    }
                }
            } else if old.text != new.text {
                *old.raw_text.borrow_mut() = new.text.clone();
                if let Some(md_box) = &old.body_box {
                    render_markdown_into(md_box, &new.text);
                } else if let Some(lbl) = &old.body_label {
                    lbl.set_text(&new.text);
                }
                old.text.clone_from(&new.text);
            }
            if old.details != new.details {
                old.details.clone_from(&new.details);
            }
            find.index(old);
            changed_layout = true;
        }
    } else {
        while let Some(child) = document.first_child() {
            document.remove(&child);
        }
        current.clear();
        changed_layout = true;
    }
    // Appended messages keep the existing selection, folds and hit widgets.
    for entry in &entries[current.len()..] {
        let mut row = append_entry(document, entry, expanded, preview, preview_project);
        find.index(&mut row);
        current.push(row);
        changed_layout = true;
    }
    drop(current);
    if changed_layout {
        find.reconcile(incoming, anchor);
    }
}

fn open(project: PathBuf) {
    let window = gtk::Window::builder()
        .title(format!(
            "Codex IDE · {}",
            project
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("项目")
        ))
        .default_width(1080)
        .default_height(800)
        .build();
    window.add_css_class("codex-surface");

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
    outer.set_margin_start(16);
    outer.set_margin_end(16);
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    outer.set_hexpand(true);

    let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let heading = chrome_label(&format!("项目 · {}", project.display()));
    heading.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    heading.set_wrap(false);
    let token_badge = chrome_label("");
    token_badge.add_css_class("codex-badge");
    token_badge.set_hexpand(false);
    token_badge.set_visible(false);
    header_row.append(&heading);
    header_row.append(&token_badge);
    outer.append(&header_row);

    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    toolbar.add_css_class("codex-toolbar");
    let thread_filter = gtk::SearchEntry::new();
    thread_filter.set_placeholder_text(Some("筛选历史…"));
    thread_filter.set_width_chars(14);
    let threads = gtk::DropDown::from_strings(&["新对话"]);
    threads.set_hexpand(true);
    let refresh_threads = gtk::Button::with_label("刷新");
    refresh_threads.set_tooltip_text(Some("刷新当前项目的历史会话列表"));
    let new_thread = gtk::Button::with_label("新对话");
    new_thread.set_tooltip_text(Some("开启新的对话（Ctrl+N）"));
    let archive_thread = gtk::Button::with_label("归档");
    archive_thread.set_tooltip_text(Some("归档当前历史会话"));
    let model_drop = gtk::DropDown::from_strings(&[]);
    model_drop.set_visible(false);
    let effort_drop = gtk::DropDown::from_strings(&[]);
    effort_drop.set_visible(false);
    let interrupt = gtk::Button::with_label("中断");
    interrupt.set_tooltip_text(Some("中断当前正在执行的回合（Esc）"));
    let reconnect = gtk::Button::with_label("重连");
    reconnect.set_visible(false);
    toolbar.append(&thread_filter);
    toolbar.append(&threads);
    toolbar.append(&refresh_threads);
    toolbar.append(&new_thread);
    toolbar.append(&archive_thread);
    toolbar.append(&model_drop);
    toolbar.append(&effort_drop);
    toolbar.append(&interrupt);
    toolbar.append(&reconnect);
    outer.append(&toolbar);

    let status = chrome_label("正在启动 Codex…");
    status.set_accessible_role(gtk::AccessibleRole::Status);
    outer.append(&status);
    let reasoning_label = chrome_label("");
    reasoning_label.add_css_class("codex-reasoning");
    reasoning_label.set_visible(false);
    outer.append(&reasoning_label);
    let error = chrome_label("");
    error.add_css_class("error");
    error.set_visible(false);
    outer.append(&error);

    let plan_banner = label("");
    plan_banner.add_css_class("codex-plan");
    plan_banner.set_visible(false);
    outer.append(&plan_banner);

    let load_older = gtk::Button::with_label("加载更早的对话记录");
    load_older.add_css_class("codex-chip");
    load_older.set_halign(gtk::Align::Center);
    load_older.set_visible(false);
    outer.append(&load_older);

    let document = gtk::Box::new(gtk::Orientation::Vertical, 14);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_child(Some(&document));
    outer.append(&scroll);

    let approval_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    approval_box.add_css_class("codex-approval");
    let approval_title = chrome_label("需要批准");
    approval_title.add_css_class("heading");
    approval_box.append(&approval_title);
    let approval_text = label("");
    approval_text.add_css_class("monospace");
    let approval_scroll = gtk::ScrolledWindow::new();
    approval_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    approval_scroll.set_min_content_height(60);
    approval_scroll.set_max_content_height(220);
    approval_scroll.set_propagate_natural_height(true);
    approval_scroll.set_child(Some(&approval_text));
    approval_box.append(&approval_scroll);
    let decisions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    decisions.set_halign(gtk::Align::End);
    approval_box.append(&decisions);
    approval_box.set_visible(false);
    outer.append(&approval_box);

    let composer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    composer.add_css_class("codex-prompt");
    let attached_bar = gtk::FlowBox::new();
    attached_bar.set_selection_mode(gtk::SelectionMode::None);
    attached_bar.set_row_spacing(4);
    attached_bar.set_column_spacing(6);
    attached_bar.set_visible(false);
    composer.append(&attached_bar);

    let editor = gtk::TextView::new();
    editor.set_wrap_mode(gtk::WrapMode::WordChar);
    editor.set_accessible_role(gtk::AccessibleRole::TextBox);
    editor.update_property(&[gtk::accessible::Property::Label("Codex 消息")]);
    let input_scroll = gtk::ScrolledWindow::new();
    input_scroll.set_min_content_height(78);
    input_scroll.set_max_content_height(180);
    input_scroll.set_propagate_natural_height(true);
    input_scroll.set_child(Some(&editor));
    composer.append(&input_scroll);

    let send_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let attach_image = gtk::Button::with_label("附图…");
    attach_image.set_tooltip_text(Some("选择当前项目内的 PNG/JPEG/WebP/GIF 图片随消息发送"));
    let hint = chrome_label("Ctrl+Enter 发送 · Esc 关闭预览或中断 · 审批逐次确认");
    hint.add_css_class("dim-label");
    let send = gtk::Button::with_label("发送");
    send.add_css_class("suggested-action");
    send_row.append(&attach_image);
    send_row.append(&hint);
    send_row.append(&send);
    composer.append(&send_row);
    outer.append(&composer);

    let preview_stack = gtk::Stack::new();
    let preview_idle = gtk::Box::new(gtk::Orientation::Vertical, 0);
    preview_stack.add_named(&preview_idle, Some("idle"));
    preview_stack.set_visible_child_name("idle");
    preview_stack.set_visible(false);
    preview_stack.set_hexpand(true);
    preview_stack.set_vexpand(true);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&outer));
    paned.set_end_child(Some(&preview_stack));
    paned.set_resize_start_child(true);
    paned.set_resize_end_child(true);
    paned.set_shrink_start_child(false);
    paned.set_shrink_end_child(false);
    window.set_child(Some(&paned));

    let preview = crate::local_preview::native_conversation_preview(&preview_stack);
    {
        let paned = paned.downgrade();
        preview_stack.connect_visible_child_name_notify(move |stack| {
            let showing_preview = stack.visible_child_name().as_deref() != Some("idle");
            stack.set_visible(showing_preview);
            if showing_preview {
                if let Some(paned) = paned.upgrade() {
                    let width = paned.width();
                    if width > 320 {
                        paned.set_position((width * 56) / 100);
                    }
                }
            }
        });
    }

    for button in [
        &send,
        &interrupt,
        &new_thread,
        &refresh_threads,
        &archive_thread,
        &attach_image,
        &load_older,
    ] {
        button.set_sensitive(false);
    }
    threads.set_sensitive(false);
    thread_filter.set_sensitive(false);
    model_drop.set_sensitive(false);
    effort_drop.set_sensitive(false);

    let client: Rc<RefCell<Option<Client>>> = Rc::new(RefCell::new(None));
    let launcher: Rc<RefCell<Option<ClientLaunch>>> =
        Rc::new(RefCell::new(Some(spawn_client(project.clone()))));
    let closed = Rc::new(Cell::new(false));
    let can_submit = Rc::new(Cell::new(false));
    let displayed_approval = Cell::new(None);
    let all_threads: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let visible_threads: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let active_thread_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let model_options: Rc<RefCell<Vec<ModelOption>>> = Rc::new(RefCell::new(Vec::new()));
    let effort_options: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let updating = Rc::new(Cell::new(false));
    let revision: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));

    let sync_send_button = {
        let send = send.downgrade();
        let editor = editor.downgrade();
        let can_submit = can_submit.clone();
        Rc::new(move || {
            let (Some(send), Some(editor)) = (send.upgrade(), editor.upgrade()) else {
                return;
            };
            let buffer = editor.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            send.set_sensitive(can_submit.get() && !text.trim().is_empty());
        })
    };
    let new_buffer = {
        let sync = sync_send_button.clone();
        move || {
            let buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
            let sync = sync.clone();
            buffer.connect_changed(move |_| sync());
            buffer
        }
    };
    let drafts = Rc::new(RefCell::new(drafts::Drafts::new(
        project.clone(),
        new_buffer(),
    )));
    editor.set_buffer(Some(&drafts.borrow().active.buffer));

    let sync_threads_dropdown: Rc<dyn Fn()> = {
        let threads = threads.downgrade();
        let thread_filter = thread_filter.downgrade();
        let all_threads = all_threads.clone();
        let visible_threads = visible_threads.clone();
        let active_thread_id = active_thread_id.clone();
        let updating = updating.clone();
        Rc::new(move || {
            let (Some(threads), Some(thread_filter)) = (threads.upgrade(), thread_filter.upgrade())
            else {
                return;
            };
            let query = thread_filter.text().trim().to_ascii_lowercase();
            let filtered: Vec<(String, String)> = all_threads
                .borrow()
                .iter()
                .filter(|(id, title)| {
                    query.is_empty()
                        || title.to_ascii_lowercase().contains(&query)
                        || id.to_ascii_lowercase().contains(&query)
                })
                .cloned()
                .collect();
            if *visible_threads.borrow() != filtered {
                updating.set(true);
                let mut names = Vec::with_capacity(filtered.len() + 1);
                names.push("新对话");
                for (_, title) in &filtered {
                    names.push(title.as_str());
                }
                threads.set_model(Some(&gtk::StringList::new(&names)));
                *visible_threads.borrow_mut() = filtered;
                updating.set(false);
            }
            updating.set(true);
            // A filtered-out thread is still the owner of the editor.
            let selected_idx = active_thread_id.borrow().as_ref().map_or(0, |id| {
                visible_threads
                    .borrow()
                    .iter()
                    .position(|(candidate, _)| candidate == id)
                    .map_or(gtk::INVALID_LIST_POSITION, |index| (index + 1) as u32)
            });
            threads.set_selected(selected_idx);
            updating.set(false);
        })
    };
    {
        let sync = sync_threads_dropdown.clone();
        thread_filter.connect_search_changed(move |_| sync());
    }

    {
        let window_weak = window.downgrade();
        let project_dir = project.clone();
        let drafts = drafts.clone();
        let closed = closed.clone();
        let attached_bar_ref = attached_bar.clone();
        let error_ref = error.clone();
        let can_submit = can_submit.clone();
        attach_image.connect_clicked(move |_| {
            if !can_submit.get() {
                return;
            }
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("工作区图片 (PNG/JPEG/WebP/GIF)"));
            for suffix in ["png", "jpg", "jpeg", "webp", "gif"] {
                filter.add_suffix(suffix);
            }
            let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let chooser = gtk::FileDialog::builder()
                .title("选择当前项目内的图片")
                .accept_label("附加图片")
                .modal(true)
                .filters(&filters)
                .build();
            chooser.set_initial_folder(Some(&gtk::gio::File::for_path(&project_dir)));
            let drafts = drafts.clone();
            let generation = drafts.borrow().generation();
            let closed = closed.clone();
            let attached_bar_ref = attached_bar_ref.clone();
            let error_ref = error_ref.clone();
            chooser.open(
                Some(&window),
                None::<&gtk::gio::Cancellable>,
                move |result| {
                    if closed.get() || generation != drafts.borrow().generation() {
                        return;
                    }
                    let message = match result {
                        Ok(file) => {
                            let result = file
                                .path()
                                .ok_or("请选择本地图片。")
                                .and_then(|path| drafts.borrow_mut().attach(generation, &path));
                            match result {
                                Ok(()) => {
                                    rebuild_attachment_chips(&attached_bar_ref, &drafts);
                                    return;
                                }
                                Err(message) => message.to_owned(),
                            }
                        }
                        Err(err)
                            if err.matches(gtk::DialogError::Dismissed)
                                || err.matches(gtk::DialogError::Cancelled) =>
                        {
                            return
                        }
                        Err(err) => format!("无法打开图片选择器：{err}"),
                    };
                    error_ref.set_text(&message);
                    error_ref.set_visible(true);
                },
            );
        });
    }

    let decide: Decide = {
        let client = client.clone();
        let error = error.clone();
        Rc::new(move |token, allow| {
            let state = client.borrow();
            let Some(client) = state.as_ref() else {
                return false;
            };
            if let Err(message) = client.decide(token, allow) {
                error.set_text(&message);
                error.set_visible(true);
                return false;
            }
            true
        })
    };

    let do_send: Rc<dyn Fn()> = {
        let client = client.clone();
        let error = error.clone();
        let editor = editor.downgrade();
        let can_submit = can_submit.clone();
        let drafts = drafts.clone();
        let sync = sync_send_button.clone();
        let attached_bar = attached_bar.clone();
        Rc::new(move || {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if !can_submit.get() || drafts.borrow().sending() {
                return;
            }
            let buffer = editor.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            if text.trim().is_empty() {
                return;
            }
            let state = client.borrow();
            let Some(client) = state.as_ref() else { return };
            let snapshot = client.snapshot();
            if !drafts
                .borrow()
                .owns(&snapshot.root, snapshot.thread_id.as_deref())
                || !can_send(
                    snapshot.ready,
                    snapshot.running,
                    snapshot.approval.is_some(),
                )
            {
                return;
            }
            let result = drafts
                .borrow()
                .images_for_send()
                .map_err(str::to_owned)
                .and_then(|images| client.send_with_images(&text, images));
            match result {
                Ok(()) => {
                    // Queueing is not delivery. Retain the original buffer and
                    // attachments until a server-authored user item arrives.
                    drafts
                        .borrow_mut()
                        .submitted(snapshot.revision, latest_user_id(&snapshot.entries));
                    buffer.set_modified(false);
                    editor.set_editable(false);
                    attached_bar.set_sensitive(false);
                    can_submit.set(false);
                    sync();
                }
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        })
    };
    {
        let do_send = do_send.clone();
        send.connect_clicked(move |_| do_send());
    }
    let composing = Rc::new(Cell::new(false));
    {
        let input = editor.downgrade();
        let composing = composing.clone();
        let composing_ref = composing.clone();
        editor.connect_preedit_changed(move |_, text| composing_ref.set(!text.is_empty()));
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        // A held shortcut must not retry a failed turn, or send a draft
        // automatically when a pending approval finishes.
        let pressed = Rc::new(Cell::new(None));
        let released = pressed.clone();
        key_ctrl.connect_key_released(move |_, _, code, _| {
            if released.get() == Some(code) {
                released.set(None);
            }
        });
        let reset = pressed.clone();
        editor.connect_has_focus_notify(move |_| reset.set(None));
        key_ctrl.connect_key_pressed(move |controller, key, code, mods| {
            if pressed.get() == Some(code) {
                return glib::Propagation::Stop;
            }
            if !send_shortcut(key, mods) {
                return glib::Propagation::Proceed;
            }
            pressed.set(Some(code));
            if let (Some(editor), Some(event)) = (input.upgrade(), controller.current_event()) {
                let preedit = composing.get();
                if editor.im_context_filter_keypress(&event) || preedit || composing.get() {
                    return glib::Propagation::Stop;
                }
            }
            do_send();
            glib::Propagation::Stop
        });
        editor.add_controller(key_ctrl);
    }

    let switch_thread = {
        let client = client.clone();
        let error = error.clone();
        let can_submit = can_submit.clone();
        let sync_send = sync_send_button.clone();
        let sync_threads = sync_threads_dropdown.clone();
        let editor = editor.downgrade();
        Rc::new(move |id: Option<&str>| {
            if !can_submit.get() {
                sync_threads();
                return;
            }
            let state = client.borrow();
            let Some(client) = state.as_ref() else { return };
            match id.map_or_else(|| client.new_thread(), |id| client.resume(id)) {
                Ok(()) => {
                    // A failed resume keeps the old owner. Wait for the server
                    // before making any provisional selection editable.
                    can_submit.set(false);
                    if let Some(editor) = editor.upgrade() {
                        editor.reset_im_context();
                        editor.set_editable(false);
                    }
                    sync_send();
                }
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                    sync_threads();
                }
            }
        })
    };
    {
        let client = client.clone();
        let error = error.clone();
        let preview_stack = preview_stack.clone();
        let switch_thread = switch_thread.clone();
        let can_submit = can_submit.clone();
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            if composing.get() {
                return glib::Propagation::Proceed;
            }
            let held = shortcut_modifiers(mods);
            if key == gtk::gdk::Key::Escape && held.is_empty() {
                if preview_stack.visible_child_name().as_deref() != Some("idle") {
                    preview_stack.set_visible_child_name("idle");
                    return glib::Propagation::Stop;
                }
                if let Some(client) = client.borrow().as_ref() {
                    if client.snapshot().running {
                        if let Err(message) = client.interrupt() {
                            error.set_text(&message);
                            error.set_visible(true);
                        }
                        return glib::Propagation::Stop;
                    }
                }
            } else if held == gtk::gdk::ModifierType::CONTROL_MASK
                && matches!(key, gtk::gdk::Key::n | gtk::gdk::Key::N)
                && can_submit.get()
            {
                switch_thread(None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_ctrl);
    }

    {
        let client = client.clone();
        let error = error.clone();
        interrupt.connect_clicked(move |_| {
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.interrupt() {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let switch_thread = switch_thread.clone();
        new_thread.connect_clicked(move |_| switch_thread(None));
    }
    {
        let client = client.clone();
        let error = error.clone();
        refresh_threads.connect_clicked(move |_| {
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.refresh_threads() {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        let active_thread_id = active_thread_id.clone();
        let drafts = drafts.clone();
        let can_submit = can_submit.clone();
        let editor = editor.downgrade();
        let sync = sync_send_button.clone();
        archive_thread.connect_clicked(move |_| {
            if !can_submit.get() {
                return;
            }
            let Some(editor) = editor.upgrade() else {
                return;
            };
            editor.reset_im_context();
            if drafts.borrow().active.buffer.char_count() != 0
                || !drafts.borrow().active.images.is_empty()
            {
                error.set_text("当前会话仍有草稿，请先发送或清空文字和附图，再归档。");
                error.set_visible(true);
                return;
            }
            if let (Some(client), Some(id)) =
                (client.borrow().as_ref(), active_thread_id.borrow().clone())
            {
                match client.archive_thread(&id) {
                    Ok(()) => {
                        can_submit.set(false);
                        editor.set_editable(false);
                        sync();
                    }
                    Err(message) => {
                        error.set_text(&message);
                        error.set_visible(true);
                    }
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        let model_options = model_options.clone();
        let effort_options = effort_options.clone();
        let effort_drop_ref = effort_drop.clone();
        let updating = updating.clone();
        model_drop.connect_selected_notify(move |drop| {
            if updating.get() {
                return;
            }
            let models = model_options.borrow();
            let Some(chosen) = models.get(drop.selected() as usize) else {
                return;
            };
            let effort = chosen.default_effort.clone().or_else(|| {
                effort_options
                    .borrow()
                    .get(effort_drop_ref.selected() as usize)
                    .cloned()
            });
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.set_model(Some(chosen.id.clone()), effort) {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        let model_options = model_options.clone();
        let effort_options = effort_options.clone();
        let model_drop_ref = model_drop.clone();
        let updating = updating.clone();
        effort_drop.connect_selected_notify(move |drop| {
            if updating.get() {
                return;
            }
            let effort = effort_options
                .borrow()
                .get(drop.selected() as usize)
                .cloned();
            let model = model_options
                .borrow()
                .get(model_drop_ref.selected() as usize)
                .map(|m| m.id.clone());
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.set_model(model, effort) {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        load_older.connect_clicked(move |_| {
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.load_older_turns() {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let launcher = launcher.clone();
        let revision = revision.clone();
        let error = error.clone();
        let status = status.clone();
        let reconnect_btn = reconnect.clone();
        let project = project.clone();
        let drafts = drafts.clone();
        let attached_bar = attached_bar.clone();
        reconnect.connect_clicked(move |_| {
            drafts.borrow_mut().disconnect();
            rebuild_attachment_chips(&attached_bar, &drafts);
            client.borrow_mut().take();
            revision.set(None);
            error.set_visible(false);
            reconnect_btn.set_visible(false);
            status.set_text("正在重新连接 Codex…");
            *launcher.borrow_mut() = Some(spawn_client(project.clone()));
        });
    }
    {
        let visible_threads = visible_threads.clone();
        let updating = updating.clone();
        threads.connect_selected_notify(move |threads| {
            if updating.get() {
                return;
            }
            let selected = threads.selected();
            if selected == 0 {
                switch_thread(None);
            } else {
                let id = visible_threads
                    .borrow()
                    .get(selected as usize - 1)
                    .map(|(id, _)| id.clone());
                if let Some(id) = id {
                    switch_thread(Some(&id));
                }
            }
        });
    }
    {
        let client = client.clone();
        let closed = closed.clone();
        let drafts = drafts.clone();
        let confirming = Rc::new(Cell::new(false));
        window.connect_close_request(move |window| {
            let unsent = {
                let book = drafts.borrow();
                book.has_drafts(book.active.buffer.char_count() != 0)
            };
            if !closed.get() && unsent {
                if !confirming.replace(true) {
                    let dialog = gtk::AlertDialog::builder()
                        .message("关闭并丢弃未发送的草稿？")
                        .detail("此项目窗口还有未发送或未确认送达的消息。关闭后将清除所有会话的草稿和附图选择。")
                        .buttons(["继续编辑", "丢弃并关闭"])
                        .cancel_button(0).default_button(0).modal(true).build();
                    let weak = window.downgrade();
                    let closed = closed.clone();
                    let confirming = confirming.clone();
                    dialog.choose(Some(window), None::<&gtk::gio::Cancellable>, move |answer| {
                        confirming.set(false);
                        if matches!(answer, Ok(1)) {
                            if let Some(window) = weak.upgrade() {
                                closed.set(true);
                                window.close();
                            }
                        }
                    });
                }
                return glib::Propagation::Stop;
            }
            closed.set(true);
            client.borrow_mut().take();
            glib::Propagation::Proceed
        });
    }
    let preview_project = project;
    {
        let client = client.clone();
        let closed = closed.clone();
        window.connect_destroy(move |_| {
            closed.set(true);
            client.borrow_mut().take();
        });
    }

    let weak = window.downgrade();
    let expanded = Rc::new(RefCell::new(HashSet::new()));
    let find = find::MessageFind::install(
        &header_row,
        &outer,
        &scroll,
        &document,
        &editor,
        &preview_stack,
        expanded.clone(),
    );
    let editor_for_updates = editor.clone();
    let chip_generation = Cell::new(0);
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let editor = &editor_for_updates;
        let Some(_window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if closed.get() {
            return glib::ControlFlow::Break;
        }
        let launch_result = {
            let mut slot = launcher.borrow_mut();
            match slot.as_ref().map(mpsc::Receiver::try_recv) {
                Some(Ok(result)) => {
                    slot.take();
                    Some(result)
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    slot.take();
                    Some(Err("Codex 启动通道已关闭".into()))
                }
                _ => None,
            }
        };
        if let Some(result) = launch_result {
            match result {
                Ok(ready) if Path::new(&ready.snapshot().root) != preview_project => {
                    error.set_text("项目路径已变更。请重新选择项目目录。");
                    error.set_visible(true);
                    status.set_text("Codex 启动失败");
                    reconnect.set_visible(true);
                }
                Ok(ready) => {
                    *client.borrow_mut() = Some(ready);
                    reconnect.set_visible(false);
                }
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                    status.set_text("Codex 启动失败");
                    reconnect.set_visible(true);
                }
            }
        }
        let state = client.borrow();
        let Some(client) = state.as_ref() else {
            can_submit.set(false);
            sync_send_button();
            interrupt.set_sensitive(false);
            new_thread.set_sensitive(false);
            refresh_threads.set_sensitive(false);
            archive_thread.set_sensitive(false);
            attach_image.set_sensitive(false);
            load_older.set_sensitive(false);
            threads.set_sensitive(false);
            thread_filter.set_sensitive(false);
            model_drop.set_sensitive(false);
            effort_drop.set_sensitive(false);
            return glib::ControlFlow::Continue;
        };
        let snapshot = client.snapshot();
        if revision.get() == Some(snapshot.revision) {
            return glib::ControlFlow::Continue;
        }
        revision.set(Some(snapshot.revision));
        status.set_text(&snapshot.status);
        let disconnected = !snapshot.ready && !snapshot.running && snapshot.error.is_some();
        reconnect.set_visible(disconnected);
        error.set_visible(snapshot.error.is_some());
        if let Some(message) = &snapshot.error {
            error.set_text(message);
        }
        if let Some(summary) = &snapshot.reasoning_summary {
            reasoning_label.set_text(&format!("思考中 · {summary}"));
            reasoning_label.set_visible(true);
        } else {
            reasoning_label.set_visible(false);
        }
        if let Some(summary) = &snapshot.token_summary {
            token_badge.set_text(summary);
            token_badge.set_visible(true);
        } else {
            token_badge.set_visible(false);
        }
        if let Some(plan) = &snapshot.active_plan {
            plan_banner.set_text(plan);
            plan_banner.set_visible(true);
        } else {
            plan_banner.set_visible(false);
        }
        if *active_thread_id.borrow() != snapshot.thread_id {
            editor.reset_im_context();
        }
        let buffer = editor.buffer();
        let frame = drafts::Frame {
            thread: snapshot.thread_id.as_deref(),
            revision: snapshot.revision,
            last_user_id: if drafts.borrow().sending() {
                latest_user_id(&snapshot.entries)
            } else {
                0
            },
            finished: !snapshot.running && (snapshot.ready || disconnected),
        };
        let change = drafts.borrow_mut().reconcile(
            frame,
            buffer.char_count() != 0,
            buffer.is_modified(),
            &new_buffer,
        );
        if change == drafts::Change::ReplaceBuffer {
            editor.set_buffer(Some(&drafts.borrow().active.buffer));
        } else if change == drafts::Change::Unconfirmed && snapshot.error.is_none() {
            error.set_text("尚未确认送达，已保留草稿。请核对会话记录后再发送。");
            error.set_visible(true);
        }
        let sending = drafts.borrow().sending();
        let generation = drafts.borrow().generation();
        if chip_generation.replace(generation) != generation || change != drafts::Change::Unchanged
        {
            rebuild_attachment_chips(&attached_bar, &drafts);
        }
        editor.set_editable(!sending && (snapshot.ready || snapshot.running || disconnected));
        attached_bar.set_sensitive(!sending);
        let idle = !sending
            && can_send(
                snapshot.ready,
                snapshot.running,
                snapshot.approval.is_some(),
            );
        can_submit.set(idle);
        sync_send_button();
        new_thread.set_sensitive(idle);
        refresh_threads.set_sensitive(idle);
        archive_thread.set_sensitive(idle && snapshot.thread_id.is_some());
        attach_image.set_sensitive(idle);
        threads.set_sensitive(idle);
        thread_filter.set_sensitive(idle);
        load_older.set_visible(snapshot.has_more_turns);
        load_older.set_sensitive(idle && snapshot.has_more_turns);
        interrupt.set_sensitive(snapshot.running);

        // Update model & effort selectors.
        let has_models = !snapshot.models.is_empty();
        model_drop.set_visible(has_models);
        model_drop.set_sensitive(idle && has_models);
        if *model_options.borrow() != snapshot.models {
            updating.set(true);
            let names: Vec<&str> = snapshot.models.iter().map(|m| m.label.as_str()).collect();
            model_drop.set_model(Some(&gtk::StringList::new(&names)));
            *model_options.borrow_mut() = snapshot.models.clone();
            updating.set(false);
        }
        if has_models {
            updating.set(true);
            let active_model_idx = snapshot
                .selected_model
                .as_ref()
                .and_then(|id| snapshot.models.iter().position(|m| &m.id == id))
                .unwrap_or(0);
            model_drop.set_selected(active_model_idx as u32);
            let efforts = snapshot
                .models
                .get(active_model_idx)
                .map(|m| m.efforts.clone())
                .unwrap_or_default();
            let has_efforts = !efforts.is_empty();
            effort_drop.set_visible(has_efforts);
            effort_drop.set_sensitive(idle && has_efforts);
            if *effort_options.borrow() != efforts {
                let labels: Vec<String> = efforts.iter().map(|e| format!("推理：{e}")).collect();
                let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                effort_drop.set_model(Some(&gtk::StringList::new(&refs)));
                *effort_options.borrow_mut() = efforts.clone();
            }
            if has_efforts {
                let eff_idx = snapshot
                    .selected_effort
                    .as_ref()
                    .and_then(|e| efforts.iter().position(|c| c == e))
                    .unwrap_or(0);
                effort_drop.set_selected(eff_idx as u32);
            }
            updating.set(false);
        } else {
            effort_drop.set_visible(false);
            effort_drop.set_sensitive(false);
        }

        let pairs: Vec<(String, String)> = snapshot
            .threads
            .iter()
            .map(|thread| (thread.id.clone(), thread.title.clone()))
            .collect();
        *all_threads.borrow_mut() = pairs;
        let switched = *active_thread_id.borrow() != snapshot.thread_id;
        if switched {
            find.reset();
        }
        *active_thread_id.borrow_mut() = snapshot.thread_id.clone();
        sync_threads_dropdown();

        sync_decisions(
            &decisions,
            &displayed_approval,
            snapshot.approval.as_ref().map(|approval| approval.token),
            &decide,
        );
        if let Some(approval) = &snapshot.approval {
            approval_box.set_visible(true);
            let pending = snapshot.approvals_pending.max(1);
            approval_title.set_text(&if pending > 1 {
                format!("需要批准 · 1 / {pending}")
            } else {
                "需要批准".into()
            });
            set_activity_text(&approval_text, &format_approval(approval));
        } else {
            approval_box.set_visible(false);
        }

        update_entries(
            &find,
            &document,
            &snapshot.entries,
            switched,
            &expanded,
            &preview,
            &preview_project,
        );
        glib::ControlFlow::Continue
    });
    window.present();
    editor.grab_focus();
}

#[cfg(test)]
mod composer_tests {
    use super::{gtk, send_shortcut, sync_decisions, Cell, Decide, Rc, RefCell};
    use gtk::gdk::{Key, ModifierType as Mods};
    use gtk::prelude::*;

    #[test]
    #[ignore = "requires a GTK display"]
    fn approval_buttons_cannot_act_on_a_replacement_request() {
        gtk::init().unwrap();
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let displayed = Cell::new(None);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        let decide: Decide = Rc::new(move |token, allow| {
            log.borrow_mut().push((token, allow));
            true
        });
        let allow = || controls.last_child().and_downcast::<gtk::Button>().unwrap();
        sync_decisions(&controls, &displayed, Some(1), &decide);
        let stale = allow();
        sync_decisions(&controls, &displayed, Some(2), &decide);
        stale.emit_clicked();
        assert!(calls.borrow().is_empty());
        allow().emit_clicked();
        sync_decisions(&controls, &displayed, Some(2), &decide);
        allow().emit_clicked();
        assert_eq!(*calls.borrow(), [(2, true)]);
        sync_decisions(&controls, &displayed, None, &decide);
        assert!(controls.first_child().is_none());
    }

    #[test]
    fn only_exact_send_shortcuts_take_enter_from_the_editor() {
        for key in [Key::Return, Key::KP_Enter] {
            assert!(send_shortcut(key, Mods::CONTROL_MASK));
            assert!(send_shortcut(key, Mods::META_MASK | Mods::LOCK_MASK));
            assert!(!send_shortcut(key, Mods::empty()));
            assert!(!send_shortcut(key, Mods::SHIFT_MASK));
            for extra in [
                Mods::SHIFT_MASK,
                Mods::ALT_MASK,
                Mods::SUPER_MASK,
                Mods::HYPER_MASK,
                Mods::META_MASK,
            ] {
                assert!(!send_shortcut(key, Mods::CONTROL_MASK | extra));
            }
        }
        assert!(!send_shortcut(Key::n, Mods::CONTROL_MASK));
    }
}
