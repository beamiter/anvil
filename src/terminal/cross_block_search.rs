//! Cross-block ripgrep-style search dialog for Block panes.
//!
//! The scan and jump implementation lives in `block_view::find`; this module
//! only exposes it through a GTK dialog while keeping the Relm4 app model
//! backend-neutral.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use crate::block_view::export_policy::{
    SearchResults, SEARCH_RESULT_LIMIT as CROSS_BLOCK_SEARCH_LIMIT,
};
use crate::block_view::{CrossBlockHit, RecordNavigationResult, TermView};
use crate::dialogs::{close_sheet, forward_opening_key};
use crate::directory_filter::{DirectoryFilter, DIRECTORY_FILTER_ERROR, DIRECTORY_FILTER_LIMIT};
use crate::duration_filter::{DurationFilter, DURATION_FILTER_ERROR, DURATION_FILTER_LIMIT};
use crate::exit_code::{ExitCodes, EXIT_FILTER_LIMIT};
use crate::find_input::FindInput;

use super::record_snapshot;

#[path = "match_context.rs"]
mod match_context;

const CROSS_BLOCK_SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);
const CROSS_BLOCK_SEARCH_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES: usize = 8 * 1024;
const CROSS_BLOCK_SEARCH_PAGE_STEP: usize = 10;

fn query_error(query: &str) -> Option<&'static str> {
    (query.len() > CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES)
        .then_some("Query is too long (maximum 8 KiB).")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Memory {
    query: String,
    options: crate::block_view::CrossBlockSearchOptions,
    scope: crate::block_view::CrossBlockSearchScope,
    metadata: Metadata,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ResultMode {
    one_per_block: bool,
    newest_first: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Metadata {
    // Keep the bounded text, including an overflow character from a clipped
    // paste. Reopening a rejected filter must not silently widen the search.
    exit: String,
    duration: String,
    directory: String,
    failed_only: bool,
    slow_only: bool,
    bookmarked_only: bool,
    background_only: bool,
    mode: ResultMode,
}

const EXIT_ERROR: &str =
    "Use codes from 0 to 255 without spaces (e.g. 1,101,126-127, max 64 characters), or clear Exit.";

fn optional_filter<T>(
    text: &str,
    parse: fn(&str) -> Option<T>,
    error: &'static str,
) -> Result<Option<T>, &'static str> {
    if text.is_empty() {
        return Ok(None);
    }
    parse(text).map(Some).ok_or(error)
}

impl Metadata {
    fn filters(&self, query: &str) -> Result<crate::block_view::BlockFilters, &'static str> {
        if let Some(error) = query_error(query) {
            return Err(error);
        }
        Ok(crate::block_view::BlockFilters {
            exit_codes: optional_filter(&self.exit, ExitCodes::parse, EXIT_ERROR)?,
            duration: optional_filter(
                &self.duration,
                DurationFilter::parse,
                DURATION_FILTER_ERROR,
            )?,
            directory: optional_filter(
                &self.directory,
                DirectoryFilter::parse,
                DIRECTORY_FILTER_ERROR,
            )?,
            failed_only: self.failed_only,
            slow_only: self.slow_only,
            bookmarked_only: self.bookmarked_only,
            background_only: self.background_only,
            one_per_block: self.mode.one_per_block,
            newest_first: self.mode.newest_first,
            slow_threshold_ms: crate::block_view::SLOW_BLOCK_THRESHOLD_MS,
            ..Default::default()
        })
    }
}

fn memory(
    query: &str,
    options: crate::block_view::CrossBlockSearchOptions,
    scope: crate::block_view::CrossBlockSearchScope,
    metadata: Metadata,
) -> Memory {
    Memory {
        // Keep the pane-lifetime state bounded even if the user closes while
        // the explicit oversized-query diagnostic is visible.
        query: if query.len() <= CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES {
            query.to_string()
        } else {
            String::new()
        },
        options,
        scope,
        metadata,
    }
}

fn idle_status() -> &'static str {
    "Browse blocks or type to search. F5 refreshes; Shift+Enter jumps and advances; Ctrl+Shift+U resets."
}

fn bookmark_action_label(bookmarked: bool) -> &'static str {
    if bookmarked {
        "Remove bookmark from this block"
    } else {
        "Bookmark this block"
    }
}

fn bookmark_change_status(bookmarked: bool, refreshing: bool) -> &'static str {
    match (bookmarked, refreshing) {
        (true, true) => "Bookmarked block; refreshing results.",
        (false, true) => "Removed bookmark; refreshing results.",
        (true, false) => "Bookmarked block.",
        (false, false) => "Removed bookmark.",
    }
}

fn set_announced_status(label: &gtk::Label, message: &str) {
    label.set_text(message);
    label.announce(message, gtk::AccessibleAnnouncementPriority::Medium);
}

fn sync_bookmark_button(button: &gtk::ToggleButton, bookmarked: bool) {
    button.set_active(bookmarked);
    let label = bookmark_action_label(bookmarked);
    button.set_tooltip_text(Some(label));
    // Ctrl+Shift+B targets the selected result, which can differ from the
    // suffix button that currently owns keyboard focus. Do not advertise that
    // dialog-level action as a shortcut on this specific button.
    button.update_property(&[gtk::accessible::Property::Label(label)]);
}

// Keep Ctrl+C and Ctrl+Insert native. A user may also have remapped
// Ctrl+Shift+C to open this very dialog, or disabled Copy entirely.
fn is_match_copy_key(
    key: gtk::gdk::Key,
    state: gtk::gdk::ModifierType,
    action: Option<crate::keybindings::Action>,
) -> bool {
    use gtk::gdk::Key;
    matches!(key, Key::c | Key::C)
        && action == Some(crate::keybindings::Action::Copy)
        && ctrl_shift_only(state)
}

fn is_unassigned_alt_key(
    key: gtk::gdk::Key,
    letter: gtk::gdk::Key,
    state: gtk::gdk::ModifierType,
    action: Option<crate::keybindings::Action>,
) -> bool {
    use gtk::gdk::ModifierType;
    key.to_lower() == letter
        && action.is_none()
        && state - ModifierType::LOCK_MASK == ModifierType::ALT_MASK
}

fn copied_matches_status(count: usize) -> String {
    match count {
        1 => "Copied 1 displayed match.".to_string(),
        CROSS_BLOCK_SEARCH_LIMIT => {
            format!("Copied {count} displayed matches (display limit reached).")
        }
        _ => format!("Copied {count} displayed matches."),
    }
}

fn export_selection(
    hits: &[CrossBlockHit],
    mode: ResultMode,
) -> Result<SearchResults, &'static str> {
    SearchResults::from_rows(hits.iter().map(|hit| hit.block_id))
        .map(|results| results.with_newest_first(mode.newest_first))
}

fn baseline_description(hit: &CrossBlockHit) -> String {
    let command = crate::review_input::safe_inline_display(&hit.cmd_preview, 96);
    let id = hit.block_id;
    if command.trim().is_empty() {
        format!("Baseline #{id}")
    } else {
        format!("Baseline #{id} · {command}")
    }
}

fn show_baseline(
    button: &gtk::Button,
    label: &gtk::Label,
    baseline: &Cell<Option<u64>>,
    selection: Option<(u64, String)>,
) {
    let active = selection.is_some();
    baseline.set(selection.as_ref().map(|(id, _)| *id));
    button.set_label(if active {
        "Clear baseline"
    } else {
        "Set baseline"
    });
    let description = selection.map(|(_, text)| text);
    label.set_text(description.as_deref().unwrap_or_default());
    label.set_tooltip_text(description.as_deref());
    label.set_visible(active);
    button.announce(
        description
            .as_deref()
            .unwrap_or("Comparison baseline cleared."),
        gtk::AccessibleAnnouncementPriority::Medium,
    );
}

fn is_selected_bookmark_key(key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::Key;
    matches!(key, Key::b | Key::B) && ctrl_shift_only(state)
}

fn ctrl_shift_only(state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::ModifierType;
    state.contains(ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK)
        && !state.intersects(
            ModifierType::ALT_MASK
                | ModifierType::SUPER_MASK
                | ModifierType::HYPER_MASK
                | ModifierType::META_MASK,
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookmarkKeyPress {
    Toggle,
    Baseline,
    ConsumeRepeat,
    Proceed,
}

type BookmarkChangedCallback = Rc<RefCell<Option<Weak<dyn Fn(bool, bool)>>>>;

#[derive(Default)]
struct BookmarkKeyLatch {
    held: bool,
    claimed: bool,
}

impl BookmarkKeyLatch {
    fn press(
        &mut self,
        key: gtk::gdk::Key,
        state: gtk::gdk::ModifierType,
        action: Option<crate::keybindings::Action>,
    ) -> BookmarkKeyPress {
        if !matches!(key, gtk::gdk::Key::b | gtk::gdk::Key::B) {
            return BookmarkKeyPress::Proceed;
        }
        if self.held {
            return if self.claimed {
                BookmarkKeyPress::ConsumeRepeat
            } else {
                BookmarkKeyPress::Proceed
            };
        }
        // Latch every physical B press, including an ineligible chord. If the
        // user releases Alt while holding Ctrl+Shift+Alt+B, GTK's next repeat
        // must not masquerade as a fresh eligible Ctrl+Shift+B press.
        self.held = true;
        if is_unassigned_alt_key(key, gtk::gdk::Key::b, state, action) {
            self.claimed = true;
            return BookmarkKeyPress::Baseline;
        }
        self.claimed = is_selected_bookmark_key(key, state);
        if self.claimed {
            BookmarkKeyPress::Toggle
        } else {
            BookmarkKeyPress::Proceed
        }
    }

    fn release(&mut self, key: gtk::gdk::Key) {
        if matches!(key, gtk::gdk::Key::b | gtk::gdk::Key::B) {
            self.held = false;
            self.claimed = false;
        }
    }

    fn reset(&mut self) {
        self.held = false;
        self.claimed = false;
    }
}

fn refresh_status() -> &'static str {
    "Refreshing blocks…"
}

/// Manual refresh owns only an unmodified F5. Modified function keys remain
/// available to the terminal/application below this capture controller.
fn is_plain_refresh_key(key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType};

    key == Key::F5
        && !state.intersects(
            ModifierType::CONTROL_MASK
                | ModifierType::SHIFT_MASK
                | ModifierType::ALT_MASK
                | ModifierType::SUPER_MASK
                | ModifierType::HYPER_MASK
                | ModifierType::META_MASK,
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshKeyPress {
    NotF5,
    Refresh,
    ConsumeRepeat,
    ProceedModified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnterKeyRoute {
    Propagate,
    ConfirmResult,
    Other,
}

/// Only the query and a result row opt into picker-wide confirmation. This
/// allowlist makes every other focusable widget safe by default, including
/// AdwHeaderBar's implicit window Close control and controls added later.
fn enter_key_route(key: gtk::gdk::Key, confirmation_focused: bool) -> EnterKeyRoute {
    if !matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter) {
        EnterKeyRoute::Other
    } else if confirmation_focused {
        EnterKeyRoute::ConfirmResult
    } else {
        EnterKeyRoute::Propagate
    }
}

fn query_has_focus(focused: &gtk::Widget, query: &gtk::SearchEntry) -> bool {
    let query = query.upcast_ref::<gtk::Widget>();
    focused == query || focused.is_ancestor(query)
}

fn focus_confirms_result(
    focused: Option<&gtk::Widget>,
    query: &gtk::SearchEntry,
    results: &gtk::ListBox,
) -> bool {
    let Some(focused) = focused else {
        return false;
    };
    let results = results.upcast_ref::<gtk::Widget>();
    query_has_focus(focused, query)
        || focused == results
        || (focused.is::<gtk::ListBoxRow>() && focused.is_ancestor(results))
}

/// One physical F5 press may rebuild at most once. GTK reports auto-repeat as
/// more key-pressed events without an intervening release, so the held state
/// must also remember an initially modified press: releasing Ctrl while still
/// holding F5 must not turn the next repeat into a plain refresh.
#[derive(Default)]
struct RefreshKeyLatch {
    held: bool,
}

impl RefreshKeyLatch {
    fn press(&mut self, key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> RefreshKeyPress {
        if key != gtk::gdk::Key::F5 {
            return RefreshKeyPress::NotF5;
        }
        let first_press = !self.held;
        self.held = true;
        if !is_plain_refresh_key(key, state) {
            RefreshKeyPress::ProceedModified
        } else if first_press {
            RefreshKeyPress::Refresh
        } else {
            RefreshKeyPress::ConsumeRepeat
        }
    }

    fn release(&mut self, key: gtk::gdk::Key) {
        if key == gtk::gdk::Key::F5 {
            self.held = false;
        }
    }

    fn reset(&mut self) {
        self.held = false;
    }
}

enum RefreshTickState<T> {
    Waiting { generation: u64, id: T },
    Fired { generation: u64 },
}

struct RefreshTickSlot<T> {
    state: Option<RefreshTickState<T>>,
}

impl<T> Default for RefreshTickSlot<T> {
    fn default() -> Self {
        Self { state: None }
    }
}

impl<T> RefreshTickSlot<T> {
    /// Replace the pending callback and return an older callback id for removal.
    /// A callback that already fired owns no removable id, but its later idle
    /// cleanup must not erase a replacement installed in the meantime.
    fn replace(&mut self, generation: u64, id: T) -> Option<T> {
        let previous = self.cancel();
        self.state = Some(RefreshTickState::Waiting { generation, id });
        previous
    }

    fn mark_fired(&mut self, generation: u64) -> bool {
        if matches!(
            self.state.as_ref(),
            Some(RefreshTickState::Waiting {
                generation: current,
                ..
            }) if *current == generation
        ) {
            self.state = Some(RefreshTickState::Fired { generation });
            true
        } else {
            false
        }
    }

    fn finish_fired(&mut self, generation: u64) {
        if matches!(
            self.state.as_ref(),
            Some(RefreshTickState::Fired {
                generation: current
            }) if *current == generation
        ) {
            self.state = None;
        }
    }

    fn cancel(&mut self) -> Option<T> {
        match self.state.take() {
            Some(RefreshTickState::Waiting { id, .. }) => Some(id),
            Some(RefreshTickState::Fired { .. }) | None => None,
        }
    }
}

fn cancel_refresh_tick(slot: &RefCell<RefreshTickSlot<gtk::TickCallbackId>>) {
    // Drop the RefCell borrow before GTK destroys callback user data: that
    // destroy path releases strong widget/closure references and must never
    // re-enter while the lifecycle slot is borrowed.
    let pending = slot.borrow_mut().cancel();
    if let Some(id) = pending {
        id.remove();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DialogTogglePlan<T> {
    Open,
    CloseExisting(T),
}

/// Keep an existing dialog claimed until its `closed` signal. Taking the slot
/// before the close animation finishes would let a fresh toggle open a second
/// dialog, whose claim the first dialog's delayed callback could then erase.
fn dialog_toggle_plan<T: Clone>(claimed: &Option<T>) -> DialogTogglePlan<T> {
    match claimed {
        Some(dialog) => DialogTogglePlan::CloseExisting(dialog.clone()),
        None => DialogTogglePlan::Open,
    }
}

fn search_status(total: usize, selected: Option<usize>, scan_incomplete: bool) -> String {
    if total == 0 {
        if scan_incomplete {
            "No matches in the scanned portion — history scan budget reached. Narrow the scope or refine the query.".to_string()
        } else {
            "No matches.".to_string()
        }
    } else {
        let noun = if total == 1 { "match" } else { "matches" };
        let position = selected
            .filter(|index| *index < total)
            .map(|index| format!("{} of ", index + 1))
            .unwrap_or_default();
        if total == CROSS_BLOCK_SEARCH_LIMIT {
            format!("{position}{total} {noun} (capped) — refine your query.")
        } else if scan_incomplete {
            format!("{position}{total} {noun} (scan budget reached — more blocks to examine)")
        } else {
            format!("{position}{total} {noun}")
        }
    }
}

fn search_status_for_query(
    total: usize,
    selected: Option<usize>,
    scan_incomplete: bool,
    query: &str,
    mode: ResultMode,
) -> String {
    let mut status = search_status(total, selected, scan_incomplete);
    if query.is_empty() || mode.one_per_block {
        status = status
            .replace("matches", "blocks")
            .replace("match", "block");
    }
    if mode.one_per_block && !query.is_empty() {
        status.push_str(" · One per block");
    }
    if mode.newest_first {
        status.push_str(" · Newest first");
    }
    status
}

/// Continue slices share the same empty-state copy as the first rebuild so a
/// bookmarked-only scan that finds nothing after idle resume does not fall
/// back to generic "No matches."
fn overlay_scan_status(
    total: usize,
    selected: Option<usize>,
    scan_incomplete: bool,
    bookmarked_empty: impl FnOnce() -> Option<&'static str>,
    query: &str,
    mode: ResultMode,
) -> String {
    if total == 0 && !scan_incomplete {
        // Explaining an empty selection walks retained history. Avoid
        // repeating that work on each slice or for nonempty results.
        if let Some(message) = bookmarked_empty() {
            return message.to_string();
        }
    }
    search_status_for_query(total, selected, scan_incomplete, query, mode)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionMove {
    First,
    Previous,
    Next,
    PagePrevious,
    PageNext,
    Last,
}

fn selection_index(current: Option<usize>, total: usize, movement: SelectionMove) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let Some(current) = current.filter(|index| *index < total) else {
        return Some(match movement {
            SelectionMove::Previous | SelectionMove::Last => total - 1,
            _ => 0,
        });
    };
    Some(match movement {
        SelectionMove::First => 0,
        SelectionMove::Previous => (current + total - 1) % total,
        SelectionMove::Next => (current + 1) % total,
        SelectionMove::PagePrevious => current.saturating_sub(CROSS_BLOCK_SEARCH_PAGE_STEP),
        SelectionMove::PageNext => current
            .saturating_add(CROSS_BLOCK_SEARCH_PAGE_STEP)
            .min(total - 1),
        SelectionMove::Last => total - 1,
    })
}

// Only the identity of the match survives a retention rotation. Its
// position in the record store is valid for a single scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionAnchor {
    block_id: u64,
    is_output: bool,
    line_no: usize,
    occurrence: usize,
    index: usize,
}

impl SelectionAnchor {
    fn new(hit: &CrossBlockHit, index: usize) -> Self {
        Self {
            block_id: hit.block_id,
            is_output: hit.is_output,
            line_no: hit.line_no,
            occurrence: hit.occurrence,
            index,
        }
    }

    fn capture(list: &gtk::ListBox, hits: &[CrossBlockHit]) -> Option<Self> {
        let index = list.selected_row()?.index() as usize;
        hits.get(index).map(|hit| Self::new(hit, index))
    }

    fn matches(&self, hit: &CrossBlockHit) -> bool {
        self.block_id == hit.block_id
            && self.is_output == hit.is_output
            && self.line_no == hit.line_no
            && self.occurrence == hit.occurrence
    }
}

/// A missing row can still turn up in the next slice. Only fall back to
/// the nearest surviving rank after the final slice has been scanned.
fn refresh_selection_index(
    results: &[CrossBlockHit],
    anchor: Option<&SelectionAnchor>,
    scan_incomplete: bool,
) -> Option<usize> {
    if results.is_empty() {
        return None;
    }
    let Some(anchor) = anchor else {
        return Some(0);
    };
    results
        .iter()
        .position(|hit| anchor.matches(hit))
        .or_else(|| (!scan_incomplete).then(|| anchor.index.min(results.len() - 1)))
}

/// What the palette does with one activated hit. Every arm of
/// [`RecordNavigationResult`] resolves to exactly one of these: a record the
/// view could reach, or could only show a snapshot of, always closes the
/// palette; only a record it can do neither for keeps it open with a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JumpOutcome {
    Close,
    ShowSnapshot(u64),
    KeepOpen,
}

fn jump_outcome(result: RecordNavigationResult) -> JumpOutcome {
    match result {
        RecordNavigationResult::Navigated => JumpOutcome::Close,
        RecordNavigationResult::SnapshotView { record_id } => JumpOutcome::ShowSnapshot(record_id),
        RecordNavigationResult::LocationUnavailable | RecordNavigationResult::NoMatchingRecord => {
            JumpOutcome::KeepOpen
        }
    }
}

/// Only an exact live-terminal jump can remain in the palette and advance.
/// Snapshot-only results still open their dedicated view; unavailable hits
/// remain selected with their diagnostic.
fn should_step(outcome: JumpOutcome, requested: bool) -> bool {
    requested && outcome == JumpOutcome::Close
}

/// CSS class for [`hit_outcome_label`]: an interrupt or a stop is neutral, as
/// on its card, and only a real failure is painted bad.
fn hit_outcome_class(exit_code: Option<i32>) -> &'static str {
    match exit_code {
        Some(code) if crate::block_view::interrupt_signal(code).is_some() => {
            "block-status-interrupted"
        }
        Some(code) if code != 0 => "block-status-bad",
        _ => "block-status-ok",
    }
}

/// `exit:1 · 2.4s · …/anvil` for one hit, or `None` when the record carried
/// none of the three.
///
/// Keep the card's [`crate::block_view::record_exit_badge_text`] first so the
/// exit code and signal take precedence over the duration and directory when
/// space is tight. The tooltip retains the entire badge.
fn hit_outcome_label(hit: &CrossBlockHit) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    match hit.exit_code {
        Some(0) => {}
        Some(code) => parts.push(crate::block_view::record_exit_badge_text(code)),
        None => {}
    }
    if let Some(duration) = hit.duration_ms {
        parts.push(crate::block_view::format_block_duration(duration));
    }
    if let Some(cwd) = hit.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        parts.push(crate::block_view::shorten_path(cwd));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Selection must leave keyboard focus and the editing caret in the entry.
/// Use list coordinates so several key presses before a frame don't add
/// offsets measured against the same (now stale) viewport allocation.
fn select_result(list: &gtk::ListBox, scrolled: &gtk::ScrolledWindow, index: usize) {
    let Some(row) = list.row_at_index(index as i32) else {
        return;
    };
    list.select_row(Some(&row));
    let adjustment = scrolled.vadjustment();
    let reveal = move |row: &gtk::ListBoxRow| {
        if let Some(bounds) = row.parent().and_then(|list| row.compute_bounds(&list)) {
            adjustment.clamp_page(bounds.y() as f64, (bounds.y() + bounds.height()) as f64);
        }
    };
    if row.height() > 0 {
        reveal(&row);
    } else {
        // A rebuild may have just appended these rows. GTK ticks precede
        // layout, so wait for an allocation between two ticks. A removed
        // row drops the callback and a newer selection wins.
        let first = Cell::new(true);
        row.add_tick_callback(move |row, _| {
            if first.replace(false) {
                return gtk::glib::ControlFlow::Continue;
            }
            if row.is_selected() {
                reveal(row);
            }
            gtk::glib::ControlFlow::Break
        });
    }
}

fn edge_move(key: gtk::gdk::Key) -> Option<SelectionMove> {
    use gtk::gdk::Key;
    match key {
        Key::Home | Key::KP_Home => Some(SelectionMove::First),
        Key::End | Key::KP_End => Some(SelectionMove::Last),
        _ => None,
    }
}

/// Keep the ordinary caret and selection bindings in a nonempty query.
/// Ignore an unsettled result set instead of wrapping or jumping to a
/// temporary last result while more rows are arriving.
fn bind_query_navigation(
    query: &gtk::SearchEntry,
    results: &gtk::ListBox,
    scrolled: &gtk::ScrolledWindow,
    input: crate::find_input::FindInput,
    ready_count: impl Fn() -> Option<usize> + 'static,
) -> gtk::EventControllerKey {
    use gtk::gdk::{Key, ModifierType};
    use gtk::glib::Propagation;
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let results = results.downgrade();
    let scrolled = scrolled.downgrade();
    let entry = query.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        if input.composing()
            || state.intersects(
                ModifierType::ALT_MASK
                    | ModifierType::SUPER_MASK
                    | ModifierType::META_MASK
                    | ModifierType::HYPER_MASK,
            )
        {
            return Propagation::Proceed;
        }
        let ctrl = state.contains(ModifierType::CONTROL_MASK);
        let shift = state.contains(ModifierType::SHIFT_MASK);
        let direction = if key == Key::F3 && !ctrl {
            if shift {
                SelectionMove::Previous
            } else {
                SelectionMove::Next
            }
        } else if let Some(edge) = edge_move(key) {
            if shift || (!ctrl && !entry.upgrade().is_some_and(|q| q.text().is_empty())) {
                return Propagation::Proceed;
            }
            edge
        } else {
            return Propagation::Proceed;
        };
        if let (Some(list), Some(scroll), Some(total)) =
            (results.upgrade(), scrolled.upgrade(), ready_count())
        {
            let current = list.selected_row().map(|row| row.index() as usize);
            if let Some(next) = selection_index(current, total, direction) {
                select_result(&list, &scroll, next);
            }
        }
        Propagation::Stop
    });
    query.add_controller(keys.clone());
    keys
}

