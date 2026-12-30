use crate::quick_select::{QuickSelect, MAX_FILTER_CHARS};
use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use relm4::{adw, gtk};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::list_paging::ListMove;

#[path = "quick_select_shortcuts.rs"]
mod shortcuts;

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

/// Pin refreshes to the opening pane without extending its lifetime.
pub(crate) struct Source {
    initial: Snapshot,
    reload: Box<dyn Fn() -> Option<Snapshot>>,
}

pub(crate) fn block(view: &Rc<crate::block_view::TermView>) -> Source {
    let initial = view.quick_select().into();
    let view = Rc::downgrade(view);
    Source {
        initial,
        reload: Box::new(move || Some(view.upgrade()?.quick_select().into())),
    }
}

#[cfg(all(anvil_shared_terminal, target_os = "linux"))]
pub(crate) fn screen(
    pane: &Rc<jterm_gtk_view::TerminalPane<crate::pty::OwnedPty>>,
) -> Option<Source> {
    let initial = capture_screen(pane)?;
    let pane = Rc::downgrade(pane);
    Some(Source {
        initial,
        reload: Box::new(move || capture_screen(pane.upgrade()?.as_ref())),
    })
}

struct Snapshot {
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
fn capture_screen(pane: &jterm_gtk_view::TerminalPane<crate::pty::OwnedPty>) -> Option<Snapshot> {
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

fn owner_is_attached(owner: &gtk::Widget, child: &impl IsA<gtk::Widget>) -> bool {
    owner.is_mapped() && owner.root() == child.root()
}

fn owner_is_current(owner: &gtk::Widget, child: &impl IsA<gtk::Widget>) -> bool {
    owner_is_attached(owner, child)
        && owner
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|window| window.is_active())
}

fn close_picker(dialog: &adw::Dialog, closing: &Cell<bool>) {
    if closing.replace(true) {
        return;
    }
    // libadwaita 1.5 maps the dialog before opening its sheet. Until the
    // content maps, force_close() would leave the sheet scheduled to open.
    let Some(content) = dialog.child().filter(|child| !child.is_mapped()) else {
        dialog.force_close();
        return;
    };
    let dialog = dialog.downgrade();
    content.add_tick_callback(move |_, _| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.force_close();
        }
        gtk::glib::ControlFlow::Break
    });
}

struct ResultRow {
    row: gtk::ListBoxRow,
    hint: gtk::Label,
    last_slot: Cell<usize>,
}

struct Results {
    snapshot: Rc<RefCell<QuickSelect>>,
    rows: RefCell<Vec<ResultRow>>,
    generation: Cell<u64>,
    loading: Cell<bool>,
    reveal_ticks: Cell<u8>,
    footer: gtk::Box,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    status: gtk::Label,
    copy: gtk::Button,
    all: gtk::Button,
    json: gtk::Button,
    paths: gtk::Button,
    args: gtk::Button,
    names: gtk::Button,
    locations: gtk::Button,
    dirs: gtk::Button,
    hosts: gtk::Button,
}

// Focus stays in the entry while the list changes. Expose correction hints
// there as well, without marking a valid empty result or a failed refresh.
fn set_filter_error(query: &gtk::Entry, hint: Option<&str>) {
    if let Some(hint) = hint {
        query.add_css_class("error");
        query.update_property(&[gtk::accessible::Property::Description(hint)]);
        query.update_state(&[gtk::accessible::State::Invalid(
            gtk::AccessibleInvalidState::True,
        )]);
    } else if query.has_css_class("error") {
        query.remove_css_class("error");
        query.reset_state(gtk::AccessibleState::Invalid);
        query.reset_property(gtk::AccessibleProperty::Description);
    }
}

impl Results {
    fn load(self: &Rc<Self>, query: &gtk::Entry, source: Option<Snapshot>) {
        // A delayed alternate-screen observation may complete after a new
        // refresh. Invalidate its rows and copy targets before awaiting it.
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.loading.set(true);
        *self.snapshot.borrow_mut() = QuickSelect::new();
        for result in self.rows.take() {
            self.list.remove(&result.row);
        }
        self.copy.set_sensitive(false);
        self.all.set_sensitive(false);
        self.json.set_sensitive(false);
        self.paths.set_sensitive(false);
        self.args.set_sensitive(false);
        self.names.set_sensitive(false);
        self.locations.set_sensitive(false);
        self.dirs.set_sensitive(false);
        self.hosts.set_sensitive(false);
        self.status.set_text("");
        set_filter_error(query, None);
        let Some(source) = source else {
            self.populate(QuickSelect::unavailable());
            self.filter(query);
            return;
        };
        self.empty.set_text("Reading terminal…");
        let results = Rc::downgrade(self);
        let query = query.downgrade();
        source.resolve(move |picker| {
            let (Some(results), Some(query)) = (results.upgrade(), query.upgrade()) else {
                return;
            };
            if results.generation.get() == generation {
                results.populate(picker);
                results.filter(&query);
            }
        });
    }

