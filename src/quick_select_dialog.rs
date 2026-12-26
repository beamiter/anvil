use crate::quick_select::QuickSelect;
use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use relm4::{adw, gtk};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[cfg(anvil_shared_terminal)]
impl QuickSelect {
    /// Use the same cell provenance and concealment rules for both GTK hosts.
    pub(crate) fn scan_cell_frame(
        &mut self,
        frame: &jterm_engine::frame::CellFrame,
        clipped: bool,
    ) {
        let rows = frame.rows();
        self.scan_grid(
            rows.len(),
            |row| rows[row].wrapped,
            |row, line| {
                use jterm_engine::WrapMargin;
                let margin = frame.wrap_margin(row);
                if (row == 0 && clipped) || margin == WrapMargin::Resized {
                    return None;
                }
                let cells = &rows[row].cells;
                let width = if rows[row].wrapped {
                    let gap = usize::from(margin == WrapMargin::SyntheticGap);
                    frame
                        .synthetic_copy_suffix_start(row)
                        .unwrap_or_else(|| cells.len().saturating_sub(gap))
                } else {
                    cells
                        .iter()
                        .rposition(|cell| !cell.is_reflow_trimmable_blank())
                        .map_or(0, |col| col + 1)
                };
                for (column, cell) in cells.get(..width)?.iter().enumerate() {
                    if cell.flags.wide_continuation() {
                        continue;
                    }
                    if cell.flags.concealed() {
                        return None;
                    }
                    let mut scalar = [0; 4];
                    line.push(
                        frame
                            .cluster_text(row, column)
                            .unwrap_or_else(|| cell.character.encode_utf8(&mut scalar)),
                    )?;
                }
                Some(())
            },
        );
    }
}

pub(crate) struct Snapshot {
    ready: QuickSelect,
    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    alternate: Option<Alternate>,
}

impl From<QuickSelect> for Snapshot {
    fn from(ready: QuickSelect) -> Self {
        Self {
            ready,
            #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
            alternate: None,
        }
    }
}

#[cfg(all(anvil_shared_terminal, target_os = "linux"))]
pub(crate) struct Alternate {
    observer: jterm_gtk_view::RuntimeObserver,
    painted: gtk::glib::GString,
}

#[cfg(all(anvil_shared_terminal, target_os = "linux"))]
impl Alternate {
    /// A read-only observer supplies wrap metadata that a TextView lacks.
    /// Never mix newer PTY content, primary history or a different geometry
    /// into the snapshot. The painted buffer includes right padding.
    pub(crate) fn matches(frame: &jterm_engine::frame::CellFrame, mut painted: &str) -> bool {
        if frame.stamp().screen != jterm_engine::frame::Screen::Alternate {
            return false;
        }
        for (row, data) in frame.rows().iter().enumerate() {
            if row > 0 {
                let Some(rest) = painted.strip_prefix('\n') else {
                    return false;
                };
                painted = rest;
            }
            for (column, cell) in data.cells.iter().enumerate() {
                if cell.flags.wide_continuation() {
                    continue;
                }
                let mut scalar = [0; 4];
                let text = frame
                    .cluster_text(row, column)
                    .unwrap_or_else(|| cell.character.encode_utf8(&mut scalar));
                let Some(rest) = painted.strip_prefix(text) else {
                    return false;
                };
                painted = rest;
            }
        }
        painted.is_empty()
    }

    fn snapshot(&self) -> Option<QuickSelect> {
        let publication = self.observer.latest()?;
        if !Self::matches(&publication.frame, &self.painted) {
            return None;
        }
        let mut picker = QuickSelect::new();
        picker.scan_cell_frame(&publication.frame, false);
        Some(picker)
    }
}