fn jump_unavailable_status() -> &'static str {
    "This result is searchable, but it has no terminal location and no retained output."
}

/// Palette widgets and bookmark state shared by the initial and continued rows.
struct CrossBlockHitRowContext<'a> {
    list_box: &'a gtk::ListBox,
    view: &'a Rc<TermView>,
    row_bookmark_buttons: &'a Rc<RefCell<Vec<(u64, gtk::ToggleButton)>>>,
    status_label: &'a gtk::Label,
    filter_entry: &'a gtk::SearchEntry,
    bookmark_changed: &'a BookmarkChangedCallback,
    bookmarked_filter: &'a gtk::ToggleButton,
}

fn append_hit_row(
    context: &CrossBlockHitRowContext<'_>,
    hit: &CrossBlockHit,
    jumpable: &std::collections::HashSet<(u64, bool)>,
) {
    let list_box = context.list_box;
    let view = context.view;
    let row_bookmark_buttons = context.row_bookmark_buttons;
    let status_label = context.status_label;
    let filter_entry = context.filter_entry;
    let bookmark_changed = context.bookmark_changed;
    let bookmarked_filter = context.bookmarked_filter;
    let surface = if hit.is_output { "out" } else { "cmd" };
    // A hit whose record has no location and no retained
    // output says so before the user activates it.
    let unreachable = if jumpable.contains(&(hit.block_id, hit.is_output)) {
        ""
    } else {
        " — location unavailable"
    };
    let preview = if hit.matched_line.as_ref().is_some_and(|line| line.clipped()) {
        " (preview)"
    } else {
        ""
    };
    let subtitle = format!(
        "{surface} L{}{preview}{unreachable}: {}",
        hit.line_no,
        gtk::glib::markup_escape_text(&hit.line_text)
    );
    let title = gtk::glib::markup_escape_text(&hit.cmd_preview);
    let row = adw::ActionRow::builder()
        .title(title.as_str())
        .title_lines(1)
        .subtitle(&subtitle)
        .subtitle_lines(2)
        .activatable(true)
        .build();
    row.set_tooltip_markup(Some(&format!("{title}\n{subtitle}")));
    let bookmark_button = crate::immediate_button::toggle();
    bookmark_button.set_icon_name("user-bookmarks-symbolic");
    bookmark_button.set_valign(gtk::Align::Center);
    bookmark_button.add_css_class("flat");
    sync_bookmark_button(&bookmark_button, view.is_record_bookmarked(hit.block_id));
    let record_id = hit.block_id;
    let view_for_bookmark = view.clone();
    // The registry owns each toggle. A strong callback reference would
    // retain every row's button and terminal even after closing the dialog.
    let buttons_for_bookmark = Rc::downgrade(row_bookmark_buttons);
    let status_for_bookmark = status_label.clone();
    let entry_for_bookmark = filter_entry.clone();
    let bookmark_changed = bookmark_changed.clone();
    let bookmarked_filter = bookmarked_filter.clone();
    bookmark_button.connect_clicked(move |button| {
        let Some(buttons_for_bookmark) = buttons_for_bookmark.upgrade() else {
            return;
        };
        let requested = button.is_active();
        let authoritative = match view_for_bookmark.set_record_bookmarked(record_id, requested) {
            Some(authoritative) => {
                for (id, sibling) in buttons_for_bookmark.borrow().iter() {
                    if *id == record_id {
                        sync_bookmark_button(sibling, authoritative);
                    }
                }
                Some(authoritative)
            }
            None => {
                sync_bookmark_button(button, false);
                set_announced_status(&status_for_bookmark, "That block is no longer retained.");
                None
            }
        };
        if let Some(authoritative) = authoritative {
            let callback = bookmark_changed.borrow().as_ref().and_then(Weak::upgrade);
            if let Some(callback) = callback {
                callback(authoritative, bookmarked_filter.is_active());
            }
        }
        entry_for_bookmark.grab_focus();
    });
    row.add_suffix(&bookmark_button);
    row_bookmark_buttons
        .borrow_mut()
        .push((record_id, bookmark_button));
    // Outcome at a glance: telling the failing `cargo build`
    // from the passing ones should not require visiting each.
    if let Some(outcome) = hit_outcome_label(hit) {
        let label = gtk::Label::new(Some(&outcome));
        label.add_css_class(hit_outcome_class(hit.exit_code));
        label.set_valign(gtk::Align::Center);
        // Let the match and the badge share even a narrow row. A long
        // directory component must not force the preview into one column.
        label.set_single_line_mode(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(36);
        label.set_tooltip_text(Some(&outcome));
        row.add_suffix(&label);
    }
    list_box.append(&row);
}

fn header_buttons() -> (gtk::Button, gtk::Button) {
    let refresh_button = crate::immediate_button::from_icon_name("view-refresh-symbolic");
    refresh_button.set_tooltip_text(Some("Refresh block search results (F5)"));
    refresh_button.update_property(&[
        gtk::accessible::Property::Label("Refresh block search results"),
        gtk::accessible::Property::KeyShortcuts("F5"),
    ]);
    let reset_button = crate::immediate_button::with_label("Reset");
    reset_button.set_tooltip_text(Some(
        "Reset query, scope, filters, result options, and comparison baseline",
    ));
    (refresh_button, reset_button)
}

fn filter_toggle(label: &str, tooltip: &str) -> gtk::ToggleButton {
    let toggle = crate::immediate_button::toggle();
    toggle.set_label(label);
    toggle.set_tooltip_text(Some(tooltip));
    toggle
}

fn mode_toggle(label: &str, hint: &str, shortcut: &str) -> gtk::ToggleButton {
    let toggle = filter_toggle(label, hint);
    toggle.update_property(&[
        gtk::accessible::Property::Description(hint),
        gtk::accessible::Property::KeyShortcuts(shortcut),
    ]);
    toggle
}

fn scroll_controls(row: &gtk::Box) -> gtk::ScrolledWindow {
    row.set_margin_start(12);
    row.set_margin_end(12);
    row.set_margin_bottom(6);
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(row)
        .build()
}

fn result_action(label: &str, hint: &str, shortcut: Option<&str>) -> gtk::Button {
    let button = crate::immediate_button::with_label(label);
    button.set_sensitive(false);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(hint));
    button.update_property(&[gtk::accessible::Property::Description(hint)]);
    if let Some(shortcut) = shortcut {
        button.update_property(&[gtk::accessible::Property::KeyShortcuts(shortcut)]);
    }
    button
}

fn search_is_frontmost(dialog: &adw::Dialog) -> bool {
    let Some(root) = dialog.root() else {
        return false;
    };
    // Libadwaita can leave the underlying dialog mapped, sensitive and
    // focused for the first frame of a stacked review.
    if let Some(window) = root.downcast_ref::<adw::ApplicationWindow>() {
        return window.visible_dialog().as_ref() == Some(dialog);
    }
    if let Some(window) = root.downcast_ref::<adw::Window>() {
        return window.visible_dialog().as_ref() == Some(dialog);
    }
    root.focus().is_some_and(|focus| focus.is_ancestor(dialog))
}

fn metadata_entry(
    placeholder: &str,
    hint: &str,
    width: i32,
    limit: usize,
    remembered: &str,
) -> gtk::Entry {
    // Keep an overflow character so a long or multiline paste cannot
    // silently turn into a valid prefix and widen the search.
    gtk::Entry::builder()
        .width_chars(width)
        .max_width_chars(width + 3)
        .max_length((limit + 1) as i32)
        .truncate_multiline(false)
        .placeholder_text(placeholder)
        .tooltip_text(hint)
        .text(remembered)
        .build()
}

fn bind_metadata_entry<T: 'static>(
    entry: &gtk::Entry,
    query: &gtk::SearchEntry,
    parse: fn(&str) -> Option<T>,
) -> FindInput {
    let input = FindInput::default();
    input.bind(entry);
    entry.connect_activate({
        let query = query.clone();
        let input = input.clone();
        move |entry| {
            let text = entry.text();
            if !input.composing() && (text.is_empty() || parse(&text).is_some()) {
                query.grab_focus();
            }
        }
    });
    input
}

// A delayed X11 PRIMARY event can collapse a selection made by an early
// Ctrl+A or Shift+Left back to its anchor before the editor maps. Keep the
// user's range until the next forwarded edit or the first map, whichever
// comes first. Mapped editors handle their own selections.
struct OpeningQuery {
    editor: Option<gtk::Text>,
    selection: Rc<Cell<Option<(i32, i32)>>>,
}

impl OpeningQuery {
    fn new(entry: &gtk::SearchEntry) -> Self {
        let editor = entry.delegate().and_downcast::<gtk::Text>();
        let selection = Rc::new(Cell::new(None));
        if let Some(text) = &editor {
            let changed = selection.clone();
            text.connect_changed(move |_| changed.set(None));
            let focus = selection.clone();
            text.connect_has_focus_notify(move |text| {
                if !text.is_focus() {
                    focus.set(None);
                }
            });
            let mapped = selection.clone();
            text.connect_map(move |text| {
                Self::restore(text, mapped.get());
                // The native sheet can grab focus again after mapping. Keep
                // the last opening caret through that grab only. A real edit,
                // focus move or mapped key invalidates the pending restore.
                let mapped = mapped.clone();
                let weak = text.downgrade();
                gtk::glib::idle_add_local_once(move || {
                    if let Some(text) = weak.upgrade() {
                        Self::restore(&text, mapped.take());
                    }
                });
            });
        }
        Self { editor, selection }
    }

    fn restore(text: &gtk::Text, selection: Option<(i32, i32)>) {
        if let Some((anchor, caret)) = selection {
            if !text.is_focus() {
                return;
            }
            // The late grab can still be selecting all or it may already
            // have lost PRIMARY, collapsing that selection to byte zero.
            if anchor == caret
                && text.selection_bound() == 0
                && (text.position() == 0 || text.position() == i32::from(text.text_length()))
            {
                text.set_position(caret);
            } else if text.position() == anchor && text.selection_bound() == anchor {
                text.select_region(anchor, caret);
            }
        }
    }

    fn opening_query_key(&self, forward: impl FnOnce() -> bool) -> bool {
        let Some(text) = self.editor.as_ref().filter(|t| t.is_focus()) else {
            return forward();
        };
        Self::restore(text, self.selection.take());
        if text.is_mapped() {
            return forward();
        }
        let handled = forward();
        if handled {
            self.selection
                .set(Some((text.selection_bound(), text.position())));
        }
        handled
    }
}

fn preserve_query_selection(
    dialog: &adw::Dialog,
    owner: &impl IsA<gtk::Widget>,
    entry: &gtk::SearchEntry,
) -> Option<impl Fn(&gtk::Text)> {
    let editor = entry.delegate().and_downcast::<gtk::Text>()?;
    // AdwDialog's compact breakpoints swap the floating sheet for a
    // bottom sheet between the first two frames. Start in that mode so
    // GTK cannot select the prefix as it reparents an already active
    // GtkText. A window may be active before its first allocation.
    if owner
        .root()
        .and_downcast::<gtk::Window>()
        .is_some_and(|host| {
            host.width() > 0 && host.height() > 0 && (host.width() <= 450 || host.height() <= 360)
        })
    {
        dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
        let weak = dialog.downgrade();
        // Switching presentation inside the map signal can detach the
        // sheet while GTK is still realizing its children. Hand control
        // back to Adwaita on the first frame after mapping instead.
        editor.add_tick_callback(move |editor, _| {
            if !editor.is_mapped() {
                return gtk::glib::ControlFlow::Continue;
            }
            if let Some(dialog) = weak.upgrade() {
                dialog.set_presentation_mode(adw::DialogPresentationMode::Auto);
            }
            gtk::glib::ControlFlow::Break
        });
    }
    // When resizing a mapped sheet, unparenting can lose the selection
    // even with a comparison on top. Preserve the original direction.
    let selection = Rc::new(Cell::new(None));
    let provider = Rc::new(RefCell::new(None));
    editor.connect_unmap({
        let selection = selection.clone();
        let provider = provider.clone();
        move |text| {
            if text.is_focus() || text.selection_bounds().is_some() {
                selection.set(Some((text.selection_bound(), text.position())));
                *provider.borrow_mut() = text
                    .selection_bounds()
                    .and_then(|_| text.primary_clipboard().content())
                    .map(|owner| owner.downgrade());
            }
        }
    });
    // The native focus grab may transiently select all before mapping.
    // Restore an insertion point before GtkText publishes that selection
    // over another application's PRIMARY.
    let keep_caret = {
        let selection = selection.clone();
        move |text: &gtk::Text| {
            let Some((anchor, caret)) = selection.get() else {
                return;
            };
            if anchor == caret
                && !text.is_mapped()
                && text.is_focus()
                && text.selection_bound() == 0
                && text.position() > 0
            {
                text.set_position(caret);
            }
        }
    };
    editor.connect_cursor_position_notify(keep_caret.clone());
    editor.connect_selection_bound_notify(keep_caret);
    let restore = move |text: &gtk::Text| {
        let Some((anchor, caret)) = selection.take() else {
            return;
        };
        let previous = provider.take().and_then(|weak| weak.upgrade());
        // GtkText can keep the old caret's blink tick across unmap.
        // Before forwarding the first edit, let it recheck blinking
        // while unmapped. Collapsing a new selection instead would
        // also change the target of a pending clipboard paste.
        if !text.is_mapped() && anchor == caret {
            text.notify("has-focus");
        }
        let current = (text.selection_bound(), text.position());
        if current == (anchor, caret) || (!text.is_focus() && anchor == caret) {
            return;
        }
        let primary = text.primary_clipboard();
        if anchor != caret
            && (!primary.is_local()
                || primary
                    .content()
                    .is_some_and(|p| Some(&p) != previous.as_ref()))
        {
            return;
        }
        text.select_region(anchor, caret);
        // GTK detaches the owning GtkText provider on unrealize, collapsing
        // its selection to the anchor. Only the focused editor reclaims it
        // automatically. Reattach that live provider while a comparison owns focus.
        if let Some(owner) = previous {
            if current == (anchor, anchor) && primary.is_local() && primary.content().is_none() {
                let _ = primary.set_content(Some(&owner));
            }
        }
    };
    editor.connect_map(restore.clone());
    Some(restore)
}

fn search_entry() -> gtk::SearchEntry {
    let filter_entry = gtk::SearchEntry::new();
    filter_entry.set_placeholder_text(Some("Browse blocks or type to search…"));
    filter_entry.set_tooltip_text(Some(
        "Next/previous result (F3/Shift+F3), first/last result (Ctrl+Home/End)",
    ));
    filter_entry.update_property(&[gtk::accessible::Property::KeyShortcuts(
        "F3 Shift+F3 Control+Home Control+End",
    )]);
    filter_entry.set_hexpand(true);
    filter_entry.set_margin_start(12);
    filter_entry.set_margin_end(12);
    filter_entry.set_margin_top(8);
    filter_entry.set_margin_bottom(8);
    filter_entry
}

