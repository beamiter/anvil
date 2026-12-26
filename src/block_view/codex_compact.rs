//! A bounded presentation over the live terminal. The PTY and composer keep ownership.
use crate::codex_conversation::{self, Conversation, Item};
use gtk::glib;
use gtk::prelude::*;
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use crate::codex_presentation::{interactive_prompt, show_summary, split_input, CaptureCache};

fn text_widget(text: &str) -> gtk::Box {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let label = gtk::Label::new(Some(text));
    label.set_selectable(true);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_width_chars(1);
    label.set_max_width_chars(76);
    body.append(&label);
    let links = codex_conversation::links(text);
    if !links.is_empty() {
        let chips = gtk::FlowBox::new();
        chips.set_selection_mode(gtk::SelectionMode::None);
        chips.set_homogeneous(false);
        chips.set_row_spacing(4);
        chips.set_column_spacing(6);
        chips.set_max_children_per_line(6);
        for link in links.into_iter().take(16) {
            let button = gtk::Button::with_label(&format!(
                "{} {}",
                if link.image { "▧" } else { "↗" },
                link.label
            ));
            button.add_css_class("codex-chip");
            button.set_halign(gtk::Align::Start);
            button.set_tooltip_text(Some("预览本机文件（需要确认）"));
            button.connect_clicked(move |button| {
                preview_reference(button.upcast_ref(), &link.target);
            });
            chips.insert(&button, -1);
        }
        body.append(&chips);
    }
    body
}

