//! Relm4 adapter around the forge block view.
//!
//! anvil's application shell expects terminal backends to be Relm4
//! components that speak `VteInit`/`VteInput`/`VteOutput`. The block-mode
//! implementation itself is now the forge `block_view::TermView`; this file
//! only adapts that GTK view to the existing anvil component surface.

use gtk::prelude::*;
use relm4::gtk;
use relm4::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
#[cfg(anvil_legacy_renderer)]
use vte4::prelude::TerminalExt;

use crate::block_view::{
    export::{ExportSelection, SessionExportJob},
    export_policy::SearchResults,
    FindNavigationResult, FindProgress, FindScope, FindSearchResult, RecordNavigationResult,
    SessionExportFormat, TermView,
};
use crate::search::SearchStatus;

use super::{cross_block_search, record_snapshot};

pub use super::{VteInit, VteInput, VteOutput};

/// Inactive-tab styling for a finished command: failures get the bell style,
/// everything else the lighter activity style.
///
/// Only a status the shell actually reported can be a failure. `None` — a shell
/// that emits bare OSC 133 marks — used to arrive here as `0` and be styled as a
/// success; it is now styled as plain activity, which claims neither outcome.
///
/// An interrupt or a stop (130, 141, 143, 148 — Ctrl+C, a closed pipe, a
/// kill, Ctrl+Z) is not a failure either: the card reads it as interrupted
/// with a neutral stripe, and badging the tab like a crash would cry wolf.
fn command_finished_output(exit_code: Option<i32>) -> VteOutput {
    VteOutput::CommandFinished(
        exit_code
            .is_none_or(|code| code == 0 || crate::block_view::interrupt_signal(code).is_some()),
    )
}

fn fold_all_notice(collapse: bool, folded: usize) -> String {
    if folded > 0 {
        let plural = if folded == 1 { "" } else { "s" };
        let verb = if collapse { "Collapsed" } else { "Expanded" };
        format!("{verb} {folded} block{plural}.")
    } else if collapse {
        "No blocks to collapse.".to_string()
    } else {
        "No blocks to expand.".to_string()
    }
}

fn toggle_collapsed_notice(changed: bool) -> Option<&'static str> {
    (!changed).then_some("No finished block to fold.")
}

/// Toast text for a session-export attempt.
fn export_notice(result: std::io::Result<std::path::PathBuf>) -> String {
    match result {
        Ok(path) => format!("Session exported to {}", path.display()),
        Err(err) => format!("Session export failed: {err}"),
    }
}

/// A separate nonmodal window leaves terminal input and tab switching available.
/// Only this main-context callback touches GTK; the worker owns plain data.
#[cfg(test)]
type PreviewTestHook = Box<dyn FnOnce() + Send>;
#[cfg(test)]
thread_local! {
    static PREVIEW_TEST_HOOK: RefCell<Option<PreviewTestHook>> = const { RefCell::new(None) };
}

enum ExportReview {
    Session(SessionExportFormat),
    Search(SearchResults),
}

fn export_format_name(format: SessionExportFormat) -> &'static str {
    match format {
        SessionExportFormat::Json => "JSON",
        SessionExportFormat::Markdown => "Markdown",
    }
}

/// The search sheet may outlive the pane. It must not retain either the
/// terminal or an open review, or retarget an existing export.
fn search_export_handler(
    view: &Rc<TermView>,
    slot: &Rc<RefCell<Option<SessionExportJob>>>,
    dialogs: &Rc<RefCell<Option<gtk::Window>>>,
    sender: &relm4::Sender<VteOutput>,
) -> impl Fn(SearchResults) -> Result<(), &'static str> + 'static {
    let view = Rc::downgrade(view);
    let slot = Rc::downgrade(slot);
    let dialogs = Rc::downgrade(dialogs);
    let sender = sender.clone();
    move |results| {
        let (Some(view), Some(slot), Some(dialogs)) =
            (view.upgrade(), slot.upgrade(), dialogs.upgrade())
        else {
            return Err("The source pane is no longer available.");
        };
        preview_session_export(
            &view,
            &slot,
            &dialogs,
            &sender,
            ExportReview::Search(results),
        )
    }
}

type ReadExportOptions =
    Box<dyn Fn() -> Result<(SessionExportFormat, ExportSelection), &'static str>>;

fn session_export_options(
    view: &TermView,
    options: &gtk::Box,
    status: &gtk::Label,
    format: SessionExportFormat,
) -> ReadExportOptions {
    let visual_selection = view.explicit_export_selection();
    let bookmarks = view.bookmarked_export_ids();
    let bookmark_label = match &bookmarks {
        Some(ids) if ids.is_empty() => "Bookmarked blocks (none)".to_string(),
        Some(ids) => format!("Bookmarked blocks ({})", ids.len()),
        None => "Bookmarked blocks (over limit)".to_string(),
    };
    let selection_label = match &visual_selection {
        Some(ExportSelection::Ids { ids }) => format!("Current selection ({} blocks)", ids.len()),
        _ => "Current selection (none)".to_string(),
    };
    let mode = gtk::DropDown::from_strings(&[
        "All completed records",
        "Block IDs",
        "Time range (Unix ms)",
        &selection_label,
        "Failed commands",
        &bookmark_label,
        "Exit codes",
        "Command duration",
        "Exit codes and duration",
        "Working directory",
    ]);
    if visual_selection.is_some() {
        mode.set_selected(3);
    }
    mode.update_property(&[gtk::accessible::Property::Label("Export range")]);
    options.append(&mode);
    let hint = gtk::Label::new(None);
    hint.set_wrap(true);
    options.append(&hint);
    // GtkEntry silently truncates pasted text. Reserve one extra character
    // so even a syntactically valid prefix is rejected before capture.
    const ID_LIST_LIMIT: i32 = 25_000;
    const TIMESTAMP_LIMIT: i32 = 20;
    let ids = gtk::Entry::builder()
        .placeholder_text("Block IDs, comma-separated (example: 1,4,9)")
        .max_length(ID_LIST_LIMIT + 1)
        .build();
    let start = gtk::Entry::builder()
        .placeholder_text("Start Unix milliseconds, inclusive")
        .max_length(TIMESTAMP_LIMIT + 1)
        .build();
    let end = gtk::Entry::builder()
        .placeholder_text("End Unix milliseconds, inclusive")
        .max_length(TIMESTAMP_LIMIT + 1)
        .build();
    let filter_entry = |example: &str, label: &str, limit: usize| {
        let field = gtk::Entry::builder()
            .placeholder_text(example)
            .truncate_multiline(false)
            .max_length((limit + 1) as i32)
            .build();
        field.update_property(&[gtk::accessible::Property::Label(label)]);
        field
    };
    let exit_field = || {
        let example = "Exit codes (0–255), e.g. 1,101,126-127";
        filter_entry(example, example, crate::exit_code::EXIT_FILTER_LIMIT)
    };
    let duration_field = || {
        filter_entry(
            "2s, 500ms..2s or ..1.5s",
            "Command duration, e.g. 500ms..2s",
            crate::duration_filter::DURATION_FILTER_LIMIT,
        )
    };
    let exit_code = exit_field();
    let duration = duration_field();
    // A bare number is valid in either field. Keep both labels visible
    // after typing replaces the placeholders in the combined range.
    let exit_label = gtk::Label::with_mnemonic("_Exit codes");
    exit_label.set_xalign(0.0);
    exit_label.set_mnemonic_widget(Some(&exit_code));
    let duration_label = gtk::Label::with_mnemonic("_Duration");
    duration_label.set_xalign(0.0);
    duration_label.set_mnemonic_widget(Some(&duration));
    options.append(&ids);
    options.append(&start);
    options.append(&end);
    options.append(&exit_label);
    options.append(&exit_code);
    options.append(&duration_label);
    options.append(&duration);
    // Keep this range's optional filters separate. Entering it for the
    // first time must not silently inherit restrictions from another range.
    let folder_options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let folder = filter_entry(
        "Part of a path, e.g. Beam Project",
        "Folder (required)",
        crate::directory_filter::DIRECTORY_FILTER_LIMIT,
    );
    folder.update_property(&[gtk::accessible::Property::KeyShortcuts("Alt+P")]);
    let folder_exit = exit_field();
    let folder_duration = duration_field();
    for (entry, title) in [
        (&folder, "Folder (required _path text)"),
        (&folder_exit, "_Exit codes (optional)"),
        (&folder_duration, "_Duration (optional)"),
    ] {
        let label = gtk::Label::with_mnemonic(title);
        label.set_xalign(0.0);
        label.set_mnemonic_widget(Some(entry));
        folder_options.append(&label);
        folder_options.append(entry);
    }
    options.append(&folder_options);
    // Show only the fields that constrain the selected range.
    let show_range = {
        let exit_code = exit_code.clone();
        let duration = duration.clone();
        let (ids, start, end, status) = (ids.clone(), start.clone(), end.clone(), status.clone());
        move |mode: &gtk::DropDown| {
            let index = mode.selected();
            ids.set_visible(index == 1);
            start.set_visible(index == 2);
            end.set_visible(index == 2);
            exit_label.set_visible(index == 8);
            duration_label.set_visible(index == 8);
            exit_code.set_visible(matches!(index, 6 | 8));
            duration.set_visible(matches!(index, 7 | 8));
            folder_options.set_visible(index == 9);
            hint.set_text(match index {
                0 => "Include all completed records retained in this pane.",
                1 => "Each ID must occur once and still be available.",
                2 => "Both endpoints are inclusive. Commands with unknown start times are omitted.",
                3 => "Keep the IDs selected when this window opened. Missing IDs stop the export.",
                4 => "Include all retained failures in this pane, including repeats. Skip interruptions, suspended jobs and unknown results.",
                5 => "Keep this pane’s bookmarks from when this window opened. Reopen Export to include later changes.",
                6 => "Include all attempts matching any listed code or inclusive range. Skip background output and unknown results.",
                7 => "Verified foreground durations only. Use 2s for at least two seconds or 500ms..2s for an inclusive range. Numbers alone mean milliseconds.",
                8 => "Require both a listed exit code and a verified foreground duration. Use 2s for a minimum or 500ms..2s for an inclusive range.",
                9 => "Match part of the recorded working directory (case-sensitive). Enter spaces without quotes. Each foreground command must match every filled field.",
                _ => "Choose an export range.",
            });
            status.set_text("");
        }
    };
    show_range(&mode);
    mode.connect_selected_notify(show_range);
    Box::new(move || {
        let selection = match mode.selected() {
            0 => Ok(ExportSelection::All),
            1 if i32::from(ids.text_length()) > ID_LIST_LIMIT => {
                Err("Block ID list too long. Enter at most 25,000 characters.")
            }
            1 => ids.text().split(',')
                .map(|id| id.trim().parse::<u64>())
                .collect::<Result<Vec<_>, _>>()
                .map(|ids| ExportSelection::Ids { ids })
                .map_err(|_| "Enter comma-separated numeric block IDs."),
            2 if i32::from(start.text_length()) > TIMESTAMP_LIMIT
                || i32::from(end.text_length()) > TIMESTAMP_LIMIT =>
            {
                Err("Timestamp too long. Enter at most 20 digits per endpoint.")
            }
            2 => start.text().parse::<u64>()
                .and_then(|start_ms| end.text().parse::<u64>().map(|end_ms| {
                    ExportSelection::TimeRange { start_ms, end_ms }
                }))
                .map_err(|_| "Enter numeric Unix milliseconds."),
            3 => visual_selection.clone().ok_or(
                "No blocks were selected when this export opened. Close it, select blocks, and open Export again.",
            ),
            4 => Ok(ExportSelection::Failed),
            5 => bookmarks.clone()
                .map(|ids| ExportSelection::Bookmarked { ids })
                .ok_or("More than 4096 bookmarks. Choose fewer blocks and reopen Export."),
            6 => ExportSelection::by_exit(&exit_code.text()),
            7 => ExportSelection::by_duration(&duration.text()),
            8 => ExportSelection::by_exit_and_duration(&exit_code.text(), &duration.text()),
            9 => ExportSelection::by_directory(&folder.text(), &folder_exit.text(), &folder_duration.text()),
            _ => Err("Choose an export range."),
        }?;
        Ok((format, selection))
    })
}

// A search handoff supplies a frozen set of block IDs. Never offer an
// alternate range or read the pane's current selection in this review.
fn search_export_options(options: &gtk::Box, results: SearchResults) -> ReadExportOptions {
    let rows = results.row_count();
    let blocks = results.block_count();
    let mut message = format!(
        "{rows} displayed {} · {blocks} distinct {}",
        if rows == 1 { "row" } else { "rows" },
        if blocks == 1 { "block" } else { "blocks" },
    );
    if results.newest_first() {
        message.push_str(" · Newest first");
    }
    if results.at_limit() {
        message.push_str(&format!(
            "\nOnly blocks from the first {rows} displayed rows are included."
        ));
    }
    message.push_str(
        "\nFull exports include entire retained blocks, including context outside the matches.",
    );
    let scope = gtk::Label::new(Some(&message));
    scope.set_wrap(true);
    options.append(&scope);
    let label = gtk::Label::with_mnemonic("_Format");
    label.set_xalign(0.0);
    let format = gtk::DropDown::from_strings(&["JSON", "Markdown"]);
    format.update_property(&[gtk::accessible::Property::Label("Format")]);
    label.set_mnemonic_widget(Some(&format));
    options.append(&label);
    options.append(&format);
    Box::new(move || {
        let format = match format.selected() {
            0 => SessionExportFormat::Json,
            1 => SessionExportFormat::Markdown,
            _ => return Err("Choose JSON or Markdown."),
        };
        Ok((
            format,
            ExportSelection::SearchResults {
                results: results.clone(),
            },
        ))
    })
}