impl Snapshot {
    fn resolve(self, display: impl FnOnce(QuickSelect) + 'static) {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(alternate) = self.alternate {
            if let Some(picker) = alternate.snapshot() {
                display(picker);
            } else {
                // Publication is asynchronous (16 ms cadence). Own focus
                // immediately, keep typing responsive and never poll the PTY.
                gtk::glib::timeout_add_local_once(
                    std::time::Duration::from_millis(24),
                    move || {
                        display(alternate.snapshot().unwrap_or(self.ready));
                    },
                );
            }
            return;
        }
        display(self.ready);
    }
}

/// GtkTextView paragraphs are physical rows. Use the pane's painted
/// reference context to recover the *one logical line* at each row, not
/// the surrounding lines, OSC 8 URI or an unrelated live grid. Never move
/// the cursor or change the selection to retrieve text.
#[cfg(all(anvil_shared_terminal, target_os = "linux"))]
pub(crate) fn screen(
    pane: &jterm_gtk_view::TerminalPane<crate::pty::OwnedPty>,
) -> Option<Snapshot> {
    use unicode_width::UnicodeWidthStr;
    let view = pane.screen();
    if !view.is_mapped() || view.is_editable() || !pane.view_is_attached() {
        return None;
    }
    let buffer = view.buffer();
    let mut snapshot = QuickSelect::new();
    let cols = usize::from(pane.grid_size().0);
    // A standalone pane exposes a physical-row scrollbar next to its
    // overlay, but not the offscreen wrap flag. At the live edge we cannot
    // certify the first logical line if earlier history exists. A scrolled
    // presentation can instead certify it via the reference context.
    let rail = view
        .ancestor(gtk::Overlay::static_type())
        .and_then(|overlay| overlay.next_sibling())
        .and_then(|sibling| sibling.downcast::<gtk::Scrollbar>().ok())
        .filter(|bar| bar.orientation() == gtk::Orientation::Vertical)
        .map(|bar| bar.adjustment());
    let preceding = rail.as_ref().is_none_or(|a| a.value() > a.lower());
    let following = rail
        .as_ref()
        .is_some_and(|a| a.value() + a.page_size() < a.upper());
    let mut budget = crate::quick_select::MAX_BYTES;
    let mut lines = Vec::new();
    let mut skip_next = false;
    let mut group_start = 0;
    let mut missing_wraps = false;
    let mut may_observe = !following && !preceding;
    for row in 0..buffer.line_count() {
        let start = buffer.iter_at_line(row)?;
        if start.ends_line() {
            skip_next = false;
            continue;
        }
        let mut end = start;
        end.forward_to_line_end();
        let raw = buffer.text(&start, &end, false);
        let raw = raw.trim_end_matches(' ');
        let full = raw.width().saturating_add(1) >= cols;
        let rect = view.iter_location(&start);
        let (x, y) = view.buffer_to_window_coords(
            gtk::TextWindowType::Widget,
            rect.x() + rect.width() / 4,
            rect.y() + rect.height() / 2,
        );
        let context = pane.local_reference_text_at(x.into(), y.into());
        // A terminal pads short physical rows to the viewport width.
        // Prefer the actual logical line boundaries whenever available.
        let (value, continuation, wraps) = if let Some((context, offset)) = &context {
            let tail = context[*offset..].split('\n').next()?;
            (
                tail,
                *offset > 0 && !context[..*offset].ends_with('\n'),
                tail.trim_end_matches(' ').len() > raw.len(),
            )
        } else {
            (raw, skip_next, full)
        };
        skip_next = wraps;
        if !continuation {
            group_start = lines.len();
        }
        // SGR 8 uses an ink mask, not GtkTextTag::invisible. A covered
        // fragment invalidates the logical line, including an earlier head.
        let mut style = start;
        let concealed = loop {
            if style.tags().iter().any(|tag| {
                tag.name()
                    .is_some_and(|name| name.starts_with("jterm-concealed-"))
            }) {
                break true;
            }
            if !style.forward_to_tag_toggle(None::<&gtk::TextTag>) || style.offset() >= end.offset()
            {
                break false;
            }
        };
        let uncertain_edge = (row == 0 && preceding && !following)
            || (row + 1 == buffer.line_count() && following && full);
        may_observe &= !concealed;
        if concealed || uncertain_edge {
            lines.truncate(group_start);
            snapshot.mark_limited();
            continue;
        }
        if continuation {
            // The previous physical row already supplied this value.
            continue;
        }
        // Mouse-reporting applications and explicit links may not
        // expose reference context. Never guess at an uncertain wrap.
        if context.is_none() && (full || (row == 0 && preceding)) {
            missing_wraps = true;
            snapshot.mark_limited();
            continue;
        }
        let Some(left) = budget.checked_sub(value.len()) else {
            may_observe = false;
            snapshot.mark_limited();
            break;
        };
        budget = left;
        lines.push(value.to_owned());
    }
    for line in lines.iter().rev() {
        snapshot.scan(line);
    }
    let mut result = Snapshot::from(snapshot);
    if missing_wraps
        && may_observe
        && buffer.char_count() as usize <= crate::quick_select::MAX_BYTES
    {
        if let Some(observer) = pane.runtime().and_then(|owner| owner.observe().ok()) {
            let (start, end) = buffer.bounds();
            let painted = buffer.text(&start, &end, false);
            if painted.len() <= crate::quick_select::MAX_BYTES {
                result.alternate = Some(Alternate { observer, painted });
            }
        }
    }
    Some(result)
}