pub(super) fn toggle(
    view: Rc<TermView>,
    dialog_slot: Rc<RefCell<Option<adw::Dialog>>>,
    snapshot_slot: Rc<RefCell<Option<adw::Dialog>>>,
    memory_slot: Rc<RefCell<Memory>>,
    shortcuts: crate::WindowShortcuts,
    on_export: impl Fn(SearchResults) -> Result<(), &'static str> + 'static,
) {
    let toggle_plan = {
        // Drop the immutable slot borrow before `force_close`: libadwaita may
        // synchronously emit `closed`, whose callback mutably clears the slot.
        let claimed = dialog_slot.borrow();
        dialog_toggle_plan(&claimed)
    };
    if let DialogTogglePlan::CloseExisting(dialog) = toggle_plan {
        close_sheet(&dialog);
        return;
    }
    let remembered = memory_slot.borrow().clone();

    let dialog = adw::Dialog::builder()
        .title("Search Blocks (ripgrep)")
        .content_width(800)
        .content_height(520)
        .build();
    dialog.add_css_class("workspace-dialog");

    let header_bar = adw::HeaderBar::new();
    let regex_toggle = filter_toggle(".*", "Treat the query as a regular expression");
    let case_toggle = filter_toggle("Aa", "Match case");
    let whole_word_toggle = filter_toggle("W", "Match whole words");
    let scope_dropdown = gtk::DropDown::from_strings(&["All", "Cmd", "Out"]);
    scope_dropdown.set_tooltip_text(Some("Search all text, commands only, or output only"));
    let (refresh_button, reset_button) = header_buttons();
    header_bar.pack_start(&refresh_button);
    header_bar.pack_start(&reset_button);
    let failed_toggle = filter_toggle(
        "Failed",
        "Only genuinely failed blocks (not user-interrupted commands)",
    );
    let slow_toggle = filter_toggle(
        "Slow",
        &format!(
            "At least {} ms. Combines with the Duration range.",
            crate::block_view::SLOW_BLOCK_THRESHOLD_MS
        ),
    );
    let bookmarked_toggle = filter_toggle(
        "Bookmarked",
        "Only bookmarked completed blocks; combines with other filters",
    );
    bookmarked_toggle.update_property(&[
        gtk::accessible::Property::Label("Bookmarked"),
        gtk::accessible::Property::Description(
            "Only bookmarked completed blocks; combines with other filters",
        ),
    ]);
    let background_toggle =
        filter_toggle("Background", "Only commandless background-output blocks");
    let one_per_block = mode_toggle(
        "One per block",
        "Show only the first matching line of each block before applying the result limit (Alt+I if unassigned).",
        "Alt+I",
    );
    let newest_first = mode_toggle(
        "Newest first",
        "Start with the most recent block. Keep lines within each block in their original order (Alt+N if unassigned).",
        "Alt+N",
    );

    let filter_entry = search_entry();
    let exit_label = gtk::Label::new(Some("Exit"));
    let exit_entry = metadata_entry(
        "Any",
        "Exit codes (0–255), e.g. 1,101,126-127. Leave blank for any. Enter returns to search.",
        9,
        EXIT_FILTER_LIMIT,
        &remembered.metadata.exit,
    );
    exit_label.set_mnemonic_widget(Some(&exit_entry));
    exit_entry.update_property(&[
        gtk::accessible::Property::Label("Exit code"),
        gtk::accessible::Property::Description(
            "One or more codes from 0 to 255, e.g. 1,101,126-127. Leave blank for any.",
        ),
    ]);
    let duration_label = gtk::Label::with_mnemonic("_Duration");
    let duration_hint = "Duration (Alt+D). Try 2s for at least two seconds, 500ms..2s for an inclusive range, or ..1.5s for a maximum. Numbers default to milliseconds. Clear for any duration. Enter returns to search.";
    let duration_entry = metadata_entry(
        "500ms..2s",
        duration_hint,
        11,
        DURATION_FILTER_LIMIT,
        &remembered.metadata.duration,
    );
    duration_label.set_mnemonic_widget(Some(&duration_entry));
    duration_entry.update_property(&[
        gtk::accessible::Property::Label("Duration"),
        gtk::accessible::Property::Description(duration_hint),
        gtk::accessible::Property::KeyShortcuts("Alt+D"),
    ]);
    let directory_label = gtk::Label::new(Some("Folder"));
    let directory_hint = "Folder (Alt+P if unassigned). Match part of the recorded working directory of foreground commands. Case and spaces matter. Enter paths without quotes or expansion. Clear for any folder. Enter returns to search.";
    let directory_entry = metadata_entry(
        "Part of path",
        directory_hint,
        13,
        DIRECTORY_FILTER_LIMIT,
        &remembered.metadata.directory,
    );
    directory_label.set_mnemonic_widget(Some(&directory_entry));
    directory_entry.update_property(&[
        gtk::accessible::Property::Label("Folder"),
        gtk::accessible::Property::Description(directory_hint),
        gtk::accessible::Property::KeyShortcuts("Alt+P"),
    ]);
    case_toggle.set_active(remembered.options.case_sensitive);
    regex_toggle.set_active(remembered.options.regex);
    whole_word_toggle.set_active(remembered.options.whole_word);
    scope_dropdown.set_selected(remembered.scope.index());
    failed_toggle.set_active(remembered.metadata.failed_only);
    slow_toggle.set_active(remembered.metadata.slow_only);
    bookmarked_toggle.set_active(remembered.metadata.bookmarked_only);
    background_toggle.set_active(remembered.metadata.background_only);
    one_per_block.set_active(remembered.metadata.mode.one_per_block);
    newest_first.set_active(remembered.metadata.mode.newest_first);
    filter_entry.set_text(&remembered.query);

    let list_box = gtk::ListBox::new();
    list_box.set_selection_mode(gtk::SelectionMode::Single);
    list_box.add_css_class("boxed-list");
    list_box.set_margin_start(12);
    list_box.set_margin_end(12);
    list_box.set_margin_bottom(12);

    let status_label = gtk::Label::new(Some(idle_status()));
    status_label.add_css_class("dim-label");
    status_label.set_accessible_role(gtk::AccessibleRole::Status);
    // GTK 4.14 stops deriving the accessible name from the text after
    // changing a label's role to Status. Keep visible and spoken counts equal.
    let sync_status = |label: &gtk::Label| {
        label.update_property(&[gtk::accessible::Property::Label(label.text().as_str())]);
    };
    sync_status(&status_label);
    status_label.connect_label_notify(sync_status);

    status_label.set_xalign(0.0);
    status_label.set_wrap(true);
    status_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status_label.set_margin_start(12);
    status_label.set_margin_end(12);
    status_label.set_margin_bottom(6);

    let scrolled = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&list_box)
        .build();
    // Keep the three groups independently scrollable on narrow sheets.
    let matching_controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    matching_controls.append(&scope_dropdown);
    matching_controls.append(&case_toggle);
    matching_controls.append(&regex_toggle);
    matching_controls.append(&whole_word_toggle);
    matching_controls.append(&bookmarked_toggle);
    matching_controls.append(&failed_toggle);
    matching_controls.append(&slow_toggle);
    matching_controls.append(&background_toggle);
    let metadata_controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    metadata_controls.append(&exit_label);
    metadata_controls.append(&exit_entry);
    metadata_controls.append(&duration_label);
    metadata_controls.append(&duration_entry);
    metadata_controls.append(&directory_label);
    directory_entry.set_hexpand(true);
    metadata_controls.append(&directory_entry);
    // The baseline belongs to this sheet only. Keep its stable ID across
    // filters and refreshes without saving an output snapshot in the pane.
    let baseline = Rc::new(Cell::new(None));
    let baseline_label = gtk::Label::new(None);
    baseline_label.set_visible(false);
    baseline_label.set_margin_start(12);
    baseline_label.set_margin_end(12);
    baseline_label.set_margin_bottom(6);
    baseline_label.set_xalign(0.0);
    baseline_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    baseline_label.add_css_class("heading");
    let baseline_button = result_action(
        "Set baseline",
        "Set the selected block as the comparison baseline across searches. Press again to clear it (Alt+B if unassigned).",
        Some("Alt+B"),
    );
    let compare_button = result_action(
        "Compare",
        "Compare output with the previous run of the same command in the same folder. With a baseline, compare both blocks in terminal order (Alt+R if unassigned).",
        Some("Alt+R"),
    );
    metadata_controls.append(&baseline_button);
    metadata_controls.append(&compare_button);

    let result_controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    result_controls.append(&one_per_block);
    result_controls.append(&newest_first);
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    result_controls.append(&spacer);
    let context_button = result_action(
        "Context",
        "Review the full matching line and up to two lines on either side in this command or output (Alt+K if unassigned).",
        Some("Alt+K"),
    );
    result_controls.append(&context_button);
    let copy_button = result_action(
        "Copy match",
        "Copy the full matching line, including text outside the preview (up to 64 KiB). Ctrl+Shift+C when assigned to Copy and no query text is selected.",
        None,
    );
    result_controls.append(&copy_button);
    let copy_matches_button = result_action(
        "Copy matches",
        &format!("Copy full lines in displayed order, including repeats and text outside previews (Alt+M if unassigned). Up to {CROSS_BLOCK_SEARCH_LIMIT} matches, 64 KiB total. Text is not redacted."),
        Some("Alt+M"),
    );
    result_controls.append(&copy_matches_button);
    let export_button = result_action(
        "Export results",
        &format!("Review whole blocks from up to {CROSS_BLOCK_SEARCH_LIMIT} displayed rows (Alt+E if unassigned). Each block appears once with its retained output, including lines outside the matches."),
        Some("Alt+E"),
    );
    result_controls.append(&export_button);
    let search_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // On narrow sheets a remembered directory can be outside the visible
    // metadata row. Signal the filter beside the query without echoing a path.
    let query_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let folder_indicator = gtk::Label::new(Some("Folder filter"));
    folder_indicator.set_margin_end(12);
    folder_indicator.add_css_class("accent");
    folder_indicator.set_tooltip_text(Some(directory_hint));
    directory_entry
        .bind_property("text", &folder_indicator, "visible")
        .transform_to(|_, value: String| Some(!value.is_empty()))
        .sync_create()
        .build();
    query_row.append(&filter_entry);
    query_row.append(&folder_indicator);
    search_box.append(&query_row);
    for row in [&matching_controls, &metadata_controls, &result_controls] {
        search_box.append(&scroll_controls(row));
    }
    search_box.append(&baseline_label);
    search_box.append(&status_label);
    search_box.append(&scrolled);

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(&search_box));
    dialog.set_child(Some(&toolbar_view));

    let hits: Rc<RefCell<Vec<CrossBlockHit>>> = Rc::new(RefCell::new(Vec::new()));
    let scan_incomplete = Rc::new(Cell::new(false));
    let row_bookmark_buttons: Rc<RefCell<Vec<(u64, gtk::ToggleButton)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let retained_hit: Rc<RefCell<Option<SelectionAnchor>>> = Rc::new(RefCell::new(None));
    let pending_rebuild: Rc<RefCell<Option<gtk::glib::SourceId>>> = Rc::new(RefCell::new(None));
    let pending_scan_continue: Rc<RefCell<Option<gtk::glib::SourceId>>> =
        Rc::new(RefCell::new(None));
    let pending_refresh_tick = Rc::new(RefCell::new(
        RefreshTickSlot::<gtk::TickCallbackId>::default(),
    ));
    let search_generation = Rc::new(Cell::new(0_u64));
    let observed_version = Rc::new(Cell::new(view.cross_block_search_version()));
    let result_lease = Rc::new(Cell::new(None));
    let results_current = {
        let view = Rc::downgrade(&view);
        let result_lease = result_lease.clone();
        let search_generation = search_generation.clone();
        let bookmarked_toggle = bookmarked_toggle.downgrade();
        Rc::new(move || {
            let (Some(view), Some(bookmarked_toggle)) =
                (view.upgrade(), bookmarked_toggle.upgrade())
            else {
                return false;
            };
            let version = view
                .cross_block_search_version()
                .for_results(bookmarked_toggle.is_active());
            result_lease.get().is_some_and(|(generation, scanned, _)| {
                generation == search_generation.get() && scanned == version
            })
        })
    };
    // Metadata-only rows represent whole blocks but have no lines to copy.
    // A partial scan or refresh can leave selected rows visible.
    let update_actions = {
        let results_current = results_current.clone();
        let scan_incomplete = scan_incomplete.clone();
        let filter_entry = filter_entry.clone();
        let context_button = context_button.clone();
        let copy_button = copy_button.clone();
        let copy_matches_button = copy_matches_button.clone();
        let export_button = export_button.clone();
        let baseline = baseline.clone();
        let baseline_button = baseline_button.clone();
        let compare_button = compare_button.clone();
        move |list: &gtk::ListBox| {
            let ready =
                list.row_at_index(0).is_some() && !scan_incomplete.get() && results_current();
            let selected = ready && list.selected_row().is_some();
            baseline_button.set_sensitive(selected || baseline.get().is_some());
            compare_button.set_sensitive(selected);
            let text_matches = ready && !filter_entry.text().is_empty();
            context_button.set_sensitive(selected && text_matches);
            copy_button.set_sensitive(selected && text_matches);
            copy_matches_button.set_sensitive(text_matches);
            export_button.set_sensitive(ready);
        }
    };
    let bookmark_changed: BookmarkChangedCallback = Rc::new(RefCell::new(None));
    {
        let hits = hits.clone();
        let scan_incomplete = scan_incomplete.clone();
        let status_label = status_label.clone();
        let filter_entry = filter_entry.clone();
        let update_actions = update_actions.clone();
        let result_lease = result_lease.clone();
        list_box.connect_row_selected(move |list, row| {
            update_actions(list);
            status_label.set_text(&search_status_for_query(
                hits.borrow().len(),
                row.map(|row| row.index() as usize),
                scan_incomplete.get(),
                filter_entry.text().as_str(),
                result_lease
                    .get()
                    .map(|(_, _, mode)| mode)
                    .unwrap_or_default(),
            ));
        });
    }
    let read_metadata = {
        let exit_entry = exit_entry.clone();
        let duration_entry = duration_entry.clone();
        let directory_entry = directory_entry.clone();
        let failed_toggle = failed_toggle.clone();
        let slow_toggle = slow_toggle.clone();
        let bookmarked_toggle = bookmarked_toggle.clone();
        let background_toggle = background_toggle.clone();
        let one_per_block = one_per_block.clone();
        let newest_first = newest_first.clone();
        move || Metadata {
            exit: exit_entry.text().to_string(),
            duration: duration_entry.text().to_string(),
            directory: directory_entry.text().to_string(),
            failed_only: failed_toggle.is_active(),
            slow_only: slow_toggle.is_active(),
            bookmarked_only: bookmarked_toggle.is_active(),
            background_only: background_toggle.is_active(),
            mode: ResultMode {
                one_per_block: one_per_block.is_active(),
                newest_first: newest_first.is_active(),
            },
        }
    };
    let rebuild = {
        let read_metadata = read_metadata.clone();
        let update_actions = update_actions.clone();
        let view = view.clone();
        let observed_version = observed_version.clone();
        let result_lease = result_lease.clone();
        let scrolled = scrolled.clone();
        let bookmarked_toggle = bookmarked_toggle.clone();
        let list_box = list_box.clone();
        let hits = hits.clone();
        let scan_incomplete = scan_incomplete.clone();
        let status_label = status_label.clone();
        let filter_entry = filter_entry.clone();
        let regex_toggle = regex_toggle.clone();
        let case_toggle = case_toggle.clone();
        let whole_word_toggle = whole_word_toggle.clone();
        let scope_dropdown = scope_dropdown.clone();
        let retained_hit = retained_hit.clone();
        let row_bookmark_buttons = row_bookmark_buttons.clone();
        let bookmark_changed = bookmark_changed.clone();
        let bookmarked_filter = bookmarked_toggle.clone();
        let search_generation = search_generation.clone();
        let pending_scan_continue = pending_scan_continue.clone();
        Rc::new(move || {
            if let Some(source) = pending_scan_continue.borrow_mut().take() {
                source.remove();
            }
            let generation = search_generation.get();
            let current = view.cross_block_search_version();
            observed_version.set(current);
            let version = current.for_results(bookmarked_toggle.is_active());
            // Removing a selected row can synchronously update actions while
            // other rows still belong to the previous scan.
            result_lease.set(None);
            let query = filter_entry.text().to_string();
            // The stale rows remain navigable during the refresh debounce.
            // Capture again when the rebuild actually executes so a key move
            // in that interval becomes the selection we restore.
            let retained_hit = retained_hit.borrow_mut().take().map(|scheduled| {
                SelectionAnchor::capture(&list_box, &hits.borrow()).unwrap_or(scheduled)
            });
            let options = crate::block_view::CrossBlockSearchOptions {
                case_sensitive: case_toggle.is_active(),
                regex: regex_toggle.is_active(),
                whole_word: whole_word_toggle.is_active(),
            };
            while let Some(child) = list_box.first_child() {
                list_box.remove(&child);
            }
            row_bookmark_buttons.borrow_mut().clear();
            let metadata = read_metadata();
            let mode = metadata.mode;
            let filters = match metadata.filters(&query) {
                Ok(filters) => filters,
                Err(message) => {
                    hits.borrow_mut().clear();
                    scan_incomplete.set(false);
                    status_label.set_text(message);
                    return;
                }
            };

            let scope =
                crate::block_view::CrossBlockSearchScope::from_index(scope_dropdown.selected());
            match view.cross_block_search_in_scope(
                &query,
                options,
                scope,
                CROSS_BLOCK_SEARCH_LIMIT,
                &filters,
            ) {
                Ok(report) => {
                    let resume = report.resume.clone();
                    let results = report.hits;
                    scan_incomplete.set(report.scan_incomplete);
                    let total = results.len();
                    let status = overlay_scan_status(
                        total,
                        None,
                        report.scan_incomplete,
                        || view.bookmarked_empty_search_status(&query, scope, &filters),
                        &query,
                        mode,
                    );
                    status_label.set_text(&status);
                    let jumpable = view.jumpable_search_hits(&results);
                    for hit in &results {
                        append_hit_row(
                            &CrossBlockHitRowContext {
                                list_box: &list_box,
                                view: &view,
                                row_bookmark_buttons: &row_bookmark_buttons,
                                status_label: &status_label,
                                filter_entry: &filter_entry,
                                bookmark_changed: &bookmark_changed,
                                bookmarked_filter: &bookmarked_filter,
                            },
                            hit,
                            &jumpable,
                        );
                    }
                    let selected = refresh_selection_index(
                        &results,
                        retained_hit.as_ref(),
                        report.scan_incomplete,
                    );
                    *hits.borrow_mut() = results;
                    // Export and navigation must use the order of the rows
                    // that finished scanning, even during a later refresh.
                    result_lease.set(Some((generation, version, mode)));
                    if let Some(index) = selected {
                        select_result(&list_box, &scrolled, index);
                    }
                    update_actions(&list_box);

                    if let Some(initial_resume) = resume {
                        let scrolled = scrolled.clone();
                        let update_actions = update_actions.clone();
                        let mut awaiting_selection = selected.is_none();
                        let cursor = Rc::new(RefCell::new(Some(initial_resume)));
                        let view = view.clone();
                        let list_box = list_box.clone();
                        let hits = hits.clone();
                        let scan_incomplete = scan_incomplete.clone();
                        let status_label = status_label.clone();
                        let search_generation = search_generation.clone();
                        let pending_scan_continue = pending_scan_continue.clone();
                        let row_bookmark_buttons = row_bookmark_buttons.clone();
                        let filter_entry = filter_entry.clone();
                        let bookmark_changed = bookmark_changed.clone();
                        let bookmarked_filter = bookmarked_filter.clone();
                        let query = query.clone();
                        let pending_scan_continue_idle = pending_scan_continue.clone();
                        let source = gtk::glib::idle_add_local(move || {
                            if !crate::block_view::cross_block_search_continue_is_current(
                                generation,
                                search_generation.get(),
                                cursor.borrow().is_some(),
                            ) {
                                pending_scan_continue_idle.borrow_mut().take();
                                return gtk::glib::ControlFlow::Break;
                            }
                            // Record indices cannot be resumed after retention rotates.
                            if view
                                .cross_block_search_version()
                                .for_results(filters.bookmarked_only)
                                != version
                            {
                                pending_scan_continue_idle.borrow_mut().take();
                                return gtk::glib::ControlFlow::Break;
                            }
                            let Some(resume) = cursor.borrow().clone() else {
                                pending_scan_continue_idle.borrow_mut().take();
                                return gtk::glib::ControlFlow::Break;
                            };
                            let already = hits.borrow().len();
                            if already >= CROSS_BLOCK_SEARCH_LIMIT {
                                scan_incomplete.set(false);
                                update_actions(&list_box);
                                status_label.set_text(&search_status_for_query(
                                    already,
                                    list_box.selected_row().map(|row| row.index() as usize),
                                    false,
                                    &query,
                                    mode,
                                ));
                                pending_scan_continue_idle.borrow_mut().take();
                                return gtk::glib::ControlFlow::Break;
                            }
                            let remaining = CROSS_BLOCK_SEARCH_LIMIT - already;
                            match view.cross_block_search_in_scope_from(
                                &query,
                                options,
                                scope,
                                remaining,
                                &filters,
                                Some(&resume),
                            ) {
                                Ok(more) => {
                                    let jumpable = view.jumpable_search_hits(&more.hits);
                                    for hit in more.hits.iter() {
                                        append_hit_row(
                                            &CrossBlockHitRowContext {
                                                list_box: &list_box,
                                                view: &view,
                                                row_bookmark_buttons: &row_bookmark_buttons,
                                                status_label: &status_label,
                                                filter_entry: &filter_entry,
                                                bookmark_changed: &bookmark_changed,
                                                bookmarked_filter: &bookmarked_filter,
                                            },
                                            hit,
                                            &jumpable,
                                        );
                                    }
                                    hits.borrow_mut().extend(more.hits.iter().cloned());
                                    let total = hits.borrow().len();
                                    scan_incomplete.set(more.scan_incomplete);
                                    // A user choice made during the scan wins.
                                    if awaiting_selection && list_box.selected_row().is_some() {
                                        awaiting_selection = false;
                                    }
                                    if awaiting_selection {
                                        let index = refresh_selection_index(
                                            &hits.borrow(),
                                            retained_hit.as_ref(),
                                            more.scan_incomplete,
                                        );
                                        if let Some(index) = index {
                                            awaiting_selection = false;
                                            select_result(&list_box, &scrolled, index);
                                        }
                                    }
                                    update_actions(&list_box);
                                    status_label.set_text(&overlay_scan_status(
                                        total,
                                        list_box.selected_row().map(|row| row.index() as usize),
                                        more.scan_incomplete,
                                        || {
                                            view.bookmarked_empty_search_status(
                                                &query, scope, &filters,
                                            )
                                        },
                                        &query,
                                        mode,
                                    ));
                                    *cursor.borrow_mut() = more.resume;
                                    if cursor.borrow().is_some() {
                                        gtk::glib::ControlFlow::Continue
                                    } else {
                                        pending_scan_continue_idle.borrow_mut().take();
                                        gtk::glib::ControlFlow::Break
                                    }
                                }
                                Err(_) => {
                                    pending_scan_continue_idle.borrow_mut().take();
                                    gtk::glib::ControlFlow::Break
                                }
                            }
                        });
                        *pending_scan_continue.borrow_mut() = Some(source);
                    }
                }
                Err(error) => {
                    hits.borrow_mut().clear();
                    scan_incomplete.set(false);
                    status_label.set_text(&format!("Bad regex: {error}"));
                }
            }
        })
    };

    let schedule_rebuild = {
        let read_metadata = read_metadata.clone();
        let update_actions = update_actions.clone();
        let pending_rebuild = pending_rebuild.clone();
        let pending_scan_continue = pending_scan_continue.clone();
        let pending_refresh_tick = pending_refresh_tick.clone();
        let search_generation = search_generation.clone();
        let rebuild = rebuild.clone();
        let hits = hits.clone();
        let scan_incomplete = scan_incomplete.clone();
        let row_bookmark_buttons = row_bookmark_buttons.clone();
        let list_box = list_box.clone();
        let status_label = status_label.clone();
        let filter_entry = filter_entry.clone();
        let retained_hit = retained_hit.clone();
        Rc::new(move |preserve_selection: bool| {
            cancel_refresh_tick(pending_refresh_tick.as_ref());
            let generation = search_generation.get().wrapping_add(1);
            search_generation.set(generation);
            update_actions(&list_box);
            if let Some(source) = pending_rebuild.borrow_mut().take() {
                source.remove();
            }
            if let Some(source) = pending_scan_continue.borrow_mut().take() {
                source.remove();
            }

            *retained_hit.borrow_mut() = if preserve_selection {
                SelectionAnchor::capture(&list_box, &hits.borrow())
            } else {
                None
            };
            if let Err(message) = read_metadata().filters(filter_entry.text().as_str()) {
                while let Some(child) = list_box.first_child() {
                    list_box.remove(&child);
                }
                hits.borrow_mut().clear();
                row_bookmark_buttons.borrow_mut().clear();
                scan_incomplete.set(false);
                status_label.set_text(message);
                return;
            }
            if preserve_selection {
                status_label.set_text(refresh_status());
            } else {
                while let Some(child) = list_box.first_child() {
                    list_box.remove(&child);
                }
                hits.borrow_mut().clear();
                row_bookmark_buttons.borrow_mut().clear();
                status_label.set_text("Searching blocks…");
            }

            let pending_slot = pending_rebuild.clone();
            let pending_clear = pending_rebuild.clone();
            let search_generation = search_generation.clone();
            let rebuild = rebuild.clone();
            let source = gtk::glib::timeout_add_local(CROSS_BLOCK_SEARCH_DEBOUNCE, move || {
                if search_generation.get() == generation {
                    rebuild();
                    // A stale callback must never clear a newer timeout.
                    pending_clear.borrow_mut().take();
                }
                gtk::glib::ControlFlow::Break
            });
            *pending_slot.borrow_mut() = Some(source);
        })
    };
    let bookmark_changed_callback: Rc<dyn Fn(bool, bool)> = {
        let view = view.clone();
        let observed_version = observed_version.clone();
        let schedule_rebuild = schedule_rebuild.clone();
        let status_label = status_label.clone();
        Rc::new(move |bookmarked, bookmarked_filter_active| {
            // The mutation itself advanced the cheap version. Synchronize the
            // poll now so it cannot enqueue a duplicate 500 ms refresh. If the
            // result set depends on bookmarks, enqueue the ordinary
            // selection-preserving rebuild immediately.
            observed_version.set(
                observed_version
                    .get()
                    .with_bookmarks_from(view.cross_block_search_version()),
            );
            if bookmarked_filter_active {
                schedule_rebuild(true);
            }
            set_announced_status(
                &status_label,
                bookmark_change_status(bookmarked, bookmarked_filter_active),
            );
        })
    };
    *bookmark_changed.borrow_mut() = Some(Rc::downgrade(&bookmark_changed_callback));

    {
        // The refresh source and dialog own the rebuild callback. It in turn
        // owns the controls it reads, so their signals must borrow it weakly.
        let schedule_rebuild = Rc::downgrade(&schedule_rebuild);
        let invalidate = move || {
            if let Some(schedule) = schedule_rebuild.upgrade() {
                schedule(false);
            }
        };
        // Drop the old rows immediately. The rebuild already has its own debounce.
        let edited = invalidate.clone();
        filter_entry.connect_changed(move |_| edited());
        for entry in [&exit_entry, &duration_entry, &directory_entry] {
            let edited = invalidate.clone();
            entry.connect_changed(move |_| edited());
        }
        let filter_entry = filter_entry.clone();
        let option_changed = move || {
            invalidate();
            filter_entry.grab_focus();
        };
        for toggle in [
            &regex_toggle,
            &case_toggle,
            &whole_word_toggle,
            &failed_toggle,
            &slow_toggle,
            &bookmarked_toggle,
            &background_toggle,
            &one_per_block,
            &newest_first,
        ] {
            let changed = option_changed.clone();
            toggle.connect_toggled(move |_| changed());
        }
        scope_dropdown.connect_selected_notify(move |_| option_changed());
    }
    {
        let filter_entry = filter_entry.clone();
        let case_toggle = case_toggle.clone();
        let regex_toggle = regex_toggle.clone();
        let whole_word_toggle = whole_word_toggle.clone();
        let scope_dropdown = scope_dropdown.clone();
        let failed_toggle = failed_toggle.clone();
        let slow_toggle = slow_toggle.clone();
        let bookmarked_toggle = bookmarked_toggle.clone();
        let background_toggle = background_toggle.clone();
        let one_per_block = one_per_block.clone();
        let newest_first = newest_first.clone();
        let fields = [
            exit_entry.clone(),
            duration_entry.clone(),
            directory_entry.clone(),
        ];
        let baseline = baseline.clone();
        let baseline_button = baseline_button.clone();
        let baseline_label = baseline_label.clone();
        let compare_button = compare_button.clone();
        reset_button.connect_clicked(move |_| {
            if baseline.get().is_some() {
                show_baseline(&baseline_button, &baseline_label, &baseline, None);
                baseline_button.set_sensitive(compare_button.is_sensitive());
            }
            filter_entry.set_text("");
            for entry in &fields {
                entry.set_text("");
            }
            case_toggle.set_active(false);
            regex_toggle.set_active(false);
            whole_word_toggle.set_active(false);
            scope_dropdown.set_selected(crate::block_view::CrossBlockSearchScope::All.index());
            failed_toggle.set_active(false);
            slow_toggle.set_active(false);
            bookmarked_toggle.set_active(false);
            background_toggle.set_active(false);
            one_per_block.set_active(false);
            newest_first.set_active(false);
            filter_entry.grab_focus();
        });
    }

    // Probe finalized-record identity and bookmark revision without cloning
    // terminal content. A completion, same-length retention rotation, or
    // external bookmark change refreshes the open picker while preserving the
    // exact selected hit when it still exists.
    {
        let view = view.clone();
        let observed_version = observed_version.clone();
        let pending_rebuild = pending_rebuild.clone();
        let pending_scan_continue = pending_scan_continue.clone();
        let pending_refresh_tick = pending_refresh_tick.clone();
        let search_generation = search_generation.clone();
        let retained_hit = retained_hit.clone();
        let list_box = list_box.clone();
        let hits = hits.clone();
        let status_label = status_label.clone();
        let filter_entry = filter_entry.clone();
        let rebuild = rebuild.clone();
        refresh_button.connect_clicked(move |_| {
            // The button is the single manual-refresh path. Synchronize the
            // cheap probe first, cancel any pending debounced intent refresh,
            // and retain the current stable row. Rebuild after one frame has
            // painted the Status update, rather than hiding "Refreshing…" in
            // the same synchronous callback or waiting for the ordinary
            // 150 ms debounce.
            cancel_refresh_tick(pending_refresh_tick.as_ref());
            observed_version.set(view.cross_block_search_version());
            let generation = search_generation.get().wrapping_add(1);
            search_generation.set(generation);
            update_actions(&list_box);
            if let Some(source) = pending_rebuild.borrow_mut().take() {
                source.remove();
            }
            if let Some(source) = pending_scan_continue.borrow_mut().take() {
                source.remove();
            }
            *retained_hit.borrow_mut() = SelectionAnchor::capture(&list_box, &hits.borrow());
            status_label.set_text(refresh_status());
            status_label.announce(
                refresh_status(),
                gtk::AccessibleAnnouncementPriority::Medium,
            );
            filter_entry.grab_focus();

            let tick_slot = pending_refresh_tick.clone();
            let search_generation = search_generation.clone();
            let rebuild = rebuild.clone();
            let tick_id = status_label.add_tick_callback(move |_, _| {
                if !tick_slot.borrow_mut().mark_fired(generation) {
                    return gtk::glib::ControlFlow::Break;
                }
                // Tick callbacks run before this frame's layout/paint. An
                // idle source cannot run until that frame-clock dispatch
                // returns, so the status has one drawable/accessibility frame
                // before the synchronous bounded scan replaces it.
                let tick_slot = tick_slot.clone();
                let search_generation = search_generation.clone();
                let rebuild = rebuild.clone();
                gtk::glib::idle_add_local_once(move || {
                    tick_slot.borrow_mut().finish_fired(generation);
                    if search_generation.get() == generation {
                        rebuild();
                    }
                });
                gtk::glib::ControlFlow::Break
            });
            let replaced = pending_refresh_tick
                .borrow_mut()
                .replace(generation, tick_id);
            if let Some(id) = replaced {
                // Keep callback destruction outside the RefCell borrow.
                id.remove();
            }
        });
    }
    let refresh_source = {
        let view = view.clone();
        let observed_version = observed_version.clone();
        let schedule_rebuild = schedule_rebuild.clone();
        gtk::glib::timeout_add_local(CROSS_BLOCK_SEARCH_REFRESH_INTERVAL, move || {
            let current = view.cross_block_search_version();
            if current != observed_version.get() {
                observed_version.set(current);
                schedule_rebuild(true);
            }
            gtk::glib::ControlFlow::Continue
        })
    };
    let refresh_source = Rc::new(Cell::new(Some(refresh_source)));

    let find_input = FindInput::default();
    find_input.bind(&filter_entry);
    let inputs = [
        find_input.clone(),
        bind_metadata_entry(&exit_entry, &filter_entry, ExitCodes::parse),
        bind_metadata_entry(&duration_entry, &filter_entry, DurationFilter::parse),
        bind_metadata_entry(&directory_entry, &filter_entry, DirectoryFilter::parse),
    ];
    bind_query_navigation(&filter_entry, &list_box, &scrolled, find_input, {
        let results_current = results_current.clone();
        let hits = hits.clone();
        let scan_incomplete = scan_incomplete.clone();
        move || (!scan_incomplete.get() && results_current()).then(|| hits.borrow().len())
    });

    // The keyboard and pointer take the same synchronous path. Check the
    // current result lease again at activation, including while F5 leaves
    // the old rows visible. Never use the row's shortened display string.
    let closing = Rc::new(Cell::new(false));
    let dialog_ready = {
        let dialog = dialog.downgrade();
        let closing = closing.clone();
        let inputs = inputs.clone();
        move |button: &gtk::Button| {
            !closing.get()
                && button.is_mapped()
                && button.is_sensitive()
                && dialog.upgrade().is_some_and(|dialog| {
                    dialog.is_mapped() && dialog.is_sensitive() && search_is_frontmost(&dialog)
                })
                && !inputs.iter().any(FindInput::resume_preedit)
        }
    };
    let action_ready = {
        let dialog_ready = dialog_ready.clone();
        let results_current = results_current.clone();
        let scan_incomplete = scan_incomplete.clone();
        let status = status_label.clone();
        move |button: &gtk::Button, wait_message: &str| {
            if !dialog_ready(button) {
                return false;
            }
            if scan_incomplete.get() || !results_current() {
                set_announced_status(&status, wait_message);
                return false;
            }
            true
        }
    };
    let selected_index = {
        let list = list_box.downgrade();
        move || {
            list.upgrade()?
                .selected_row()
                .map(|row| row.index() as usize)
        }
    };
    baseline_button.connect_clicked({
        let baseline = baseline.clone();
        let compare_button = compare_button.clone();
        let hits = hits.clone();
        let selected_index = selected_index.clone();
        let action_ready = action_ready.clone();
        move |button| {
            // Clearing needs no result, including after an invalid query.
            if baseline.get().is_some() {
                if dialog_ready(button) {
                    show_baseline(button, &baseline_label, &baseline, None);
                    button.set_sensitive(compare_button.is_sensitive());
                }
                return;
            }
            if !action_ready(
                button,
                "Wait for the search to finish before setting a baseline.",
            ) {
                return;
            }
            let selection = selected_index().and_then(|index| {
                hits.borrow()
                    .get(index)
                    .map(|hit| (hit.block_id, baseline_description(hit)))
            });
            if selection.is_some() {
                show_baseline(button, &baseline_label, &baseline, selection);
            }
        }
    });
    compare_button.connect_clicked({
        let view = Rc::downgrade(&view);
        let dialog = dialog.downgrade();
        let query = filter_entry.clone();
        let baseline = baseline.clone();
        let action_ready = action_ready.clone();
        let hits = hits.clone();
        let status = status_label.clone();
        move |button| {
            if !action_ready(button, "Wait for the search to finish before comparing.") {
                return;
            }
            // Presenting the review can synchronously move focus or rebuild
            // the list. Only pass IDs, never a row or a borrowed hit.
            let current =
                selected_index().and_then(|index| hits.borrow().get(index).map(|hit| hit.block_id));
            let (Some(view), Some(dialog), Some(current)) =
                (view.upgrade(), dialog.upgrade(), current)
            else {
                return;
            };
            // After a metadata edit, AdwDialog remembers the internal
            // GtkText. Restoring it directly selects the entire query.
            // SearchEntry's focus implementation preserves the selection.
            let restore_query = dialog
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| query_has_focus(&focus, &query));
            if restore_query {
                dialog.set_focus(Some(&query));
            }
            if let Err(message) = view.compare_search_result(current, baseline.get()) {
                if restore_query {
                    query.grab_focus();
                }
                set_announced_status(&status, message);
            } else if restore_query {
                let review = dialog.root().and_then(|host| {
                    if let Some(window) = host.downcast_ref::<adw::ApplicationWindow>() {
                        window.visible_dialog()
                    } else {
                        host.downcast_ref::<adw::Window>()?.visible_dialog()
                    }
                });
                if let Some(review) = review.filter(|review| *review != dialog) {
                    match_context::restore_query_on_close(&dialog, &query, &review);
                }
            }
        }
    });
    export_button.connect_clicked({
        let action_ready = action_ready.clone();
        let hits = hits.clone();
        let status = status_label.clone();
        let result_lease = result_lease.clone();
        move |button| {
            if !action_ready(button, "Wait for the search to finish before exporting.") {
                return;
            }
            let Some((_, _, mode)) = result_lease.get() else {
                return;
            };
            // The review may synchronously change focus, search or pane
            // state. Release the row borrow and pass only the frozen IDs.
            let selection = export_selection(&hits.borrow(), mode);
            if let Err(message) = selection.and_then(&on_export) {
                set_announced_status(&status, message);
            }
        }
    });
    context_button.connect_clicked({
        let dialog = dialog.downgrade();
        let query = filter_entry.downgrade();
        let view = Rc::downgrade(&view);
        let list = list_box.downgrade();
        let bindings = shortcuts.map.clone();
        let status = status_label.clone();
        let hits = hits.clone();
        let action_ready = action_ready.clone();
        move |button| {
            if !action_ready(
                button,
                "Wait for the search to finish before reviewing context.",
            ) {
                return;
            }
            let (Some(dialog), Some(query), Some(view), Some(list)) = (
                dialog.upgrade(),
                query.upgrade(),
                view.upgrade(),
                list.upgrade(),
            ) else {
                return;
            };
            let Some(row) = list.selected_row() else {
                return;
            };
            let context = {
                let hits = hits.borrow();
                let Some(hit) = hits.get(row.index() as usize) else {
                    return;
                };
                view.cross_block_match_context(hit)
            };
            match context {
                Ok(context) => match_context::present(&dialog, &query, context, bindings.clone()),
                Err(message) => set_announced_status(&status, message),
            }
        }
    });
    let copy_lines = {
        let view = Rc::downgrade(&view);
        let list_box = list_box.downgrade();
        let filter_entry = filter_entry.downgrade();
        let hits = hits.clone();
        let status = status_label.clone();
        move |button: &gtk::Button, all: bool| {
            if !action_ready(button, "Wait for the search to finish before copying.")
                || filter_entry
                    .upgrade()
                    .is_none_or(|entry| entry.text().is_empty())
            {
                return;
            }
            let Some(view) = view.upgrade() else {
                return;
            };
            // Drop the result borrow before touching the system clipboard.
            // Its observers can edit the query and invalidate the list.
            let (result, count) = {
                let hits = hits.borrow();
                if hits.is_empty() {
                    return;
                }
                let result = if all {
                    view.cross_block_match_lines(&hits)
                } else {
                    let Some(row) = list_box.upgrade().and_then(|list| list.selected_row()) else {
                        return;
                    };
                    let Some(hit) = hits.get(row.index() as usize) else {
                        return;
                    };
                    view.cross_block_match_line(hit)
                };
                (result, hits.len())
            };
            match result {
                Ok(text) => {
                    button.clipboard().set_text(&text);
                    if all {
                        set_announced_status(&status, &copied_matches_status(count));
                    } else {
                        set_announced_status(&status, "Copied the full matching line.");
                    }
                }
                Err(message) => set_announced_status(&status, message),
            }
        }
    };
    copy_button.connect_clicked({
        let copy_lines = copy_lines.clone();
        move |button| copy_lines(button, false)
    });
    copy_matches_button.connect_clicked(move |button| copy_lines(button, true));

    let jump = {
        let view = view.clone();
        let hits = hits.clone();
        let filter_entry = filter_entry.clone();
        let regex_toggle = regex_toggle.clone();
        let case_toggle = case_toggle.clone();
        let whole_word_toggle = whole_word_toggle.clone();
        let status_label = status_label.clone();
        Rc::new(move |index: usize| -> JumpOutcome {
            let Some(hit) = hits.borrow().get(index).cloned() else {
                return JumpOutcome::KeepOpen;
            };
            // Retain arrow navigation during a refresh, but never apply an
            // occurrence from the old result list to a different record set.
            if !results_current() {
                status_label.set_text(refresh_status());
                filter_entry.grab_focus();
                return JumpOutcome::KeepOpen;
            }
            let pattern = filter_entry.text().to_string();
            let options = crate::block_view::CrossBlockSearchOptions {
                case_sensitive: case_toggle.is_active(),
                regex: regex_toggle.is_active(),
                whole_word: whole_word_toggle.is_active(),
            };
            let outcome = jump_outcome(view.navigate_to_record_id(hit.block_id, hit.is_output));
            match outcome {
                JumpOutcome::Close => {
                    // The surface has already scrolled and taken focus. A
                    // highlight that cannot be set is not a reason to strand
                    // this modal over it.
                    if !pattern.is_empty() {
                        view.focus_match_in_block(
                            hit.block_id,
                            &pattern,
                            options,
                            hit.is_output,
                            hit.occurrence,
                        );
                    }
                }
                JumpOutcome::KeepOpen => status_label.set_text(jump_unavailable_status()),
                JumpOutcome::ShowSnapshot(_) => {}
            }
            outcome
        })
    };

    // Both the list and the keyboard controller belong to the dialog.
    // Neither may keep its parent alive through a signal handler.
    let close = {
        let dialog = dialog.downgrade();
        let closing = closing.clone();
        move || {
            closing.set(true);
            if let Some(dialog) = dialog.upgrade() {
                close_sheet(&dialog);
            }
        }
    };
    let apply_jump_outcome = {
        let view = view.clone();
        let close = close.clone();
        let status_label = status_label.clone();
        Rc::new(move |outcome: JumpOutcome| match outcome {
            JumpOutcome::Close => close(),
            // The budget can evict a snapshot between the search that found it
            // and this activation, so the palette closes only once the view is
            // actually up; otherwise it stays open to say what happened.
            JumpOutcome::ShowSnapshot(record_id) => {
                match record_snapshot::present(&view, &snapshot_slot, record_id) {
                    Some(notice) => status_label.set_text(notice),
                    None => close(),
                }
            }
            JumpOutcome::KeepOpen => {}
        })
    };

    {
        let jump = jump.clone();
        let apply_jump_outcome = apply_jump_outcome.clone();
        list_box.connect_row_activated(move |_, row| {
            apply_jump_outcome(jump(row.index() as usize));
        });
    }

    let parent = view.widget();
    let restore_query = preserve_query_selection(&dialog, &parent, &filter_entry);
    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let refresh_key_latch = Rc::new(RefCell::new(RefreshKeyLatch::default()));
    let bookmark_key_latch = Rc::new(RefCell::new(BookmarkKeyLatch::default()));
    {
        let view = view.clone();
        let list_box = list_box.clone();
        let scrolled = scrolled.clone();
        let hits = hits.clone();
        let filter_entry = filter_entry.clone();
        let jump = jump.clone();
        let apply_jump_outcome = apply_jump_outcome.clone();
        let case_toggle = case_toggle.clone();
        let regex_toggle = regex_toggle.clone();
        let whole_word_toggle = whole_word_toggle.clone();
        let scope_dropdown = scope_dropdown.clone();
        let reset_button = reset_button.clone();
        let refresh_button = refresh_button.clone();
        let refresh_key_latch = refresh_key_latch.clone();
        let bookmark_key_latch = bookmark_key_latch.clone();
        let row_bookmark_buttons = row_bookmark_buttons.clone();
        let bookmarked_toggle = bookmarked_toggle.clone();
        let bookmark_changed_callback = bookmark_changed_callback.clone();
        let shortcuts = shortcuts.clone();
        let closing = closing.clone();
        let opening = OpeningQuery::new(&filter_entry);
        key_controller.connect_key_pressed(move |controller, key, code, state| {
            use gtk::gdk::{Key, ModifierType};
            if closing.get() {
                return gtk::glib::Propagation::Stop;
            }
            // During a sheet swap GTK can deliver edits before the next
            // map. Restore once before the edit so an intentional Ctrl+A
            // survives and mapping cannot rewind the new caret.
            if let (Some(restore), Some(text)) = (&restore_query, &opening.editor) {
                if !text.is_mapped()
                    && text.is_focus()
                    && controller
                        .current_event()
                        .and_then(|event| event.downcast::<gtk::gdk::KeyEvent>().ok())
                        .is_some_and(|event| !event.is_modifier())
                {
                    restore(text);
                }
            }
            if inputs.iter().any(FindInput::composing) {
                return forward_opening_key(controller).into();
            }
            // A modal owns its shortcuts. Only the pane search binding
            // may toggle this sheet. Never dispatch unrelated window actions.
            let action = crate::keybindings::chord_from_gdk(key, state)
                .and_then(|chord| shortcuts.map.borrow().lookup(&chord));
            let toggle = action == Some(crate::keybindings::Action::CrossBlockSearch);
            let press = shortcuts.toggles.borrow_mut().press(code, toggle);
            match press {
                crate::WindowToggleKeyPress::DispatchToggle => {
                    close();
                    return gtk::glib::Propagation::Stop;
                }
                crate::WindowToggleKeyPress::SuppressHeldRepeat => {
                    return gtk::glib::Propagation::Stop;
                }
                crate::WindowToggleKeyPress::Proceed => {}
            }
            if matches!(key, Key::d | Key::D)
                && state & gtk::accelerator_get_default_mod_mask() == ModifierType::ALT_MASK
            {
                duration_entry.grab_focus();
                return gtk::glib::Propagation::Stop;
            }
            if is_unassigned_alt_key(key, Key::p, state, action) {
                directory_entry.grab_focus();
                return gtk::glib::Propagation::Stop;
            }
            for (letter, toggle) in [(Key::i, &one_per_block), (Key::n, &newest_first)] {
                if is_unassigned_alt_key(key, letter, state, action) {
                    toggle.set_active(!toggle.is_active());
                    return gtk::glib::Propagation::Stop;
                }
            }
            for (letter, button) in [
                (Key::k, &context_button),
                (Key::m, &copy_matches_button),
                (Key::e, &export_button),
                (Key::r, &compare_button),
            ] {
                if is_unassigned_alt_key(key, letter, state, action) {
                    if button.is_sensitive() {
                        button.emit_clicked();
                    }
                    return gtk::glib::Propagation::Stop;
                }
            }
            let focus = filter_entry.root().and_then(|root| root.focus());
            let editing_filter = [&exit_entry, &duration_entry, &directory_entry]
                .into_iter()
                .find(|entry| {
                    focus
                        .as_ref()
                        .is_some_and(|widget| widget.is_ancestor(*entry))
                });
            if is_match_copy_key(key, state, action) {
                if let Some(entry) = editing_filter {
                    if let Some(text) = entry.delegate().and_downcast::<gtk::Text>() {
                        text.emit_copy_clipboard();
                    }
                    return gtk::glib::Propagation::Stop;
                }
                if focus
                    .as_ref()
                    .is_some_and(|w| query_has_focus(w, &filter_entry))
                    && filter_entry.selection_bounds().is_some()
                {
                    if let Some(text) = filter_entry.delegate().and_downcast::<gtk::Text>() {
                        text.emit_copy_clipboard();
                    }
                } else if focus_confirms_result(focus.as_ref(), &filter_entry, &list_box)
                    || copy_button.has_focus()
                {
                    if copy_button.is_sensitive() {
                        copy_button.emit_clicked();
                    }
                } else {
                    return gtk::glib::Propagation::Proceed;
                }
                return gtk::glib::Propagation::Stop;
            }
            if key == Key::Escape {
                close();
                return gtk::glib::Propagation::Stop;
            }
            let bookmark_press = bookmark_key_latch.borrow_mut().press(key, state, action);
            match bookmark_press {
                BookmarkKeyPress::Baseline => {
                    if baseline_button.is_sensitive() {
                        baseline_button.emit_clicked();
                    }
                    return gtk::glib::Propagation::Stop;
                }
                BookmarkKeyPress::Toggle => {
                    let selected_id = list_box.selected_row().and_then(|row| {
                        hits.borrow()
                            .get(row.index() as usize)
                            .map(|hit| hit.block_id)
                    });
                    if let Some(record_id) = selected_id {
                        let authoritative = match view.toggle_record_bookmark(record_id) {
                            Some(authoritative) => {
                                for (id, button) in row_bookmark_buttons.borrow().iter() {
                                    if *id == record_id {
                                        sync_bookmark_button(button, authoritative);
                                    }
                                }
                                Some(authoritative)
                            }
                            None => {
                                set_announced_status(
                                    &status_label,
                                    "That block is no longer retained.",
                                );
                                None
                            }
                        };
                        if let Some(authoritative) = authoritative {
                            bookmark_changed_callback(authoritative, bookmarked_toggle.is_active());
                        }
                    }
                    filter_entry.grab_focus();
                    return gtk::glib::Propagation::Stop;
                }
                BookmarkKeyPress::ConsumeRepeat => {
                    return gtk::glib::Propagation::Stop;
                }
                BookmarkKeyPress::Proceed => {}
            }
            let refresh_action = refresh_key_latch.borrow_mut().press(key, state);
            match refresh_action {
                RefreshKeyPress::Refresh => {
                    refresh_button.emit_clicked();
                    return gtk::glib::Propagation::Stop;
                }
                RefreshKeyPress::ConsumeRepeat => {
                    return gtk::glib::Propagation::Stop;
                }
                RefreshKeyPress::ProceedModified => {
                    return gtk::glib::Propagation::Proceed;
                }
                RefreshKeyPress::NotF5 => {}
            }
            if state.contains(ModifierType::CONTROL_MASK) {
                if matches!(key, Key::u | Key::U) {
                    if state.contains(ModifierType::SHIFT_MASK) {
                        reset_button.emit_clicked();
                    } else {
                        filter_entry.set_text("");
                        filter_entry.grab_focus();
                    }
                    return gtk::glib::Propagation::Stop;
                }
                let toggle = match key {
                    Key::i | Key::I => Some(&case_toggle),
                    Key::r | Key::R => Some(&regex_toggle),
                    Key::w | Key::W => Some(&whole_word_toggle),
                    _ => None,
                };
                if let Some(toggle) = toggle {
                    toggle.set_active(!toggle.is_active());
                    return gtk::glib::Propagation::Stop;
                }
                if matches!(key, Key::o | Key::O) {
                    let scope = crate::block_view::CrossBlockSearchScope::from_index(
                        scope_dropdown.selected(),
                    );
                    scope_dropdown.set_selected(scope.cycled().index());
                    return gtk::glib::Propagation::Stop;
                }
            }
            // Each metadata field owns its caret and activation. Enter returns
            // to the query without jumping to a selected result.
            if editing_filter.is_some() {
                return forward_opening_key(controller).into();
            }
            let confirmation_focused =
                focus_confirms_result(focus.as_ref(), &filter_entry, &list_box);
            match enter_key_route(key, confirmation_focused) {
                EnterKeyRoute::Propagate => return gtk::glib::Propagation::Proceed,
                EnterKeyRoute::ConfirmResult => {
                    if let Some(row) = list_box.selected_row() {
                        let index = row.index() as usize;
                        let outcome = jump(index);
                        if should_step(outcome, state.contains(ModifierType::SHIFT_MASK)) {
                            if let Some(next) = selection_index(
                                Some(index),
                                hits.borrow().len(),
                                SelectionMove::Next,
                            ) {
                                select_result(&list_box, &scrolled, next);
                            }
                            filter_entry.grab_focus();
                        } else {
                            apply_jump_outcome(outcome);
                        }
                    }
                    return gtk::glib::Propagation::Stop;
                }
                EnterKeyRoute::Other => {}
            }
            let movement = match key {
                Key::Up => SelectionMove::Previous,
                Key::Down => SelectionMove::Next,
                Key::Page_Up => SelectionMove::PagePrevious,
                Key::Page_Down => SelectionMove::PageNext,
                // A mapped entry distinguishes editing from result navigation
                // in its own controller. During presentation GTK can skip the
                // focused editor for the first few events, so forward them.
                _ if focus
                    .as_ref()
                    .is_some_and(|w| query_has_focus(w, &filter_entry)) =>
                {
                    return opening
                        .opening_query_key(|| forward_opening_key(controller))
                        .into();
                }
                _ => match edge_move(key) {
                    Some(edge) => edge,
                    None => return gtk::glib::Propagation::Proceed,
                },
            };
            let current = list_box.selected_row().map(|row| row.index() as usize);
            if let Some(next) = selection_index(current, hits.borrow().len(), movement) {
                select_result(&list_box, &scrolled, next);
            }
            gtk::glib::Propagation::Stop
        });
    }
    {
        let refresh_key_latch = refresh_key_latch.clone();
        let bookmark_key_latch = bookmark_key_latch.clone();
        key_controller.connect_key_released(move |controller, key, code, _| {
            shortcuts.toggles.borrow_mut().release(code);
            refresh_key_latch.borrow_mut().release(key);
            bookmark_key_latch.borrow_mut().release(key);
            forward_opening_key(controller);
        });
    }
    dialog.add_controller(key_controller.clone());
    let refresh_focus = gtk::EventControllerFocus::new();
    {
        let refresh_key_latch = refresh_key_latch.clone();
        let bookmark_key_latch = bookmark_key_latch.clone();
        refresh_focus.connect_leave(move |_| {
            // Window-manager deactivation can drop the physical key-release
            // event. Do not strand this dialog in the repeat-suppressed state.
            refresh_key_latch.borrow_mut().reset();
            bookmark_key_latch.borrow_mut().reset();
        });
    }
    dialog.add_controller(refresh_focus);

    {
        let dialog_slot = Rc::downgrade(&dialog_slot);
        let key_controller = key_controller.downgrade();
        let pending_rebuild = pending_rebuild.clone();
        let pending_scan_continue = pending_scan_continue.clone();
        let pending_refresh_tick = pending_refresh_tick.clone();
        let refresh_source = refresh_source.clone();
        let search_generation = search_generation.clone();
        let filter_entry = filter_entry.clone();
        let case_toggle = case_toggle.clone();
        let regex_toggle = regex_toggle.clone();
        let whole_word_toggle = whole_word_toggle.clone();
        let scope_dropdown = scope_dropdown.clone();
        let retire = move |dialog: &adw::Dialog| {
            closing.set(true);
            baseline.set(None);
            // A host can disappear without AdwDialog::closed, or both
            // notifications may arrive. The poll belongs to this dialog only.
            let Some(source) = refresh_source.take() else {
                return;
            };
            source.remove();
            if let Some(controller) = key_controller.upgrade() {
                dialog.remove_controller(&controller);
            }
            // Remove an unfired frame callback so it cannot retain this closed
            // dialog indefinitely on a widget that no longer has a frame clock.
            // A tick that already scheduled its one-shot idle is invalidated by
            // the generation below and releases its captures on that next idle.
            cancel_refresh_tick(pending_refresh_tick.as_ref());
            search_generation.set(search_generation.get().wrapping_add(1));
            if let Some(source) = pending_rebuild.borrow_mut().take() {
                source.remove();
            }
            if let Some(source) = pending_scan_continue.borrow_mut().take() {
                source.remove();
            }
            // Libadwaita can retain the unparented sheet after the dialog
            // itself is gone. Detach its rows, signals, and terminal now.
            dialog.set_child(None::<&gtk::Widget>);
            let Some(dialog_slot) = dialog_slot.upgrade() else {
                return;
            };
            if dialog_slot.borrow().as_ref() != Some(dialog) {
                return;
            }
            *memory_slot.borrow_mut() = memory(
                filter_entry.text().as_str(),
                crate::block_view::CrossBlockSearchOptions {
                    case_sensitive: case_toggle.is_active(),
                    regex: regex_toggle.is_active(),
                    whole_word: whole_word_toggle.is_active(),
                },
                crate::block_view::CrossBlockSearchScope::from_index(scope_dropdown.selected()),
                read_metadata(),
            );
            *dialog_slot.borrow_mut() = None;
        };
        let closed = retire.clone();
        dialog.connect_closed(move |dialog| closed(dialog));
        dialog.connect_root_notify(move |dialog| {
            if dialog.root().is_none() {
                retire(dialog);
            }
        });
    }

    *dialog_slot.borrow_mut() = Some(dialog.clone());
    dialog.present(Some(&parent));
    schedule_rebuild(false);
    if filter_entry.grab_focus() {
        // The native sheet will grab focus again when it maps. Aim that
        // second grab at SearchEntry so it cannot select early keystrokes.
        dialog.set_focus(Some(&filter_entry));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bookmark_action_label, bookmark_change_status, dialog_toggle_plan, enter_key_route,
        focus_confirms_result, hit_outcome_class, hit_outcome_label, idle_status,
        is_plain_refresh_key, is_selected_bookmark_key, jump_outcome, memory, overlay_scan_status,
        query_error, refresh_selection_index, refresh_status, search_status,
        search_status_for_query, selection_index, should_step, BookmarkKeyLatch, BookmarkKeyPress,
        CrossBlockHit, DialogTogglePlan, EnterKeyRoute, JumpOutcome, RecordNavigationResult,
        RefreshKeyLatch, RefreshKeyPress, RefreshTickSlot, SelectionAnchor, SelectionMove,
        CROSS_BLOCK_SEARCH_DEBOUNCE, CROSS_BLOCK_SEARCH_LIMIT,
        CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES,
    };
    use crate::block_view::{CrossBlockSearchOptions, CrossBlockSearchScope};

    fn hit(exit_code: Option<i32>, duration_ms: Option<u64>, cwd: Option<&str>) -> CrossBlockHit {
        CrossBlockHit {
            block_id: 1,
            is_output: true,
            line_no: 1,
            line_text: "error[E0308]".to_string(),
            matched_line: None,
            cmd_preview: "cargo build".to_string(),
            exit_code,
            duration_ms,
            cwd: cwd.map(Into::into),
            occurrence: 0,
        }
    }

    /// The row suffix exists to answer "which of these `cargo build`s failed"
    /// without visiting each one, so a success must not wear an `exit:` badge
    /// and a record that carried nothing must not wear an empty one.
    #[test]
    fn outcome_suffix_reports_only_what_the_record_carried() {
        // An absolute path outside `$HOME`, so the expectation does not depend
        // on whose machine runs the test.
        assert_eq!(
            hit_outcome_label(&hit(Some(1), Some(2_400), Some("/srv/ci/work/anvil"))).as_deref(),
            Some("exit:1 · 2.4s · …/work/anvil")
        );
        assert_eq!(
            hit_outcome_label(&hit(Some(0), Some(2_400), None)).as_deref(),
            Some("2.4s"),
            "a success is the absence of an exit badge, not `exit:0`"
        );
        assert_eq!(
            hit_outcome_label(&hit(None, None, None)),
            None,
            "a record with no outcome gets no suffix rather than an empty one"
        );
        assert_eq!(
            hit_outcome_label(&hit(None, None, Some(""))),
            None,
            "an empty cwd is not a directory"
        );
    }

    /// A `128 + n` status is the shell saying something outside the command
    /// killed it, and this row describes the same record the Block card and
    /// the Unified status line do. `exit:137` here beside `exit:137 SIGKILL`
    /// there would be the terminal telling a user two things about one
    /// command — the divergence the shared helper exists to prevent.
    #[test]
    fn a_signal_status_reads_the_same_here_as_on_the_block_card() {
        assert_eq!(
            hit_outcome_label(&hit(Some(137), Some(2_400), None)).as_deref(),
            Some("exit:137 SIGKILL · 2.4s")
        );
        // Ctrl+C and Ctrl+Z read as on the card, and are not painted as a
        // failure.
        assert_eq!(
            hit_outcome_label(&hit(Some(130), None, None)).as_deref(),
            Some("exit:130 · interrupted")
        );
        assert_eq!(
            hit_outcome_label(&hit(Some(148), None, None)).as_deref(),
            Some("exit:148 · suspended")
        );
        assert_eq!(hit_outcome_class(Some(148)), "block-status-interrupted");
        assert_eq!(hit_outcome_class(Some(130)), "block-status-interrupted");
        assert_eq!(hit_outcome_class(Some(137)), "block-status-bad");
        assert_eq!(hit_outcome_class(Some(0)), "block-status-ok");
        assert_eq!(hit_outcome_class(None), "block-status-ok");
        // An ordinary failure is unchanged: only `128 + n` names a signal.
        assert_eq!(
            hit_outcome_label(&hit(Some(1), None, None)).as_deref(),
            Some("exit:1")
        );
    }

    /// The palette dispatches on the whole navigation ladder, not on "did it
    /// scroll": a record whose retained snapshot produced the hit is
    /// reachable, and only a record with neither location nor snapshot keeps
    /// the palette open with the unavailable status.
    #[test]
    fn jump_dispatches_every_navigation_outcome() {
        assert_eq!(
            jump_outcome(RecordNavigationResult::Navigated),
            JumpOutcome::Close
        );
        assert_eq!(
            jump_outcome(RecordNavigationResult::SnapshotView { record_id: 42 }),
            JumpOutcome::ShowSnapshot(42)
        );
        assert_eq!(
            jump_outcome(RecordNavigationResult::LocationUnavailable),
            JumpOutcome::KeepOpen
        );
        assert_eq!(
            jump_outcome(RecordNavigationResult::NoMatchingRecord),
            JumpOutcome::KeepOpen
        );
    }

    #[test]
    fn cross_block_search_waits_for_a_quiet_input_window() {
        assert_eq!(
            CROSS_BLOCK_SEARCH_DEBOUNCE,
            std::time::Duration::from_millis(150)
        );
    }

    #[test]
    fn only_confirmation_focus_routes_enter_to_the_selected_result() {
        use relm4::gtk::gdk::Key;

        for key in [Key::Return, Key::KP_Enter] {
            assert_eq!(
                enter_key_route(key, true),
                EnterKeyRoute::ConfirmResult,
                "query and result-list focus preserve picker confirmation"
            );
            assert_eq!(
                enter_key_route(key, false),
                EnterKeyRoute::Propagate,
                "every other focused widget, including header controls, owns Enter"
            );
        }
        assert_eq!(
            enter_key_route(Key::space, true),
            EnterKeyRoute::Other,
            "non-Enter keys keep their normal widget routing"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn enter_focus_classifier_allows_query_and_row_but_not_nested_or_header_controls() {
        use relm4::gtk::prelude::*;

        relm4::gtk::init().expect("GTK display");
        let query = relm4::gtk::SearchEntry::new();
        let results = relm4::gtk::ListBox::new();
        let row = relm4::gtk::ListBoxRow::new();
        let bookmark = relm4::gtk::ToggleButton::new();
        row.set_child(Some(&bookmark));
        results.append(&row);
        let close = relm4::gtk::Button::from_icon_name("window-close-symbolic");
        let query_delegate = query.first_child().expect("SearchEntry text delegate");

        assert!(focus_confirms_result(
            Some(query.upcast_ref()),
            &query,
            &results
        ));
        assert!(focus_confirms_result(
            Some(&query_delegate),
            &query,
            &results
        ));
        assert!(focus_confirms_result(
            Some(row.upcast_ref()),
            &query,
            &results
        ));
        assert!(!focus_confirms_result(
            Some(bookmark.upcast_ref()),
            &query,
            &results
        ));
        assert!(!focus_confirms_result(
            Some(close.upcast_ref()),
            &query,
            &results
        ));
        assert!(!focus_confirms_result(None, &query, &results));
    }

    #[test]
    #[cfg(anvil_vte_oracle)]
    #[ignore = "requires an isolated X11 display and xdotool"]
    fn opening_edits_and_close_release_the_search_dialog() {
        use relm4::{adw, adw::prelude::*, gtk};
        use std::{
            cell::{Cell, RefCell},
            rc::Rc,
            time::{Duration, Instant},
        };

        fn wait(what: &str, done: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                if !gtk::glib::MainContext::default().iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        fn find(
            widget: &gtk::Widget,
            matches: &impl Fn(&gtk::Widget) -> bool,
        ) -> Option<gtk::Widget> {
            if matches(widget) {
                return Some(widget.clone());
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(found) = find(&widget, matches) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        fn selected_result(widget: &gtk::Widget) -> Option<gtk::ListBoxRow> {
            find(widget, &|w| {
                w.is::<gtk::ListBox>() && w.has_css_class("boxed-list")
            })
            .and_downcast::<gtk::ListBox>()?
            .selected_row()
        }

        crate::child_env::capture_inherited_environment().unwrap();
        adw::init().unwrap();
        let view = crate::block_view::organism_settings_test_view();
        crate::block_view::export::seed_preview_fixture(&view);
        let window = adw::Window::builder()
            .default_width(720)
            .default_height(520)
            .content(&view.widget())
            .build();
        window.present();
        wait("host focus", || window.is_active());
        let baseline = Rc::strong_count(&view);
        let slot = Rc::new(RefCell::new(None));
        let memory = Rc::new(RefCell::new(super::Memory::default()));
        let reviews = Rc::new(RefCell::new(Vec::new()));
        let reject_next = Rc::new(Cell::new(false));
        let edit_during_review = Rc::new(Cell::new(None::<gtk::Text>));
        const BUSY: &str = "Close the existing review first.";
        let open = || {
            let reviews = reviews.clone();
            let reject_next = reject_next.clone();
            let edit_during_review = edit_during_review.clone();
            super::toggle(
                view.clone(),
                slot.clone(),
                Default::default(),
                memory.clone(),
                crate::WindowShortcuts::for_test(),
                move |results| {
                    reviews.borrow_mut().push((
                        results.row_count(),
                        results.block_count(),
                        results.newest_first(),
                    ));
                    if reject_next.replace(false) {
                        return Err(BUSY);
                    }
                    if let Some(query) = edit_during_review.take() {
                        query.set_text("MARKER");
                    }
                    Ok(())
                },
            );
            slot.borrow().clone().unwrap()
        };
        let field = |dialog: &adw::Dialog, placeholder: &str| {
            find(dialog.upcast_ref(), &|widget| {
                widget
                    .downcast_ref::<gtk::Entry>()
                    .is_some_and(|entry| entry.placeholder_text().as_deref() == Some(placeholder))
            })
            .and_downcast::<gtk::Entry>()
            .unwrap()
        };
        let mode_button = |dialog: &adw::Dialog, label: &str| {
            find(dialog.upcast_ref(), &|widget| {
                widget
                    .downcast_ref::<gtk::ToggleButton>()
                    .is_some_and(|button| button.label().as_deref() == Some(label))
            })
            .and_downcast::<gtk::ToggleButton>()
            .unwrap()
        };
        let dialog = open();
        // Queue real events before GTK can run a single frame of the sheet.
        assert!(std::process::Command::new("xdotool")
            .args([
                "key",
                "--clearmodifiers",
                "--delay",
                "1",
                "x",
                "y",
                "z",
                "alt+p",
                "s",
                "r",
                "c"
            ])
            .status()
            .unwrap()
            .success());
        let query = dialog
            .root()
            .and_then(|r| r.focus())
            .and_downcast::<gtk::Text>()
            .unwrap();
        let folder = field(&dialog, "Part of path");
        let folder_text = folder.delegate().and_downcast::<gtk::Text>().unwrap();
        wait("opening query and Folder edits", || {
            query.text() == "xyz" && folder.text() == "src" && folder_text.is_focus()
        });
        let indicator = find(dialog.upcast_ref(), &|widget| {
            widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text() == "Folder filter")
        })
        .unwrap();
        assert!(indicator.is_visible());
        folder.set_text("");
        assert!(!indicator.is_visible());
        drop(indicator);
        assert!(query.grab_focus_without_selecting());
        query.set_text("echo");
        let action = |label: &str| {
            find(dialog.upcast_ref(), &|widget| {
                widget
                    .downcast_ref::<gtk::Button>()
                    .is_some_and(|button| button.label().as_deref() == Some(label))
            })
            .and_downcast::<gtk::Button>()
            .unwrap()
        };
        let has_status = |expected: &str| {
            find(dialog.upcast_ref(), &|widget| {
                widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text() == expected)
            })
            .is_some()
        };
        let copy = action("Copy match");
        let copy_matches = action("Copy matches");
        let export = action("Export results");
        let pin = action("Set baseline");
        let compare = action("Compare");
        wait("a selected result after the scan completes", || {
            copy.is_mapped()
                && copy.is_sensitive()
                && copy_matches.is_mapped()
                && copy_matches.is_sensitive()
                && export.is_mapped()
                && export.is_sensitive()
                && selected_result(dialog.upcast_ref()).is_some()
        });
        let clipboard = window.clipboard();
        let copied = || {
            gtk::glib::MainContext::default()
                .block_on(clipboard.read_text_future())
                .unwrap()
                .unwrap()
        };
        let send = |key: &str| {
            assert!(std::process::Command::new("xdotool")
                .args(["key", "--clearmodifiers", key])
                .status()
                .unwrap()
                .success());
        };
        clipboard.set_text("before selection");
        query.select_region(0, 2);
        send("ctrl+c");
        wait("native selection copy", || copied() == "ec");
        query.select_region(2, 4);
        send("ctrl+shift+c");
        wait("selection takes precedence", || copied() == "ho");
        query.set_position(2);
        send("ctrl+shift+c");
        wait("matching command line", || {
            copied() == "echo second safe record"
        });
        assert!(query.is_focus());
        assert_eq!(query.position(), 2);
        assert_eq!(query.text(), "echo");
        clipboard.set_text("keep");
        query.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        assert!(WidgetExt::activate(&copy));
        assert!(WidgetExt::activate(&copy_matches));
        assert!(WidgetExt::activate(&export));
        assert!(WidgetExt::activate(&pin));
        assert!(WidgetExt::activate(&compare));
        assert_eq!(pin.label().as_deref(), Some("Set baseline"));
        assert!(reviews.borrow().is_empty());
        assert_eq!(copied(), "keep");
        query.emit_by_name::<()>("preedit-changed", &[&""]);
        send("alt+r");
        wait("no previous run for the selected command", || {
            has_status("No earlier retained run has the same command text and folder.")
        });
        send("alt+b");
        wait("set comparison baseline", || {
            has_status("Baseline #9002 · echo second safe record")
        });
        send("alt+r");
        wait("do not compare a block to itself", || {
            has_status("Choose two different blocks to compare their output.")
        });
        folder.set_text("does-not-match");
        wait("keep baseline without matches", || {
            has_status("No matches.") && !compare.is_sensitive() && pin.is_sensitive()
        });
        send("alt+b");
        wait("clear baseline without matches", || {
            pin.label().as_deref() == Some("Set baseline") && !pin.is_sensitive()
        });
        folder.set_text("");
        wait("restored comparison target", || compare.is_sensitive());
        let refresh = find(dialog.upcast_ref(), &|widget| {
            widget.downcast_ref::<gtk::Button>().is_some_and(|button| {
                button.icon_name().as_deref() == Some("view-refresh-symbolic")
            })
        })
        .unwrap()
        .downcast::<gtk::Button>()
        .unwrap();
        assert!(WidgetExt::activate(&refresh));
        drop(refresh);
        assert!(!copy.is_sensitive() && !copy_matches.is_sensitive());
        copy.emit_clicked(); // stale rows remain visible during this refresh
        copy_matches.emit_clicked();
        assert!(!export.is_sensitive());
        assert!(!pin.is_sensitive() && !compare.is_sensitive());
        pin.set_sensitive(true);
        pin.emit_clicked();
        assert_eq!(pin.label().as_deref(), Some("Set baseline"));
        compare.set_sensitive(true);
        compare.emit_clicked();
        assert!(has_status(
            "Wait for the search to finish before comparing."
        ));
        // Stale activation is rejected even if sensitivity is restored.
        export.set_sensitive(true);
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        assert!(has_status(
            "Wait for the search to finish before exporting."
        ));
        assert_eq!(copied(), "keep");
        query.set_text("");
        assert!(!export.is_sensitive());
        wait("metadata browser", || {
            export.is_sensitive() && selected_result(dialog.upcast_ref()).is_some()
        });
        assert!(!copy.is_sensitive() && !copy_matches.is_sensitive());
        copy.emit_clicked();
        copy_matches.emit_clicked();
        assert!(WidgetExt::activate(&export));
        assert_eq!(reviews.take(), [(2, 2, false)]);
        assert_eq!(copied(), "keep");

        // A baseline can come from metadata browsing and stay outside the
        // filtered list. The stacked review must leave search intact.
        assert!(WidgetExt::activate(&pin));
        assert_eq!(pin.label().as_deref(), Some("Clear baseline"));
        query.set_text("echo");
        folder.set_text("Beam Project");
        wait("different filtered command", || compare.is_sensitive());
        query.select_region(1, 3);
        let selected = selected_result(dialog.upcast_ref()).unwrap();
        send("alt+r");
        wait("stack comparison over search", || {
            window.visible_dialog().is_some_and(|review| {
                review.title() == "Compare command output" && review.is_mapped()
            })
        });
        pin.emit_clicked();
        assert_eq!(pin.label().as_deref(), Some("Clear baseline"));
        wait("comparison owns the keyboard", || {
            window.visible_dialog().is_some_and(|review| {
                review != dialog
                    && review
                        .root()
                        .and_then(|root| root.focus())
                        .is_some_and(|focus| focus.is_ancestor(&review))
            })
        });
        // The native search comparison test resizes both mapped sheets
        // through the window manager. Keep this opening test on the
        // first frame where the comparison owns the keyboard.
        send("Escape");
        wait("return to search", || {
            window.visible_dialog().as_ref() == Some(&dialog) && query.is_focus()
        });
        assert_eq!(selected_result(dialog.upcast_ref()).unwrap(), selected);
        assert_eq!(query.text(), "echo");
        assert_eq!(query.selection_bounds(), Some((1, 3)));
        assert_eq!(folder.text(), "Beam Project");
        assert_eq!(copied(), "keep");
        drop(selected);
        send("ctrl+shift+u");
        wait("reset comparison and filters", || {
            query.text().is_empty()
                && folder.text().is_empty()
                && pin.label().as_deref() == Some("Set baseline")
        });

        // A command and an output hit in one block produce a single
        // reviewed block. Keep the query, its selection and the active row.
        query.set_text("fixture");
        assert!(!export.is_sensitive());
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        wait("two hits in one block", || export.is_sensitive());
        let selected = selected_result(dialog.upcast_ref()).unwrap();
        query.select_region(1, 4);
        send("alt+e");
        wait("export shortcut", || !reviews.borrow().is_empty());
        assert_eq!(reviews.take(), [(2, 1, false)]);
        assert_eq!(query.text(), "fixture");
        assert_eq!(query.selection_bounds(), Some((1, 4)));
        assert_eq!(selected_result(dialog.upcast_ref()).unwrap(), selected);
        drop(selected);
        reject_next.set(true);
        export.emit_clicked();
        assert!(has_status(BUSY) && export.is_sensitive());
        assert_eq!(reviews.take(), [(2, 1, false)]);
        assert_eq!(copied(), "keep");

        // Re-entry clears the result vector before the callback returns.
        edit_during_review.set(Some(query.clone()));
        export.emit_clicked();
        assert_eq!(reviews.take(), [(2, 1, false)]);
        assert_eq!(query.text(), "MARKER");
        assert!(!export.is_sensitive());

        let one = mode_button(&dialog, "One per block");
        let newest = mode_button(&dialog, "Newest first");
        assert!(!one.is_active() && !newest.is_active());
        // The second record matches in its command and output. Retain
        // the first line before reordering across blocks.
        query.set_text("record");
        wait("command and output matches", || {
            has_status("1 of 2 matches")
        });
        send("alt+i");
        wait("one matching block", || {
            one.is_active() && has_status("1 of 1 block · One per block")
        });
        send("alt+m");
        wait("first matching line", || {
            copied() == "echo second safe record"
        });
        query.set_text("MARKER");
        send("alt+n");
        wait("newest matching blocks", || {
            newest.is_active() && has_status("1 of 2 blocks · One per block · Newest first")
        });
        send("alt+m");
        let reversed = "SECOND_RECORD_MARKER\nSAFE_NATIVE_EXPORT_MARKER";
        wait("visible order on clipboard", || copied() == reversed);
        export.emit_clicked();
        assert_eq!(reviews.take(), [(2, 2, true)]);
        newest.set_active(false);
        assert!(!export.is_sensitive() && !copy_matches.is_sensitive());
        assert!(selected_result(dialog.upcast_ref()).is_none());
        copy_matches.emit_clicked();
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        assert_eq!(copied(), reversed);
        newest.set_active(true);
        send("ctrl+shift+u");
        wait("reset clears both result options", || {
            !one.is_active() && !newest.is_active() && query.text().is_empty()
        });
        query.set_text("MARKER");

        // Both output lines are copied in result order. Alt+M leaves the
        // query selection intact for native copy and subsequent editing.
        wait("two matching outputs", || copy_matches.is_sensitive());
        query.select_region(0, 3);
        send("alt+m");
        let both = "SAFE_NATIVE_EXPORT_MARKER\nSECOND_RECORD_MARKER";
        wait("full displayed match list", || copied() == both);
        assert!(query.is_focus());
        assert_eq!(query.selection_bounds(), Some((0, 3)));
        send("ctrl+shift+c");
        wait("selected query after copying the list", || {
            copied() == "MAR"
        });

        // A narrow sheet scrolls the toolbar to the focused action. It
        // remains possible to copy the list with no single row selected.
        window.set_default_size(400, 520);
        let toolbar = copy_matches
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .unwrap();
        wait("narrow match toolbar", || {
            toolbar.width() > 0 && toolbar.width() <= 420
        });
        {
            let row = selected_result(dialog.upcast_ref()).unwrap();
            let badge = find(row.upcast_ref(), &|w| w.has_css_class("block-status-bad"))
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(badge.ellipsize(), gtk::pango::EllipsizeMode::End);
            assert_eq!(badge.tooltip_text().as_deref(), Some(badge.text().as_str()));
            assert!(badge.text().starts_with("exit:1"));
            let preview = find(row.upcast_ref(), &|w| {
                w.downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text().contains("SAFE_NATIVE_EXPORT_MARKER"))
            })
            .unwrap();
            wait("the match and badge share a narrow row", || {
                preview.width() >= 64 && badge.width() >= 48 && row.width() <= toolbar.width()
            });
        }
        for button in [
            copy_matches.upcast_ref::<gtk::Widget>(),
            export.upcast_ref(),
            one.upcast_ref(),
            newest.upcast_ref(),
        ] {
            assert!(button.grab_focus());
            wait("batch action visible", || {
                button.compute_bounds(&toolbar).is_some_and(|bounds| {
                    bounds.x() >= -0.5
                        && bounds.x() + bounds.width() <= toolbar.width() as f32 + 0.5
                })
            });
        }
        let metadata = compare
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .unwrap();
        for button in [&pin, &compare] {
            assert!(button.grab_focus());
            wait("narrow comparison buttons", || {
                button.compute_bounds(&metadata).is_some_and(|bounds| {
                    bounds.x() >= -0.5
                        && bounds.x() + bounds.width() <= metadata.width() as f32 + 0.5
                })
            });
        }
        drop(metadata);
        selected_result(dialog.upcast_ref())
            .unwrap()
            .parent()
            .and_downcast::<gtk::ListBox>()
            .unwrap()
            .unselect_all();
        assert!(!copy.is_sensitive() && copy_matches.is_sensitive());
        assert!(!compare.is_sensitive() && !pin.is_sensitive());
        assert!(export.is_sensitive());
        assert!(WidgetExt::activate(&export));
        assert_eq!(reviews.take(), [(2, 2, false)]);
        assert!(WidgetExt::activate(&copy_matches));
        assert_eq!(copied(), both);
        assert!(query.grab_focus_without_selecting());
        window.set_default_size(720, 520);

        query.set_text("SECOND_RECORD");
        assert!(!copy_matches.is_sensitive());
        copy_matches.emit_clicked();
        assert_eq!(copied(), both);
        // The scan can finish while Adwaita is replacing the narrow sheet.
        // Keyboard activation deliberately ignores unmapped buttons.
        wait("output match in the restored toolbar", || {
            toolbar.width() > 420
                && copy.is_mapped()
                && copy.is_sensitive()
                && super::search_is_frontmost(&dialog)
        });
        drop(toolbar);
        assert!(WidgetExt::activate(&copy));
        query.set_text("echo"); // do not retarget a previous keyboard activation
        assert!(!copy.is_sensitive());
        copy.emit_clicked();
        assert_eq!(copied(), "SECOND_RECORD_MARKER");
        wait("latest command result", || copy.is_sensitive());
        assert!(query.is_focus());
        assert!(crate::block_view::organism_settings_test_pty_bytes(&view).is_empty());
        let exit = field(&dialog, "Any");
        let editor = exit.delegate().and_downcast::<gtk::Text>().unwrap();
        assert!(exit.grab_focus());
        exit.set_text("1");
        assert!(!copy.is_sensitive());
        assert!(selected_result(dialog.upcast_ref()).is_none());
        wait("no successful command for exit 1", || {
            has_status("No matches.")
        });
        assert!(!export.is_sensitive());
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        exit.set_text("000");
        wait("exact success", || copy.is_sensitive());
        assert!(editor.is_focus());
        editor.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        copy.emit_clicked();
        copy_matches.emit_clicked();
        assert_eq!(copied(), "SECOND_RECORD_MARKER");
        editor.emit_by_name::<()>("preedit-changed", &[&""]);
        exit.set_position(2);
        send("Home");
        wait("native Exit caret", || exit.position() == 0);
        exit.select_region(0, 2);
        send("ctrl+shift+c");
        wait("Exit selection copy", || copied() == "00");

        // An overlong paste beginning with valid zeroes cannot expose
        // the matching command, even through a manual refresh.
        let overlong = format!("{}012,3", "0,".repeat(31));
        clipboard.set_text(&overlong);
        exit.select_region(0, -1);
        editor.emit_paste_clipboard();
        wait("invalid pasted exit", || {
            exit.text_length() as usize == super::EXIT_FILTER_LIMIT + 1
                && has_status(super::EXIT_ERROR)
        });
        assert!(selected_result(dialog.upcast_ref()).is_none());
        assert!(!copy.is_sensitive());
        send("F5");
        wait("invalid Exit after refresh", || {
            query.is_focus() && has_status(super::EXIT_ERROR)
        });
        assert!(!copy.is_sensitive());
        copy.emit_clicked();
        assert_eq!(copied(), overlong);
        send("ctrl+shift+u");
        wait("reset clears query and Exit", || {
            exit.text().is_empty() && query.text().is_empty()
        });
        query.set_text("echo");
        assert!(exit.grab_focus());
        exit.set_text("0,126-127");
        send("Return");
        wait("Exit returns to query without a jump", || {
            query.is_focus() && copy.is_sensitive()
        });
        assert_eq!(exit.text(), "0,126-127");
        let duration = field(&dialog, "500ms..2s");
        let duration_text = duration.delegate().and_downcast::<gtk::Text>().unwrap();
        send("alt+d");
        wait("Duration shortcut", || duration_text.is_focus());
        // The successful echo took exactly two seconds. Its old hit must
        // disappear synchronously when the upper bound excludes it.
        duration.set_text("..1999ms");
        assert!(!copy.is_sensitive());
        assert!(selected_result(dialog.upcast_ref()).is_none());
        copy.emit_clicked();
        assert_eq!(copied(), overlong);
        wait("duration excludes echo", || has_status("No matches."));
        duration.set_text("2s..2s");
        wait("inclusive duration and exit", || copy.is_sensitive());
        assert!(duration_text.is_focus());
        duration_text.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        copy.emit_clicked();
        copy_matches.emit_clicked();
        assert_eq!(copied(), overlong);
        duration_text.emit_by_name::<()>("preedit-changed", &[&""]);
        duration.set_position(2);
        send("Home");
        wait("native Duration caret", || duration.position() == 0);
        duration.select_region(0, 2);
        send("ctrl+shift+c");
        wait("Duration selection copy", || copied() == "2s");
        let pasted = format!("{}1ms", "0".repeat(super::DURATION_FILTER_LIMIT));
        clipboard.set_text(&pasted);
        duration.select_region(0, -1);
        duration_text.emit_paste_clipboard();
        wait("invalid pasted Duration", || {
            duration.text_length() as usize == super::DURATION_FILTER_LIMIT + 1
                && has_status(super::DURATION_FILTER_ERROR)
        });
        assert!(!copy.is_sensitive());
        assert!(selected_result(dialog.upcast_ref()).is_none());
        send("F5");
        wait("invalid Duration after refresh", || {
            query.is_focus() && has_status(super::DURATION_FILTER_ERROR)
        });
        assert!(!copy_matches.is_sensitive());
        copy_matches.emit_clicked();
        copy.emit_clicked();
        assert_eq!(copied(), pasted);
        send("ctrl+shift+u");
        wait("reset clears query, Exit and Duration", || {
            duration.text().is_empty() && exit.text().is_empty() && query.text().is_empty()
        });
        query.set_text("echo");
        exit.set_text("0,126-127");
        assert!(duration.grab_focus());
        duration.set_text("500ms..2s");
        send("Return");
        wait("Duration returns to query without a jump", || {
            query.is_focus() && copy.is_sensitive()
        });
        window.set_default_size(400, 520);
        let metadata = folder
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .unwrap();
        wait("narrow metadata toolbar", || {
            metadata.width() > 0 && metadata.width() <= 420
        });
        send("alt+p");
        wait("Folder shortcut scrolls the editor into view", || {
            folder_text.is_focus()
                && folder_text.compute_bounds(&metadata).is_some_and(|bounds| {
                    bounds.x() >= -0.5
                        && bounds.x() + bounds.width() <= metadata.width() as f32 + 0.5
                })
        });
        drop(metadata);
        folder.set_text("beam project");
        assert!(selected_result(dialog.upcast_ref()).is_none());
        assert!(!copy.is_sensitive() && !copy_matches.is_sensitive());
        copy.emit_clicked();
        copy_matches.emit_clicked();
        assert_eq!(copied(), pasted);
        wait("Folder is case sensitive", || has_status("No matches."));
        folder.set_text("Beam Project");
        wait("Folder combines with Exit and Duration", || {
            copy.is_sensitive() && copy_matches.is_sensitive()
        });
        folder_text.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        copy.emit_clicked();
        copy_matches.emit_clicked();
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        assert_eq!(copied(), pasted);
        folder_text.emit_by_name::<()>("preedit-changed", &[&""]);
        folder.select_region(0, 4);
        send("ctrl+shift+c");
        wait("Folder selection copy", || copied() == "Beam");
        let too_long = "界".repeat(super::DIRECTORY_FILTER_LIMIT + 8);
        for invalid in ["Beam Project\nother", &too_long] {
            clipboard.set_text(invalid);
            folder.select_region(0, -1);
            folder_text.emit_paste_clipboard();
            wait("invalid pasted Folder", || {
                folder.text_length() as usize
                    == invalid
                        .chars()
                        .count()
                        .min(super::DIRECTORY_FILTER_LIMIT + 1)
                    && has_status(super::DIRECTORY_FILTER_ERROR)
            });
            assert!(!copy.is_sensitive() && !copy_matches.is_sensitive());
            assert!(selected_result(dialog.upcast_ref()).is_none());
        }
        send("F5");
        wait("invalid Folder after refresh", || {
            query.is_focus() && has_status(super::DIRECTORY_FILTER_ERROR)
        });
        assert!(!export.is_sensitive());
        copy_matches.emit_clicked();
        assert_eq!(copied(), too_long);
        send("ctrl+shift+u");
        wait("reset clears all metadata editors", || {
            folder.text().is_empty()
                && duration.text().is_empty()
                && exit.text().is_empty()
                && query.text().is_empty()
        });
        folder.set_text("Beam Project");
        wait("browse one folder with no text query", || {
            has_status("1 of 1 block")
        });
        assert!(!copy.is_sensitive() && !copy_matches.is_sensitive());
        assert!(export.is_sensitive());
        export.emit_clicked();
        assert_eq!(reviews.take(), [(1, 1, false)]);
        query.set_text("echo");
        exit.set_text("0,126-127");
        duration.set_text("500ms..2s");
        assert!(folder.grab_focus());
        send("Return");
        wait("Folder returns to search", || {
            query.is_focus() && copy.is_sensitive()
        });
        assert!(WidgetExt::activate(&one));
        assert!(WidgetExt::activate(&newest));
        wait("result modes combine with all metadata fields", || {
            has_status("1 of 1 block · One per block · Newest first") && copy.is_sensitive()
        });
        drop(one);
        drop(newest);
        assert_eq!(query.text(), "echo");
        drop(folder_text);
        drop(folder);
        drop(duration_text);
        drop(duration);
        assert!(crate::block_view::organism_settings_test_pty_bytes(&view).is_empty());
        drop(editor);
        drop(exit);
        assert!(WidgetExt::activate(&pin));
        assert_eq!(pin.label().as_deref(), Some("Clear baseline"));
        drop(pin);
        drop(compare);
        let row = selected_result(dialog.upcast_ref()).unwrap().downgrade();
        drop(query);
        let first = dialog.downgrade();
        dialog.force_close();
        drop(dialog);
        wait("closed dialog and result release", || {
            slot.borrow().is_none()
                && first.upgrade().is_none()
                && row.upgrade().is_none()
                && Rc::strong_count(&view) == baseline
        });
        assert_eq!(memory.borrow().query, "echo");
        assert_eq!(memory.borrow().metadata.exit, "0,126-127");
        assert_eq!(memory.borrow().metadata.duration, "500ms..2s");
        assert_eq!(memory.borrow().metadata.directory, "Beam Project");
        assert!(memory.borrow().metadata.mode.one_per_block);
        assert!(memory.borrow().metadata.mode.newest_first);
        copy.emit_clicked();
        copy_matches.emit_clicked();
        export.emit_clicked();
        assert!(reviews.borrow().is_empty());
        assert_eq!(copied(), too_long);
        drop(copy);
        drop(copy_matches);
        drop(export);
        let early = open().downgrade();
        assert!(std::process::Command::new("xdotool")
            .args(["key", "--clearmodifiers", "Escape"])
            .status()
            .unwrap()
            .success());
        wait("Escape during opening releases the sheet", || {
            slot.borrow().is_none()
                && window.visible_dialog().is_none()
                && early.upgrade().is_none()
                && Rc::strong_count(&view) == baseline
        });
        assert_eq!(memory.borrow().query, "echo");
        // Queue a prefix before the first layout. The sheet's second focus
        // grab must not select it for replacement by the next character.
        {
            let fast = open();
            let editor = fast
                .root()
                .and_then(|root| root.focus())
                .and_downcast::<gtk::Text>()
                .unwrap();
            // Reproduce PRIMARY detaching between two early key presses
            // without depending on the X server's event ordering.
            let entry = editor
                .ancestor(gtk::SearchEntry::static_type())
                .and_downcast::<gtk::SearchEntry>()
                .unwrap();
            let opening = super::OpeningQuery::new(&entry);
            assert!(!editor.is_mapped());
            for (anchor, caret) in [(0, 4), (4, 3)] {
                assert!(opening.opening_query_key(|| {
                    editor.select_region(anchor, caret);
                    true
                }));
                editor.set_position(anchor);
                assert!(opening.opening_query_key(|| {
                    assert_eq!(
                        (editor.selection_bound(), editor.position()),
                        (anchor, caret)
                    );
                    editor.set_position(anchor);
                    true
                }));
                // An intentional collapse must survive the next press.
                assert!(opening.opening_query_key(|| editor.selection_bounds().is_none()));
            }
            assert!(std::process::Command::new("xdotool")
                .args([
                    "key",
                    "--clearmodifiers",
                    "--delay",
                    "1",
                    "ctrl+a",
                    "e",
                    "c",
                    "h"
                ])
                .status()
                .unwrap()
                .success());
            wait("opening prefix scanned", || {
                editor.text() == "ech" && selected_result(fast.upcast_ref()).is_some()
            });
            assert_eq!(editor.selection_bounds(), None);
            assert_eq!(editor.position(), 3);
            send("o");
            wait("typing continues after mapping", || editor.text() == "echo");
            fast.force_close();
            wait("fast opening closed", || slot.borrow().is_none());
        }
        let dialog = open();
        assert!(find(dialog.upcast_ref(), &|widget| {
            widget
                .downcast_ref::<gtk::Button>()
                .is_some_and(|button| button.label().as_deref() == Some("Set baseline"))
        })
        .is_some());
        assert_eq!(field(&dialog, "Any").text(), "0,126-127");
        assert_eq!(field(&dialog, "500ms..2s").text(), "500ms..2s");
        assert_eq!(field(&dialog, "Part of path").text(), "Beam Project");
        assert!(mode_button(&dialog, "One per block").is_active());
        assert!(mode_button(&dialog, "Newest first").is_active());
        let second = dialog.downgrade();
        // Host destruction can skip the closed signal. Retire the poll and
        // the debounced initial scan even if the new sheet never draws.
        drop(dialog);
        window.destroy();
        drop(window);
        wait("unrooted dialog and terminal release", || {
            slot.borrow().is_none()
                && second.upgrade().is_none()
                && Rc::strong_count(&view) == baseline
        });
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn f3_navigation_preserves_query_focus_and_follows_layout() {
        use relm4::gtk::{self, gdk::Key, gdk::ModifierType as Mods, prelude::*};
        use std::{
            cell::Cell,
            rc::Rc,
            time::{Duration, Instant},
        };

        relm4::adw::init().unwrap();
        let query = super::search_entry();
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_margin_bottom(12);
        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .child(&list)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let (refresh, reset) = super::header_buttons();
        let filter = super::filter_toggle("Failed", "Only failures");
        buttons.append(&refresh);
        buttons.append(&reset);
        buttons.append(&filter);
        body.append(&buttons);
        body.append(&query);
        body.append(&scroll);
        let window = gtk::Window::builder()
            .default_width(360)
            .default_height(240)
            .child(&body)
            .build();
        let input = crate::find_input::FindInput::default();
        input.bind(&query);
        let ready = Rc::new(Cell::new(None));
        let keys = super::bind_query_navigation(&query, &list, &scroll, input, {
            let ready = ready.clone();
            move || ready.get()
        });
        let activated = Rc::new(Cell::new(false));
        list.connect_row_activated({
            let activated = activated.clone();
            move |_, _| activated.set(true)
        });
        window.present();
        assert!(query.grab_focus());
        let text = query.delegate().and_downcast::<gtk::Text>().unwrap();

        // The editable must retain the first over-limit character so an
        // oversized paste is rejected, never searched as its valid prefix.
        let pasted = "x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES - 2) + "界";
        query.clipboard().set_text(&pasted);
        text.emit_by_name::<()>("paste-clipboard", &[]);
        let until = Instant::now() + Duration::from_secs(3);
        while query.text().is_empty() {
            assert!(Instant::now() < until, "paste did not reach the query");
            if !gtk::glib::MainContext::default().iteration(false) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert_eq!(query.text().as_str(), pasted);
        assert!(query_error(query.text().as_str()).is_some());

        // Use native activation, not emit_clicked. The default animation
        // would let another key or edit run before any of these callbacks.
        let refreshed = Rc::new(Cell::new(false));
        refresh.connect_clicked({
            let refreshed = refreshed.clone();
            move |_| refreshed.set(true)
        });
        reset.connect_clicked({
            let query = query.clone();
            move |_| query.set_text("")
        });
        filter.connect_toggled({
            let ready = ready.clone();
            move |_| ready.set(None)
        });
        ready.set(Some(1));
        assert!(WidgetExt::activate(&filter));
        assert!(filter.is_active());
        assert_eq!(ready.get(), None);
        assert!(WidgetExt::activate(&refresh));
        assert!(refreshed.get());
        assert!(WidgetExt::activate(&reset));
        assert!(query.text().is_empty());
        query.set_text("编译 error");
        query.set_position(2);
        let press =
            |key: Key, mods: Mods| keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods]);
        let selected = || list.selected_row().map(|row| row.index());
        let visible = |index| {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                let row = list.selected_row().unwrap();
                assert_eq!(row.index(), index);
                if row.compute_bounds(&scroll).is_some_and(|bounds| {
                    bounds.height() > 0.0
                        && bounds.y() >= -0.5
                        && bounds.y() + bounds.height() <= scroll.height() as f32 + 0.5
                }) {
                    break;
                }
                assert!(Instant::now() < until, "row {index} should be visible");
                if !gtk::glib::MainContext::default().iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            assert!(text.is_focus());
            assert_eq!(query.text(), "编译 error");
            assert_eq!(query.position(), 2);
        };

        ready.set(Some(0));
        assert!(press(Key::F3, Mods::empty()));
        assert_eq!(selected(), None);
        for index in 0..40 {
            list.append(
                &relm4::adw::ActionRow::builder()
                    .title(format!("编译 error {index}"))
                    .subtitle("out L1")
                    .activatable(true)
                    .build(),
            );
        }
        list.select_row(list.row_at_index(0).as_ref());
        ready.set(None); // old rows visible during refresh
        assert!(press(Key::F3, Mods::SHIFT_MASK));
        assert!(press(Key::End, Mods::CONTROL_MASK));
        assert_eq!(selected(), Some(0));
        ready.set(Some(40));
        // A key can arrive before the new rows have their first allocation.
        assert!(press(Key::F3, Mods::SHIFT_MASK));
        visible(39);
        assert!(scroll.vadjustment().value() > 0.0);
        assert!(press(Key::F3, Mods::LOCK_MASK));
        visible(0);
        assert!(press(Key::F3, Mods::empty()));
        visible(1);
        for key in [Key::Home, Key::End, Key::KP_Home, Key::KP_End] {
            assert!(!press(key, Mods::empty()));
            assert!(!press(key, Mods::SHIFT_MASK));
            assert!(!press(key, Mods::CONTROL_MASK | Mods::SHIFT_MASK));
            assert!(!press(key, Mods::CONTROL_MASK | Mods::ALT_MASK));
        }
        assert_eq!(selected(), Some(1));
        assert!(press(Key::End, Mods::CONTROL_MASK));
        visible(39);
        assert!(press(Key::KP_Home, Mods::CONTROL_MASK | Mods::LOCK_MASK));
        visible(0);
        assert!(press(Key::F3, Mods::empty()));
        visible(1);
        for modifier in [
            Mods::CONTROL_MASK,
            Mods::ALT_MASK,
            Mods::SUPER_MASK,
            Mods::HYPER_MASK,
            Mods::META_MASK,
        ] {
            assert!(!press(Key::F3, modifier | Mods::SHIFT_MASK));
        }
        assert!(!press(Key::Return, Mods::empty()));
        text.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        assert!(!press(Key::F3, Mods::empty()));
        assert!(!press(Key::F3, Mods::SHIFT_MASK));
        assert!(!press(Key::Home, Mods::CONTROL_MASK));
        assert_eq!(selected(), Some(1));
        text.emit_by_name::<()>("preedit-changed", &[&""]);
        assert!(press(Key::F3, Mods::SHIFT_MASK));
        visible(0);
        query.set_text("");
        assert!(press(Key::KP_End, Mods::empty()));
        assert_eq!(selected(), Some(39));
        assert!(press(Key::Home, Mods::empty()));
        assert_eq!(selected(), Some(0));
        assert!(!activated.get());
        window.close();
    }

    #[test]
    fn match_copy_respects_the_current_binding_and_native_editing_keys() {
        use crate::keybindings::Action;
        use relm4::gtk::gdk::{Key, ModifierType as Mods};
        let chord = Mods::CONTROL_MASK | Mods::SHIFT_MASK;
        let copy = Some(Action::Copy);
        assert!(super::is_match_copy_key(Key::C, chord, copy));
        assert!(super::is_match_copy_key(
            Key::c,
            chord | Mods::LOCK_MASK,
            copy
        ));
        for binding in [
            None,
            Some(Action::CrossBlockSearch),
            Some(Action::ToggleCommandPalette),
        ] {
            assert!(!super::is_match_copy_key(Key::C, chord, binding));
        }
        for state in [
            Mods::CONTROL_MASK,
            Mods::SHIFT_MASK,
            chord | Mods::ALT_MASK,
            chord | Mods::SUPER_MASK,
            chord | Mods::META_MASK,
            chord | Mods::HYPER_MASK,
        ] {
            assert!(!super::is_match_copy_key(Key::C, state, copy));
        }
        assert!(!super::is_match_copy_key(
            Key::Insert,
            Mods::CONTROL_MASK,
            copy
        ));
    }

    #[test]
    fn local_alt_shortcuts_leave_other_bindings_and_modifiers_alone() {
        use crate::keybindings::Action;
        use relm4::gtk::gdk::{Key, ModifierType as Mods};
        let alt = Mods::ALT_MASK;
        for (key, upper) in [
            (Key::b, Key::B),
            (Key::r, Key::R),
            (Key::m, Key::M),
            (Key::p, Key::P),
            (Key::e, Key::E),
            (Key::i, Key::I),
            (Key::n, Key::N),
        ] {
            let press =
                |input, state, action| super::is_unassigned_alt_key(input, key, state, action);
            assert!(press(key, alt, None));
            assert!(press(upper, alt | Mods::LOCK_MASK, None));
            for action in [
                Action::Copy,
                Action::CrossBlockSearch,
                Action::ToggleCommandPalette,
            ] {
                assert!(!press(key, alt, Some(action)));
            }
            for state in [
                Mods::empty(),
                Mods::CONTROL_MASK,
                alt | Mods::SHIFT_MASK,
                alt | Mods::CONTROL_MASK,
                alt | Mods::SUPER_MASK,
                alt | Mods::META_MASK,
                alt | Mods::HYPER_MASK,
            ] {
                assert!(!press(key, state, None));
            }
            assert!(!press(Key::d, alt, None));
        }
    }

    #[test]
    fn baseline_description_keeps_the_stable_id_and_bounds_inline_text() {
        let mut row = hit(None, None, None);
        assert_eq!(
            super::baseline_description(&row),
            "Baseline #1 · cargo build"
        );
        row.block_id = u64::MAX;
        row.cmd_preview.clear();
        let id = format!("Baseline #{}", row.block_id);
        assert_eq!(super::baseline_description(&row), id);
        row.cmd_preview = format!("line\n\u{202e}{}", "命令".repeat(96));
        let preview = super::baseline_description(&row);
        assert!(preview.starts_with(&id) && preview.ends_with('…'));
        assert!(!preview.contains(['\n', '\u{202e}']));
        assert!(preview.len() <= id.len() + " · ".len() + 96);
    }

    #[test]
    fn baseline_shortcut_is_latched_and_does_not_steal_a_binding() {
        use crate::keybindings::Action;
        use relm4::gtk::gdk::{Key, ModifierType as Mods};
        let mut latch = BookmarkKeyLatch::default();
        let alt = Mods::ALT_MASK;
        assert_eq!(
            latch.press(Key::b, alt, Some(Action::Copy)),
            BookmarkKeyPress::Proceed
        );
        latch.release(Key::b);
        assert_eq!(latch.press(Key::b, alt, None), BookmarkKeyPress::Baseline);
        assert_eq!(
            latch.press(Key::B, alt, None),
            BookmarkKeyPress::ConsumeRepeat
        );
        latch.release(Key::B);
        assert_eq!(latch.press(Key::b, alt, None), BookmarkKeyPress::Baseline);
    }

    #[test]
    fn export_selection_counts_displayed_rows_before_deduplicating_blocks() {
        assert!(super::export_selection(&[], Default::default()).is_err());
        let mut rows = vec![hit(None, None, None); CROSS_BLOCK_SEARCH_LIMIT];
        rows.last_mut().unwrap().block_id = 2;
        let selection = super::export_selection(&rows, Default::default()).unwrap();
        assert_eq!(selection.row_count(), CROSS_BLOCK_SEARCH_LIMIT);
        assert_eq!(selection.block_count(), 2);
        assert!(selection.at_limit());
        assert!(!selection.newest_first());
        let mode = super::ResultMode {
            one_per_block: false,
            newest_first: true,
        };
        let reverse = super::export_selection(&rows, mode).unwrap();
        assert!(reverse.newest_first());
        assert_eq!(reverse.block_count(), 2);
        rows.push(hit(None, None, None));
        assert!(super::export_selection(&rows, Default::default()).is_err());
    }

    #[test]
    fn copy_matches_reports_the_display_limit() {
        assert_eq!(super::copied_matches_status(1), "Copied 1 displayed match.");
        assert_eq!(
            super::copied_matches_status(2),
            "Copied 2 displayed matches."
        );
        assert_eq!(
            super::copied_matches_status(CROSS_BLOCK_SEARCH_LIMIT),
            "Copied 500 displayed matches (display limit reached)."
        );
    }

    #[test]
    fn manual_refresh_f5_modifier_matrix_is_strict() {
        use relm4::gtk::gdk::{Key, ModifierType};

        let cases = [
            (ModifierType::empty(), RefreshKeyPress::Refresh),
            // Lock-state modifiers are not command modifiers and must not make
            // an otherwise plain F5 depend on Caps Lock state.
            (ModifierType::LOCK_MASK, RefreshKeyPress::Refresh),
            (ModifierType::CONTROL_MASK, RefreshKeyPress::ProceedModified),
            (ModifierType::SHIFT_MASK, RefreshKeyPress::ProceedModified),
            (ModifierType::ALT_MASK, RefreshKeyPress::ProceedModified),
            (ModifierType::SUPER_MASK, RefreshKeyPress::ProceedModified),
            (ModifierType::HYPER_MASK, RefreshKeyPress::ProceedModified),
            (ModifierType::META_MASK, RefreshKeyPress::ProceedModified),
            (
                ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
                RefreshKeyPress::ProceedModified,
            ),
            (
                ModifierType::ALT_MASK | ModifierType::SUPER_MASK | ModifierType::LOCK_MASK,
                RefreshKeyPress::ProceedModified,
            ),
        ];
        for (state, expected) in cases {
            let mut latch = RefreshKeyLatch::default();
            assert_eq!(latch.press(Key::F5, state), expected, "{state:?}");
        }
        assert!(!is_plain_refresh_key(Key::F6, ModifierType::empty()));
    }

    #[test]
    fn manual_refresh_latch_allows_one_scan_per_physical_f5_press() {
        use relm4::gtk::gdk::{Key, ModifierType};

        let mut latch = RefreshKeyLatch::default();
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::Refresh
        );
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::ConsumeRepeat,
            "plain auto-repeat is consumed without another rebuild"
        );
        latch.release(Key::F6);
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::ConsumeRepeat,
            "only an F5 release clears the held state"
        );
        latch.release(Key::F5);
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::Refresh
        );
        latch.reset();
        assert_eq!(
            latch.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::Refresh,
            "leaving the dialog focus domain clears a missed-release latch"
        );

        let mut modified_first = RefreshKeyLatch::default();
        assert_eq!(
            modified_first.press(Key::F5, ModifierType::CONTROL_MASK),
            RefreshKeyPress::ProceedModified
        );
        assert_eq!(
            modified_first.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::ConsumeRepeat,
            "releasing Ctrl while F5 stays held must not trigger a refresh"
        );
        modified_first.release(Key::F5);
        assert_eq!(
            modified_first.press(Key::F5, ModifierType::empty()),
            RefreshKeyPress::Refresh
        );
        assert_eq!(
            modified_first.press(Key::F6, ModifierType::empty()),
            RefreshKeyPress::NotF5
        );
    }

    #[test]
    fn selected_bookmark_chord_is_exact_and_latched_per_physical_press() {
        use relm4::gtk::gdk::{Key, ModifierType};

        let chord = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        assert!(is_selected_bookmark_key(Key::b, chord));
        assert!(is_selected_bookmark_key(
            Key::B,
            chord | ModifierType::LOCK_MASK
        ));
        for extra in [
            ModifierType::ALT_MASK,
            ModifierType::SUPER_MASK,
            ModifierType::HYPER_MASK,
            ModifierType::META_MASK,
        ] {
            assert!(!is_selected_bookmark_key(Key::b, chord | extra));
        }
        assert!(!is_selected_bookmark_key(
            Key::b,
            ModifierType::CONTROL_MASK
        ));

        let mut latch = BookmarkKeyLatch::default();
        assert_eq!(latch.press(Key::b, chord, None), BookmarkKeyPress::Toggle);
        assert_eq!(
            latch.press(Key::b, chord, None),
            BookmarkKeyPress::ConsumeRepeat
        );
        assert_eq!(
            latch.press(Key::b, ModifierType::empty(), None),
            BookmarkKeyPress::ConsumeRepeat,
            "modifier release while B remains held cannot oscillate the bookmark"
        );
        latch.release(Key::B);
        assert_eq!(latch.press(Key::b, chord, None), BookmarkKeyPress::Toggle);
        latch.reset();
        assert_eq!(
            latch.press(Key::b, ModifierType::empty(), None),
            BookmarkKeyPress::Proceed
        );
        assert_eq!(
            latch.press(Key::b, chord, None),
            BookmarkKeyPress::Proceed,
            "adding modifiers while the same B press is held is not a fresh chord"
        );
        latch.release(Key::b);

        let mut modified_first = BookmarkKeyLatch::default();
        assert_eq!(
            modified_first.press(Key::b, chord | ModifierType::ALT_MASK, None),
            BookmarkKeyPress::Proceed
        );
        assert_eq!(
            modified_first.press(Key::b, chord, None),
            BookmarkKeyPress::Proceed,
            "dropping Alt during repeat must not turn an ineligible press into a toggle"
        );
        modified_first.release(Key::b);
        assert_eq!(
            modified_first.press(Key::b, chord, None),
            BookmarkKeyPress::Toggle
        );
        assert_eq!(latch.press(Key::x, chord, None), BookmarkKeyPress::Proceed);
    }

    #[test]
    fn result_bookmark_action_names_both_toggle_states() {
        assert_eq!(bookmark_action_label(false), "Bookmark this block");
        assert_eq!(
            bookmark_action_label(true),
            "Remove bookmark from this block"
        );
        assert_eq!(bookmark_change_status(true, false), "Bookmarked block.");
        assert_eq!(bookmark_change_status(false, false), "Removed bookmark.");
        assert_eq!(
            bookmark_change_status(true, true),
            "Bookmarked block; refreshing results."
        );
        assert_eq!(
            bookmark_change_status(false, true),
            "Removed bookmark; refreshing results."
        );
    }

    #[test]
    fn refresh_tick_slot_cancels_replaces_and_ignores_stale_idle_cleanup() {
        let mut slot = RefreshTickSlot::<u64>::default();
        assert_eq!(slot.cancel(), None);

        assert_eq!(slot.replace(1, 10), None);
        assert_eq!(
            slot.replace(2, 20),
            Some(10),
            "replacing an unfired tick returns its id for explicit removal"
        );
        assert!(
            !slot.mark_fired(1),
            "a stale callback cannot claim the slot"
        );
        assert!(slot.mark_fired(2));
        assert_eq!(
            slot.cancel(),
            None,
            "a fired callback has already relinquished its removable id"
        );

        assert_eq!(slot.replace(3, 30), None);
        assert!(slot.mark_fired(3));
        assert_eq!(slot.replace(4, 40), None);
        slot.finish_fired(3);
        assert_eq!(
            slot.cancel(),
            Some(40),
            "an older idle cleanup must not erase a replacement tick"
        );

        assert_eq!(slot.replace(5, 50), None);
        assert!(slot.mark_fired(5));
        slot.finish_fired(5);
        assert_eq!(slot.cancel(), None);
    }

    #[test]
    fn closing_dialog_keeps_the_slot_claimed_until_closed() {
        let mut slot = None;
        assert_eq!(dialog_toggle_plan(&slot), DialogTogglePlan::Open);

        // Model presenting one dialog, followed by any number of fresh toggle
        // presses while libadwaita is still running its close animation.
        slot = Some(7_u64);
        assert_eq!(
            dialog_toggle_plan(&slot),
            DialogTogglePlan::CloseExisting(7)
        );
        assert_eq!(slot, Some(7));
        assert_eq!(
            dialog_toggle_plan(&slot),
            DialogTogglePlan::CloseExisting(7)
        );
        assert_eq!(slot, Some(7), "force-close must not release the claim");

        // Only the dialog's `closed` signal clears the slot, after which a
        // genuinely new toggle may open the next instance.
        slot = None;
        assert_eq!(dialog_toggle_plan(&slot), DialogTogglePlan::Open);
    }

    #[test]
    fn cross_block_search_rejects_oversized_queries_before_regex_compilation() {
        assert_eq!(
            query_error(&"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES)),
            None
        );
        assert_eq!(
            query_error(&"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES + 1)),
            Some("Query is too long (maximum 8 KiB).")
        );
        assert!(query_error(&"界".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES / 3 + 1)).is_some());
    }

    #[test]
    fn exact_exit_composes_without_turning_invalid_input_into_a_broader_search() {
        let mut metadata = super::Metadata::default();
        assert_eq!(metadata.filters("").unwrap().exit_codes, None);
        for text in ["000", "1", "130", "255"] {
            metadata.exit = text.to_owned();
            assert_eq!(
                metadata
                    .filters("echo")
                    .unwrap()
                    .exit_codes
                    .unwrap()
                    .iter()
                    .collect::<Vec<_>>(),
                [text.parse::<i32>().unwrap()]
            );
        }
        metadata.failed_only = true;
        metadata.bookmarked_only = true;
        let filters = metadata.filters("").unwrap();
        assert_eq!(filters.exit_codes, super::ExitCodes::parse("255"));
        assert!(filters.failed_only && filters.bookmarked_only);
        for text in [" ", "+1", "0 ", "０", "256", "0000", "1\n2", "1,3-2", "0,"] {
            metadata.exit = text.to_owned();
            assert_eq!(metadata.filters("").err(), Some(super::EXIT_ERROR));
            assert_eq!(metadata.filters("echo").err(), Some(super::EXIT_ERROR));
        }
    }

    #[test]
    fn duration_ranges_compose_with_slow_and_exit_and_clear_independently() {
        let mut metadata = super::Metadata {
            exit: "0,101".to_owned(),
            slow_only: true,
            ..Default::default()
        };
        for (text, inside, outside) in [
            ("2s", 2_000, 1_999),
            ("500ms..2s", 500, 2_001),
            ("..1.5s", 1_500, 1_501),
            ("1分钟..", 60_000, 59_999),
            ("125..125", 125, 124),
        ] {
            metadata.duration = text.to_owned();
            for query in ["", "echo"] {
                let filters = metadata.filters(query).unwrap();
                let range = filters.duration.unwrap();
                assert!(range.contains(inside) && !range.contains(outside));
                assert_eq!(filters.exit_codes, super::ExitCodes::parse("0,101"));
                assert!(filters.slow_only);
                assert_eq!(
                    filters.slow_threshold_ms,
                    crate::block_view::SLOW_BLOCK_THRESHOLD_MS
                );
            }
        }
        metadata.duration.clear();
        let cleared = metadata.filters("").unwrap();
        assert!(cleared.duration.is_none() && cleared.slow_only);
        assert_eq!(cleared.exit_codes, super::ExitCodes::parse("0,101"));
        for text in ["..", "2s..1s", "1s\n2", "1s..2s..3s", "foo"] {
            metadata.duration = text.to_owned();
            assert_eq!(
                metadata.filters("").err(),
                Some(super::DURATION_FILTER_ERROR)
            );
            assert_eq!(
                metadata.filters("echo").err(),
                Some(super::DURATION_FILTER_ERROR)
            );
        }
    }

    #[test]
    fn folder_preserves_literal_paths_and_clears_without_affecting_other_filters() {
        let mut metadata = super::Metadata {
            directory: "Beam Project".to_string(),
            exit: "1,101".to_string(),
            duration: "2s".to_string(),
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["", "echo"] {
            let filters = metadata.filters(query).unwrap();
            let folder = filters.directory.unwrap();
            assert!(folder.matches(Some("/work/Beam Project/src")));
            assert!(!folder.matches(Some("/work/beam project/src")));
            assert!(!folder.matches(None));
            assert!(filters.bookmarked_only && filters.duration.unwrap().contains(2000));
            assert_eq!(filters.exit_codes, super::ExitCodes::parse("1,101"));
        }
        for invalid in ["  ", "project\nother", "a\tb", "src\u{200b}"] {
            metadata.directory = invalid.to_string();
            assert_eq!(
                metadata.filters("").err(),
                Some(super::DIRECTORY_FILTER_ERROR)
            );
            assert_eq!(
                metadata.filters("echo").err(),
                Some(super::DIRECTORY_FILTER_ERROR)
            );
        }
        metadata.directory.clear();
        let filters = metadata.filters("echo").unwrap();
        assert!(filters.directory.is_none() && filters.bookmarked_only);
        assert_eq!(filters.duration, super::DurationFilter::parse("2s"));
        assert_eq!(filters.exit_codes, super::ExitCodes::parse("1,101"));
    }

    #[test]
    fn cross_block_search_memory_is_bounded_and_keeps_all_filters() {
        let options = CrossBlockSearchOptions {
            case_sensitive: true,
            regex: true,
            whole_word: true,
        };
        let remembered = memory(
            "needle",
            options,
            CrossBlockSearchScope::Output,
            super::Metadata {
                exit: "130".to_owned(),
                duration: "..1.5s".to_owned(),
                directory: "Beam Project".to_owned(),
                failed_only: true,
                slow_only: true,
                bookmarked_only: true,
                background_only: true,
                mode: super::ResultMode {
                    one_per_block: true,
                    newest_first: true,
                },
            },
        );
        assert_eq!(remembered.query, "needle");
        assert_eq!(remembered.options, options);
        assert_eq!(remembered.scope, CrossBlockSearchScope::Output);
        assert_eq!(remembered.metadata.exit, "130");
        assert_eq!(remembered.metadata.duration, "..1.5s");
        assert_eq!(remembered.metadata.directory, "Beam Project");
        assert!(remembered.metadata.failed_only);
        assert!(remembered.metadata.slow_only);
        assert!(remembered.metadata.bookmarked_only);
        assert!(remembered.metadata.background_only);
        let filters = remembered.metadata.filters(&remembered.query).unwrap();
        assert!(filters.one_per_block && filters.newest_first);

        let oversized = memory(
            &"x".repeat(CROSS_BLOCK_SEARCH_QUERY_LIMIT_BYTES + 1),
            options,
            CrossBlockSearchScope::Command,
            super::Metadata {
                exit: "0001".to_owned(),
                duration: "0".repeat(super::DURATION_FILTER_LIMIT + 1),
                directory: "界".repeat(super::DIRECTORY_FILTER_LIMIT + 1),
                failed_only: true,
                slow_only: false,
                bookmarked_only: true,
                background_only: true,
                mode: Default::default(),
            },
        );
        assert!(oversized.query.is_empty());
        assert_eq!(oversized.options, options);
        assert_eq!(oversized.scope, CrossBlockSearchScope::Command);
        assert!(oversized.metadata.filters("").is_err());
        assert_eq!(
            oversized.metadata.duration.len(),
            super::DURATION_FILTER_LIMIT + 1
        );
        assert_eq!(
            oversized.metadata.directory.chars().count(),
            super::DIRECTORY_FILTER_LIMIT + 1
        );
        assert!(oversized.metadata.failed_only);
        assert!(!oversized.metadata.slow_only);
        assert!(oversized.metadata.bookmarked_only);
        assert!(oversized.metadata.background_only);
        assert!(!super::Memory::default().metadata.bookmarked_only);
        assert!(!super::Memory::default().metadata.background_only);
    }

    #[test]
    fn result_modes_are_independent_for_search_and_browsing() {
        for one_per_block in [false, true] {
            for newest_first in [false, true] {
                let mode = super::ResultMode {
                    one_per_block,
                    newest_first,
                };
                let metadata = super::Metadata {
                    mode,
                    ..Default::default()
                };
                for query in ["", "build"] {
                    let filters = metadata.filters(query).unwrap();
                    assert_eq!(filters.one_per_block, one_per_block);
                    assert_eq!(filters.newest_first, newest_first);
                    let status = search_status_for_query(2, Some(1), false, query, mode);
                    assert_eq!(
                        status.contains("One per block"),
                        one_per_block && !query.is_empty()
                    );
                    assert_eq!(status.contains("Newest first"), newest_first);
                    assert_eq!(
                        status.starts_with("2 of 2 blocks"),
                        one_per_block || query.is_empty()
                    );
                }
            }
        }
    }

    #[test]
    fn search_status_and_navigation_report_position_and_stay_bounded() {
        use SelectionMove as Move;

        assert_eq!(search_status(0, None, false), "No matches.");
        assert_eq!(
            overlay_scan_status(
                0,
                None,
                false,
                || Some("No bookmarked blocks in retained history."),
                "needle",
                Default::default(),
            ),
            "No bookmarked blocks in retained history."
        );
        assert_eq!(
            overlay_scan_status(
                0,
                None,
                true,
                || panic!("only completed empty scans may inspect bookmark history"),
                "needle",
                Default::default(),
            ),
            search_status(0, None, true),
            "an incomplete scan keeps the budget copy even under Bookmarked"
        );
        assert_eq!(
            overlay_scan_status(
                1,
                Some(0),
                false,
                || panic!("only completed empty scans may inspect bookmark history"),
                "needle",
                Default::default(),
            ),
            "1 of 1 match"
        );
        assert_eq!(search_status(1, Some(0), false), "1 of 1 match");
        assert_eq!(
            search_status_for_query(2, Some(0), false, "", Default::default()),
            "1 of 2 blocks"
        );
        assert_eq!(
            search_status_for_query(0, None, false, "", Default::default()),
            "No blocks."
        );
        assert_eq!(
            search_status(CROSS_BLOCK_SEARCH_LIMIT, Some(36), false),
            "37 of 500 matches (capped) — refine your query."
        );
        assert!(search_status(3, None, true).contains("scan budget reached"));
        assert_eq!(selection_index(None, 0, Move::Next), None);
        assert_eq!(selection_index(None, 37, Move::Previous), Some(36));
        assert_eq!(selection_index(Some(36), 37, Move::Next), Some(0));
        assert_eq!(selection_index(Some(0), 37, Move::Previous), Some(36));
        assert_eq!(selection_index(Some(20), 37, Move::First), Some(0));
        assert_eq!(selection_index(Some(2), 37, Move::Last), Some(36));
        assert_eq!(selection_index(Some(23), 37, Move::PagePrevious), Some(13));
        assert_eq!(selection_index(Some(31), 37, Move::PageNext), Some(36));
    }

    #[test]
    fn refresh_preserves_identity_then_nearest_rank() {
        let mut selected = hit(None, None, None);
        selected.block_id = 2;
        let anchor = SelectionAnchor::new(&selected, 1);
        let with_id = |block_id| {
            let mut value = hit(None, None, None);
            value.block_id = block_id;
            value
        };
        let restore =
            |hits: &[CrossBlockHit], partial| refresh_selection_index(hits, Some(&anchor), partial);
        assert_eq!(restore(&[with_id(4), with_id(3)], true), None);
        assert_eq!(
            restore(&[with_id(4), with_id(3), selected.clone()], false),
            Some(2)
        );
        assert_eq!(restore(&[with_id(4), with_id(3)], false), Some(1));
        assert_eq!(restore(&[with_id(4)], false), Some(0));
        assert_eq!(refresh_selection_index(&[], None, true), None);
        assert_eq!(refresh_selection_index(&[with_id(4)], None, true), Some(0));
        assert_eq!(restore(&[], false), None);

        // After rotation the selected record is first. Metadata changes
        // cannot move the selection to a different record at its old rank.
        selected.duration_ms = Some(12);
        assert_eq!(restore(&[selected.clone(), with_id(3)], true), Some(0));
        let mut command = selected.clone();
        command.is_output = false;
        let mut other_line = selected.clone();
        other_line.line_no += 1;
        assert_eq!(restore(&[command, other_line, selected], false), Some(2));
    }

    #[test]
    fn continuous_review_advances_only_after_a_live_jump() {
        assert_eq!(
            idle_status(),
            "Browse blocks or type to search. F5 refreshes; Shift+Enter jumps and advances; Ctrl+Shift+U resets."
        );
        assert_eq!(refresh_status(), "Refreshing blocks…");
        assert!(should_step(JumpOutcome::Close, true));
        assert!(!should_step(JumpOutcome::Close, false));
        assert!(!should_step(JumpOutcome::ShowSnapshot(7), true));
        assert!(!should_step(JumpOutcome::KeepOpen, true));
    }
}