/// Configure once, then preview an immutable worker-prepared snapshot. Closing
/// either stage never starts the filesystem publisher.
fn preview_session_export(
    view: &Rc<TermView>,
    slot: &Rc<RefCell<Option<SessionExportJob>>>,
    dialogs: &Rc<RefCell<Option<gtk::Window>>>,
    sender: &relm4::Sender<VteOutput>,
    review: ExportReview,
) -> Result<(), &'static str> {
    use crate::block_view::export::{ExportContent, ExportPrivacy, PreparedExport};
    if slot.borrow().is_some() {
        return Err("A session export is already running. Wait for it to finish.");
    }
    let current = dialogs.borrow().clone();
    if let Some(window) = current {
        if matches!(review, ExportReview::Search(_)) {
            return Err("An export review is already open. Save or cancel it first.");
        }
        window.present();
        return Ok(());
    }
    let title = match &review {
        ExportReview::Session(format) => {
            format!("Review {} session export", export_format_name(*format))
        }
        ExportReview::Search(_) => "Review search results".to_string(),
    };
    let window = gtk::Window::builder()
        .title(title)
        .default_width(700)
        .default_height(520)
        .build();
    if let Some(parent) = view.widget().root().and_downcast::<gtk::Window>() {
        window.set_transient_for(Some(&parent));
        window.set_destroy_with_parent(true);
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    const FULL_HELP: &str =
        "Review up to 64 KiB before saving. Retained output may already be truncated or unavailable.";
    let explanation = gtk::Label::new(Some(FULL_HELP));
    explanation.set_wrap(true);
    options.append(&explanation);
    let status = gtk::Label::new(None);
    status.set_wrap(true);
    let range = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let read_options = match review {
        ExportReview::Session(format) => session_export_options(view, &range, &status, format),
        ExportReview::Search(results) => search_export_options(&range, results),
    };
    options.append(&range);
    let summary = gtk::CheckButton::with_label("Command summary only");
    summary.set_tooltip_text(Some("Keep IDs, commands, capture flags and exit status. Leave out output, prompts and directory fields."));
    summary.connect_toggled(move |summary| {
        explanation.set_text(if summary.is_active() {
            "Review up to 64 KiB of command summaries. Output, prompts and directory fields are excluded. Commands can still contain secrets and paths."
        } else {
            FULL_HELP
        });
    });
    options.append(&summary);
    let original =
        gtk::CheckButton::with_label("Export ORIGINAL text, including secrets and private paths");
    if let Some(label) = original.last_child().and_downcast::<gtk::Label>() {
        label.set_wrap(true);
    }
    options.append(&original);
    // Let the range controls scroll on small displays without pushing
    // warnings, validation errors or actions below the review window.
    let viewport = gtk::Viewport::builder()
        .scroll_to_focus(true)
        .child(&options)
        .build();
    let settings = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(88)
        .propagate_natural_height(true)
        .child(&viewport)
        .build();
    content.append(&settings);
    let warning = gtk::Label::new(Some(crate::block_view::export_policy::WARNING));
    warning.set_wrap(true);
    content.append(&warning);
    content.append(&status);
    let text = gtk::TextView::new();
    text.set_editable(false);
    text.set_accepts_tab(false);
    text.set_monospace(true);
    text.set_wrap_mode(gtk::WrapMode::WordChar);
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .min_content_height(96)
        .child(&text)
        .build();
    content.append(&scroll);
    // Freeze the options or retire the snapshot at activation. A delayed
    // keyboard click could otherwise allow another action to overtake Cancel.
    let preview = crate::immediate_button::with_label("Prepare redacted/original preview");
    let save = crate::immediate_button::with_label("Save reviewed export");
    save.set_sensitive(false);
    let copy = crate::immediate_button::with_label("_Copy redacted export");
    copy.set_use_underline(true);
    copy.set_sensitive(false);
    copy.set_tooltip_text(Some(
        "Copy the complete redacted document to the system clipboard (Alt+C). Review for secrets first. No file is written.",
    ));
    let cancel = crate::immediate_button::with_label("Cancel (write nothing)");
    // Stack the actions when the review is too narrow for both labels.
    let actions = gtk::FlowBox::builder()
        .min_children_per_line(1)
        .max_children_per_line(2)
        .selection_mode(gtk::SelectionMode::None)
        .row_spacing(4)
        .column_spacing(4)
        .build();
    for button in [&copy, &save] {
        button.set_hexpand(true);
        // Skip disabled layout rows too. Otherwise Tab can get stuck
        // before Save when an Original review has no clipboard action.
        let child = gtk::FlowBoxChild::builder()
            .focusable(false)
            .child(button)
            .build();
        button
            .bind_property("sensitive", &child, "sensitive")
            .sync_create()
            .build();
        actions.append(&child);
    }
    content.append(&preview);
    content.append(&actions);
    content.append(&cancel);
    window.set_child(Some(&content));
    let prepared = Rc::new(RefCell::new(None::<(SessionExportFormat, PreparedExport)>));
    let weak_window = window.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(window) = weak_window.upgrade() {
            window.close();
        }
    });
    let weak_dialogs = Rc::downgrade(dialogs);
    let cancelled_preview = prepared.clone();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_worker = cancelled.clone();
    window.connect_close_request(move |window| {
        cancel_worker.store(true, std::sync::atomic::Ordering::Release);
        cancelled_preview.borrow_mut().take();
        if let Some(dialogs) = weak_dialogs.upgrade() {
            let mut current = dialogs.borrow_mut();
            if current.as_ref() == Some(window) {
                current.take();
            }
        }
        gtk::glib::Propagation::Proceed
    });
    let weak_view = Rc::downgrade(view);
    let weak_slot = Rc::downgrade(slot);
    let weak_window = window.downgrade();
    {
        let prepared = prepared.clone();
        let status = status.clone();
        let weak_view = weak_view.clone();
        let weak_slot = weak_slot.clone();
        copy.connect_clicked(move |button| {
            if !button.is_mapped() || !button.is_sensitive() || weak_view.upgrade().is_none()
                || weak_slot.upgrade().is_none_or(|slot| slot.borrow().is_some())
            {
                return;
            }
            // End the borrow before GTK notifies clipboard observers. A
            // reentrant Save or Cancel must still be able to retire the job.
            let payload = prepared.borrow().as_ref()
                .and_then(|(format, result)| {
                    Some((export_format_name(*format), result.clipboard_text().ok()?.to_owned()))
                });
            if let Some((format_name, payload)) = payload {
                button.clipboard().set_text(&payload);
                let message = format!("Copied the redacted {format_name} export. Check for missed secrets before sharing.");
                status.set_text(&message);
                button.announce(&message, gtk::AccessibleAnnouncementPriority::Medium);
            }
        });
    }
    let output = sender.clone();
    let saved = prepared.clone();
    save.connect_clicked(move |button| {
        let (Some(view), Some(slot), Some(window)) = (
            weak_view.upgrade(),
            weak_slot.upgrade(),
            weak_window.upgrade(),
        ) else {
            return;
        };
        if slot.borrow().is_some() || !window.is_visible() {
            return;
        }
        let result = saved.borrow_mut().take();
        if let Some((format, result)) = result {
            button.set_sensitive(false);
            window.close();
            start_snapshot_export(&view, &slot, &output, format, result.snapshot);
        }
    });
    let weak_view = Rc::downgrade(view);
    let weak_slot = Rc::downgrade(slot);
    let weak_window = window.downgrade();
    preview.connect_clicked(move |button| {
        if !button.is_sensitive() || cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let (format, selection) = match read_options() {
            Ok(options) => options,
            Err(message) => {
                status.set_text(message);
                return;
            }
        };
        let Some(view) = weak_view.upgrade() else { return; };
        let Some(permit) = crate::block_view::export_policy::PreviewPermit::try_acquire() else {
            status.set_text("Another preview is still preparing or finishing cancellation. No new snapshot was copied. Retry Prepare when it finishes.");
            return;
        };
        let fields = if summary.is_active() {
            ExportContent::CommandSummary
        } else {
            ExportContent::Full
        };
        let snapshot = match view.selected_export_snapshot(&selection, fields) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                status.set_text(&error.to_string());
                return;
            }
        };
        let count = snapshot.record_count();
        let privacy = if original.is_active() {
            ExportPrivacy::Original
        } else {
            ExportPrivacy::Redacted
        };
        // Accessibility activation can leave a range entry focused. Move
        // focus to the review before disabling the editors so GTK delivers
        // focus-out and keyboard navigation continues from the document.
        text.grab_focus();
        // Save and Copy share this frozen scope until the review closes.
        range.set_sensitive(false);
        summary.set_sensitive(false);
        original.set_sensitive(false);
        button.set_sensitive(false);
        status.set_text("Preparing preview… no file has been written.");
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        #[cfg(test)]
        let test_hook = PREVIEW_TEST_HOOK.with(|slot| slot.borrow_mut().take());
        let cancelled = cancelled.clone();
        if let Err(e) = std::thread::Builder::new().name("export-preview".into()).spawn(move || {
            let _permit = permit;
            #[cfg(test)]
            if let Some(hook) = test_hook { hook(); }
            let result = if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Preview cancelled; no file written."))
            } else {
                snapshot.prepare(privacy, format)
            };
            let _ = tx.send(result);
            // The permit remains held through calculation and result delivery,
            // including when the preview window was closed long ago.
        }) {
            status.set_text(&e.to_string());
            return;
        }
        let weak_window = weak_window.clone();
        let weak_slot = weak_slot.clone();
        let text = text.clone();
        let status = status.clone();
        let save = save.clone();
        let copy = copy.clone();
        let prepared = prepared.clone();
        gtk::glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(window) = weak_window.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if weak_slot.upgrade().is_none() || !window.is_visible() {
                window.destroy();
                return gtk::glib::ControlFlow::Break;
            }
            match rx.try_recv() {
                Ok(Ok(result)) => {
                    let copy_error = result.clipboard_text().err();
                    text.buffer().set_text(&result.display_text());
                    *prepared.borrow_mut() = Some((format, result));
                    let message = if privacy == ExportPrivacy::Original {
                        "ORIGINAL unfiltered text. Review before saving."
                    } else {
                        "Redacted text. Check for missed secrets before saving."
                    };
                    let noun = if count == 1 { "record" } else { "records" };
                    let mut review = format!("{count} {noun} · {message}");
                    if let Some(reason) = copy_error {
                        review.push(' ');
                        review.push_str(reason);
                        copy.set_tooltip_text(Some(reason));
                    }
                    status.set_text(&review);
                    copy.set_sensitive(copy_error.is_none());
                    save.set_sensitive(true);
                }
                Ok(Err(error)) => status.set_text(&error.to_string()),
                Err(std::sync::mpsc::TryRecvError::Empty) => return gtk::glib::ControlFlow::Continue,
                Err(_) => status.set_text("Preview worker stopped. Cancel and retry."),
            }
            gtk::glib::ControlFlow::Break
        });
    });
    *dialogs.borrow_mut() = Some(window.clone());
    window.present();
    // Pane closure also dismisses an idle or completed preview.
    let weak_slot = Rc::downgrade(slot);
    let weak_window = window.downgrade();
    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = weak_window.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        if weak_slot.upgrade().is_none() {
            window.destroy();
            return gtk::glib::ControlFlow::Break;
        }
        if !window.is_visible() {
            return gtk::glib::ControlFlow::Break;
        }
        gtk::glib::ControlFlow::Continue
    });
    Ok(())
}