pub(crate) fn owns_keyboard(window: &adw::ApplicationWindow) -> bool {
    window
        .visible_dialog()
        .is_some_and(|dialog| dialog.has_css_class("quick-select"))
}

pub(crate) fn present(window: &adw::ApplicationWindow, owner: &gtk::Widget, source: Snapshot) {
    if !owner.is_mapped() || owns_keyboard(window) {
        return;
    }
    let dialog = adw::Dialog::builder()
        .title("Quick Select")
        .content_width(640)
        .content_height(480)
        .build();
    dialog.add_css_class("workspace-dialog");
    dialog.add_css_class("quick-select");
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_start(14);
    body.set_margin_end(14);
    body.set_margin_bottom(12);
    let query = gtk::Entry::builder()
        .placeholder_text("Filter, e.g. ext:rs -name:*test*")
        .max_length(2048)
        .build();
    query.set_icon_from_icon_name(
        gtk::EntryIconPosition::Primary,
        Some("system-search-symbolic"),
    );
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let empty = gtk::Label::builder()
        .wrap(true)
        .margin_top(24)
        .margin_bottom(24)
        .build();
    empty.add_css_class("dim-label");
    list.set_placeholder(Some(&empty));
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let status = gtk::Label::builder()
        .hexpand(true)
        .xalign(0.0)
        .wrap(true)
        .build();
    status.add_css_class("dim-label");
    let json = gtk::Button::with_label("Copy JSON");
    json.set_tooltip_text(Some("Copy filtered values as a JSON array (Shift+Enter)"));
    let all = gtk::Button::with_label("Copy matches");
    all.set_tooltip_text(Some("Copy all filtered results, one per line (Ctrl+Enter)"));
    let copy = gtk::Button::with_label("Copy");
    copy.add_css_class("suggested-action");
    footer.append(&status);
    footer.append(&json);
    footer.append(&all);
    footer.append(&copy);
    body.append(&query);
    body.append(&scroll);
    body.append(&footer);
    let help = gtk::Label::builder()
        .label("↑ ↓  Navigate    Enter  Copy    Ctrl+Enter  Copy matches    Shift+Enter  JSON    Esc  Cancel")
        .wrap(true)
        .build();
    help.add_css_class("caption");
    body.append(&help);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let snapshot = Rc::new(RefCell::new(QuickSelect::new()));
    copy.set_sensitive(false);
    all.set_sensitive(false);
    json.set_sensitive(false);
    source.resolve({
        let scroll = scroll.clone();
        let query = query.clone();
        let list = list.clone();
        let snapshot = snapshot.clone();
        let copy = copy.clone();
        let all = all.clone();
        let json = json.clone();
        move |picker| {
            // Allocate each row once. Its immutable index identifies the original
            // value even across a query edit between pointer press and release.
            let mut rows = Vec::new();
            for (_, item) in picker.results() {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                line.set_margin_start(10);
                line.set_margin_end(10);
                line.set_margin_top(8);
                line.set_margin_bottom(8);
                let value = gtk::Label::builder()
                    .label(&*item.value)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .hexpand(true)
                    .build();
                value.add_css_class("monospace");
                value.set_tooltip_text(Some(&item.value));
                let hint = gtk::Label::new(Some(item.kind));
                hint.add_css_class("dim-label");
                hint.add_css_class("caption");
                line.append(&value);
                line.append(&hint);
                let row = gtk::ListBoxRow::builder()
                    .child(&line)
                    .focusable(false)
                    .build();
                list.append(&row);
                rows.push((row, hint, Cell::new(None)));
            }
            *snapshot.borrow_mut() = picker;
            let filter = move |text: &str| {
                let mut snapshot = snapshot.borrow_mut();
                snapshot.filter(text);
                let mut visible = snapshot.results().enumerate().peekable();
                for (id, (row, hint, last_slot)) in rows.iter().enumerate() {
                    let show = visible.peek().is_some_and(|(_, (index, _))| *index == id);
                    row.set_visible(show);
                    if let Some((pos, (_, item))) = show.then(|| visible.next()).flatten() {
                        // Only the first nine positions have numbered hints.
                        // Hidden rows keep their last label until shown again.
                        let slot = (pos < 9).then_some(pos);
                        if last_slot.replace(slot) != slot {
                            hint.set_text(&item.hint(pos));
                        }
                        if pos == 0 {
                            list.select_row(Some(row));
                        }
                    }
                }
                empty.set_text(if let Some(hint) = snapshot.filter_hint() {
                    hint
                } else if rows.is_empty() {
                    "No copyable values in this terminal snapshot"
                } else {
                    "No matches. Try a shorter filter."
                });
                status.set_text(&snapshot.status());
                copy.set_sensitive(snapshot.len() != 0);
                all.set_sensitive(snapshot.len() != 0);
                json.set_sensitive(snapshot.len() != 0);
                scroll.vadjustment().set_value(0.0);
            };
            filter(&query.text());
            query.connect_changed(move |entry| filter(&entry.text()));
        }
    });

    let finish = {
        let dialog = dialog.downgrade();
        let owner = owner.downgrade();
        Rc::new(move |text: Option<String>| {
            let (Some(dialog), Some(owner), Some(text)) = (dialog.upgrade(), owner.upgrade(), text)
            else {
                return;
            };
            if dialog.is_mapped() && owner.is_mapped() {
                owner.clipboard().set_text(&text);
                crate::enter_ownership::claim_pressed();
                dialog.force_close();
            }
        })
    };
    let accept = {
        let snapshot = snapshot.clone();
        let finish = finish.clone();
        move |row: &gtk::ListBoxRow| finish(snapshot.borrow().copy_row(row.index() as usize))
    };
    list.connect_row_activated(move |_, row| accept(row));
    let selected = {
        let list = list.clone();
        move || {
            if let Some(row) = list.selected_row() {
                row.emit_activate();
            }
        }
    };
    // Candidate selection belongs to the IME. In particular, arrows and
    // Escape must reach GtkText before the dialog navigates or dismisses.
    let find_input = crate::find_input::FindInput::default();
    find_input.bind(&query);
    query.connect_activate({
        let selected = selected.clone();
        let find_input = find_input.clone();
        move |_| {
            if !find_input.composing() {
                selected();
            }
        }
    });
    copy.connect_clicked(move |_| selected());
    json.connect_clicked({
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        move |_| finish(snapshot.borrow().copy_json())
    });
    all.connect_clicked({
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        move |_| finish(snapshot.borrow().copy_all())
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_dialog = dialog.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        if find_input.composing() {
            return false.into();
        }
        let Some(dialog) = weak_dialog.upgrade() else {
            return false.into();
        };
        let mods = state & gtk::accelerator_get_default_mod_mask();
        if key == Key::Escape {
            dialog.force_close();
        } else if mods == ModifierType::ALT_MASK {
            let Some(number) = key
                .to_unicode()
                .and_then(|c| c.to_digit(10))
                .filter(|n| *n != 0)
            else {
                return false.into();
            };
            finish(snapshot.borrow().copy_at(number as usize - 1));
        } else if mods == ModifierType::SHIFT_MASK && matches!(key, Key::Return | Key::KP_Enter) {
            finish(snapshot.borrow().copy_json());
        } else if mods == ModifierType::CONTROL_MASK && matches!(key, Key::Return | Key::KP_Enter) {
            finish(snapshot.borrow().copy_all());
        } else {
            let delta = match key {
                Key::Down => 1,
                Key::Up => -1,
                Key::Page_Down => 8,
                Key::Page_Up => -8,
                _ => return false.into(),
            };
            let snapshot = snapshot.borrow();
            let current = list.selected_row().map(|row| row.index() as usize);
            let pos = snapshot
                .results()
                .position(|(id, _)| Some(id) == current)
                .unwrap_or(0);
            let next = pos
                .saturating_add_signed(delta)
                .min(snapshot.len().saturating_sub(1));
            if let Some((id, _)) = snapshot.results().nth(next) {
                if let Some(row) = list.row_at_index(id as i32) {
                    list.select_row(Some(&row));
                    if let Some(bounds) = row.compute_bounds(&list) {
                        scroll
                            .vadjustment()
                            .clamp_page(bounds.y() as f64, (bounds.y() + bounds.height()) as f64);
                    }
                }
            };
        }
        true.into()
    });
    dialog.add_controller(keys);
    let on_hide = owner.connect_unmap({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.force_close();
            }
        }
    });
    let on_hide = RefCell::new(Some(on_hide));
    let weak = owner.downgrade();
    dialog.connect_closed(move |_| {
        if let (Some(owner), Some(id)) = (weak.upgrade(), on_hide.take()) {
            owner.disconnect(id);
        }
    });
    dialog.set_focus(Some(&query));
    dialog.present(Some(window));
    query.grab_focus();
}