    fn selected_bounds(&self) -> Option<(f64, f64)> {
        let row = self.list.selected_row().filter(|row| row.is_visible())?;
        let bounds = row.compute_bounds(&self.list)?;
        Some((f64::from(bounds.y()), f64::from(bounds.height())))
    }

    fn reveal_selected(&self) {
        if let Some((top, height)) = self.selected_bounds() {
            // Enter a result taller than the viewport at its first line.
            let adj = self.scroll.vadjustment();
            adj.clamp_page(top, top + height.min(adj.page_size()));
        }
    }

    // Let keyboard users read a long wrapped result without changing the
    // selection. At its edge the usual page navigation takes over.
    fn page_within_result(&self, direction: ListMove) -> bool {
        if !matches!(direction, ListMove::PageUp | ListMove::PageDown)
            || self.reveal_ticks.get() != 0
        {
            return false;
        }
        let Some((top, height)) = self.selected_bounds() else {
            return false;
        };
        let adj = self.scroll.vadjustment();
        let page = adj.page_size();
        if page <= 1.0 || height <= page {
            return false;
        }
        let last = top + height - page;
        let current = adj.value();
        let step = adj.page_increment().clamp(1.0, page);
        let target = match direction {
            ListMove::PageDown if current < last - 0.5 => current + step,
            ListMove::PageUp if current > top + 0.5 => current - step,
            _ => return false,
        };
        adj.set_value(target.clamp(top, last));
        true
    }

    // Filtering and refreshing can leave rows at their previous coordinates
    // until the next layout, even when both result sets have the same size.
    // Follow the latest selection once. Manual scrolling stays independent.
    fn reveal_after_layout(self: &Rc<Self>) {
        // GTK ticks run before allocation. Always wait for a fresh layout
        // between two ticks, including edits made late in the current frame.
        // Another edit restarts the wait without adding a second callback.
        if self.reveal_ticks.replace(2) != 0 {
            return;
        }
        let results = Rc::downgrade(self);
        self.list.add_tick_callback(move |_, _| {
            let Some(results) = results.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if results.reveal_ticks.get() == 2 {
                results.reveal_ticks.set(1);
                return gtk::glib::ControlFlow::Continue;
            }
            results.reveal_ticks.set(0);
            results.reveal_selected();
            gtk::glib::ControlFlow::Break
        });
    }

    fn populate(&self, picker: QuickSelect) {
        // Allocate each row once. Its immutable index identifies the original
        // value even across a query edit between pointer press and release.
        // A wrap must not add hyphens to the displayed path or URL.
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
        let mut rows = Vec::new();
        for (index, item) in picker.results() {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            // The compact footer and each row share the same breakpoint.
            // Binding also covers rows created by F5 while already narrow.
            self.footer
                .bind_property("orientation", &line, "orientation")
                .sync_create()
                .build();
            self.footer
                .bind_property("spacing", &line, "spacing")
                .sync_create()
                .build();
            line.set_margin_start(10);
            line.set_margin_end(10);
            line.set_margin_top(8);
            line.set_margin_bottom(8);
            // Reflow in place so keyboard and touch users can read the
            // entire value, including a diagnostic's line and column.
            let value = gtk::Label::builder()
                .label(&*item.value)
                .attributes(&attrs)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .hexpand(true)
                .build();
            value.add_css_class("monospace");
            let hint = gtk::Label::new(Some(&item.hint(index)));
            hint.set_xalign(0.0);
            hint.add_css_class("dim-label");
            hint.add_css_class("caption");
            line.append(&value);
            line.append(&hint);
            let row = gtk::ListBoxRow::builder()
                .child(&line)
                .focusable(false)
                .build();
            self.list.append(&row);
            rows.push(ResultRow {
                row,
                hint,
                last_slot: Cell::new(index),
            });
        }
        *self.rows.borrow_mut() = rows;
        *self.snapshot.borrow_mut() = picker;
        self.loading.set(false);
    }