#[cfg(test)]
fn start_session_export(
    view: &Rc<TermView>,
    slot: &Rc<RefCell<Option<SessionExportJob>>>,
    sender: &relm4::Sender<VteOutput>,
    format: crate::block_view::SessionExportFormat,
) {
    if slot.borrow().is_some() {
        let _ = sender.send(VteOutput::Notice(
            "A session export is already running.".into(),
        ));
        return;
    }
    match view.session_export_snapshot() {
        Ok(snapshot) => start_snapshot_export(view, slot, sender, format, snapshot),
        Err(error) => {
            let _ = sender.send(VteOutput::Notice(export_notice(Err(error))));
        }
    }
}
fn start_snapshot_export(
    view: &Rc<TermView>,
    slot: &Rc<RefCell<Option<SessionExportJob>>>,
    sender: &relm4::Sender<VteOutput>,
    format: crate::block_view::SessionExportFormat,
    snapshot: crate::block_view::export::SessionExportSnapshot,
) {
    if slot.borrow().is_some() {
        return;
    }
    let job = match snapshot.start(format) {
        Ok(job) => job,
        Err(error) => {
            let _ = sender.send(VteOutput::Notice(export_notice(Err(error))));
            return;
        }
    };
    let window = gtk::Window::builder()
        .title("Exporting session")
        .default_width(340)
        .modal(false)
        .build();
    if let Some(parent) = view.widget().root().and_downcast::<gtk::Window>() {
        window.set_transient_for(Some(&parent));
        window.set_destroy_with_parent(true);
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let label = gtk::Label::new(Some("Preparing export…"));
    let progress = gtk::ProgressBar::new();
    let cancel = gtk::Button::with_label("Cancel");
    content.append(&label);
    content.append(&progress);
    content.append(&cancel);
    window.set_child(Some(&content));
    let token = job.cancellation.clone();
    cancel.connect_clicked(move |button| {
        let accepted = token.cancel();
        button.set_sensitive(false);
        button.set_label(if accepted {
            "Cancelling…"
        } else {
            "Finishing…"
        });
    });
    let token = job.cancellation.clone();
    window.connect_close_request(move |_| {
        token.cancel();
        gtk::glib::Propagation::Proceed
    });
    *slot.borrow_mut() = Some(job);
    window.present();
    let weak_slot = Rc::downgrade(slot);
    let output = sender.clone();
    // Strong window reference lasts only until the worker result or pane close.
    gtk::glib::timeout_add_local(Duration::from_millis(50), move || {
        let Some(slot) = weak_slot.upgrade() else {
            window.destroy();
            return gtk::glib::ControlFlow::Break;
        };
        let outcome = {
            let borrowed = slot.borrow();
            let Some(job) = borrowed.as_ref() else {
                window.destroy();
                return gtk::glib::ControlFlow::Break;
            };
            let completed = job.completed.load(std::sync::atomic::Ordering::Relaxed);
            progress.set_fraction(if job.total == 0 {
                1.0
            } else {
                completed as f64 / job.total as f64
            });
            label.set_text(&if completed == job.total {
                "Saving export…".to_string()
            } else {
                format!("Exporting {completed} / {} records…", job.total)
            });
            match job.result.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(std::io::Error::other("export worker stopped")))
                }
            }
        };
        if let Some(result) = outcome {
            slot.borrow_mut().take();
            window.destroy();
            let message = match result {
                Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    "Session export cancelled.".to_string()
                }
                result => export_notice(result),
            };
            let _ = output.send(VteOutput::Notice(message));
            gtk::glib::ControlFlow::Break
        } else {
            gtk::glib::ControlFlow::Continue
        }
    });
    // The callback owns a clone, not this handle.
}

fn record_navigation_notice(result: RecordNavigationResult) -> Option<&'static str> {
    match result {
        RecordNavigationResult::LocationUnavailable => {
            Some("This record has no exact terminal location and no retained output snapshot.")
        }
        RecordNavigationResult::NoMatchingRecord => Some("No matching block."),
        // SnapshotView opens the read-only view instead of reporting anything.
        RecordNavigationResult::Navigated | RecordNavigationResult::SnapshotView { .. } => None,
    }
}

fn report_record_navigation(
    sender: &ComponentSender<BlockTerminal>,
    view: &Rc<TermView>,
    dialog_slot: &Rc<RefCell<Option<relm4::adw::Dialog>>>,
    result: RecordNavigationResult,
) {
    let notice = match result {
        RecordNavigationResult::SnapshotView { record_id } => {
            record_snapshot::present(view, dialog_slot, record_id)
        }
        result => record_navigation_notice(result),
    };
    if let Some(message) = notice {
        let _ = sender.output(VteOutput::Notice(message.to_string()));
    }
}

pub struct BlockTerminal {
    shortcuts: crate::WindowShortcuts,
    view: Option<Rc<TermView>>,
    mode: crate::config::TerminalMode,
    /// Block PTY construction runs synchronously inside Relm4 component init.
    /// Split preparation can inspect this after `launch()` and avoid committing
    /// an error page into the pane tree.
    launch_error: Option<String>,
    terminal_done: Rc<Cell<bool>>,
    config: Rc<RefCell<crate::config::Config>>,
    cross_block_search_dialog: Rc<RefCell<Option<relm4::adw::Dialog>>>,
    /// Pane-lifetime search intent only; never serialized into config or a
    /// restored session.
    cross_block_search_memory: Rc<RefCell<cross_block_search::Memory>>,
    /// The read-only snapshot view opened by record navigation. One slot per
    /// pane, so a second navigation replaces the open view instead of stacking.
    record_snapshot_dialog: Rc<RefCell<Option<relm4::adw::Dialog>>>,
    session_export: Rc<RefCell<Option<SessionExportJob>>>,
    session_export_dialog: Rc<RefCell<Option<gtk::Window>>>,
    /// Last result belongs to the regex currently installed in this pane.
    /// Keeping it backend-side prevents navigation after a compile error from
    /// turning that diagnostic into a misleading `(0, 0)` result.
    search_status: SearchStatus,
    /// Query that produced `search_status`. A card resize/filter/expand can
    /// invalidate VTE's native cursor between Next/Previous actions; retaining
    /// the query lets the adapter rebuild the pass instead of claiming the
    /// still-visible text disappeared.
    search_query: Option<(String, bool, bool)>,
    /// `search_status` came from the live terminal's own search, run while an
    /// alternate-screen app owned the pane, rather than from the blocks.
    search_live: bool,
}

/// Run a Find in the scope the pane has now: the finished blocks, or only the
/// live screen while an alternate-screen app owns the pane and the cards are
/// hidden (see [`FindScope`]). Returns the status and whether it searched the
/// live screen.
fn search_in_scope(
    view: &TermView,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
) -> (SearchStatus, bool) {
    view.clear_unified_navigation_cursor();
    #[cfg(anvil_legacy_renderer)]
    if let Some(terminal) = view
        .legacy_terminal()
        .filter(|_| view.find_scope() == FindScope::LiveScreen)
    {
        // Drops any block hits (and the live terminal's regex) first.
        view.clear_find();
        return (
            super::vte::search_terminal(terminal, query, use_regex, case_sensitive),
            true,
        );
    }
    let pattern = super::search::search_pattern(query, use_regex);
    let status = match validate_block_search_pattern(&pattern, case_sensitive) {
        Ok(_) => block_result_status(
            view.find_in_blocks(query, use_regex, case_sensitive),
            use_regex,
        ),
        Err(error) => {
            view.clear_find();
            SearchStatus::Error(error)
        }
    };
    (status, false)
}

fn validate_block_search_pattern(pattern: &str, case_sensitive: bool) -> Result<(), String> {
    super::search::compile_count_regex(pattern, case_sensitive)?;
    #[cfg(anvil_legacy_renderer)]
    {
        vte4::Regex::for_search(pattern, super::vte::search_pcre2_flags(case_sensitive))
            .map(|_| ())
            .map_err(crate::search::invalid_regex_message)
    }
    #[cfg(not(anvil_legacy_renderer))]
    {
        Ok(())
    }
}

fn progress_status(progress: FindProgress, use_regex: bool) -> SearchStatus {
    if use_regex || progress.capped || progress.scan_limited {
        // Match enumeration uses Rust regex while painting/cursor movement is
        // native PCRE2. Even when both compile their semantics can differ, so
        // never present a regex total as exact.
        SearchStatus::partial_results(progress.current, progress.total)
    } else {
        SearchStatus::results(progress.current, progress.total)
    }
}

fn block_result_status(result: FindSearchResult, use_regex: bool) -> SearchStatus {
    match result {
        FindSearchResult::NoMatches => SearchStatus::results(0, 0),
        FindSearchResult::InvalidRegex => SearchStatus::Error("Invalid regex".to_string()),
        FindSearchResult::ScanLimit => SearchStatus::partial_results(0, 0),
        FindSearchResult::Matches(progress) => progress_status(progress, use_regex),
    }
}

/// What a Find Next/Previous does, given where the last search ran and the
/// pane's scope now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindStep {
    /// Step the live screen's native search.
    Native,
    /// Search again in the pane's current scope: the scope changed under a
    /// Find left open, or it had nothing to step through when an
    /// alternate-screen app took the pane over.
    Rescope,
    /// Step the block hits.
    Blocks,
}

fn find_step(search_live: bool, live_now: bool, block_hits: bool, has_query: bool) -> FindStep {
    match (search_live, live_now) {
        (true, true) => FindStep::Native,
        (true, false) => FindStep::Rescope,
        // No block hits to step (none found, an error, idle): stepping them
        // would do nothing, so a query left open searches the app's screen.
        (false, true) if !block_hits && has_query => FindStep::Rescope,
        (false, _) => FindStep::Blocks,
    }
}

fn block_navigation_status(
    previous: &SearchStatus,
    result: FindNavigationResult,
    query: Option<&(String, bool, bool)>,
) -> SearchStatus {
    match result {
        FindNavigationResult::Progress(progress) => {
            // A literal search can finish counting on a later navigation key.
            // Only the query's regex mode survives a complete new pass.
            progress_status(progress, query.is_some_and(|(_, use_regex, _)| *use_regex))
        }
        FindNavigationResult::Invalidated => SearchStatus::results(0, 0),
        FindNavigationResult::Inactive => previous.clone(),
    }
}

impl BlockTerminal {
    pub(crate) fn mode(&self) -> crate::config::TerminalMode {
        self.mode
    }

    pub(crate) fn term_view(&self) -> Option<Rc<TermView>> {
        self.view.clone()
    }

    pub(crate) fn launch_error(&self) -> Option<&str> {
        self.launch_error.as_deref()
    }

    fn terminate_once(&self) {
        if !self.terminal_done.replace(true) {
            if let Some(view) = self.view.as_ref() {
                view.kill();
            }
        }
    }

    pub(crate) fn can_accept_agent_command(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.can_accept_agent_command())
    }

    pub(crate) fn command_prompt_status(&self) -> crate::block_view::CommandPromptStatus {
        self.view.as_ref().map_or(
            crate::block_view::CommandPromptStatus::ShellIntegrationUnavailable,
            |view| view.command_prompt_status(),
        )
    }

    pub(crate) fn agent_command_prompt_status(&self) -> crate::block_view::CommandPromptStatus {
        self.view.as_ref().map_or(
            crate::block_view::CommandPromptStatus::ShellIntegrationUnavailable,
            |view| view.agent_command_prompt_status(),
        )
    }

    pub(crate) fn selected_block_context(
        &self,
        max_output_lines: usize,
    ) -> Option<crate::ai::BlockContext> {
        self.view
            .as_ref()
            .and_then(|view| view.selected_block_context(max_output_lines))
    }

    pub(crate) fn selected_block_agent_evidence(
        &self,
        max_output_lines: usize,
    ) -> Option<crate::block_view::BlockAgentEvidence> {
        self.view
            .as_ref()
            .and_then(|view| view.selected_block_agent_evidence(max_output_lines))
    }

    pub(crate) fn insert_inline_notice(&self, widget: &gtk::Widget) -> bool {
        let Some(view) = self.view.as_ref() else {
            return false;
        };
        view.insert_inline_notice(widget)
    }

    pub(crate) fn supports_inline_notices(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.supports_inline_notices())
    }

    pub(crate) fn remove_inline_notice(&self, widget: &gtk::Widget) {
        if let Some(view) = self.view.as_ref() {
            view.remove_inline_notice(widget);
        }
    }

    pub(crate) fn try_insert_agent_command(&self, command: &str) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.try_insert_agent_command(command))
    }

    pub(crate) fn try_run_review_command(&self, command: &str) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.try_run_review_command(command))
    }

    /// Grid size (cols, rows) of the live VTE; `None` when the PTY failed to
    /// start and there is no view.
    pub(crate) fn grid_size(&self) -> Option<(i64, i64)> {
        self.view.as_ref().map(|view| view.grid_size())
    }

    pub(crate) fn debug_info(&self) -> crate::block_view::DebugInfo {
        self.view.as_ref().map_or_else(
            || {
                vec![(
                    "PTY",
                    vec![("Status".to_string(), "failed to start".to_string())],
                )]
            },
            |view| view.debug_info(),
        )
    }
}

fn launch_error_widget(error: &std::io::Error) -> gtk::Widget {
    let status = gtk::Box::new(gtk::Orientation::Vertical, 8);
    status.set_hexpand(true);
    status.set_vexpand(true);
    status.set_halign(gtk::Align::Center);
    status.set_valign(gtk::Align::Center);
    status.set_margin_start(24);
    status.set_margin_end(24);
    status.set_margin_top(24);
    status.set_margin_bottom(24);

    let title = gtk::Label::new(Some("Terminal failed to start"));
    title.add_css_class("title-2");
    let detail = gtk::Label::new(Some(&error.to_string()));
    detail.set_wrap(true);
    detail.set_selectable(true);
    detail.add_css_class("dim-label");
    let hint = gtk::Label::new(Some(
        "Check the configured shell, remote command, or host bridge; then close this pane and try again.",
    ));
    hint.set_wrap(true);

    status.append(&title);
    status.append(&detail);
    status.append(&hint);
    status.upcast()
}