/// The snapshot returns None outside the foreground Codex session. It must not
/// read unbounded scrollback or raw escape sequences.
pub(super) fn install(
    overlay: &gtk::Overlay,
    snapshot: impl Fn() -> Option<(String, usize)> + 'static,
    focus_terminal: impl Fn() + 'static,
) {
    let presentation = gtk::Box::new(gtk::Orientation::Vertical, 6);
    presentation.add_css_class("codex-surface");
    presentation.set_hexpand(true);
    presentation.set_vexpand(true);
    presentation.set_halign(gtk::Align::Fill);
    presentation.set_valign(gtk::Align::Fill);
    presentation.set_visible(false);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header.add_css_class("codex-toolbar");
    let title = gtk::Label::new(Some("Codex · 活动摘要"));
    title.add_css_class("heading");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    let raw = gtk::ToggleButton::with_label("原始终端");
    raw.set_tooltip_text(Some(
        "Show the original terminal without changing the running session",
    ));
    header.append(&title);
    header.append(&raw);
    presentation.append(&header);
    let document = gtk::Box::new(gtk::Orientation::Vertical, 12);
    document.set_margin_start(16);
    document.set_margin_end(16);
    document.set_margin_top(12);
    document.set_margin_bottom(12);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.add_css_class("view");
    scroll.set_child(Some(&document));
    presentation.append(&scroll);
    // This is a read-only projection of the real cursor rows, not another editor.
    let input = gtk::Box::new(gtk::Orientation::Vertical, 2);
    input.add_css_class("codex-prompt");
    let input_heading = gtk::Label::new(Some("CLI 输入 · 点击继续"));
    input_heading.set_xalign(0.0);
    input_heading.add_css_class("dim-label");
    let prompt = gtk::Label::new(None);
    prompt.set_xalign(0.0);
    prompt.set_wrap(true);
    prompt.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    prompt.set_width_chars(1);
    prompt.set_hexpand(true);
    prompt.add_css_class("monospace");
    let draft = gtk::ScrolledWindow::new();
    draft.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    draft.set_propagate_natural_height(true);
    draft.set_max_content_height(96);
    draft.set_child(Some(&prompt));
    draft.vadjustment().connect_changed(|adjustment| {
        adjustment.set_value((adjustment.upper() - adjustment.page_size()).max(0.0));
    });
    input.append(&input_heading);
    input.append(&draft);
    input.set_tooltip_text(Some(
        "点击后由原始终端接收键盘输入；此处显示原会话的输入区域",
    ));
    let focus_terminal: Rc<dyn Fn()> = Rc::new(focus_terminal);
    let gesture = gtk::GestureClick::new();
    let focus_input = focus_terminal.clone();
    gesture.connect_released(move |_, _, _, _| focus_input());
    input.add_controller(gesture);
    presentation.append(&input);
    overlay.add_overlay(&presentation);
    overlay.set_measure_overlay(&presentation, false);
    let last: Rc<RefCell<Option<Conversation>>> = Rc::new(RefCell::new(None));
    let expanded: Rc<RefCell<HashSet<u64>>> = Rc::new(RefCell::new(HashSet::new()));
    let eligible = Rc::new(Cell::new(false));
    let capture = Rc::new(CaptureCache::default());
    {
        let scroll = scroll.downgrade();
        let presentation = presentation.downgrade();
        let eligible = eligible.clone();
        let input = input.downgrade();
        let prompt = prompt.downgrade();
        let last = last.clone();
        let focus_terminal = focus_terminal.clone();
        let capture = capture.clone();
        raw.connect_toggled(move |raw| {
            capture.clear();
            last.borrow_mut().take();
            if let (Some(scroll), Some(presentation)) = (scroll.upgrade(), presentation.upgrade()) {
                if presentation.is_visible() && raw.has_focus() {
                    focus_terminal();
                }
                let summary = eligible.get() && !raw.is_active();
                scroll.set_visible(summary);
                if let (Some(input), Some(prompt)) = (input.upgrade(), prompt.upgrade()) {
                    input.set_visible(summary && !prompt.text().is_empty());
                }
                presentation.set_vexpand(summary);
                presentation.set_valign(if summary {
                    gtk::Align::Fill
                } else {
                    gtk::Align::Start
                });
            }
        });
    }
    let weak = presentation.downgrade();
    let mut had_session = false;
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let Some(presentation) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if !presentation
            .parent()
            .is_some_and(|parent| parent.is_mapped())
        {
            capture.clear();
            return glib::ControlFlow::Continue;
        }
        let Some((text, visible_rows)) = snapshot() else {
            // Ordinary shells also own this timer. Reset GTK only once
            // when the foreground session or primary grid goes away.
            if !had_session {
                return glib::ControlFlow::Continue;
            }
            had_session = false;
            capture.clear();
            presentation.set_visible(false);
            last.borrow_mut().take();
            expanded.borrow_mut().clear();
            raw.set_active(false);
            return glib::ControlFlow::Continue;
        };
        had_session = true;
        let Some((rows, dialog)) = capture.changed_rows(text, visible_rows) else {
            return glib::ControlFlow::Continue;
        };
        let (lines, input_text) = split_input(rows);
        // The capture extends through the right edge of the cursor row.
        let draft_text = input_text.trim_end();
        if prompt.text().as_str() != draft_text {
            prompt.set_text(draft_text);
        }
        let conversation = codex_conversation::project(&lines);
        let blocked = dialog
            || conversation.blocked
            || interactive_prompt(&input_text)
            || (!input_text.is_empty()
                && codex_conversation::project(std::slice::from_ref(&input_text)).blocked);
        let attachment = conversation.items.iter().any(|item| match item {
            Item::User(t) | Item::Assistant(t) => !codex_conversation::links(t).is_empty(),
            _ => false,
        });
        let groups = conversation.groups + usize::from(attachment);
        eligible.set(show_summary(groups, blocked, false));
        // A native confirmation must not be covered even by the header.
        if !eligible.get()
            && presentation.is_visible()
            && presentation
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| focus.is_ancestor(&presentation))
        {
            focus_terminal();
        }
        presentation.set_visible(eligible.get());
        let summary = show_summary(groups, blocked, raw.is_active());
        scroll.set_visible(summary);
        input.set_visible(summary && !input_text.is_empty());
        presentation.set_vexpand(summary);
        presentation.set_valign(if summary {
            gtk::Align::Fill
        } else {
            gtk::Align::Start
        });
        raw.set_sensitive(!blocked);
        title.set_text(if blocked {
            "Codex · 请在原始终端完成交互"
        } else {
            "Codex · 活动摘要"
        });
        // Only cache what was actually rendered. A menu can disappear while
        // the transcript stays identical, with only the cursor row changing.
        if !summary || last.borrow().as_ref() == Some(&conversation) {
            return glib::ControlFlow::Continue;
        }
        let adjustment = scroll.vadjustment();
        let follow = adjustment.value() + adjustment.page_size() >= adjustment.upper() - 24.0;
        while let Some(child) = document.first_child() {
            document.remove(&child);
        }
        // Forget disclosures that have rolled out of the bounded snapshot.
        let previously_expanded = expanded.take();
        for item in &conversation.items {
            match item {
                Item::User(text) | Item::Assistant(text) => {
                    let section = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    if matches!(item, Item::User(_)) {
                        section.add_css_class("codex-user");
                        section.set_halign(gtk::Align::End);
                    }
                    let role = gtk::Label::new(Some(if matches!(item, Item::User(_)) {
                        "你"
                    } else {
                        "Codex"
                    }));
                    role.set_xalign(0.0);
                    role.add_css_class("heading");
                    section.append(&role);
                    section.append(&text_widget(text));
                    document.append(&section);
                }
                Item::Activity {
                    id,
                    summary,
                    details,
                } => {
                    let fold = gtk::Expander::new(None);
                    let caption = gtk::Label::new(Some(summary));
                    caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    caption.set_width_chars(1);
                    caption.set_hexpand(true);
                    caption.set_xalign(0.0);
                    fold.set_label_widget(Some(&caption));
                    fold.set_tooltip_text(Some(summary));
                    if previously_expanded.contains(id) {
                        expanded.borrow_mut().insert(*id);
                        fold.set_expanded(true);
                    }
                    let details_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    details_box.add_css_class("codex-details");
                    for detail in details {
                        details_box.append(&text_widget(detail));
                    }
                    fold.set_child(Some(&details_box));
                    let expanded = expanded.clone();
                    let id = *id;
                    fold.connect_expanded_notify(move |fold| {
                        if fold.is_expanded() {
                            expanded.borrow_mut().insert(id);
                        } else {
                            expanded.borrow_mut().remove(&id);
                        }
                    });
                    document.append(&fold);
                }
            }
        }
        if last.borrow().is_none()
            && presentation
                .root()
                .is_some_and(|root| root.focus().is_none())
        {
            focus_terminal();
        }
        last.replace(Some(conversation));
        if follow {
            // Idle can run before allocation, while upper still describes
            // the previous document. Respect user scrolling between frames.
            let before = adjustment.value();
            let allocated = Cell::new(false);
            scroll.add_tick_callback(move |scroll, _| {
                if !allocated.replace(true) {
                    return glib::ControlFlow::Continue;
                }
                let adjustment = scroll.vadjustment();
                if (adjustment.value() - before).abs() < 1.0 {
                    adjustment.set_value((adjustment.upper() - adjustment.page_size()).max(0.0));
                }
                glib::ControlFlow::Break
            });
        }
        glib::ControlFlow::Continue
    });
}

fn preview_reference(origin: &gtk::Widget, target: &str) {
    crate::local_preview::preview_conversation_reference(origin, target);
}
