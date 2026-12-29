//! Navigation for the persistent Unified surface. The active renderer owns
//! scroll geometry and authenticated command locations.

use super::{BackendRecords, BlockState, RecordNavigationResult, TermView};
use crate::keybindings::Action;
use gtk::prelude::*;
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Position {
    pub(super) rows_above_live: u64,
    pub(super) reading: bool,
}

pub(super) fn position(lower: f64, upper: f64, page: f64, value: f64) -> Option<Position> {
    if ![lower, upper, page, value].into_iter().all(f64::is_finite) || upper < lower || page <= 0.0
    {
        return None;
    }
    let distance = ((upper - page).max(lower) - value.clamp(lower, upper)).max(0.0);
    Some(Position {
        rows_above_live: distance.ceil() as u64,
        reading: distance > 1.0,
    })
}

fn terminal_position(adjustment: &gtk::Adjustment) -> Option<Position> {
    position(
        adjustment.lower(),
        adjustment.upper(),
        adjustment.page_size(),
        adjustment.value(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Record(u64),
    Live,
    Empty,
    Oldest,
    Stale,
    Unproven,
}

/// `records` are completed commands in retained order. Proof values may share
/// a bottom-clamped position. Explicit identity advances through those ties;
/// an unanchored Next chooses the first command at the nearest later position.
pub(super) fn step(
    mut records: impl DoubleEndedIterator<Item = (u64, Option<f64>)>,
    selected: Option<u64>,
    reading: bool,
    viewport: f64,
    previous: bool,
) -> Step {
    if let Some(selected) = selected {
        return if previous {
            adjacent_record(records.rev(), selected, Step::Oldest)
        } else {
            adjacent_record(records, selected, Step::Live)
        };
    }
    if !reading {
        return match (previous, records.next_back()) {
            (_, None) => Step::Empty,
            (true, Some((id, _))) => Step::Record(id),
            (false, Some(_)) => Step::Live,
        };
    }
    let Some(first) = records.next() else {
        return Step::Empty;
    };
    if !viewport.is_finite() {
        return Step::Unproven;
    }
    let mut nearest: Option<(u64, f64)> = None;
    let mut last_value = None;
    for (id, value) in std::iter::once(first).chain(records) {
        last_value = value;
        let Some(value) = value.filter(|value| value.is_finite()) else {
            continue;
        };
        let in_direction = if previous {
            value < viewport - 0.01
        } else {
            value > viewport + 0.01
        };
        if !in_direction {
            continue;
        }
        let nearer =
            nearest.is_none_or(|(_, old)| if previous { value >= old } else { value < old });
        if nearer {
            nearest = Some((id, value));
        }
    }
    if let Some((id, _)) = nearest {
        return Step::Record(id);
    }
    if !previous && last_value.is_some_and(|value| value.is_finite() && value <= viewport + 0.01) {
        return Step::Live;
    }
    Step::Unproven
}

fn adjacent_record(
    mut records: impl Iterator<Item = (u64, Option<f64>)>,
    selected: u64,
    edge: Step,
) -> Step {
    if records.find(|(id, _)| *id == selected).is_none() {
        return Step::Stale;
    }
    records.next().map_or(edge, |(id, _)| Step::Record(id))
}

fn navigable_record(record: &super::CompletedCommandRecord) -> bool {
    !record.is_background && !record.cmd.trim().is_empty()
}

fn command_preview(command: &str) -> String {
    let mut preview = String::new();
    for character in command.chars().take(160) {
        if character.is_control()
            || jterm_core::review_input::is_visual_spoofing_character(character)
        {
            preview.push(' ');
        } else {
            preview.push(character);
        }
    }
    preview.trim().to_string()
}

const MAX_COPY_COMMAND_BYTES: usize = 256 * 1024;
const UNIFIED_NAV_CONTROL_COUNT: u32 = 8;

pub(super) fn command_is_copyable(command: &str, truncated: bool) -> bool {
    !truncated
        && !command.trim().is_empty()
        && command.len() <= MAX_COPY_COMMAND_BYTES
        && jterm_core::review_input::safe_multiline_display(command, MAX_COPY_COMMAND_BYTES)
            == command
}

fn bookmark_toggle_glyph(bookmarked: bool) -> &'static str {
    if bookmarked {
        "★"
    } else {
        "☆"
    }
}

fn bookmark_toggle_tooltip(has_selected: bool, bookmarked: bool) -> &'static str {
    if bookmarked {
        "Remove bookmark from this command"
    } else if has_selected {
        "Bookmark this command"
    } else {
        "Choose a completed command with Previous, Next or Browse to bookmark it"
    }
}

fn toggle_gutter_selection(current: Option<u64>, clicked: u64) -> Option<u64> {
    if current == Some(clicked) {
        None
    } else {
        Some(clicked)
    }
}

fn format_live_button_caption(has_unread: bool, unread: u32) -> String {
    if !has_unread || unread == 0 {
        return "Live".to_string();
    }
    if unread > 99 {
        "Live · +99+".to_string()
    } else {
        format!("Live · +{unread}")
    }
}

fn format_reading_status_tooltip(rows_above_live: u64, unread: u32) -> String {
    let rows_word = if rows_above_live == 1 { "row" } else { "rows" };
    match unread {
        0 => format!("{rows_above_live} {rows_word} above live input"),
        1 => format!("{rows_above_live} {rows_word} above live input · 1 new command"),
        count => format!("{rows_above_live} {rows_word} above live input · {count} new commands"),
    }
}