    fn filter(self: &Rc<Self>, query: &gtk::Entry) {
        if self.loading.get() {
            return;
        }
        let rows = self.rows.borrow();
        let mut snapshot = self.snapshot.borrow_mut();
        snapshot.filter(&query.text());
        let mut visible = snapshot.results().enumerate().peekable();
        for (id, result) in rows.iter().enumerate() {
            let ResultRow {
                row,
                hint,
                last_slot,
            } = result;
            let show = visible.peek().is_some_and(|(_, (index, _))| *index == id);
            row.set_visible(show);
            if let Some((pos, (_, item))) = show.then(|| visible.next()).flatten() {
                // Hidden rows keep their last label until shown again.
                if last_slot.replace(pos) != pos {
                    hint.set_text(&item.hint(pos));
                }
                if pos == 0 {
                    self.list.select_row(Some(row));
                }
            }
        }
        // GTK can retain its selection when the selected row is hidden.
        if snapshot.len() == 0 {
            self.list.unselect_all();
        }
        let hint = snapshot.filter_hint();
        set_filter_error(query, hint.filter(|_| snapshot.filter_invalid()));
        self.empty.set_text(if let Some(hint) = hint {
            hint
        } else if rows.is_empty() {
            "No copyable values in this terminal snapshot"
        } else {
            "No matches. Try a shorter filter."
        });
        self.status.set_text(&snapshot.status());
        self.copy.set_sensitive(snapshot.len() != 0);
        self.all.set_sensitive(snapshot.len() != 0);
        self.json.set_sensitive(snapshot.len() != 0);
        let (paths, names, locations, dirs, hosts) = snapshot.projection_availability();
        self.paths.set_sensitive(paths);
        self.args.set_sensitive(paths);
        self.names.set_sensitive(names);
        self.locations.set_sensitive(locations);
        self.dirs.set_sensitive(dirs);
        self.hosts.set_sensitive(hosts);
        self.scroll.vadjustment().set_value(0.0);
        self.reveal_after_layout();
    }
}

