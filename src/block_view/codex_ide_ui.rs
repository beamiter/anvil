//! A project-scoped native Codex app-server conversation, independent of terminal input.
use crate::codex_presentation::can_send;
use crate::preview_syntax::{
    parse_markdown_blocks, parse_markdown_inlines, tokenize_line_stateful, Language, LineLexState,
    MdBlock, MdInline,
};
use gtk::glib;
use gtk::prelude::*;
use jterm_core::codex_ide::{
    Approval, Client, Entry, ModelOption, PastedImage, Permission, Snapshot, IMAGE_MIMES,
    MAX_PASTE_BYTES,
};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

#[path = "codex_drafts.rs"]
mod drafts;
#[path = "codex_files.rs"]
mod files;
#[path = "codex_find.rs"]
mod find;
#[path = "codex_steer.rs"]
mod steer;

pub(crate) fn choose_project(origin: &gtk::Widget, initial: Option<&Path>) {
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

// GTK normally returns focus to the menu button. If a pointer opened a
// transient reader from an input, restore that input on dismissal only
// when no explicit action has already moved focus elsewhere.
fn restore_input_after_popup(button: &gtk::MenuButton, popup: &gtk::Popover) {
    let press = gtk::GestureClick::new();
    press.set_propagation_phase(gtk::PropagationPhase::Capture);
    let prior = Rc::new(glib::WeakRef::<gtk::Widget>::new());
    let remember = prior.clone();
    press.connect_pressed(move |gesture, _, _, _| {
        if gesture
            .widget()
            .and_downcast::<gtk::MenuButton>()
            .is_some_and(|button| button.is_active())
        {
            return;
        }
        let input = gesture
            .widget()
            .and_then(|w| w.root())
            .and_then(|root| root.focus())
            .filter(|w| w.is::<gtk::TextView>() || w.is::<gtk::Text>());
        remember.set(input.as_ref());
        gesture.set_state(gtk::EventSequenceState::Denied);
    });
    button.add_controller(press);
    let button = button.downgrade();
    popup.connect_closed(move |_| {
        let Some(input) = prior.upgrade() else { return };
        prior.set(None);
        let button = button.clone();
        glib::idle_add_local_once(move || {
            let Some(button) = button.upgrade() else {
                return;
            };
            if !button.is_active()
                && (button.has_focus() || button.focus_child().is_some())
                && input.is_mapped()
                && input.is_sensitive()
                && input.root() == button.root()
            {
                input.grab_focus();
            }
        });
    });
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

fn fenced_code(lang: &str, code: &str) -> String {
    let lang = if lang.len() <= 24
        && lang.starts_with(|c: char| c.is_ascii_alphanumeric())
        && lang
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+#_.-".contains(&c))
    {
        lang
    } else {
        ""
    };
    let code = code.replace("\r\n", "\n").replace('\r', "\n");
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}{lang}\n{code}\n{fence}\n\n")
}

fn render_markdown_into(container: &gtk::Box, source: &str, id: u64) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let blocks = parse_markdown_blocks(source);
    if blocks.is_empty() {
        container.append(&label(source));
        return;
    }
    for (index, block) in blocks.into_iter().enumerate() {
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
                if id != 0 && !code.trim().is_empty() {
                    let quote = gtk::Button::with_label("引用代码");
                    quote.add_css_class("codex-chip");
                    quote.set_tooltip_text(Some("仅将此代码块追加到草稿，不运行或发送"));
                    quote.set_action_target_value(Some(&(id, index as u32 + 1).to_variant()));
                    quote.set_action_name(Some("codex.compose"));
                    header.append(&quote);
                }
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

fn approval_body(approval: &Approval) -> String {
    // The projected command, cwd and diff are bounded previews. Preserve
    // the complete frozen evidence as plain text, including escaped controls.
    let mut body = String::new();
    if !approval.diff.is_empty() {
        if !approval.cwd.is_empty() {
            body.push_str("项目目录 · ");
            body.push_str(&jterm_core::review_input::safe_inline_display(
                &approval.cwd,
                4096,
            ));
            body.push('\n');
        }
        body.push_str("差异预览\n");
        body.push_str(&approval.diff);
        body.push_str("\n\n");
    }
    body.push_str("完整请求（JSON）\n");
    body.push_str(&approval.text);
    body
}

fn plan_caption(plan: &str) -> String {
    let mut done = 0;
    let mut total = 0;
    let mut current = None;
    for line in plan.lines() {
        if line.starts_with("✓ ") {
            done += 1;
        }
        if let Some(step) = line.strip_prefix("▸ ") {
            current.get_or_insert(step);
        }
        if line.starts_with("✓ ") || line.starts_with("▸ ") || line.starts_with("○ ") {
            total += 1;
        }
    }
    if total == 0 {
        format!("计划 · {}", plan.lines().next().unwrap_or_default())
    } else if let Some(step) = current {
        format!("计划 {done}/{total} · {step}")
    } else {
        format!("计划 {done}/{total}")
    }
}

// Keep progress in one row. Opening its details does not resize the
// transcript, move the reader's anchor or crowd out a pending decision.
struct ProgressMenu {
    button: gtk::MenuButton,
    caption: gtk::Label,
    body: gtk::Label,
}

impl ProgressMenu {
    fn new(parent: &gtk::Box, plan: bool) -> Self {
        let button = gtk::MenuButton::new();
        let caption = chrome_label("");
        caption.set_wrap(false);
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption.set_width_chars(7);
        button.set_child(Some(&caption));
        button.set_always_show_arrow(true);
        button.set_hexpand(true);
        button.set_visible(false);
        button.set_tooltip_text(Some(if plan {
            "查看当前计划"
        } else {
            "查看思考摘要"
        }));
        let body = label("");
        body.add_css_class(if plan {
            "codex-plan"
        } else {
            "codex-reasoning"
        });
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(260)
            .propagate_natural_height(true)
            .width_request(392)
            .child(&body)
            .build();
        let popup = gtk::Popover::new();
        popup.add_css_class("codex-directory");
        popup.set_child(Some(&scroll));
        // Keyboard scrolling should start in the viewport without selecting
        // the entire plan and replacing the user's primary selection.
        scroll.set_focusable(true);
        popup.connect_show(move |_| {
            scroll.grab_focus();
        });
        button.set_popover(Some(&popup));
        restore_input_after_popup(&button, &popup);
        parent.append(&button);
        Self {
            button,
            caption,
            body,
        }
    }

    fn update(&self, text: Option<&str>, caption: impl FnOnce(&str) -> String) {
        let Some(text) = text.filter(|s| !s.trim().is_empty()) else {
            if self.button.is_visible() {
                self.button.popdown();
                self.button.set_visible(false);
                self.body.set_text("");
            }
            return;
        };
        if self.body.text() != text {
            self.body.set_text(text);
            self.caption.set_text(&caption(text));
        }
        self.button.set_visible(true);
    }
}

type NativePreview = Rc<dyn Fn(&gtk::Widget, &str)>;

struct RenderedEntry {
    id: u64,
    root: gtk::Widget,
    question: Option<gtk::Label>,
    compose: Option<gtk::Button>,
    kind: String,
    item_type: String,
    change: Option<files::Change>,
    text: String,
    details: String,
    paths: Vec<String>,
    source_paths: Vec<String>,
    raw_text: Rc<RefCell<String>>,
    body_label: Option<gtk::Label>,
    body_box: Option<gtk::Box>,
    caption: Option<gtk::Label>,
    fold: Option<(gtk::Expander, glib::SignalHandlerId)>,
    hits: find::Hits,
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

fn unconfirmed_input(entry: &Entry) -> bool {
    entry.kind == "status" && entry.item_type == "unconfirmedInput"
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
    let mut compose = None;

    if entry.kind != "activity" {
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let unconfirmed = unconfirmed_input(entry);
        let role_text = match entry.kind.as_str() {
            _ if unconfirmed => "发送未确认",
            "user" if entry.id == 0 => "你 · 待确认",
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
        if entry.id != 0 && matches!(entry.kind.as_str(), "user" | "assistant") {
            let (title, hint) = if entry.kind == "user" {
                ("复用", "把提问文字追加到草稿，不带入附图，不发送")
            } else {
                ("引用", "以 Markdown 引用格式把当前回复追加到草稿，不发送")
            };
            let button = gtk::Button::with_label(title);
            button.add_css_class("codex-chip");
            button.set_tooltip_text(Some(hint));
            button.set_action_target_value(Some(&(entry.id, 0u32).to_variant()));
            button.set_action_name(Some("codex.compose"));
            button.set_visible(!entry.text.trim().is_empty());
            header.append(&button);
            compose = Some(button);
        }
        if entry.kind == "assistant" || (unconfirmed && !entry.text.trim().is_empty()) {
            let (title, hint) = if unconfirmed {
                ("复制原文", "只复制原始文字，不包含提示和附图，不发送")
            } else {
                ("复制", "复制本条完整回复")
            };
            let copy = gtk::Button::with_label(title);
            copy.add_css_class("codex-chip");
            copy.set_tooltip_text(Some(hint));
            let copy_src = raw_text.clone();
            let owner = document.downgrade();
            copy.connect_clicked(move |button| {
                if owner.upgrade().is_some_and(|doc| button.is_ancestor(&doc)) {
                    button.clipboard().set_text(&copy_src.borrow());
                }
            });
            header.append(&copy);
        }
        content.append(&header);
        if unconfirmed && !entry.details.is_empty() {
            let notice = label(&entry.details);
            notice.add_css_class("dim-label");
            content.append(&notice);
        }
        if entry.kind == "assistant" {
            let md_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
            render_markdown_into(&md_box, &entry.text, entry.id);
            content.append(&md_box);
            body_box = Some(md_box);
        } else {
            let lbl = label(&entry.text);
            lbl.set_visible(!unconfirmed || !entry.text.trim().is_empty());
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
            if files::relative(project, raw_path).is_none() {
                continue;
            }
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
        if chips.first_child().is_some() {
            content.append(&chips);
        }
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
        compose,
        source_paths: entry.paths.clone(),
        kind: entry.kind.clone(),
        item_type: entry.item_type.clone(),
        change: files::Change::from_entry(entry),
        text: entry.text.clone(),
        details: entry.details.clone(),
        paths,
        raw_text,
        body_label,
        body_box,
        caption,
        fold,
        hits: find::Hits::default(),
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

// Match the app-server client's UTF-8 limit, including Markdown prefixes.
const MAX_PROMPT_BYTES: usize = 128 * 1024;
const DRAFT_TOO_LONG: &str = "追加后将超过 128 KiB，草稿未更改。请手动复制所需片段。";

fn draft_addition(draft: &str, source: &str, quote: bool) -> Option<String> {
    let mut addition = String::new();
    // Code and reply quotes already leave a blank line for the next edit.
    // Top up the separator without trimming the user's text or pasted CRLF.
    if let Some(prefix) = draft
        .strip_suffix("\r\n")
        .or_else(|| draft.strip_suffix('\n'))
    {
        if !prefix.ends_with('\n') {
            addition.push('\n');
        }
    } else if !draft.is_empty() {
        addition.push_str("\n\n");
    }
    if quote {
        for line in source.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
            addition.push_str("> ");
            addition.push_str(line);
            addition.push('\n');
        }
        addition.push('\n');
    } else {
        addition.push_str(source);
    }
    (draft.len() + addition.len() <= MAX_PROMPT_BYTES).then_some(addition)
}

fn append_draft_text(
    editor: &gtk::TextView,
    overflow: &gtk::Label,
    source: &str,
    quote: bool,
) -> bool {
    if !editor.is_editable() || !editor.is_sensitive() || source.trim().is_empty() {
        return false;
    }
    let buffer = editor.buffer();
    let draft = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let Some(addition) = draft_addition(&draft, source, quote) else {
        overflow.set_visible(true);
        return false;
    };
    // Append as a single undoable edit, even with selected draft text.
    buffer.begin_user_action();
    buffer.insert(&mut buffer.end_iter(), &addition);
    buffer.place_cursor(&buffer.end_iter());
    buffer.end_user_action();
    editor.grab_focus();
    editor.scroll_mark_onscreen(&buffer.get_insert());
    true
}

fn install_draft_action(
    document: &gtk::Box,
    find: &Rc<find::MessageFind>,
    editor: &gtk::TextView,
    overflow: &gtk::Label,
) {
    // Resolve the current text on activation. A retired row loses the action
    // group with its document parent, even if a new thread reuses the ID.
    let group = gtk::gio::SimpleActionGroup::new();
    // Block zero means the entire row, positive ordinals address one
    // rendered block. Keep code out of the action payload during streaming.
    let action = gtk::gio::SimpleAction::new(
        "compose",
        Some(<(u64, u32)>::static_variant_type().as_ref()),
    );
    editor
        .bind_property("editable", &action, "enabled")
        .sync_create()
        .build();
    let editor = editor.downgrade();
    let find = Rc::downgrade(find);
    let overflow = overflow.downgrade();
    action.connect_activate(move |_, target| {
        let (Some(editor), Some(find), Some(overflow), Some((id, block))) = (
            editor.upgrade(),
            find.upgrade(),
            overflow.upgrade(),
            target.and_then(|v| v.get::<(u64, u32)>()),
        ) else {
            return;
        };
        if id == 0 {
            return;
        }
        let rows = find.rows.borrow();
        let Some(row) = rows.iter().find(|r| r.id == id && r.compose.is_some()) else {
            return;
        };
        if block == 0 {
            append_draft_text(&editor, &overflow, &row.text, row.kind == "assistant");
        } else if row.kind == "assistant" {
            let blocks = parse_markdown_blocks(&row.text);
            if let Some(MdBlock::Code { lang, code }) = blocks.get(block as usize - 1) {
                if !code.trim().is_empty() {
                    append_draft_text(&editor, &overflow, &fenced_code(lang, code), false);
                }
            }
        }
    });
    group.add_action(&action);
    document.insert_action_group("codex", Some(&group));
}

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

// A physical key press keeps its meaning until release, even if the first
// event cancels IME preedit, dismisses a preview or changes editor focus.
#[derive(Default)]
struct HeldShortcuts {
    escape: Cell<bool>,
    send: Cell<Option<u32>>,
}

impl HeldShortcuts {
    fn repeat(&self, key: gtk::gdk::Key, code: u32, send: bool) -> bool {
        if key == gtk::gdk::Key::Escape {
            return self.escape.replace(true);
        }
        if self.send.get() == Some(code) {
            return true;
        }
        if send {
            self.send.set(Some(code));
        }
        false
    }

    fn release(&self, key: gtk::gdk::Key, code: u32) {
        if key == gtk::gdk::Key::Escape {
            self.escape.set(false);
        }
        if self.send.get() == Some(code) {
            self.send.set(None);
        }
    }

    fn reset(&self) {
        self.escape.set(false);
        self.send.set(None);
    }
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
    for item in items {
        let path = item.label();
        let name = path.rsplit('/').next().unwrap_or(path);
        let chip = gtk::Button::with_label(&format!("▧ {name} ×"));
        chip.add_css_class("codex-chip");
        chip.set_tooltip_text(Some(&format!("移除附图：{path}")));
        let bar_weak = bar.downgrade();
        let drafts = drafts.clone();
        chip.connect_clicked(move |button| {
            if drafts.borrow().generation() != generation || !button.is_sensitive() {
                return;
            }
            drafts.borrow_mut().active.images.retain(|p| p != &item);
            if let Some(bar) = bar_weak.upgrade() {
                rebuild_attachment_chips(&bar, &drafts);
            }
        });
        bar.insert(&chip, -1);
    }
}

type Decide = Rc<dyn Fn(u64, bool) -> bool>;

// GTK can emit clicked long after keyboard activation, even if the widget
// was briefly insensitive. Retire the actual button on every buffer switch.
// The first server thread assignment can change the ID without a new buffer.
fn bind_draft_button(
    slot: &gtk::Box,
    editor: &gtk::TextView,
    drafts: &ComposerDrafts,
    make: fn() -> gtk::Button,
    action: impl Fn(Option<&str>) + 'static,
) -> Rc<dyn Fn()> {
    let slot = slot.downgrade();
    let drafts = drafts.clone();
    let action = Rc::new(action);
    let refresh = Rc::new(move || {
        let Some(slot) = slot.upgrade() else { return };
        if let Some(retired) = slot.first_child() {
            slot.remove(&retired);
        }
        let generation = drafts.borrow().generation();
        let thread = drafts.borrow().thread_id().map(str::to_owned);
        let drafts = drafts.clone();
        let action = action.clone();
        let button = make();
        button.connect_clicked(move |button| {
            if !button.is_mapped()
                || button.parent().is_none()
                || !button.is_sensitive()
                || drafts.borrow().generation() != generation
                || drafts.borrow().thread_id() != thread.as_deref()
            {
                return;
            }
            action(thread.as_deref());
        });
        slot.append(&button);
    });
    refresh();
    let update = refresh.clone();
    editor.connect_buffer_notify(move |_| update());
    refresh
}

fn bind_history_retry(
    slot: &gtk::Box,
    editor: &gtk::TextView,
    drafts: &ComposerDrafts,
    retry: impl Fn(&str) + 'static,
) -> impl Fn(bool) {
    let refresh = bind_draft_button(
        slot,
        editor,
        drafts,
        || {
            let button = gtk::Button::with_label("重试加载当前对话");
            button.add_css_class("codex-chip");
            button
        },
        move |thread| {
            if let Some(id) = thread {
                retry(id);
            }
        },
    );
    let slot = slot.downgrade();
    move |visible| {
        // A later failure for the same thread also gets a new button.
        if visible {
            refresh();
        }
        if let Some(slot) = slot.upgrade() {
            slot.set_visible(visible);
        }
    }
}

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
) -> bool {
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
    // A streamed link changes the last row's chips. Replacing the whole
    // document here would also drop selections and re-index every old hit.
    let retained = if switched {
        0
    } else {
        current
            .iter()
            .zip(entries)
            .take_while(|(old, new)| {
                old.id == new.id
                    && old.kind == new.kind
                    && old.item_type == new.item_type
                    && old.source_paths == new.paths
                    && ((old.text == new.text && old.details == new.details)
                        || (!unconfirmed_input(new) && old.paths == collect_paths(new)))
            })
            .count()
    };
    let same_prefix = !switched && retained == current.len();
    let mut files_changed = !same_prefix || current.len() != entries.len();
    let mut questions_changed = switched
        || (!same_prefix
            && current
                .iter()
                .filter(|r| r.question.is_some())
                .map(|r| (r.id, &r.text))
                .ne(entries
                    .iter()
                    .filter(|e| e.kind == "user" && e.id != 0)
                    .map(|e| (e.id, &e.text))));
    let anchor = if switched || same_prefix {
        None
    } else {
        find.anchor(&current)
    };
    for row in current.drain(retained..) {
        document.remove(&row.root);
        changed_layout = true;
    }
    for (old, new) in current.iter_mut().zip(entries) {
        // A streamed edit may replace a diff or finish without changing its paths.
        if let Some(change) = &old.change {
            if change.status != new.status || old.text != new.text || old.details != new.details {
                old.change = files::Change::from_entry(new);
                files_changed = true;
            }
        }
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
            questions_changed |= old.question.is_some();
            if let Some(button) = &old.compose {
                button.set_visible(!new.text.trim().is_empty());
            }
            *old.raw_text.borrow_mut() = new.text.clone();
            if let Some(md_box) = &old.body_box {
                render_markdown_into(md_box, &new.text, new.id);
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
    // Appended messages keep the existing selection, folds and hit widgets.
    for entry in &entries[current.len()..] {
        let mut row = append_entry(document, entry, expanded, preview, preview_project);
        questions_changed |= same_prefix && row.question.is_some();
        find.index(&mut row);
        current.push(row);
        changed_layout = true;
    }
    drop(current);
    if changed_layout {
        find.reconcile(incoming, anchor);
    }
    if questions_changed {
        find.refresh_directory();
    }
    files_changed || questions_changed
}

fn bind_image_paste(
    editor: &gtk::TextView,
    drafts: &ComposerDrafts,
    attached_bar: &gtk::FlowBox,
    error: &gtk::Label,
    reading: Rc<Cell<bool>>,
    sync: Rc<dyn Fn()>,
) {
    let drafts = drafts.clone();
    let bar = attached_bar.downgrade();
    let error = error.downgrade();
    editor.connect_paste_clipboard(move |editor| {
        if !editor.is_editable() || !editor.has_focus() {
            return;
        }
        let clipboard = editor.clipboard();
        let formats = clipboard.formats();
        if !IMAGE_MIMES
            .iter()
            .any(|mime| formats.contain_mime_type(mime))
        {
            return;
        }
        editor.stop_signal_emission_by_name("paste-clipboard");
        if reading.replace(true) {
            return;
        }
        sync();
        let reading = reading.clone();
        let sync = sync.clone();
        let generation = drafts.borrow().generation();
        let drafts = drafts.clone();
        let bar = bar.clone();
        let error = error.clone();
        let editor = editor.downgrade();
        glib::spawn_future_local(async move {
            let result = glib::future_with_timeout(Duration::from_secs(5), async {
                let (stream, _) = clipboard
                    .read_future(&IMAGE_MIMES, glib::Priority::DEFAULT)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut bytes = Vec::new();
                while bytes.len() <= MAX_PASTE_BYTES {
                    let chunk = stream
                        .read_bytes_future(65536, glib::Priority::DEFAULT)
                        .await
                        .map_err(|e| e.to_string())?;
                    if chunk.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                PastedImage::from_bytes(&bytes)
            })
            .await
            .unwrap_or_else(|_| Err("读取剪贴板图片超时".into()));
            reading.set(false);
            sync();
            let (Some(bar), Some(error), Some(editor)) =
                (bar.upgrade(), error.upgrade(), editor.upgrade())
            else {
                return;
            };
            if !editor.is_editable() || drafts.borrow().generation() != generation {
                return;
            }
            let added = result.and_then(|image| drafts.borrow_mut().paste(generation, image));
            match added {
                Ok(()) => rebuild_attachment_chips(&bar, &drafts),
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    });
}

// Search the server-provided fields and parked flags, never the user's
// draft or note contents. Only the first whole word can be a filter.
fn filtered_threads(
    rows: &[(String, String, bool)],
    query: &str,
    has_draft: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    enum Scope {
        All,
        Draft,
        Review,
        Work,
        Both,
    }
    let query = query.trim().to_lowercase();
    let (first, tail) = query
        .split_once(char::is_whitespace)
        .unwrap_or((&query, ""));
    let (scope, text) = match first {
        "@review" => (Scope::Review, tail.trim_start()),
        "@draft" => (Scope::Draft, tail.trim_start()),
        "@work" => (Scope::Work, tail.trim_start()),
        "@both" => (Scope::Both, tail.trim_start()),
        "@@review" | "@@draft" | "@@work" | "@@both" => (Scope::All, &query[1..]),
        _ => (Scope::All, query.as_str()),
    };
    rows.iter()
        .filter_map(|(id, title, review)| {
            if !text.is_empty()
                && !title.to_lowercase().contains(text)
                && !id.to_lowercase().contains(text)
            {
                return None;
            }
            let draft = has_draft(id);
            match scope {
                Scope::Review if !review => return None,
                Scope::Draft if !draft => return None,
                Scope::Work if !draft && !review => return None,
                Scope::Both if !draft || !review => return None,
                _ => {}
            }
            let label = match (draft, review) {
                (true, true) => format!("【草稿】【审查】{title}"),
                (true, false) => format!("【草稿】{title}"),
                (false, true) => format!("【审查】{title}"),
                (false, false) => title.clone(),
            };
            Some((id.clone(), label))
        })
        .collect()
}

// Replacing the model while the popup is open can redirect an in-flight
// gesture to another thread, even if the two titles are identical.
fn hold_thread_rows(threads: &gtk::DropDown, sync: Rc<dyn Fn()>) -> Rc<dyn Fn()> {
    let Some(popup) = std::iter::successors(threads.first_child(), |w| w.next_sibling())
        .find_map(|child| child.downcast::<gtk::Popover>().ok())
    else {
        return sync;
    };
    let pending = Rc::new(Cell::new(false));
    let closing = Rc::new(Cell::new(false));
    let refresh = {
        let pending = pending.clone();
        let closing = closing.clone();
        let popup = popup.downgrade();
        Rc::new(move || {
            if closing.get() || popup.upgrade().is_some_and(|p| p.is_visible()) {
                pending.set(true);
            } else {
                sync();
            }
        })
    };
    let flush = refresh.clone();
    popup.connect_closed(move |_| {
        // GTK may notify the selection after closing. Even a rejected
        // resume must not replace the model inside that notification.
        if !closing.replace(true) {
            let closing = closing.clone();
            let pending = pending.clone();
            let flush = flush.clone();
            glib::idle_add_local_once(move || {
                closing.set(false);
                if pending.replace(false) {
                    flush();
                }
            });
        }
    });
    refresh
}

fn selected_thread(active: Option<&str>, rows: &[(String, String)]) -> Option<u32> {
    match active {
        None => Some(0),
        Some(id) => rows
            .iter()
            .position(|(candidate, _)| candidate == id)
            .map(|index| (index + 1) as u32),
    }
}

fn retryable_history(snapshot: &Snapshot) -> Option<&str> {
    if snapshot.error.is_some()
        && snapshot.entries.is_empty()
        && can_send(
            snapshot.ready,
            snapshot.running,
            snapshot.approval.is_some(),
        )
    {
        snapshot.thread_id.as_deref()
    } else {
        None
    }
}

fn begin_thread_switch(editor: &gtk::TextView) {
    editor.reset_im_context();
    editor.set_editable(false);
    // Move focus during the user's action. A later server response can then
    // unlock the draft without taking focus back from another control.
    editor.grab_focus();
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
    token_badge.set_wrap(false);
    token_badge.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    token_badge.set_width_chars(8);
    token_badge.set_hexpand(false);
    token_badge.set_visible(false);
    header_row.append(&heading);
    header_row.append(&token_badge);
    outer.append(&header_row);

    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    toolbar.add_css_class("codex-toolbar");
    let thread_filter = gtk::SearchEntry::new();
    thread_filter.set_placeholder_text(Some("筛选历史…"));
    thread_filter.set_tooltip_text(Some(
        "按标题或 ID 筛选。@draft 找草稿，@review 找审查记录，@work 找任一标记，@both 找同时带两种标记的会话。\n可加空格和关键词。用双 @ 搜索字面内容。不会搜索批注或草稿正文。"
    ));
    thread_filter.set_width_chars(10);
    let threads = gtk::DropDown::from_strings(&["新对话"]);
    threads.set_hexpand(true);
    let refresh_threads = gtk::Button::with_label("刷新");
    refresh_threads.set_tooltip_text(Some("刷新当前项目的历史会话列表"));
    let new_thread = gtk::Button::with_label("新对话");
    new_thread.set_tooltip_text(Some("开启新的对话（Ctrl+N）"));
    let archive_thread = gtk::Box::new(gtk::Orientation::Horizontal, 0);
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
    toolbar.append(&interrupt);
    toolbar.append(&reconnect);
    outer.append(&toolbar);

    let progress = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let status = chrome_label("正在启动 Codex…");
    status.set_accessible_role(gtk::AccessibleRole::Status);
    status.set_wrap(false);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_width_chars(7);
    progress.append(&status);
    let plan = ProgressMenu::new(&progress, true);
    let reasoning = ProgressMenu::new(&progress, false);
    progress.append(&model_drop);
    progress.append(&effort_drop);
    outer.append(&progress);
    let error = chrome_label("");
    error.add_css_class("error");
    error.set_visible(false);
    outer.append(&error);

    let retry_history = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    retry_history.set_halign(gtk::Align::Center);
    retry_history.set_visible(false);
    outer.append(&retry_history);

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
    let approval_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let approval_title = chrome_label("需要批准");
    approval_title.add_css_class("heading");
    approval_title.set_wrap(false);
    approval_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    approval_header.append(&approval_title);
    let decisions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    approval_header.append(&decisions);
    approval_box.append(&approval_header);
    let approval_text = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .build();
    approval_text.update_property(&[gtk::accessible::Property::Label("审批请求原文")]);
    let approval_scroll = gtk::ScrolledWindow::new();
    approval_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    approval_scroll.set_min_content_height(96);
    approval_scroll.set_vexpand(true);
    approval_scroll.set_child(Some(&approval_text));
    approval_box.append(&approval_scroll);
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
    // Keep local feedback visible across app-server status updates.
    let overflow = chrome_label(DRAFT_TOO_LONG);
    overflow.add_css_class("error");
    overflow.set_visible(false);
    composer.append(&overflow);

    let send_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let permissions = gtk::DropDown::from_strings(&Permission::ALL.map(Permission::label));
    permissions.set_tooltip_text(Some(
        "当前对话权限 · 完全访问允许跨项目读写、联网和执行命令，无需逐次批准",
    ));
    permissions.set_selected(1);
    permissions.set_sensitive(false);
    let attach_image = gtk::Button::with_label("附图…");
    attach_image.set_tooltip_text(Some("选择当前项目内的 PNG/JPEG/WebP/GIF 图片随消息发送"));
    const IDLE_HINT: &str = "Ctrl+V 附图 · Ctrl+Enter 发送 · Esc 中断";
    const PENDING_HINT: &str = "送达待确认 · 可写下一条，不会自动发送";
    let recover = gtk::Button::new();
    recover.set_visible(false);
    recover.set_tooltip_text(Some(
        "循环切换此会话的暂存草稿，保留文字和附图。未确认的消息可能已送达，重发前请核对记录。",
    ));
    let hint = chrome_label(IDLE_HINT);
    hint.set_wrap(false);
    hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
    hint.set_tooltip_text(Some(IDLE_HINT));
    hint.add_css_class("dim-label");
    let send = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    send_row.append(&permissions);
    send_row.append(&attach_image);
    send_row.append(&recover);
    send_row.append(&hint);
    let steer_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    send_row.append(&steer_slot);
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

    send.set_sensitive(false);
    archive_thread.set_sensitive(false);
    for button in [
        &interrupt,
        &new_thread,
        &refresh_threads,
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
    let all_threads = Rc::new(RefCell::new(Vec::<(String, String, bool)>::new()));
    let archiving = Rc::new(Cell::new(false));
    let visible_threads: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let active_thread_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let model_options: Rc<RefCell<Vec<ModelOption>>> = Rc::new(RefCell::new(Vec::new()));
    let effort_options: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let updating = Rc::new(Cell::new(false));
    let revision: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));

    let reading_image = Rc::new(Cell::new(false));
    let composing = Rc::new(Cell::new(false));
    let steering = {
        let client = client.clone();
        let error = error.downgrade();
        let project = project.clone();
        steer::Control::new(
            &steer_slot,
            &editor,
            &reading_image,
            &composing,
            move |thread, token, text| {
                let state = client.borrow();
                let Some(client) = state.as_ref() else {
                    return false;
                };
                let now = client.snapshot();
                if Path::new(&now.root) != project
                    || now.thread_id.as_deref() != Some(thread)
                    || steer::available(&now) != Some(token)
                {
                    return false;
                }
                if let Err(message) = client.steer(token, text) {
                    if let Some(error) = error.upgrade() {
                        error.set_text(&message);
                        error.set_visible(true);
                    }
                    return false;
                }
                true
            },
        )
    };
    let sync_send_button = {
        let steering = Rc::downgrade(&steering);
        let reading_image = reading_image.clone();
        let bar = attached_bar.downgrade();
        let send = send.downgrade();
        let editor = editor.downgrade();
        let can_submit = can_submit.clone();
        Rc::new(move || {
            let (Some(send), Some(editor)) = (send.upgrade(), editor.upgrade()) else {
                return;
            };
            let buffer = editor.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let images = bar.upgrade().is_some_and(|b| b.is_visible());
            send.set_sensitive(
                can_submit.get() && !reading_image.get() && (!text.trim().is_empty() || images),
            );
            if let Some(steering) = steering.upgrade() {
                steering.sync(&text, images);
            }
        })
    };
    {
        let sync = sync_send_button.clone();
        let steering = Rc::downgrade(&steering);
        attached_bar.connect_visible_notify(move |_| {
            if let Some(steering) = steering.upgrade() {
                steering.input_changed();
            }
            sync();
        });
    }
    let new_buffer = {
        let steering = Rc::downgrade(&steering);
        let sync = sync_send_button.clone();
        let overflow = overflow.clone();
        move || {
            let buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
            let sync = sync.clone();
            let overflow = overflow.clone();
            let steering = steering.clone();
            buffer.connect_changed(move |_| {
                if let Some(steering) = steering.upgrade() {
                    steering.input_changed();
                }
                overflow.set_visible(false);
                sync();
            });
            buffer
        }
    };
    let drafts = Rc::new(RefCell::new(drafts::Drafts::new(
        project.clone(),
        new_buffer(),
    )));
    editor.set_buffer(Some(&drafts.borrow().active.buffer));

    let show_draft = {
        let drafts = drafts.clone();
        let editor = editor.downgrade();
        let recover = recover.downgrade();
        let overflow = overflow.clone();
        let bar = attached_bar.clone();
        let sync = sync_send_button.clone();
        Rc::new(move || {
            let (Some(editor), Some(recover)) = (editor.upgrade(), recover.upgrade()) else {
                return;
            };
            let buffer = drafts.borrow().active.buffer.clone();
            if editor.buffer() != buffer {
                overflow.set_visible(false);
                editor.set_buffer(Some(&buffer));
                editor.scroll_mark_onscreen(&buffer.get_insert());
            }
            let count = drafts.borrow().saved_count();
            recover.set_visible(count > 0);
            if count > 0 {
                recover.set_label(&format!("切换暂存草稿 ({count})"));
            }
            rebuild_attachment_chips(&bar, &drafts);
            sync();
        })
    };
    {
        let drafts = drafts.clone();
        let editor = editor.downgrade();
        let show = show_draft.clone();
        let revision = revision.clone();
        recover.connect_clicked(move |button| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if !button.is_visible() || !button.is_sensitive() || !editor.is_editable() {
                return;
            }
            editor.reset_im_context();
            let has_text = editor.buffer().char_count() != 0;
            if drafts.borrow_mut().cycle_saved(has_text) {
                // Rebind the running turn to this draft even if the server
                // remains silent. The retired generation cannot submit.
                revision.set(None);
                show();
                editor.grab_focus();
            }
        });
    }

    let sync_threads_dropdown: Rc<dyn Fn()> = {
        let threads = threads.downgrade();
        let thread_filter = thread_filter.downgrade();
        let all_threads = all_threads.clone();
        let visible_threads = visible_threads.clone();
        let active_thread_id = active_thread_id.clone();
        let updating = updating.clone();
        let drafts = drafts.clone();
        let previous_flags = Cell::new((false, false));
        Rc::new(move || {
            let (Some(threads), Some(thread_filter)) = (threads.upgrade(), thread_filter.upgrade())
            else {
                return;
            };
            let drafts = drafts.borrow();
            let marked = drafts.parked_for(None);
            let filtered = filtered_threads(&all_threads.borrow(), &thread_filter.text(), |id| {
                drafts.parked_for(Some(id))
            });
            drop(drafts);
            // GTK auto-selects row zero in a non-empty model, even when
            // asked to select INVALID_LIST_POSITION. Keep a hidden owner
            // separate from the real new-thread action and server results.
            let selected = selected_thread(active_thread_id.borrow().as_deref(), &filtered);
            let flags = (marked, selected.is_none());
            let placeholder = (filtered.len() + 1) as u32;
            updating.set(true);
            if previous_flags.replace(flags) != flags || *visible_threads.borrow() != filtered {
                let mut names = Vec::with_capacity(filtered.len() + 2);
                names.push(if marked {
                    "【草稿】新对话"
                } else {
                    "新对话"
                });
                for (_, title) in &filtered {
                    names.push(title.as_str());
                }
                if selected.is_none() {
                    names.push("当前对话（列表外）");
                }
                threads.set_model(Some(&gtk::StringList::new(&names)));
                *visible_threads.borrow_mut() = filtered;
            }
            threads.set_selected(selected.unwrap_or(placeholder));
            updating.set(false);
        })
    };
    let sync_threads_dropdown = hold_thread_rows(&threads, sync_threads_dropdown);
    {
        let sync = sync_threads_dropdown.clone();
        thread_filter.connect_search_changed(move |_| sync());
    }

    bind_image_paste(
        &editor,
        &drafts,
        &attached_bar,
        &error,
        reading_image.clone(),
        sync_send_button.clone(),
    );
    {
        let client = client.clone();
        let updating = updating.clone();
        let error = error.clone();
        let parent = window.downgrade();
        permissions.connect_selected_notify(move |drop| {
            if updating.get() || !drop.is_sensitive() {return;}
            let Some(&permission) = Permission::ALL.get(drop.selected() as usize) else { return };
            let Some(before) = client.borrow().as_ref().map(Client::snapshot) else { return };
            // Display only acknowledged permissions, including while confirming.
            updating.set(true);
            drop.set_selected(before.permission as u32);
            updating.set(false);
            if permission == before.permission { return; }
            let client = client.clone();
            let error = error.clone();
            let apply = move || {
                let guard = client.borrow();
                let Some(client) = guard.as_ref() else {return};
                if !std::sync::Arc::ptr_eq(&before, &client.snapshot()) {return;}
                if let Err(message) = client.set_permission(permission) {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            };
            if permission == Permission::Full {
                let Some(window) = parent.upgrade() else {return};
                gtk::AlertDialog::builder().message("允许本对话完全访问？")
                    .detail("Codex 可读写项目外的文件、联网并执行命令，无需逐次批准。切换对话后恢复工作区权限。")
                    .buttons(["取消","允许完全访问"]).cancel_button(0).default_button(0).modal(true).build()
                    .choose(Some(&window),None::<&gtk::gio::Cancellable>,move |answer| {
                        if matches!(answer, Ok(1)) {apply();}
                    });
            } else {apply();}
        });
    }
    {
        let window_weak = window.downgrade();
        let project_dir = project.clone();
        let drafts = drafts.clone();
        let closed = closed.clone();
        let attached_bar_ref = attached_bar.clone();
        let error_ref = error.clone();
        let editor = editor.downgrade();
        attach_image.connect_clicked(move |button| {
            if !button.is_sensitive()
                || !editor.upgrade().is_some_and(|editor| editor.is_editable())
            {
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
        let controls = decisions.downgrade();
        let evidence = approval_text.downgrade();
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
            // A held activation key must not transfer to the next request.
            if controls
                .upgrade()
                .is_some_and(|c| c.focus_child().is_some())
            {
                if let Some(evidence) = evidence.upgrade() {
                    evidence.grab_focus();
                }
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
        let show = show_draft.clone();
        let new_buffer = new_buffer.clone();
        let hint = hint.clone();
        Rc::new(move || {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if reading_image.get() || !can_submit.get() || drafts.borrow().sending() {
                return;
            }
            let buffer = editor.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            if text.trim().is_empty() && drafts.borrow().active.images.is_empty() {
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
                .and_then(|images| client.send_with_attachments(&text, images));
            match result {
                Ok(()) => {
                    // Queueing is not delivery. Retain the original buffer and
                    // attachments until a server-authored user item arrives.
                    can_submit.set(false);
                    buffer.set_modified(false);
                    drafts.borrow_mut().submitted(
                        snapshot.revision,
                        latest_user_id(&snapshot.entries),
                        new_buffer(),
                    );
                    hint.set_text(PENDING_HINT);
                    hint.set_tooltip_text(Some(PENDING_HINT));
                    show();
                    editor.grab_focus();
                }
                Err(message) => {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        })
    };
    let bind_send = {
        let do_send = do_send.clone();
        bind_draft_button(
            &send,
            &editor,
            &drafts,
            || {
                let button = gtk::Button::with_label("发送");
                button.set_focus_on_click(false);
                button.add_css_class("suggested-action");
                button
            },
            move |_| do_send(),
        )
    };
    {
        let input = editor.downgrade();
        let composing = composing.clone();
        let composing_ref = composing.clone();
        let steering = Rc::downgrade(&steering);
        let sync = sync_send_button.clone();
        editor.connect_preedit_changed(move |_, text| {
            composing_ref.set(!text.is_empty());
            if let Some(steering) = steering.upgrade() {
                steering.input_changed();
            }
            sync();
        });
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        // A held shortcut must not retry a failed turn, or send a draft
        // automatically when a pending approval finishes.
        let pressed = Rc::new(HeldShortcuts::default());
        let released = pressed.clone();
        key_ctrl.connect_key_released(move |_, key, code, _| released.release(key, code));
        let reset = pressed.clone();
        window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                reset.reset();
            }
        });
        key_ctrl.connect_key_pressed(move |controller, key, code, mods| {
            let send = send_shortcut(key, mods);
            if pressed.repeat(key, code, send) {
                return glib::Propagation::Stop;
            }
            // The input method can end preedit synchronously. Do not let
            // that same Escape reach the window's interrupt handler.
            let cancel_preedit = key == gtk::gdk::Key::Escape
                && shortcut_modifiers(mods).is_empty()
                && composing.get();
            if !send && !cancel_preedit {
                return glib::Propagation::Proceed;
            }
            let Some(editor) = input.upgrade().filter(|editor| editor.has_focus()) else {
                return glib::Propagation::Proceed;
            };
            if let Some(event) = controller.current_event() {
                let preedit = composing.get();
                if editor.im_context_filter_keypress(&event) || preedit || composing.get() {
                    return glib::Propagation::Stop;
                }
            }
            if send {
                do_send();
            }
            glib::Propagation::Stop
        });
        window.add_controller(key_ctrl);
    }

    let switch_thread = {
        let archiving = archiving.clone();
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
            let snapshot = client.snapshot();
            if id.is_some()
                && snapshot.thread_id.as_deref() == id
                && retryable_history(&snapshot).is_none()
            {
                sync_threads();
                return;
            }
            match id.map_or_else(|| client.new_thread(), |id| client.resume(id)) {
                Ok(()) => {
                    archiving.set(false);
                    // A failed resume keeps the old owner. Wait for the server
                    // before making any provisional selection editable.
                    can_submit.set(false);
                    if let Some(editor) = editor.upgrade() {
                        begin_thread_switch(&editor);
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
    let stop_turn = {
        let steering = Rc::downgrade(&steering);
        let error = error.clone();
        move |client: &Client| match client.interrupt() {
            Ok(()) => {
                // A last acknowledgment can arrive between this local stop
                // and the next snapshot. Leave the interrupted draft intact.
                if let Some(steering) = steering.upgrade() {
                    steering.reset();
                }
            }
            Err(message) => {
                error.set_text(&message);
                error.set_visible(true);
            }
        }
    };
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
    install_draft_action(&document, &find, &editor, &overflow);
    let files =
        files::FileMenu::install(&header_row, &find, &editor, &overflow, &preview, &project);
    outer.insert_child_after(files.review_row(), Some(&load_older));
    {
        let stop_turn = stop_turn.clone();
        let files = Rc::downgrade(&files);
        let client = client.clone();
        let preview_stack = preview_stack.clone();
        let switch_thread = switch_thread.clone();
        let composing = composing.clone();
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
                if files
                    .upgrade()
                    .is_some_and(|files| files.return_to_timeline())
                {
                    return glib::Propagation::Stop;
                }
                if let Some(client) = client.borrow().as_ref() {
                    if client.snapshot().running {
                        stop_turn(client);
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
        interrupt.connect_clicked(move |_| {
            if let Some(client) = client.borrow().as_ref() {
                stop_turn(client);
            }
        });
    }
    {
        let switch_thread = switch_thread.clone();
        new_thread.connect_clicked(move |_| switch_thread(None));
    }
    let show_retry = {
        let switch_thread = switch_thread.clone();
        let client = client.clone();
        let revision = revision.clone();
        bind_history_retry(&retry_history, &editor, &drafts, move |id| {
            let Some(snapshot) = client.borrow().as_ref().map(Client::snapshot) else {
                return;
            };
            if revision.get() == Some(snapshot.revision) && retryable_history(&snapshot) == Some(id)
            {
                switch_thread(Some(id));
            }
        })
    };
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
    let bind_archive = {
        let archiving = archiving.clone();
        let client = client.clone();
        let error = error.clone();
        let owner = drafts.clone();
        let can_submit = can_submit.clone();
        let input = editor.downgrade();
        let sync = sync_send_button.clone();
        bind_draft_button(
            &archive_thread,
            &editor,
            &drafts,
            || {
                let button = gtk::Button::with_label("归档");
                button.set_tooltip_text(Some("归档当前历史会话"));
                button
            },
            move |id| {
                if !can_submit.get() {
                    return;
                }
                let Some(editor) = input.upgrade() else {
                    return;
                };
                editor.reset_im_context();
                if owner.borrow().active.buffer.char_count() != 0
                    || !owner.borrow().active.images.is_empty()
                    || owner.borrow().saved_count() != 0
                {
                    error.set_text("请先处理当前会话的草稿、暂存消息和附图，再归档。");
                    error.set_visible(true);
                    return;
                }
                if let (Some(client), Some(id)) = (client.borrow().as_ref(), id) {
                    if client.snapshot().thread_id.as_deref() != Some(id) {
                        return;
                    }
                    match client.archive_thread(id) {
                        Ok(()) => {
                            archiving.set(true);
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
            },
        )
    };
    {
        let client = client.clone();
        let error = error.clone();
        let model_options = model_options.clone();
        let updating = updating.clone();
        model_drop.connect_selected_notify(move |drop| {
            if updating.get() {
                return;
            }
            let models = model_options.borrow();
            let Some(chosen) = models.get(drop.selected() as usize) else {
                return;
            };
            let effort = chosen
                .default_effort
                .clone()
                .or_else(|| chosen.efforts.first().cloned());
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
        let show = show_draft.clone();
        let send = bind_send.clone();
        let archive = bind_archive.clone();
        let archiving = archiving.clone();
        reconnect.connect_clicked(move |_| {
            archiving.set(false);
            let has_text = drafts.borrow().active.buffer.char_count() != 0;
            drafts.borrow_mut().disconnect(has_text);
            show();
            send();
            archive();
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
        let files = Rc::downgrade(&files);
        window.connect_close_request(move |window| {
            let unsent = {
                let book = drafts.borrow();
                book.has_drafts(book.active.buffer.char_count() != 0)
            };
            let has_notes = files.upgrade().is_some_and(|menu| menu.has_notes());
            if !closed.get() && (unsent || has_notes) {
                if !confirming.replace(true) {
                    let dialog = gtk::AlertDialog::builder()
                        .message("关闭并丢弃草稿和批注？")
                        .detail("关闭此项目窗口将清除所有会话的草稿、附图选择和批注，包括正在编辑的批注。尚未确认送达的消息也会从窗口中移除。")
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
            steering.reset();
            can_submit.set(false);
            sync_send_button();
            interrupt.set_sensitive(false);
            new_thread.set_sensitive(false);
            refresh_threads.set_sensitive(false);
            archive_thread.set_sensitive(false);
            attach_image.set_sensitive(false);
            show_retry(false);
            load_older.set_sensitive(false);
            threads.set_sensitive(false);
            thread_filter.set_sensitive(false);
            model_drop.set_sensitive(false);
            permissions.set_sensitive(false);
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
        reasoning.update(snapshot.reasoning_summary.as_deref(), |text| {
            format!(
                "思考 · {}",
                text.trim_start().lines().next().unwrap_or_default()
            )
        });
        if let Some(summary) = &snapshot.token_summary {
            token_badge.set_text(summary);
            token_badge.set_tooltip_text(Some(summary));
            token_badge.set_visible(true);
        } else {
            token_badge.set_visible(false);
        }
        plan.update(snapshot.active_plan.as_deref(), plan_caption);
        if *active_thread_id.borrow() != snapshot.thread_id
            && !drafts.borrow().assigning_thread(&snapshot.thread_id)
        {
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
        let late_edit = drafts
            .borrow()
            .pending_buffer()
            .is_some_and(|b| b.is_modified());
        let change = drafts.borrow_mut().reconcile(
            frame,
            buffer.char_count() != 0 || composing.get(),
            late_edit,
            &new_buffer,
        );
        if change == drafts::Change::Unconfirmed {
            let warning = "尚未确认送达，已保留草稿。重发前请核对会话记录。";
            if let Some(message) = &snapshot.error {
                error.set_text(&format!("{message}\n{warning}"));
            } else {
                error.set_text(warning);
            }
            error.set_visible(true);
        }
        let sending = drafts.borrow().sending();
        let generation = drafts.borrow().generation();
        if chip_generation.replace(generation) != generation || change != drafts::Change::Unchanged
        {
            show_draft();
        }
        let editable = snapshot.ready || snapshot.running || disconnected;
        editor.set_editable(editable);
        recover.set_sensitive(editable);
        attached_bar.set_sensitive(editable);
        steering.observe(&snapshot, &drafts);
        let message = if snapshot.approval.is_some() {
            "等待审批 · 可写下一条，不会自动发送"
        } else if sending {
            PENDING_HINT
        } else if steering.waiting() {
            "补充待确认 · 可继续编辑，不会自动发送"
        } else if snapshot.running {
            "回复中 · 可写下一条，不会自动发送"
        } else if disconnected {
            "连接已断开 · 草稿保留在本窗口"
        } else {
            IDLE_HINT
        };
        if hint.text() != message {
            hint.set_text(message);
            hint.set_tooltip_text(Some(message));
        }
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
        attach_image.set_sensitive(editable && !disconnected);
        threads.set_sensitive(idle);
        thread_filter.set_sensitive(idle);
        show_retry(idle && retryable_history(&snapshot).is_some());
        load_older.set_visible(snapshot.has_more_turns);
        load_older.set_sensitive(idle && snapshot.has_more_turns);
        interrupt.set_sensitive(snapshot.running);

        updating.set(true);
        permissions.set_selected(snapshot.permission as u32);
        permissions.set_sensitive(idle);
        updating.set(false);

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

        let switched = *active_thread_id.borrow() != snapshot.thread_id;
        if switched {
            bind_send();
            bind_archive();
            // Missing from the bounded thread list alone does not mean
            // archived. Retire a review only after our archive took effect.
            let archived = archiving.replace(false) && snapshot.thread_id.is_none();
            files.switch_review_thread(active_thread_id.borrow().as_deref(), &snapshot, archived);
            find.reset();
        }
        *all_threads.borrow_mut() = snapshot
            .threads
            .iter()
            .map(|thread| {
                (
                    thread.id.clone(),
                    thread.title.clone(),
                    files.parked_review(&thread.id),
                )
            })
            .collect();
        *active_thread_id.borrow_mut() = snapshot.thread_id.clone();
        sync_threads_dropdown();

        let approval_changed =
            displayed_approval.get() != snapshot.approval.as_ref().map(|a| a.token);
        if approval_changed && decisions.focus_child().is_some() {
            approval_text.grab_focus();
        }
        sync_decisions(
            &decisions,
            &displayed_approval,
            snapshot.approval.as_ref().map(|approval| approval.token),
            &decide,
        );
        if let Some(approval) = &snapshot.approval {
            approval_box.set_visible(true);
            let pending = snapshot.approvals_pending.max(1);
            let summary = jterm_core::review_input::safe_inline_display(&approval.summary, 256);
            approval_title.set_text(&format!("需要批准 · 1 / {pending} · {summary}"));
            if approval_changed {
                input_scroll.set_min_content_height(64);
                input_scroll.set_max_content_height(86);
                let buffer = approval_text.buffer();
                buffer.set_text(&approval_body(approval));
                buffer.place_cursor(&buffer.start_iter());
                approval_scroll.vadjustment().set_value(0.0);
            }
        } else {
            if approval_changed {
                input_scroll.set_max_content_height(180);
                input_scroll.set_min_content_height(78);
                approval_text.buffer().set_text("");
            }
            approval_box.set_visible(false);
        }

        let files_changed = update_entries(
            &find,
            &document,
            &snapshot.entries,
            switched,
            &expanded,
            &preview,
            &preview_project,
        );
        files.refresh_review_thread(snapshot.ready, files_changed);
        glib::ControlFlow::Continue
    });
    window.present();
    editor.grab_focus();
}

#[cfg(test)]
mod composer_tests {
    use super::*;
    use gtk::gdk::{Key, ModifierType as Mods};

    #[test]
    fn additions_preserve_text_and_charge_utf8_and_quote_overhead() {
        assert_eq!(draft_addition("", " 缩进\n", false).unwrap(), " 缩进\n");
        assert_eq!(draft_addition("x", "问", false).unwrap(), "\n\n问");
        assert_eq!(
            draft_addition("x", "甲\r\n\r乙\n", true).unwrap(),
            "\n\n> 甲\n> \n> 乙\n> \n\n"
        );
        for (ending, missing) in [
            ("", 2),
            ("\n", 1),
            ("\r\n", 1),
            ("\n\n", 0),
            ("\r\n\r\n", 0),
            ("\n\n\n", 0),
        ] {
            let draft = "x".repeat(MAX_PROMPT_BYTES - "问".len() - missing - ending.len()) + ending;
            assert_eq!(
                draft_addition(&draft, "问", false).unwrap(),
                "\n".repeat(missing) + "问"
            );
            assert!(draft_addition(&("x".to_owned() + &draft), "问", false).is_none());
        }
        assert!(draft_addition(&"x".repeat(MAX_PROMPT_BYTES - 8), "问", true).is_none());
    }

    #[test]
    fn fenced_quotes_outgrow_backticks_preserve_whitespace_and_check_language() {
        assert_eq!(
            fenced_code("c++", " \r\n````\r"),
            "`````c++\n \n````\n\n`````\n\n"
        );
        for unsafe_tag in ["lang foo", "bad`", "{.x}", "x\ny", "<i>", &"a".repeat(25)] {
            assert_eq!(fenced_code(unsafe_tag, "x"), "```\nx\n```\n\n");
        }
        let code = fenced_code("rust", "文");
        let draft = "x".repeat(MAX_PROMPT_BYTES - code.len() - 2);
        assert!(draft_addition(&draft, &code, false).is_some());
        assert!(draft_addition(&(draft + "x"), &code, false).is_none());
    }

    #[test]
    fn summary_and_preview_never_replace_the_frozen_approval_evidence() {
        assert_eq!(
            plan_caption("summary\n✓ start\n▸ 中间\n○ end"),
            "计划 1/3 · 中间"
        );
        assert_eq!(plan_caption("summary\nmore"), "计划 · summary");
        let mut approval = Approval {
            token: 9,
            kind: "command".into(),
            command: "short…".into(),
            cwd: "/tmp".into(),
            summary: "command".into(),
            diff: String::new(),
            paths: Vec::new(),
            text: serde_json::json!({"command":format!("{} end", "x".repeat(6000))}).to_string(),
        };
        assert!(approval_body(&approval).ends_with(&approval.text));
        approval.kind = "file".into();
        approval.diff = "+ abbreviated".into();
        approval.text = serde_json::json!({"changes":[{"diff": "+ <i>tail</i>"}]}).to_string();
        assert!(approval_body(&approval).ends_with(&approval.text));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn image_paste_attaches_in_memory_and_text_paste_remains_native() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let editor = gtk::TextView::new();
        window.set_child(Some(&editor));
        window.present();
        editor.grab_focus();
        let wait = |done: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(4));
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        wait(&|| editor.has_focus());
        let drafts = Rc::new(RefCell::new(drafts::Drafts::new(
            "/project".into(),
            editor.buffer(),
        )));
        let bar = gtk::FlowBox::new();
        let error = gtk::Label::new(None);
        let reading = Rc::new(Cell::new(false));
        bind_image_paste(
            &editor,
            &drafts,
            &bar,
            &error,
            reading.clone(),
            Rc::new(|| {}),
        );
        let png = gtk::gdk::MemoryTexture::new(
            1,
            1,
            gtk::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[80, 90, 100, 255]),
            4,
        );
        let provider = gtk::gdk::ContentProvider::for_bytes("image/png", &png.save_to_png_bytes());
        editor.clipboard().set_content(Some(&provider)).unwrap();
        editor.emit_paste_clipboard();
        wait(&|| !reading.get());
        let images = drafts.borrow().images_for_send().unwrap();
        assert_eq!(images.len(), 1, "{}", error.text());
        assert!(matches!(
            &images[0],
            jterm_core::codex_ide::Attachment::Pasted(_)
        ));
        assert!(bar.first_child().is_some());
        assert_eq!(editor.buffer().char_count(), 0);
        editor.clipboard().set_text("原文");
        editor.emit_paste_clipboard();
        wait(&|| editor.buffer().char_count() == 2);
        assert_eq!(drafts.borrow().active.images.len(), 1);
        window.close();
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn composer_appends_only_current_text_and_respects_the_editor_lock() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&outer));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let scroll = gtk::ScrolledWindow::new();
        let document = gtk::Box::new(gtk::Orientation::Vertical, 4);
        scroll.set_child(Some(&document));
        let editor = gtk::TextView::new();
        let overflow = chrome_label(DRAFT_TOO_LONG);
        overflow.set_visible(false);
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let find = find::MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &gtk::Stack::new(),
            expanded.clone(),
        );
        install_draft_action(&document, &find, &editor, &overflow);
        let preview: NativePreview = Rc::new(|_, _| panic!("cannot open attachments"));
        let apply = |entries: &[Entry], switched| {
            update_entries(
                &find,
                &document,
                entries,
                switched,
                &expanded,
                &preview,
                Path::new("/tmp"),
            );
        };
        let row = |id, kind: &str, text: &str| Entry {
            id,
            kind: kind.into(),
            text: text.into(),
            details: String::new(),
            status: String::new(),
            item_type: String::new(),
            paths: vec!["old.png".into()],
        };
        let mut entries = vec![
            row(9, "user", "  提问"),
            row(2, "assistant", ""),
            row(3, "activity", "命令"),
            row(0, "user", "待确认"),
        ];
        apply(&entries, true);
        window.present();
        let button = |i: usize| find.rows.borrow()[i].compose.clone();
        let reuse = button(0).unwrap();
        let quote = button(1).unwrap();
        assert!(!quote.is_visible());
        assert!(button(2).is_none() && button(3).is_none());
        let buffer = editor.buffer();
        let text = || buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        buffer.set_text("原草稿 ");
        buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
        editor.set_editable(false);
        assert!(!reuse.is_sensitive());
        reuse.emit_clicked();
        assert_eq!(text(), "原草稿 ");
        editor.set_editable(true);
        reuse.emit_clicked();
        assert_eq!(text(), "原草稿 \n\n  提问");
        entries[1].text.push_str("**回复**\n\n正文");
        apply(&entries, false);
        assert!(quote.is_visible());
        quote.emit_clicked();
        assert_eq!(text(), "原草稿 \n\n  提问\n\n> **回复**\n> \n> 正文\n\n");
        assert_eq!(buffer.cursor_position(), buffer.char_count());
        assert!(editor.is_focus());
        buffer.undo();
        assert_eq!(text(), "原草稿 \n\n  提问");
        // A retired streamed card must not address its replacement by ordinal.
        entries[1]
            .text
            .push_str("\n\n~~~rust\nfirst\n~~~\n\n~~~js\nsecond");
        apply(&entries, false);
        let quote_last_block = || {
            let rows = find.rows.borrow();
            let body = rows[1].body_box.as_ref().unwrap();
            let header = body.last_child().unwrap().first_child().unwrap();
            header
                .last_child()
                .unwrap()
                .prev_sibling()
                .and_downcast::<gtk::Button>()
                .unwrap()
        };
        let old_code = quote_last_block();
        entries[1].text.push_str(" tail\n~~~");
        apply(&entries, false);
        old_code.emit_clicked();
        assert_eq!(text(), "原草稿 \n\n  提问");
        let code = quote_last_block();
        editor.set_editable(false);
        assert!(!code.is_sensitive());
        editor.set_editable(true);
        code.emit_clicked();
        assert_eq!(text(), "原草稿 \n\n  提问\n\n```js\nsecond tail\n```\n\n");
        assert_eq!(buffer.cursor_position(), buffer.char_count());
        append_draft_text(&editor, &overflow, "src/demo.rs", false);
        assert!(text().ends_with("second tail\n```\n\nsrc/demo.rs"));
        buffer.undo();
        assert!(text().ends_with("second tail\n```\n\n"));
        reuse.emit_clicked();
        assert!(text().ends_with("second tail\n```\n\n  提问"));
        buffer.set_text(&"x".repeat(MAX_PROMPT_BYTES - 1));
        code.emit_clicked();
        assert!(overflow.is_visible());
        overflow.set_visible(false);
        quote.emit_clicked();
        assert_eq!(text().len(), MAX_PROMPT_BYTES - 1);
        assert!(overflow.is_visible());
        apply(&[row(9, "user", "同一 ID 的其他提问")], true);
        buffer.set_text("新会话");
        reuse.emit_clicked();
        code.emit_clicked();
        assert_eq!(text(), "新会话");
        window.close();
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn draft_buttons_retire_before_delayed_keyboard_activation() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&root));
        let editor = gtk::TextView::new();
        let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&editor);
        root.append(&slot);
        let drafts = Rc::new(RefCell::new(drafts::Drafts::new(
            "/project".into(),
            editor.buffer(),
        )));
        let history = Rc::new(RefCell::new(Vec::new()));
        let log = history.clone();
        let refresh = bind_draft_button(
            &slot,
            &editor,
            &drafts,
            || gtk::Button::with_label("发送"),
            move |thread| log.borrow_mut().push(thread.map(str::to_owned)),
        );
        let button = || slot.first_child().and_downcast::<gtk::Button>().unwrap();
        let new_buffer = || gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        let observe = |thread, revision, finished| {
            drafts.borrow_mut().reconcile(
                drafts::Frame {
                    thread,
                    revision,
                    last_user_id: 0,
                    finished,
                },
                true,
                false,
                new_buffer,
            );
            let active = drafts.borrow().active.buffer.clone();
            if active != editor.buffer() {
                editor.set_buffer(Some(&active));
            }
        };
        window.present();
        editor.buffer().set_text("first draft");
        let a = button();
        a.emit_activate();
        slot.set_sensitive(false);
        observe(Some("b"), 1, true);
        slot.set_sensitive(true);
        editor.buffer().set_text("second draft");
        a.emit_clicked();
        assert!(history.borrow().is_empty());
        let b = button();
        b.emit_clicked();
        assert_eq!(*history.borrow(), [Some("b".into())]);
        drafts.borrow_mut().submitted(1, 0, new_buffer());
        observe(Some("b"), 2, false);
        editor.buffer().set_text("third draft");
        observe(Some("b"), 3, true);
        let c = button();
        c.emit_activate();
        assert!(drafts.borrow_mut().cycle_saved(true));
        editor.set_buffer(Some(&drafts.borrow().active.buffer));
        b.emit_clicked();
        c.emit_clicked();
        let before_reconnect = button();
        drafts.borrow_mut().disconnect(true);
        before_reconnect.emit_clicked();
        refresh();
        before_reconnect.emit_clicked();
        assert_eq!(history.borrow().len(), 1);
        assert_eq!(editor.buffer().char_count(), 12);

        // GTK can deliver the keyboard click after the retry control has
        // disappeared and been shown for another failure.
        let attempts = Rc::new(RefCell::new(Vec::new()));
        let log = attempts.clone();
        let show_retry = bind_history_retry(&slot, &editor, &drafts, move |id| {
            log.borrow_mut().push(id.to_owned());
        });
        observe(Some("first"), 4, true);
        show_retry(true);
        let first = button();
        first.emit_activate();
        show_retry(false);
        observe(Some("second"), 5, true);
        show_retry(true);
        first.emit_clicked();
        let stale = button();
        stale.emit_activate();
        show_retry(true);
        stale.emit_clicked();
        assert!(attempts.borrow().is_empty());
        button().emit_clicked();
        assert_eq!(*attempts.borrow(), ["second"]);
        window.close();
    }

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
    fn history_filters_match_flags_and_original_titles_or_ids_in_list_order() {
        let rows = [
            ("Job-A".into(), "支付 Café".into(), true),
            ("Job-B".into(), "支付".into(), false),
            ("Job-C".into(), "修复 @draft".into(), true),
            ("Job-D".into(), "【审查】".into(), false),
        ];
        let search = |q| filtered_threads(&rows, q, |id| matches!(id, "Job-B" | "Job-C"));
        let ids = |q| search(q).into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids("  "), ["Job-A", "Job-B", "Job-C", "Job-D"]);
        assert_eq!(ids("  @ReView  "), ["Job-A", "Job-C"]);
        assert_eq!(ids("@DRAFT"), ["Job-B", "Job-C"]);
        assert_eq!(ids("@WORK"), ["Job-A", "Job-B", "Job-C"]);
        assert_eq!(ids("@work 支付"), ["Job-A", "Job-B"]);
        assert_eq!(ids(" @BoTh  JOB-c "), ["Job-C"]);
        assert!(ids("@both 支付").is_empty());
        let reviews = search("@review");
        assert_eq!(selected_thread(None, &reviews), Some(0));
        assert_eq!(selected_thread(Some("Job-B"), &reviews), None);
        assert_eq!(selected_thread(Some("Job-C"), &reviews), Some(2));
        assert_eq!(ids("@review　 支付 CAFÉ "), ["Job-A"]);
        assert_eq!(ids("@draft\t job-b"), ["Job-B"]);
        assert_eq!(ids("@review @draft"), ["Job-C"]);
        assert_eq!(search("job-C")[0].1, "【草稿】【审查】修复 @draft");
        assert_eq!(ids("【审查】"), ["Job-D"]);
        assert!(ids("@draft 【审查】").is_empty());
        assert!(ids("@review job-b").is_empty());
    }

    #[test]
    fn history_filters_require_a_whole_first_word_and_allow_literal_search() {
        let rows = [
            ("a".into(), "@review notes".into(), false),
            ("b".into(), "@reviewed".into(), false),
            ("c".into(), "prefix @drafted".into(), false),
            ("d".into(), "@draft".into(), false),
            ("e".into(), "@work @both".into(), false),
        ];
        let search = |q| filtered_threads(&rows, q, |_| false);
        assert!(search("@review").is_empty());
        assert!(search("@draft").is_empty());
        assert!(search("@work").is_empty());
        assert!(search("@both").is_empty());
        assert_eq!(search("@@WORK")[0].0, "e");
        assert_eq!(search("@@both")[0].0, "e");
        assert_eq!(search(" @reviewed "), [("b".into(), "@reviewed".into())]);
        assert_eq!(search("@@review").len(), 2);
        assert_eq!(search("@@review NOTES")[0].0, "a");
        assert_eq!(search("@@draft").len(), 2);
        assert!(search("@@drafted").is_empty());
        assert!(search("@@reviewed").is_empty());
        assert_eq!(search("prefix @draft")[0].0, "c");
    }

    #[test]
    fn only_a_failed_empty_history_allows_retry_of_the_active_thread() {
        let mut state = Snapshot {
            ready: true,
            thread_id: Some("A".into()),
            ..Default::default()
        };
        assert_eq!(retryable_history(&state), None);
        state.error = Some("turns/list failed".into());
        assert_eq!(retryable_history(&state), Some("A"));
        state.ready = false;
        assert_eq!(retryable_history(&state), None);
        state.ready = true;
        state.entries.push(Entry {
            id: 1,
            kind: "user".into(),
            item_type: "userMessage".into(),
            text: "hello".into(),
            status: String::new(),
            details: String::new(),
            paths: vec![],
        });
        assert_eq!(retryable_history(&state), None);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn thread_refresh_waits_until_the_open_popup_finishes_selecting() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let threads = gtk::DropDown::from_strings(&["新对话", "同名", "同名"]);
        window.set_child(Some(&threads));
        window.present();
        let popup = threads.last_child().and_downcast::<gtk::Popover>().unwrap();
        let rows = Rc::new(Cell::new(["A", "B"]));
        let refresh = hold_thread_rows(&threads, {
            let rows = rows.clone();
            Rc::new(move || {
                let [a, b] = rows.get();
                rows.set([b, a]);
            })
        });
        popup.popup();
        refresh();
        refresh();
        assert_eq!(rows.get()[0], "A");
        popup.popdown();
        // A removed thread triggers an immediate refresh when resume fails.
        refresh();
        assert_eq!(rows.get()[0], "A");
        let context = glib::MainContext::default();
        for _ in 0..128 {
            if !context.iteration(false) {
                break;
            }
        }
        assert_eq!(rows.get()[0], "B");
        window.close();
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn thread_switch_focus_is_immediate_and_does_not_override_later_input() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let action = gtk::Button::with_label("新对话");
        let editor = gtk::TextView::new();
        let other = gtk::TextView::new();
        outer.append(&action);
        outer.append(&editor);
        outer.append(&other);
        window.set_child(Some(&outer));
        window.present();

        // Inspect logical focus even before the display server activates
        // this test window.
        assert!(action.grab_focus());
        begin_thread_switch(&editor);
        assert!(editor.is_focus() && !editor.is_editable());
        editor.set_buffer(Some(&gtk::TextBuffer::new(None::<&gtk::TextTagTable>)));
        editor.set_editable(true);
        assert!(editor.is_focus());

        begin_thread_switch(&editor);
        assert!(other.grab_focus());
        editor.set_buffer(Some(&gtk::TextBuffer::new(None::<&gtk::TextTagTable>)));
        editor.set_editable(true);
        assert!(other.is_focus());
        window.close();
    }

    #[test]
    fn a_held_escape_cannot_turn_into_interrupt_or_rearm_send() {
        let held = HeldShortcuts::default();
        assert!(!held.repeat(Key::Escape, 9, false));
        // The IME finishes, focus moves, or an acknowledgment arrives.
        assert!(held.repeat(Key::Escape, 9, false));
        assert!(!held.repeat(Key::Return, 36, true));
        held.release(Key::n, 57);
        assert!(held.repeat(Key::Escape, 9, false));
        held.release(Key::Escape, 9);
        assert!(held.repeat(Key::Return, 36, false));
        assert!(!held.repeat(Key::Escape, 9, false));
        held.release(Key::Return, 36);
        assert!(held.repeat(Key::Escape, 9, false));
        held.reset();
        assert!(!held.repeat(Key::Escape, 9, false));
        assert!(!held.repeat(Key::Return, 36, true));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn unconfirmed_input_copies_only_the_original_text_on_demand() {
        gtk::init().unwrap();
        let document = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let preview: NativePreview = Rc::new(|_, _| panic!("unexpected preview"));
        let render = |kind: &str, item_type: &str, text: &str| {
            append_entry(
                &document,
                &Entry {
                    id: 7,
                    kind: kind.into(),
                    item_type: item_type.into(),
                    status: "unconfirmed".into(),
                    text: text.into(),
                    details: "请核对会话记录后再决定是否重发。".into(),
                    paths: vec!["/project/local.png".into()],
                },
                &expanded,
                &preview,
                Path::new("/project"),
            )
        };
        let clipboard = document.clipboard();
        let read = || {
            glib::MainContext::default()
                .block_on(clipboard.read_text_future())
                .unwrap()
                .unwrap()
        };
        let original = "  请保留缩进\n**原文**  ";
        clipboard.set_text("之前的内容");
        let row = render("status", "unconfirmedInput", original);
        assert!(row.question.is_none() && row.compose.is_none());
        let header = row.root.first_child().unwrap();
        let title = header.first_child().and_downcast::<gtk::Label>().unwrap();
        assert_eq!(title.text(), "发送未确认");
        let hint = header.next_sibling().and_downcast::<gtk::Label>().unwrap();
        assert_eq!(hint.text(), row.details);
        assert_eq!(row.body_label.as_ref().unwrap().text(), original);
        let copy = header.last_child().and_downcast::<gtk::Button>().unwrap();
        assert_eq!(copy.label().as_deref(), Some("复制原文"));
        assert_eq!(read(), "之前的内容");
        copy.emit_clicked();
        assert_eq!(read(), original);
        document.remove(&row.root);
        clipboard.set_text("新会话");
        copy.emit_clicked();
        for (kind, item_type, text) in [
            ("status", "unconfirmedInput", ""),
            ("status", "unconfirmedInput", " \t "),
            ("status", "other", original),
            ("notice", "unconfirmedInput", original),
        ] {
            let row = render(kind, item_type, text);
            let header = row.root.first_child().unwrap();
            assert!(header.last_child().unwrap().is::<gtk::Label>());
        }
        assert_eq!(read(), "新会话");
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