fn is_bare_escape_key(key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> bool {
    let significant = state
        & (gtk::gdk::ModifierType::CONTROL_MASK
            | gtk::gdk::ModifierType::ALT_MASK
            | gtk::gdk::ModifierType::SUPER_MASK
            | gtk::gdk::ModifierType::SHIFT_MASK);
    key == gtk::gdk::Key::Escape && significant.is_empty()
}

fn focus_is_inside_bar(bar_row: &gtk::Box) -> bool {
    let Some(root) = bar_row.root() else {
        return false;
    };
    let Some(window) = root.downcast_ref::<gtk::Window>() else {
        return false;
    };
    gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
        focus == *bar_row.upcast_ref::<gtk::Widget>() || focus.is_ancestor(bar_row)
    })
}

fn format_selected_command_summary(
    record: &super::CompletedCommandRecord,
    position: usize,
    total: usize,
) -> String {
    let outcome = if record.is_background {
        Some("background".to_string())
    } else {
        match record.exit_code {
            Some(0) => Some("✓".to_string()),
            Some(code) => Some(format!("exit {code}")),
            None => None,
        }
    };
    let duration = record
        .duration_ms
        .map(super::unified_chrome::format_block_duration);
    let preview = command_preview(&record.cmd);
    let mut parts = Vec::with_capacity(4);
    if total > 0 && position > 0 {
        parts.push(format!("{position}/{total}"));
    } else {
        parts.push(format!("#{}", record.id));
    }
    if let Some(outcome) = outcome {
        parts.push(outcome);
    }
    if let Some(duration) = duration {
        parts.push(duration);
    }
    if !preview.is_empty() {
        parts.push(preview);
    }
    parts.join(" · ")
}

fn should_stack_navigation_row(allocated_width: i32, inline_width: i32) -> bool {
    allocated_width > 0 && allocated_width < inline_width
}

fn tooltip_with_shortcut(
    base: &str,
    map: Option<&crate::keybindings::KeybindingMap>,
    action: Action,
) -> String {
    let shortcut = map
        .map(|map| map.menu_binding_display(&action))
        .unwrap_or_default();
    if shortcut.is_empty() {
        base.to_string()
    } else {
        format!("{base} ({shortcut})")
    }
}

fn default_shortcut_tooltip(base: &str, action: Action) -> String {
    thread_local! {
        static DEFAULTS: crate::keybindings::KeybindingMap =
            crate::keybindings::KeybindingMap::from_defaults();
    }
    DEFAULTS.with(|map| tooltip_with_shortcut(base, Some(map), action))
}

type Refresh = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type RecordSetStamp = (usize, Option<u64>, Option<u64>);

#[derive(Default)]
struct Summary {
    records: Option<RecordSetStamp>,
    count: usize,
    selected_id: Option<u64>,
    selected: Option<String>,
    copyable: bool,
    comparable: bool,
    bookmark_revision: u64,
    bookmarked: bool,
}

#[derive(Clone)]
pub(super) struct NavigationBar {
    pub(super) root: gtk::Overlay,
    row: gtk::Box,
    summary_row: gtk::Box,
    controls: gtk::FlowBox,
    pub(super) status: gtk::Label,
    pub(super) command: gtk::Label,
    pub(super) previous: gtk::Button,
    pub(super) next: gtk::Button,
    pub(super) find: gtk::Button,
    pub(super) browse: gtk::Button,
    pub(super) copy: gtk::Button,
    pub(super) bookmark: gtk::Button,
    bookmark_label: gtk::Label,
    pub(super) compare: gtk::Button,
    pub(super) live: gtk::Button,
    live_label: gtk::Label,
    text_labels: Vec<gtk::Label>,
    width: Rc<Cell<i32>>,
    split: Rc<Cell<bool>>,
    suspended: Rc<Cell<bool>>,
    programmatic: Rc<Cell<u32>>,
    refresh: Refresh,
    summary: Rc<RefCell<Summary>>,
    bound: Rc<Cell<bool>>,
}

pub(super) struct NavigationGuard(Rc<Cell<u32>>);

impl Drop for NavigationGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

impl NavigationBar {
    pub(super) fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("unified-navigation");
        row.set_accessible_role(gtk::AccessibleRole::Toolbar);
        row.update_property(&[gtk::accessible::Property::Label(
            "Unified terminal navigation",
        )]);
        let summary_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        summary_row.set_hexpand(true);
        summary_row.set_valign(gtk::Align::Center);
        row.append(&summary_row);
        let status = gtk::Label::new(Some("Live"));
        status.add_css_class("unified-navigation-status");
        status.set_accessible_role(gtk::AccessibleRole::Status);
        // Reading history changes this label. Keep its minimum width independent
        // of the text so that scrolling cannot resize the terminal grid.
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_width_chars(0);
        summary_row.append(&status);
        let command = gtk::Label::new(None);
        command.add_css_class("unified-navigation-command");
        command.set_ellipsize(gtk::pango::EllipsizeMode::End);
        command.set_width_chars(0);
        command.set_max_width_chars(0);
        command.set_hexpand(true);
        command.set_halign(gtk::Align::Fill);
        command.set_xalign(0.0);
        summary_row.append(&command);

