//! Read-only comparison of two explicit, completed command identities.
//! GTK captures bounded strings; ANSI removal and alignment run off the UI thread.

mod changes;
mod copy_menu;
mod folding;
mod search;

use changes::{displayed_changes, Changes};
use copy_menu::{CopyMenu, EditCopies};
use folding::{FoldedContext, SelectionMap};

use super::{BackendRecordRef, BackendRecords, BlockState, TermView};
use gtk::prelude::*;
use jterm_core::output_compare::{compare, OutputSnapshot};
use relm4::{adw, gtk};
use std::{cell::Cell, collections::HashSet, ops::Range, rc::Rc, time::Duration};

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_METADATA_BYTES: usize = 4096;
const NARROW_TITLE: &str = "Compare";
pub(super) const BACKGROUND_NOTICE: &str =
    "Background output has no command to compare. Choose completed commands instead.";

#[derive(Default)]
struct ChangeViewport {
    // Inclusive first and last highlighted characters, in the current buffer.
    active: Cell<Option<(i32, i32)>>,
    pending: Cell<bool>,
}

impl ChangeViewport {
    fn wrap(self: &Rc<Self>, output: &gtk::TextView, enabled: bool) {
        // Reflow can move a visible change several screens down. Leave
        // readers who have scrolled elsewhere at their own position.
        let follow = self.active.get().is_some_and(|(first, _)| {
            let (y, _) = output.line_yrange(&output.buffer().iter_at_offset(first));
            let rect = output.visible_rect();
            (rect.y()..rect.y() + rect.height()).contains(&y)
        });
        output.set_wrap_mode(if enabled {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        });
        if follow {
            self.scroll(output);
        }
    }

    // GTK initially estimates heights. Wait for its layout idles and follow
    // only the most recent change without disturbing selections or PRIMARY.
    fn scroll(self: &Rc<Self>, output: &gtk::TextView) {
        if self.pending.replace(true) {
            return;
        }
        let viewport = self.clone();
        output.add_tick_callback(move |view, _| {
            let viewport = viewport.clone();
            let output = view.downgrade();
            gtk::glib::idle_add_local_full(gtk::glib::Priority::LOW, move || {
                viewport.pending.set(false);
                if let (Some(view), Some((first, last))) = (
                    output.upgrade().filter(|view| view.is_mapped()),
                    viewport.active.get(),
                ) {
                    if let Some(scroll) = view.vadjustment() {
                        let buffer = view.buffer();
                        let (top, _) = view.line_yrange(&buffer.iter_at_offset(first));
                        let (bottom, height) = view.line_yrange(&buffer.iter_at_offset(last));
                        // Give up leading context before hiding a wrapped edit.
                        let page = scroll.page_size();
                        let space = page - f64::from(bottom + height - top);
                        let context = space.clamp(0.0, page * 0.2).floor();
                        scroll.set_value(f64::from(top) - context);
                    }
                    if let Some(scroll) = view.hadjustment() {
                        scroll.set_value(0.0);
                    }
                }
                gtk::glib::ControlFlow::Break
            });
            gtk::glib::ControlFlow::Break
        });
    }
}

#[derive(Default)]
struct CopyFeedback {
    active: gtk::glib::WeakRef<gtk::Button>,
    timeout: Cell<Option<gtk::glib::SourceId>>,
}

impl CopyFeedback {
    fn clear(&self) {
        if let Some(timeout) = self.timeout.take() {
            timeout.remove();
        }
        if let Some(button) = self.active.upgrade() {
            button.remove_css_class("dialog-copied-feedback");
            self.active.set(None);
        }
    }

    fn copy(self: &Rc<Self>, button: &gtk::Button, text: &str, announcement: &str) {
        self.clear();
        button.clipboard().set_text(text);
        button.announce(announcement, gtk::AccessibleAnnouncementPriority::Medium);
        button.add_css_class("dialog-copied-feedback");
        self.active.set(Some(button));
        let weak = Rc::downgrade(self);
        let timeout = gtk::glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            if let Some(feedback) = weak.upgrade() {
                feedback.timeout.take();
                feedback.clear();
            }
        });
        self.timeout.set(Some(timeout));
    }
}

// Only unchanged context can disappear. Keep one index of the edits and
// shift just the active group when drawing it in the folded buffer.
struct ComparisonPages {
    full: gtk::TextBuffer,
    folded: Option<gtk::TextBuffer>,
    changes: Changes,
    selections: SelectionMap,
    folding: Cell<bool>,
}

impl ComparisonPages {
    fn visible(&self) -> &gtk::TextBuffer {
        self.folded
            .as_ref()
            .filter(|_| self.folding.get())
            .unwrap_or(&self.full)
    }

    fn highlight(
        &self,
        index: usize,
        removed: &gtk::TextTag,
        added: &gtk::TextTag,
        apply: bool,
    ) -> Range<i32> {
        let buffer = self.visible();
        let range = self.changes.excerpt(index);
        let delta = if self.folding.get() {
            self.selections.edit_shift(&range)
        } else {
            0
        };
        let mut highlight = range.start + delta..range.end + delta;
        for run in self.changes.highlights(index) {
            // Leave any trailing missing-newline note out of the scroll target.
            highlight.end = run.range.end + delta;
            let tag = if run.added { added } else { removed };
            let start = buffer.iter_at_offset(run.range.start + delta);
            let end = buffer.iter_at_offset(highlight.end);
            if apply {
                buffer.apply_tag(tag, &start, &end);
            } else {
                buffer.remove_tag(tag, &start, &end);
            }
        }
        highlight
    }
}

struct ChangeNavigation {
    keys: gtk::EventControllerKey,
    title: adw::WindowTitle,
    title_row: adw::Bin,
    previous: gtk::Button,
    next: gtk::Button,
    fold: gtk::ToggleButton,
    wrap: gtk::ToggleButton,
    viewport: Rc<ChangeViewport>,
    copy_change: gtk::Button,
    copy_all: gtk::Button,
    copy_menu: CopyMenu,
    feedback: Rc<CopyFeedback>,
}

impl ChangeNavigation {
    fn new(dialog: &adw::Dialog, toolbar: &adw::ToolbarView) -> Self {
        use adw::prelude::*;
        use gtk::gdk::{Key, ModifierType};

        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new(&dialog.title(), "");
        let inline = adw::Bin::builder().child(&title).build();
        header.set_title_widget(Some(&inline));
        let previous = crate::immediate_button::from_icon_name("go-up-symbolic");
        let next = crate::immediate_button::from_icon_name("go-down-symbolic");
        for (button, hint) in [
            (&previous, "Previous change (Shift+F3)"),
            (&next, "Next change (F3)"),
        ] {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(hint));
            button.update_property(&[gtk::accessible::Property::Label(hint)]);
            header.pack_start(button);
        }
        let fold = crate::immediate_button::toggle();
        fold.set_icon_name("view-conceal-symbolic");
        fold.set_visible(false);
        fold.set_tooltip_text(Some(
            "Fold unchanged lines (Alt+F). Keep three lines at each end. Copied reports omit folded text.",
        ));
        fold.update_property(&[
            gtk::accessible::Property::Label("Fold unchanged lines"),
            gtk::accessible::Property::KeyShortcuts("Alt+F"),
        ]);
        header.pack_end(&fold);
        toolbar.add_top_bar(&header);

        // Four buttons leave too little room for the title and a multi-digit
        // count on small sheets. Move only the heading, keeping one accessible
        // title and leaving the focused controls in place across resizes.
        // Clear the bottom border of the themed header on compact sheets.
        let title_row = adw::Bin::builder()
            .visible(false)
            .margin_top(10)
            .margin_bottom(2)
            .build();
        title_row.connect_visible_notify(move |row| {
            let (from, to) = if row.get_visible() {
                (&inline, row)
            } else {
                (row, &inline)
            };
            if let Some(title) = from.child() {
                from.set_child(gtk::Widget::NONE);
                to.set_child(Some(&title));
            }
        });
        toolbar.add_top_bar(&title_row);

        let wrap = crate::immediate_button::toggle();
        wrap.set_label("Wrap long lines");
        wrap.set_valign(gtk::Align::Start);
        wrap.set_margin_end(8);
        wrap.set_tooltip_text(Some(
            "Wrap long lines (Alt+W). Copies keep the original line breaks.",
        ));
        wrap.update_property(&[
            gtk::accessible::Property::Label("Wrap long lines"),
            gtk::accessible::Property::KeyShortcuts("Alt+W"),
        ]);

