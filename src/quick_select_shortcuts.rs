//! Keep the result count out of the action strip. Long statuses can take
//! two lines without changing the buttons' height or hiding the list.
use super::{adw, gtk};
use adw::prelude::*;

pub(super) fn restore_filter_on_close(
    popup: &gtk::Popover,
    menu: &gtk::MenuButton,
    query: &gtk::Entry,
) {
    popup.connect_closed({
        let query = query.downgrade();
        let menu = menu.downgrade();
        move |_| {
            // GTK can restore either the outer menu, its toggle or no
            // widget when the just-activated mark action became disabled.
            let query = query.clone();
            let menu = menu.clone();
            gtk::glib::idle_add_local_once(move || {
                let (Some(entry), Some(menu)) = (query.upgrade(), menu.upgrade()) else {
                    return;
                };
                if !entry.is_mapped() || !entry.is_sensitive() || menu.is_active() {
                    return;
                }
                let focus = entry.root().and_then(|root| root.focus());
                if focus.as_ref().is_none_or(|widget| {
                    widget == &entry || widget == &menu || widget.is_ancestor(&menu)
                }) {
                    entry.grab_focus_without_selecting();
                }
            });
        }
    });
}

fn shortcut_menu(query: &gtk::Entry, bindings: &[(&str, &str)]) -> gtk::MenuButton {
    let menu = gtk::MenuButton::builder()
        .icon_name("input-keyboard-symbolic")
        .tooltip_text("Keyboard shortcuts (Ctrl+F1)")
        .valign(gtk::Align::Center)
        .build();
    menu.add_css_class("flat");
    menu.update_property(&[
        gtk::accessible::Property::Label("Quick Select keyboard shortcuts"),
        gtk::accessible::Property::KeyShortcuts("Control+F1"),
    ]);
    let content = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(8)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();
    let heading = gtk::Label::new(Some("Keyboard shortcuts"));
    heading.add_css_class("heading");
    heading.set_xalign(0.0);
    content.attach(&heading, 0, 0, 2, 1);
    for (index, &(key, meaning)) in bindings.iter().enumerate() {
        let shortcut = gtk::Label::new(Some(key));
        shortcut.add_css_class("dim-label");
        shortcut.set_valign(gtk::Align::Start);
        shortcut.set_xalign(1.0);
        let description = gtk::Label::builder()
            .label(meaning)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(21)
            .build();
        content.attach(&shortcut, 0, index as i32 + 1, 1, 1);
        content.attach(&description, 1, index as i32 + 1, 1, 1);
    }
    let scroll = gtk::ScrolledWindow::builder()
        .overlay_scrolling(false)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_width(310)
        .max_content_height(260)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .focusable(true)
        .child(&content)
        .build();
    scroll.connect_map(|scroll| {
        scroll.vadjustment().set_value(0.0);
        scroll.grab_focus();
    });
    let popup = gtk::Popover::new();
    popup.add_css_class("quick-select-shortcuts");
    popup.set_child(Some(&scroll));
    crate::enter_ownership::install_widget(&popup);
    restore_filter_on_close(&popup, &menu, query);
    menu.set_popover(Some(&popup));
    menu
}

pub(super) fn status_row(
    status: &gtk::Label,
    query: &gtk::Entry,
    compact: &adw::Breakpoint,
    bindings: &[(&str, &str)],
) -> (gtk::Box, gtk::MenuButton) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_lines(2);
    status.set_accessible_role(gtk::AccessibleRole::Status);
    row.append(status);
    let hint = gtk::Label::new(Some("↑↓ Navigate   Enter Copy   F5 Refresh   Esc Close"));
    hint.add_css_class("caption");
    hint.add_css_class("dim-label");
    row.append(&hint);
    compact.add_setter(&hint, "visible", Some(&false.to_value()));
    let menu = shortcut_menu(query, bindings);
    row.append(&menu);
    (row, menu)
}