        // GTK can measure an unconstrained FlowBox at one button per line,
        // reserving eight rows even in a wide window. Only splits need wrapping.
        let controls = gtk::FlowBox::new();
        controls.set_accessible_role(gtk::AccessibleRole::Group);
        controls.set_selection_mode(gtk::SelectionMode::None);
        controls.set_activate_on_single_click(false);
        controls.set_focusable(false);
        // GTK 4.14 can give alternating buttons zero or negative widths in a
        // non-homogeneous FlowBox, even with all actions on the same line.
        controls.set_homogeneous(true);
        controls.set_min_children_per_line(UNIFIED_NAV_CONTROL_COUNT);
        controls.set_max_children_per_line(UNIFIED_NAV_CONTROL_COUNT);
        controls.set_column_spacing(1);
        controls.set_row_spacing(2);
        controls.set_halign(gtk::Align::End);
        controls.set_valign(gtk::Align::Center);
        row.append(&controls);
        let mut text_labels = Vec::new();
        let mut button = |icon, text: &'static str, label: &str, action: Action| {
            let button = gtk::Button::new();
            button.add_css_class("flat");
            button.set_focusable(true);
            button.set_focus_on_click(false);
            // Keep the accessible name stable when a binding changes. The
            // tooltip is refreshed below using the user's actual shortcuts.
            button.set_tooltip_text(Some(&default_shortcut_tooltip(label, action)));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            // Equal slots multiply this gap across the row. Keep the labelled
            // row narrow enough to resize through 360 px before captions hide.
            let contents = gtk::Box::new(gtk::Orientation::Horizontal, 1);
            contents.set_halign(gtk::Align::Center);
            contents.set_valign(gtk::Align::Center);
            contents.append(&gtk::Image::from_icon_name(icon));
            if !text.is_empty() {
                let label = gtk::Label::new(Some(text));
                // Captions contribute natural width, never a wide minimum.
                // Otherwise GTK can clamp the first narrow allocation before
                // our allocation observer gets a chance to hide the labels.
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_width_chars(0);
                label.set_visible(false);
                contents.append(&label);
                text_labels.push(label);
            }
            button.set_child(Some(&contents));
            let item = gtk::FlowBoxChild::new();
            item.set_focusable(false);
            item.set_accessible_role(gtk::AccessibleRole::Group);
            item.set_child(Some(&button));
            controls.append(&item);
            button
        };
        let previous = button(
            "go-up-symbolic",
            "",
            "Previous command",
            Action::PreviousCommand,
        );
        let next = button("go-down-symbolic", "", "Next command", Action::NextCommand);
        let find = button(
            "edit-find-symbolic",
            "Find",
            "Find text in this terminal",
            Action::ToggleSearch,
        );
        let browse = button(
            "view-list-symbolic",
            "Browse",
            "Browse completed commands in this terminal",
            Action::CrossBlockSearch,
        );
        let copy = button(
            "edit-copy-symbolic",
            "",
            "Copy the current command",
            Action::CopyCurrentCommand,
        );
        let bookmark = gtk::Button::new();
        bookmark.add_css_class("flat");
        bookmark.add_css_class("unified-navigation-bookmark");
        bookmark.set_focusable(true);
        bookmark.set_focus_on_click(false);
        bookmark.set_tooltip_text(Some(bookmark_toggle_tooltip(false, false)));
        bookmark.update_property(&[gtk::accessible::Property::Label(
            "Bookmark the current command",
        )]);
        let bookmark_label = gtk::Label::new(Some(bookmark_toggle_glyph(false)));
        bookmark_label.set_halign(gtk::Align::Center);
        bookmark_label.set_valign(gtk::Align::Center);
        bookmark.set_child(Some(&bookmark_label));
        let bookmark_item = gtk::FlowBoxChild::new();
        bookmark_item.set_focusable(false);
        bookmark_item.set_accessible_role(gtk::AccessibleRole::Group);
        bookmark_item.set_child(Some(&bookmark));
        controls.append(&bookmark_item);
        let compare = button(
            "view-dual-symbolic",
            "",
            "Compare output with the previous run of this command in the same folder",
            Action::CompareCommandOutput,
        );
        let live = button(
            "go-bottom-symbolic",
            "Live",
            "Return to live input",
            Action::ReturnToLive,
        );
        let live_label = text_labels
            .last()
            .expect("Live button creates a caption label")
            .clone();
        live.add_css_class("unified-navigation-live");
        let root = gtk::Overlay::new();
        root.set_child(Some(&row));
        root.set_vexpand(false);
        let observer = gtk::DrawingArea::new();
        observer.set_can_target(false);
        observer.set_focusable(false);
        root.add_overlay(&observer);
        root.set_measure_overlay(&observer, false);
        let width = Rc::new(Cell::new(0));
        let refresh: Refresh = Rc::new(RefCell::new(None));
        observer.connect_resize({
            let width = width.clone();
            let refresh = refresh.clone();
            move |_, allocated, _| {
                if width.replace(allocated) != allocated {
                    let refresh = refresh.borrow().clone();
                    if let Some(refresh) = refresh {
                        refresh();
                    }
                }
            }
        });
        Self {
            root,
            row,
            summary_row,
            controls,
            status,
            command,
            previous,
            next,
            find,
            browse,
            copy,
            bookmark,
            bookmark_label,
            compare,
            live,
            live_label,
            text_labels,
            width,
            split: Rc::new(Cell::new(false)),
            refresh,
            suspended: Rc::new(Cell::new(false)),
            programmatic: Rc::new(Cell::new(0)),
            summary: Rc::new(RefCell::new(Summary::default())),
            bound: Rc::new(Cell::new(false)),
        }
    }

    pub(super) fn guard(&self) -> NavigationGuard {
        self.programmatic
            .set(self.programmatic.get().saturating_add(1));
        NavigationGuard(self.programmatic.clone())
    }

    pub(super) fn request_refresh(&self) {
        let refresh = self.refresh.borrow().clone();
        if let Some(refresh) = refresh {
            refresh();
        }
    }

    pub(super) fn set_suspended(&self, suspended: bool) {
        self.suspended.set(suspended);
        self.root.set_visible(!suspended);
        self.request_refresh();
    }

    fn update(&self, view: &TermView) {
        let hidden = self.suspended.get()
            || view.fullscreen.get()
            || view.bstate.get() == BlockState::AltScreen;
        if self.root.is_visible() == hidden {
            self.root.set_visible(!hidden);
            (view.resize_kick)();
        }
        if hidden {
            return;
        }
        let position = view.unified_position();
        let reading = position.is_some_and(|position| position.reading);
        let allocated_width = self.width.get();
        let compact = allocated_width < 640;
        for label in &self.text_labels {
            label.set_visible(!compact);
        }
        let horizontal = gtk::Orientation::Horizontal;
        let inline_width = self.summary_row.measure(horizontal, -1).0
            + self.controls.measure(horizontal, -1).1
            + self.row.spacing();
        let stacked =
            self.split.get() && should_stack_navigation_row(allocated_width, inline_width);
        self.row.set_orientation(if stacked {
            gtk::Orientation::Vertical
        } else {
            horizontal
        });
        self.controls.set_halign(if stacked {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        let unread = view.unread_count.get();
        let has_unread = reading && unread > 0;
        let status = if reading {
            if unread > 0 {
                let count = if unread > 99 {
                    "99+".to_string()
                } else {
                    unread.to_string()
                };
                if compact {
                    format!("History · +{count}")
                } else {
                    format!("History · {count} new")
                }
            } else if compact {
                "History".into()
            } else {
                "Reading history".into()
            }
        } else if position.is_some() {
            "Live".into()
        } else {
            "Preparing".into()
        };
        self.status.set_text(&status);
        if reading {
            self.row.add_css_class("reading");
            self.status.add_css_class("reading");
            self.live.add_css_class("reading");
        } else {
            self.row.remove_css_class("reading");
            self.status.remove_css_class("reading");
            self.live.remove_css_class("reading");
        }
        if has_unread {
            self.status.add_css_class("has-unread");
            self.live.add_css_class("has-unread");
        } else {
            self.status.remove_css_class("has-unread");
            self.live.remove_css_class("has-unread");
        }
        self.live_label
            .set_text(&format_live_button_caption(has_unread, unread));
        self.status.set_tooltip_text(Some(&position.map_or_else(
            || "Waiting for terminal geometry".to_string(),
            |position| {
                if position.reading {
                    format_reading_status_tooltip(position.rows_above_live, unread)
                } else {
                    "Following live terminal output".to_string()
                }
            },
        )));
        let BackendRecords::Metadata(zones) = view.render_backend.records() else {
            return;
        };
        let stamp = (
            zones.records.len(),
            zones.records.front().map(|r| r.id),
            zones.records.back().map(|r| r.id),
        );
        let selected_id = view.navigated_record_id.get();
        let bookmark_revision = view.bookmarks.revision();
        let mut summary = self.summary.borrow_mut();
        let records_changed = summary.records != Some(stamp);
        if records_changed {
            summary.records = Some(stamp);
            summary.count = zones
                .records
                .iter()
                .filter(|record| navigable_record(record))
                .count();
        }
        let selection_changed = summary.selected_id != selected_id;
        if records_changed || selection_changed {
            summary.selected_id = selected_id;
            let selected = selected_id.and_then(|id| {
                let mut navigable_index = 0usize;
                for record in &zones.records {
                    if !navigable_record(record) {
                        continue;
                    }
                    navigable_index += 1;
                    if record.id == id {
                        return Some((navigable_index, record));
                    }
                }
                None
            });
            let total = summary.count;
            summary.selected = selected
                .map(|(index, record)| format_selected_command_summary(record, index, total));
            summary.copyable = selected.is_some_and(|(_, record)| {
                command_is_copyable(
                    &record.cmd,
                    record.command_source == super::CommandTextSource::ScreenAfterTruncation,
                )
            });
            summary.comparable = selected.is_some_and(|(_, record)| {
                super::output_compare::has_comparable_previous_run(&zones.records, record.id)
            });
            if selected_id.is_some() && selected.is_none() {
                view.set_navigated_record_id(None);
            }
        }
        if records_changed || selection_changed || summary.bookmark_revision != bookmark_revision {
            summary.bookmark_revision = bookmark_revision;
            summary.bookmarked = summary.selected.is_some()
                && selected_id.is_some_and(|id| view.bookmarks.contains(id));
        }
        let has_selected = summary.selected.is_some();
        self.previous.set_sensitive(summary.count > 0);
        self.next
            .set_sensitive(summary.count > 0 && (reading || has_selected));
        self.live.set_sensitive(reading || has_selected);
        self.copy.set_sensitive(summary.copyable);
        self.bookmark.set_sensitive(has_selected);
        self.bookmark_label
            .set_text(bookmark_toggle_glyph(summary.bookmarked));
        if summary.bookmarked {
            self.bookmark.add_css_class("bookmarked");
        } else {
            self.bookmark.remove_css_class("bookmarked");
        }
        self.bookmark.set_tooltip_text(Some(bookmark_toggle_tooltip(
            has_selected,
            summary.bookmarked,
        )));
        self.compare.set_sensitive(has_selected);
        if summary.comparable {
            self.compare.add_css_class("compare-ready");
        } else {
            self.compare.remove_css_class("compare-ready");
        }
        let text = summary.selected.clone().unwrap_or_else(|| {
            if summary.count == 0 {
                "Commands appear with shell integration".into()
            } else if compact {
                format!("{} commands", summary.count)
            } else {
                format!("{} completed commands", summary.count)
            }
        });
        self.command.set_text(&text);
        self.command.set_tooltip_text(Some(&text));
        let keybindings_rc = view.menu_keybindings.borrow().clone();
        let format_tip = |base: &str, action: Action| match keybindings_rc.as_ref() {
            Some(map) => tooltip_with_shortcut(base, Some(&map.borrow()), action),
            None => default_shortcut_tooltip(base, action),
        };
        self.previous.set_tooltip_text(Some(&format_tip(
            "Previous command",
            Action::PreviousCommand,
        )));
        self.next
            .set_tooltip_text(Some(&format_tip("Next command", Action::NextCommand)));
        self.find.set_tooltip_text(Some(&format_tip(
            "Find text in this terminal",
            Action::ToggleSearch,
        )));
        self.browse.set_tooltip_text(Some(&format_tip(
            "Browse completed commands in this terminal",
            Action::CrossBlockSearch,
        )));
        self.live.set_tooltip_text(Some(&format_tip(
            if has_unread {
                "Return to live input (new completed commands available)"
            } else {
                "Return to live input"
            },
            Action::ReturnToLive,
        )));
        self.copy.set_tooltip_text(Some(&format_tip(
            if summary.copyable {
                "Copy this recorded command without changing the terminal selection"
            } else {
                "Choose a completed command with Previous, Next or Browse; incomplete command text cannot be copied here"
            },
            Action::CopyCurrentCommand,
        )));
        self.compare.set_tooltip_text(Some(&format_tip(
            if summary.comparable {
                "Compare output with the previous run of this command in the same folder"
            } else if has_selected {
                "Compare output with the previous run (no earlier matching run in this folder yet)"
            } else {
                "Choose a completed command with Previous, Next or Browse to compare output"
            },
            Action::CompareCommandOutput,
        )));
    }
}

impl TermView {
    pub(crate) fn set_unified_navigation_split(&self, split: bool) {
        if let Some(bar) = &self.unified_navigation {
            if bar.split.replace(split) != split {
                bar.controls.set_min_children_per_line(if split {
                    1
                } else {
                    UNIFIED_NAV_CONTROL_COUNT
                });
                bar.request_refresh();
            }
        }
    }

    /// Native Find can change the selected occurrence without scrolling the
    /// viewport. Retire the command cursor at the action boundary as well as
    /// on manual adjustment movement, so Copy never names an unrelated row.
    pub(crate) fn clear_unified_navigation_cursor(&self) {
        if let Some(bar) = &self.unified_navigation {
            if self.navigated_record_id.get().is_some() {
                self.set_navigated_record_id(None);
                bar.request_refresh();
            }
        }
    }

    /// Bind once after the pane has its Rc owner. All widget/signal closures
    /// lease a Weak view; a pending refresh cannot keep a closed pane alive.
    pub(crate) fn install_unified_navigation(view: &Rc<Self>, dispatch: impl Fn(Action) + 'static) {
        let Some(bar) = view.unified_navigation.as_ref() else {
            return;
        };
        if bar.bound.replace(true) {
            return;
        }
        let pending = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(view);
        let refresh: Rc<dyn Fn()> = Rc::new(move || {
            if pending.replace(true) {
                return;
            }
            let weak = weak.clone();
            let pending = pending.clone();
            gtk::glib::idle_add_local_once(move || {
                pending.set(false);
                if let Some(view) = weak.upgrade() {
                    if let Some(bar) = &view.unified_navigation {
                        bar.update(&view);
                    }
                }
            });
        });
        *bar.refresh.borrow_mut() = Some(refresh.clone());
        if let Some(adjustment) = view.unified_adjustment() {
            let weak = Rc::downgrade(view);
            let last_value = Cell::new(adjustment.value());
            adjustment.connect_value_changed(move |adjustment| {
                let Some(view) = weak.upgrade() else {
                    return;
                };
                let moved = last_value.replace(adjustment.value()) != adjustment.value();
                if moved {
                    view.set_hovered_record_id(None);
                    if view
                        .unified_navigation
                        .as_ref()
                        .is_some_and(|bar| bar.programmatic.get() == 0)
                    {
                        view.set_navigated_record_id(None);
                    }
                }
                view.sync_unified_scroll_state();
            });
            let weak = Rc::downgrade(view);
            adjustment.connect_changed(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.sync_unified_scroll_state();
                }
            });
        }
        let dispatch: Rc<dyn Fn(Action)> = Rc::new(dispatch);
        for (button, action) in [
            (&bar.previous, Action::PreviousCommand),
            (&bar.next, Action::NextCommand),
            (&bar.find, Action::ToggleSearch),
            (&bar.browse, Action::CrossBlockSearch),
            (&bar.copy, Action::CopyCurrentCommand),
            (&bar.compare, Action::CompareCommandOutput),
            (&bar.live, Action::ReturnToLive),
        ] {
            let dispatch = dispatch.clone();
            button.connect_clicked(move |_| dispatch(action));
        }
        let weak = Rc::downgrade(view);
        let bar_row_for_bookmark = bar.row.clone();
        bar.bookmark.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let restore_terminal = focus_is_inside_bar(&bar_row_for_bookmark);
                let _ = view.toggle_current_unified_bookmark();
                if restore_terminal {
                    view.grab_focus();
                }
            }
        });
        // Pressing bare Escape while any NavigationBar control owns keyboard
        // focus clears the toolbar selection cursor and returns focus to the
        // terminal surface without touching ordinary terminal Escape handling.
        {
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
            let weak = Rc::downgrade(view);
            keys.connect_key_pressed(move |_, key, _, state| {
                if !is_bare_escape_key(key, state) {
                    return gtk::glib::Propagation::Proceed;
                }
                if let Some(view) = weak.upgrade() {
                    view.clear_unified_navigation_cursor();
                    view.grab_focus();
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
            bar.row.add_controller(keys);
        }
        let focus_widget = view.active.borrow().focus_widget();
        // Non-intrusive left-rail click-to-select: observes single clicks
        // strictly inside the narrow left gutter (`x < content_x`) without
        // claiming press events, so native drag-selection from column 0,
        // double/triple-click selection, and app mouse reporting stay untouched.
        {
            let gesture = gtk::GestureClick::new();
            gesture.set_button(1);
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            let pressed_zone = Rc::new(Cell::new(None));
            let weak_press = Rc::downgrade(view);
            let pressed_for_press = pressed_zone.clone();
            gesture.connect_pressed(move |gesture, n_press, x, y| {
                let Some(view) = weak_press.upgrade() else {
                    pressed_for_press.set(None);
                    return;
                };
                let target = (n_press == 1
                    && !view.fullscreen.get()
                    && view.bstate.get() != BlockState::AltScreen
                    && view.mouse_reporting_mode.get() == super::MouseReporting::OFF)
                    .then(|| {
                        gesture.widget().and_then(|widget| {
                            view.render_backend
                                .unified_zone_at_point(&widget, x, y, true)
                        })
                    })
                    .flatten();
                pressed_for_press.set(target);
            });
            let weak_release = Rc::downgrade(view);
            gesture.connect_released(move |gesture, n_press, x, y| {
                let Some(start_zone) = pressed_zone.take() else {
                    return;
                };
                let Some(view) = weak_release.upgrade() else {
                    return;
                };
                if n_press != 1
                    || view.fullscreen.get()
                    || view.bstate.get() == BlockState::AltScreen
                    || view.mouse_reporting_mode.get() != super::MouseReporting::OFF
                    || view.has_copyable_selection()
                {
                    return;
                }
                let released_zone = gesture.widget().and_then(|widget| {
                    view.render_backend
                        .unified_zone_at_point(&widget, x, y, true)
                });
                if released_zone == Some(start_zone) {
                    let next = toggle_gutter_selection(view.navigated_record_id.get(), start_zone);
                    view.set_navigated_record_id(next);
                    if let Some(bar) = &view.unified_navigation {
                        bar.request_refresh();
                    }
                }
            });
            focus_widget.add_controller(gesture);
        }
        // Subtle left-rail hover highlight & pointer cue strictly inside the
        // narrow gutter (`0 <= x < content_x`). Preserves text-beam, hyperlink,
        // inline-image, and AltScreen cursors by saving/restoring only when
        // transitioning across the gutter boundary.
        let saved_gutter_cursor: Rc<RefCell<Option<Option<gtk::gdk::Cursor>>>> =
            Rc::new(RefCell::new(None));
        {
            let motion = gtk::EventControllerMotion::new();
            motion.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak_motion = Rc::downgrade(view);
            let cursor_for_motion = saved_gutter_cursor.clone();
            motion.connect_motion(move |controller, x, y| {
                let Some(view) = weak_motion.upgrade() else {
                    return;
                };
                let Some(widget) = controller.widget() else {
                    return;
                };
                let hovered = (!view.fullscreen.get()
                    && view.bstate.get() != BlockState::AltScreen
                    && view.mouse_reporting_mode.get() == super::MouseReporting::OFF)
                    .then(|| {
                        view.render_backend
                            .unified_zone_at_point(&widget, x, y, true)
                    })
                    .flatten();
                view.set_hovered_record_id(hovered);
                if hovered.is_some() {
                    let mut saved = cursor_for_motion.borrow_mut();
                    if saved.is_none() {
                        *saved = Some(widget.cursor());
                        widget.set_cursor_from_name(Some("pointer"));
                    }
                } else if let Some(previous) = cursor_for_motion.borrow_mut().take() {
                    widget.set_cursor(previous.as_ref());
                }
            });
            let weak_leave = Rc::downgrade(view);
            let cursor_for_leave = saved_gutter_cursor.clone();
            motion.connect_leave(move |controller| {
                if let Some(view) = weak_leave.upgrade() {
                    view.set_hovered_record_id(None);
                }
                if let (Some(widget), Some(previous)) =
                    (controller.widget(), cursor_for_leave.borrow_mut().take())
                {
                    widget.set_cursor(previous.as_ref());
                }
            });
            focus_widget.add_controller(motion);
        }
        let weak = Rc::downgrade(view);
        view.jump_fab.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let _ = view.return_to_live();
            }
        });
        let weak = Rc::downgrade(view);
        let cursor_for_alt = saved_gutter_cursor;
        let widget_for_alt = focus_widget.downgrade();
        view.connect_alt_screen_transition(move |_| {
            if let Some(view) = weak.upgrade() {
                view.set_hovered_record_id(None);
                if let (Some(widget), Some(previous)) =
                    (widget_for_alt.upgrade(), cursor_for_alt.borrow_mut().take())
                {
                    widget.set_cursor(previous.as_ref());
                }
                if let Some(bar) = &view.unified_navigation {
                    bar.request_refresh();
                }
                (view.resize_kick)();
            }
        });
        view.sync_unified_scroll_state();
        refresh();
    }

    fn unified_adjustment(&self) -> Option<gtk::Adjustment> {
        self.active.borrow().surface_adjustment()
    }

    fn unified_position(&self) -> Option<Position> {
        self.unified_adjustment()
            .as_ref()
            .and_then(terminal_position)
    }

    fn sync_unified_scroll_state(&self) {
        let reading = self.bstate.get() != BlockState::AltScreen
            && !self.fullscreen.get()
            && self
                .unified_position()
                .is_some_and(|position| position.reading);
        self.user_scrolled_up.set(reading);
        if !reading {
            self.unread_count.set(0);
        }
        // The permanent toolbar already owns Return to live. Do not rebuild
        // the Block FAB's child widgets for every native scroll/range signal.
        self.jump_fab.set_visible(false);
        if let Some(bar) = &self.unified_navigation {
            bar.request_refresh();
        }
    }

    pub(crate) fn return_to_live(&self) -> Result<(), &'static str> {
        let Some(bar) = &self.unified_navigation else {
            return Err("Return to live is available in Unified mode.");
        };
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let _guard = bar.guard();
        self.selection_feed_hold.flush_now();
        if let Some(adjustment) = self.unified_adjustment() {
            adjustment
                .set_value((adjustment.upper() - adjustment.page_size()).max(adjustment.lower()));
        }
        self.set_navigated_record_id(None);
        self.set_hovered_record_id(None);
        self.user_scrolled_up.set(false);
        self.unread_count.set(0);
        self.jump_fab.set_visible(false);
        self.grab_focus();
        bar.request_refresh();
        Ok(())
    }

    pub(crate) fn navigate_unified_command(
        &self,
        previous: bool,
    ) -> Result<RecordNavigationResult, &'static str> {
        let Some(bar) = &self.unified_navigation else {
            return Err("Command navigation is available in Unified mode.");
        };
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let selected = self.navigated_record_id.get();
        let adjustment = self.unified_adjustment();
        let position = adjustment.as_ref().and_then(terminal_position);
        let viewport = adjustment.map_or(f64::NAN, |adjustment| adjustment.value());
        let destination = {
            let BackendRecords::Metadata(zones) = self.render_backend.records() else {
                unreachable!();
            };
            let reading = position.is_none_or(|position| position.reading);
            let prove_locations = selected.is_none()
                && position.is_some_and(|position| position.reading)
                && viewport.is_finite();
            let records = zones
                .records
                .iter()
                .filter(|record| navigable_record(record))
                .map(|record| {
                    let proof = prove_locations
                        .then(|| self.render_backend.record_scroll_value(record.id))
                        .flatten();
                    (record.id, proof)
                });
            step(records, selected, reading, viewport, previous)
        };
        match destination {
            Step::Record(id) => Ok(self.navigate_to_record_id(id, false)),
            Step::Live => { self.return_to_live()?; Ok(RecordNavigationResult::Navigated) }
            Step::Empty => Err("No completed commands yet. Browse becomes useful after shell integration records a command."),
            Step::Oldest => Err("Already at the oldest retained command."),
            Step::Stale => {
                self.set_navigated_record_id(None);
                bar.request_refresh();
                Err("That command is no longer retained. Choose another command in Browse.")
            }
            Step::Unproven => Err("No exact command location is available in this direction. Use Browse to inspect retained commands."),
        }
    }

    pub(super) fn copy_unified_record_command(&self, id: u64) -> Result<(), &'static str> {
        if self.unified_navigation.is_none() {
            return Err("Current-command copy is available in Unified mode.");
        }
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let command = {
            let BackendRecords::Metadata(zones) = self.render_backend.records() else {
                unreachable!();
            };
            let record =
                zones.records.iter().find(|record| record.id == id).ok_or(
                    "That command is no longer retained. Choose another command in Browse.",
                )?;
            if record.is_background
                || !command_is_copyable(
                    &record.cmd,
                    record.command_source == super::CommandTextSource::ScreenAfterTruncation,
                )
            {
                return Err("Complete, copyable command text is unavailable. Use Browse to inspect the retained record.");
            }
            record.cmd.clone()
        };
        self.root.clipboard().set_text(&command);
        Ok(())
    }

    pub(crate) fn copy_current_unified_command(&self) -> Result<(), &'static str> {
        if self.unified_navigation.is_none() {
            return Err("Current-command copy is available in Unified mode.");
        }
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let id = self
            .navigated_record_id
            .get()
            .ok_or("Choose a command with Previous, Next or Browse first.")?;
        self.copy_unified_record_command(id)
    }

    pub(crate) fn toggle_current_unified_bookmark(&self) -> Result<bool, &'static str> {
        if self.unified_navigation.is_none() {
            return Err("Current-command bookmarking is available in Unified mode.");
        }
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let id = self
            .navigated_record_id
            .get()
            .ok_or("Choose a command with Previous, Next or Browse first.")?;
        self.toggle_record_bookmark(id)
            .ok_or("That command is no longer retained. Choose another command in Browse.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_position_tracks_range_only_growth_and_rejects_invalid_geometry() {
        assert!(!position(0.0, 100.0, 20.0, 80.0).unwrap().reading);
        assert_eq!(
            position(0.0, 110.0, 20.0, 80.0),
            Some(Position {
                reading: true,
                rows_above_live: 10
            })
        );
        assert!(!position(20.0, 25.0, 40.0, 20.0).unwrap().reading);
        for input in [
            (0.0, 2.0, 0.0, 0.0),
            (5.0, 2.0, 1.0, 0.0),
            (0.0, f64::INFINITY, 1.0, 0.0),
            (0.0, 3.0, 1.0, f64::NAN),
        ] {
            assert!(position(input.0, input.1, input.2, input.3).is_none());
        }
    }

    #[test]
    fn explicit_commands_do_not_wrap_and_retired_identity_cannot_select_a_replacement() {
        let records = [(10, None), (20, None), (30, None)];
        assert_eq!(
            step(records.into_iter(), None, false, 80.0, true),
            Step::Record(30)
        );
        assert_eq!(
            step(records.into_iter(), Some(30), true, 80.0, true),
            Step::Record(20)
        );
        assert_eq!(
            step(records.into_iter(), Some(10), true, 0.0, true),
            Step::Oldest
        );
        assert_eq!(
            step(records.into_iter(), Some(30), true, 80.0, false),
            Step::Live
        );
        assert_eq!(
            step(records.into_iter(), Some(15), true, 40.0, false),
            Step::Stale
        );
        assert_eq!(
            step(std::iter::empty(), None, false, 0.0, true),
            Step::Empty
        );
    }

    #[test]
    fn previous_at_the_live_edge_only_reads_the_newest_commands() {
        let visited = Cell::new(0);
        let records = || {
            (1..=100_000).map(|id| {
                visited.set(visited.get() + 1);
                (id, None)
            })
        };
        assert_eq!(
            step(records(), None, false, 0.0, true),
            Step::Record(100_000)
        );
        assert_eq!(visited.replace(0), 1);
        assert_eq!(
            step(records(), Some(100_000), true, 0.0, true),
            Step::Record(99_999)
        );
        assert_eq!(visited.get(), 2);
    }

    #[test]
    fn viewport_navigation_uses_only_proven_heads_with_stable_bottom_ties() {
        let records = [(1, Some(10.0)), (2, None), (3, Some(80.0)), (4, Some(80.0))];
        assert_eq!(
            step(records.into_iter(), None, true, 40.0, false),
            Step::Record(3)
        );
        assert_eq!(
            step(records.into_iter(), None, true, 40.0, true),
            Step::Record(1)
        );
        assert_eq!(
            step(records.into_iter(), Some(3), true, 80.0, false),
            Step::Record(4)
        );
        assert_eq!(
            step(records.into_iter(), None, true, 90.0, true),
            Step::Record(4)
        );
        assert_eq!(
            step(records.into_iter(), None, true, 90.0, false),
            Step::Live
        );
        assert_eq!(
            step([(1, None)].into_iter(), None, true, 40.0, true),
            Step::Unproven
        );
        assert_eq!(
            step([(1, Some(f64::NAN))].into_iter(), None, true, 40.0, false),
            Step::Unproven
        );
    }

    #[test]
    fn command_labels_are_bounded_single_line_and_do_not_render_direction_overrides() {
        assert_eq!(
            command_preview("echo one\n\u{202e}<two>"),
            "echo one  <two>"
        );
        assert_eq!(command_preview(&"界".repeat(200)).chars().count(), 160);
    }

    #[test]
    fn command_copy_preserves_structure_but_never_copies_a_partial_or_hidden_control_command() {
        for command in [
            "printf '你好 🦀'",
            "for x in one two; do\n\tprintf '%s\\n' \"$x\"\ndone",
        ] {
            assert!(command_is_copyable(command, false));
            assert!(!command_is_copyable(command, true));
        }
        for command in [
            "",
            " \n\t",
            "echo\u{1b}[31mred",
            "echo\rhidden",
            "echo\u{202e}hidden",
            "echo\u{200b}hidden",
        ] {
            assert!(!command_is_copyable(command, false));
        }
        assert!(command_is_copyable(
            &"a".repeat(MAX_COPY_COMMAND_BYTES),
            false
        ));
        assert!(!command_is_copyable(
            &"a".repeat(MAX_COPY_COMMAND_BYTES + 1),
            false
        ));
    }

    #[test]
    fn bookmark_toggle_presentation_and_gutter_selection_stay_consistent() {
        assert_eq!(bookmark_toggle_glyph(false), "☆");
        assert_eq!(bookmark_toggle_glyph(true), "★");
        assert!(bookmark_toggle_tooltip(false, false).contains("Previous, Next or Browse"));
        assert_eq!(
            bookmark_toggle_tooltip(true, false),
            "Bookmark this command"
        );
        assert_eq!(
            bookmark_toggle_tooltip(true, true),
            "Remove bookmark from this command"
        );
        assert_eq!(toggle_gutter_selection(None, 7), Some(7));
        assert_eq!(toggle_gutter_selection(Some(7), 7), None);
        assert_eq!(toggle_gutter_selection(Some(7), 9), Some(9));
    }

    #[test]
    fn reading_live_caption_tooltip_and_bare_escape_match_expected_states() {
        assert_eq!(format_live_button_caption(false, 0), "Live");
        assert_eq!(format_live_button_caption(false, 5), "Live");
        assert_eq!(format_live_button_caption(true, 0), "Live");
        assert_eq!(format_live_button_caption(true, 4), "Live · +4");
        assert_eq!(format_live_button_caption(true, 120), "Live · +99+");

        assert_eq!(
            format_reading_status_tooltip(1, 0),
            "1 row above live input"
        );
        assert_eq!(
            format_reading_status_tooltip(12, 1),
            "12 rows above live input · 1 new command"
        );
        assert_eq!(
            format_reading_status_tooltip(12, 3),
            "12 rows above live input · 3 new commands"
        );

        assert!(is_bare_escape_key(
            gtk::gdk::Key::Escape,
            gtk::gdk::ModifierType::empty()
        ));
        assert!(is_bare_escape_key(
            gtk::gdk::Key::Escape,
            gtk::gdk::ModifierType::LOCK_MASK
        ));
        assert!(!is_bare_escape_key(
            gtk::gdk::Key::Escape,
            gtk::gdk::ModifierType::CONTROL_MASK
        ));
        assert!(!is_bare_escape_key(
            gtk::gdk::Key::Return,
            gtk::gdk::ModifierType::empty()
        ));
    }
}