        let copy_change = crate::immediate_button::with_label("Copy change");
        copy_change.set_sensitive(false);
        copy_change.set_tooltip_text(Some(
            "Copy the highlighted edits and any limit notices, without command or folder details (Alt+C)",
        ));
        copy_change.update_property(&[
            gtk::accessible::Property::Label("Copy change"),
            gtk::accessible::Property::KeyShortcuts("Alt+C"),
        ]);
        let copy_all = crate::immediate_button::with_label("Copy all changes");
        copy_all.set_sensitive(false);
        copy_all.set_tooltip_text(Some(
            "Copy displayed edits and limit notices only. Omit unchanged lines and report headings (Alt+A).",
        ));
        copy_all.update_property(&[
            gtk::accessible::Property::Label("Copy all changes"),
            gtk::accessible::Property::KeyShortcuts("Alt+A"),
        ]);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed({
            let previous = previous.clone();
            let next = next.clone();
            let fold = fold.clone();
            let wrap = wrap.clone();
            let copy_change = copy_change.clone();
            let copy_all = copy_all.clone();
            move |_, key, _, state| {
                let mods = state & gtk::accelerator_get_default_mod_mask();
                // A GTK mnemonic can delay clicked until after the next F3.
                // Copy the active change during this key event instead.
                let button = match key {
                    Key::F3 if mods.is_empty() => &next,
                    Key::F3 if mods == ModifierType::SHIFT_MASK => &previous,
                    Key::f | Key::F if mods == ModifierType::ALT_MASK && fold.is_visible() => {
                        fold.upcast_ref()
                    }
                    Key::w | Key::W if mods == ModifierType::ALT_MASK => wrap.upcast_ref(),
                    Key::c | Key::C if mods == ModifierType::ALT_MASK => &copy_change,
                    Key::a | Key::A if mods == ModifierType::ALT_MASK => &copy_all,
                    _ => return false.into(),
                };
                if button.is_sensitive() {
                    button.emit_clicked();
                }
                true.into()
            }
        });
        let copy_menu = CopyMenu::new(&keys);
        dialog.add_controller(keys.clone());
        Self {
            keys,
            title,
            title_row,
            previous,
            next,
            fold,
            wrap,
            viewport: Rc::default(),
            copy_change,
            copy_all,
            copy_menu,
            feedback: Rc::default(),
        }
    }

    fn bind(
        &self,
        output: &gtk::TextView,
        changes: Changes,
        folded: Option<FoldedContext>,
        notice: String,
        copies: Option<EditCopies>,
    ) {
        let Some(copies) = copies else {
            self.title.set_subtitle("None shown");
            return;
        };
        let set_copy_index =
            self.copy_menu
                .bind(&self.copy_change, &self.copy_all, &self.feedback, copies);
        let title = self.title.clone();
        let output = output.clone();
        let buffer = output.buffer();
        // Only the active change carries backgrounds. Its +/- markers
        // remain visible in high contrast themes and plain-text copies.
        let tag = |name: &str, color| {
            let tag = gtk::TextTag::builder()
                .name(name)
                .paragraph_background_rgba(&color)
                .build();
            buffer.tag_table().add(&tag);
            tag
        };
        let removed = tag("removed", gtk::gdk::RGBA::new(0.91, 0.26, 0.27, 0.23));
        let added = tag("added", gtk::gdk::RGBA::new(0.15, 0.68, 0.37, 0.25));
        title.set_tooltip_text(Some("First change (Alt+Home) · Last change (Alt+End)"));
        let total = changes.len() as i32;
        let current = Rc::new(Cell::new(0));
        let update_count = {
            let current = current.clone();
            move |title: &adw::WindowTitle| {
                let number = current.get() + 1;
                if title.title() == NARROW_TITLE {
                    title.set_subtitle(&format!("{number}/{total}"));
                } else {
                    title.set_subtitle(&format!("Change {number} of {total}"));
                }
            }
        };
        title.connect_title_notify(update_count.clone());
        // Defer importing a second, potentially large report into GTK
        // until the user first switches views. Reuse the buffer thereafter.
        let fold_buffer = folded
            .as_ref()
            .map(|_| gtk::TextBuffer::new(Some(&buffer.tag_table())));
        self.fold.set_visible(fold_buffer.is_some());
        let (selections, pending_fold) = folded
            .map(|context| (context.selections, Some(context.text)))
            .unwrap_or_default();
        let pages = Rc::new(ComparisonPages {
            full: buffer,
            changes,
            folded: fold_buffer.clone(),
            selections,
            folding: Cell::new(false),
        });
        // F3 and folding can both arrive before the next scroll tick.
        self.copy_change.connect_clicked({
            let pages = pages.clone();
            let current = current.clone();
            let feedback = self.feedback.clone();
            move |button| {
                if !button.is_sensitive() || !button.is_mapped() {
                    return;
                }
                let buffer = &pages.full;
                let range = pages.changes.excerpt(current.get() as usize);
                let text = buffer.text(
                    &buffer.iter_at_offset(range.start),
                    &buffer.iter_at_offset(range.end),
                    false,
                );
                feedback.copy(button, &format!("{notice}{text}"), "Change copied");
            }
        });
        self.copy_change.set_sensitive(true);
        let viewport = self.viewport.clone();
        let feedback = self.feedback.clone();
        let active = current.clone();
        let reveal = Rc::new(move |index: i32, fold: Option<bool>| {
            let old = active.replace(index);
            set_copy_index(index as usize);
            if old != index || fold.is_some() {
                feedback.clear();
            }
            pages.highlight(old as usize, &removed, &added, false);
            if let Some(fold) = fold {
                pages.folding.set(fold);
                pages.selections.switch(&output, pages.visible(), fold);
            }
            let highlight = pages.highlight(index as usize, &removed, &added, true);
            viewport
                .active
                .set(Some((highlight.start, highlight.end - 1)));
            viewport.scroll(&output);
            update_count(&title);
            output.announce(
                &format!("Change {} of {total}", index + 1),
                gtk::AccessibleAnnouncementPriority::Medium,
            );
        });
        reveal(0, None);
        for (button, step) in [(&self.previous, -1), (&self.next, 1)] {
            let reveal = reveal.clone();
            let current = current.clone();
            button.connect_clicked(move |_| reveal((current.get() + step).rem_euclid(total), None));
            button.set_sensitive(true);
        }
        self.keys.connect_key_pressed({
            use gtk::gdk::{Key, ModifierType};
            let reveal = reveal.clone();
            move |_, key, _, state| {
                if state & gtk::accelerator_get_default_mod_mask() != ModifierType::ALT_MASK {
                    return false.into();
                }
                match key {
                    Key::Home | Key::KP_Home => reveal(0, None),
                    Key::End | Key::KP_End => reveal(total - 1, None),
                    _ => return false.into(),
                }
                true.into()
            }
        });
        if let Some(page) = fold_buffer {
            let pending_fold = Cell::new(pending_fold);
            self.fold.connect_toggled(move |button| {
                if let Some(text) = pending_fold.take() {
                    page.set_text(&text);
                }
                reveal(current.get(), Some(button.is_active()));
            });
        }
    }
}

#[derive(Debug)]
struct CapturedRecord {
    heading: String,
    duration_ms: Option<u64>,
    output: String,
    ansi: bool,
    truncated: bool,
}

fn bounded_prefix(text: &str, limit: usize) -> (&str, bool) {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], end < text.len())
}

fn metadata(text: &str) -> String {
    crate::review_input::safe_inline_display(text, MAX_METADATA_BYTES)
}

fn start_label(start: Option<u64>) -> String {
    start
        .and_then(|ms| i64::try_from(ms / 1000).ok())
        .and_then(|seconds| gtk::glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|time| time.format("%Y-%m-%d %H:%M:%S %Z").ok())
        .map(|text| text.to_string())
        .unwrap_or_else(|| "Unavailable".into())
}

// Keep the millisecond precision of the export. Rounding each run to the
// card badge's precision could make a real difference look inconsistent.
fn duration_label(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{}.{:03}s", ms / 1_000, ms % 1_000)
    }
}

fn comparison_context(before: &CapturedRecord, after: &CapturedRecord) -> String {
    // Keep the comparison above potentially long command and folder names
    // in the scrollable metadata, separate from the copyable edit excerpts.
    let timing = match (before.duration_ms, after.duration_ms) {
        (Some(old), Some(new)) => {
            let change = match new.cmp(&old) {
                std::cmp::Ordering::Less => format!("{} shorter", duration_label(old - new)),
                std::cmp::Ordering::Greater => format!("{} longer", duration_label(new - old)),
                std::cmp::Ordering::Equal => "unchanged".to_string(),
            };
            format!(
                "Duration: {} → {} ({change})\n\n",
                duration_label(old),
                duration_label(new)
            )
        }
        (Some(ms), None) => format!("Before duration: {}\n\n", duration_label(ms)),
        (None, Some(ms)) => format!("After duration: {}\n\n", duration_label(ms)),
        (None, None) => String::new(),
    };
    format!("{timing}{}\n\n{}", before.heading, after.heading)
}

fn capture_record(
    record: BackendRecordRef<'_>,
    role: &str,
) -> Result<CapturedRecord, &'static str> {
    let (id, command, cwd, exit, timing, source, output, ansi, capture_limited) = match record {
        BackendRecordRef::Block(record) => {
            if record.is_background() {
                return Err(BACKGROUND_NOTICE);
            }
            (
                record.id,
                record.cmd.as_str(),
                record.cwd.as_deref(),
                record.exit_code,
                record
                    .timing_is_authoritative()
                    .then_some((record.start_time_ms, record.duration_ms)),
                if record.command_truncated {
                    "Command text shortened"
                } else if record.command_exact {
                    "Exact shell-reported command"
                } else {
                    "Captured command; exact text unverified"
                },
                record.output.as_str(),
                true,
                record.output_head_dropped,
            )
        }
        BackendRecordRef::Metadata { record, snapshot } => {
            if record.is_background {
                return Err(BACKGROUND_NOTICE);
            }
            let snapshot = snapshot.ok_or("One of these commands has no retained output snapshot. Its output cannot be compared.")?;
            (
                record.id,
                record.cmd.as_str(),
                record.cwd.as_deref(),
                record.exit_code,
                record
                    .timing_is_authoritative()
                    .then_some((record.start_time_ms, record.duration_ms)),
                match record.command_source {
                    super::CommandTextSource::ShellReported => "Shell-reported command",
                    super::CommandTextSource::ScreenAfterTruncation => "Command text shortened",
                    _ => "Screen-captured command; exact text unverified",
                },
                snapshot.plain.as_str(),
                false,
                snapshot.truncated,
            )
        }
    };
    let (start, duration_ms) = timing.unwrap_or_default();
    let (output, source_limited) = bounded_prefix(output, MAX_SOURCE_BYTES);
    let exit = exit.map_or_else(|| "Unavailable".to_string(), |code| code.to_string());
    let command_note = if command.len() > MAX_METADATA_BYTES {
        " (display shortened)"
    } else {
        ""
    };
    let cwd = cwd.unwrap_or("Unavailable");
    let cwd_note = if cwd.len() > MAX_METADATA_BYTES {
        " (display shortened)"
    } else {
        ""
    };
    Ok(CapturedRecord {
        heading: format!(
            "{role} · Block #{id}\nStarted: {}\nCommand{command_note}: {}\nFolder{cwd_note}: {}\nExit: {exit} · {source}",
            start_label(start), metadata(command), metadata(cwd),
        ),
        duration_ms,
        output: output.to_string(),
        ansi,
        truncated: capture_limited || source_limited,
    })
}

