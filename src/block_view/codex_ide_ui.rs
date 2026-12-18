//! A project-scoped native Codex app-server conversation, independent of terminal input.
use crate::codex_presentation::can_send;
use gtk::glib;
use gtk::prelude::*;
use jterm_core::codex_ide::{Client, Entry};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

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

fn choose_project(origin: &gtk::Widget, initial: Option<&std::path::Path>) {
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
    content.append(&label("选择本机项目目录，或粘贴绝对路径。"));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_text(
        &initial
            .map(std::path::Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
            .display()
            .to_string(),
    );
    let browse = gtk::Button::with_label("选择文件夹…");
    row.append(&entry);
    row.append(&browse);
    content.append(&row);
    let message = label("");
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
        let path = PathBuf::from(entry.text().as_str());
        if !path.is_absolute() || !path.is_dir() {
            message.set_text("请输入存在的本机绝对目录路径。");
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
        .cancel_button(0).default_button(0).modal(true).build();
    let parent = origin.root().and_downcast::<gtk::Window>();
    let origin = origin.downgrade();
    confirmation.choose(
        parent.as_ref(),
        None::<&gtk::gio::Cancellable>,
        move |answer| {
            if matches!(answer, Ok(1)) {
                if let Some(origin) = origin.upgrade() {
                    open(path, &origin);
                }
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

type NativePreview = Rc<dyn Fn(&gtk::Widget, &str)>;

fn append_entry(
    document: &gtk::Box,
    entry: &Entry,
    expanded: &Rc<RefCell<HashSet<u64>>>,
    preview: &NativePreview,
    project: &std::path::Path,
) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if entry.kind == "user" {
        content.add_css_class("codex-user");
        content.set_halign(gtk::Align::End);
    }
    if entry.kind != "activity" {
        let role = label(match entry.kind.as_str() {
            "user" => "你",
            "assistant" => "Codex",
            _ => "状态",
        });
        role.add_css_class("heading");
        content.append(&role);
    }
    content.append(&label(if entry.kind == "activity" {
        &entry.details
    } else {
        &entry.text
    }));
    let mut paths = entry.paths.clone();
    for link in crate::codex_conversation::links(&format!("{}\n{}", entry.text, entry.details)) {
        if !paths.contains(&link.target) {
            paths.push(link.target);
        }
    }
    for path in paths.into_iter().take(16) {
        let path = if std::path::Path::new(&path).is_absolute() {
            path
        } else {
            project.join(path).to_string_lossy().into_owned()
        };
        let title = jterm_core::review_input::safe_inline_display(
            path.rsplit('/').next().unwrap_or(&path),
            90,
        );
        let preview_button = gtk::Button::with_label(&format!("预览 · {title}"));
        preview_button.set_halign(gtk::Align::Start);
        preview_button.set_tooltip_text(Some(&jterm_core::review_input::safe_inline_display(
            &path, 512,
        )));
        let open_preview = preview.clone();
        preview_button.connect_clicked(move |button| open_preview(button.upcast_ref(), &path));
        content.append(&preview_button);
    }
    if entry.kind == "activity" {
        let fold = gtk::Expander::new(None);
        let caption = label(&entry.text);
        caption.set_selectable(false);
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption.set_wrap(false);
        fold.set_label_widget(Some(&caption));
        fold.set_tooltip_text(Some(&entry.text));
        fold.set_child(Some(&content));
        fold.set_expanded(expanded.borrow().contains(&entry.id));
        let expanded = expanded.clone();
        let id = entry.id;
        fold.connect_expanded_notify(move |fold| {
            if fold.is_expanded() {
                expanded.borrow_mut().insert(id);
            } else {
                expanded.borrow_mut().remove(&id);
            }
        });
        document.append(&fold);
    } else {
        document.append(&content);
    }
}

fn open(project: PathBuf, origin: &gtk::Widget) {
    let window = gtk::Window::builder()
        .title("Codex IDE")
        .default_width(920)
        .default_height(760)
        .build();
    window.add_css_class("codex-surface");
    if let Some(parent) = origin.root().and_downcast::<gtk::Window>() {
        window.set_transient_for(Some(&parent));
    }
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
    outer.set_margin_start(16);
    outer.set_margin_end(16);
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    let heading = label(&format!("项目 · {}", project.display()));
    outer.append(&heading);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let threads = gtk::DropDown::from_strings(&["新对话"]);
    threads.set_hexpand(true);
    let new_thread = gtk::Button::with_label("新对话");
    let interrupt = gtk::Button::with_label("中断");
    toolbar.append(&threads);
    toolbar.append(&new_thread);
    toolbar.append(&interrupt);
    outer.append(&toolbar);
    let status = label("正在启动 Codex…");
    status.set_accessible_role(gtk::AccessibleRole::Status);
    outer.append(&status);
    let error = label("");
    error.add_css_class("error");
    error.set_visible(false);
    outer.append(&error);
    let document = gtk::Box::new(gtk::Orientation::Vertical, 14);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_child(Some(&document));
    outer.append(&scroll);
    let approval_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    approval_box.add_css_class("card");
    let approval_text = label("");
    let approval_scroll = gtk::ScrolledWindow::new();
    approval_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    approval_scroll.set_min_content_height(60);
    approval_scroll.set_max_content_height(200);
    approval_scroll.set_propagate_natural_height(true);
    approval_scroll.set_child(Some(&approval_text));
    approval_box.append(&approval_scroll);
    let decisions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let allow = gtk::Button::with_label("仅允许本次");
    let deny = gtk::Button::with_label("拒绝");
    decisions.append(&allow);
    decisions.append(&deny);
    approval_box.append(&decisions);
    approval_box.set_visible(false);
    outer.append(&approval_box);
    let editor = gtk::TextView::new();
    editor.set_wrap_mode(gtk::WrapMode::WordChar);
    editor.set_accessible_role(gtk::AccessibleRole::TextBox);
    editor.update_property(&[gtk::accessible::Property::Label("Codex 消息")]);
    let input_scroll = gtk::ScrolledWindow::new();
    input_scroll.set_min_content_height(88);
    input_scroll.set_max_content_height(180);
    input_scroll.set_child(Some(&editor));
    outer.append(&input_scroll);
    let send = gtk::Button::with_label("发送");
    send.add_css_class("suggested-action");
    send.set_halign(gtk::Align::End);
    outer.append(&send);
    let hint = label("消息只发送到此项目的 Codex 会话。审批需要明确选择；关闭窗口结束独立服务。");
    hint.add_css_class("dim-label");
    outer.append(&hint);
    let pages = gtk::Stack::new();
    pages.add_named(&outer, Some("conversation"));
    window.set_child(Some(&pages));
    let preview = crate::local_preview::native_conversation_preview(&pages);
    for button in [&send, &interrupt, &new_thread, &allow, &deny] {
        button.set_sensitive(false);
    }
    threads.set_sensitive(false);
    let client: Rc<RefCell<Option<Client>>> = Rc::new(RefCell::new(None));
    let closed = Rc::new(Cell::new(false));
    let token = Rc::new(Cell::new(None));
    let decided = Rc::new(Cell::new(None));
    let thread_ids: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let updating = Rc::new(Cell::new(false));
    for (button, allow_request) in [(&allow, true), (&deny, false)] {
        let client = client.clone();
        let token = token.clone();
        let decided = decided.clone();
        let error = error.clone();
        button.connect_clicked(move |_| {
            if let (Some(client), Some(current)) = (client.borrow().as_ref(), token.take()) {
                match client.decide(current, allow_request) {
                    Ok(()) => decided.set(Some(current)),
                    Err(message) => {
                        error.set_text(&message);
                        error.set_visible(true);
                        token.set(Some(current));
                    }
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        let editor = editor.clone();
        send.connect_clicked(move |_| {
            let buffer = editor.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            if text.trim().is_empty() {
                return;
            }
            if let Some(client) = client.borrow().as_ref() {
                match client.send(&text) {
                    Ok(()) => buffer.set_text(""),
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
        let client = client.clone();
        let error = error.clone();
        new_thread.connect_clicked(move |_| {
            if let Some(client) = client.borrow().as_ref() {
                if let Err(message) = client.new_thread() {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let error = error.clone();
        let thread_ids = thread_ids.clone();
        let updating = updating.clone();
        threads.connect_selected_notify(move |threads| {
            if updating.get() {
                return;
            }
            if let (Some(client), Some(id)) = (
                client.borrow().as_ref(),
                thread_ids.borrow().get(threads.selected() as usize),
            ) {
                if let Err(message) = client.resume(id) {
                    error.set_text(&message);
                    error.set_visible(true);
                }
            }
        });
    }
    {
        let client = client.clone();
        let closed = closed.clone();
        window.connect_close_request(move |_| {
            closed.set(true);
            client.borrow_mut().take();
            glib::Propagation::Proceed
        });
    }
    let preview_project = project.clone();
    {
        let client = client.clone();
        let closed = closed.clone();
        window.connect_destroy(move |_| {
            closed.set(true);
            client.borrow_mut().take();
        });
    }
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(Client::launch(&project));
    });
    let weak = window.downgrade();
    let revision = Cell::new(None);
    let rendered = RefCell::new(Vec::<(u64, String, String, String, Vec<String>)>::new());
    let expanded = Rc::new(RefCell::new(HashSet::new()));
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(_window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if closed.get() {
            return glib::ControlFlow::Break;
        }
        match rx.try_recv() {
            Ok(Ok(ready)) => {
                *client.borrow_mut() = Some(ready);
            }
            Ok(Err(message)) => {
                error.set_text(&message);
                error.set_visible(true);
                status.set_text("Codex 启动失败");
            }
            Err(_) => {}
        }
        let state = client.borrow();
        let Some(client) = state.as_ref() else {
            send.set_sensitive(false);
            interrupt.set_sensitive(false);
            new_thread.set_sensitive(false);
            threads.set_sensitive(false);
            return glib::ControlFlow::Continue;
        };
        let snapshot = client.snapshot();
        if revision.get() == Some(snapshot.revision) {
            return glib::ControlFlow::Continue;
        }
        revision.set(Some(snapshot.revision));
        status.set_text(&snapshot.status);
        error.set_visible(snapshot.error.is_some());
        if let Some(message) = &snapshot.error {
            error.set_text(message);
        }
        let idle = can_send(
            snapshot.ready,
            snapshot.running,
            snapshot.approval.is_some(),
        );
        send.set_sensitive(idle);
        new_thread.set_sensitive(idle);
        threads.set_sensitive(idle);
        interrupt.set_sensitive(snapshot.running);
        let ids: Vec<_> = snapshot
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect();
        if *thread_ids.borrow() != ids {
            updating.set(true);
            let names: Vec<_> = snapshot
                .threads
                .iter()
                .map(|thread| thread.title.as_str())
                .collect();
            threads.set_model(Some(&gtk::StringList::new(&names)));
            *thread_ids.borrow_mut() = ids;
            updating.set(false);
        }
        updating.set(true);
        threads.set_selected(
            snapshot
                .thread_id
                .as_ref()
                .and_then(|id| {
                    thread_ids
                        .borrow()
                        .iter()
                        .position(|candidate| candidate == id)
                })
                .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32),
        );
        updating.set(false);
        if let Some(approval) = &snapshot.approval {
            approval_box.set_visible(true);
            approval_text.set_text(&format!("{}\n{}", approval.kind, approval.text));
            let actionable = decided.get() != Some(approval.token);
            token.set(actionable.then_some(approval.token));
            allow.set_sensitive(actionable);
            deny.set_sensitive(actionable);
        } else {
            approval_box.set_visible(false);
            token.set(None);
        }
        let entries: Vec<_> = snapshot
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.id,
                    entry.kind.clone(),
                    entry.text.clone(),
                    entry.details.clone(),
                    entry.paths.clone(),
                )
            })
            .collect();
        if *rendered.borrow() != entries {
            let adjustment = scroll.vadjustment();
            let follow = adjustment.value() + adjustment.page_size() >= adjustment.upper() - 24.0;
            while let Some(child) = document.first_child() {
                document.remove(&child);
            }
            for entry in &snapshot.entries {
                append_entry(&document, entry, &expanded, &preview, &preview_project);
            }
            rendered.replace(entries);
            if follow {
                let scroll = scroll.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(scroll) = scroll.upgrade() {
                        let adjustment = scroll.vadjustment();
                        adjustment
                            .set_value((adjustment.upper() - adjustment.page_size()).max(0.0));
                    }
                });
            }
        }
        glib::ControlFlow::Continue
    });
    window.present();
    editor.grab_focus();
}