#[cfg(all(test, anvil_shared_terminal, target_os = "linux"))]
#[test]
fn alternate_wraps_require_identical_painted_text_and_geometry() {
    use jterm_engine::terminal::Terminal;
    let mut terminal = Terminal::new(2, 8).unwrap();
    terminal.feed(b"./abcde-fgh").unwrap();
    let painted = "./abcde-\nfgh     ";
    let primary = terminal.frame().unwrap();
    assert!(!Alternate::matches(&primary, painted));
    terminal.feed(b"\x1b[?1049h\x1b[H./abcde-fgh").unwrap();
    let frame = terminal.frame().unwrap();
    assert!(Alternate::matches(&frame, painted));
    assert!(!Alternate::matches(&frame, "./abcde-\nfgi     "));
    assert!(!Alternate::matches(&frame, "./abcd\ne-fgh     "));
    assert!(!Alternate::matches(&frame, "./abcde-\nfgh     \n"));
    let mut snapshot = QuickSelect::new();
    snapshot.scan_cell_frame(&frame, false);
    assert_eq!(snapshot.copy_all().as_deref(), Some("./abcde-fgh"));
    terminal.feed(b"\x1b[2;1H\x1b[8mfgh").unwrap();
    let mut concealed = QuickSelect::new();
    concealed.scan_cell_frame(&terminal.frame().unwrap(), false);
    assert_eq!(concealed.copy_all(), None);
}