fn capture_pair<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    ids: &HashSet<u64>,
) -> Result<[CapturedRecord; 2], &'static str> {
    if ids.len() != 2 {
        return Err("Select exactly two completed commands to compare their output.");
    }
    let mut selected = records
        .into_iter()
        .filter(|record| ids.contains(&record.id()));
    let missing = "A selected command is no longer retained. Select both commands again.";
    let before = selected.next().ok_or(missing)?;
    let after = selected.next().ok_or(missing)?;
    if before.id() == after.id() || selected.next().is_some() {
        return Err("The selected command identities are not unique. Select both commands again.");
    }
    Ok([
        capture_record(before, "Before")?,
        capture_record(after, "After")?,
    ])
}

// Scan backwards from the chosen run, not from the newest one. IDs may
// be out of order after a restore. Compare raw values before any display
// shortening, and never use a missing snapshot to skip to an older match.
fn matching_run_ids<'a>(
    records: impl DoubleEndedIterator<Item = BackendRecordRef<'a>>,
    id: u64,
) -> Result<[u64; 2], &'static str> {
    let truncated = |record| match record {
        BackendRecordRef::Block(block) => block.command_truncated,
        BackendRecordRef::Metadata { record, .. } => {
            record.command_source == super::CommandTextSource::ScreenAfterTruncation
        }
    };
    let mut earlier = records.rev();
    let current = earlier
        .find(|record| record.id() == id)
        .ok_or("That command is no longer retained. Choose it again.")?;
    if current.is_background() {
        return Err(BACKGROUND_NOTICE);
    }
    let command = current.command();
    if command.trim().is_empty()
        || matches!(
            command,
            super::UNAVAILABLE_COMMAND_PLACEHOLDER | super::TRUNCATED_COMMAND_PLACEHOLDER
        )
        || truncated(current)
    {
        return Err(
            "Complete recorded command text is required to identify an earlier matching run.",
        );
    }
    let cwd = current.cwd().filter(|cwd| !cwd.is_empty())
        .ok_or("The command's folder is unavailable, so an earlier run cannot be matched to the same folder.")?;
    let previous = earlier
        .find(|record| {
            record.cwd() == Some(cwd) && record.command() == command && !truncated(*record)
        })
        .ok_or("No earlier retained run has the same command text and folder.")?;
    if previous.id() == id {
        return Err("The selected command identity is not unique. Choose another command.");
    }
    Ok([previous.id(), id])
}

fn previous_run_ids(
    records: &std::collections::VecDeque<super::CompletedCommandRecord>,
    id: u64,
) -> Result<[u64; 2], &'static str> {
    // The Unified toolbar checks availability without consulting the output cache.
    matching_run_ids(
        records.iter().map(|record| BackendRecordRef::Metadata {
            record,
            snapshot: None,
        }),
        id,
    )
}

pub(super) fn card_comparison_ids(
    records: &std::collections::VecDeque<super::BlockData>,
    selected: &HashSet<u64>,
) -> Result<HashSet<u64>, &'static str> {
    match selected.len() {
        1 => matching_run_ids(
            records.iter().map(BackendRecordRef::Block),
            *selected.iter().next().unwrap(),
        ).map(HashSet::from),
        2 => Ok(selected.clone()),
        _ => Err("Select one completed command to compare with its previous run, or select two to compare their output."),
    }
}

pub(super) fn has_comparable_previous_run(
    records: &std::collections::VecDeque<super::CompletedCommandRecord>,
    id: u64,
) -> bool {
    previous_run_ids(records, id).is_ok()
}

// Scanning Unified history needs only command IDs. Resolve output snapshots
// for the chosen runs, even when their metadata is far apart in the deque.
fn capture_records(
    records: &BackendRecords<'_>,
    ids: &HashSet<u64>,
) -> Result<[CapturedRecord; 2], &'static str> {
    match records {
        BackendRecords::Blocks(_) => capture_pair(records.iter(), ids),
        BackendRecords::Metadata(store) => capture_pair(
            store
                .records
                .iter()
                .filter(|record| ids.contains(&record.id))
                .map(|record| BackendRecordRef::Metadata {
                    record,
                    snapshot: store.snapshot(record.id),
                }),
            ids,
        ),
    }
}

/// The caller supplies exact IDs, never a row index or newest-record fallback.
pub(super) fn show_records(
    parent: &gtk::Widget,
    records: BackendRecords<'_>,
    ids: &HashSet<u64>,
) -> Result<(), &'static str> {
    use adw::prelude::*;
    let permit = super::export_policy::PreviewPermit::try_acquire()
        .ok_or("Another output comparison or export preview is still preparing. Try again when it finishes.")?;
    let [before, after] = capture_records(&records, ids)?;
    // Mapping a sheet changes focus synchronously. No terminal storage may
    // stay borrowed across callbacks triggered by a nested comparison.
    drop(records);
    let dialog = adw::Dialog::builder()
        .title("Compare command output")
        .width_request(260)
        .height_request(290)
        .content_width(900)
        .content_height(640)
        .build();
    dialog.add_css_class("workspace-dialog");
    let toolbar = adw::ToolbarView::new();
    let navigation = ChangeNavigation::new(&dialog, &toolbar);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(12);
    body.set_margin_bottom(12);
    let copy = crate::immediate_button::with_label("Copy displayed comparison");
    copy.set_sensitive(false);
    copy.set_tooltip_text(Some(
        "Copy the displayed report with both commands and folders",
    ));
    let context = gtk::Label::new(Some(&comparison_context(&before, &after)));
    context.set_wrap(true);
    context.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    context.set_xalign(0.0);
    context.set_selectable(true);
    let status = gtk::Label::new(Some("Comparing retained text…"));
    status.set_wrap(true);
    status.set_xalign(0.0);
    status.set_accessible_role(gtk::AccessibleRole::Status);
    // Put limit notices first. On short sheets a wrapping summary must
    // scroll with the metadata before it can push the actions out of view.
    let details = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let summary = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    status.set_hexpand(true);
    summary.append(&status);
    summary.append(&navigation.wrap);
    details.append(&summary);
    details.append(&context);
    let context_scroll = gtk::ScrolledWindow::builder()
        // An overlay scrollbar can otherwise intercept clicks on Wrap.
        .overlay_scrolling(false)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(190)
        .propagate_natural_height(true)
        .child(&details)
        .build();
    body.append(&context_scroll);
    let output = gtk::TextView::new();
    output.set_editable(false);
    output.set_cursor_visible(false);
    output.set_monospace(true);
    navigation.wrap.connect_toggled({
        let viewport = navigation.viewport.clone();
        let output = output.clone();
        move |button| viewport.wrap(&output, button.is_active())
    });
    output.set_left_margin(8);
    output.set_right_margin(8);
    body.append(
        &gtk::ScrolledWindow::builder()
            // Let command metadata scroll first. A replacement can occupy
            // four lines including both missing-final-newline notices.
            .min_content_height(96)
            .vexpand(true)
            .child(&output)
            .build(),
    );
    let edits = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    group.add_css_class("linked");
    navigation.copy_all.set_hexpand(true);
    group.append(&navigation.copy_all);
    group.append(&navigation.copy_menu.button);
    navigation.copy_change.set_hexpand(true);
    edits.append(&navigation.copy_change);
    edits.append(&group);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    actions.append(&edits);
    copy.set_hexpand(true);
    actions.append(&copy);
    // Adwaita applies only the last matching breakpoint. Keep the two
    // edit-only actions paired, with the metadata-bearing report below.
    for (width, title, change_label, all_label) in [
        (570.0, "Compare output", "Copy change", "Copy all changes"),
        (400.0, "Compare output", "Copy change", "Copy all changes"),
        (340.0, "Compare output", "Copy change", "Copy edits"),
        (300.0, NARROW_TITLE, "Copy one", "Copy all"),
    ] {
        let compact = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            width,
            adw::LengthUnit::Sp,
        ));
        compact.add_setter(&navigation.title, "title", Some(&title.to_value()));
        if width <= 400.0 {
            compact.add_setter(&navigation.title_row, "visible", Some(&true.to_value()));
        }
        compact.add_setter(&copy, "label", Some(&"Copy report".to_value()));
        compact.add_setter(&navigation.wrap, "label", Some(&"Wrap".to_value()));
        compact.add_setter(
            &navigation.copy_change,
            "label",
            Some(&change_label.to_value()),
        );
        compact.add_setter(&navigation.copy_all, "label", Some(&all_label.to_value()));
        compact.add_setter(
            &actions,
            "orientation",
            Some(&gtk::Orientation::Vertical.to_value()),
        );
        for property in ["spacing", "margin-top", "margin-bottom"] {
            compact.add_setter(&body, property, Some(&4i32.to_value()));
        }
        dialog.add_breakpoint(compact);
    }
    body.append(&actions);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));
    // GtkLabel would otherwise select the command metadata on focus, taking
    // ownership of PRIMARY and scrolling the beginning of the report away.
    dialog.set_focus(Some(&output));
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let closed = cancelled.clone();
    let retired = cancelled.clone();
    dialog.connect_closed({
        let copy = copy.clone();
        let change = navigation.copy_change.clone();
        let all = navigation.copy_all.clone();
        let menu = navigation.copy_menu.button.clone();
        let fold = navigation.fold.clone();
        let wrap = navigation.wrap.clone();
        let feedback = navigation.feedback.clone();
        move |_| {
            closed.store(true, std::sync::atomic::Ordering::Release);
            feedback.clear();
            copy.set_sensitive(false);
            change.set_sensitive(false);
            all.set_sensitive(false);
            menu.set_sensitive(false);
            fold.set_sensitive(false);
            wrap.set_sensitive(false);
        }
    });
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("output-compare".into())
        .spawn(move || {
            let _permit = permit;
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            let before_text = if before.ansi {
                super::strip_ansi(&before.output)
            } else {
                before.output
            };
            let after_text = if after.ansi {
                super::strip_ansi(&after.output)
            } else {
                after.output
            };
            let result = compare(
                OutputSnapshot {
                    text: &before_text,
                    truncated: before.truncated,
                },
                OutputSnapshot {
                    text: &after_text,
                    truncated: after.truncated,
                },
            );
            if !cancelled.load(std::sync::atomic::Ordering::Acquire) {
                let changes = displayed_changes(&result.text);
                let edits = EditCopies::prepare(&result, &changes);
                let folded = if changes.is_empty() {
                    None
                } else {
                    folding::fold_context(&result.text)
                };
                let _ = tx.send((result, changes, folded, edits));
            }
        })
        .map_err(|_| "The output comparison worker could not start. Try again.")?;
    let copy_output = output.downgrade();
    let copy_context = context.downgrade();
    let copy_status = status.downgrade();
    let feedback = navigation.feedback.clone();
    copy.connect_clicked(move |button| {
        if !button.is_sensitive() || !button.is_mapped() {
            return;
        }
        if let (Some(output), Some(context), Some(status)) = (
            copy_output.upgrade(),
            copy_context.upgrade(),
            copy_status.upgrade(),
        ) {
            let buffer = output.buffer();
            let report = format!(
                "{}\n\n{}\n\n{}",
                context.text(),
                status.text(),
                buffer.text(&buffer.start_iter(), &buffer.end_iter(), false),
            );
            feedback.copy(button, &report, "Comparison copied");
        }
    });
    let weak_dialog = dialog.downgrade();
    gtk::glib::timeout_add_local(Duration::from_millis(40), move || {
        let Some(dialog) = weak_dialog.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        if !dialog.is_visible() || retired.load(std::sync::atomic::Ordering::Acquire) {
            return gtk::glib::ControlFlow::Break;
        }
        match rx.try_recv() {
            Ok((result, changes, folded, edits)) => {
                let summary = result.summary();
                status.set_text(&format!(
                    "{summary} · Retained text only; images and terminal layout are not compared."
                ));
                let notice = if result.is_complete() {
                    String::new()
                } else {
                    format!("[Full comparison · {summary}]\n")
                };
                output.buffer().set_text(&result.text);
                navigation.bind(&output, changes, folded, notice, edits);
                copy.set_sensitive(true);
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(_) => {
                status.set_text("The comparison worker stopped. Close this view and try again.");
                gtk::glib::ControlFlow::Break
            }
        }
    });
    dialog.present(Some(parent));
    Ok(())
}