fn connect_root_focus(root: &gtk::Widget, sender: &ComponentSender<BlockTerminal>) {
    // Track focus at the component root so both the live terminal and a launch
    // error page update the owning split before pane-scoped actions.
    let focus = gtk::EventControllerFocus::new();
    focus.connect_enter({
        let sender = sender.clone();
        move |_| {
            let _ = sender.output(VteOutput::Focused);
        }
    });
    root.add_controller(focus);
    let click = gtk::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    click.connect_pressed({
        let sender = sender.clone();
        move |_, _, _, _| {
            let _ = sender.output(VteOutput::Focused);
        }
    });
    root.add_controller(click);
}

fn connect_view_outputs(
    view: &Rc<TermView>,
    sender: &ComponentSender<BlockTerminal>,
    terminal_done: &Rc<Cell<bool>>,
) {
    view.connect_workspace_action({
        let sender = sender.clone();
        move |action| {
            let _ = sender.output(match action {
                crate::keybindings::Action::ToggleSearch => VteOutput::FindRequested,
                crate::keybindings::Action::ToggleCommandPalette => {
                    VteOutput::CommandPaletteRequested
                }
                _ => return,
            });
        }
    });
    view.connect_cwd_changed({
        let sender = sender.clone();
        move |cwd, external| {
            let _ = sender.output(VteOutput::CwdChanged {
                path: cwd.to_string(),
                external,
            });
        }
    });
    view.connect_remote_session_id({
        let sender = sender.clone();
        move |id| {
            let _ = sender.output(VteOutput::RemoteSessionId(id.to_string()));
        }
    });
    view.connect_exited({
        let sender = sender.clone();
        let terminal_done = terminal_done.clone();
        move |status| {
            terminal_done.set(true);
            if let Some(notice) = status.tail.notice() {
                let _ = sender.output(VteOutput::Notice(notice.to_owned()));
            }
            let _ = sender.output(VteOutput::Exited(status.code));
        }
    });
    view.connect_bell({
        let sender = sender.clone();
        move || {
            let _ = sender.output(VteOutput::Bell);
        }
    });
    view.connect_title_changed({
        let sender = sender.clone();
        move |title| {
            let _ = sender.output(VteOutput::TitleChanged(title.to_string()));
        }
    });
    // A live block can repaint many times a second (spinners/progress bars).
    // Coalesce those repaints before they enter Relm4's application queue.
    let activity_pending = Rc::new(Cell::new(false));
    view.connect_activity({
        let sender = sender.clone();
        let activity_pending = activity_pending.clone();
        move || {
            if activity_pending.replace(true) {
                return;
            }
            let _ = sender.output(VteOutput::Activity);
            let activity_pending = activity_pending.clone();
            gtk::glib::timeout_add_local_once(Duration::from_millis(100), move || {
                activity_pending.set(false);
            });
        }
    });
    view.connect_agent_execution_lost({
        let sender = sender.clone();
        move |execution, reason| {
            log::warn!("Agent execution lost terminal correlation: {reason}");
            let _ = sender.output(VteOutput::AgentExecutionStartFailed { execution });
        }
    });
    let supports_correction_output = view.supports_inline_notices();
    view.connect_block_finished_with_output_if(
        move |agent_execution| supports_correction_output || agent_execution.is_some(),
        {
            let sender = sender.clone();
            move |command,
                  exit_code,
                  completion_provenance,
                  output_sample,
                  agent_execution,
                  duration_ms| {
                let _ = sender.output(command_finished_output(exit_code));
                let (exit_code, unknown_note) =
                    crate::block_view::exit_code_for_shared_surface(exit_code);
                let output_sample = match (unknown_note, output_sample) {
                    (Some(note), Some(output)) => Some(format!("{note}\n{output}")),
                    (Some(note), None) => Some(note.to_string()),
                    (None, output) => output,
                };
                let _ = sender.output(VteOutput::BlockFinished {
                    command,
                    // The agent transcript still speaks one i32; -1 plus the
                    // note above is explicitly unknown, never fabricated 0.
                    exit_code,
                    completion_provenance,
                    output_sample: output_sample.unwrap_or_default(),
                    agent_execution,
                    duration_ms,
                });
            }
        },
    );
    view.connect_ask_ai_about_block({
        let sender = sender.clone();
        move |context, intent| {
            let _ = sender.output(VteOutput::AskAiAboutBlock(context, intent));
        }
    });
    view.connect_fix_block_with_agent({
        let sender = sender.clone();
        move || {
            let _ = sender.output(VteOutput::FixBlockWithAgent);
        }
    });
    view.connect_delete_selected_blocks({
        let sender = sender.clone();
        move || {
            sender.input(VteInput::DeleteSelectedBlocks);
        }
    });
}

