//! Read a small frozen excerpt without jumping away from the result list.
use super::{result_action, search_is_frontmost, set_announced_status};
use crate::block_view::MatchContext;
use crate::keybindings::chord_from_gdk;
use crate::keybindings::{Action, KeybindingMap};
use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use relm4::{adw, gtk};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn excerpt_view(context: &MatchContext) -> gtk::TextView {
    let view = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::Char)
        .left_margin(12)
        .right_margin(12)
        .top_margin(12)
        .bottom_margin(12)
        .pixels_above_lines(3)
        .pixels_below_lines(3)
        .build();
    let buffer = view.buffer();
    buffer.set_text(&context.text);
    let highlighted = gtk::TextTag::builder()
        .weight(700)
        .paragraph_background_rgba(&gtk::gdk::RGBA::new(0.24, 0.36, 0.62, 0.25))
        .build();
    buffer.tag_table().add(&highlighted);
    // A real selection here would overwrite PRIMARY just by opening the
    // review. A tag and an insertion point keep native selection independent.
    let index = (context.selected_line - context.first_line) as i32;
    if let Some(start) = buffer.iter_at_line(index) {
        let mut end = start;
        end.forward_to_line_end();
        buffer.apply_tag(&highlighted, &start, &end);
        buffer.place_cursor(&start);
        let first = Cell::new(true);
        view.add_tick_callback(move |view, _| {
            if first.replace(false) {
                return gtk::glib::ControlFlow::Continue;
            }
            if let Some(mut start) = view.buffer().iter_at_line(index) {
                view.scroll_to_iter(&mut start, 0.0, true, 0.0, 0.4);
            }
            gtk::glib::ControlFlow::Break
        });
    }
    view
}

/// libadwaita can restore focus to the outer SearchEntry instead of
/// its GtkText delegate. That leaves a focus ring but no text input or
/// AT-SPI focus. Reclaim only this same editor on the next visible frame.
pub(super) fn restore_query_on_close(
    parent: &adw::Dialog,
    query: &gtk::SearchEntry,
    review: &adw::Dialog,
) {
    let parent = parent.downgrade();
    let query = query.downgrade();
    review.connect_closed(move |_| {
        let Some(parent) = parent.upgrade() else {
            return;
        };
        let query = query.clone();
        parent.add_tick_callback(move |parent, _| {
            let Some(query) = query.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            let focus = parent.root().and_then(|root| root.focus());
            let can_restore = focus
                .as_ref()
                .is_none_or(|focus| focus == &query || focus.is_ancestor(&query));
            if search_is_frontmost(parent) && parent.is_sensitive() && can_restore {
                if let Some(editor) = query.delegate().and_downcast::<gtk::Text>() {
                    if !editor.has_focus() {
                        editor.grab_focus_without_selecting();
                    }
                }
            }
            gtk::glib::ControlFlow::Break
        });
    });
}

pub(super) fn present(
    parent: &adw::Dialog,
    query: &gtk::SearchEntry,
    context: MatchContext,
    bindings: Rc<RefCell<KeybindingMap>>,
) {
    let dialog = adw::Dialog::builder()
        .title("Match context")
        .content_width(660)
        .content_height(350)
        .build();
    dialog.add_css_class("cross-block-context");
    dialog.add_css_class("workspace-dialog");
    let header = adw::HeaderBar::new();
    let field = if context.is_output {
        "Output"
    } else {
        "Command"
    };
    let range = if context.first_line == context.last_line {
        format!("Line {}", context.selected_line)
    } else {
        format!(
            "Lines {}–{} · Match {}",
            context.first_line, context.last_line, context.selected_line
        )
    };
    header.set_title_widget(Some(&adw::WindowTitle::new(
        &format!("{field} context"),
        &range,
    )));
    let view = excerpt_view(&context);
    view.update_property(&[gtk::accessible::Property::Label(&format!(
        "{field} · {range}"
    ))]);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&view)
        .build();
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.add_css_class("toolbar");
    let notice = if context.omitted_edges {
        "Incomplete edge lines omitted. Unredacted text."
    } else {
        "Snapshot · Unredacted text"
    };
    let status = gtk::Label::new(Some(notice));
    status.set_accessible_role(gtk::AccessibleRole::Status);
    status.set_hexpand(true);
    status.set_xalign(0.0);
    status.set_margin_start(6);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_tooltip_text(Some(notice));
    footer.append(&status);
    let copy = result_action(
        "Copy context",
        "Copy the displayed lines, including blank lines (Alt+C if unassigned).",
        Some("Alt+C"),
    );
    copy.set_sensitive(true);
    footer.append(&copy);
    let layout = adw::ToolbarView::new();
    layout.add_top_bar(&header);
    layout.set_content(Some(&scroll));
    layout.add_bottom_bar(&footer);
    dialog.set_child(Some(&layout));

    let closing = Rc::new(Cell::new(false));
    copy.connect_clicked({
        let dialog = dialog.downgrade();
        let closing = closing.clone();
        let text = context.text;
        move |button| {
            if closing.get()
                || !button.is_mapped()
                || !button.is_sensitive()
                || !dialog
                    .upgrade()
                    .is_some_and(|dialog| search_is_frontmost(&dialog))
            {
                return;
            }
            button.clipboard().set_text(&text);
            set_announced_status(&status, "Copied the displayed context.");
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let dialog = dialog.downgrade();
        let closing = closing.clone();
        let view = view.clone();
        move |_, key, _, state| {
            let mods = state & gtk::accelerator_get_default_mod_mask();
            if key == Key::Escape && mods.is_empty() {
                if !closing.replace(true) {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.force_close();
                    }
                }
                return gtk::glib::Propagation::Stop;
            }
            if !matches!(key, Key::c | Key::C) {
                return gtk::glib::Propagation::Proceed;
            }
            let action =
                chord_from_gdk(key, state).and_then(|chord| bindings.borrow().lookup(&chord));
            if mods == ModifierType::ALT_MASK && action.is_none() {
                copy.emit_clicked();
            } else if mods == ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK
                && action == Some(Action::Copy)
            {
                if view.has_focus() && view.buffer().has_selection() {
                    view.buffer().copy_clipboard(&view.clipboard());
                } else {
                    copy.emit_clicked();
                }
            } else {
                return gtk::glib::Propagation::Proceed;
            }
            gtk::glib::Propagation::Stop
        }
    });
    dialog.add_controller(keys);
    dialog.connect_closed(move |_| closing.set(true));
    // AdwDialog may otherwise restore the internal GtkText directly,
    // selecting the whole query and changing the next copy target.
    if parent
        .root()
        .and_then(|root| root.focus())
        .is_some_and(|focus| focus.is_ancestor(query))
    {
        parent.set_focus(Some(query));
        restore_query_on_close(parent, query, &dialog);
    }
    dialog.set_focus(Some(&view));
    dialog.present(Some(parent));
}