impl TermView {
    pub(crate) fn compare_command_output(&self) -> Result<(), &'static str> {
        if self.unified_navigation.is_some() {
            return self.compare_previous_unified_run();
        }
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let records = self.render_backend.records();
        let cards = records
            .block_data()
            .ok_or("This terminal has no command cards to compare.")?;
        let ids = card_comparison_ids(cards, &self.selected_block_ids.borrow())?;
        show_records(self.root.upcast_ref(), records, &ids)
    }

    /// Match raw command and folder identity, then choose the nearest earlier
    /// retained run. The result always labels both selected stable identities.
    pub(super) fn compare_previous_unified_run(&self) -> Result<(), &'static str> {
        if self.unified_navigation.is_none() {
            return Err("Choose one or two completed cards and open Review to compare output.");
        }
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let id = self
            .navigated_record_id
            .get()
            .ok_or("Choose a completed command with Previous, Next or Browse first.")?;
        self.compare_search_result(id, None)
    }
}

#[cfg(test)]
mod tests {
    use super::changes::all_changes;
    use super::*;
    use jterm_core::output_compare::MAX_RENDER_BYTES;

    fn fold_context(report: &str) -> Option<String> {
        folding::fold_context(report).map(|context| context.text)
    }

    pub(super) fn record(id: u64, command: &str, output: &str) -> super::super::BlockData {
        serde_json::from_value(serde_json::json!({
            "id": id, "prompt": "$ ", "cmd": command, "output": output,
            "exit_code": 0, "estimated_height": 20, "line_count": 1,
            "cwd": "/workspace/project", "command_exact": true,
        }))
        .unwrap()
    }

    fn timed_record(id: u64, output: &str, ms: u64) -> super::super::BlockData {
        let mut data = record(id, "build", output);
        data.completion_provenance = super::super::CompletionProvenanceWire::ShellReported;
        data.start_mark_seen = true;
        data.duration_ms = Some(ms);
        data
    }

    #[test]
    fn comparison_uses_exact_durations_without_trusting_inferred_timing() {
        let mut old = timed_record(30, "", 1_249);
        let mut new = timed_record(2, "", 1_250);
        let context = |old: &super::super::BlockData, new: &super::super::BlockData| {
            let [before, after] = capture_pair(
                [old, new].into_iter().map(BackendRecordRef::Block),
                &HashSet::from([2, 30]),
            )
            .unwrap();
            comparison_context(&before, &after)
        };
        assert!(context(&old, &new).starts_with("Duration: 1.249s → 1.250s (1ms longer)"));
        new.duration_ms = old.duration_ms;
        assert!(context(&old, &new).starts_with("Duration: 1.249s → 1.249s (unchanged)"));
        old.duration_ms = Some(u64::MAX);
        new.duration_ms = Some(0);
        assert!(context(&old, &new).starts_with(
            "Duration: 18446744073709551.615s → 0ms (18446744073709551.615s shorter)"
        ));
        old.start_mark_seen = false;
        assert!(context(&old, &new).starts_with("After duration: 0ms\n\nBefore · Block #30"));
        old.completion_provenance = super::super::CompletionProvenanceWire::JournalRecovered;
        old.duration_ms = Some(25);
        new.completion_provenance = super::super::CompletionProvenanceWire::BoundaryInferred;
        assert!(context(&old, &new).starts_with("Before duration: 25ms\n\nBefore · Block #30"));
        old.duration_ms = None;
        assert!(context(&old, &new).starts_with("Before · Block #30"));
    }