pub(crate) fn present(
    window: &adw::ApplicationWindow,
    owner: &gtk::Widget,
    source: Source,
    bindings: Rc<RefCell<crate::keybindings::KeybindingMap>>,
) {
    if !owner.is_mapped() || owns_keyboard(window) {
        return;
    }
    let dialog = adw::Dialog::builder()
        .title("Quick Select")
        .width_request(250)
        .height_request(300)
        .content_width(1024)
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
        .placeholder_text("Filter, e.g. dir:src ext:rs")
        // Retain one extra character so an overlong paste is rejected
        // instead of silently applying a potentially broader prefix.
        .max_length((MAX_FILTER_CHARS + 1) as i32)
        .build();
    query.update_property(&[gtk::accessible::Property::Label(
        "Filter Quick Select results",
    )]);
    query.set_icon_from_icon_name(
        gtk::EntryIconPosition::Primary,
        Some("system-search-symbolic"),
    );
    query.set_icon_tooltip_text(
        gtk::EntryIconPosition::Primary,
        Some(
            "Combine filters with spaces\n\
              dir:src ext:rs -dir:generated -“test data”\n\
              parent:src or tree:src -tree:src/build\n\
              has:line -has:column or 有：父目录\n\
              has:path has:name or 有：文件名\n\
              has:location or 有：位置\n\
              has:host -has:port or 有：主机 -有：端口\n\
              unique:host or 去重：路径\n\
              repeated:name or 重复：路径 去重：路径\n\
              rows:1,3-5 or 序号：1、3-5\n\
              path:src/* -路径：src/generated/*\n\
              type:path name:main.* line:7-20 col:3\n\
              scheme:https,ssh -协议：http\n\
              host:*.example.org -主机：dev.*\n\
              port:443,3000-3100 -端口：3001\n\
              source:history 目录：“我的项目”",
        ),
    );
    query.set_icon_from_icon_name(
        gtk::EntryIconPosition::Secondary,
        Some("view-refresh-symbolic"),
    );
    query.set_icon_tooltip_text(
        gtk::EntryIconPosition::Secondary,
        Some("Refresh terminal snapshot (F5)"),
    );
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let empty = gtk::Label::builder()
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .justify(gtk::Justification::Center)
        .margin_start(12)
        .margin_end(12)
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
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    status.add_css_class("dim-label");
    let paths = crate::immediate_button::with_label("Copy paths");
    paths.set_tooltip_text(Some(
        "Copy unique file paths without line numbers, ranges or columns, one per line (Ctrl+Shift+Enter)",
    ));
    let args = crate::immediate_button::with_label("Copy shell arguments");
    args.update_property(&[gtk::accessible::Property::Label("Copy shell arguments")]);
    let args_chord = jterm_core::keybindings::parse("Alt+A").expect("static chord");
    let args_shortcut = bindings.borrow().lookup(&args_chord).is_none();
    args.set_tooltip_text(Some(if args_shortcut {
        "Copy unique file paths as POSIX shell arguments (Alt+A). No command or -- is added."
    } else {
        "Copy unique file paths as POSIX shell arguments. No command or -- is added."
    }));
    let names = crate::immediate_button::with_label("Copy file names");
    names.set_tooltip_text(Some(
        "Copy unique file names without directories or line numbers, one per line (Alt+N)",
    ));
    let locations = crate::immediate_button::with_label("Copy locations");
    locations.set_tooltip_text(Some(
        "Copy unique local file positions, one per line (Alt+L)\npath:line, path:line:column or path:first-last\nUse ./file.rs:7 to distinguish a file from a host and port.",
    ));
    locations.update_property(&[gtk::accessible::Property::Label("Copy locations")]);
    let dirs = crate::immediate_button::with_label("Copy dirs");
    dirs.set_tooltip_text(Some(
        "Copy unique parent directories shown in file paths, one per line (Alt+D or Alt+Enter)",
    ));
    let hosts = crate::immediate_button::with_label("Copy hosts");
    hosts.set_tooltip_text(Some(
        "Copy unique lowercase hostnames and IPs, one per line, without credentials or ports (Ctrl+Alt+Enter)",
    ));
    // The compact layout keeps the two groups in keyboard order.
    let summary = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    summary.set_hexpand(true);
    summary.append(&paths);
    summary.append(&args);
    summary.append(&names);
    summary.append(&dirs);
    summary.append(&hosts);
    let json = crate::immediate_button::with_label("Copy JSON");
    json.set_tooltip_text(Some("Copy filtered values as a JSON array (Shift+Enter)"));
    let all = crate::immediate_button::with_label("Copy matches");
    all.set_tooltip_text(Some("Copy all filtered results, one per line (Ctrl+Enter)"));
    let copy = crate::immediate_button::with_label("Copy");
    copy.add_css_class("suggested-action");
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    actions.set_hexpand(true);
    actions.append(&locations);
    actions.append(&json);
    actions.append(&all);
    actions.append(&copy);
    for (button, shortcut) in [
        (&paths, "Control+Shift+Enter"),
        (&args, if args_shortcut { "Alt+A" } else { "" }),
        (&names, "Alt+N"),
        (&dirs, "Alt+D Alt+Enter"),
        (&hosts, "Control+Alt+Enter"),
        (&locations, "Alt+L"),
        (&json, "Shift+Enter"),
        (&all, "Control+Enter"),
        (&copy, "Enter"),
    ] {
        button.set_hexpand(true);
        button.set_valign(gtk::Align::Center);
        button.update_property(&[gtk::accessible::Property::KeyShortcuts(shortcut)]);
    }
    footer.append(&summary);
    footer.append(&actions);
    let compact = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        1135.0,
        adw::LengthUnit::Sp,
    ));
    compact.add_setter(
        &footer,
        "orientation",
        Some(&gtk::Orientation::Vertical.to_value()),
    );
    compact.add_setter(&footer, "spacing", Some(&3i32.to_value()));
    // Keep both groups within the 250px minimum,
    // including when GTK falls back to the wider DejaVu Sans.
    for margin in ["margin-start", "margin-end"] {
        compact.add_setter(&body, margin, Some(&4i32.to_value()));
    }
    compact.add_setter(&summary, "spacing", Some(&2i32.to_value()));
    compact.add_setter(&actions, "spacing", Some(&2i32.to_value()));
    let args_icon = gtk::Image::from_icon_name("utilities-terminal-symbolic");
    compact.add_setter(&args, "child", Some(&args_icon.to_value()));
    let location_icon = gtk::Image::from_icon_name("mark-location-symbolic");
    compact.add_setter(&locations, "child", Some(&location_icon.to_value()));
    let caption = ["caption"].to_value();
    // Match the adjacent icons' horizontal padding. With regular padding
    // the five controls need 262px on GTK 4.14 with DejaVu Sans.
    let compact_padding = ["image-button"].to_value();
    let shrink = gtk::pango::EllipsizeMode::End.to_value();
    for (button, short, description) in [
        (&paths, "Paths", "Copy file paths"),
        (&names, "Names", "Copy file names"),
        (&dirs, "Dirs", "Copy parent directories"),
        (&hosts, "Hosts", "Copy hostnames and IP addresses"),
        (&json, "JSON", "Copy filtered matches as JSON"),
        (&all, "All", "Copy all filtered matches"),
    ] {
        // Allow unusually wide fonts to shrink the caption as a last resort.
        // The full accessible name and tooltip stay on the button.
        let label = gtk::Label::new(button.label().as_deref());
        compact.add_setter(&label, "css-classes", Some(&caption));
        compact.add_setter(&label, "ellipsize", Some(&shrink));
        button.set_child(Some(&label));
        button.remove_css_class("text-button");
        compact.add_setter(button, "css-classes", Some(&compact_padding));
        button.update_property(&[gtk::accessible::Property::Label(description)]);
        compact.add_setter(&label, "label", Some(&short.to_value()));
    }
    compact.add_setter(&body, "spacing", Some(&5i32.to_value()));
    compact.add_setter(&body, "margin-bottom", Some(&6i32.to_value()));
    let (status_row, keyboard) = shortcuts::status_row(
        &status,
        &query,
        &compact,
        &[
            ("↑ / ↓", "Navigate"),
            ("Page ↑ / ↓", "Move by visible page"),
            ("Ctrl+P / N", "Previous / next row"),
            ("Ctrl+Home / End", "First / last row"),
            ("Ctrl+F", "Edit filter"),
            ("Enter", "Copy selected"),
            ("Alt+1–9", "Copy by number"),
            ("Ctrl+Enter", "Copy matches"),
            ("Shift+Enter", "Copy as JSON"),
            ("Ctrl+Shift+Enter", "Copy paths"),
            (
                if args_shortcut {
                    "Alt+A"
                } else {
                    "Terminal icon"
                },
                "Copy shell arguments",
            ),
            ("Alt+N", "Copy file names"),
            ("Alt+L", "Copy locations"),
            ("Alt+D / Alt+Enter", "Copy directories"),
            ("Ctrl+Alt+Enter", "Copy hosts"),
            ("F5", "Refresh snapshot"),
            ("Ctrl+F1", "Keyboard shortcuts"),
            ("Esc", "Close"),
        ],
    );
    dialog.add_breakpoint(compact);
    body.append(&query);
    body.append(&status_row);
    body.append(&scroll);
    body.append(&footer);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let snapshot = Rc::new(RefCell::new(QuickSelect::new()));
    let results = Rc::new(Results {
        snapshot: snapshot.clone(),
        rows: RefCell::default(),
        generation: Cell::new(0),
        loading: Cell::new(false),
        reveal_ticks: Cell::new(0),
        footer,
        list: list.clone(),
        scroll: scroll.clone(),
        empty,
        status,
        copy: copy.clone(),
        all: all.clone(),
        json: json.clone(),
        paths: paths.clone(),
        args: args.clone(),
        names: names.clone(),
        locations: locations.clone(),
        dirs: dirs.clone(),
        hosts: hosts.clone(),
    });
    scroll.vadjustment().connect_changed({
        let results = Rc::downgrade(&results);
        move |_| {
            if let Some(results) = results.upgrade() {
                results.reveal_after_layout();
            }
        }
    });
    let Source { initial, reload } = source;
    results.load(&query, Some(initial));
    query.connect_changed({
        let results = results.clone();
        move |entry| results.filter(entry)
    });

    // Candidate selection belongs to the IME. In particular, arrows and
    // Escape must reach GtkText before the dialog navigates or dismisses.
    let find_input = crate::find_input::FindInput::default();
    find_input.bind(&query);
    let restore_query = crate::find_input::preserve_query_selection(&query);
    let closing = Rc::new(Cell::new(false));
    let finish = {
        let closing = closing.clone();
        let find_input = find_input.clone();
        let dialog = dialog.downgrade();
        let owner = owner.downgrade();
        Rc::new(move |text: Option<String>| {
            let (Some(dialog), Some(owner), Some(text)) = (dialog.upgrade(), owner.upgrade(), text)
            else {
                return;
            };
            if !closing.get()
                && dialog.is_mapped()
                && owner_is_current(&owner, &dialog)
                && !find_input.resume_preedit()
            {
                owner.clipboard().set_text(&text);
                crate::enter_ownership::claim_pressed();
                close_picker(&dialog, &closing);
            }
        })
    };
    list.connect_row_activated({
        let snapshot = snapshot.clone();
        let finish = finish.clone();
        move |list, row| {
            let index = row.index();
            if index >= 0 && list.row_at_index(index).as_ref() == Some(row) {
                let text = snapshot.borrow().copy_row(index as usize);
                finish(text);
            }
        }
    });
    let selected = {
        let list = list.clone();
        move || {
            if let Some(row) = list.selected_row() {
                row.emit_activate();
            }
        }
    };
    let refresh = {
        let closing = closing.clone();
        let results = results.clone();
        let find_input = find_input.clone();
        let owner = owner.downgrade();
        Rc::new(move |entry: &gtk::Entry| {
            if !closing.get()
                && owner
                    .upgrade()
                    .is_some_and(|owner| owner_is_current(&owner, entry))
                && !find_input.resume_preedit()
            {
                results.load(entry, reload());
                entry.grab_focus_without_selecting();
            }
        })
    };
    query.connect_icon_release({
        let refresh = refresh.clone();
        move |entry, icon| {
            if icon == gtk::EntryIconPosition::Secondary {
                refresh(entry);
            }
        }
    });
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
    // Buttons and shortcuts share one extraction and dismissal path.
    let ctrl = ModifierType::CONTROL_MASK;
    let shift = ModifierType::SHIFT_MASK;
    let copy_paths: fn(&QuickSelect) -> Option<String> = QuickSelect::copy_paths;
    let bulk = [
        (Key::Return, ctrl | shift, paths, copy_paths),
        (Key::a, ModifierType::ALT_MASK, args, QuickSelect::copy_args),
        (
            Key::n,
            ModifierType::ALT_MASK,
            names,
            QuickSelect::copy_file_names,
        ),
        (
            Key::l,
            ModifierType::ALT_MASK,
            locations,
            QuickSelect::copy_locations,
        ),
        (
            Key::Return,
            ModifierType::ALT_MASK,
            dirs,
            QuickSelect::copy_dirs,
        ),
        (
            Key::Return,
            ctrl | ModifierType::ALT_MASK,
            hosts,
            QuickSelect::copy_hosts,
        ),
        (Key::Return, shift, json, QuickSelect::copy_json),
        (Key::Return, ctrl, all, QuickSelect::copy_all),
    ];
    for &(_, _, ref button, extract) in &bulk {
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        button.connect_clicked(move |_| {
            let text = extract(&snapshot.borrow());
            finish(text);
        });
    }
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_dialog = dialog.downgrade();
    let weak_query = query.downgrade();
    let f5_held = Rc::new(Cell::new(false));
    keys.connect_key_released({
        let f5_held = f5_held.clone();
        move |_, key, _, _| {
            if key == Key::F5 {
                f5_held.set(false);
            }
        }
    });
    let key_closing = closing.clone();
    let weak_keyboard = keyboard.downgrade();
    keys.connect_key_pressed(move |controller, key, code, state| {
        if let Some(restore) = &restore_query {
            restore(controller);
        }
        if key_closing.get() {
            return true.into();
        }
        let repeat = key == Key::F5 && f5_held.replace(true);
        if find_input.composing() {
            return false.into();
        }
        let Some(dialog) = weak_dialog.upgrade() else {
            return false.into();
        };
        let mods = state & gtk::accelerator_get_default_mod_mask();
        // Bindings can be reloaded while the dialog is open.
        if mods == ModifierType::ALT_MASK
            && matches!(key, Key::a | Key::A)
            && !bindings
                .try_borrow()
                .is_ok_and(|map| map.lookup(&args_chord).is_none())
        {
            return false.into();
        }

        if let Some(menu) = weak_keyboard.upgrade() {
            if menu.is_active() {
                if key == Key::Escape {
                    menu.popdown();
                    return true.into();
                }
                return false.into();
            }
            if key == Key::F1 && mods == ModifierType::CONTROL_MASK {
                if !find_input.resume_preedit() {
                    menu.popup();
                }
                return true.into();
            }
        }
        if matches!(key, Key::f | Key::F) && mods == ModifierType::CONTROL_MASK {
            if let Some(entry) = weak_query.upgrade() {
                if !find_input.resume_preedit() && entry.grab_focus_without_selecting() {
                    entry.select_region(0, -1);
                }
            }
            return true.into();
        }
        if key == Key::F5 && mods.is_empty() {
            if !repeat {
                if let Some(query) = weak_query.upgrade() {
                    refresh(&query);
                }
            }
        } else if key == Key::Escape {
            close_picker(&dialog, &key_closing);
        } else if matches!(key, Key::Return | Key::KP_Enter)
            || (mods == ModifierType::ALT_MASK
                && matches!(
                    key,
                    Key::l | Key::L | Key::n | Key::N | Key::d | Key::D | Key::a | Key::A
                ))
        {
            if matches!(key, Key::d | Key::D) && mods == ModifierType::ALT_MASK {
                crate::enter_ownership::claim_shortcut(code);
            }
            let key = match key {
                Key::KP_Enter => Key::Return,
                Key::L => Key::l,
                Key::A => Key::a,
                Key::d | Key::D if mods == ModifierType::ALT_MASK => Key::Return,
                Key::N => Key::n,
                key => key,
            };
            let Some((_, _, button, _)) = bulk
                .iter()
                .find(|(trigger, mask, _, _)| *trigger == key && *mask == mods)
            else {
                return false.into();
            };
            if key != Key::Return {
                crate::enter_ownership::claim_shortcut(code);
            }
            button.emit_clicked();
        } else if mods == ModifierType::ALT_MASK {
            let Some(number) = key
                .to_unicode()
                .and_then(|c| c.to_digit(10))
                .filter(|n| *n != 0)
            else {
                return false.into();
            };
            crate::enter_ownership::claim_shortcut(code);
            let text = snapshot.borrow().copy_at(number as usize - 1);
            finish(text);
        } else {
            let navigation = match key {
                Key::Down | Key::KP_Down if mods.is_empty() => ListMove::Down,
                Key::Up | Key::KP_Up if mods.is_empty() => ListMove::Up,
                Key::n | Key::N if mods == ModifierType::CONTROL_MASK => ListMove::Down,
                Key::p | Key::P if mods == ModifierType::CONTROL_MASK => ListMove::Up,
                Key::Page_Down | Key::KP_Page_Down if mods.is_empty() => ListMove::PageDown,
                Key::Page_Up | Key::KP_Page_Up if mods.is_empty() => ListMove::PageUp,
                Key::Home | Key::KP_Home if mods == ModifierType::CONTROL_MASK => ListMove::First,
                Key::End | Key::KP_End if mods == ModifierType::CONTROL_MASK => ListMove::Last,
                _ => return false.into(),
            };
            if results.page_within_result(navigation) {
                return true.into();
            }
            let snapshot = snapshot.borrow();
            let current = list.selected_row().map(|row| row.index() as usize);
            let pos = snapshot
                .results()
                .position(|(id, _)| Some(id) == current)
                .unwrap_or(0);
            let next = navigation.target(
                snapshot.len(),
                pos,
                || {
                    if results.reveal_ticks.get() == 0 {
                        results.scroll.vadjustment().page_size()
                    } else {
                        0.
                    }
                },
                |i| {
                    let (id, _) = snapshot.results().nth(i)?;
                    let r = list.row_at_index(id as i32)?.compute_bounds(&list)?;
                    Some((f64::from(r.y()), f64::from(r.height())))
                },
            );
            if let Some((id, _)) = snapshot.results().nth(next) {
                // At the last result there is no new row to enter. Revealing
                // a tall row again would jump from its last page to its first.
                if Some(id) == current
                    && matches!(navigation, ListMove::Down | ListMove::PageDown)
                    && results.selected_bounds().is_some_and(|(_, height)| {
                        height > results.scroll.vadjustment().page_size()
                    })
                {
                    return true.into();
                }
                if let Some(row) = list.row_at_index(id as i32) {
                    list.select_row(Some(&row));
                    if results.reveal_ticks.get() == 0 {
                        results.reveal_selected();
                    }
                }
            };
        }
        true.into()
    });
    // Adwaita can move initial focus twice, first to the unmapped sheet
    // around the entry and then to the shortcuts button or list. Route typing via
    // GtkText's own IM context in both gaps, until the first map settles.
    let forward = crate::dialogs::forward_opening_key;
    let opening = crate::find_input::OpeningQuery::new(&query);
    let opening_help = Rc::new(keyboard.downgrade());
    let initial_focus = {
        let scroll = scroll.downgrade();
        move |focus: &gtk::Widget, menu: &gtk::MenuButton| {
            focus == menu
                || focus.is_ancestor(menu)
                || scroll.upgrade().is_some_and(|s| focus == &s)
        }
    };
    let release = forward;
    keys.connect_key_pressed({
        let help = opening_help.clone();
        let initial_focus = initial_focus.clone();
        let query = query.downgrade();
        move |controller, key, _, _| {
            if matches!(key, Key::Tab | Key::ISO_Left_Tab | Key::KP_Tab) {
                // Explicit focus traversal cancels the automatic handoff.
                help.set(None);
            }
            if let (Some(menu), Some(entry)) = (help.upgrade(), query.upgrade()) {
                if let Some(focus) = entry.root().and_then(|root| root.focus()) {
                    if !entry.is_mapped() && (focus == entry || entry.is_ancestor(&focus)) {
                        entry.grab_focus_without_selecting();
                    } else if entry.is_mapped()
                        && !menu.is_active()
                        && initial_focus(&focus, &menu)
                        && key.to_unicode().is_some_and(|ch| !ch.is_control())
                        && entry.grab_focus_without_selecting()
                    {
                        // GTK already chose the previous focus for this event.
                        if let Some(editor) = entry.delegate().and_downcast::<gtk::Text>() {
                            return opening
                                .opening_query_key(|| controller.forward(&editor))
                                .into();
                        }
                    }
                }
            }
            opening.opening_query_key(|| forward(controller)).into()
        }
    });
    keys.connect_key_released(move |controller, _, _, _| {
        release(controller);
    });
    dialog.add_controller(keys);
    let on_hide = owner.connect_unmap({
        let closing = closing.clone();
        let dialog = dialog.downgrade();
        move |owner| {
            // A large resize can briefly unmap the terminal while GtkPaned
            // collapses its sidebars. Closing here would tear down the sheet
            // during Adwaita's own layout transition. On idle the same pane
            // may already be back. An actual close, hide or move still wins.
            let dialog = dialog.clone();
            let closing = closing.clone();
            let owner = owner.downgrade();
            gtk::glib::idle_add_local_once(move || {
                let Some(dialog) = dialog.upgrade() else {
                    return;
                };
                // Wayland can still be handing keyboard focus back from the
                // shortcut popover. Copy and refresh require an active window,
                // but this check only decides whether the pane is still here.
                if !owner
                    .upgrade()
                    .is_some_and(|pane| owner_is_attached(&pane, &dialog))
                {
                    close_picker(&dialog, &closing);
                }
            });
        }
    });
    let on_hide = RefCell::new(Some(on_hide));
    let weak = owner.downgrade();
    dialog.connect_closed(move |_| {
        closing.set(true);
        if let (Some(owner), Some(id)) = (weak.upgrade(), on_hide.take()) {
            owner.disconnect(id);
        }
    });
    // The first compact-sheet allocation can hand initial focus to the
    // shortcut button. Repair only that handoff, without stealing focus on
    // later resizes, changing an opening selection, or closing a popover.
    let first_map = Cell::new(Some((opening_help, initial_focus)));
    query.connect_map(move |entry| {
        let Some((help, initial_focus)) = first_map.take() else {
            return;
        };
        let weak = entry.downgrade();
        gtk::glib::idle_add_local_once(move || {
            let Some(menu) = help.upgrade() else {
                return;
            };
            help.set(None);
            let Some(entry) = weak.upgrade() else {
                return;
            };
            if !entry.is_mapped() || menu.is_active() {
                return;
            }
            let focus = entry.root().and_then(|root| root.focus());
            if focus.is_none_or(|w| initial_focus(&w, &menu)) {
                entry.grab_focus_without_selecting();
            }
        });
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

#[cfg(test)]
#[path = "quick_select_dialog_tests.rs"]
mod interaction_tests;