impl Component for BlockTerminal {
    type Init = VteInit;
    type Input = VteInput;
    type Output = VteOutput;
    type CommandOutput = ();
    type Root = gtk::Widget;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0).upcast()
    }

    fn init(
        init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let config = init.config.clone();
        let terminal_done = Rc::new(Cell::new(false));
        connect_root_focus(&root, &sender);
        let view = {
            let config = config.borrow();
            TermView::new(
                &config,
                &init.mode,
                init.shell_argv.as_ref().as_slice(),
                init.working_directory.as_deref(),
                init.working_directory_external,
                init.session_id.as_deref(),
                init.history,
                &init.cwd_token,
                init.initial_commands.as_slice(),
                &init.env_extra,
            )
        }
        .map(Rc::new);

        let mut launch_error = None;
        let view = match view {
            Ok(view) => {
                crate::local_preview::register_owner(&view);
                view.arm_completed_history_checkpoint();
                init.probe.shell_pid.set(view.pid_i32());
                init.probe.pty_fd.set(view.pty_fd_i32());
                connect_view_outputs(&view, &sender, &terminal_done);
                if init.working_directory_external {
                    let sender = sender.clone();
                    view.connect_first_pty_output(move || {
                        let _ = sender.output(VteOutput::Activity);
                    });
                }
                // Needs the `Rc` the component holds: the menu's items call
                // back into the view, and the gesture lives on a widget the
                // view itself owns.
                TermView::install_canvas_context_menu(&view);
                TermView::install_unified_navigation(&view, {
                    let sender = sender.clone();
                    move |action| match action {
                        crate::keybindings::Action::PreviousCommand => {
                            sender.input(VteInput::PreviousCommand)
                        }
                        crate::keybindings::Action::NextCommand => {
                            sender.input(VteInput::NextCommand)
                        }
                        crate::keybindings::Action::ReturnToLive => {
                            sender.input(VteInput::ReturnToLive)
                        }
                        crate::keybindings::Action::CopyCurrentCommand => {
                            sender.input(VteInput::CopyCurrentCommand)
                        }
                        crate::keybindings::Action::CompareCommandOutput => {
                            sender.input(VteInput::CompareCommandOutput)
                        }
                        crate::keybindings::Action::CrossBlockSearch => {
                            sender.input(VteInput::CrossBlockSearch)
                        }
                        crate::keybindings::Action::ToggleSearch => {
                            let _ = sender.output(VteOutput::FindRequested);
                        }
                        _ => {}
                    }
                });
                // The live card had no Ctrl+click at all: a running command's
                // URLs and claude's OSC 8 links underlined on hover and did
                // nothing. The handler denies every other click, so selection,
                // click-to-move and a program's mouse reporting are untouched.
                #[cfg(anvil_legacy_renderer)]
                if let Some(terminal) = view.legacy_terminal() {
                    super::legacy_view::setup_terminal_click_handler(terminal);
                }
                TermView::arm_shell_integration_notice(&view, init.shell_argv.as_ref());
                if let Some(container) = root.downcast_ref::<gtk::Box>() {
                    container.append(&view.widget());
                }
                Some(view)
            }
            Err(error) => {
                terminal_done.set(true);
                log::error!("Block terminal failed to start: {error}");
                launch_error = Some(error.to_string());
                root.set_focusable(true);
                root.set_focus_on_click(true);
                if let Some(container) = root.downcast_ref::<gtk::Box>() {
                    container.append(&launch_error_widget(&error));
                }
                let sender = sender.clone();
                gtk::glib::idle_add_local_once(move || {
                    let _ = sender.output(VteOutput::LaunchFailed(
                        "Terminal failed to start; check the shell, remote command, or host bridge."
                            .to_string(),
                    ));
                });
                None
            }
        };

        let model = BlockTerminal {
            shortcuts: init.shortcuts,
            view,
            mode: init.mode,
            launch_error,
            terminal_done,
            config,
            cross_block_search_dialog: Rc::new(RefCell::new(None)),
            cross_block_search_memory: Rc::new(RefCell::new(Default::default())),
            record_snapshot_dialog: Rc::new(RefCell::new(None)),
            session_export: Rc::new(RefCell::new(None)),
            session_export_dialog: Rc::new(RefCell::new(None)),
            search_status: SearchStatus::Idle,
            search_query: None,
            search_live: false,
        };
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: Self::Input, sender: ComponentSender<Self>, root: &Self::Root) {
        if self.view.is_none() {
            if matches!(&msg, VteInput::GrabFocus) {
                root.grab_focus();
            }
            if let VteInput::RunAgentCommand { execution, .. } = &msg {
                let _ = sender.output(VteOutput::AgentExecutionStartFailed {
                    execution: *execution,
                });
            }
            match &msg {
                VteInput::SearchSet(..) | VteInput::SearchNext | VteInput::SearchPrev => {
                    self.search_status =
                        SearchStatus::Error("Terminal is unavailable.".to_string());
                    let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
                }
                VteInput::SearchClear => {
                    self.search_status = SearchStatus::Idle;
                    self.search_query = None;
                    let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
                }
                _ => {}
            }
            return;
        }
        let snapshot_dialog = self.record_snapshot_dialog.clone();
        let Some(view) = self.view.as_ref() else {
            return;
        };
        match msg {
            VteInput::WriteInput(data) => view.write_input(&data),
            VteInput::InsertReviewText(data) => {
                crate::enter_ownership::claim_held();
                view.write_input(&data);
            }
            VteInput::PasteText(text) => {
                crate::enter_ownership::claim_held();
                view.paste_text(&text);
            }
            VteInput::RunAgentCommand { execution, command } => {
                if !view.try_run_agent_command(execution, &command) {
                    let _ = sender.output(VteOutput::AgentExecutionStartFailed { execution });
                }
            }
            VteInput::Resize(cols, rows) => view.resize(cols, rows),
            VteInput::GrabFocus => view.grab_focus(),
            VteInput::Copy => {
                if let Some(message) = super::copy_empty_notice(view.copy_to_clipboard()) {
                    let _ = sender.output(VteOutput::Notice(message.to_string()));
                }
            }
            VteInput::CopyOutputOnly => {
                if let Some(message) =
                    super::copy_empty_notice(view.copy_to_clipboard_with_modifier(true))
                {
                    let _ = sender.output(VteOutput::Notice(message.to_string()));
                }
            }
            VteInput::Paste => view.paste_from_clipboard(),
            VteInput::SetFontScale(scale) => view.set_font_scale(scale),
            VteInput::SetFont(desc) => view.set_font(&desc),
            VteInput::SetScrollback(lines) => view.set_scrollback_lines(lines),
            VteInput::ScrollLines(lines) => view.scroll_lines(lines),
            VteInput::ApplyTheme => view.apply_theme(),
            VteInput::SyncConfig => view.reload_config(&self.config.borrow()),
            VteInput::Kill => self.terminate_once(),
            VteInput::FilterFailedBlocks => report_record_navigation(
                &sender,
                view,
                &snapshot_dialog,
                view.apply_failed_filter(),
            ),
            VteInput::FilterSlowBlocks => {
                report_record_navigation(&sender, view, &snapshot_dialog, view.apply_slow_filter())
            }
            VteInput::FilterPinnedBlocks => view.apply_pinned_filter(),
            VteInput::ClearBlockFilter => view.clear_block_filter(),
            VteInput::SelectAllBlocks => view.select_all_blocks(),
            VteInput::ClearBlocks => {
                let cleared = view.clear_blocks();
                if cleared > 0 {
                    let plural = if cleared == 1 { "" } else { "s" };
                    // The recovery is one button, not a palette search: an
                    // accidental Ctrl+Shift+K is exactly the moment nobody wants
                    // to go looking for the name of the action that undoes it.
                    let _ = sender.output(VteOutput::NoticeWithUndo {
                        message: format!("Cleared {cleared} block{plural}."),
                        button: "Undo".to_string(),
                        undo: crate::terminal::NoticeUndo::ClearBlocks,
                    });
                } else if view.is_unified() {
                    let _ = sender.output(VteOutput::Notice(
                        "Use the shell's clear command in Unified mode.".to_string(),
                    ));
                }
            }
            VteInput::UndoClearBlocks => {
                let restored = view.undo_clear_blocks();
                let message = if restored > 0 {
                    let plural = if restored == 1 { "" } else { "s" };
                    format!("Restored {restored} cleared block{plural}.")
                } else {
                    "No cleared blocks to restore.".to_string()
                };
                let _ = sender.output(VteOutput::Notice(message));
            }
            VteInput::DeleteSelectedBlocks => {
                let deleted = view.delete_selected_blocks();
                if deleted > 0 {
                    let plural = if deleted == 1 { "" } else { "s" };
                    let _ = sender.output(VteOutput::NoticeWithUndo {
                        message: format!("Deleted {deleted} block{plural}."),
                        button: "Undo".to_string(),
                        undo: crate::terminal::NoticeUndo::ClearBlocks,
                    });
                } else if view.is_unified() {
                    let _ = sender.output(VteOutput::Notice(
                        "Unified mode has no command cards to delete.".to_string(),
                    ));
                } else {
                    let _ = sender.output(VteOutput::Notice(
                        "Select one or more finished blocks first.".to_string(),
                    ));
                }
            }
            VteInput::CollapseAllBlocks | VteInput::ExpandAllBlocks => {
                let collapse = matches!(msg, VteInput::CollapseAllBlocks);
                let folded = view.set_all_blocks_collapsed(collapse);
                let _ = sender.output(VteOutput::Notice(fold_all_notice(collapse, folded)));
            }
            VteInput::CollapseSelectedBlocks | VteInput::ExpandSelectedBlocks => {
                let collapse = matches!(msg, VteInput::CollapseSelectedBlocks);
                let result = view.set_selected_blocks_collapsed(collapse);
                let _ = sender.output(VteOutput::Notice(result.notice(collapse)));
            }
            VteInput::ToggleBlockCollapsed => {
                if let Some(message) =
                    toggle_collapsed_notice(view.toggle_selected_block_collapsed())
                {
                    let _ = sender.output(VteOutput::Notice(message.to_string()));
                }
            }
            VteInput::ReinputSelectedCommands => {
                if let Some(message) = view.reinput_selected_commands() {
                    let _ = sender.output(VteOutput::Notice(message.to_string()));
                }
            }
            VteInput::JumpToPrevPinned => {
                report_record_navigation(&sender, view, &snapshot_dialog, view.jump_to_pinned(-1))
            }
            VteInput::JumpToNextPinned => {
                report_record_navigation(&sender, view, &snapshot_dialog, view.jump_to_pinned(1))
            }
            VteInput::JumpToPrevFailed => {
                report_record_navigation(&sender, view, &snapshot_dialog, view.jump_to_failed(-1))
            }
            VteInput::JumpToNextFailed => {
                report_record_navigation(&sender, view, &snapshot_dialog, view.jump_to_failed(1))
            }
            VteInput::PreviousCommand | VteInput::NextCommand => {
                match view.navigate_unified_command(matches!(msg, VteInput::PreviousCommand)) {
                    Ok(result) => report_record_navigation(&sender, view, &snapshot_dialog, result),
                    Err(message) => {
                        let _ = sender.output(VteOutput::Notice(message.into()));
                    }
                }
            }
            VteInput::ReturnToLive => {
                if let Err(message) = view.return_to_live() {
                    let _ = sender.output(VteOutput::Notice(message.into()));
                }
            }
            VteInput::CopyCurrentCommand => {
                let message = view
                    .copy_current_unified_command()
                    .map_or_else(|message| message, |_| "Copied the current command.");
                let _ = sender.output(VteOutput::Notice(message.into()));
            }
            VteInput::CompareCommandOutput => {
                if let Err(message) = view.compare_command_output() {
                    let _ = sender.output(VteOutput::Notice(message.into()));
                }
            }
            VteInput::ExportSessionMarkdown | VteInput::ExportSessionJson => {
                let format = if matches!(msg, VteInput::ExportSessionJson) {
                    crate::block_view::SessionExportFormat::Json
                } else {
                    crate::block_view::SessionExportFormat::Markdown
                };
                if let Err(message) = preview_session_export(
                    view,
                    &self.session_export,
                    &self.session_export_dialog,
                    sender.output_sender(),
                    ExportReview::Session(format),
                ) {
                    let _ = sender.output(VteOutput::Notice(message.into()));
                }
            }
            VteInput::SearchSet(query, use_regex, case_sensitive) => {
                self.search_status = if let Some(status) =
                    crate::search::oversize_query_status(&query)
                {
                    // Do not retain the oversized query: an invalidated Find
                    // rebuilds from `search_query` and must not re-scan with it.
                    self.search_query = None;
                    self.search_live = false;
                    view.clear_find();
                    status
                } else {
                    let (status, live) = search_in_scope(view, &query, use_regex, case_sensitive);
                    self.search_query = Some((query, use_regex, case_sensitive));
                    self.search_live = live;
                    status
                };
                let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
            }
            VteInput::SearchRepaintAfterReveal => {
                #[cfg(anvil_shared_terminal)]
                if let Some(((_, use_regex, _), progress)) = self
                    .search_query
                    .as_ref()
                    .zip(view.repaint_remounted_find())
                {
                    self.search_status = progress_status(progress, *use_regex);
                    let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
                }
            }
            VteInput::SearchNext | VteInput::SearchPrev => {
                view.clear_unified_navigation_cursor();
                let step: isize = if matches!(msg, VteInput::SearchNext) {
                    1
                } else {
                    -1
                };
                let live_now = view.find_scope() == FindScope::LiveScreen
                    && !view.uses_shared_active_terminal();
                let active = matches!(
                    self.search_status,
                    SearchStatus::Results { total, .. } if total > 0
                );
                let plan = find_step(
                    self.search_live,
                    live_now,
                    active,
                    self.search_query.is_some(),
                );
                if plan == FindStep::Native {
                    #[cfg(anvil_legacy_renderer)]
                    {
                        // The alternate-screen app's screen, searched natively.
                        let found = view.legacy_terminal().is_some_and(|terminal| {
                            if step > 0 {
                                terminal.search_find_next()
                            } else {
                                terminal.search_find_previous()
                            }
                        });
                        self.search_status = self.search_status.stepped(step, found);
                    }
                    #[cfg(not(anvil_legacy_renderer))]
                    unreachable!("shared search cannot select a native VTE cursor");
                } else if plan == FindStep::Rescope {
                    // The app left and the blocks are back, or it arrived while
                    // the blocks had nothing to step: search the pane's scope.
                    self.search_status = self.search_query.as_ref().map_or_else(
                        || SearchStatus::results(0, 0),
                        |(query, use_regex, case_sensitive)| {
                            let (status, live) =
                                search_in_scope(view, query, *use_regex, *case_sensitive);
                            self.search_live = live;
                            status
                        },
                    );
                } else {
                    // Even an old zero-hit result can be invalidated by new
                    // output. Ask the view before deciding to keep its count.
                    let result = if step > 0 {
                        view.find_next()
                    } else {
                        view.find_prev()
                    };
                    self.search_status = if result == FindNavigationResult::Invalidated {
                        // Rebuilt in whatever scope the pane has now, so a
                        // Find left open when an alternate-screen app took
                        // over moves to its screen.
                        self.search_query.as_ref().map_or_else(
                            || SearchStatus::results(0, 0),
                            |(query, use_regex, case_sensitive)| {
                                let (status, live) =
                                    search_in_scope(view, query, *use_regex, *case_sensitive);
                                self.search_live = live;
                                status
                            },
                        )
                    } else {
                        block_navigation_status(
                            &self.search_status,
                            result,
                            self.search_query.as_ref(),
                        )
                    };
                }
                let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
            }
            VteInput::SearchClear => {
                // Clears the live terminal's native search too.
                view.clear_find();
                self.search_status = SearchStatus::Idle;
                self.search_query = None;
                self.search_live = false;
                let _ = sender.output(VteOutput::SearchStatus(self.search_status.clone()));
            }
            VteInput::CrossBlockSearch => cross_block_search::toggle(
                view.clone(),
                self.cross_block_search_dialog.clone(),
                snapshot_dialog,
                self.cross_block_search_memory.clone(),
                self.shortcuts.clone(),
                search_export_handler(
                    view,
                    &self.session_export,
                    &self.session_export_dialog,
                    sender.output_sender(),
                ),
            ),
            VteInput::AskAiAboutSelectedBlock => {
                if let Some(context) = view.selected_block_context(80) {
                    let _ = sender.output(VteOutput::AskAiAboutBlock(
                        context,
                        crate::ai::BlockAiIntent::Ask,
                    ));
                } else {
                    let _ =
                        sender.output(VteOutput::Notice(super::ask_ai_empty_notice().to_string()));
                }
            }
        }
    }

    fn shutdown(&mut self, _widgets: &mut Self::Widgets, _output: relm4::Sender<Self::Output>) {
        self.session_export.borrow_mut().take();
        if let Some(window) = self.session_export_dialog.borrow_mut().take() {
            window.destroy();
        }
        self.terminate_once();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        block_navigation_status, block_result_status, command_finished_output, find_step,
        fold_all_notice, record_navigation_notice, toggle_collapsed_notice,
        validate_block_search_pattern, FindNavigationResult, FindProgress, FindSearchResult,
        FindStep, RecordNavigationResult, VteOutput,
    };
    use crate::search::SearchStatus;

    #[test]
    #[ignore = "requires GTK display; registered in test-gtk-display.sh"]
    fn session_export_preview_cancel_and_explicit_original_are_safe() {
        use crate::block_view::export_policy::{PreviewPermit, SearchResults, SEARCH_RESULT_LIMIT};
        use gtk::prelude::*;
        use relm4::gtk;
        use std::{
            cell::RefCell,
            rc::Rc,
            time::{Duration, Instant},
        };
        fn pump() {
            let context = gtk::glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        fn wait(check: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !check() {
                assert!(Instant::now() < end, "A06 native condition timed out");
                pump();
            }
        }
        fn children(window: &gtk::Window) -> Vec<gtk::Widget> {
            fn direct(parent: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> {
                std::iter::successors(parent.first_child(), gtk::prelude::WidgetExt::next_sibling)
            }
            let content = window.child().unwrap();
            let options = content
                .first_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap()
                .child()
                .and_downcast::<gtk::Viewport>()
                .unwrap()
                .child()
                .unwrap();
            fn collect_options(parent: &gtk::Widget, controls: &mut Vec<gtk::Widget>) {
                for widget in direct(parent) {
                    if widget.is::<gtk::Box>() {
                        collect_options(&widget, controls);
                    } else {
                        controls.push(widget);
                    }
                }
            }
            let mut controls = Vec::new();
            collect_options(&options, &mut controls);
            controls.extend(direct(&content).skip(1));
            controls
        }
        fn button(window: &gtk::Window, label: &str) -> gtk::Button {
            fn find(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    return (button.label().as_deref() == Some(label)).then(|| button.clone());
                }
                let mut child = widget.first_child();
                while let Some(widget) = child {
                    if let Some(button) = find(&widget, label) {
                        return Some(button);
                    }
                    child = widget.next_sibling();
                }
                None
            }
            find(window.upcast_ref(), label).unwrap_or_else(|| panic!("missing {label}"))
        }
        fn option(window: &gtk::Window, label: &str) -> gtk::CheckButton {
            children(window)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
                .find(|b| b.label().is_some_and(|text| text.starts_with(label)))
                .unwrap()
        }
        fn original(window: &gtk::Window) -> gtk::CheckButton {
            option(window, "Export ORIGINAL")
        }
        fn visible_preview(window: &gtk::Window) -> String {
            let scroll = children(window)
                .into_iter()
                .find_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
                .unwrap();
            let text = scroll.child().unwrap().downcast::<gtk::TextView>().unwrap();
            let buffer = text.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string()
        }
        fn assert_content(text: &str, unfiltered: bool) {
            assert!(text.contains("SAFE_NATIVE_EXPORT_MARKER"));
            for secret in [
                "fixture-native-prompt",
                "fixture-native-command",
                "fixture-native-markup",
                "fixture-native-output",
                "fixture-native-directory",
            ] {
                assert_eq!(
                    text.contains(secret),
                    unfiltered,
                    "unexpected privacy for {secret}: {text}"
                );
            }
        }
        crate::child_env::capture_inherited_environment().unwrap();
        gtk::init().unwrap();
        let view = crate::block_view::organism_settings_test_view();
        crate::block_view::export::seed_preview_fixture(&view);
        let source_before = view.export_session_json();
        assert_content(&source_before, true);
        let parent = gtk::Window::builder().child(&view.widget()).build();
        parent.present();
        let slot = Rc::new(RefCell::new(None));
        let dialogs = Rc::new(RefCell::new(None));
        let (sender, _received) = relm4::channel();
        use crate::block_view::SessionExportFormat;
        const COPY_LABEL: &str = "_Copy redacted export";
        let open_format = |format| {
            super::preview_session_export(
                &view,
                &slot,
                &dialogs,
                &sender,
                super::ExportReview::Session(format),
            )
            .unwrap();
            dialogs.borrow().as_ref().unwrap().clone()
        };
        let open = || open_format(SessionExportFormat::Json);
        let clipboard = || {
            gtk::glib::MainContext::default()
                .block_on(parent.clipboard().read_text_future())
                .unwrap()
                .unwrap()
        };
        let directory = gtk::glib::user_data_dir().join("anvil/exports");
        let files = || {
            std::fs::read_dir(&directory)
                .map(|entries| {
                    entries
                        .map(|e| e.unwrap().path())
                        .collect::<std::collections::BTreeSet<_>>()
                })
                .unwrap_or_default()
        };
        let before = files();
        // Cancel before preparation. Repeated open must reuse the same window.
        let window = open();
        assert_eq!(open(), window);
        assert!(!original(&window).is_active());
        let stale_save = button(&window, "Save reviewed export");
        assert!(!stale_save.is_sensitive());
        let disabled_copy = button(&window, COPY_LABEL);
        assert!(!disabled_copy.is_sensitive());
        for action in [&disabled_copy, &stale_save] {
            assert!(!action.parent().unwrap().is_focusable());
            assert!(!action.parent().unwrap().is_sensitive());
        }
        parent.clipboard().set_text("preserve");
        disabled_copy.emit_clicked();
        assert_eq!(clipboard().as_str(), "preserve");
        window.close();
        wait(|| dialogs.borrow().is_none());
        stale_save.emit_clicked();
        assert_eq!(files(), before);

        // Hold the actual worker after admission, before CPU preparation. Cancel
        // cannot free its permit or allow a second captured snapshot/worker.
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        super::PREVIEW_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                entered.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            }))
        });
        let window = open();
        let stale_save = button(&window, "Save reviewed export");
        button(&window, "Prepare redacted/original preview").emit_clicked();
        wait(|| entered_rx.try_recv().is_ok());
        assert!(PreviewPermit::is_running());
        assert!(!original(&window).is_sensitive());
        window.close();
        wait(|| dialogs.borrow().is_none());
        stale_save.emit_clicked();
        let busy = open();
        button(&busy, "Prepare redacted/original preview").emit_clicked();
        assert!(children(&busy)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .any(|label| label.text().contains("finishing cancellation")));
        assert!(original(&busy).is_sensitive());
        assert!(!button(&busy, "Save reviewed export").is_sensitive());
        assert!(PreviewPermit::is_running());
        assert_eq!(files(), before);
        busy.close();
        wait(|| dialogs.borrow().is_none());
        release.send(()).unwrap();
        wait(|| !PreviewPermit::is_running());
        for _ in 0..25 {
            pump();
        }
        stale_save.emit_clicked();
        assert_eq!(files(), before);
        assert!(slot.borrow().is_none());
        assert_eq!(view.export_session_json(), source_before);

        // A complete redacted document can be copied without publishing a file.
        // Cancel must invalidate both actions, including late clicked signals.
        let window = open();
        button(&window, "Prepare redacted/original preview").emit_clicked();
        let stale_save = button(&window, "Save reviewed export");
        wait(|| stale_save.is_sensitive());
        let preview = visible_preview(&window);
        assert_content(&preview, false);
        let copy = button(&window, COPY_LABEL);
        wait(|| copy.is_mapped() && copy.is_sensitive());
        assert!(gtk::prelude::WidgetExt::activate(&copy));
        assert_eq!(clipboard().as_str(), preview);
        assert!(window.is_visible() && stale_save.is_sensitive());
        assert_eq!(files(), before);
        parent.clipboard().set_text("preserve");
        let cancel = button(&window, "Cancel (write nothing)");
        assert!(gtk::prelude::WidgetExt::activate(&cancel));
        copy.emit_clicked();
        assert_eq!(clipboard().as_str(), "preserve");
        stale_save.emit_clicked();
        assert!(slot.borrow().is_none());
        wait(|| dialogs.borrow().is_none());
        assert_eq!(files(), before);
        assert_eq!(view.export_session_json(), source_before);

        let window = open_format(SessionExportFormat::Markdown);
        button(&window, "Prepare redacted/original preview").emit_clicked();
        let copy = button(&window, COPY_LABEL);
        wait(|| copy.is_mapped() && copy.is_sensitive());
        let preview = visible_preview(&window);
        assert!(preview.starts_with("# Terminal Session Export"));
        assert_content(&preview, false);
        assert!(copy.mnemonic_activate(false));
        assert_eq!(clipboard().as_str(), preview);
        window.close();
        wait(|| dialogs.borrow().is_none());
        assert_eq!(files(), before);

        // An empty bookmark set must never silently expand to all records,
        // even when a bookmark is added before Prepare.
        let window = open();
        let mode = children(&window)
            .into_iter()
            .find_map(|w| w.downcast::<gtk::DropDown>().ok())
            .unwrap();
        mode.set_selected(5);
        assert_eq!(view.set_record_bookmarked(9001, true), Some(true));
        button(&window, "Prepare redacted/original preview").emit_clicked();
        assert!(children(&window)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .any(|label| label.text().contains("No bookmarks")));
        assert!(!button(&window, "Save reviewed export").is_sensitive());
        assert!(visible_preview(&window).is_empty());
        window.close();
        wait(|| dialogs.borrow().is_none());
        assert_eq!(files(), before);

        // Compare the visible preview to the exact owner-only file across
        // ID, timestamp, failure, bookmark, exit and duration ranges.
        for (range, unfiltered) in [
            (1, false),
            (2, true),
            (4, false),
            (5, false),
            (6, false),
            (7, false),
            (8, false),
            (9, false),
        ] {
            wait(|| !PreviewPermit::is_running());
            let before_save = files();
            let window = open();
            assert!(!original(&window).is_active());
            original(&window).set_active(unfiltered);
            let mode = children(&window)
                .into_iter()
                .find_map(|w| w.downcast::<gtk::DropDown>().ok())
                .unwrap();
            let entries: Vec<_> = children(&window)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Entry>().ok())
                .collect();
            assert!(entries
                .iter()
                .all(|entry| !gtk::prelude::WidgetExt::is_visible(entry)));
            if range == 1 || range == 2 {
                // The old GTK limits could leave a valid 9001 or 100 prefix.
                // Even a one-character overflow must stop before preparation.
                mode.set_selected(range);
                entries[0].set_text(&format!("{:>25000} ,9002", "9001"));
                entries[1].set_text("100");
                entries[2].set_text("0000000000000000010000");
                button(&window, "Prepare redacted/original preview").emit_clicked();
                assert!(children(&window)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Label>().ok())
                    .any(|label| label.text().contains("too long")));
                assert!(mode.is_sensitive());
                assert!(!button(&window, "Save reviewed export").is_sensitive());
                assert!(visible_preview(&window).is_empty());
            }
            mode.set_selected(1);
            entries[0].set_text(if range == 1 { "9001" } else { "9002" });
            if matches!(range, 6 | 7 | 9) {
                // Switching back to a single filter must ignore the hidden
                // field, even when the combined range was invalid.
                mode.set_selected(8);
                entries[3].set_text("256");
                entries[4].set_text("2s..1s");
            }
            if range == 8 {
                mode.set_selected(9);
                entries[5].set_text("Beam Project");
                entries[6].set_text("256");
                entries[7].set_text("2s..1s");
            }
            mode.set_selected(range);
            if range == 5 {
                assert_eq!(view.set_record_bookmarked(9001, false), Some(false));
                assert_eq!(view.set_record_bookmarked(9002, true), Some(true));
            }
            assert_eq!(gtk::prelude::WidgetExt::is_visible(&entries[0]), range == 1);
            assert_eq!(gtk::prelude::WidgetExt::is_visible(&entries[1]), range == 2);
            assert_eq!(gtk::prelude::WidgetExt::is_visible(&entries[2]), range == 2);
            assert_eq!(
                gtk::prelude::WidgetExt::is_visible(&entries[3]),
                matches!(range, 6 | 8)
            );
            assert_eq!(
                gtk::prelude::WidgetExt::is_visible(&entries[4]),
                matches!(range, 7 | 8)
            );
            assert_eq!(entries.len(), 8);
            for entry in &entries[5..] {
                assert_eq!(gtk::prelude::WidgetExt::is_visible(entry), range == 9);
            }
            let prepare = button(&window, "Prepare redacted/original preview");
            let expect_rejected = |expected: &str| {
                prepare.emit_clicked();
                assert!(mode.is_sensitive() && prepare.is_sensitive());
                assert!(visible_preview(&window).is_empty());
                assert!(!button(&window, COPY_LABEL).is_sensitive());
                assert!(!button(&window, "Save reviewed export").is_sensitive());
                assert!(children(&window)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Label>().ok())
                    .any(|label| label.text().contains(expected)));
            };
            if range == 9 {
                use crate::directory_filter::{DIRECTORY_FILTER_ERROR, DIRECTORY_FILTER_LIMIT};
                let (folder, code, duration) = (&entries[5], &entries[6], &entries[7]);
                assert!(entries[5..].iter().all(|entry| entry.text().is_empty()));
                window.set_default_size(320, 640);
                wait(|| window.width() <= 320 && window.height() <= 640 && duration.is_mapped());
                let viewport = folder.ancestor(gtk::Viewport::static_type()).unwrap();
                for entry in [folder, code, duration] {
                    let label = entry.prev_sibling().and_downcast::<gtk::Label>().unwrap();
                    assert!(label.mnemonic_activate(false));
                    wait(|| {
                        gtk::prelude::GtkWindowExt::focus(&window)
                            .is_some_and(|focus| focus.is_ancestor(entry))
                            && entry.compute_bounds(&viewport).is_some_and(|rect| {
                                rect.y() >= -1.0
                                    && rect.y() + rect.height() <= viewport.height() as f32 + 1.0
                            })
                    });
                }
                let no_match = "No retained foreground commands match this working directory";
                let at_limit = "界".repeat(DIRECTORY_FILTER_LIMIT);
                folder.set_text(&at_limit);
                expect_rejected(no_match);
                folder.set_text(&format!("{at_limit}xy"));
                assert_eq!(folder.text().chars().count(), DIRECTORY_FILTER_LIMIT + 1);
                expect_rejected(DIRECTORY_FILTER_ERROR);
                for (path, codes, time, error) in [
                    ("", "1", "100", DIRECTORY_FILTER_ERROR),
                    ("  ", "", "", DIRECTORY_FILTER_ERROR),
                    ("Beam Project\nmore", "", "", DIRECTORY_FILTER_ERROR),
                    ("beam project", "", "", no_match),
                    ("Beam Project", "256", "", "Enter an exit code"),
                    (
                        "Beam Project",
                        "",
                        "2s..1s",
                        crate::duration_filter::DURATION_FILTER_ERROR,
                    ),
                    ("Beam Project", "1", "", no_match),
                    ("Beam Project", "", "..100", no_match),
                    ("Beam Project", "0", "..100", no_match),
                ] {
                    folder.set_text(path);
                    code.set_text(codes);
                    duration.set_text(time);
                    expect_rejected(error);
                }
                // Hidden draft values in either range have no effect.
                mode.set_selected(8);
                assert_eq!(entries[3].text(), "256");
                assert_eq!(entries[4].text(), "2s..1s");
                mode.set_selected(9);
                assert_eq!(folder.text(), "Beam Project");
                assert_eq!(code.text(), "0");
                assert_eq!(duration.text(), "..100");
                folder.set_text("fixture-native-directory");
                code.set_text("101,0-1");
                duration.set_text("..1.5s");
                assert!(folder.grab_focus());
            }
            if range == 8 {
                let (code, duration) = (&entries[3], &entries[4]);
                window.set_default_size(320, 640);
                wait(|| window.width() <= 320 && window.height() <= 640 && duration.is_mapped());
                assert!(code.grab_focus());
                assert!(window.child_focus(gtk::DirectionType::TabForward));
                assert!(gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| focus.is_ancestor(duration)));
                for (codes, time, expected) in [
                    ("", "100", "Enter an exit code"),
                    ("256", "100", "Enter an exit code"),
                    ("1", "", crate::duration_filter::DURATION_FILTER_ERROR),
                    ("1", "2s..1s", crate::duration_filter::DURATION_FILTER_ERROR),
                    // Both fields match independently, on different records.
                    ("1", "2s", "No retained foreground commands match both"),
                    ("0", "..100", "No retained foreground commands match both"),
                ] {
                    code.set_text(codes);
                    duration.set_text(time);
                    expect_rejected(expected);
                    assert!(code.is_sensitive() && duration.is_sensitive());
                }
                code.set_text("101,0-1");
                duration.set_text("100ms..0.1s");
                mode.set_selected(0);
                assert!(entries
                    .iter()
                    .all(|entry| !gtk::prelude::WidgetExt::is_visible(entry)));
                mode.set_selected(8);
                assert_eq!(code.text(), "101,0-1");
                assert_eq!(duration.text(), "100ms..0.1s");
                assert!(duration.grab_focus());
            }
            if range == 7 {
                let duration = &entries[4];
                let overflow = format!(
                    "{}1",
                    "0".repeat(crate::duration_filter::DURATION_FILTER_LIMIT)
                );
                for input in ["", "1s..2", "1s\n0", &overflow, "1m"] {
                    duration.set_text(input);
                    expect_rejected(if input == "1m" {
                        "No retained foreground commands"
                    } else {
                        crate::duration_filter::DURATION_FILTER_ERROR
                    });
                }
                duration.set_text("..0.1s");
                window.set_default_size(340, 640);
                wait(|| window.width() <= 340 && window.height() <= 640 && duration.is_mapped());
                assert!(duration.grab_focus());
            }
            if range == 6 {
                let code = &entries[3];
                for input in [
                    "", "-1", "256", "001234", "1 ", "1\n0", "1,2-", "1,256", "1,3-2", "130",
                ] {
                    code.set_text(input);
                    expect_rejected(if input == "130" {
                        "No retained commands"
                    } else {
                        "Enter an exit code"
                    });
                }
                code.set_text("001");
                assert!(code.grab_focus());
            }
            if range == 2 {
                entries[1].set_text("100");
                entries[2].set_text("100");
            }
            prepare.emit_clicked();
            let save = button(&window, "Save reviewed export");
            wait(|| save.is_sensitive());
            assert!(!original(&window).is_sensitive());
            assert!(!mode.is_sensitive());
            let preview = visible_preview(&window);
            assert_content(&preview, unfiltered);
            // Stale Prepare signals cannot replace a reviewed snapshot.
            wait(|| !PreviewPermit::is_running());
            button(&window, "Prepare redacted/original preview").emit_clicked();
            assert!(children(&window)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Label>().ok())
                .any(|label| label.text().starts_with("1 record · ")));
            if matches!(range, 6..=9) {
                assert!(entries[3..].iter().all(|field| !field.is_sensitive()));
                assert!(gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| focus.is::<gtk::TextView>()));
                // Even a programmatic edit cannot retarget the reviewed report.
                entries[3].set_text("0");
                entries[4].set_text("2s");
                entries[5].set_text("Beam Project");
                entries[6].set_text("0");
                entries[7].set_text("2s");
                button(&window, COPY_LABEL).emit_clicked();
                assert_eq!(clipboard().as_str(), preview);
                assert!(children(&window)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Label>().ok())
                    .any(|label| label.text().starts_with("Copied the redacted JSON")));
            }
            assert_eq!(files(), before_save);
            save.emit_clicked();
            wait(|| slot.borrow().is_none());
            let after = files();
            let created: Vec<_> = after.difference(&before_save).collect();
            assert_eq!(created.len(), 1);
            let bytes = std::fs::read(created[0]).unwrap();
            let saved = String::from_utf8(bytes).unwrap();
            assert_eq!(saved, preview);
            assert_content(&saved, unfiltered);
            let json: serde_json::Value = serde_json::from_str(&saved).unwrap();
            assert_eq!(
                json["export_metadata"]["privacy"],
                if unfiltered { "original" } else { "redacted" }
            );
            assert_eq!(json["export_metadata"]["omitted_records"], 1);
            assert_eq!(json["records"].as_array().unwrap().len(), 1);
            assert_eq!(json["records"][0]["id"], 9001);
            assert!(!saved.contains("SECOND_RECORD_MARKER"));
            if range == 6 {
                assert_eq!(
                    json["export_metadata"]["selection"],
                    serde_json::json!({"kind":"exit_code", "code":1})
                );
            }
            if range == 7 {
                assert_eq!(
                    json["export_metadata"]["selection"],
                    serde_json::json!({"kind":"command_duration", "min_ms":null, "max_ms":100})
                );
            }
            if range == 8 {
                assert_eq!(
                    json["export_metadata"]["selection"],
                    serde_json::json!({
                        "kind":"exit_codes_and_duration", "codes":[0,1,101], "min_ms":100, "max_ms":100
                    })
                );
            }
            if range == 9 {
                assert_eq!(
                    json["export_metadata"]["selection"],
                    serde_json::json!({
                        "kind":"working_directory", "codes":[0,1,101], "min_ms":null, "max_ms":1500
                    })
                );
            }
            if range == 4 || range == 5 {
                let expected_kind = if range == 4 { "failed" } else { "bookmarked" };
                assert_eq!(json["export_metadata"]["selection"]["kind"], expected_kind);
            }
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(created[0]).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(view.export_session_json(), source_before);
        }
        // Summary scope is independent of redaction. Neither policy can
        // restore excluded fields between Prepare and Save.
        for (range, unfiltered) in [
            (7, false),
            (7, true),
            (8, false),
            (8, true),
            (9, false),
            (9, true),
        ] {
            wait(|| !PreviewPermit::is_running());
            let before_save = files();
            let window = open();
            let summary = option(&window, "Command summary only");
            assert!(!summary.is_active());
            summary.set_active(true);
            let mode = children(&window)
                .into_iter()
                .find_map(|w| w.downcast::<gtk::DropDown>().ok())
                .unwrap();
            assert_eq!(mode.selected(), 0);
            mode.set_selected(range);
            let mut fields = children(&window)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Entry>().ok())
                .filter(gtk::prelude::WidgetExt::is_visible);
            let kind = if range == 9 {
                let folder = fields.next().unwrap();
                folder.set_text("Beam Project");
                let code = fields.next().unwrap();
                if unfiltered {
                    code.set_text("0,101");
                }
                "working_directory"
            } else if range == 8 {
                let code = fields.next().unwrap();
                assert!(code.text().is_empty());
                code.set_text("0-1,101");
                "exit_codes_and_duration"
            } else {
                "command_duration"
            };
            let duration = fields.next().unwrap();
            assert!(fields.next().is_none());
            assert!(duration.text().is_empty());
            // Exercise both an unqualified folder and all three conditions.
            if range != 9 || unfiltered {
                duration.set_text("100ms..2s");
            }
            original(&window).set_active(unfiltered);
            let prepare = button(&window, "Prepare redacted/original preview");
            wait(|| prepare.is_mapped());
            assert!(gtk::prelude::WidgetExt::activate(&prepare));
            assert!(!summary.is_sensitive() && !original(&window).is_sensitive());
            let save = button(&window, "Save reviewed export");
            wait(|| save.is_sensitive());
            let preview = visible_preview(&window);
            let json: serde_json::Value = serde_json::from_str(&preview).unwrap();
            assert_eq!(json["export_metadata"]["content"], "command_summary");
            assert_eq!(
                json["export_metadata"]["selection"],
                serde_json::json!({"kind":kind})
            );
            assert!(!duration.is_sensitive() && !preview.contains("duration_ms"));
            if range == 9 {
                assert_eq!(json["records"].as_array().unwrap().len(), 1);
                assert_eq!(json["records"][0]["id"], 9002);
                assert_eq!(json["records"][0]["cmd"], "echo second safe record");
            } else {
                assert_eq!(json["records"][0]["exit_code"], 1);
                assert_eq!(json["records"][1]["cmd"], "echo second safe record");
            }
            assert_eq!(
                preview.contains("fixture-native-command"),
                unfiltered && range != 9
            );
            for excluded in [
                "fixture-native-directory",
                "Beam Project",
                "fixture-native-prompt",
                "fixture-native-markup",
                "SAFE_NATIVE_EXPORT_MARKER",
                "SECOND_RECORD_MARKER",
            ] {
                assert!(!preview.contains(excluded));
            }
            let copy = button(&window, COPY_LABEL);
            assert_eq!(copy.is_sensitive(), !unfiltered);
            parent.clipboard().set_text("preserve");
            // Altering a locked control cannot authorize copying Original.
            original(&window).set_active(!unfiltered);
            copy.set_sensitive(true);
            copy.emit_clicked();
            assert_eq!(
                clipboard().as_str(),
                if unfiltered { "preserve" } else { &preview }
            );
            assert_eq!(files(), before_save);
            save.emit_clicked();
            wait(|| slot.borrow().is_none());
            parent.clipboard().set_text("saved");
            copy.emit_clicked();
            assert_eq!(clipboard().as_str(), "saved");
            let after = files();
            let created: Vec<_> = after.difference(&before_save).collect();
            assert_eq!(created.len(), 1);
            assert_eq!(std::fs::read_to_string(created[0]).unwrap(), preview);
            assert_eq!(view.export_session_json(), source_before);
        }
        for captured_id in [9001, 9999] {
            wait(|| !PreviewPermit::is_running());
            let before_selection = files();
            crate::block_view::export::set_preview_selection_fixture(&view, &[captured_id]);
            let window = open();
            let mode = children(&window)
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::DropDown>().ok())
                .unwrap();
            assert_eq!(mode.selected(), 3, "visual selection is the default scope");
            // A later selection change must not retarget this already-open preview.
            crate::block_view::export::set_preview_selection_fixture(&view, &[9002]);
            button(&window, "Prepare redacted/original preview").emit_clicked();
            let save = button(&window, "Save reviewed export");
            if captured_id == 9001 {
                wait(|| save.is_sensitive());
                let json: serde_json::Value =
                    serde_json::from_str(&visible_preview(&window)).unwrap();
                assert_eq!(json["records"].as_array().unwrap().len(), 1);
                assert_eq!(json["records"][0]["id"], 9001);
                assert!(!visible_preview(&window).contains("SECOND_RECORD_MARKER"));
            } else {
                assert!(
                    !save.is_sensitive(),
                    "missing selection cannot fall back to all records"
                );
                assert!(visible_preview(&window).is_empty());
            }
            window.close();
            wait(|| dialogs.borrow().is_none());
            assert_eq!(files(), before_selection);
            assert_eq!(view.export_session_json(), source_before);
        }
        // A handoff cannot reuse or redirect an existing review. Its weak
        // references must not keep the pane or its export slots alive.
        wait(|| !PreviewPermit::is_running());
        let matches = SearchResults::from_rows([9001, 9001]).unwrap();
        let disconnected =
            super::search_export_handler(&view, &Rc::new(RefCell::new(None)), &dialogs, &sender);
        assert!(disconnected(matches.clone()).is_err());
        let handoff = super::search_export_handler(&view, &slot, &dialogs, &sender);
        let normal = open();
        assert!(handoff(matches.clone()).is_err());
        assert_eq!(dialogs.borrow().as_ref(), Some(&normal));
        normal.close();
        wait(|| dialogs.borrow().is_none());

        // A lost block fails the entire review. No partial or fallback export.
        let before_search = files();
        handoff(SearchResults::from_rows([9001, 9999]).unwrap()).unwrap();
        let stale = dialogs.borrow().as_ref().unwrap().clone();
        button(&stale, "Prepare redacted/original preview").emit_clicked();
        assert!(children(&stale).iter().any(|child| child
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text().contains("no longer retained"))));
        assert!(!button(&stale, "Save reviewed export").is_sensitive());
        assert!(!button(&stale, COPY_LABEL).is_sensitive());
        assert!(visible_preview(&stale).is_empty());
        stale.close();
        wait(|| dialogs.borrow().is_none());

        // The cap and order are visible together and survive summary export.
        assert!(SearchResults::from_rows([9002; SEARCH_RESULT_LIMIT + 1]).is_err());
        let mut rows = [9002; SEARCH_RESULT_LIMIT];
        rows[SEARCH_RESULT_LIMIT - 1] = 9001;
        handoff(
            SearchResults::from_rows(rows)
                .unwrap()
                .with_newest_first(true),
        )
        .unwrap();
        let limited = dialogs.borrow().as_ref().unwrap().clone();
        assert!(children(&limited).iter().any(|child| child
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text().contains("first 500 displayed rows")
                && label.text().contains("2 distinct blocks · Newest first"))));
        option(&limited, "Command summary only").set_active(true);
        original(&limited).set_active(true);
        button(&limited, "Prepare redacted/original preview").emit_clicked();
        let save = button(&limited, "Save reviewed export");
        wait(|| save.is_sensitive());
        let preview = visible_preview(&limited);
        let json: serde_json::Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(json["export_metadata"]["content"], "command_summary");
        assert_eq!(
            json["export_metadata"]["selection"],
            serde_json::json!({
                "kind": "search_results", "displayed_rows": SEARCH_RESULT_LIMIT,
                "unique_blocks": 2, "at_limit": true, "order": "newest_first"
            })
        );
        assert_eq!(json["records"].as_array().unwrap().len(), 2);
        assert_eq!(json["records"][0]["id"], 9002);
        assert_eq!(json["records"][1]["id"], 9001);
        assert!(!preview.contains("SECOND_RECORD_MARKER"));
        let copy = button(&limited, COPY_LABEL);
        assert!(!copy.is_sensitive());
        assert!(!copy.parent().unwrap().is_sensitive());
        assert!(save.parent().unwrap().is_sensitive());
        button(&limited, "Cancel (write nothing)").emit_clicked();
        wait(|| dialogs.borrow().is_none());
        save.emit_clicked();
        assert!(slot.borrow().is_none());
        assert_eq!(files(), before_search);

        // Format is the only dropdown. A late change must not affect the
        // document, clipboard, filename or bytes saved after preparation.
        crate::block_view::export::set_preview_selection_fixture(&view, &[9002]);
        for (index, extension) in [(0, "json"), (1, "md")] {
            wait(|| !PreviewPermit::is_running());
            let before_save = files();
            handoff(matches.clone()).unwrap();
            let window = dialogs.borrow().as_ref().unwrap().clone();
            assert_eq!(window.title().as_deref(), Some("Review search results"));
            let controls = children(&window);
            assert!(!controls.iter().any(|child| child.is::<gtk::Entry>()));
            assert!(controls
                .iter()
                .any(
                    |child| child.downcast_ref::<gtk::Label>().is_some_and(|label| label
                        .text()
                        .contains("2 displayed rows · 1 distinct block")
                        && !label.text().contains("Newest first")
                        && label.text().contains("context outside the matches"))
                ));
            let mut dropdowns = controls
                .iter()
                .filter_map(|child| child.downcast_ref::<gtk::DropDown>());
            let format = dropdowns.next().unwrap();
            assert!(dropdowns.next().is_none());
            assert_eq!(format.model().unwrap().n_items(), 2);
            assert_eq!(format.selected(), 0);
            format.set_selected(index);
            button(&window, "Prepare redacted/original preview").emit_clicked();
            assert!(!format.is_sensitive());
            format.set_selected(1 - index);
            let save = button(&window, "Save reviewed export");
            wait(|| save.is_sensitive());
            assert!(handoff(SearchResults::from_rows([9002]).unwrap()).is_err());
            assert_eq!(dialogs.borrow().as_ref(), Some(&window));
            let preview = visible_preview(&window);
            assert_content(&preview, false);
            assert!(!preview.contains("SECOND_RECORD_MARKER"));
            if index == 0 {
                let json: serde_json::Value = serde_json::from_str(&preview).unwrap();
                assert_eq!(json["records"].as_array().unwrap().len(), 1);
                assert_eq!(json["records"][0]["id"], 9001);
            } else {
                assert!(preview.starts_with("# Terminal Session Export"));
            }
            button(&window, COPY_LABEL).emit_clicked();
            assert_eq!(clipboard().as_str(), preview);
            assert_eq!(files(), before_save);
            save.emit_clicked();
            assert!(slot.borrow().is_some());
            assert!(handoff(matches.clone()).is_err());
            wait(|| slot.borrow().is_none());
            let after = files();
            let created: Vec<_> = after.difference(&before_save).collect();
            assert_eq!(created.len(), 1);
            assert_eq!(created[0].extension().unwrap(), extension);
            assert_eq!(std::fs::read_to_string(created[0]).unwrap(), preview);
            assert!(matches!(view.explicit_export_selection(),
                Some(super::ExportSelection::Ids { ids }) if ids == [9002]));
            assert_eq!(view.export_session_json(), source_before);
        }
        crate::block_view::export::set_preview_selection_fixture(&view, &[]);
        parent.destroy();
        view.kill();
    }

    #[test]
    #[ignore = "requires GTK display, session bus and xdotool; registered in test-gtk-display.sh"]
    fn session_export_slow_fsync_keeps_native_input_and_tabs_responsive() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};
        fn wait(label: &str, mut condition: impl FnMut() -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            let context = gtk::glib::MainContext::default();
            while !condition() {
                assert!(
                    Instant::now() < end,
                    "GUI export timed out waiting for {label}"
                );
                // Recheck readiness after every dispatch, even with a
                // continuously ready redraw source.
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        crate::child_env::capture_inherited_environment().unwrap();
        gtk::init().unwrap();
        let view = crate::block_view::organism_settings_test_view();
        let entry = gtk::Entry::new();
        let second = gtk::Entry::new();
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&entry);
        page.append(&view.widget());
        let tabs = gtk::Notebook::new();
        tabs.append_page(&page, Some(&gtk::Label::new(Some("Terminal"))));
        tabs.append_page(&second, Some(&gtk::Label::new(Some("Second pane"))));
        let window = gtk::Window::builder()
            .title("A01 export responsiveness")
            .default_width(640)
            .default_height(480)
            .child(&tabs)
            .build();
        window.present();
        // A map alone can precede the first allocation and render of the
        // terminal. Start the export from an already laid-out notebook.
        wait("terminal layout", || {
            entry.is_mapped() && view.widget().height() > 0
        });
        let result = std::process::Command::new("xdotool")
            .args(["search", "--name", "^A01 export responsiveness$"])
            .output()
            .unwrap();
        assert!(result.status.success());
        let id = String::from_utf8(result.stdout).unwrap();
        let id = id.lines().last().unwrap();
        let focused = |widget: &gtk::Widget| {
            gtk::prelude::GtkWindowExt::focus(&window)
                .is_some_and(|owner| owner == *widget || owner.is_ancestor(widget))
        };
        let recorder = crate::block_view::organism_settings_test_recorder(&view);
        let slot = Rc::new(RefCell::new(None));
        let (output, received) = relm4::channel();
        let notices = Rc::new(RefCell::new(Vec::new()));
        let observed = notices.clone();
        gtk::glib::spawn_future_local(async move {
            while let Some(message) = received.recv().await {
                if let super::VteOutput::Notice(message) = message {
                    observed.borrow_mut().push(message);
                }
            }
        });
        let directory = gtk::glib::user_data_dir().join("anvil/exports");
        let file_count = || {
            std::fs::read_dir(&directory)
                .map(|d| d.count())
                .unwrap_or(0)
        };
        let before = file_count();
        for close_pane in [false, true] {
            // The second pass must observe fresh X11 input, even when the
            // first pass already left the expected text in the entry.
            entry.set_text("replace me");
            let (entered, entered_rx) = std::sync::mpsc::channel();
            crate::block_view::export::set_test_sync(move |file| {
                entered.send(Instant::now()).unwrap();
                std::thread::sleep(Duration::from_secs(2));
                file.sync_all()
            });
            super::start_session_export(
                &view,
                &slot,
                &output,
                crate::block_view::SessionExportFormat::Json,
            );
            // Include any delay in dispatching the worker's notification.
            let mut started = None;
            wait("worker fsync", || {
                started = entered_rx.try_recv().ok();
                started.is_some()
            });
            let now = started.unwrap();
            assert!(slot.borrow().is_some());
            window.present();
            tabs.set_current_page(Some(0));
            assert!(entry.grab_focus());
            wait("entry focus", || focused(entry.upcast_ref()));
            assert!(std::process::Command::new("xdotool")
                .args([
                    "windowfocus",
                    "--sync",
                    id,
                    "key",
                    "ctrl+a",
                    "type",
                    "--delay",
                    "0",
                    "responsive"
                ])
                .status()
                .unwrap()
                .success());
            wait("entry text", || entry.text() == "responsive");
            // Deliver real X11 key events through TermView/VTE into the kernel
            // PTY while fsync is sleeping. An auxiliary entry alone would only
            // establish GTK-loop responsiveness, not terminal input delivery.
            view.grab_focus();
            wait("terminal focus", || focused(&view.widget()));
            recorder.drain_test_slave(Duration::ZERO);
            assert!(std::process::Command::new("xdotool")
                .args(["type", "--delay", "0", "terminal-responsive"])
                .status()
                .unwrap()
                .success());
            let mut delivered = Vec::new();
            wait("terminal PTY input", || {
                delivered.extend(recorder.drain_test_slave(Duration::ZERO));
                delivered
                    .windows(b"terminal-responsive".len())
                    .any(|bytes| bytes == b"terminal-responsive")
            });
            assert!(entry.grab_focus());
            wait("entry refocus", || focused(entry.upcast_ref()));

            assert!(std::process::Command::new("xdotool")
                .args(["key", "ctrl+Page_Down"])
                .status()
                .unwrap()
                .success());
            wait("tab switch", || tabs.current_page() == Some(1));
            let elapsed = now.elapsed();
            assert!(
                elapsed < Duration::from_millis(1500),
                "input/tab interaction took {elapsed:?} during 2-second fsync (close_pane={close_pane})"
            );
            let notices_before = notices.borrow().len();
            let export_window = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .find(|w| w.title().as_deref() == Some("Exporting session"))
                .unwrap();
            if close_pane {
                // Exact shutdown path: dropping the job cancels; the next main
                // tick retires the UI callback without posting stale results.
                slot.borrow_mut().take();
            } else {
                // Closing the real progress window requests cancellation.
                export_window.close();
            }
            // Dropping the pane retires the callback before the worker
            // finishes. Wait for both UI teardown and temporary-file removal.
            wait("cancelled export cleanup", || {
                slot.borrow().is_none()
                    && !export_window.is_visible()
                    && file_count() == before
                    && (close_pane || notices.borrow().len() > notices_before)
            });
            if close_pane {
                assert_eq!(notices.borrow().len(), notices_before);
            } else {
                assert!(notices.borrow().last().unwrap().contains("cancelled"));
            }
        }
        window.destroy();
        view.kill();
    }

    #[test]
    fn block_exit_status_maps_to_command_finished_success() {
        assert!(matches!(
            command_finished_output(Some(0)),
            VteOutput::CommandFinished(true)
        ));
        assert!(matches!(
            command_finished_output(Some(1)),
            VteOutput::CommandFinished(false)
        ));
        assert!(matches!(
            command_finished_output(Some(-1)),
            VteOutput::CommandFinished(false)
        ));
        // Ctrl+C, a SIGTERM and Ctrl+Z read as activity, a SIGKILL as a failure.
        for code in [130, 143, 148] {
            assert!(
                matches!(
                    command_finished_output(Some(code)),
                    VteOutput::CommandFinished(true)
                ),
                "{code}"
            );
        }
        assert!(matches!(
            command_finished_output(Some(137)),
            VteOutput::CommandFinished(false)
        ));
        // New case: the shell reported no status. Styling the tab as a failure
        // would claim an outcome nothing observed, so it reads as activity.
        assert!(matches!(
            command_finished_output(None),
            VteOutput::CommandFinished(true)
        ));
    }

    #[test]
    fn a_find_with_nothing_to_step_moves_to_an_alternate_screen_app() {
        // Opened at the prompt with no block hits, then opencode took over:
        // Next searches its screen instead of stepping nothing.
        assert_eq!(find_step(false, true, false, true), FindStep::Rescope);
        // Block hits still step (their pass rebuilds itself once invalidated).
        assert_eq!(find_step(false, true, true, true), FindStep::Blocks);
        assert_eq!(find_step(false, false, false, true), FindStep::Blocks);
        // Without a query there is nothing to search again.
        assert_eq!(find_step(false, true, false, false), FindStep::Blocks);
        assert_eq!(find_step(true, true, false, true), FindStep::Native);
        assert_eq!(find_step(true, false, true, true), FindStep::Rescope);
    }

    #[test]
    fn invalid_search_stays_an_error_when_navigation_is_requested() {
        let error = SearchStatus::Error("Invalid regex: missing closing parenthesis".into());
        assert_eq!(
            block_navigation_status(&error, FindNavigationResult::Inactive, None),
            error
        );
    }

    #[test]
    fn block_navigation_replaces_a_partial_count_when_a_literal_scan_finishes() {
        let partial = SearchStatus::partial_results(1, 1);
        let complete = FindNavigationResult::Progress(FindProgress {
            current: 2,
            total: 5,
            capped: false,
            scan_limited: false,
        });
        for case_sensitive in [false, true] {
            let literal = ("needle".to_string(), false, case_sensitive);
            let regex = ("needle".to_string(), true, case_sensitive);
            assert_eq!(
                block_navigation_status(&partial, complete, Some(&literal)),
                SearchStatus::results(2, 5)
            );
            assert_eq!(
                block_navigation_status(&partial, complete, Some(&regex)),
                SearchStatus::partial_results(2, 5)
            );
        }
    }

    #[test]
    fn unavailable_unified_record_location_has_explicit_feedback() {
        assert!(
            record_navigation_notice(RecordNavigationResult::LocationUnavailable)
                .is_some_and(|message| message.contains("no retained output snapshot"))
        );
        assert_eq!(
            record_navigation_notice(RecordNavigationResult::Navigated),
            None
        );
        assert_eq!(
            record_navigation_notice(RecordNavigationResult::NoMatchingRecord),
            Some("No matching block.")
        );
        assert_eq!(
            record_navigation_notice(RecordNavigationResult::SnapshotView { record_id: 7 }),
            None,
            "the snapshot view, not a notice, answers this result"
        );
    }

    #[test]
    fn fold_shortcuts_explain_an_empty_or_unchanged_document() {
        assert_eq!(fold_all_notice(true, 3), "Collapsed 3 blocks.");
        assert_eq!(fold_all_notice(false, 1), "Expanded 1 block.");
        assert_eq!(fold_all_notice(true, 0), "No blocks to collapse.");
        assert_eq!(fold_all_notice(false, 0), "No blocks to expand.");
        assert_eq!(
            toggle_collapsed_notice(false),
            Some("No finished block to fold.")
        );
        assert_eq!(toggle_collapsed_notice(true), None);
    }

    #[test]
    fn block_regex_counts_remain_explicitly_approximate_while_literals_are_exact() {
        assert_eq!(
            block_result_status(
                FindSearchResult::Matches(FindProgress {
                    current: 1,
                    total: 3,
                    capped: false,
                    scan_limited: false,
                }),
                true,
            ),
            SearchStatus::partial_results(1, 3)
        );
        assert_eq!(
            block_result_status(
                FindSearchResult::Matches(FindProgress {
                    current: 1,
                    total: 3,
                    capped: false,
                    scan_limited: false,
                }),
                false,
            ),
            SearchStatus::results(1, 3)
        );
        assert_eq!(
            block_result_status(FindSearchResult::NoMatches, true),
            SearchStatus::results(0, 0)
        );
    }

    #[test]
    fn block_search_validates_the_native_pcre_pattern_too() {
        // Rust regex permits locally disabling Unicode for an ASCII-only
        // subexpression; PCRE2 does not recognize that inline `u` flag.
        assert!(super::super::search::compile_count_regex("(?-u:a)", false).is_ok());
        let error = validate_block_search_pattern("(?-u:a)", false).unwrap_err();
        assert!(error.starts_with("Invalid regex:"));
    }
}