    fn snapshot(text: &str) -> OutputSnapshot<'_> {
        OutputSnapshot {
            text,
            truncated: false,
        }
    }

    #[test]
    fn changes_cover_rendered_edits_only_and_group_final_newline_annotations() {
        let before = "+++ unchanged\n--old\n\n中间 🦀\n--- unchanged\nold";
        let after = "+++ unchanged\n++new\n中间 🦀\n--- unchanged\nnew";
        let mut partial = snapshot(before);
        partial.truncated = true;
        let report = compare(partial, snapshot(after));
        let chars: Vec<_> = report.text.chars().collect();
        let changes = displayed_changes(&report.text);
        let stops: Vec<Vec<String>> = (0..changes.len())
            .map(|index| {
                changes
                    .highlights(index)
                    .iter()
                    .map(|run| {
                        let span = &run.range;
                        assert_eq!(run.added, chars[span.start as usize] == '+');
                        chars[span.start as usize..span.end as usize]
                            .iter()
                            .collect()
                    })
                    .collect()
            })
            .collect();
        assert_eq!(
            stops,
            [vec!["---old\n-\n", "+++new\n"], vec!["-old\n", "+new\n"]]
        );
        for (old, new) in [("", "\n"), ("\n", ""), ("line", "line\n")] {
            assert_eq!(
                displayed_changes(&compare(snapshot(old), snapshot(new)).text).len(),
                1
            );
        }
        assert!(displayed_changes(&compare(partial, partial).text).is_empty());
    }

    #[test]
    fn change_excerpts_preserve_escaped_text_and_all_attached_newline_markers() {
        let marker = "\\ No newline at end of compared text\n";
        for (old, new, expected) in [
            ("", "终", format!("+终\n{marker}")),
            ("🦀", "", format!("-🦀\n{marker}")),
            ("a", "a\n", format!("-a\n{marker}+a\n")),
            ("a\n", "a", format!("-a\n+a\n{marker}")),
            ("旧", "新", format!("-旧\n{marker}+新\n{marker}")),
            ("a\r\n", "b\n", "-a\\r\n+b\n".into()),
        ] {
            let before = format!("unchanged 🦀\n{old}");
            let after = format!("unchanged 🦀\n{new}");
            let report = compare(snapshot(&before), snapshot(&after));
            let changes = displayed_changes(&report.text);
            assert_eq!(changes.len(), 1);
            let span = changes.excerpt(0);
            let excerpt: String = report
                .text
                .chars()
                .skip(span.start as usize)
                .take(span.len())
                .collect();
            assert_eq!(excerpt, expected);
        }
    }

    #[test]
    fn clipped_comparisons_never_navigate_to_unrendered_changes() {
        let huge = "\u{1b}".repeat(MAX_SOURCE_BYTES / 2);
        let before = format!("{huge}\nold\n");
        let after = format!("{huge}\nnew\n");
        let report = compare(snapshot(&before), snapshot(&after));
        assert!(report.rendering_limited && report.added_lines > 0);
        assert!(displayed_changes(&report.text).is_empty());
        assert!(all_changes(&report, &displayed_changes(&report.text)).is_none());
        let report = compare(snapshot(""), snapshot(&after));
        assert!(report.rendering_limited);
        let changes = displayed_changes(&report.text);
        assert_eq!(changes.len(), 1);
        let last = changes.highlights(0).last().unwrap();
        assert_eq!(report.text.chars().nth(last.range.end as usize), Some('['));
        let copied = all_changes(&report, &changes).unwrap();
        assert!(copied.lines().next().unwrap().contains("display clipped"));
        assert!(!copied.contains("new\n"));
    }

    #[test]
    fn all_edits_preserve_blank_lines_and_annotations_but_skip_context_and_headers() {
        let report = compare(
            snapshot("不变 🦀\n--old\n\nsecret context\nbefore\t"),
            snapshot("不变 🦀\n++new\nsecret context\n后"),
        );
        let marker = "\\ No newline at end of compared text\n";
        assert_eq!(
            all_changes(&report, &displayed_changes(&report.text)).unwrap(),
            format!("---old\n-\n+++new\n\n-before\\t\n{marker}+后\n{marker}")
        );
        let identical = compare(snapshot("a"), snapshot("a"));
        assert!(all_changes(&identical, &displayed_changes(&identical.text)).is_none());
        let insertion = compare(snapshot("same"), snapshot("new\nsame"));
        assert_eq!(
            all_changes(&insertion, &displayed_changes(&insertion.text)).as_deref(),
            Some("+new\n")
        );
    }

    #[test]
    fn all_edits_disclose_partial_input_and_coarse_alignment_once() {
        let old = "old\n".repeat(1024);
        let new = "new\n".repeat(1024);
        let mut before = snapshot(&old);
        before.truncated = true;
        let mut report = compare(before, snapshot(&new));
        // Repeated rows now fit the core's exact alignment budget. Also
        // exercise the disclosure path with an explicitly limited report.
        assert!(!report.alignment_limited);
        for coarse in [false, true] {
            report.alignment_limited = coarse;
            let copied = all_changes(&report, &displayed_changes(&report.text)).unwrap();
            let (notice, body) = copied.split_once('\n').unwrap();
            assert!(
                notice.contains("partial captured output")
                    && notice.contains("coarse alignment") == coarse
            );
            assert_eq!(
                body,
                format!("{}{}", "-old\n".repeat(1024), "+new\n".repeat(1024))
            );
        }
    }

    #[test]
    fn many_alternating_edits_use_the_same_utf8_ranges_in_both_views() {
        let context = " 不变 🦀\n".repeat(8);
        let edits = "-旧\n+新\n-甲\n+乙\n";
        let mut report = compare(snapshot("a\n"), snapshot("b\n"));
        report.text = format!(
            "--- a\n+++ b\n@@ -1 +1 @@\n{}",
            format!("{context}{edits}").repeat(2048)
        );
        let expected = vec![edits; 2048].join("\n");
        let folded = fold_context(&report.text).unwrap();
        for text in [report.text.clone(), folded] {
            report.text = text;
            let changes = displayed_changes(&report.text);
            assert_eq!(changes.len(), 2048);
            assert_eq!(all_changes(&report, &changes).unwrap(), expected);
            let chars: Vec<_> = report.text.chars().collect();
            for index in 0..changes.len() {
                let span = changes.excerpt(index);
                assert!(chars[span.start as usize..span.end as usize]
                    .iter()
                    .copied()
                    .eq(edits.chars()));
                let runs = changes.highlights(index);
                assert_eq!(runs.len(), 4);
                for (i, run) in runs.iter().enumerate() {
                    assert_eq!(run.added, i % 2 == 1);
                    assert_eq!(run.range.len(), 3);
                }
            }
        }
    }

    #[test]
    fn folded_context_keeps_change_boundaries_and_both_edges_of_each_run() {
        let short = "x\n".repeat(7);
        let report = compare(snapshot(&short), snapshot(&format!("{short}new\n")));
        assert!(fold_context(&report.text).is_none());

        let context = "甲\n乙\n丙\nmiddle\n+context\n末\n尾\n🦀\n";
        let before = format!("{context}old\n{context}gone");
        let after = format!("{context}new\n{context}added");
        let mut partial = snapshot(&before);
        partial.truncated = true;
        let report = compare(partial, snapshot(&after));
        let folded = fold_context(&report.text).unwrap();
        let edge = " 甲\n 乙\n 丙\n[2 unchanged lines folded]\n 末\n 尾\n 🦀\n";
        let marker = "\\ No newline at end of compared text\n";
        assert!(folded.contains("[Earlier output is partial"));
        assert!(folded.ends_with(&format!(
            "{edge}-old\n+new\n{edge}-gone\n{marker}+added\n{marker}"
        )));
        let excerpts = |text: &str| {
            let changes = displayed_changes(text);
            (0..changes.len())
                .map(|index| {
                    let span = changes.excerpt(index);
                    text.chars()
                        .skip(span.start as usize)
                        .take(span.len())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(excerpts(&folded), excerpts(&report.text));
        assert_eq!(excerpts(&folded).len(), 2);

        let trailing = compare(snapshot(context), snapshot(&format!("start\n{context}")));
        assert!(fold_context(&trailing.text).unwrap().ends_with(edge));
        let trailing = context.trim_end();
        let report = compare(snapshot(trailing), snapshot(&format!("start\n{trailing}")));
        assert!(fold_context(&report.text)
            .unwrap()
            .ends_with(&format!("{edge}{marker}")));
    }

    #[test]
    fn folding_keeps_the_last_three_lines_after_a_long_run_and_resets_at_edits() {
        // Each length leaves a different slot at the head of the rolling tail.
        let mut report = String::new();
        let mut expected = String::new();
        for hidden in [65_536, 2, 3] {
            let head = " α\n β\n γ\n";
            let tail = " 末\n 尾\n 🦀\n-old\n+new\n";
            report.push_str(head);
            report.push_str(&" \n".repeat(hidden));
            report.push_str(tail);
            expected.push_str(head);
            expected.push_str(&format!("[{hidden} unchanged lines folded]\n"));
            expected.push_str(tail);
        }
        assert_eq!(fold_context(&report), Some(expected));
    }

    #[test]
    fn folding_preserves_clipping_notices_and_the_render_bound() {
        let blank = "\n".repeat(8);
        let huge = "\u{1b}".repeat(MAX_SOURCE_BYTES / 2);
        let before = format!("old\n{blank}{huge}\n");
        let after = format!("new\n{blank}{huge}\n");
        let clipped = compare(snapshot(&before), snapshot(&after));
        assert!(clipped.rendering_limited && clipped.text.len() == MAX_RENDER_BYTES);
        // A fold marker would cost more than the hidden blank lines.
        assert!(fold_context(&clipped.text).is_none());

        let prefix = "long unchanged line\n".repeat(100);
        let before = format!("{prefix}{before}");
        let after = format!("{prefix}{after}");
        let report = compare(snapshot(&before), snapshot(&after));
        let folded = fold_context(&report.text).unwrap();
        assert!(report.rendering_limited && folded.len() <= MAX_RENDER_BYTES);
        assert!(folded.contains("[94 unchanged lines folded]"));
        assert!(folded.contains("[Comparison display clipped"));
        assert!(folded.contains("-old\n+new\n"));
        assert_eq!(displayed_changes(&folded).len(), 1);
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn change_navigation_tracks_visible_edits_and_copies_the_full_report() {
        use adw::prelude::*;
        use gtk::gdk::{Key, ModifierType as Mods};

        fn wait_for(description: &str, ready: impl Fn() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "{description}");
                if !gtk::glib::MainContext::default().iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        fn descendants<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
            let mut widgets: Vec<_> = root.clone().downcast::<T>().into_iter().collect();
            let mut child = root.first_child();
            while let Some(widget) = child {
                widgets.extend(descendants::<T>(&widget));
                child = widget.next_sibling();
            }
            widgets
        }

        adw::init().unwrap();
        let owner = gtk::Entry::new();
        let window = adw::Window::builder()
            .width_request(300)
            .default_width(320)
            .default_height(400)
            .content(&owner)
            .build();
        window.present();
        wait_for("mapped owner", || owner.is_mapped());
        let context = format!(
            "{}{}\n不变的输出 🦀\n",
            "不变的输出 🦀\n".repeat(78),
            "x".repeat(240)
        );
        let before = format!("{context}old\n{context}gone");
        let after = format!("{context}new\n{context}added");
        let records = std::cell::RefCell::new(std::collections::VecDeque::from([
            timed_record(1, &before, 2_000),
            timed_record(2, &after, 750),
        ]));
        show_records(
            owner.upcast_ref(),
            BackendRecords::Blocks(records.borrow()),
            &HashSet::from([1, 2]),
        )
        .unwrap();
        let dialog = window.visible_dialog().unwrap();
        let view = descendants::<gtk::TextView>(dialog.upcast_ref()).remove(0);
        let title = descendants::<adw::WindowTitle>(dialog.upcast_ref()).remove(0);
        let buttons = descendants::<gtk::Button>(dialog.upcast_ref());
        let previous = buttons
            .iter()
            .find(|b| b.tooltip_text().as_deref() == Some("Previous change (Shift+F3)"))
            .unwrap();
        let next = buttons
            .iter()
            .find(|b| b.tooltip_text().as_deref() == Some("Next change (F3)"))
            .unwrap();
        let copy = buttons
            .iter()
            .find(|b| {
                matches!(
                    b.label().as_deref(),
                    Some("Copy report" | "Copy displayed comparison")
                )
            })
            .unwrap();
        let edit_button = |dialog: &adw::Dialog, label: &str| {
            descendants::<gtk::Button>(dialog.upcast_ref())
                .into_iter()
                .find(|b| {
                    let text = b.label();
                    text.as_deref() == Some(label)
                        || matches!(
                            (label, text.as_deref()),
                            ("Copy all changes", Some("Copy edits" | "Copy all"))
                                | ("Copy change", Some("Copy one"))
                        )
                })
                .unwrap()
        };
        let change = edit_button(&dialog, "Copy change");
        let all = edit_button(&dialog, "Copy all changes");
        let menu = descendants::<gtk::MenuButton>(dialog.upcast_ref()).remove(0);
        let clipboard = || {
            gtk::glib::MainContext::default()
                .block_on(owner.clipboard().read_text_future())
                .unwrap()
                .unwrap()
        };
        let controllers = dialog.observe_controllers();
        let keys = (0..controllers.n_items())
            .filter_map(|i| {
                controllers
                    .item(i)
                    .and_downcast::<gtk::EventControllerKey>()
            })
            .find(|k| k.propagation_phase() == gtk::PropagationPhase::Capture)
            .unwrap();
        let press =
            |mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&Key::F3, &0u32, &mods]);
        let fold_key =
            |mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&Key::f, &0u32, &mods]);
        let all_key =
            |mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&Key::a, &0u32, &mods]);
        assert!(!fold_key(Mods::ALT_MASK));
        assert!(!previous.is_sensitive() && !next.is_sensitive() && !copy.is_sensitive());
        assert!(!change.is_sensitive() && !all.is_sensitive());
        assert!(!menu.is_sensitive());
        assert!(all_key(Mods::ALT_MASK));
        assert!(press(Mods::empty()));
        wait_for("comparison ready", || {
            copy.is_sensitive() && view.is_mapped()
        });
        assert!(!view.is_editable());
        assert_eq!(dialog.focus().as_ref(), Some(view.upcast_ref()));
        let metadata = descendants::<gtk::Label>(dialog.upcast_ref())
            .into_iter()
            .find(|label| label.is_selectable())
            .unwrap();
        assert!(metadata.selection_bounds().is_none());
        assert!(previous.is_sensitive() && next.is_sensitive());
        let buffer = view.buffer();
        let expected = compare(snapshot(&before), snapshot(&after));
        let visible = |index: usize, needle: &str| {
            let (iter, _) = view
                .buffer()
                .start_iter()
                .forward_search(needle, gtk::TextSearchFlags::empty(), None)
                .unwrap();
            assert_eq!(title.subtitle(), format!("Change {index} of 2"));
            assert!(!iter.tags().is_empty());
            wait_for(needle, || {
                let rect = view.visible_rect();
                let line = view.iter_location(&iter);
                line.height() > 0
                    && line.y() >= rect.y()
                    && line.y() + line.height() <= rect.y() + rect.height()
            });
        };
        let jump =
            |key: Key, mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods]);
        let wrap = descendants::<gtk::ToggleButton>(dialog.upcast_ref())
            .into_iter()
            .find(|button| matches!(button.label().as_deref(), Some("Wrap" | "Wrap long lines")))
            .unwrap();
        assert!(wrap.is_mapped() && !wrap.is_active());
        assert_eq!(view.wrap_mode(), gtk::WrapMode::None);
        assert!(!jump(Key::w, Mods::CONTROL_MASK));
        assert!(!jump(Key::w, Mods::ALT_MASK | Mods::SHIFT_MASK));
        visible(1, "-old");
        let long = buffer
            .start_iter()
            .forward_search("xxxx", gtk::TextSearchFlags::empty(), None)
            .unwrap()
            .0;
        let height = view.line_yrange(&long).1;
        assert!(jump(Key::w, Mods::ALT_MASK));
        wait_for("long context reflows", || {
            view.line_yrange(&long).1 > height
        });
        assert!(wrap.is_active());
        assert_eq!(view.wrap_mode(), gtk::WrapMode::WordChar);
        assert_eq!(view.buffer(), buffer);
        let tagged = |needle: &str, name: &str| {
            let buffer = view.buffer();
            let (iter, _) = buffer
                .start_iter()
                .forward_search(needle, gtk::TextSearchFlags::empty(), None)
                .unwrap();
            iter.has_tag(&buffer.tag_table().lookup(name).unwrap())
        };
        visible(1, "-old");
        assert!(tagged("-old", "removed") && tagged("+new", "added"));
        assert!(!tagged("-old", "added") && !tagged("+new", "removed"));
        assert!(!jump(Key::End, Mods::empty()));
        assert!(!jump(Key::End, Mods::CONTROL_MASK));
        assert!(!jump(Key::Home, Mods::ALT_MASK | Mods::SHIFT_MASK));
        assert!(jump(Key::End, Mods::ALT_MASK));
        visible(2, "-gone");
        assert!(!tagged("-old", "removed") && !tagged("+new", "added"));
        assert!(tagged("-gone", "removed") && tagged("+added", "added"));
        assert!(!tagged("No newline", "removed") && !tagged("No newline", "added"));
        assert!(jump(Key::Home, Mods::ALT_MASK));
        visible(1, "-old");
        wait_for("copy action fits below the report", || {
            copy.compute_bounds(&window).is_some_and(|bounds| {
                bounds.y() >= 0.0 && bounds.y() + bounds.height() <= window.height() as f32 + 0.5
            })
        });
        let heading_fits = || {
            let labels = descendants::<gtk::Label>(title.upcast_ref());
            labels.iter().any(|label| label.label() == title.title())
                && labels.iter().any(|label| label.label() == title.subtitle())
                && labels.iter().all(|label| {
                    label.is_mapped() && label.width() > 0 && !label.layout().is_ellipsized()
                })
        };
        wait_for("compact title and count fit", || {
            title.title() == "Compare output" && heading_fits()
        });
        assert_eq!(copy.label().as_deref(), Some("Copy report"));
        assert!(change.is_sensitive() && all.is_sensitive() && menu.is_sensitive());
        let bounds = menu.compute_bounds(&window).unwrap();
        assert!(bounds.width() > 0.0 && bounds.x() + bounds.width() <= window.width() as f32 + 0.5);
        for button in [previous, next, copy, &change, &all, wrap.upcast_ref()] {
            let bounds = button.compute_bounds(&window).unwrap();
            assert!(
                bounds.width() > 0.0
                    && bounds.x() >= 0.0
                    && bounds.x() + bounds.width() <= window.width() as f32 + 0.5
            );
        }
        // Test resizing before the selection and folding checks below.
        // Delayed X11 SelectionClear events from replacing the buffer can
        // otherwise race the PRIMARY owner installed for this check.
        let primary = view.primary_clipboard();
        primary.set_text("outside during resize");
        let outside = primary.content().unwrap();
        // Exercise a long count without building thousands of extra edits.
        // Resizing must restore the real count and keep this same title.
        title.set_subtitle("Change 2048 of 2048");
        wait_for("four-digit count fits", heading_fits);
        window.set_default_size(900, 640);
        wait_for("wide title returns to the header", || {
            title.title() == "Compare command output"
                && title.subtitle() == "Change 1 of 2"
                && title.ancestor(adw::HeaderBar::static_type()).is_some()
                && heading_fits()
        });
        window.set_default_size(320, 400);
        wait_for("compact heading has its own row", || {
            title.title() == "Compare output"
                && title.ancestor(adw::HeaderBar::static_type()).is_none()
                && heading_fits()
        });
        assert_eq!(dialog.focus().as_ref(), Some(view.upcast_ref()));
        assert_eq!(primary.content().as_ref(), Some(&outside));
        assert!(metadata.selection_bounds().is_none());
        assert!(!buffer.has_selection());
        buffer.select_range(&buffer.start_iter(), &buffer.iter_at_offset(3));
        owner.clipboard().set_text("untouched");
        for mods in [
            Mods::empty(),
            Mods::CONTROL_MASK,
            Mods::CONTROL_MASK | Mods::ALT_MASK,
        ] {
            assert!(!jump(Key::plus, mods));
            assert!(!jump(Key::minus, mods));
        }
        for mods in [
            Mods::empty(),
            Mods::CONTROL_MASK,
            Mods::ALT_MASK | Mods::SHIFT_MASK,
            Mods::ALT_MASK | Mods::CONTROL_MASK,
        ] {
            assert!(!jump(Key::Left, mods));
            assert!(!jump(Key::Right, mods));
        }
        assert_eq!(clipboard(), "untouched");
        for (key, mods, expected) in [
            (Key::plus, Mods::ALT_MASK | Mods::SHIFT_MASK, "new\nadded"),
            (Key::minus, Mods::ALT_MASK, "old\ngone"),
            (Key::equal, Mods::ALT_MASK, "new\nadded"),
            (Key::KP_Subtract, Mods::ALT_MASK, "old\ngone"),
            (Key::KP_Add, Mods::ALT_MASK, "new\nadded"),
        ] {
            assert!(jump(key, mods));
            assert_eq!(clipboard(), expected);
            assert!(all.has_css_class("dialog-copied-feedback"));
        }
        assert_eq!(title.subtitle(), "Change 1 of 2");
        assert_eq!(dialog.focus().as_ref(), Some(view.upcast_ref()));
        assert!(!press(Mods::CONTROL_MASK));
        let copy_key =
            |mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&Key::c, &0u32, &mods]);
        assert!(!copy_key(Mods::CONTROL_MASK));
        assert!(!copy_key(Mods::ALT_MASK | Mods::SHIFT_MASK));
        assert!(copy_key(Mods::ALT_MASK));
        assert!(press(Mods::SHIFT_MASK));
        assert_eq!(clipboard(), "-old\n+new\n");
        // Native keyboard and accessibility activation must also refer to
        // the current change, even when F3 arrives before the next frame.
        owner.clipboard().set_text("untouched");
        assert!(gtk::prelude::WidgetExt::activate(&change));
        assert!(press(Mods::empty()));
        wait_for("native change activation finished", || {
            !change.has_css_class("keyboard-activating")
        });
        let marker = "\\ No newline at end of compared text\n";
        assert_eq!(clipboard(), format!("-gone\n{marker}+added\n{marker}"));
        assert!(!change.has_css_class("dialog-copied-feedback"));
        let all_edits = format!("-old\n+new\n\n-gone\n{marker}+added\n{marker}");
        assert!(!all_key(Mods::CONTROL_MASK));
        assert!(!all_key(Mods::ALT_MASK | Mods::SHIFT_MASK));
        assert!(all_key(Mods::ALT_MASK));
        assert_eq!(clipboard(), all_edits);
        assert!(all.has_css_class("dialog-copied-feedback"));
        assert_eq!(title.subtitle(), "Change 1 of 2");
        assert!(press(Mods::SHIFT_MASK));
        assert!(!all.has_css_class("dialog-copied-feedback"));
        // A burst of keys can arrive before the new position is laid out.
        assert!(press(Mods::empty()));
        assert!(press(Mods::SHIFT_MASK));
        // The active stop changes synchronously even before scrolling settles.
        change.emit_clicked();
        assert_eq!(clipboard(), format!("-gone\n{marker}+added\n{marker}"));
        visible(2, "-gone");
        visible(2, "+added");
        assert!(press(Mods::empty()));
        visible(1, "-old");
        assert!(gtk::prelude::WidgetExt::activate(next));
        assert!(copy_key(Mods::ALT_MASK));
        assert_eq!(clipboard(), format!("-gone\n{marker}+added\n{marker}"));
        visible(2, "-gone");
        previous.emit_clicked();
        visible(1, "-old");
        change.emit_clicked();
        assert_eq!(clipboard(), "-old\n+new\n");
        let (start, end) = buffer.selection_bounds().unwrap();
        assert_eq!((start.offset(), end.offset()), (0, 3));
        copy.emit_clicked();
        let copied = clipboard();
        assert!(
            copied.starts_with("Duration: 2.000s → 750ms (1.250s shorter)\n\nBefore · Block #1")
        );
        assert!(copied.ends_with(&expected.text));
        assert!(!copied.contains("Change 1 of 2"));
        // A delayed report copy must never overwrite a newer excerpt
        // with the private command and folder headings.
        change.emit_clicked();
        assert!(!copy.has_css_class("dialog-copied-feedback"));
        assert!(gtk::prelude::WidgetExt::activate(copy));
        assert!(copy.has_css_class("dialog-copied-feedback"));
        assert!(!change.has_css_class("dialog-copied-feedback"));
        assert!(copy_key(Mods::ALT_MASK));
        assert!(!copy.has_css_class("dialog-copied-feedback"));
        assert!(change.has_css_class("dialog-copied-feedback"));
        wait_for("copy feedback retired", || {
            !change.has_css_class("dialog-copied-feedback")
        });
        assert_eq!(clipboard(), "-old\n+new\n");
        assert!(owner.text().is_empty());

        let fold = descendants::<gtk::ToggleButton>(dialog.upcast_ref())
            .into_iter()
            .find(|button| button.icon_name().as_deref() == Some("view-conceal-symbolic"))
            .unwrap();
        assert!(fold.is_mapped() && !fold.is_active());
        assert!(!fold_key(Mods::CONTROL_MASK));
        assert!(press(Mods::empty()));
        assert!(fold_key(Mods::ALT_MASK));
        assert!(fold.is_active());
        assert_eq!(view.wrap_mode(), gtk::WrapMode::WordChar);
        assert!(gtk::prelude::WidgetExt::activate(&wrap));
        assert_eq!(view.wrap_mode(), gtk::WrapMode::None);
        assert!(fold.is_active());
        assert!(jump(Key::KP_Home, Mods::ALT_MASK));
        assert!(tagged("-old", "removed") && tagged("+new", "added"));
        assert!(jump(Key::KP_End, Mods::ALT_MASK));
        menu.activate_action("edits.current-added", None).unwrap();
        assert_eq!(clipboard(), "added");
        assert!(change.has_css_class("dialog-copied-feedback"));
        assert!(jump(Key::Left, Mods::ALT_MASK));
        assert_eq!(clipboard(), "gone");
        assert!(press(Mods::empty()));
        assert!(jump(Key::KP_Right, Mods::ALT_MASK));
        assert_eq!(clipboard(), "new\n");
        assert!(jump(Key::KP_Left, Mods::ALT_MASK));
        assert_eq!(clipboard(), "old\n");
        assert!(press(Mods::empty()));
        menu.activate_action("edits.removed", None).unwrap();
        assert_eq!(clipboard(), "old\ngone");
        menu.activate_action("edits.added", None).unwrap();
        assert_eq!(clipboard(), "new\nadded");
        assert!(gtk::prelude::WidgetExt::activate(&all));
        assert_eq!(clipboard(), all_edits);
        assert!(copy_key(Mods::ALT_MASK));
        assert!(!all.has_css_class("dialog-copied-feedback"));
        assert_eq!(clipboard(), format!("-gone\n{marker}+added\n{marker}"));
        visible(2, "-gone");
        copy.emit_clicked();
        let folded = clipboard();
        assert!(folded.ends_with(&fold_context(&expected.text).unwrap()));
        assert_eq!(folded.matches("[74 unchanged lines folded]").count(), 2);
        assert!(press(Mods::empty()));
        visible(1, "-old");
        assert!(gtk::prelude::WidgetExt::activate(&fold));
        assert!(!fold.is_active());
        assert_eq!(view.buffer(), buffer);
        visible(1, "-old");
        copy.emit_clicked();
        assert_eq!(clipboard(), copied);

        // The same characters have different offsets after both folds.
        // Check the caret as well as the selected text after a rapid toggle.
        let retained = "不变的输出 🦀\n-gone";
        let range = |page: &gtk::TextBuffer, needle: &str| {
            page.start_iter()
                .forward_search(needle, gtk::TextSearchFlags::empty(), None)
                .unwrap()
        };
        for backwards in [true, false] {
            let (start, end) = range(&buffer, retained);
            if backwards {
                buffer.select_range(&start, &end);
            } else {
                buffer.select_range(&end, &start);
            }
            for _ in 0..4 {
                assert!(fold_key(Mods::ALT_MASK));
                let page = view.buffer();
                let (start, end) = page.selection_bounds().unwrap();
                assert_eq!(page.text(&start, &end, false), retained);
                let caret = if backwards { start } else { end };
                assert_eq!(page.cursor_position(), caret.offset());
                // GTK exposes the owner synchronously. The live X11 test
                // checks text transfer through a separate client.
                assert!(primary.is_local() && primary.content().is_some());
            }
        }
        // A selection that overlaps hidden context or a marker must be
        // cleared in both views, even on subsequent switches.
        buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
        assert!(fold_key(Mods::ALT_MASK));
        let compact = view.buffer();
        assert!(!compact.has_selection());
        let (start, end) = range(&compact, "[74 unchanged lines folded]");
        compact.select_range(&end, &start);
        assert!(fold_key(Mods::ALT_MASK));
        assert!(!buffer.has_selection());
        primary.set_text("outside the report");
        let outside = primary.content().unwrap();
        for _ in 0..2 {
            assert!(fold_key(Mods::ALT_MASK));
            assert!(!view.buffer().has_selection());
            assert_eq!(primary.content().as_ref(), Some(&outside));
        }
        dialog.force_close();
        wait_for("comparison closed", || dialog.parent().is_none());
        assert!(!fold.is_sensitive() && !wrap.is_sensitive());
        owner.clipboard().set_text("keep");
        assert!(!menu.is_sensitive());
        let _ = menu.activate_action("edits.added", None);
        let _ = menu.activate_action("edits.current-removed", None);
        change.emit_clicked();
        all.emit_clicked();
        copy.emit_clicked();
        assert_eq!(clipboard(), "keep");

        for identical in [true, false] {
            let mut old = record(1, "private command", "a\n");
            old.output_head_dropped = true;
            let new = record(2, "private command", if identical { "a\n" } else { "b\n" });
            let pair = std::cell::RefCell::new(std::collections::VecDeque::from([old, new]));
            show_records(
                owner.upcast_ref(),
                BackendRecords::Blocks(pair.borrow()),
                &HashSet::from([1, 2]),
            )
            .unwrap();
            let dialog = window.visible_dialog().unwrap();
            let change = edit_button(&dialog, "Copy change");
            let all = edit_button(&dialog, "Copy all changes");
            let title = descendants::<adw::WindowTitle>(dialog.upcast_ref()).remove(0);
            wait_for("partial comparison ready", || {
                change.is_mapped() && !title.subtitle().is_empty()
            });
            assert_eq!(change.is_sensitive(), !identical);
            assert_eq!(all.is_sensitive(), !identical);
            let menu = descendants::<gtk::MenuButton>(dialog.upcast_ref()).remove(0);
            assert_eq!(menu.is_sensitive(), !identical);
            menu.activate_action("edits.added", None).unwrap();
            if identical {
                assert_eq!(clipboard(), "keep");
            } else {
                let copied = clipboard();
                assert!(copied.starts_with("[Displayed additions only · "));
                assert!(copied.contains("partial captured output") && copied.ends_with("]\nb\n"));
                assert!(!copied.contains("private command"));
                owner.clipboard().set_text("keep");
                menu.activate_action("edits.current-added", None).unwrap();
                assert_eq!(clipboard(), copied);
            }
            all.emit_clicked();
            if identical {
                assert_eq!(clipboard(), "keep");
            } else {
                let copied = clipboard();
                assert!(copied.starts_with("[Displayed changes only · "));
                assert!(copied.contains("partial captured output"));
                assert!(copied.ends_with("-a\n+b\n"));
                assert!(!copied.contains("private command") && !copied.contains("/workspace"));
            }
            change.emit_clicked();
            let copied = clipboard();
            if identical {
                assert_eq!(copied, "keep");
            } else {
                assert!(copied.contains("partial captured output"));
                assert!(copied.ends_with("-a\n+b\n"));
                assert!(!copied.contains("private command") && !copied.contains("/workspace"));
            }
            dialog.force_close();
            wait_for("partial comparison closed", || dialog.parent().is_none());
        }
        // A side can be absent at one stop but present in the report.
        // Navigate and copy before the next frame to catch stale actions.
        {
            let pair = std::cell::RefCell::new(std::collections::VecDeque::from([
                record(1, "before", "gone\nshared\n"),
                record(2, "after", "shared\nnew\n"),
            ]));
            show_records(
                owner.upcast_ref(),
                BackendRecords::Blocks(pair.borrow()),
                &HashSet::from([1, 2]),
            )
            .unwrap();
            let dialog = window.visible_dialog().unwrap();
            let menu = descendants::<gtk::MenuButton>(dialog.upcast_ref()).remove(0);
            let next = descendants::<gtk::Button>(dialog.upcast_ref())
                .into_iter()
                .find(|b| b.tooltip_text().as_deref() == Some("Next change (F3)"))
                .unwrap();
            wait_for("mixed comparison", || {
                menu.is_mapped() && menu.is_sensitive()
            });
            for (absent, present, expected) in [
                ("edits.current-added", "edits.current-removed", "gone\n"),
                ("edits.current-removed", "edits.current-added", "new\n"),
                ("edits.current-added", "edits.current-removed", "gone\n"),
            ] {
                owner.clipboard().set_text("keep");
                menu.activate_action(absent, None).unwrap();
                assert_eq!(clipboard(), "keep");
                menu.activate_action(present, None).unwrap();
                assert_eq!(clipboard(), expected);
                next.emit_clicked();
            }
            dialog.force_close();
            wait_for("mixed comparison closed", || dialog.parent().is_none());
        }

        // A missing side must not clear the clipboard or insert a bare notice.
        for (before, after, absent, present) in [
            ("x\n", "x\n\n", "edits.removed", "edits.added"),
            ("x\n\n", "x\n", "edits.added", "edits.removed"),
        ] {
            let pair = std::cell::RefCell::new(std::collections::VecDeque::from([
                record(1, "before", before),
                record(2, "after", after),
            ]));
            show_records(
                owner.upcast_ref(),
                BackendRecords::Blocks(pair.borrow()),
                &HashSet::from([1, 2]),
            )
            .unwrap();
            let dialog = window.visible_dialog().unwrap();
            let menu = descendants::<gtk::MenuButton>(dialog.upcast_ref()).remove(0);
            wait_for("one-sided comparison", || {
                menu.is_mapped() && menu.is_sensitive()
            });
            owner.clipboard().set_text("keep");
            menu.activate_action(absent, None).unwrap();
            assert_eq!(clipboard(), "keep");
            menu.activate_action(present, None).unwrap();
            assert_eq!(clipboard(), "\n");
            dialog.force_close();
            wait_for("one-sided comparison closed", || dialog.parent().is_none());
        }
        window.close();
    }

    #[test]
    fn comparison_resolves_exact_ids_in_terminal_order_and_rejects_partial_selection() {
        let records = [record(30, "build", "old"), record(2, "build", "new")];
        let pair = capture_pair(
            records.iter().map(BackendRecordRef::Block),
            &HashSet::from([2, 30]),
        )
        .unwrap();
        assert!(pair[0].heading.starts_with("Before · Block #30"));
        assert!(pair[1].heading.starts_with("After · Block #2"));
        assert_eq!(pair[0].output, "old");
        assert!(capture_pair(
            records.iter().map(BackendRecordRef::Block),
            &HashSet::from([2, 99])
        )
        .is_err());
        assert!(capture_pair(
            records.iter().map(BackendRecordRef::Block),
            &HashSet::from([2])
        )
        .is_err());
    }

    #[test]
    fn one_card_compares_the_nearest_earlier_complete_match_in_the_same_raw_folder() {
        let command = "printf '你好 🦀'\n";
        let mut records = std::collections::VecDeque::from([
            record(91, command, "too early"),
            record(30, command, "failed"),
            record(61, command, "different folder"),
            record(4, &format!("{command} "), "extra space"),
            record(9, command, "shortened command"),
            record(2, command, "succeeded"),
            record(1, command, "later"),
        ]);
        records[1].exit_code = Some(101);
        records[2].cwd = Some("/workspace/project/".into());
        records[4].command_truncated = true;

        let selected = HashSet::from([2]);
        let pair = card_comparison_ids(&records, &selected).unwrap();
        assert_eq!(pair, HashSet::from([30, 2]));
        let [before, after] =
            capture_pair(records.iter().map(BackendRecordRef::Block), &pair).unwrap();
        assert_eq!(
            (before.output.as_str(), after.output.as_str()),
            ("failed", "succeeded")
        );
        assert_eq!(selected, HashSet::from([2]));
        assert!(card_comparison_ids(&records, &HashSet::from([91])).is_err());
        assert!(card_comparison_ids(&records, &HashSet::from([9])).is_err());
        assert!(card_comparison_ids(&records, &HashSet::from([55])).is_err());

        // A deliberate two-card comparison can cross directories and commands.
        let manual = HashSet::from([61, 4]);
        assert_eq!(card_comparison_ids(&records, &manual), Ok(manual));
        assert!(card_comparison_ids(&records, &HashSet::new()).is_err());
        assert!(card_comparison_ids(&records, &HashSet::from([91, 2, 1])).is_err());
    }

    #[test]
    fn previous_card_never_guesses_missing_command_or_folder_identity() {
        for command in [
            "",
            "  ",
            super::super::UNAVAILABLE_COMMAND_PLACEHOLDER,
            super::super::TRUNCATED_COMMAND_PLACEHOLDER,
        ] {
            let records = std::collections::VecDeque::from([
                record(3, command, "before"),
                record(7, command, "after"),
            ]);
            assert!(card_comparison_ids(&records, &HashSet::from([7])).is_err());
        }
        let mut records = std::collections::VecDeque::from([
            record(3, "build", "before"),
            record(7, "build", "after"),
        ]);
        for cwd in [None, Some(String::new())] {
            records[0].cwd = cwd.clone();
            records[1].cwd = cwd;
            assert!(card_comparison_ids(&records, &HashSet::from([7])).is_err());
        }
        // Equal-looking previews must not override different raw identities.
        let prefix = "界".repeat(MAX_METADATA_BYTES);
        records[0].cwd = Some(format!("/{prefix}/a"));
        records[1].cwd = Some(format!("/{prefix}/b"));
        assert!(card_comparison_ids(&records, &HashSet::from([7])).is_err());
        records[0].cwd = records[1].cwd.clone();
        records[0].id = 7;
        assert!(card_comparison_ids(&records, &HashSet::from([7])).is_err());
    }

    #[test]
    fn captured_output_is_utf8_bounded_and_preserves_capture_loss() {
        let mut data = record(1, "build", &"界".repeat(MAX_SOURCE_BYTES));
        let capture = capture_record(BackendRecordRef::Block(&data), "Before").unwrap();
        assert!(capture.output.len() <= MAX_SOURCE_BYTES && capture.truncated);
        data.output = "".into();
        data.output_head_dropped = true;
        assert!(
            capture_record(BackendRecordRef::Block(&data), "Before")
                .unwrap()
                .truncated
        );
        assert!(capture_record(
            BackendRecordRef::Block(&record(2, "", "background")),
            "After"
        )
        .is_err());
    }

    pub(super) fn metadata_record() -> super::super::CompletedCommandRecord {
        super::super::CompletedCommandRecord {
            id: 1,
            cmd: "cargo test".into(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: Some("/workspace/project".into()),
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            command_source: super::super::CommandTextSource::ShellReported,
            start_mark_seen: true,
        }
    }

    #[test]
    fn unified_comparisons_only_capture_authoritative_durations() {
        let mut record = metadata_record();
        let snapshot = super::super::ZoneOutputSnapshot {
            plain: String::new(),
            truncated: false,
        };
        let captured_duration = |record: &super::super::CompletedCommandRecord| {
            capture_record(
                BackendRecordRef::Metadata {
                    record,
                    snapshot: Some(&snapshot),
                },
                "After",
            )
            .unwrap()
            .duration_ms
        };
        record.duration_ms = Some(357);
        assert_eq!(captured_duration(&record), Some(357));
        record.start_mark_seen = false;
        assert_eq!(captured_duration(&record), None);
        record.completion_provenance = super::super::CompletionProvenance::JournalRecovered;
        assert_eq!(captured_duration(&record), Some(357));
    }

    #[test]
    fn missing_unified_snapshot_cannot_pose_as_empty_output() {
        let record = metadata_record();
        assert!(capture_record(
            BackendRecordRef::Metadata {
                record: &record,
                snapshot: None
            },
            "Before"
        )
        .is_err());
        let empty = super::super::ZoneOutputSnapshot {
            plain: String::new(),
            truncated: false,
        };
        let capture = capture_record(
            BackendRecordRef::Metadata {
                record: &record,
                snapshot: Some(&empty),
            },
            "Before",
        )
        .unwrap();
        assert!(capture.output.is_empty() && !capture.truncated);
        let mut previous = record.clone();
        previous.id = 30;
        let mut other_folder = record.clone();
        other_folder.id = 20;
        other_folder.cwd = Some("/workspace/elsewhere".into());
        let mut history = std::collections::VecDeque::from([previous, other_folder, record]);
        assert_eq!(previous_run_ids(&history, 1), Ok([30, 1]));
        assert!(previous_run_ids(&history, 99).is_err());
        history[2].cwd = None;
        history[0].cwd = None;
        assert!(
            previous_run_ids(&history, 1).is_err(),
            "unknown folders cannot compare equal"
        );
    }
}
