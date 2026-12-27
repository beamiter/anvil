//! Bounded find/search state and navigation for Block-mode terminal history.
//!
//! Find combines shared live/history frames and completed text documents.
//! Compatibility builds retain VTE highlighting and cursor replay. The
//! metadata filter pass supports the command palette and dashboard counts.

use gtk::glib;
use gtk::prelude::*;
use relm4::gtk;
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
use vte4::TerminalExt;

use super::{
    contains_case_insensitive, replace_finished_block_selection, BackendRecordRef, BlockFilters,
    BlockState, TermView, MAX_ZONE_SNAPSHOT_BYTES,
};

/// What a Find in this pane searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindScope {
    /// The finished blocks (and the running command's output).
    Blocks,
    /// Only the screen the live terminal shows. An alternate-screen app
    /// (claude's fullscreen UI, opencode, vim) owns the pane and every finished
    /// card is hidden, so counting their matches reported hits the user could
    /// not see while the text on screen was never found.
    LiveScreen,
}

pub(crate) fn find_scope(state: BlockState) -> FindScope {
    if state == BlockState::AltScreen {
        FindScope::LiveScreen
    } else {
        FindScope::Blocks
    }
}

fn outcome_matches_filters(
    resolved_command: &str,
    raw_exit_code: Option<i32>,
    filters: &BlockFilters,
) -> bool {
    if let Some(codes) = &filters.exit_codes {
        let outcome =
            jterm_core::block_contract::classify_completed(Some(resolved_command), raw_exit_code);
        if !outcome
            .reported_exit_code()
            .is_some_and(|code| codes.contains(code))
        {
            return false;
        }
    }
    // An interrupted or suspended command (130/141/143/148) keeps its code for
    // the exit-code filter above, but is not a failure: Ctrl+Z on an agent TUI
    // must not land in "failed only" or failure navigation.
    !filters.failed_only || super::blocks::block_is_failure(resolved_command, raw_exit_code)
}

/// Stop common queries from turning a bounded output history into unbounded
/// match metadata or a long-running main-thread scan. Reaching the limit is
/// deliberately reported as capped even when the retained history happens to
/// contain exactly this many hits: proving equality would require scanning the
/// remainder, defeating the early-stop guarantee.
pub(crate) const FIND_MATCH_LIMIT: usize = 10_000;
pub(crate) use jterm_core::cross_block_search::{
    cross_block_search_continue_is_current, CrossBlockSearchCursor, CrossBlockSearchMidRecord,
    CrossBlockSearchOptions, CrossBlockSearchScope, FindScanBudget, CROSS_BLOCK_REGEX_SIZE_LIMIT,
};
/// VTE uses PCRE2 while match counting uses Rust's Unicode-aware regex engine.
/// UTF validates/decodes the subject as Unicode and UCP makes shorthand classes
/// such as `\d`, `\s`, and `\w` use Unicode properties on the VTE side too.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
const VTE_SEARCH_FLAGS: u32 = pcre2_sys::PCRE2_CASELESS
    | pcre2_sys::PCRE2_MULTILINE
    | pcre2_sys::PCRE2_UTF
    | pcre2_sys::PCRE2_UCP;

fn valid_search_pattern(pattern: &str, case_sensitive: bool) -> bool {
    pcre2::bytes::RegexBuilder::new()
        .utf(true)
        .ucp(true)
        .multi_line(true)
        .caseless(!case_sensitive)
        .build(pattern)
        .is_ok()
}

/// One searchable VTE surface. VTE owns the exact match positions and paints
/// every occurrence; Forge needs only the number of occurrences on each
/// surface to navigate across block boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindSurface {
    pub(crate) block_id: u64,
    pub(crate) block_index: usize,
    /// false = command VTE, true = output VTE.
    pub(crate) is_output: bool,
    /// Hit is painted on the backend's live VTE. In Block this means the
    /// still-running command (`block_id == 0`); in Unified completed records
    /// also map here because its whole history is one persistent surface.
    pub(crate) is_live: bool,
    /// Number of occurrences retained for navigation on this surface. Always
    /// positive and bounded by [`FIND_MATCH_LIMIT`].
    pub(crate) count: usize,
    /// Native VTE cursor position last confirmed by a successful search call.
    vte_cursor: Option<usize>,
    /// Replay queued when this native cursor was confirmed. Once that revision
    /// drains, returning navigation must restart the exact ordinal.
    pending_replay: Option<u64>,
    /// False when the match or scan budget stopped inside this surface.
    complete: bool,
    /// The first native step must wrap from a deliberately reset viewport
    /// cursor into a selected oldest-history window.
    initial_wrap: bool,
    /// Occurrence whose entry crosses VTE's one physical wrap boundary. For a
    /// viewport-first Unified domain this is the first counted history hit.
    wrap_before: Option<usize>,
    /// What this surface held at scan time. A card re-feed resets VTE's native
    /// selection and a re-window moves its rows, so the recorded cursor cannot
    /// be used after this stamp changes. Live/Unified surfaces use the neutral
    /// stamp because they are not independently re-rendered per record.
    render_stamp: super::blocks::RenderStamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FindHighlight {
    block_id: u64,
    block_index: usize,
    is_output: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FindCursor {
    surface: usize,
    occurrence: usize,
    /// Zero-based position across the compressed surface list.
    global: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FindQuery {
    text: String,
    use_regex: bool,
    case_sensitive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FindResume {
    block_id: u64,
    is_output: bool,
    occurrence: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RebuildReason {
    SurfaceChanged,
    Deadline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindFocusResult {
    Selected,
    Invalidated,
    /// Only our own fold reveal changed an otherwise-current render stamp.
    Revealed,
}

/// Incremental counts admit up to FIND_MATCH_LIMIT, independently of the
/// smaller palette jump budget. Callers clear the find pass on a partial miss.
fn step_incremental_occurrence_exact(occurrence: usize, mut step: impl FnMut() -> bool) -> bool {
    occurrence < FIND_MATCH_LIMIT && (0..=occurrence).all(|_| step())
}

fn resumed_find_cursor(surfaces: &[FindSurface], resume: FindResume) -> Option<FindCursor> {
    let mut global = 0;
    for (index, surface) in surfaces.iter().enumerate() {
        if !surface.is_live
            && surface.block_id == resume.block_id
            && surface.is_output == resume.is_output
        {
            return (resume.occurrence < surface.count).then_some(FindCursor {
                surface: index,
                occurrence: resume.occurrence,
                global: global + resume.occurrence,
            });
        }
        global += surface.count;
    }
    None
}

/// A single own-reveal replay, never a general selection-loss listener.
/// Signal closures hold weak references; dropping the find pass disconnects all
/// handlers even when the view disappears before VTE processes its queued feed.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
struct FindReplayRepair {
    active: Cell<bool>,
    terminal: glib::WeakRef<vte4::Terminal>,
    contents_handler: RefCell<Option<glib::SignalHandlerId>>,
    window: glib::WeakRef<gtk::Window>,
    focus_handler: RefCell<Option<glib::SignalHandlerId>>,
    editable: glib::WeakRef<gtk::Editable>,
    edit_handler: RefCell<Option<glib::SignalHandlerId>>,
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
impl FindReplayRepair {
    fn retire(&self) {
        self.active.set(false);
        if let (Some(object), Some(handler)) = (
            self.terminal.upgrade(),
            self.contents_handler.borrow_mut().take(),
        ) {
            object.disconnect(handler);
        }
        if let (Some(object), Some(handler)) = (
            self.window.upgrade(),
            self.focus_handler.borrow_mut().take(),
        ) {
            object.disconnect(handler);
        }
        if let (Some(object), Some(handler)) = (
            self.editable.upgrade(),
            self.edit_handler.borrow_mut().take(),
        ) {
            object.disconnect(handler);
        }
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
struct RetireFindReplay(Rc<FindReplayRepair>);

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
impl Drop for RetireFindReplay {
    fn drop(&mut self) {
        self.0.retire();
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
impl Drop for FindReplayRepair {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Native changes that can invalidate live match counts and coordinates.
/// Viewport scroll and selection are deliberately absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveFindStamp {
    contents_generation: u64,
    rows: i64,
    columns: i64,
    origin: Option<i64>,
}

#[cfg(anvil_shared_terminal)]
#[derive(Clone)]
struct SharedFind {
    terminal: Rc<super::SharedActiveTerminal>,
    frame: jterm_gtk_view::FindFrame,
    hits: Rc<[jterm_gtk_view::FindMatch]>,
}

// The published GTK dependency cannot prove retained Find identity yet. Its
// eventual inherent method takes precedence when that dependency is updated.
#[cfg(anvil_shared_terminal)]
#[allow(dead_code)]
trait RetainedFindCompatibility {
    fn same_retained_occurrence(&self, later: &Self) -> bool;
}

#[cfg(anvil_shared_terminal)]
impl RetainedFindCompatibility for jterm_gtk_view::FindMatch {
    fn same_retained_occurrence(&self, _later: &Self) -> bool {
        false
    }
}

#[cfg(anvil_shared_terminal)]
impl SharedFind {
    fn surface(count: usize, complete: bool) -> FindSurface {
        FindSurface {
            block_id: 0,
            block_index: 0,
            is_output: true,
            is_live: true,
            count,
            vte_cursor: None,
            pending_replay: None,
            complete,
            initial_wrap: false,
            wrap_before: None,
            render_stamp: super::blocks::NEUTRAL_RENDER_STAMP,
        }
    }

    fn scan(
        terminal: Rc<super::SharedActiveTerminal>,
        scope: FindScope,
        expression: &regex::Regex,
        budget: &mut FindScanBudget,
        limit: usize,
    ) -> Option<(Self, bool)> {
        let snapshot = terminal.find_snapshot(
            scope == FindScope::LiveScreen,
            budget.remaining_bytes(),
            &mut || budget.time_exhausted(),
        )?;
        let mut hits = Vec::new();
        let mut incomplete = snapshot.incomplete;
        'windows: for window in snapshot.windows {
            budget.consume_bytes(window.text().len());
            for found in expression.find_iter(window.text()) {
                if let Some(hit) = window.match_at(found.range()) {
                    hits.push(hit);
                    if hits.len() == limit {
                        break 'windows;
                    }
                    if hits.len().is_multiple_of(128) && budget.time_exhausted() {
                        incomplete = true;
                        break 'windows;
                    }
                }
            }
        }
        Some((
            Self {
                terminal,
                frame: snapshot.frame,
                hits: hits.into(),
            },
            incomplete,
        ))
    }
}

#[derive(Default)]
pub(crate) struct FindState {
    /// An asynchronous exact step failed; the next action must rebuild rather
    /// than falling through to an unrelated live-terminal search.
    invalidated: bool,
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    replay_repair: Option<Rc<FindReplayRepair>>,
    query: Option<FindQuery>,
    scope: Option<FindScope>,
    pub(crate) surfaces: Vec<FindSurface>,
    cursor: FindCursor,
    total: usize,
    capped: bool,
    scan_limited: bool,
    /// Only a transient deadline during completed-record scanning can be
    /// retried by another navigation key. Byte and match caps stay final.
    deadline_stopped: bool,
    /// Exact terminals with regexes installed by the current pass. Several
    /// logical Unified records can map to the same persistent VTE, so cleanup
    /// must deduplicate these handles rather than reconstructing them from the
    /// Block-only finished-widget list.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    highlighted_terminals: Vec<vte4::Terminal>,
    #[cfg(anvil_shared_terminal)]
    highlighted_commands: Vec<gtk::TextView>,
    /// Indexed by surface ordinal. Live and native surfaces have no document.
    #[cfg(anvil_shared_terminal)]
    document_matches: Vec<Option<Rc<super::document_highlights::DocumentMatches>>>,
    #[cfg(anvil_shared_terminal)]
    command_pattern: Option<regex::Regex>,
    #[cfg(anvil_shared_terminal)]
    shared: Option<SharedFind>,
    /// Highlights installed by the flat cross-block palette do not participate
    /// in incremental navigation, but must still be cleared without walking all
    /// retained blocks on every debounced query.
    extra_highlights: Vec<FindHighlight>,
    /// The live surface's counted range (see [`LiveAnchor`]), kept from the
    /// count so the steps start exactly where it did.
    live_anchor: Option<LiveAnchor>,
    live_stamp: Option<LiveFindStamp>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FindProgress {
    pub(crate) current: usize,
    pub(crate) total: usize,
    pub(crate) capped: bool,
    pub(crate) scan_limited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindSearchResult {
    NoMatches,
    InvalidRegex,
    ScanLimit,
    Matches(FindProgress),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindNavigationResult {
    /// No compressed Block search is active; the UI may use its classic VTE
    /// fallback instead.
    Inactive,
    Progress(FindProgress),
    /// The target block disappeared or VTE could not confirm the expected hit.
    /// The stale Block search has already been cleared.
    Invalidated,
}

/// Result of an action that targets one completed record by stable identity.
/// A Unified record jump is exact only when chrome proves the zone's row;
/// otherwise the retained snapshot is offered read-only, and only a record
/// with neither proof nor snapshot reports `LocationUnavailable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordNavigationResult {
    Navigated,
    NoMatchingRecord,
    /// The record exists and retains a bounded output snapshot; the UI
    /// presents it as a read-only view instead of scrolling anywhere.
    SnapshotView {
        record_id: u64,
    },
    LocationUnavailable,
}

/// Everything the read-only snapshot dialog presents for one metadata record.
/// Command identity and outcome come from the parser-fed record — never
/// re-read from any terminal surface — and the output text is the bounded
/// finalize-time snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordSnapshotView {
    pub(crate) cmd: String,
    pub(crate) exit_code: Option<i32>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) is_background: bool,
    pub(crate) output: String,
    pub(crate) truncated: bool,
}

impl RecordSnapshotView {
    /// One-line outcome header for the snapshot view. Unknown outcomes stay
    /// explicit and background output names itself; nothing here is inferred
    /// from a terminal surface.
    pub(crate) fn status_line(&self) -> String {
        let mut status = if self.is_background {
            "Background output".to_string()
        } else {
            match self.exit_code {
                Some(code) => format!("Exit code {code}"),
                None => "Exit code unknown (the shell reported none)".to_string(),
            }
        };
        if let Some(duration_ms) = self.duration_ms {
            status.push_str(&format!(
                " · {}",
                super::unified_chrome::format_block_duration(duration_ms)
            ));
        }
        status
    }

    /// User-facing truncation note; `None` when the snapshot is complete.
    pub(crate) fn truncation_note(&self) -> Option<String> {
        self.truncated.then(|| {
            format!(
                "Output truncated to the last {} KiB.",
                MAX_ZONE_SNAPSHOT_BYTES / 1024
            )
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindDirection {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeCursorAction {
    AlreadySelected,
    Step { wrap_once: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BoundedMatchCount {
    count: usize,
    reached_limit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowMatchPlan {
    count: usize,
    reached_limit: bool,
    incomplete: bool,
    initial_wrap: bool,
    wrap_before: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegexConsumption {
    Consuming,
    ZeroWidth,
    Never,
}

/// Classify valid Rust regexes before installing the corresponding PCRE2 regex.
/// Patterns capable of zero-width matches are rejected: VTE and Rust's iterator
/// do not expose compatible cursor semantics for assertions such as `^`, `\b`,
/// or optional/empty repetitions.
fn regex_consumption(pattern: &str) -> Result<RegexConsumption, ()> {
    let hir = regex_syntax::parse(pattern).map_err(|_| ())?;
    match hir.properties().minimum_len() {
        Some(0) => Ok(RegexConsumption::ZeroWidth),
        Some(_) => Ok(RegexConsumption::Consuming),
        None => Ok(RegexConsumption::Never),
    }
}

/// The live VTE's scrollback and screen as plain text: the buffer that
/// `search_find_next` walks. VTE writes no newline inside a soft-wrapped row,
/// so a wrapped line reads as one line here just as VTE's search sees it.
/// The dump is bounded by the configured scrollback and is only taken for an
/// explicit search. `None` when VTE cannot write it; the caller then falls
/// back to the raw capture.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn live_vte_search_text(vte: &vte4::Terminal, from_row: i64) -> Option<String> {
    use gtk::prelude::*;

    let adjustment = vte.vadjustment()?;
    // Absolute ring rows, the coordinates of the adjustment and the cursor.
    let last_row = adjustment.upper() as i64 - 1;
    if from_row > last_row {
        return Some(String::new());
    }
    vte.text_range_format(
        vte4::Format::Text,
        from_row,
        0,
        last_row,
        vte.column_count(),
    )
    .0
    .map(|text| text.to_string())
}

/// Where the live VTE's Find counts from and where its native steps start.
///
/// `from_row` is where the running command's card began (`origin`, the
/// prompt's own row; the ring's first row when unknown). Below it everything
/// is this command's: with `preserve_live_scrollback` the rows above are
/// earlier commands' output, which their finished cards already count.
///
/// VTE starts a forward search with no selection at the top of its view, so
/// the view is put at `view_row` before the first step (see
/// `anchor_live_native_search`). A view cannot start below its last page,
/// so `view_row` is `from_row` clamped there; the matches between the two
/// are stepped over silently ([`LiveAnchor::skip`]). What is counted is then
/// exactly what Next walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveAnchor {
    view_row: i64,
    from_row: i64,
    /// Matches in `view_row..from_row`, stepped over before the first one
    /// counted.
    skip: usize,
}

fn live_search_rows(lower: f64, upper: f64, page_size: f64, origin: Option<i64>) -> (i64, i64) {
    let lower = lower as i64;
    let last_row = (upper as i64 - 1).max(lower);
    let last_page = ((upper - page_size) as i64).max(lower);
    let from_row = origin.unwrap_or(lower).clamp(lower, last_row);
    (from_row.min(last_page), from_row)
}

/// Point the live VTE's native search at the ends of the counted range before
/// the first step into the live surface: a forward step starts at the view's
/// top row (`anchor`), a backward one at the view's bottom (the buffer's end).
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn anchor_live_native_search(
    vte: &vte4::Terminal,
    direction: FindDirection,
    anchor: LiveAnchor,
) -> bool {
    use gtk::prelude::*;

    vte.unselect_all();
    let Some(adjustment) = vte.vadjustment() else {
        return false;
    };
    match direction {
        FindDirection::Next => {
            adjustment.set_value(anchor.view_row as f64);
            vte.search_set_wrap_around(false);
            for _ in 0..anchor.skip {
                if !vte.search_find_next() {
                    return false;
                }
            }
        }
        FindDirection::Previous => adjustment
            .set_value((adjustment.upper() - adjustment.page_size()).max(adjustment.lower())),
    }
    true
}

/// Matches in the live rows `view_row..from_row`: on the view's last page,
/// above the running command, and not counted (see [`LiveAnchor`]).
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn live_rows_skipped(
    vte: &vte4::Terminal,
    regex: &regex::Regex,
    view_row: i64,
    from_row: i64,
) -> usize {
    if view_row >= from_row {
        return 0;
    }
    vte.text_range_format(
        vte4::Format::Text,
        view_row,
        0,
        from_row - 1,
        vte.column_count(),
    )
    .0
    .map_or(0, |text| regex.find_iter(&text).count())
}

fn bounded_match_count(
    regex: &regex::Regex,
    haystack: &str,
    remaining: usize,
) -> BoundedMatchCount {
    if remaining == 0 {
        return BoundedMatchCount {
            count: 0,
            reached_limit: true,
        };
    }
    let count = regex.find_iter(haystack).take(remaining).count();
    BoundedMatchCount {
        count,
        reached_limit: count == remaining,
    }
}

fn plan_matching_windows(
    regex: &regex::Regex,
    windows: &[super::BackendSearchWindow],
    remaining: usize,
) -> Option<WindowMatchPlan> {
    let exact_domain = windows.iter().all(|window| !window.incomplete);
    if !exact_domain {
        return windows.iter().find_map(|window| {
            let found = bounded_match_count(regex, &window.text, remaining);
            (found.count > 0).then_some(WindowMatchPlan {
                count: found.count,
                reached_limit: found.reached_limit,
                incomplete: true,
                initial_wrap: window.initial_wrap,
                wrap_before: None,
            })
        });
    }

    let mut count = 0usize;
    let mut reached_limit = false;
    let mut initial_wrap = false;
    let mut wrap_before = None;
    for window in windows {
        let found = bounded_match_count(regex, &window.text, remaining.saturating_sub(count));
        if found.count > 0 {
            if count == 0 {
                initial_wrap = window.initial_wrap;
            }
            if window.initial_wrap && wrap_before.is_none() {
                wrap_before = Some(count);
            }
            count += found.count;
        }
        if found.reached_limit {
            reached_limit = true;
            break;
        }
    }
    (count > 0).then_some(WindowMatchPlan {
        count,
        reached_limit,
        incomplete: reached_limit,
        initial_wrap,
        // A completely counted native domain has one cyclic boundary. If its
        // wrapped region contains no hit, that boundary precedes occurrence 0.
        wrap_before: wrap_before.or((!reached_limit).then_some(0)),
    })
}

/// Select one forward native hit from the current viewport, without wrapping.
/// Used when absolute ring rows are temporarily untrusted: the selected match
/// is real, while its total and any further navigation remain fail-closed.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn focus_one_native_forward_match(terminal: &vte4::Terminal, regex: &vte4::Regex) -> bool {
    terminal.search_set_regex(None::<&vte4::Regex>, 0);
    terminal.unselect_all();
    terminal.search_set_regex(Some(regex), 0);
    terminal.search_set_wrap_around(false);
    let found = terminal.search_find_next();
    if !found {
        terminal.search_set_regex(None::<&vte4::Regex>, 0);
    }
    found
}

fn step_compressed_cursor(
    surfaces: &[FindSurface],
    cursor: FindCursor,
    total: usize,
    capped: bool,
    direction: FindDirection,
) -> Option<(FindCursor, bool)> {
    let current = surfaces.get(cursor.surface)?;
    if current.count == 0 || total == 0 {
        return None;
    }
    // The final retained occurrence is not necessarily the real final match
    // when scanning stopped at the cap. Do not wrap through VTE: Next would
    // select cap+1, while Previous from the first match would select the real
    // (unknown) tail and desynchronize the compressed cursor.
    if capped
        && (matches!(
            direction,
            FindDirection::Next if cursor.global + 1 == total
        ) || matches!(direction, FindDirection::Previous if cursor.global == 0))
    {
        return Some((cursor, false));
    }

    let mut next = cursor;
    let surface_changed = match direction {
        FindDirection::Next if cursor.occurrence + 1 < current.count => {
            next.occurrence += 1;
            false
        }
        FindDirection::Next => {
            next.surface = (cursor.surface + 1) % surfaces.len();
            next.occurrence = 0;
            true
        }
        FindDirection::Previous if cursor.occurrence > 0 => {
            next.occurrence -= 1;
            false
        }
        FindDirection::Previous => {
            next.surface = if cursor.surface == 0 {
                surfaces.len() - 1
            } else {
                cursor.surface - 1
            };
            next.occurrence = surfaces[next.surface].count.checked_sub(1)?;
            true
        }
    };
    next.global = match direction {
        FindDirection::Next => (cursor.global + 1) % total,
        FindDirection::Previous if cursor.global == 0 => total - 1,
        FindDirection::Previous => cursor.global - 1,
    };
    Some((next, surface_changed))
}

fn native_cursor_action(
    surface: &FindSurface,
    occurrence: usize,
    direction: FindDirection,
) -> Option<NativeCursorAction> {
    if occurrence >= surface.count {
        return None;
    }
    if surface.vte_cursor == Some(occurrence) {
        return Some(NativeCursorAction::AlreadySelected);
    }
    let wrap_once = match (surface.vte_cursor, direction) {
        (None, FindDirection::Next) if occurrence == 0 => surface.initial_wrap,
        (None, FindDirection::Previous) if occurrence + 1 == surface.count => false,
        (Some(current), FindDirection::Next)
            if current + 1 < surface.count && occurrence == current + 1 =>
        {
            surface.wrap_before == Some(occurrence)
        }
        (Some(current), FindDirection::Previous) if current > 0 && occurrence + 1 == current => {
            surface.wrap_before == Some(current)
        }
        (Some(current), FindDirection::Next)
            if surface.complete && current + 1 == surface.count && occurrence == 0 =>
        {
            surface.wrap_before == Some(0)
        }
        (Some(0), FindDirection::Previous)
            if surface.complete && occurrence + 1 == surface.count =>
        {
            surface.wrap_before == Some(0)
        }
        _ => return None,
    };
    Some(NativeCursorAction::Step { wrap_once })
}

/// Resolve a logical move only while it still names the render VTE was counted
/// against. This guard deliberately precedes `AlreadySelected`: a one-hit pass
/// can otherwise keep reporting its stale highlight forever without taking a
/// native step that would notice the card was re-fed.
fn validated_native_cursor_action(
    surface: &FindSurface,
    occurrence: usize,
    direction: FindDirection,
    current_render_stamp: Option<super::blocks::RenderStamp>,
) -> Option<NativeCursorAction> {
    let render_is_current = (surface.is_live && surface.block_id == 0)
        || current_render_stamp.is_some_and(|stamp| stamp == surface.render_stamp);
    render_is_current
        .then(|| native_cursor_action(surface, occurrence, direction))
        .flatten()
}

fn retry_deadline_at_edge(state: &FindState, direction: FindDirection) -> bool {
    if !state.deadline_stopped || state.invalidated || state.total >= FIND_MATCH_LIMIT {
        return false;
    }
    if state.total == 0 {
        return true;
    }
    let at_edge = match direction {
        FindDirection::Next => state.cursor.global + 1 == state.total,
        FindDirection::Previous => state.cursor.global == 0,
    };
    at_edge
        && state
            .surfaces
            .get(state.cursor.surface)
            .is_some_and(|surface| surface.complete && !surface.is_live)
}

fn retry_extends_prefix(
    previous_total: usize,
    surfaces: &[FindSurface],
    total: usize,
    anchor: FindResume,
) -> bool {
    total > previous_total && resumed_find_cursor(surfaces, anchor).is_some()
}

fn find_progress(state: &FindState) -> Option<FindProgress> {
    (!state.surfaces.is_empty() && state.total > 0).then_some(FindProgress {
        current: state.cursor.global + 1,
        total: state.total,
        capped: state.capped,
        scan_limited: state.scan_limited,
    })
}

/// Finalized-record identity observed by an open cross-block picker. Length
/// alone is insufficient because retention can evict one old record while a
/// new one arrives in the same update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrossBlockSearchVersion {
    len: usize,
    oldest: Option<u64>,
    newest: Option<u64>,
    bookmark_revision: u64,
}

impl CrossBlockSearchVersion {
    /// A bookmark edit changes row membership only for Bookmarked searches.
    /// Keep the full version for polling so external edits still refresh stars.
    pub(crate) fn for_results(mut self, bookmarked_only: bool) -> Self {
        if !bookmarked_only {
            self.bookmark_revision = 0;
        }
        self
    }

    /// A locally handled star change must not hide a concurrent history rotation.
    pub(crate) fn with_bookmarks_from(self, current: Self) -> Self {
        Self {
            bookmark_revision: current.bookmark_revision,
            ..self
        }
    }
}

fn cross_block_search_version<I>(ids: I, bookmark_revision: u64) -> CrossBlockSearchVersion
where
    I: IntoIterator<Item = u64>,
    I::IntoIter: DoubleEndedIterator + ExactSizeIterator,
{
    // Polling and every continuation need only the two endpoints. Traversing
    // all records would also look up every retained Unified snapshot.
    let mut ids = ids.into_iter();
    let len = ids.len();
    let oldest = ids.next();
    CrossBlockSearchVersion {
        len,
        oldest,
        newest: ids.next_back().or(oldest),
        bookmark_revision,
    }
}

fn pattern_options(options: CrossBlockSearchOptions) -> super::prepared_search::PatternOptions {
    super::prepared_search::PatternOptions {
        case_sensitive: options.case_sensitive,
        regex: options.regex,
        whole_word: options.whole_word,
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn cross_block_pattern(pattern: &str, options: CrossBlockSearchOptions) -> String {
    if options.regex {
        pattern.to_string()
    } else {
        regex::escape(pattern)
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn vte_cross_block_pattern(pattern: &str, options: CrossBlockSearchOptions) -> String {
    let pattern = cross_block_pattern(pattern, options);
    if options.whole_word {
        let pattern = if options.regex {
            super::prepared_search::whole_word_body(&pattern).unwrap_or(pattern)
        } else {
            pattern
        };
        let word = r"[\p{L}\p{M}\p{N}\p{Pc}\x{200C}\x{200D}]";
        format!(r"(?<!{word})(?:{pattern})(?!{word})")
    } else {
        pattern
    }
}

/// Keep each occurrence in a completed GTK document, including adjacent hits.
/// The paint pass translates these once to GTK offsets before merging tags.
fn plan_document_matches(
    expression: &regex::Regex,
    window: &super::BackendSearchWindow,
    remaining: usize,
    spans: &mut Vec<std::ops::Range<usize>>,
) -> Option<WindowMatchPlan> {
    spans.extend(
        expression
            .find_iter(&window.text)
            .take(remaining)
            .map(|found| found.range()),
    );
    let count = spans.len();
    let reached_limit = count == remaining;
    let incomplete = window.incomplete || reached_limit;
    (count > 0).then_some(WindowMatchPlan {
        count,
        reached_limit,
        incomplete,
        initial_wrap: false,
        wrap_before: (!incomplete).then_some(0),
    })
}

#[cfg(all(test, anvil_vte_oracle))]
fn cross_block_match_count(regex: &regex::Regex, line: &str, whole_word: bool) -> usize {
    super::cross_block_matches::line_matches(regex, line, whole_word).count()
}

// Resolve one selected line without retaining a second copy of the transcript
// or walking every line before a hit near the end of a large capture.
const MATCH_COPY_LIMIT: usize = 64 * 1024;
const MATCH_CHANGED: &str = "Match no longer available. Refresh and try again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchedLine {
    record_index: usize,
    bytes: std::ops::Range<usize>,
    // Short lines already have an exact copy in line_text. Check the hidden
    // part too when a clipped preview is all the row can retain.
    fingerprint: Option<u64>,
}

impl MatchedLine {
    fn fingerprint(line: &str) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let mut state = DefaultHasher::new();
        state.write(line.as_bytes());
        state.finish()
    }

    fn new(record_index: usize, surface: &str, line: &str, preview: &str) -> Self {
        // lines_from yields borrowed subslices of this exact surface. Keep
        // only their relative byte positions, never an address or a borrow.
        let start = line.as_ptr().addr() - surface.as_ptr().addr();
        Self {
            record_index,
            bytes: start..start + line.len(),
            fingerprint: (line.len() <= MATCH_COPY_LIMIT && line != preview)
                .then(|| Self::fingerprint(line)),
        }
    }

    pub(crate) fn clipped(&self) -> bool {
        self.fingerprint.is_some() || self.bytes.len() > MATCH_COPY_LIMIT
    }

    fn resolve<'a>(
        &self,
        record: BackendRecordRef<'a>,
        hit: &CrossBlockHit,
    ) -> Result<&'a str, &'static str> {
        if record.id() != hit.block_id {
            return Err(MATCH_CHANGED);
        }
        if self.bytes.len() > MATCH_COPY_LIMIT {
            return Err("Line is too long to copy (maximum 64 KiB).");
        }
        let surface = if hit.is_output {
            // Both backends discard the head. A cut can split the first
            // retained line, but subsequent lines still have a known start.
            let head_lost = match record {
                BackendRecordRef::Block(block) => block.output_head_dropped,
                BackendRecordRef::Metadata { snapshot, .. } => {
                    snapshot.is_some_and(|s| s.truncated)
                }
            };
            if head_lost && self.bytes.start == 0 {
                return Err("The beginning of this output line may be missing.");
            }
            record.output().ok_or(MATCH_CHANGED)?
        } else {
            let truncated = match record {
                BackendRecordRef::Block(block) => block.command_truncated,
                BackendRecordRef::Metadata { record, .. } => {
                    record.command_source == super::CommandTextSource::ScreenAfterTruncation
                }
            };
            if truncated {
                return Err("The command was truncated.");
            }
            record.command()
        };
        let line = surface.get(self.bytes.clone()).ok_or(MATCH_CHANGED)?;
        let after = &surface[self.bytes.end..];
        if (self.bytes.start > 0 && surface.as_bytes()[self.bytes.start - 1] != b'\n')
            || !(after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n"))
            || match self.fingerprint {
                Some(expected) => Self::fingerprint(line) != expected,
                None => line != hit.line_text,
            }
        {
            return Err(MATCH_CHANGED);
        }
        if line.is_empty() {
            return Err("The matching line is empty.");
        }
        if line.chars().any(|ch| {
            ch != '\t'
                && (ch.is_control()
                    || jterm_core::review_input::is_terminal_visual_spoofing_character(ch))
        }) {
            return Err("Cannot copy a line containing unsafe control characters.");
        }
        Ok(line)
    }
}

/// The rows contain previews. Budget the original UTF-8 bytes and separators
/// before fetching any text, then resolve every row against one retained view.
/// A failure in even the last row must leave the previous clipboard intact.
fn matching_lines_text(
    records: &super::BackendRecords<'_>,
    hits: &[CrossBlockHit],
) -> Result<String, &'static str> {
    if hits.is_empty() {
        return Err("No matching lines to copy.");
    }
    let mut bytes = hits.len() - 1;
    for hit in hits {
        let location = hit
            .matched_line
            .as_ref()
            .ok_or("Type a query to copy a matching line.")?;
        bytes = bytes.saturating_add(location.bytes.len());
        if bytes > MATCH_COPY_LIMIT {
            return Err(if hits.len() == 1 {
                "Line is too long to copy (maximum 64 KiB)."
            } else {
                "Matching lines exceed 64 KiB. Narrow the search before copying."
            });
        }
    }
    let mut text = String::with_capacity(bytes);
    for hit in hits {
        let location = hit.matched_line.as_ref().ok_or(MATCH_CHANGED)?;
        let record = records.get(location.record_index).ok_or(MATCH_CHANGED)?;
        let line = location.resolve(record, hit)?;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    Ok(text)
}

/// One result row from the built-in cross-block substring/regex scan. Carries enough
/// context for a flat result list — block id (for jump), surface flag (so
/// the per-block VTE search cursor goes to the right widget), the 1-based
/// line number inside that surface, the line snippet itself (trimmed/
/// truncated for display), and a one-line cmd preview for context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossBlockHit {
    pub block_id: u64,
    pub is_output: bool,
    pub line_no: usize,
    pub line_text: String,
    /// Metadata browser rows have no text match to copy.
    pub(crate) matched_line: Option<MatchedLine>,
    pub cmd_preview: String,
    /// Outcome of the record the hit came from. Carried on the hit so the
    /// palette can show which `cargo build` failed without making the user
    /// jump to each one to find out.
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub cwd: Option<std::sync::Arc<str>>,
    /// Zero-based index of this row's first match within its command/output
    /// surface. VTE advances by matches (not matching lines), so this is the
    /// position required to make an activated result land where its label says.
    pub occurrence: usize,
}

/// Outcome of a cross-block palette scan. Hit rows stay app-owned
/// ([`CrossBlockHit`] carries optional exit_code / duration_ms / cwd for
/// palette chrome; forge now matches); the shared report shell lives in
/// [`jterm_core::cross_block_search`].
pub type CrossBlockSearchReport =
    jterm_core::cross_block_search::CrossBlockSearchReport<CrossBlockHit>;

/// Bound native VTE cursor work performed by one palette activation.
fn bounded_occurrence_steps(occurrence: usize) -> Option<usize> {
    const MAX_JUMP_STEPS: usize = 4_096;
    occurrence
        .checked_add(1)
        .filter(|steps| *steps <= MAX_JUMP_STEPS)
}

/// Execute the complete bounded jump. `all` short-circuits on the first native
/// miss, so a surface that contains fewer matches than the scan recorded can
/// never turn a partial walk into a successful (but wrong) highlight.
fn step_to_occurrence_exact(occurrence: usize, mut step: impl FnMut() -> bool) -> bool {
    bounded_occurrence_steps(occurrence).is_some_and(|steps| (0..steps).all(|_| step()))
}

/// Drive one VTE search cursor transactionally. A miss can happen only after
/// earlier steps selected a real (but wrong) match; removing the regex alone
/// leaves that partial selection behind in VTE. Roll the whole native cursor
/// state back so a failed palette activation cannot strand a stale highlight.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn step_vte_to_occurrence_exact(terminal: &vte4::Terminal, occurrence: usize) -> bool {
    if step_to_occurrence_exact(occurrence, || terminal.search_find_next()) {
        true
    } else {
        terminal.search_set_regex(None::<&vte4::Regex>, 0);
        terminal.unselect_all();
        false
    }
}

/// Metadata browsing and command titles show the start of the line.
fn snippet(line: &str) -> String {
    super::cross_block_matches::snippet(line, 0..0)
}

fn command_preview(command: &str) -> String {
    snippet(command.lines().next().unwrap_or(command))
}

fn duration_matches(duration: Option<u64>, filters: &BlockFilters) -> bool {
    let Some(ms) = duration else {
        return filters.duration.is_none() && !filters.slow_only;
    };
    filters.duration.is_none_or(|range| range.contains(ms))
        && (!filters.slow_only || ms >= filters.slow_threshold_ms)
}

fn has_command_lifecycle_filters(filters: &BlockFilters) -> bool {
    filters.directory.is_some()
        || filters.exit_codes.is_some()
        || filters.duration.is_some()
        || filters.failed_only
        || filters.slow_only
}

fn record_matches_filters_with_bookmark(
    record: BackendRecordRef<'_>,
    filters: &BlockFilters,
    is_bookmarked: bool,
) -> bool {
    let is_background = record.is_background();
    (!filters.background_only || is_background)
        && (!filters.bookmarked_only || is_bookmarked)
        // Background output has no command lifecycle, even when legacy
        // metadata carries a directory, exit code or duration.
        && (!is_background || !has_command_lifecycle_filters(filters))
        && filters.directory.as_ref().is_none_or(|filter| filter.matches(record.cwd()))
        && record_outcome_matches_filters(record, filters)
        && duration_matches(record.duration_ms(), filters)
}

#[cfg(test)]
fn record_matches_filters(record: BackendRecordRef<'_>, filters: &BlockFilters) -> bool {
    record_matches_filters_with_bookmark(record, filters, false)
}

/// Classify outcome without allowing command text to override the backend's
/// record identity. Block records derive that identity from commandlessness,
/// while Unified metadata carries an explicit bit that is authoritative in
/// both directions. The sentinel is classification-only: it never becomes
/// searchable or visible in a result row.
fn record_outcome_matches_filters(record: BackendRecordRef<'_>, filters: &BlockFilters) -> bool {
    const EXPLICIT_FOREGROUND_COMMAND: &str = "<foreground command unavailable>";

    let command = record.command();
    let classification_command = if !record.is_background() && command.trim().is_empty() {
        EXPLICIT_FOREGROUND_COMMAND
    } else {
        command
    };
    outcome_matches_filters(classification_command, record.exit_code(), filters)
}

#[cfg(test)]
fn has_metadata_filters(filters: &BlockFilters) -> bool {
    has_command_lifecycle_filters(filters) || filters.bookmarked_only || filters.background_only
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookmarkedEmptyReason {
    NoRetainedBookmarks,
    MetadataMismatch,
    NoRetainedTextInScope,
    QueryMismatch,
}

impl BookmarkedEmptyReason {
    fn status(self) -> &'static str {
        match self {
            Self::NoRetainedBookmarks => "No bookmarked blocks in retained history.",
            Self::MetadataMismatch => "No bookmarked blocks match all selected filters.",
            Self::NoRetainedTextInScope => "No bookmarked blocks with retained text in this scope.",
            Self::QueryMismatch => "No matches in bookmarked blocks.",
        }
    }
}

fn first_meaningful_line(text: &str) -> Option<(usize, &str)> {
    text.lines()
        .enumerate()
        .find(|(_, line)| !line.trim().is_empty())
}

/// Explain an empty Bookmarked result without conflating missing retained
/// identity, metadata-filter exclusion, unavailable scoped text, and a real
/// query miss. The caller invokes this only after the bounded search returned
/// zero results, so an eligible scoped record with an empty query is not an
/// expected terminal branch.
fn bookmarked_empty_reason<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    bookmarks: &HashSet<u64>,
    scope: CrossBlockSearchScope,
    filters: &BlockFilters,
    query: &str,
) -> Option<BookmarkedEmptyReason> {
    let mut has_live_bookmark = false;
    let mut has_metadata_match = false;

    for record in records {
        if !bookmarks.contains(&record.id()) {
            continue;
        }
        has_live_bookmark = true;
        if !record_matches_filters_with_bookmark(record, filters, true) {
            continue;
        }
        has_metadata_match = true;
        if metadata_filter_line(record.command(), || record.output(), scope).is_some() {
            return (!query.is_empty()).then_some(BookmarkedEmptyReason::QueryMismatch);
        }
    }

    if !has_live_bookmark {
        Some(BookmarkedEmptyReason::NoRetainedBookmarks)
    } else if !has_metadata_match {
        Some(BookmarkedEmptyReason::MetadataMismatch)
    } else {
        Some(BookmarkedEmptyReason::NoRetainedTextInScope)
    }
}

/// Do not inspect retained output when the selected scope already resolves
/// from the command. Besides avoiding a full leading-blank-line scan, this
/// keeps Command-only browsing within its command-only scan-byte budget.
fn metadata_filter_line<'a>(
    command: &'a str,
    output: impl FnOnce() -> Option<&'a str>,
    scope: CrossBlockSearchScope,
) -> Option<(bool, usize, &'a str)> {
    let command_line = first_meaningful_line(command);
    let output_line = || output().and_then(first_meaningful_line);
    match scope {
        CrossBlockSearchScope::All => command_line
            .map(|(index, line)| (false, index + 1, line))
            .or_else(|| output_line().map(|(index, line)| (true, index + 1, line))),
        CrossBlockSearchScope::Command => {
            let (index, line) = command_line?;
            Some((false, index + 1, line))
        }
        CrossBlockSearchScope::Output => {
            let (index, line) = output_line()?;
            Some((true, index + 1, line))
        }
    }
}

/// An empty text query is a block browser, with optional metadata filters.
/// Represent each eligible record once, choosing the first meaningful line
/// on the requested surface.
fn metadata_filter_hit(
    record: BackendRecordRef<'_>,
    scope: CrossBlockSearchScope,
) -> Option<CrossBlockHit> {
    let command = record.command();
    let (is_output, line_no, line) = metadata_filter_line(command, || record.output(), scope)?;
    Some(CrossBlockHit {
        block_id: record.id(),
        is_output,
        line_no,
        line_text: snippet(line),
        matched_line: None,
        cmd_preview: command_preview(command),
        exit_code: record.exit_code(),
        duration_ms: record.duration_ms(),
        cwd: record.cwd().map(std::sync::Arc::from),
        occurrence: 0,
    })
}

#[cfg(test)]
fn metadata_filter_hits<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    scope: CrossBlockSearchScope,
    max_hits: usize,
    filters: &BlockFilters,
) -> Vec<CrossBlockHit> {
    metadata_filter_hits_with_bookmarks(records, scope, max_hits, filters, &HashSet::new())
}

#[cfg(test)]
fn metadata_filter_hits_with_bookmarks<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    scope: CrossBlockSearchScope,
    max_hits: usize,
    filters: &BlockFilters,
    bookmarks: &HashSet<u64>,
) -> Vec<CrossBlockHit> {
    // These small fixtures assert the complete set of eligible rows. A
    // scheduler pause must not make a partial slice look like a filter miss.
    // Deadline and resume tests supply explicit budgets to the scanner.
    let mut budget = FindScanBudget {
        time_limit: std::time::Duration::MAX,
        ..FindScanBudget::for_cross_block()
    };
    let (hits, resume) = metadata_filter_hits_with_budget(
        records,
        scope,
        max_hits,
        filters,
        bookmarks,
        &mut budget,
        None,
    );
    assert!(
        resume.is_none(),
        "metadata fixture exceeded its byte budget"
    );
    hits
}

fn metadata_filter_hits_with_budget<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    scope: CrossBlockSearchScope,
    max_hits: usize,
    filters: &BlockFilters,
    bookmarks: &HashSet<u64>,
    scan_budget: &mut FindScanBudget,
    resume: Option<&CrossBlockSearchCursor>,
) -> (Vec<CrossBlockHit>, Option<CrossBlockSearchCursor>) {
    let start_index = resume.map_or(0, |cursor| cursor.record_index);
    let mut hits = Vec::new();
    for (index, record) in records.into_iter().enumerate().skip(start_index) {
        if hits.len() >= max_hits {
            break;
        }
        if !must_advance_resumed_record(index, resume, scan_budget) && scan_budget.exhausted() {
            return (
                hits,
                Some(CrossBlockSearchCursor {
                    record_index: index,
                    mid: None,
                }),
            );
        }
        scan_budget.consume_bytes(record.command().len());
        if filters.directory.is_some() {
            scan_budget.consume_bytes(record.cwd().map_or(0, str::len));
        }
        // All/Cmd browse resolves directly from command metadata. Do not
        // charge or inspect a multi-megabyte output which this row never uses.
        // Output-only browsing and commandless background records retain the
        // existing bounded-output preview behavior.
        if scope == CrossBlockSearchScope::Output
            || (scope == CrossBlockSearchScope::All
                && first_meaningful_line(record.command()).is_none())
        {
            scan_budget.consume_bytes(record.output().unwrap_or("").len());
        }
        let budget_stopped = scan_budget.exhausted();
        if !record_matches_filters_with_bookmark(record, filters, bookmarks.contains(&record.id()))
        {
            if budget_stopped {
                return (
                    hits,
                    Some(CrossBlockSearchCursor {
                        record_index: index + 1,
                        mid: None,
                    }),
                );
            }
            continue;
        }
        if let Some(hit) = metadata_filter_hit(record, scope) {
            hits.push(hit);
        }
        if budget_stopped {
            return (
                hits,
                Some(CrossBlockSearchCursor {
                    record_index: index + 1,
                    mid: None,
                }),
            );
        }
    }
    (hits, None)
}

// Seeking to a resume point can itself use up a slow idle slice. Process
// one pending record (or one line for text queries) before yielding the
// same cursor again. Empty byte budgets and the result cap still stop work.
fn must_advance_resumed_record(
    index: usize,
    resume: Option<&CrossBlockSearchCursor>,
    budget: &FindScanBudget,
) -> bool {
    resume.is_some_and(|cursor| cursor.record_index == index) && budget.remaining_bytes() > 0
}

/// Immutable query inputs shared by each budget slice of a pattern search.
struct PatternSearchQuery<'a> {
    re: &'a dyn super::prepared_search::LinePattern,
    options: CrossBlockSearchOptions,
    scope: CrossBlockSearchScope,
    max_hits: usize,
    filters: &'a BlockFilters,
    bookmarks: &'a HashSet<u64>,
}

/// Pattern-search one budget slice starting at `resume` (or the first record).
/// Returns new hits for this slice plus an optional cursor when the shared
/// byte/time budget stopped the walk early.
fn pattern_search_hits_with_budget<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    query: PatternSearchQuery<'_>,
    scan_budget: &mut FindScanBudget,
    resume: Option<&CrossBlockSearchCursor>,
) -> (Vec<CrossBlockHit>, Option<CrossBlockSearchCursor>) {
    let PatternSearchQuery {
        re,
        options,
        scope,
        max_hits,
        filters,
        bookmarks,
    } = query;
    let start_index = resume.map(|cursor| cursor.record_index).unwrap_or(0);
    let mut mid = resume.and_then(|cursor| cursor.mid.clone());
    let mut hits: Vec<CrossBlockHit> = Vec::new();

    for (index, record) in records.into_iter().enumerate().skip(start_index) {
        if hits.len() >= max_hits {
            break;
        }
        let mut must_advance = must_advance_resumed_record(index, resume, scan_budget);
        if !must_advance && scan_budget.exhausted() {
            return (
                hits,
                Some(CrossBlockSearchCursor {
                    record_index: index,
                    mid,
                }),
            );
        }

        let resume_mid = mid.take();
        if resume_mid.is_none() && filters.directory.is_some() {
            scan_budget.consume_bytes(record.cwd().map_or(0, str::len));
        }
        // Metadata predicates run before this record contributes any
        // command/output *hit*, so an excluded record cannot spend the
        // bounded result budget and starve a later eligible record.
        // Excluded records still spend the scan *byte* budget, matching
        // metadata browse: a long filtered walk must disclose truncation
        // instead of examining unbounded history for free.
        // A mid-record resume always belongs to a previously eligible
        // record; skip the filter gate so occurrence counters stay aligned.
        if resume_mid.is_none()
            && !record_matches_filters_with_bookmark(
                record,
                filters,
                bookmarks.contains(&record.id()),
            )
        {
            scan_budget.consume_bytes(record.command().len());
            if scope.includes_output() {
                scan_budget.consume_bytes(record.output().unwrap_or("").len());
            }
            if scan_budget.exhausted() {
                return (
                    hits,
                    Some(CrossBlockSearchCursor {
                        record_index: index + 1,
                        mid: None,
                    }),
                );
            }
            continue;
        }

        let command = record.command();
        let cmd_preview = command_preview(command);
        let exit_code = record.exit_code();
        let duration_ms = record.duration_ms();
        // Share the full path between matches on both surfaces. Records
        // without a matching line never need to allocate a path.
        let cwd = std::cell::LazyCell::new(|| record.cwd().map(std::sync::Arc::<str>::from));
        let (skip_command, start_line, mut occurrence) = match resume_mid {
            Some(CrossBlockSearchMidRecord {
                on_output: true,
                next_line,
                occurrence,
            }) => (true, next_line, occurrence),
            Some(CrossBlockSearchMidRecord {
                on_output: false,
                next_line,
                occurrence,
            }) => (false, next_line, occurrence),
            None => (false, 0, 0usize),
        };

        // Cmd surface — usually 1 line, but multiline commands exist.
        // `occurrence` counts matches, not matching lines, because that is
        // the unit VTE's search cursor advances by.
        if !skip_command && scope.includes_command() {
            for (ln_idx, line) in super::cross_block_matches::lines_from(command, start_line) {
                if hits.len() >= max_hits {
                    return (hits, None);
                }
                if !must_advance && scan_budget.exhausted() {
                    return (
                        hits,
                        Some(CrossBlockSearchCursor {
                            record_index: index,
                            mid: Some(CrossBlockSearchMidRecord {
                                on_output: false,
                                next_line: ln_idx,
                                occurrence,
                            }),
                        }),
                    );
                }
                must_advance = false;
                scan_budget.consume_bytes(line.len());
                if let Some((line_text, matches)) =
                    super::cross_block_matches::line_hit(re, line, options.whole_word)
                {
                    hits.push(CrossBlockHit {
                        block_id: record.id(),
                        is_output: false,
                        line_no: ln_idx + 1,
                        matched_line: Some(MatchedLine::new(index, command, line, &line_text)),
                        line_text,
                        cmd_preview: cmd_preview.clone(),
                        exit_code,
                        duration_ms,
                        cwd: (*cwd).clone(),
                        occurrence,
                    });
                    occurrence = occurrence.saturating_add(matches);
                }
            }
        }

        if hits.len() >= max_hits {
            break;
        }

        if scope.includes_output() {
            let output_start = if skip_command { start_line } else { 0 };
            let mut occurrence = if skip_command { occurrence } else { 0usize };
            let output = record.output().unwrap_or("");
            for (ln_idx, line) in super::cross_block_matches::lines_from(output, output_start) {
                if hits.len() >= max_hits {
                    return (hits, None);
                }
                if !must_advance && scan_budget.exhausted() {
                    return (
                        hits,
                        Some(CrossBlockSearchCursor {
                            record_index: index,
                            mid: Some(CrossBlockSearchMidRecord {
                                on_output: true,
                                next_line: ln_idx,
                                occurrence,
                            }),
                        }),
                    );
                }
                must_advance = false;
                scan_budget.consume_bytes(line.len());
                if let Some((line_text, matches)) =
                    super::cross_block_matches::line_hit(re, line, options.whole_word)
                {
                    hits.push(CrossBlockHit {
                        block_id: record.id(),
                        is_output: true,
                        line_no: ln_idx + 1,
                        matched_line: Some(MatchedLine::new(index, output, line, &line_text)),
                        line_text,
                        cmd_preview: cmd_preview.clone(),
                        exit_code,
                        duration_ms,
                        cwd: (*cwd).clone(),
                        occurrence,
                    });
                    occurrence = occurrence.saturating_add(matches);
                }
            }
        }
    }
    (hits, None)
}

#[cfg(test)]
fn matching_record_ids<'a>(
    records: impl IntoIterator<Item = super::BackendRecordRef<'a>>,
    query: &str,
    filters: &BlockFilters,
) -> Vec<u64> {
    matching_record_ids_with_bookmarks(records, query, filters, &HashSet::new())
}

fn matching_record_ids_with_bookmarks<'a>(
    records: impl IntoIterator<Item = super::BackendRecordRef<'a>>,
    query: &str,
    filters: &BlockFilters,
    bookmarks: &HashSet<u64>,
) -> Vec<u64> {
    let q = query.to_lowercase();
    let q_bytes = q.as_bytes();
    let re = if filters.use_regex && !query.is_empty() {
        regex::RegexBuilder::new(query)
            .case_insensitive(true)
            .build()
            .ok()
    } else {
        None
    };

    records
        .into_iter()
        .filter_map(|record| {
            if !record_matches_filters_with_bookmark(
                record,
                filters,
                bookmarks.contains(&record.id()),
            ) {
                return None;
            }
            let prompt = record.prompt().unwrap_or("");
            let command = record.command();
            let output = record.output().unwrap_or("");
            let text_match = if q.is_empty() {
                true
            } else if let Some(ref re) = re {
                re.is_match(prompt) || re.is_match(command) || re.is_match(output)
            } else {
                contains_case_insensitive(prompt.as_bytes(), q_bytes)
                    || contains_case_insensitive(command.as_bytes(), q_bytes)
                    || contains_case_insensitive(output.as_bytes(), q_bytes)
            };
            text_match.then_some(record.id())
        })
        .collect()
}

fn unresolved_record_target_result<'a>(
    records: impl IntoIterator<Item = super::BackendRecordRef<'a>>,
    block_id: u64,
) -> RecordNavigationResult {
    let Some(record) = records.into_iter().find(|record| record.id() == block_id) else {
        return RecordNavigationResult::NoMatchingRecord;
    };
    // Only a metadata record falls back to its snapshot: a Block record whose
    // widget target vanished mid-operation was concurrently removed, not
    // retained without a surface.
    if record.is_metadata_only() && record.output().is_some() {
        RecordNavigationResult::SnapshotView {
            record_id: block_id,
        }
    } else {
        RecordNavigationResult::LocationUnavailable
    }
}

fn add_snapshot_jump_fallbacks<'a>(
    records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    candidates: &HashSet<(u64, bool)>,
    jumpable: &mut HashSet<(u64, bool)>,
) {
    for record in records {
        if !record.is_metadata_only() || record.output().is_none() {
            continue;
        }
        for is_output in [false, true] {
            let candidate = (record.id(), is_output);
            if candidates.contains(&candidate) {
                jumpable.insert(candidate);
            }
        }
    }
}

#[allow(dead_code)]
impl TermView {
    fn live_find_stamp(&self) -> LiveFindStamp {
        let (columns, rows) = self.grid_size();
        LiveFindStamp {
            contents_generation: self.contents_generation.get(),
            rows,
            columns,
            origin: self.active.borrow().live_cursor_origin().get(),
        }
    }

    fn live_find_is_current(&self) -> bool {
        let state = self.find_state.borrow();
        #[cfg(anvil_shared_terminal)]
        if state
            .shared
            .as_ref()
            .is_some_and(|find| !find.terminal.find_is_current(&find.frame))
        {
            return false;
        }
        state
            .live_stamp
            .is_none_or(|stamp| stamp == self.live_find_stamp())
    }

    /// Cheap version probe for an open picker. No command/output text is
    /// cloned; callers can poll this and rebuild only when finalized record
    /// identity or bookmark membership actually changes.
    pub fn cross_block_search_version(&self) -> CrossBlockSearchVersion {
        let records = self.render_backend.records();
        cross_block_search_version(
            records.iter().map(|record| record.id()),
            self.bookmarks.revision(),
        )
    }

    /// Search records for a query string, returning stable record ids.
    pub fn search_blocks(&self, query: &str) -> Vec<u64> {
        self.search_blocks_with_filters(query, &BlockFilters::default())
    }

    /// Search completed records with optional filters, returning stable ids.
    pub fn search_blocks_with_filters(&self, query: &str, filters: &BlockFilters) -> Vec<u64> {
        let bookmarks = self.bookmarks.snapshot();
        let records = self.render_backend.records();
        matching_record_ids_with_bookmarks(records.iter(), query, filters, &bookmarks)
    }

    /// Specific zero-result status for the Bookmarked browser. Keeping this
    /// beside filtering guarantees the explanation uses the same backend
    /// identity normalization and AND semantics as the actual result scan.
    pub(crate) fn bookmarked_empty_search_status(
        &self,
        query: &str,
        scope: CrossBlockSearchScope,
        filters: &BlockFilters,
    ) -> Option<&'static str> {
        if !filters.bookmarked_only {
            return None;
        }
        let bookmarks = self.bookmarks.snapshot();
        let records = self.render_backend.records();
        bookmarked_empty_reason(records.iter(), &bookmarks, scope, filters, query)
            .map(BookmarkedEmptyReason::status)
    }

    /// What a Find in this pane searches now.
    pub(crate) fn find_scope(&self) -> FindScope {
        find_scope(self.bstate.get())
    }

    /// Highlight occurrences of `query` across the finished blocks and focus
    /// the first hit. Match metadata is compressed to one count per VTE surface,
    /// and scanning stops as soon as [`FIND_MATCH_LIMIT`] is reached.
    pub(crate) fn find_in_blocks(
        &self,
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
    ) -> FindSearchResult {
        self.clear_unified_navigation_cursor();
        self.find_in_blocks_at(query, use_regex, case_sensitive, None)
    }

    /// A reveal may synchronously re-feed VTE when its hidden output maps.
    /// Recount once, then restore the requested logical occurrence rather than
    /// treating a reset native cursor as if it still named the old match.
    fn find_in_blocks_at(
        &self,
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
        resume: Option<(FindResume, RebuildReason)>,
    ) -> FindSearchResult {
        let retry = matches!(resume, Some((_, RebuildReason::Deadline)));
        let resume = resume.map(|(anchor, _)| anchor);
        // Keep the old selection intact until a deadline retry proves it
        // reached the same completed occurrence.
        if !retry {
            self.clear_find();
        }
        let scope = self.find_scope();
        if query.is_empty()
            || (scope == FindScope::LiveScreen && !self.uses_shared_active_terminal())
        {
            return FindSearchResult::NoMatches;
        }
        let pattern = if use_regex {
            query.to_string()
        } else {
            regex::escape(query)
        };
        match regex_consumption(&pattern) {
            Ok(RegexConsumption::Consuming) => {}
            Ok(RegexConsumption::Never) => return FindSearchResult::NoMatches,
            Ok(RegexConsumption::ZeroWidth) | Err(_) => {
                return FindSearchResult::InvalidRegex;
            }
        }
        let re = match regex::RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .build()
        {
            Ok(re) => re,
            Err(_) => return FindSearchResult::InvalidRegex,
        };

        // Retain the historical PCRE2 syntax contract for completed text.
        if !valid_search_pattern(&pattern, case_sensitive) {
            return FindSearchResult::InvalidRegex;
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let flags = if case_sensitive {
            VTE_SEARCH_FLAGS & !pcre2_sys::PCRE2_CASELESS
        } else {
            VTE_SEARCH_FLAGS
        };
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let vte_re = match vte4::Regex::for_search(&pattern, flags) {
            Ok(r) => r,
            Err(_) => return FindSearchResult::InvalidRegex,
        };

        let live_stamp_at_start = self.live_find_stamp();
        let mut surfaces = Vec::new();
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let mut highlighted_terminals = Vec::new();
        #[cfg(anvil_shared_terminal)]
        let mut pending_highlights = Vec::new();
        let mut total = 0usize;
        let mut match_limited = false;
        let mut scan_limited = false;
        #[allow(unused_mut)]
        let mut live_anchor = None;
        let mut scan_budget = FindScanBudget::new();
        let completed_time_exhausted = |budget: &FindScanBudget| {
            #[cfg(all(test, anvil_vte_oracle))]
            if let Some(elapsed) = self.test_completed_find_elapsed {
                return elapsed >= budget.time_limit;
            }
            budget.time_exhausted()
        };
        let mut deadline_stopped = false;
        let completed_batch = if scope == FindScope::LiveScreen {
            super::BackendSearchBatch {
                surfaces: Vec::new(),
                incomplete: false,
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                native_fallback: None,
            }
        } else {
            let mut deadline_exhausted = || {
                deadline_stopped = completed_time_exhausted(&scan_budget);
                deadline_stopped
            };
            self.render_backend
                .completed_search_surfaces(scan_budget.remaining_bytes(), &mut deadline_exhausted)
        };
        let completed_owns_live_surface = completed_batch
            .surfaces
            .iter()
            .any(|surface| surface.is_live);
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let completed_owns_live_surface = completed_owns_live_surface
            || completed_batch
                .native_fallback
                .as_ref()
                .is_some_and(|fallback| fallback.is_live);
        let mut live_observed = completed_owns_live_surface;
        let completed_incomplete = completed_batch.incomplete;
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let native_fallback = completed_batch.native_fallback;
        let mut completed = completed_batch.surfaces.into_iter();
        while let Some(backend_surface) = completed.next() {
            scan_budget.consume_bytes(backend_surface.scanned_bytes);
            let remaining = FIND_MATCH_LIMIT.saturating_sub(total);
            let mut spans = Vec::new();
            let selected = if backend_surface.presentation.is_native() {
                plan_matching_windows(&re, &backend_surface.windows, remaining)
            } else {
                let [window] = backend_surface.windows.as_slice() else {
                    scan_limited = true;
                    break;
                };
                plan_document_matches(&re, window, remaining, &mut spans)
            };
            if let Some(plan) = selected {
                if !retry
                    && backend_surface.reset_cursor
                    && backend_surface.presentation.is_native()
                {
                    backend_surface.presentation.clear_selection();
                }
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                if let Some(terminal) = backend_surface.presentation.native() {
                    if !retry {
                        terminal.search_set_regex(Some(&vte_re), 0);
                        terminal.search_set_wrap_around(false);
                    }
                    if !highlighted_terminals.contains(terminal) {
                        highlighted_terminals.push(terminal.clone());
                    }
                }
                #[cfg(anvil_shared_terminal)]
                if let Some(document) = backend_surface.presentation.document() {
                    let window = backend_surface
                        .windows
                        .into_iter()
                        .next()
                        .expect("one window per matched document");
                    pending_highlights.push((
                        surfaces.len(),
                        document.clone(),
                        backend_surface.reset_cursor,
                        window.text,
                        spans,
                    ));
                }
                surfaces.push(FindSurface {
                    block_id: backend_surface.block_id,
                    block_index: backend_surface.block_index,
                    is_output: backend_surface.is_output,
                    is_live: backend_surface.is_live,
                    count: plan.count,
                    vte_cursor: None,
                    pending_replay: None,
                    complete: !plan.incomplete,
                    initial_wrap: plan.initial_wrap,
                    wrap_before: plan.wrap_before,
                    render_stamp: backend_surface.render_stamp,
                });
                total += plan.count;
                if plan.reached_limit {
                    surfaces
                        .last_mut()
                        .expect("a matching backend surface was just appended")
                        .complete = false;
                    match_limited = true;
                    break;
                }
                if plan.incomplete {
                    scan_limited = true;
                    break;
                }
            }
            // A deadline between surfaces cannot truncate one already counted.
            if completed.len() > 0 && completed_time_exhausted(&scan_budget) {
                deadline_stopped = true;
                scan_limited = true;
                break;
            }
        }
        if !match_limited && !scan_limited && completed_incomplete {
            scan_limited = true;
        }
        let deadline_stopped = deadline_stopped
            && scan_limited
            && !match_limited
            && scan_budget.remaining_bytes() > 0
            && !completed_owns_live_surface;
        if let Some(anchor) = resume.filter(|_| retry) {
            // A second interruption can occur earlier than the first one.
            // Never replace a proved position with a shorter partial pass or
            // an unrelated hit that happens to have the same global ordinal.
            if deadline_stopped
                && !retry_extends_prefix(self.find_state.borrow().total, &surfaces, total, anchor)
            {
                return FindSearchResult::ScanLimit;
            }
            self.clear_find();
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            for terminal in &highlighted_terminals {
                terminal.unselect_all();
                terminal.search_set_regex(Some(&vte_re), 0);
                terminal.search_set_wrap_around(false);
            }
        }

        // If trusted rows are unavailable (or a bounded snapshot stopped
        // before finding anything), let the persistent VTE prove one visible
        // forward hit. Represent it as a capped 1+ result with no wrap.
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if surfaces.is_empty() && scan_limited {
            if let Some(fallback) = native_fallback {
                if focus_one_native_forward_match(&fallback.terminal, &vte_re) {
                    if !highlighted_terminals
                        .iter()
                        .any(|terminal| terminal == &fallback.terminal)
                    {
                        highlighted_terminals.push(fallback.terminal.clone());
                    }
                    surfaces.push(FindSurface {
                        block_id: fallback.block_id,
                        block_index: fallback.block_index,
                        is_output: fallback.is_output,
                        is_live: fallback.is_live,
                        count: 1,
                        vte_cursor: Some(0),
                        pending_replay: None,
                        complete: false,
                        initial_wrap: false,
                        wrap_before: None,
                        render_stamp: super::blocks::NEUTRAL_RENDER_STAMP,
                    });
                    total = 1;
                }
            }
        }

        // The still-running command's output is searchable too (document
        // order: it sits below every finished block). VTE's own highlighter
        // paints and steps these hits, so they are counted from the text of
        // that same live VTE buffer: a cursor-addressed inline TUI (codex's
        // history insertion through a scroll region, a spinner repainted in
        // place) leaves a raw byte capture that no replay of ours reads the
        // way VTE does, and a count taken from it did not match the steps.
        // The raw capture is only the fallback when the VTE cannot be read.
        let running = matches!(
            self.bstate.get(),
            BlockState::CollectingOutput | BlockState::PostCommand
        );
        #[cfg(anvil_shared_terminal)]
        let shared_find = if !match_limited
            && !scan_limited
            && (running || self.is_unified() || scope == FindScope::LiveScreen)
        {
            let terminal = self.active.borrow().shared_terminal().cloned();
            terminal.and_then(|terminal| {
                live_observed = true;
                let limit = FIND_MATCH_LIMIT.saturating_sub(total);
                let Some((find, incomplete)) =
                    SharedFind::scan(terminal, scope, &re, &mut scan_budget, limit)
                else {
                    scan_limited = true;
                    return None;
                };
                let count = find.hits.len();
                match_limited = count >= limit;
                scan_limited = !match_limited && incomplete;
                if count > 0 {
                    surfaces.push(SharedFind::surface(count, !(match_limited || scan_limited)));
                    total += count;
                    find.terminal.highlight_find(&find.frame, find.hits.clone());
                }
                Some(find)
            })
        } else {
            None
        };
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(terminal) = self
            .legacy_terminal()
            .filter(|_| !match_limited && !scan_limited && !completed_owns_live_surface && running)
        {
            live_observed = true;
            let live_rows = terminal.vadjustment().map(|adjustment| {
                live_search_rows(
                    adjustment.lower(),
                    adjustment.upper(),
                    adjustment.page_size(),
                    self.active.borrow().live_cursor_origin().get(),
                )
            });
            live_anchor = live_rows.map(|(view_row, from_row)| LiveAnchor {
                view_row,
                from_row,
                skip: live_rows_skipped(terminal, &re, view_row, from_row),
            });
            let (live_source, live_raw_incomplete, live_is_plain) = match live_rows
                .and_then(|(_, from_row)| live_vte_search_text(terminal, from_row))
            {
                Some(text) => (text, false, true),
                None => {
                    let (raw, incomplete) = self
                        .active
                        .borrow()
                        .output_text_prefix(scan_budget.remaining_bytes());
                    (raw, incomplete, false)
                }
            };
            let live_prefix = scan_budget.take_prefix(&live_source);
            let stripped;
            let live_text = if live_is_plain {
                live_prefix.text
            } else {
                stripped = super::strip_ansi(live_prefix.text);
                stripped.as_str()
            };
            let live = bounded_match_count(&re, live_text, FIND_MATCH_LIMIT.saturating_sub(total));
            if live.count > 0 {
                terminal.search_set_regex(Some(&vte_re), 0);
                terminal.search_set_wrap_around(false);
                if !highlighted_terminals
                    .iter()
                    .any(|highlighted| highlighted == terminal)
                {
                    highlighted_terminals.push(terminal.clone());
                }
                surfaces.push(FindSurface {
                    block_id: 0,
                    block_index: 0,
                    is_output: true,
                    is_live: true,
                    count: live.count,
                    vte_cursor: None,
                    pending_replay: None,
                    complete: true,
                    initial_wrap: false,
                    wrap_before: Some(0),
                    render_stamp: super::blocks::NEUTRAL_RENDER_STAMP,
                });
                total += live.count;
            }
            match_limited = live.reached_limit;
            // This is the final source. take_prefix already applies the deadline.
            // Time spent painting after a complete count cannot hide more hits
            // and must not disable Previous from the first result.
            scan_limited = !match_limited && (live_raw_incomplete || live_prefix.incomplete);
            if live.count > 0 && (match_limited || scan_limited) {
                surfaces
                    .last_mut()
                    .expect("a matching live surface was just appended")
                    .complete = false;
            }
        }

        // Finish scanning before mutating GTK. A slow tag or selection
        // callback must not spend the live terminal's search budget or run
        // while find_state is mutably borrowed.
        #[cfg(anvil_shared_terminal)]
        let mut document_matches = vec![None; surfaces.len()];
        #[cfg(anvil_shared_terminal)]
        let highlighted_commands = pending_highlights
            .into_iter()
            .map(|(index, document, reset_cursor, text, spans)| {
                if reset_cursor {
                    let buffer = document.buffer();
                    buffer.place_cursor(&buffer.start_iter());
                }
                document_matches[index] =
                    super::document_highlights::paint_indexed(&document, spans, Some(&text));
                document
            })
            .collect();
        let capped = match_limited || scan_limited;
        let live_stamp = live_observed.then_some(live_stamp_at_start);
        {
            let mut st = self.find_state.borrow_mut();
            st.surfaces = surfaces;
            st.query = Some(FindQuery {
                text: query.to_string(),
                use_regex,
                case_sensitive,
            });
            st.scope = Some(scope);
            st.cursor = FindCursor::default();
            st.total = total;
            st.capped = capped;
            st.scan_limited = scan_limited;
            st.deadline_stopped = deadline_stopped;
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            {
                st.highlighted_terminals = highlighted_terminals;
            }
            #[cfg(anvil_shared_terminal)]
            {
                st.highlighted_commands = highlighted_commands;
                st.document_matches = document_matches;
                st.command_pattern = Some(re.clone());
                st.shared = shared_find;
            }
            st.live_anchor = live_anchor;
            st.live_stamp = live_stamp;
        }
        // A valid zero-hit query still observes the surface. Keep its light
        // query/stamp so new output or completion can invalidate it; no fake
        // surface or match is needed to make Next rebuild the open query.
        if total == 0 {
            return if scan_limited {
                FindSearchResult::ScanLimit
            } else {
                FindSearchResult::NoMatches
            };
        }
        if let Some(resume) = resume {
            let cursor = resumed_find_cursor(&self.find_state.borrow().surfaces, resume);
            let Some(cursor) = cursor else {
                self.clear_find();
                return FindSearchResult::NoMatches;
            };
            self.find_state.borrow_mut().cursor = cursor;
        }
        let cursor = self.find_state.borrow().cursor;
        match self.focus_surface_occurrence(
            cursor.surface,
            cursor.occurrence,
            FindDirection::Next,
            resume.is_some(),
        ) {
            FindFocusResult::Selected => {}
            FindFocusResult::Revealed if resume.is_none() => {
                return self.rebuild_find_at(cursor, RebuildReason::SurfaceChanged);
            }
            FindFocusResult::Invalidated | FindFocusResult::Revealed => {
                self.clear_find();
                return FindSearchResult::NoMatches;
            }
        }
        self.scroll_to_current_match();
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        self.arm_find_replay_repair();
        FindSearchResult::Matches(FindProgress {
            current: cursor.global + 1,
            total,
            capped,
            scan_limited,
        })
    }

    /// Repaint the mounted grid after a workspace reveal changes its size.
    /// Unlike normal navigation this sends no scroll target to the PTY view.
    #[cfg(anvil_shared_terminal)]
    pub(crate) fn repaint_remounted_find(&self) -> Option<FindProgress> {
        let scope = self.find_scope();
        let (terminal, pattern, occurrence) = {
            let state = self.find_state.borrow();
            let find = state.shared.as_ref()?;
            if !self.is_unified()
                || state.invalidated
                || state.scope != Some(scope)
                || find.terminal.find_is_current(&find.frame)
            {
                return None;
            }
            (
                find.terminal.clone(),
                state.command_pattern.clone()?,
                state.cursor.occurrence,
            )
        };
        let stamp = self.live_find_stamp();
        let (find, incomplete) = SharedFind::scan(
            terminal,
            scope,
            &pattern,
            &mut FindScanBudget::new(),
            FIND_MATCH_LIMIT,
        )?;
        let total = find.hits.len();
        let current = total.checked_sub(1).map(|last| occurrence.min(last));
        if !find
            .terminal
            .repaint_find(&find.frame, find.hits.clone(), current)
        {
            return None;
        }
        let capped = total >= FIND_MATCH_LIMIT || incomplete;
        let mut state = self.find_state.borrow_mut();
        state.shared = Some(find);
        state.surfaces.clear();
        state.document_matches.clear();
        if total != 0 {
            state.surfaces.push(SharedFind::surface(total, !capped));
        }
        let occurrence = current.unwrap_or_default();
        state.cursor = FindCursor {
            surface: 0,
            occurrence,
            global: occurrence,
        };
        state.total = total;
        state.capped = capped;
        state.scan_limited = incomplete && total < FIND_MATCH_LIMIT;
        state.live_stamp = Some(stamp);
        Some(FindProgress {
            current: current.map_or(0, |index| index + 1),
            total,
            capped,
            scan_limited: state.scan_limited,
        })
    }

    fn rebuild_find_at(&self, cursor: FindCursor, reason: RebuildReason) -> FindSearchResult {
        let target = {
            let state = self.find_state.borrow();
            state.query.clone().zip(
                state
                    .surfaces
                    .get(cursor.surface)
                    .map(|surface| FindResume {
                        block_id: surface.block_id,
                        is_output: surface.is_output,
                        occurrence: cursor.occurrence,
                    }),
            )
        };
        let Some((query, resume)) = target else {
            self.clear_find();
            return FindSearchResult::NoMatches;
        };
        self.find_in_blocks_at(
            &query.text,
            query.use_regex,
            query.case_sensitive,
            Some((resume, reason)),
        )
    }

    /// VTE 0.76 and current upstream drain the app-fed incoming queue before
    /// emitting contents-changed (vte.cc, process_incoming). Finished outputs
    /// have no PTY. This one-shot boundary repairs a selection confirmed before
    /// our own reveal's queued replay; it is not a public VTE completion API.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    fn arm_find_replay_repair(&self) {
        let (surface, query) = {
            let state = self.find_state.borrow();
            let Some(surface) = state.surfaces.get(state.cursor.surface) else {
                return;
            };
            let Some(query) = state.query.clone() else {
                return;
            };
            if surface.is_live || !surface.is_output {
                return;
            }
            (surface.clone(), query)
        };
        let (terminal, revision) = {
            let blocks = self.finished_blocks.borrow();
            let Some(block) = blocks.iter().find(|block| block.id == surface.block_id) else {
                return;
            };
            let Some(revision) = block.pending_render_revision() else {
                return;
            };
            let Some(terminal) = block.output_vte.as_ref() else {
                return;
            };
            (terminal.clone(), revision)
        };
        let Some(window) = terminal
            .root()
            .and_then(|root| root.downcast::<gtk::Window>().ok())
        else {
            return;
        };
        let Some(focus) = gtk::prelude::GtkWindowExt::focus(&window) else {
            return;
        };
        // GtkSearchEntry focuses its internal GtkText, which implements Editable.
        // Without a retained query owner, asynchronous selection is fail-closed.
        let Ok(editable) = focus.clone().dynamic_cast::<gtk::Editable>() else {
            return;
        };
        let entry_text = editable.text();
        let parsed_regex = entry_text
            .strip_prefix('/')
            .and_then(|text| text.strip_suffix('/'))
            .filter(|text| !text.is_empty());
        let matches_query = match parsed_regex {
            Some(pattern) => query.use_regex && pattern == query.text,
            None => !query.use_regex && entry_text.as_str() == query.text,
        };
        if !matches_query {
            return;
        }
        let repair = Rc::new(FindReplayRepair {
            active: Cell::new(true),
            terminal: terminal.downgrade(),
            contents_handler: RefCell::new(None),
            window: window.downgrade(),
            focus_handler: RefCell::new(None),
            editable: editable.downgrade(),
            edit_handler: RefCell::new(None),
        });
        let weak = Rc::downgrade(&repair);
        *repair.focus_handler.borrow_mut() = Some(window.connect_focus_widget_notify(move |_| {
            if let Some(repair) = weak.upgrade() {
                repair.retire();
            }
        }));
        let weak = Rc::downgrade(&repair);
        *repair.edit_handler.borrow_mut() = Some(editable.connect_changed(move |_| {
            // Retire immediately, before the find bar's query debounce fires.
            if let Some(repair) = weak.upgrade() {
                repair.retire();
            }
        }));
        let weak = Rc::downgrade(&repair);
        let state = Rc::downgrade(&self.find_state);
        let blocks = Rc::downgrade(&self.finished_blocks);
        let active_vte = self.legacy_terminal().map(vte4::Terminal::downgrade);
        *repair.contents_handler.borrow_mut() =
            Some(terminal.connect_contents_changed(move |terminal| {
                let Some(repair) = weak.upgrade() else {
                    return;
                };
                if !repair.active.get() {
                    return;
                }
                // Disconnect contents before native search can queue another signal,
                // but keep focus/edit retirement live during synchronous callbacks.
                if let Some(handler) = repair.contents_handler.borrow_mut().take() {
                    terminal.disconnect(handler);
                }
                let _retire = RetireFindReplay(repair.clone());
                let (Some(state), Some(blocks)) = (state.upgrade(), blocks.upgrade()) else {
                    return;
                };
                let (cursor, expected) = {
                    let Ok(state) = state.try_borrow() else {
                        return;
                    };
                    if state.query.as_ref() != Some(&query)
                        || !state
                            .replay_repair
                            .as_ref()
                            .is_some_and(|current| Rc::ptr_eq(current, &repair))
                    {
                        return;
                    }
                    let cursor = state.cursor;
                    let Some(expected) = state.surfaces.get(cursor.surface) else {
                        return;
                    };
                    if expected.block_id != surface.block_id
                        || !expected.is_output
                        || expected.is_live
                        || expected.render_stamp != surface.render_stamp
                        || expected.vte_cursor != Some(cursor.occurrence)
                    {
                        return;
                    }
                    (cursor, expected.clone())
                };
                {
                    let Ok(blocks) = blocks.try_borrow() else {
                        return;
                    };
                    let Some(block) = blocks.iter().find(|block| block.id == surface.block_id)
                    else {
                        return;
                    };
                    if block.render_revision() != revision
                        || block.render_stamp() != surface.render_stamp
                        || block.output_vte.as_ref() != Some(terminal)
                        || block.is_output_collapsed()
                        || !terminal.is_mapped()
                    {
                        return;
                    }
                }
                // A reentrant older emission can arrive before this feed. If the
                // confirmed selection survived, do not interpret it as replay loss.
                if terminal
                    .text_selected(vte4::Format::Text)
                    .is_some_and(|text| !text.is_empty())
                {
                    return;
                }
                let still_current = || {
                    if !repair.active.get() {
                        return false;
                    }
                    let Ok(state) = state.try_borrow() else {
                        return false;
                    };
                    if state.query.as_ref() != Some(&query)
                        || state.cursor != cursor
                        || state.surfaces.get(cursor.surface) != Some(&expected)
                        || !state
                            .replay_repair
                            .as_ref()
                            .is_some_and(|current| Rc::ptr_eq(current, &repair))
                    {
                        return false;
                    }
                    let Ok(blocks) = blocks.try_borrow() else {
                        return false;
                    };
                    blocks.iter().any(|block| {
                        block.id == surface.block_id
                            && block.render_revision() == revision
                            && block.render_stamp() == surface.render_stamp
                            && block.output_vte.as_ref() == Some(terminal)
                            && !block.is_output_collapsed()
                            && terminal.is_mapped()
                    })
                };
                if !still_current() {
                    return;
                }
                if let Some(adj) = terminal.vadjustment() {
                    adj.set_value(adj.lower());
                }
                if !still_current() {
                    return;
                }
                terminal.unselect_all();
                if !still_current() {
                    return;
                }
                terminal.search_set_wrap_around(false);
                let found = step_incremental_occurrence_exact(cursor.occurrence, || {
                    still_current() && terminal.search_find_next()
                });
                terminal.search_set_wrap_around(false);
                if !still_current() {
                    return;
                }
                if !found {
                    // Never leave a partial earlier occurrence painted while the
                    // counter still names the requested hit. The normal next
                    // user action can rebuild the retired pass.
                    let active_vte = active_vte.as_ref().and_then(gtk::glib::WeakRef::upgrade);
                    clear_find_state(&state, active_vte.as_ref());
                    terminal.unselect_all();
                    state.borrow_mut().invalidated = true;
                    return;
                }
                let Ok(mut state) = state.try_borrow_mut() else {
                    return;
                };
                if state.cursor == cursor && state.surfaces.get(cursor.surface) == Some(&expected) {
                    state.surfaces[cursor.surface].vte_cursor = found.then_some(cursor.occurrence);
                    state.surfaces[cursor.surface].pending_replay = None;
                }
                #[cfg(test)]
                super::alt_screen::trace_find_render(
                    &format!(
                        "find-replay-repair found={found} occurrence={}",
                        cursor.occurrence
                    ),
                    terminal,
                );
            }));
        self.find_state.borrow_mut().replay_repair = Some(repair);
    }

    fn rebuild_find_navigation(&self, cursor: FindCursor) -> FindNavigationResult {
        match self.rebuild_find_at(cursor, RebuildReason::SurfaceChanged) {
            FindSearchResult::Matches(progress) => FindNavigationResult::Progress(progress),
            _ => {
                self.clear_find();
                FindNavigationResult::Invalidated
            }
        }
    }

    /// Step to the next match. Exact result sets wrap; capped sets stop at the
    /// known edge rather than entering uncounted VTE matches.
    pub(crate) fn find_next(&self) -> FindNavigationResult {
        self.step_find(FindDirection::Next)
    }

    /// Step to the previous match. Exact result sets wrap; capped sets stop at
    /// the known edge rather than entering the unknown real tail.
    pub(crate) fn find_prev(&self) -> FindNavigationResult {
        self.step_find(FindDirection::Previous)
    }

    /// A live append may retire the shared frame without changing a completed
    /// result's identity. Only that immutable result can anchor one rebuild;
    /// live ordinals, replaced cards, scope changes and invalidations stay closed.
    fn completed_find_cursor_is_current(&self) -> bool {
        let same_scope = self.find_state.borrow().scope == Some(self.find_scope());
        if !same_scope {
            return false;
        }
        let surface = {
            let state = self.find_state.borrow();
            if state.invalidated {
                return false;
            }
            state.surfaces.get(state.cursor.surface).cloned()
        };
        let Some(surface) = surface.filter(|surface| !surface.is_live) else {
            return false;
        };
        self.render_backend
            .record_search_target(surface.block_id, surface.is_output)
            .is_some_and(|target| target.render_stamp == surface.render_stamp)
    }

    /// Reuse the compiled query and its established order when append-only
    /// output retired a Unified snapshot but both retained anchors survived.
    #[cfg(anvil_shared_terminal)]
    fn refresh_retained_unified_find(&self) -> Option<()> {
        if !self.is_unified() || self.find_scope() != FindScope::Blocks {
            return None;
        }
        let (terminal, expression, first, current) = {
            let state = self.find_state.borrow();
            let [surface] = state.surfaces.as_slice() else {
                return None;
            };
            if state.invalidated
                || state.capped
                || state.scope != Some(FindScope::Blocks)
                || !surface.is_live
                || surface.block_id != 0
            {
                return None;
            }
            let find = state.shared.as_ref()?;
            let first = find.hits.first()?;
            let current = find.hits.get(state.cursor.occurrence)?;
            if !first.same_retained_occurrence(first) || !current.same_retained_occurrence(current)
            {
                return None;
            }
            (
                find.terminal.clone(),
                state.command_pattern.clone()?,
                first.clone(),
                current.clone(),
            )
        };
        let stamp = self.live_find_stamp();
        let (mut find, incomplete) = SharedFind::scan(
            terminal,
            FindScope::Blocks,
            &expression,
            &mut FindScanBudget::new(),
            FIND_MATCH_LIMIT,
        )?;
        let total = find.hits.len();
        if incomplete || total >= FIND_MATCH_LIMIT {
            return None;
        }
        let hits = Rc::make_mut(&mut find.hits);
        let origin = hits
            .iter()
            .position(|hit| first.same_retained_occurrence(hit))?;
        hits.rotate_left(origin);
        let occurrence = hits
            .iter()
            .position(|hit| current.same_retained_occurrence(hit))?;
        let mut state = self.find_state.borrow_mut();
        state.surfaces[0].count = total;
        state.total = total;
        state.shared = Some(find);
        state.live_stamp = Some(stamp);
        state.cursor = FindCursor {
            surface: 0,
            occurrence,
            global: occurrence,
        };
        Some(())
    }

    fn step_find(&self, direction: FindDirection) -> FindNavigationResult {
        self.step_find_with_refresh(direction, true)
    }

    fn step_find_with_refresh(
        &self,
        direction: FindDirection,
        allow_refresh: bool,
    ) -> FindNavigationResult {
        self.clear_unified_navigation_cursor();
        // Invalidate before the one-hit/at-boundary shortcut: native output
        // can erase its selection or add hits without moving our old cursor.
        if !self.live_find_is_current() {
            #[cfg(anvil_shared_terminal)]
            if allow_refresh && self.refresh_retained_unified_find().is_some() {
                return self.step_find_with_refresh(direction, false);
            }
            if allow_refresh && self.completed_find_cursor_is_current() {
                let cursor = self.find_state.borrow().cursor;
                if matches!(
                    self.rebuild_find_at(cursor, RebuildReason::SurfaceChanged),
                    FindSearchResult::Matches(_)
                ) {
                    // Reconcile the same block/occurrence before applying this
                    // key once. Do not recursively retry a continually changing
                    // live frame or substitute its first result.
                    return self.step_find_with_refresh(direction, false);
                }
            }
            self.clear_find();
            return FindNavigationResult::Invalidated;
        }
        if std::mem::take(&mut self.find_state.borrow_mut().invalidated) {
            return FindNavigationResult::Invalidated;
        }
        // Hits found before an alternate-screen app took the pane are on
        // cards it hid; stepping to them would scroll to nothing.
        let scope = self.find_scope();
        if self
            .find_state
            .borrow()
            .scope
            .is_some_and(|before| before != scope)
            || (scope == FindScope::LiveScreen && !self.uses_shared_active_terminal())
        {
            self.clear_find();
            return FindNavigationResult::Invalidated;
        }
        if allow_refresh && retry_deadline_at_edge(&self.find_state.borrow(), direction) {
            if self.completed_find_cursor_is_current() {
                let cursor = self.find_state.borrow().cursor;
                match self.rebuild_find_at(cursor, RebuildReason::Deadline) {
                    FindSearchResult::Matches(_) => {
                        // Apply this key exactly once, even if the new pass
                        // hit another deadline at its own boundary.
                        return self.step_find_with_refresh(direction, false);
                    }
                    FindSearchResult::ScanLimit => {
                        if let Some(progress) = find_progress(&self.find_state.borrow()) {
                            return FindNavigationResult::Progress(progress);
                        }
                    }
                    _ => {}
                }
            }
            // No confirmed anchor. Let the bar reapply its current entry.
            self.clear_find();
            return FindNavigationResult::Invalidated;
        }
        let (current, next, current_progress) = {
            let state = self.find_state.borrow();
            let Some(current_progress) = find_progress(&state) else {
                return FindNavigationResult::Inactive;
            };
            let step = step_compressed_cursor(
                &state.surfaces,
                state.cursor,
                state.total,
                state.capped,
                direction,
            );
            let current = state.cursor;
            drop(state);
            let Some((next, _surface_changed)) = step else {
                self.clear_find();
                return FindNavigationResult::Invalidated;
            };
            (current, next, current_progress)
        };
        if next == current {
            match self.focus_surface_occurrence(next.surface, next.occurrence, direction, false) {
                FindFocusResult::Selected => {}
                FindFocusResult::Revealed => return self.rebuild_find_navigation(next),
                FindFocusResult::Invalidated => {
                    self.clear_find();
                    return FindNavigationResult::Invalidated;
                }
            }
            if self
                .find_state
                .borrow()
                .surfaces
                .get(next.surface)
                .is_some_and(|surface| surface.is_output && !surface.is_live)
            {
                self.scroll_to_current_match();
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                self.arm_find_replay_repair();
            }
            return FindNavigationResult::Progress(current_progress);
        }

        match self.focus_surface_occurrence(next.surface, next.occurrence, direction, false) {
            FindFocusResult::Selected => {}
            FindFocusResult::Revealed => return self.rebuild_find_navigation(next),
            FindFocusResult::Invalidated => {
                self.clear_find();
                return FindNavigationResult::Invalidated;
            }
        }
        {
            let mut state = self.find_state.borrow_mut();
            if state.cursor != current {
                drop(state);
                self.clear_find();
                return FindNavigationResult::Invalidated;
            }
            state.cursor = next;
        }
        self.scroll_to_current_match();
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        self.arm_find_replay_repair();
        let progress = {
            let state = self.find_state.borrow();
            find_progress(&state)
        };
        let Some(progress) = progress else {
            self.clear_find();
            return FindNavigationResult::Invalidated;
        };
        FindNavigationResult::Progress(progress)
    }

    /// Ask VTE to select one exact compressed occurrence. The native and logical
    /// cursors advance together only after VTE confirms success. Native wrapping
    /// is enabled for one call only when the entire target surface was scanned;
    /// it is always left disabled, especially for capped prefixes.
    fn focus_surface_occurrence(
        &self,
        surface_index: usize,
        occurrence: usize,
        direction: FindDirection,
        restart: bool,
    ) -> FindFocusResult {
        #[cfg(not(any(anvil_vte_oracle, anvil_legacy_renderer)))]
        let _ = (direction, restart);
        if !self.live_find_is_current() {
            return FindFocusResult::Invalidated;
        }
        let (surface, query_at_start, cursor_at_start) = {
            let state = self.find_state.borrow();
            let Some(surface) = state.surfaces.get(surface_index) else {
                return FindFocusResult::Invalidated;
            };
            (surface.clone(), state.query.clone(), state.cursor)
        };
        #[cfg(anvil_shared_terminal)]
        {
            let shared = self.find_state.borrow().shared.clone();
            if let Some(find) = shared {
                if surface.is_live && surface.block_id == 0 {
                    if !find.terminal.show_find(&find.frame, find.hits, occurrence) {
                        return FindFocusResult::Invalidated;
                    }
                    let state = self.find_state.borrow();
                    return if state.query == query_at_start
                        && state.cursor == cursor_at_start
                        && state.surfaces.get(surface_index) == Some(&surface)
                    {
                        FindFocusResult::Selected
                    } else {
                        FindFocusResult::Invalidated
                    };
                }
                find.terminal.highlight_find(&find.frame, find.hits);
            }
        }
        let target = if surface.is_live && surface.block_id == 0 {
            None
        } else {
            let Some(target) = self
                .render_backend
                .record_search_target(surface.block_id, surface.is_output)
            else {
                return FindFocusResult::Invalidated;
            };
            if target.render_stamp != surface.render_stamp {
                return FindFocusResult::Invalidated;
            }
            let query_before = self.find_state.borrow().query.clone();
            let revealed = surface.is_output
                && !surface.is_live
                && self.set_block_collapsed(surface.block_id, false);
            let Some(target) = self
                .render_backend
                .record_search_target(surface.block_id, surface.is_output)
            else {
                return FindFocusResult::Invalidated;
            };
            if revealed {
                let state = self.find_state.borrow();
                if state.surfaces.get(surface_index) != Some(&surface)
                    || state.query != query_before
                {
                    return FindFocusResult::Invalidated;
                }
                if target.render_stamp != surface.render_stamp {
                    return FindFocusResult::Revealed;
                }
            }
            Some(target)
        };
        #[cfg(anvil_shared_terminal)]
        if let Some(target) = &target {
            if let Some(command) = target.presentation.document() {
                // GTK selection signals can synchronously re-enter Find. Keep only
                // this immutable index alive across the call, never a state borrow.
                let matches = self
                    .find_state
                    .borrow()
                    .document_matches
                    .get(surface_index)
                    .and_then(Clone::clone);
                if occurrence >= surface.count
                    || !matches.is_some_and(|index| index.select(command, occurrence))
                {
                    return FindFocusResult::Invalidated;
                }
                let mut state = self.find_state.borrow_mut();
                if state.query != query_at_start
                    || state.cursor != cursor_at_start
                    || state.surfaces.get(surface_index) != Some(&surface)
                {
                    return FindFocusResult::Invalidated;
                }
                state.surfaces[surface_index].vte_cursor = Some(occurrence);
                return FindFocusResult::Selected;
            }
        }
        #[cfg(not(any(anvil_vte_oracle, anvil_legacy_renderer)))]
        {
            FindFocusResult::Invalidated
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            let (vte, current_render_stamp) = if surface.is_live && surface.block_id == 0 {
                let Some(terminal) = self.legacy_terminal() else {
                    return FindFocusResult::Invalidated;
                };
                (terminal.clone(), None)
            } else {
                let target = target.expect("retained search surface was resolved");
                let Some(terminal) = target.presentation.native() else {
                    return FindFocusResult::Invalidated;
                };
                (terminal.clone(), Some(target.render_stamp))
            };
            let pending_replay = if surface.is_output && !surface.is_live {
                let blocks = self.finished_blocks.borrow();
                let Some(block) = blocks.iter().find(|block| block.id == surface.block_id) else {
                    return FindFocusResult::Invalidated;
                };
                if surface
                    .pending_replay
                    .is_some_and(|revision| revision != block.render_revision())
                {
                    return FindFocusResult::Invalidated;
                }
                block.pending_render_revision()
            } else {
                None
            };
            // A different native surface can take the selection while this surface
            // retains its logical cursor. Returning to that ordinal must actually
            // select it again rather than treating the cached cursor as proof.
            let lost_selection =
                !surface.is_live && surface.vte_cursor.is_some() && !vte.has_selection();
            let restart = restart
                || lost_selection
                || (surface.pending_replay.is_some() && pending_replay.is_none());
            let mut wrap_once = if restart {
                if surface.is_live
                    || occurrence >= surface.count
                    || current_render_stamp != Some(surface.render_stamp)
                {
                    return FindFocusResult::Invalidated;
                }
                false
            } else {
                match validated_native_cursor_action(
                    &surface,
                    occurrence,
                    direction,
                    current_render_stamp,
                ) {
                    Some(NativeCursorAction::AlreadySelected) => return FindFocusResult::Selected,
                    Some(NativeCursorAction::Step { wrap_once }) => wrap_once,
                    None => return FindFocusResult::Invalidated,
                }
            };
            // Block/Chat's running surface must exclude older native scrollback.
            // Unified already planned the whole authenticated native domain above,
            // including its viewport/history wrap; it has no running-card anchor.
            if surface.is_live
                && surface.block_id == 0
                && !self.is_unified()
                && (surface.vte_cursor.is_none() || wrap_once)
            {
                let anchor = self.find_state.borrow().live_anchor;
                let Some(anchor) = anchor else {
                    return FindFocusResult::Invalidated;
                };
                if !anchor_live_native_search(&vte, direction, anchor) {
                    return FindFocusResult::Invalidated;
                }
                // Native wrapping spans the whole ring, including prior commands.
                wrap_once = false;
            }
            #[cfg(test)]
        super::alt_screen::trace_find_render(&format!("find-before-select block={} output={} occurrence={occurrence} stamp={current_render_stamp:?}", surface.block_id, surface.is_output), &vte);
            let still_current = || {
                self.live_find_is_current()
                    && self.find_state.try_borrow().is_ok_and(|state| {
                        state.query == query_at_start
                            && state.cursor == cursor_at_start
                            && state.surfaces.get(surface_index) == Some(&surface)
                    })
            };
            vte.search_set_wrap_around(wrap_once);
            let found = if restart {
                if let Some(adj) = vte.vadjustment() {
                    adj.set_value(adj.lower());
                }
                if !still_current() {
                    return FindFocusResult::Invalidated;
                }
                vte.unselect_all();
                step_incremental_occurrence_exact(occurrence, || {
                    still_current() && vte.search_find_next()
                })
            } else {
                match direction {
                    FindDirection::Next => vte.search_find_next(),
                    FindDirection::Previous => vte.search_find_previous(),
                }
            };
            vte.search_set_wrap_around(false);
            #[cfg(test)]
            super::alt_screen::trace_find_render(&format!("find-after-select found={found}"), &vte);
            if !found || !still_current() {
                return FindFocusResult::Invalidated;
            }

            let mut state = self.find_state.borrow_mut();
            let Some(target) = state.surfaces.get_mut(surface_index) else {
                return FindFocusResult::Invalidated;
            };
            if target.block_id != surface.block_id
                || target.is_output != surface.is_output
                || target.is_live != surface.is_live
                || target.count != surface.count
            {
                return FindFocusResult::Invalidated;
            }
            target.vte_cursor = Some(occurrence);
            target.pending_replay = pending_replay;
            FindFocusResult::Selected
        }
    }

    fn scroll_to_current_match(&self) {
        let st = self.find_state.borrow();
        let Some(surface) = st.surfaces.get(st.cursor.surface) else {
            return;
        };
        if surface.is_live
            && self.uses_shared_active_terminal()
            && (self.is_unified() || self.find_scope() == FindScope::LiveScreen)
        {
            return;
        }
        let widget: gtk::Widget = if surface.is_live && surface.block_id == 0 {
            self.active.borrow().widget().clone().upcast()
        } else {
            let Some(target) = self
                .render_backend
                .record_search_target(surface.block_id, surface.is_output)
            else {
                return;
            };
            target.widget
        };
        let scroll = self.block_scroll.clone();
        glib::idle_add_local_once(move || {
            if let Some(point) = widget.compute_point(&scroll, &gtk::graphene::Point::new(0.0, 0.0))
            {
                let adj = scroll.vadjustment();
                let max_value = (adj.upper() - adj.page_size()).max(adj.lower());
                let target = adj.value() + point.y() as f64 - adj.page_size() / 3.0;
                adj.set_value(target.clamp(adj.lower(), max_value));
            }
        });
    }

    /// Cross-block substring/regex flat-result scan over cached stripped output
    /// and command text. Caller passes a literal substring (case-insensitive)
    /// when `is_regex == false`, else a regex.
    ///
    /// Returns at most `max_hits` hits in block-list order; each hit carries
    /// enough context (line number + the raw line + cmd preview) to drive a
    /// palette UI that lets the user pick one and jump to it.
    ///
    /// An empty pattern browses one representative row per eligible retained
    /// record, with optional metadata filters. Queries above 8 KiB and regexes
    /// that fail compilation or its size budget return an error. When a scan
    /// slice stops early, `scan_incomplete` and `resume` let the UI disclose the
    /// partial result and continue from the same query's retained cursor.
    ///
    /// `filters` is applied per record, before its lines are scanned: the
    /// predicates already existed and had no surface that could reach them, so
    /// "which failing command took over two seconds" was unanswerable with the
    /// data sitting right there.
    pub fn cross_block_search(
        &self,
        pattern: &str,
        options: CrossBlockSearchOptions,
        max_hits: usize,
        filters: &BlockFilters,
    ) -> Result<CrossBlockSearchReport, String> {
        self.cross_block_search_in_scope(
            pattern,
            options,
            CrossBlockSearchScope::All,
            max_hits,
            filters,
        )
    }

    /// Scope-aware counterpart of [`Self::cross_block_search`].
    pub fn cross_block_search_in_scope(
        &self,
        pattern: &str,
        options: CrossBlockSearchOptions,
        scope: CrossBlockSearchScope,
        max_hits: usize,
        filters: &BlockFilters,
    ) -> Result<CrossBlockSearchReport, String> {
        self.cross_block_search_in_scope_from(pattern, options, scope, max_hits, filters, None)
    }

    /// Resume a budget-stopped cross-block scan from `resume`, or start fresh
    /// when `resume` is `None`. Each call consumes one fresh
    /// [`FindScanBudget::for_cross_block`] slice so the GTK idle loop can keep
    /// walking large histories without holding the main thread for the full
    /// walk. `scan_incomplete` / `resume` semantics match a from-start scan.
    pub fn cross_block_search_in_scope_from(
        &self,
        pattern: &str,
        options: CrossBlockSearchOptions,
        scope: CrossBlockSearchScope,
        max_hits: usize,
        filters: &BlockFilters,
        resume: Option<&CrossBlockSearchCursor>,
    ) -> Result<CrossBlockSearchReport, String> {
        if pattern.is_empty() {
            let bookmarks = self.bookmarks.snapshot();
            let records = self.render_backend.records();
            let mut scan_budget = FindScanBudget::for_cross_block();
            let (hits, resume) = metadata_filter_hits_with_budget(
                records.iter(),
                scope,
                max_hits,
                filters,
                &bookmarks,
                &mut scan_budget,
                resume,
            );
            return Ok(match resume {
                Some(cursor) => CrossBlockSearchReport::budget_stopped(hits, cursor),
                None => CrossBlockSearchReport::finished(hits),
            });
        }

        let mut prepared = self.prepared_search.borrow_mut();
        let re = prepared.prepare(
            pattern,
            pattern_options(options),
            CROSS_BLOCK_REGEX_SIZE_LIMIT,
        )?;

        let bookmarks = self.bookmarks.snapshot();
        let records = self.render_backend.records();
        let mut scan_budget = FindScanBudget::for_cross_block();
        let (hits, resume) = pattern_search_hits_with_budget(
            records.iter(),
            PatternSearchQuery {
                re,
                options,
                scope,
                max_hits,
                filters,
                bookmarks: &bookmarks,
            },
            &mut scan_budget,
            resume,
        );
        re.check_numeric_budget()?;
        Ok(match resume {
            Some(cursor) => CrossBlockSearchReport::budget_stopped(hits, cursor),
            None => CrossBlockSearchReport::finished(hits),
        })
    }

    /// Whether activating this hit would show the user anything: a per-record
    /// surface, an exact proven scroll, or the record's retained snapshot.
    /// Every rung `navigate_to_record_id` can reach is one here — a hit
    /// labelled reachable must lead somewhere, and a hit labelled unavailable
    /// must have nothing left to offer.
    pub fn can_jump_to_record(&self, block_id: u64, is_output: bool) -> bool {
        if self
            .render_backend
            .record_search_target(block_id, is_output)
            .is_some()
            || self.render_backend.can_scroll_to_record(block_id)
        {
            return true;
        }
        let records = self.render_backend.records();
        matches!(
            unresolved_record_target_result(records.iter(), block_id),
            RecordNavigationResult::SnapshotView { .. }
        )
    }

    /// Resolve reachability for one rendered result page at once. Block mode
    /// intersects candidate ids with mounted cards in one document pass;
    /// metadata-only records then gain the same retained-snapshot fallback as
    /// [`Self::can_jump_to_record`]. Unified's backend default still asks the
    /// exact proven-scroll predicate for every candidate, preserving its row-
    /// authority semantics.
    pub(crate) fn jumpable_search_hits(&self, hits: &[CrossBlockHit]) -> HashSet<(u64, bool)> {
        let candidates: HashSet<_> = hits
            .iter()
            .map(|hit| (hit.block_id, hit.is_output))
            .collect();
        if candidates.is_empty() {
            return HashSet::new();
        }

        let mut jumpable = self.render_backend.jumpable_records(&candidates);
        if jumpable.len() == candidates.len() {
            return jumpable;
        }

        let records = self.render_backend.records();
        add_snapshot_jump_fallbacks(records.iter(), &candidates, &mut jumpable);
        jumpable
    }

    pub(crate) fn navigate_to_record_id(
        &self,
        block_id: u64,
        is_output: bool,
    ) -> RecordNavigationResult {
        let _navigation_guard = self.unified_navigation.as_ref().map(|bar| bar.guard());
        let Some(target) = self
            .render_backend
            .record_search_target(block_id, is_output)
            .or_else(|| {
                // Commandless cards still have an exact card target. A jump
                // to the record can use its output surface without unfolding it.
                if is_output {
                    return None;
                }
                self.render_backend.record_search_target(block_id, true)
            })
        else {
            // No per-record surface: an exact proven scroll is still allowed,
            // then the retained snapshot, then the honest notice.
            let result = if self.render_backend.scroll_to_record(block_id) {
                RecordNavigationResult::Navigated
            } else {
                let records = self.render_backend.records();
                unresolved_record_target_result(records.iter(), block_id)
            };
            // A backend with no per-record widget never writes
            // `selected_block_id`, so stepping has no other cursor to read:
            // record wherever the user was last sent, including a record that
            // could only be reported, or next/previous re-open one record
            // forever.
            if result != RecordNavigationResult::NoMatchingRecord {
                self.set_navigated_record_id(Some(block_id));
            }
            if let Some(bar) = &self.unified_navigation {
                bar.request_refresh();
            }
            return result;
        };
        if target.uses_live_surface {
            target.presentation.widget().grab_focus();
            return RecordNavigationResult::Navigated;
        }
        self.cross_selection.clear_all();
        let unfold_output = {
            let finished = self.finished_blocks.borrow();
            let Some(block) = finished.iter().find(|block| block.id == block_id) else {
                return RecordNavigationResult::NoMatchingRecord;
            };
            let unfold_output = is_output && block.is_output_collapsed();
            replace_finished_block_selection(
                &finished,
                &self.selected_block_ids,
                &self.selected_block_id,
                &self.selection_anchor_id,
                Some(block_id),
            );
            unfold_output
        };
        if unfold_output {
            // An output hit must expose its selected surface. Reuse the pane
            // action so parked-card geometry stays in sync; command hits and
            // unrelated folds, filters, and the user's scroll lock stay put.
            self.toggle_selected_block_collapsed();
        }
        // The selection this just wrote is the stepping cursor for a backend
        // that mounts widgets; the fallback must not shadow it.
        self.set_navigated_record_id(None);
        target.widget.grab_focus();
        scroll_widget_to_block_scroller_top(&target.widget, &self.block_scroll);
        RecordNavigationResult::Navigated
    }

    /// Return just the selected retained line. A record index can be stale
    /// after rotation, so verify the stable id and line before copying.
    pub(crate) fn cross_block_match_line(
        &self,
        hit: &CrossBlockHit,
    ) -> Result<String, &'static str> {
        self.cross_block_match_lines(std::slice::from_ref(hit))
    }

    pub(crate) fn cross_block_match_lines(
        &self,
        hits: &[CrossBlockHit],
    ) -> Result<String, &'static str> {
        matching_lines_text(&self.render_backend.records(), hits)
    }

    /// Snapshot-view payload for one metadata record, `None` when the record
    /// is gone, is not metadata-only, or no longer retains a snapshot (the
    /// budget may have evicted it between navigation and presentation).
    pub(crate) fn record_snapshot_view(&self, record_id: u64) -> Option<RecordSnapshotView> {
        let records = self.render_backend.records();
        let record = records.iter().find(|record| record.id() == record_id)?;
        let BackendRecordRef::Metadata {
            record,
            snapshot: Some(snapshot),
        } = record
        else {
            return None;
        };
        Some(RecordSnapshotView {
            cmd: record.cmd.clone(),
            exit_code: record.exit_code,
            duration_ms: record.duration_ms,
            is_background: record.is_background,
            output: snapshot.plain.clone(),
            truncated: snapshot.truncated,
        })
    }

    /// Select the palette row's exact occurrence on the chosen surface.
    /// Completed documents use the same Rust regex as the scan. Only a
    /// native VTE target requires PCRE2 syntax.
    pub fn focus_match_in_block(
        &self,
        block_id: u64,
        pattern: &str,
        options: CrossBlockSearchOptions,
        is_output: bool,
        occurrence: usize,
    ) -> bool {
        if pattern.is_empty() {
            return false;
        }
        let records = self.render_backend.records();
        let Some(block_index) = records.iter().position(|record| record.id() == block_id) else {
            return false;
        };
        drop(records);
        let Some(target) = self
            .render_backend
            .record_search_target(block_id, is_output)
        else {
            return false;
        };
        #[cfg(anvil_shared_terminal)]
        if let Some(command) = target.presentation.document() {
            // Release the pattern cache before GTK can emit selection signals.
            let Ok(expression) = self
                .prepared_search
                .borrow_mut()
                .prepare(
                    pattern,
                    pattern_options(options),
                    CROSS_BLOCK_REGEX_SIZE_LIMIT,
                )
                .cloned()
            else {
                return false;
            };
            let buffer = command.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
            let Some(hit) = super::cross_block_matches::activation(
                &expression,
                &text,
                options.whole_word,
                occurrence,
                FIND_MATCH_LIMIT,
            ) else {
                return false;
            };
            if expression.check_numeric_budget().is_err()
                || !jterm_gtk_view::select_finished_text_bytes(command, hit.selected)
            {
                return false;
            }
            super::document_highlights::paint(command, hit.highlights);
            let mut state = self.find_state.borrow_mut();
            if !state.highlighted_commands.contains(command) {
                state.highlighted_commands.push(command.clone());
            }
            let highlight = FindHighlight {
                block_id,
                block_index,
                is_output,
            };
            if !state.extra_highlights.contains(&highlight) {
                state.extra_highlights.push(highlight);
            }
            return true;
        }
        #[cfg(not(any(anvil_vte_oracle, anvil_legacy_renderer)))]
        {
            false
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            let Some(vte) = target.presentation.native().cloned() else {
                return false;
            };
            let compiled = vte_cross_block_pattern(pattern, options);
            if !valid_search_pattern(&compiled, options.case_sensitive) {
                return false;
            }
            let flags = if options.case_sensitive {
                VTE_SEARCH_FLAGS & !pcre2_sys::PCRE2_CASELESS
            } else {
                VTE_SEARCH_FLAGS
            };
            let Ok(vte_re) = vte4::Regex::for_search(&compiled, flags) else {
                return false;
            };
            // Re-establish the cursor from the top of this surface. Reusing VTE's
            // previous selection made repeated activation walk forward and made a
            // row labelled L482 land on an unrelated next hit.
            vte.unselect_all();
            vte.search_set_regex(Some(&vte_re), 0);
            vte.search_set_wrap_around(false);
            if !step_vte_to_occurrence_exact(&vte, occurrence) {
                return false;
            }
            let highlight = FindHighlight {
                block_id,
                block_index,
                is_output,
            };
            let mut state = self.find_state.borrow_mut();
            if !state
                .highlighted_terminals
                .iter()
                .any(|terminal| terminal == &vte)
            {
                state.highlighted_terminals.push(vte);
            }
            if !state.extra_highlights.contains(&highlight) {
                state.extra_highlights.push(highlight);
            }
            true
        }
    }

    /// Remove all find highlights and reset the find cursor (call on close).
    pub fn clear_find(&self) {
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let terminal = self.legacy_terminal();
        clear_find_state(
            self.find_state.as_ref(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            terminal,
        );
    }

    /// Stable ids of failed completed records.
    pub fn get_failed_blocks(&self) -> Vec<u64> {
        let filters = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        self.search_blocks_with_filters("", &filters)
    }

    /// Stable ids of slow completed records.
    pub fn get_slow_blocks(&self, threshold_ms: u64) -> Vec<u64> {
        let filters = BlockFilters {
            slow_only: true,
            slow_threshold_ms: threshold_ms,
            ..Default::default()
        };
        self.search_blocks_with_filters("", &filters)
    }
}

/// Scroll the outer Block scroller so `widget`'s top edge lands at the
/// viewport top (clamped to the scroll range). Shared by record navigation and
/// the Block backend's `scroll_to_record` seam so both jumps land the same way.
pub(super) fn scroll_widget_to_block_scroller_top(
    widget: &gtk::Widget,
    block_scroll: &gtk::ScrolledWindow,
) {
    let adj = block_scroll.vadjustment();
    if let Some(value) = widget.compute_point(block_scroll, &gtk::graphene::Point::new(0.0, 0.0)) {
        let max_value = (adj.upper() - adj.page_size()).max(adj.lower());
        let target_value = adj.value() + value.y() as f64;
        adj.set_value(target_value.clamp(adj.lower(), max_value));
    }
}

/// Reset a pane's search before its finished-block structure changes. Resolve
/// the highlighted terminals while the block list is borrowed, then release
/// that borrow before calling into GTK so a synchronous signal cannot re-enter
/// a structural path and panic on the `RefCell`.
pub(super) fn clear_find_state(
    find_state: &std::cell::RefCell<FindState>,
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))] active_vte: Option<&vte4::Terminal>,
) {
    let state = std::mem::take(&mut *find_state.borrow_mut());
    #[cfg(anvil_shared_terminal)]
    if let Some(find) = state.shared {
        find.terminal.clear_find();
    }
    #[cfg(anvil_shared_terminal)]
    for command in state.highlighted_commands {
        super::document_highlights::clear(&command);
        super::TerminalTextSurface::Document(command).clear_selection();
    }
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    for vte in state.highlighted_terminals {
        vte.search_set_regex(None::<&vte4::Regex>, 0);
        // VTE retains its last match as the next search anchor even after the
        // regex is removed. Clear only terminals highlighted by this pass so a
        // fresh query can reach a match above the old one.
        vte.unselect_all();
    }
    // The UI's no-record fallback installs a regex directly on the live VTE,
    // outside `FindState`; always clear it before a new structured pass too.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    if let Some(terminal) = active_vte {
        terminal.search_set_regex(None::<&vte4::Regex>, 0);
    }
}

/// A persistent surface changed underneath an open Find. Clearing its native
/// regex must still tell the next step to rebuild the retained UI query.
pub(super) fn invalidate_find_state(
    find_state: &std::cell::RefCell<FindState>,
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))] active_vte: Option<&vte4::Terminal>,
) {
    let active = {
        let state = find_state.borrow();
        state.query.is_some() || state.invalidated || {
            #[cfg(not(any(anvil_vte_oracle, anvil_legacy_renderer)))]
            {
                false
            }
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            {
                active_vte.is_some_and(|terminal| terminal.search_get_regex().is_some())
            }
        }
    };
    clear_find_state(
        find_state,
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        active_vte,
    );
    find_state.borrow_mut().invalidated = active;
}

#[cfg(test)]
mod search_version_tests {
    use super::cross_block_search_version;

    #[test]
    fn probe_reads_at_most_two_record_ids() {
        let mut reads = 0;
        let ids = (0..100_000u32).map(|id| {
            reads += 1;
            u64::from(id)
        });
        let version = cross_block_search_version(ids, 0);
        assert_eq!(reads, 2);
        assert_eq!(
            (version.len, version.oldest, version.newest),
            (100_000, Some(0), Some(99_999))
        );
        let one = cross_block_search_version([12], 0);
        assert_eq!((one.oldest, one.newest), (Some(12), Some(12)));
        assert_eq!(cross_block_search_version([], 0), Default::default());
    }

    #[test]
    fn bookmark_edits_invalidate_only_filtered_hits_and_never_mask_rotation() {
        let before = cross_block_search_version([7, 8, 9], 4);
        let star = cross_block_search_version([7, 8, 9], 5);
        let rotated = cross_block_search_version([8, 9, 10], 5);
        assert_eq!(before.for_results(false), star.for_results(false));
        assert_ne!(before.for_results(true), star.for_results(true));
        assert_ne!(before.for_results(false), rotated.for_results(false));
        assert_eq!(before.with_bookmarks_from(rotated), star);
        assert_ne!(before.with_bookmarks_from(rotated), rotated);
    }
}

#[cfg(all(test, anvil_vte_oracle))]
mod tests {
    #[cfg(anvil_vte_oracle)]
    #[test]
    fn pcre_validation_keeps_the_legacy_search_syntax_contract() {
        for pattern in [r"\w+", r"(word)\s+\1", r"(?<=x)y", r"(?u:x)", "[", r"\q"] {
            for case_sensitive in [false, true] {
                let flags = if case_sensitive {
                    super::VTE_SEARCH_FLAGS & !pcre2_sys::PCRE2_CASELESS
                } else {
                    super::VTE_SEARCH_FLAGS
                };
                assert_eq!(
                    super::valid_search_pattern(pattern, case_sensitive),
                    vte4::Regex::for_search(pattern, flags).is_ok(),
                    "pattern {pattern:?} case_sensitive={case_sensitive}",
                );
            }
        }
    }

    include!("metadata_browse_tests.rs");
    use super::metadata_filter_line;
    #[test]
    fn an_alternate_screen_app_scopes_find_to_the_live_screen() {
        use super::{find_scope, FindScope};
        use crate::block_view::BlockState;
        assert_eq!(find_scope(BlockState::AltScreen), FindScope::LiveScreen);
        for state in [
            BlockState::Idle,
            BlockState::CollectingPrompt,
            BlockState::AwaitingCommand,
            BlockState::CollectingOutput,
            BlockState::PostCommand,
            BlockState::RawFallback,
        ] {
            assert_eq!(find_scope(state), FindScope::Blocks, "{state:?}");
        }
    }

    use super::{
        add_snapshot_jump_fallbacks, bookmarked_empty_reason, bounded_match_count, command_preview,
        cross_block_match_count, cross_block_pattern, cross_block_search_continue_is_current,
        cross_block_search_version, duration_matches, focus_one_native_forward_match,
        has_metadata_filters, matching_record_ids, matching_record_ids_with_bookmarks,
        metadata_filter_hits, metadata_filter_hits_with_bookmarks,
        metadata_filter_hits_with_budget, native_cursor_action, outcome_matches_filters,
        pattern_search_hits_with_budget, plan_matching_windows, record_matches_filters,
        regex_consumption, snippet, step_compressed_cursor, unresolved_record_target_result,
        vte_cross_block_pattern, BookmarkedEmptyReason, CrossBlockSearchOptions,
        CrossBlockSearchScope, FindCursor, FindDirection, FindScanBudget, FindSurface,
        NativeCursorAction, PatternSearchQuery, RecordNavigationResult, RecordSnapshotView,
        RegexConsumption, VTE_SEARCH_FLAGS,
    };
    use crate::block_view::{
        BackendRecordRef, BackendSearchWindow, BlockData, BlockFilters, CompletedCommandRecord,
        ZoneOutputSnapshot,
    };
    use jterm_core::cross_block_search::{
        utf8_prefix, CROSS_BLOCK_SCAN_BYTE_LIMIT, CROSS_BLOCK_SCAN_TIME_LIMIT,
        FIND_OVERLAY_SCAN_BYTE_LIMIT, FIND_OVERLAY_SCAN_TIME_LIMIT,
    };
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn surface(count: usize, complete: bool) -> FindSurface {
        FindSurface {
            block_id: 1,
            block_index: 0,
            is_output: false,
            is_live: false,
            count,
            vte_cursor: None,
            pending_replay: None,
            complete,
            initial_wrap: false,
            wrap_before: complete.then_some(0),
            render_stamp: crate::block_view::blocks::NEUTRAL_RENDER_STAMP,
        }
    }

    #[test]
    fn only_a_deadline_can_retry_a_completed_edge_in_the_requested_direction() {
        let mut state = super::FindState {
            surfaces: vec![surface(3, true)],
            total: 3,
            capped: true,
            scan_limited: true,
            ..Default::default()
        };
        use super::{retry_deadline_at_edge as retry, FindDirection::*};
        // Byte cap or truncated history without a deadline.
        assert!(!retry(&state, Previous));
        state.deadline_stopped = true;
        assert!(retry(&state, Previous));
        assert!(!retry(&state, Next));
        state.cursor.global = 1;
        assert!(!retry(&state, Previous));
        assert!(!retry(&state, Next));
        state.cursor.global = 2;
        assert!(!retry(&state, Previous));
        assert!(retry(&state, Next));
        state.surfaces[0].is_live = true;
        assert!(!retry(&state, Next));
        state.surfaces[0].is_live = false;
        state.surfaces[0].complete = false;
        assert!(!retry(&state, Next));
        state.surfaces[0].complete = true;
        state.total = super::FIND_MATCH_LIMIT;
        state.cursor.global = state.total - 1;
        assert!(!retry(&state, Next));
        state.total = 0;
        state.surfaces.clear();
        assert!(retry(&state, Next) && retry(&state, Previous));
        state.invalidated = true;
        assert!(!retry(&state, Next));
    }

    #[test]
    fn a_shorter_deadline_retry_cannot_replace_the_confirmed_occurrence() {
        let anchor = super::FindResume {
            block_id: 7,
            is_output: true,
            occurrence: 1,
        };
        let mut output = surface(2, true);
        output.block_id = 7;
        output.is_output = true;
        let mut prefix = vec![surface(4, true)];
        assert!(!super::retry_extends_prefix(3, &prefix, 4, anchor));
        prefix.push(output);
        assert!(!super::retry_extends_prefix(6, &prefix, 6, anchor));
        assert!(super::retry_extends_prefix(3, &prefix, 6, anchor));
    }

    #[test]
    fn incremental_reveal_resume_uses_its_own_full_match_budget() {
        for occurrence in [0, 4095, 4096, super::FIND_MATCH_LIMIT - 1] {
            let mut calls = 0;
            assert!(super::step_incremental_occurrence_exact(occurrence, || {
                calls += 1;
                true
            }));
            assert_eq!(calls, occurrence + 1);
        }
        let mut calls = 0;
        assert!(!super::step_incremental_occurrence_exact(
            super::FIND_MATCH_LIMIT,
            || {
                calls += 1;
                true
            }
        ));
        assert_eq!(calls, 0);
        assert!(!super::step_incremental_occurrence_exact(8, || {
            calls += 1;
            calls < 3
        }));
        assert_eq!(calls, 3);
    }

    #[test]
    fn reveal_rebuild_restores_exact_surface_occurrence_and_global_index() {
        let mut command = surface(2, true);
        command.block_id = 7;
        command.is_output = false;
        let mut output = surface(4, true);
        output.block_id = 7;
        output.is_output = true;
        let resume = super::FindResume {
            block_id: 7,
            is_output: true,
            occurrence: 3,
        };
        assert_eq!(
            super::resumed_find_cursor(&[command.clone(), output.clone()], resume),
            Some(FindCursor {
                surface: 1,
                occurrence: 3,
                global: 5
            })
        );
        command.count = 1;
        assert_eq!(
            super::resumed_find_cursor(&[command, output], resume),
            Some(FindCursor {
                surface: 1,
                occurrence: 3,
                global: 4
            })
        );
    }

    #[test]
    fn reveal_rebuild_never_substitutes_another_surface_or_occurrence() {
        let mut output = surface(2, true);
        output.block_id = 7;
        output.is_output = true;
        for resume in [
            super::FindResume {
                block_id: 8,
                is_output: true,
                occurrence: 0,
            },
            super::FindResume {
                block_id: 7,
                is_output: false,
                occurrence: 0,
            },
            super::FindResume {
                block_id: 7,
                is_output: true,
                occurrence: 2,
            },
        ] {
            assert_eq!(
                super::resumed_find_cursor(std::slice::from_ref(&output), resume),
                None
            );
        }
        output.is_live = true;
        assert_eq!(
            super::resumed_find_cursor(
                &[output],
                super::FindResume {
                    block_id: 7,
                    is_output: true,
                    occurrence: 0
                }
            ),
            None
        );
    }

    #[test]
    fn cross_block_version_detects_same_length_retention_rotation() {
        let empty = cross_block_search_version([], 0);
        assert_eq!(empty.len, 0);
        assert_eq!(empty.oldest, None);
        assert_eq!(empty.newest, None);

        let before = cross_block_search_version([7, 8, 9], 0);
        let after = cross_block_search_version([8, 9, 10], 0);
        assert_eq!(before.len, after.len);
        assert_eq!(before.oldest, Some(7));
        assert_eq!(before.newest, Some(9));
        assert_eq!(after.oldest, Some(8));
        assert_eq!(after.newest, Some(10));
        assert_ne!(before, after);

        let bookmarked = cross_block_search_version([7, 8, 9], 1);
        assert_ne!(
            before, bookmarked,
            "same records with new bookmark state refresh"
        );
    }

    #[test]
    fn a_surface_remembers_the_render_it_was_counted_against() {
        let scanned = surface(3, true);
        assert_eq!(
            scanned.render_stamp,
            crate::block_view::blocks::NEUTRAL_RENDER_STAMP,
            "a persistent/live surface is neutral"
        );

        let at_scan = crate::block_view::blocks::output_render_stamp_for_test(80, 40, 24, 7);
        for moved in [
            crate::block_view::blocks::output_render_stamp_for_test(100, 40, 24, 7),
            crate::block_view::blocks::output_render_stamp_for_test(80, 40, 5_000, 7),
            crate::block_view::blocks::output_render_stamp_for_test(80, 12, 24, 8),
        ] {
            assert_ne!(at_scan, moved);
            assert_ne!(moved, crate::block_view::blocks::NEUTRAL_RENDER_STAMP);
        }
    }

    #[test]
    fn cross_block_options_keep_scan_and_vte_whole_word_semantics_aligned() {
        let options = CrossBlockSearchOptions {
            whole_word: true,
            ..CrossBlockSearchOptions::default()
        };
        let pattern = cross_block_pattern("test", options);
        let regex = regex::RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
            .unwrap();
        assert_eq!(
            cross_block_match_count(&regex, "contest TEST test_testing (test)", true),
            2
        );
        let vte_pattern = vte_cross_block_pattern("test", options);
        let word = r"[\p{L}\p{M}\p{N}\p{Pc}\x{200C}\x{200D}]";
        assert_eq!(vte_pattern, format!(r"(?<!{word})(?:test)(?!{word})"));
        assert!(vte4::Regex::for_search(&vte_pattern, VTE_SEARCH_FLAGS).is_ok());

        let unicode_pattern = cross_block_pattern("测试", options);
        let unicode = regex::Regex::new(&unicode_pattern).unwrap();
        assert_eq!(
            cross_block_match_count(&unicode, "测试 测试版 (测试)", true),
            2
        );

        assert!(CrossBlockSearchScope::Command.includes_command());
        assert!(!CrossBlockSearchScope::Command.includes_output());
        assert!(CrossBlockSearchScope::Output.includes_output());
        assert!(!CrossBlockSearchScope::Output.includes_command());
        assert_eq!(
            CrossBlockSearchScope::from_index(99),
            CrossBlockSearchScope::All
        );
        assert_eq!(
            CrossBlockSearchScope::All.cycled(),
            CrossBlockSearchScope::Command
        );
        assert_eq!(CrossBlockSearchScope::Output.cycled().index(), 0);
    }

    #[test]
    fn an_already_selected_one_hit_surface_still_invalidates_after_refeed() {
        let at_scan = crate::block_view::blocks::output_render_stamp_for_test(80, 40, 24, 7);
        let after_refeed = crate::block_view::blocks::output_render_stamp_for_test(100, 40, 24, 7);
        let mut one_hit = surface(1, true);
        one_hit.render_stamp = at_scan;
        one_hit.vte_cursor = Some(0);

        assert_eq!(
            super::validated_native_cursor_action(&one_hit, 0, FindDirection::Next, Some(at_scan),),
            Some(NativeCursorAction::AlreadySelected)
        );
        assert_eq!(
            super::validated_native_cursor_action(
                &one_hit,
                0,
                FindDirection::Next,
                Some(after_refeed),
            ),
            None,
            "the unchanged logical edge must not hide a stale native cursor"
        );
    }

    #[test]
    fn a_cross_block_position_counts_matches_not_matching_lines() {
        let re = regex::Regex::new("ab").unwrap();
        let mut occurrence = 0usize;
        let hits = "ab\nnothing\nab ab ab\ntail ab"
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let matches = re.find_iter(line).count();
                let first = (matches > 0).then_some((index + 1, occurrence));
                occurrence = occurrence.saturating_add(matches);
                first
            })
            .collect::<Vec<_>>();

        assert_eq!(hits, [(1, 0), (3, 1), (4, 4)]);
        assert_eq!(occurrence, 5);
    }

    #[test]
    fn a_palette_jump_bounds_native_cursor_work() {
        assert_eq!(super::bounded_occurrence_steps(0), Some(1));
        assert_eq!(super::bounded_occurrence_steps(41), Some(42));
        assert_eq!(super::bounded_occurrence_steps(4_095), Some(4_096));
        assert_eq!(super::bounded_occurrence_steps(4_096), None);
        assert_eq!(super::bounded_occurrence_steps(usize::MAX), None);
    }

    #[test]
    fn a_palette_jump_fails_when_any_native_step_is_exhausted() {
        let mut outcomes = [true, false, true].into_iter();
        assert!(!super::step_to_occurrence_exact(2, || outcomes
            .next()
            .unwrap_or(false)));
        assert_eq!(
            outcomes.next(),
            Some(true),
            "the exact jump stops at the first miss instead of claiming success"
        );
    }

    /// A native miss can follow one or more successful cursor steps. VTE keeps
    /// the last successful match selected after its regex is removed, so the
    /// production rollback must clear that partial, incorrect highlight too.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn a_failed_palette_vte_jump_rolls_back_its_partial_selection() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        gtk::init().expect("gtk init");
        let terminal = vte4::Terminal::new();
        terminal.set_size(32, 8);
        terminal.set_scrollback_lines(0);
        let window = gtk::Window::new();
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed(b"needle-one\r\nneedle-two");
        let context = gtk::glib::MainContext::default();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(100) {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }

        let regex = vte4::Regex::for_search("needle-(?:one|two)", VTE_SEARCH_FLAGS).unwrap();
        terminal.unselect_all();
        terminal.search_set_regex(Some(&regex), 0);
        terminal.search_set_wrap_around(false);
        assert!(
            !super::step_vte_to_occurrence_exact(&terminal, 2),
            "a requested third occurrence must fail after two partial steps"
        );
        assert_eq!(
            terminal
                .text_selected(vte4::Format::Text)
                .map(|text| text.to_string())
                .unwrap_or_default(),
            "",
            "the failed exact jump must not leave the second hit selected"
        );
        assert!(
            !terminal.search_find_next(),
            "rollback must remove the failed jump's regex as well"
        );
        window.close();
        while context.iteration(false) {}
    }

    #[test]
    fn unified_window_count_prefers_viewport_before_matching_old_history() {
        let regex = regex::Regex::new("needle").unwrap();
        let windows = [
            BackendSearchWindow {
                text: "visible needle\n".to_string(),
                incomplete: true,
                initial_wrap: false,
            },
            BackendSearchWindow {
                text: format!("old needle\n{}", "old filler\n".repeat(100_000)),
                incomplete: true,
                initial_wrap: true,
            },
        ];
        let plan = plan_matching_windows(&regex, &windows, super::FIND_MATCH_LIMIT).unwrap();
        assert_eq!(plan.count, 1, "old history must not consume the scan");
        assert!(plan.incomplete);
        assert!(!plan.initial_wrap);
        assert_eq!(plan.wrap_before, None);
    }

    #[test]
    fn search_document_keeps_exact_utf8_offsets_for_navigation() {
        let regex = regex::Regex::new("界|🙂").unwrap();
        let window = BackendSearchWindow {
            text: "a界🙂 界界".to_string(),
            incomplete: false,
            initial_wrap: false,
        };
        for limit in 0..=5 {
            let mut spans = Vec::new();
            let plan = super::plan_document_matches(&regex, &window, limit, &mut spans);
            assert_eq!(
                plan,
                plan_matching_windows(&regex, std::slice::from_ref(&window), limit)
            );
            assert_eq!(plan.map_or(0, |plan| plan.count), limit.min(4));
            assert_eq!(spans, [1..4, 4..8, 9..12, 12..15][..limit.min(4)]);
        }
    }

    #[test]
    fn search_document_paint_keeps_dense_matches_bounded() {
        let regex = regex::Regex::new("x").unwrap();
        let window = BackendSearchWindow {
            text: "x".repeat(super::FIND_MATCH_LIMIT + 20),
            incomplete: false,
            initial_wrap: false,
        };
        let mut spans = Vec::new();
        let plan =
            super::plan_document_matches(&regex, &window, super::FIND_MATCH_LIMIT, &mut spans)
                .unwrap();
        assert!(plan.incomplete && plan.reached_limit);
        assert_eq!(plan.count, super::FIND_MATCH_LIMIT);
        assert_eq!(spans.len(), super::FIND_MATCH_LIMIT);
        assert!(spans
            .into_iter()
            .enumerate()
            .all(|(i, range)| range == (i..i + 1)));
    }

    #[test]
    fn unified_complete_windows_restore_exact_whole_domain_navigation() {
        let regex = regex::Regex::new("needle").unwrap();
        let windows = [
            BackendSearchWindow {
                text: "visible needle\n".to_string(),
                incomplete: false,
                initial_wrap: false,
            },
            BackendSearchWindow {
                text: "old needle\n".to_string(),
                incomplete: false,
                initial_wrap: true,
            },
        ];
        let plan = plan_matching_windows(&regex, &windows, super::FIND_MATCH_LIMIT).unwrap();
        assert_eq!(plan.count, 2);
        assert!(!plan.incomplete);
        assert!(!plan.initial_wrap);
        assert_eq!(plan.wrap_before, Some(1));
    }

    #[test]
    fn native_cursor_wraps_only_at_the_unified_viewport_history_boundary() {
        let mut unified = surface(2, true);
        unified.is_live = true;
        unified.block_id = 0;
        unified.wrap_before = Some(1);

        assert_eq!(
            native_cursor_action(&unified, 0, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: false })
        );
        unified.vte_cursor = Some(0);
        assert_eq!(
            native_cursor_action(&unified, 1, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: true })
        );
        unified.vte_cursor = Some(1);
        assert_eq!(
            native_cursor_action(&unified, 0, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: false })
        );
        assert_eq!(
            native_cursor_action(&unified, 0, FindDirection::Previous),
            Some(NativeCursorAction::Step { wrap_once: true })
        );
    }

    fn step(
        surfaces: &[FindSurface],
        cursor: FindCursor,
        total: usize,
        capped: bool,
        direction: FindDirection,
    ) -> FindCursor {
        step_compressed_cursor(surfaces, cursor, total, capped, direction)
            .expect("valid compressed cursor")
            .0
    }

    #[test]
    fn bounded_counter_stops_at_the_match_limit() {
        let regex = regex::Regex::new(".").unwrap();
        let counted = bounded_match_count(&regex, &"x".repeat(20_000), 10_000);
        assert_eq!(counted.count, 10_000);
        assert!(counted.reached_limit);
    }

    #[test]
    fn vte_search_uses_unicode_properties_like_the_rust_counter() {
        assert_ne!(VTE_SEARCH_FLAGS & pcre2_sys::PCRE2_UTF, 0);
        assert_ne!(VTE_SEARCH_FLAGS & pcre2_sys::PCRE2_UCP, 0);

        // Arabic-Indic digits are the common regression: Rust's default `\d`
        // counts them, while bare PCRE2 shorthand classes are ASCII-only.
        assert!(regex::Regex::new(r"\d").unwrap().is_match("١"));
        assert!(vte4::Regex::for_search(r"\d", VTE_SEARCH_FLAGS).is_ok());
    }

    #[test]
    fn zero_width_regexes_are_rejected_before_vte_and_consuming_anchors_are_allowed() {
        for pattern in [r"^", r"$", r"\b", r"^|foo", r"a*", r"(?:x)?"] {
            assert_eq!(
                regex_consumption(pattern).unwrap(),
                RegexConsumption::ZeroWidth,
                "{pattern}"
            );
        }
        assert_eq!(
            regex_consumption(r"^foo").unwrap(),
            RegexConsumption::Consuming
        );
    }

    #[test]
    fn utf8_scan_prefix_never_splits_a_code_point() {
        assert_eq!(utf8_prefix("ab界cd", 4), "ab");
        assert_eq!(utf8_prefix("ab界cd", 5), "ab界");
        assert_eq!(utf8_prefix("ab界cd", usize::MAX), "ab界cd");
    }

    #[test]
    fn find_scan_budget_constructors_split_overlay_and_cross_block_caps() {
        let overlay = FindScanBudget::new();
        assert_eq!(overlay.remaining_bytes(), FIND_OVERLAY_SCAN_BYTE_LIMIT);
        assert_eq!(overlay.time_limit, FIND_OVERLAY_SCAN_TIME_LIMIT);

        let cross_block = FindScanBudget::for_cross_block();
        assert_eq!(cross_block.remaining_bytes(), CROSS_BLOCK_SCAN_BYTE_LIMIT);
        assert_eq!(cross_block.time_limit, CROSS_BLOCK_SCAN_TIME_LIMIT);

        const { assert!(CROSS_BLOCK_SCAN_BYTE_LIMIT > FIND_OVERLAY_SCAN_BYTE_LIMIT) };
        assert!(CROSS_BLOCK_SCAN_TIME_LIMIT > FIND_OVERLAY_SCAN_TIME_LIMIT);
    }

    #[test]
    fn aggregate_scan_budget_reports_an_incomplete_utf8_safe_prefix() {
        let mut budget = FindScanBudget {
            remaining_bytes: 5,
            started: Instant::now(),
            time_limit: FIND_OVERLAY_SCAN_TIME_LIMIT,
        };
        let first = budget.take_prefix("abc");
        assert_eq!(first.text, "abc");
        assert!(!first.incomplete);

        let second = budget.take_prefix("界z");
        assert_eq!(second.text, "");
        assert!(second.incomplete);
        assert_eq!(budget.remaining_bytes(), 2);
    }

    #[test]
    fn native_cursor_plan_tracks_boundaries_without_resetting_regex() {
        let mut complete = surface(3, true);
        assert_eq!(
            native_cursor_action(&complete, 0, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: false })
        );
        complete.vte_cursor = Some(0);
        assert_eq!(
            native_cursor_action(&complete, 0, FindDirection::Previous),
            Some(NativeCursorAction::AlreadySelected)
        );
        assert_eq!(
            native_cursor_action(&complete, 2, FindDirection::Previous),
            Some(NativeCursorAction::Step { wrap_once: true })
        );

        let mut incomplete = surface(3, false);
        incomplete.vte_cursor = Some(2);
        assert_eq!(
            native_cursor_action(&incomplete, 0, FindDirection::Next),
            None
        );
    }

    #[test]
    fn compressed_navigation_preserves_surface_order_and_direction_reversal() {
        let surfaces = [surface(2, true), surface(3, true)];
        let mut cursor = FindCursor::default();

        cursor = step(&surfaces, cursor, 5, false, FindDirection::Next);
        assert_eq!(
            (cursor.surface, cursor.occurrence, cursor.global),
            (0, 1, 1)
        );
        cursor = step(&surfaces, cursor, 5, false, FindDirection::Next);
        assert_eq!(
            (cursor.surface, cursor.occurrence, cursor.global),
            (1, 0, 2)
        );
        cursor = step(&surfaces, cursor, 5, false, FindDirection::Previous);
        assert_eq!(
            (cursor.surface, cursor.occurrence, cursor.global),
            (0, 1, 1)
        );
        cursor = step(&surfaces, cursor, 5, false, FindDirection::Next);
        assert_eq!(
            (cursor.surface, cursor.occurrence, cursor.global),
            (1, 0, 2)
        );
    }

    #[test]
    fn exact_navigation_wraps_but_capped_navigation_stops_at_both_edges() {
        let exact = [surface(2, true)];
        let last = FindCursor {
            surface: 0,
            occurrence: 1,
            global: 1,
        };
        assert_eq!(
            step(&exact, last, 2, false, FindDirection::Next),
            FindCursor::default()
        );
        assert_eq!(
            step(
                &exact,
                FindCursor::default(),
                2,
                false,
                FindDirection::Previous,
            ),
            last
        );

        let capped = [surface(2, true), surface(2, false)];
        let capped_last = FindCursor {
            surface: 1,
            occurrence: 1,
            global: 3,
        };
        assert_eq!(
            step(&capped, capped_last, 4, true, FindDirection::Next),
            capped_last
        );
        assert_eq!(
            step(
                &capped,
                FindCursor::default(),
                4,
                true,
                FindDirection::Previous,
            ),
            FindCursor::default()
        );
    }

    #[test]
    fn unified_whole_surface_cursor_steps_across_record_boundaries() {
        // Unified paints all zones into one VTE, hence one native cursor
        // domain. Model three chronological records whose query appears only
        // in the latter two; splitting them into two pseudo-surfaces would
        // reset/rewrap the same native VTE cursor at the artificial boundary.
        let screen = "first record\nlater record: needle\nlatest record: needle\n";
        let regex = regex::RegexBuilder::new("needle")
            .case_insensitive(true)
            .build()
            .unwrap();
        let count = bounded_match_count(&regex, screen, super::FIND_MATCH_LIMIT).count;
        assert_eq!(count, 2);

        let surfaces = [surface(count, true)];
        let second = step(
            &surfaces,
            FindCursor::default(),
            count,
            false,
            FindDirection::Next,
        );
        assert_eq!(
            (second.surface, second.occurrence, second.global),
            (0, 1, 1)
        );
        assert_eq!(
            step(&surfaces, second, count, false, FindDirection::Previous,),
            FindCursor::default()
        );
    }

    #[test]
    fn unified_first_native_step_wraps_from_the_reset_live_cursor() {
        let mut unified = surface(2, true);
        unified.is_live = true;
        unified.block_id = 0;
        unified.initial_wrap = true;
        assert_eq!(
            native_cursor_action(&unified, 0, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: true })
        );

        let block = surface(2, true);
        assert_eq!(
            native_cursor_action(&block, 0, FindDirection::Next),
            Some(NativeCursorAction::Step { wrap_once: false })
        );
    }

    /// VTE keeps its search anchor/selection across regex changes. Unified
    /// counts from the oldest retained row, so a fresh query must clear that
    /// state and wrap once from the live cursor at the bottom. This display-
    /// backed regression exercises the real native cursor rather than the
    /// compressed model above.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn unified_vte_fresh_query_reaches_scrollback_before_a_prior_match() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        gtk::init().expect("gtk init");
        let terminal = vte4::Terminal::new();
        terminal.set_size(24, 4);
        terminal.set_scrollback_lines(256);
        let window = gtk::Window::new();
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed(b"bar-oldest\r\n");
        for index in 0..32 {
            terminal.feed(format!("filler-{index:02}\r\n").as_bytes());
        }
        terminal.feed(b"foo-latest\r\n");
        let context = gtk::glib::MainContext::default();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(100) {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }

        let foo = vte4::Regex::for_search("foo-latest", VTE_SEARCH_FLAGS).unwrap();
        terminal.unselect_all();
        terminal.search_set_regex(Some(&foo), 0);
        terminal.search_set_wrap_around(true);
        assert!(terminal.search_find_next());

        let bar = vte4::Regex::for_search("bar-oldest", VTE_SEARCH_FLAGS).unwrap();
        terminal.search_set_regex(None::<&vte4::Regex>, 0);
        terminal.unselect_all();
        terminal.search_set_regex(Some(&bar), 0);
        terminal.search_set_wrap_around(true);
        assert!(
            terminal.search_find_next(),
            "the fresh query must wrap from the bottom into retained scrollback"
        );
        let selected = terminal
            .text_selected(vte4::Format::Text)
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(selected, "bar-oldest");
        window.close();
        while context.iteration(false) {}
    }

    /// codex draws its inline UI at the bottom and inserts finished history
    /// above it through a scroll region (`CSI 1;Nr`, LF at the region bottom),
    /// which VTE pushes into scrollback, while its status line is repainted in
    /// place. The live Find count must be taken from what VTE holds, the same
    /// buffer its native steps walk, not from a replay of the raw bytes.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn a_live_find_counts_what_the_live_vte_steps_through() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        const ROWS: usize = 40;
        const HISTORY_BOTTOM: usize = 30;
        const INSERTED: usize = 150;

        // A synthetic codex insert_history stream: 40x120, the inline
        // viewport on rows 31-40, one history line per turn.
        let mut stream = Vec::new();
        stream.extend_from_slice(b"\x1b[2J\x1b[H");
        for turn in 0..INSERTED {
            stream.extend_from_slice(
                format!(
                    "\x1b[1;{HISTORY_BOTTOM}r\x1b[{HISTORY_BOTTOM};1H\r\nhistory line {turn:04}\x1b[r"
                )
                .as_bytes(),
            );
            stream.extend_from_slice(
                format!(
                    "\x1b[{};1H\x1b[J\u{2022} Working ({turn}s)\x1b[{ROWS};1H\u{203a} Ask codex",
                    HISTORY_BOTTOM + 1
                )
                .as_bytes(),
            );
        }

        gtk::init().expect("gtk init");
        let context = gtk::glib::MainContext::default();
        let settle = || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(150) {
                while context.iteration(false) {}
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        // Each native count runs on its own freshly fed terminal: with no
        // selection VTE starts searching from where the view is, and a
        // finished count leaves the view on its oldest match.
        let fed_terminal = || {
            let terminal = vte4::Terminal::new();
            terminal.set_size(120, ROWS as i64);
            terminal.set_scrollback_lines(1_000);
            let window = gtk::Window::new();
            window.set_child(Some(&terminal));
            window.present();
            terminal.feed(&stream);
            settle();
            (window, terminal)
        };

        // The count's text and anchor, taken the way the live pass does.
        let counted_text = |terminal: &vte4::Terminal, origin: Option<i64>, pattern: &str| {
            let adjustment = terminal.vadjustment().expect("a scrollable VTE");
            let (view_row, from_row) = super::live_search_rows(
                adjustment.lower(),
                adjustment.upper(),
                adjustment.page_size(),
                origin,
            );
            let regex = regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .unwrap();
            let anchor = super::LiveAnchor {
                view_row,
                from_row,
                skip: super::live_rows_skipped(terminal, &regex, view_row, from_row),
            };
            let text = super::live_vte_search_text(terminal, from_row)
                .expect("the live VTE writes its buffer");
            (anchor, text)
        };
        let (window, terminal) = fed_terminal();
        let (_, text) = counted_text(&terminal, None, "x");
        window.close();
        assert!(
            text.contains("history line 0149"),
            "the newest inserted history line is in the buffer"
        );
        assert!(
            text.contains("history line 0000"),
            "and the oldest, in scrollback"
        );

        // Step the way the product does: a fresh pass with no selection,
        // anchored before its first step, wrap off.
        let native_steps = |pattern: &str, direction: super::FindDirection| {
            let (window, terminal) = fed_terminal();
            let (anchor, _) = counted_text(&terminal, None, pattern);
            let regex = vte4::Regex::for_search(pattern, VTE_SEARCH_FLAGS).unwrap();
            terminal.search_set_regex(Some(&regex), 0);
            terminal.search_set_wrap_around(false);
            super::anchor_live_native_search(&terminal, direction, anchor);
            let mut steps = 0;
            while steps <= INSERTED + 1
                && match direction {
                    super::FindDirection::Next => terminal.search_find_next(),
                    super::FindDirection::Previous => terminal.search_find_previous(),
                }
            {
                steps += 1;
            }
            window.close();
            steps
        };
        let counted = |pattern: &str, haystack: &str| {
            let regex = regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .unwrap();
            super::bounded_match_count(&regex, haystack, super::FIND_MATCH_LIMIT).count
        };

        // "history line 0000" is only in scrollback, which Next could not
        // reach from the view's top before the anchor.
        for pattern in [
            "history line",
            "history line 0000",
            "history line 0140",
            "Working",
            "Ask codex",
        ] {
            for direction in [super::FindDirection::Next, super::FindDirection::Previous] {
                assert_eq!(
                    counted(pattern, &text),
                    native_steps(pattern, direction),
                    "{pattern:?} {direction:?}: the count must equal VTE's own steps"
                );
            }
        }
        assert_eq!(counted("history line", &text), INSERTED);
        assert_eq!(counted("Working", &text), 1);
        // What the ring fallback replay makes of the same bytes: the
        // repainted status line is counted once per repaint.
        let replayed = super::super::strip_ansi(&String::from_utf8_lossy(&stream));
        assert_ne!(counted("Working", &replayed), 1);

        window.close();
        while context.iteration(false) {}
    }

    /// `preserve_live_scrollback` keeps earlier commands' output above the
    /// running one in the live VTE. Their finished cards count it already, so
    /// the live pass counts from the command's own first row, and Next walks
    /// exactly that many — when the command is short enough that its view
    /// cannot start at that row, too.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn a_live_find_over_kept_scrollback_counts_only_the_running_command() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        gtk::init().expect("gtk init");
        let context = gtk::glib::MainContext::default();
        let settle = || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(100) {
                while context.iteration(false) {}
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let regex = regex::RegexBuilder::new("needle")
            .case_insensitive(true)
            .build()
            .unwrap();
        for new_lines in [3usize, 25] {
            let terminal = vte4::Terminal::new();
            terminal.set_size(80, 10);
            terminal.set_scrollback_lines(1_000);
            let window = gtk::Window::new();
            window.set_child(Some(&terminal));
            window.present();
            for index in 0..30 {
                terminal.feed(format!("needle old {index}\r\n").as_bytes());
            }
            settle();
            let origin = terminal.cursor_position().1;
            terminal.feed(b"$ run\r\n");
            for index in 0..new_lines {
                terminal.feed(format!("needle new {index}\r\n").as_bytes());
            }
            settle();

            let adjustment = terminal.vadjustment().expect("a scrollable VTE");
            let (view_row, from_row) = super::live_search_rows(
                adjustment.lower(),
                adjustment.upper(),
                adjustment.page_size(),
                Some(origin),
            );
            let text = super::live_vte_search_text(&terminal, from_row).expect("live text");
            let count = super::bounded_match_count(&regex, &text, super::FIND_MATCH_LIMIT).count;
            assert_eq!(count, new_lines, "{new_lines}: {text:?}");
            let anchor = super::LiveAnchor {
                view_row,
                from_row,
                skip: super::live_rows_skipped(&terminal, &regex, view_row, from_row),
            };
            assert_eq!(anchor.skip > 0, new_lines == 3, "{anchor:?}");

            let native = vte4::Regex::for_search("needle", VTE_SEARCH_FLAGS).unwrap();
            terminal.search_set_regex(Some(&native), 0);
            super::anchor_live_native_search(&terminal, super::FindDirection::Next, anchor);
            terminal.search_set_wrap_around(false);
            let mut steps = 0;
            while steps <= 100 && terminal.search_find_next() {
                steps += 1;
                if steps == 1 {
                    let selected = terminal.text_selected(vte4::Format::Text);
                    assert_eq!(
                        selected.as_deref(),
                        Some("needle"),
                        "{new_lines}: the first step lands on a match"
                    );
                }
            }
            assert_eq!(steps, count, "{new_lines}: Next walks what was counted");
            window.close();
            while context.iteration(false) {}
        }
    }

    /// A huge old scrollback must not consume the structured search budget
    /// before a visible hit, and unknown row projection uses the same
    /// viewport-forward native fallback with a single capped result.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn unified_bounded_and_native_fallback_prefer_visible_match_with_huge_old_scrollback() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        gtk::init().expect("gtk init");
        let terminal = vte4::Terminal::new();
        terminal.set_size(64, 4);
        terminal.set_scrollback_lines(80_000);
        let window = gtk::Window::new();
        window.set_child(Some(&terminal));
        window.present();

        let mut transcript = Vec::with_capacity(1_500_000);
        transcript.extend_from_slice(b"needle-old\r\n");
        for _ in 0..70_000 {
            transcript.extend_from_slice(b"filler-history-row\r\n");
        }
        transcript.extend_from_slice(b"needle-visible");
        terminal.feed(&transcript);
        let context = gtk::glib::MainContext::default();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(250) {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }

        let regex = vte4::Regex::for_search("needle-(?:old|visible)", VTE_SEARCH_FLAGS).unwrap();
        terminal.unselect_all();
        terminal.search_set_regex(Some(&regex), 0);
        let mut bounded_surface = surface(1, false);
        bounded_surface.is_live = true;
        bounded_surface.block_id = 0;
        let Some(NativeCursorAction::Step { wrap_once }) =
            native_cursor_action(&bounded_surface, 0, FindDirection::Next)
        else {
            panic!("the first bounded native action must step")
        };
        assert!(!wrap_once);
        terminal.search_set_wrap_around(wrap_once);
        assert!(terminal.search_find_next());
        let selected = terminal
            .text_selected(vte4::Format::Text)
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(selected, "needle-visible");

        assert!(focus_one_native_forward_match(&terminal, &regex));
        let selected = terminal
            .text_selected(vte4::Format::Text)
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(selected, "needle-visible");
        window.close();
        while context.iteration(false) {}
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn unified_complete_windows_step_visible_then_wrapped_history_on_real_vte() {
        use gtk::prelude::*;
        use relm4::gtk;
        use std::time::Duration;
        use vte4::TerminalExt;

        gtk::init().expect("gtk init");
        let terminal = vte4::Terminal::new();
        terminal.set_size(32, 4);
        terminal.set_scrollback_lines(256);
        let window = gtk::Window::new();
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed(b"needle-old\r\n");
        for _ in 0..32 {
            terminal.feed(b"filler\r\n");
        }
        terminal.feed(b"needle-visible");
        let context = gtk::glib::MainContext::default();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(100) {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }

        let regex = vte4::Regex::for_search("needle-(?:old|visible)", VTE_SEARCH_FLAGS).unwrap();
        terminal.unselect_all();
        terminal.search_set_regex(Some(&regex), 0);
        let mut surface = surface(2, true);
        surface.is_live = true;
        surface.block_id = 0;
        surface.wrap_before = Some(1);

        for (occurrence, expected, expected_wrap) in
            [(0, "needle-visible", false), (1, "needle-old", true)]
        {
            let Some(NativeCursorAction::Step { wrap_once }) =
                native_cursor_action(&surface, occurrence, FindDirection::Next)
            else {
                panic!("native occurrence {occurrence} must step")
            };
            assert_eq!(wrap_once, expected_wrap);
            terminal.search_set_wrap_around(wrap_once);
            assert!(terminal.search_find_next());
            let selected = terminal
                .text_selected(vte4::Format::Text)
                .map(|text| text.to_string())
                .unwrap_or_default();
            assert_eq!(selected, expected);
            surface.vte_cursor = Some(occurrence);
        }
        window.close();
        while context.iteration(false) {}
    }

    #[test]
    fn unknown_duration_does_not_match_duration_filters() {
        let filters = BlockFilters {
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };
        assert!(has_metadata_filters(&filters));
        assert!(has_metadata_filters(&BlockFilters {
            background_only: true,
            ..Default::default()
        }));
        assert!(has_metadata_filters(&BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        }));
        assert!(!has_metadata_filters(&BlockFilters::default()));
        assert!(!duration_matches(None, &filters));
    }

    #[test]
    fn duration_boundaries_are_inclusive() {
        let filters = BlockFilters {
            duration: crate::duration_filter::DurationFilter::parse("500ms..1.5s"),
            ..Default::default()
        };
        assert!(duration_matches(Some(500), &filters));
        assert!(duration_matches(Some(1_500), &filters));
        assert!(!duration_matches(Some(499), &filters));
        assert!(!duration_matches(Some(1_501), &filters));
    }

    #[test]
    fn directory_filters_use_each_foreground_record_before_limiting_hits() {
        let make = |id, path: Option<&str>, code, ms| {
            let mut item = metadata_record(id, "needle".into(), Some(code));
            item.cwd = path.map(str::to_owned);
            item.duration_ms = Some(ms);
            item
        };
        let path = Some("/archive/Beam Project/deep/folder/src");
        let mut background = make(3, path, 1, 900);
        background.is_background = true;
        let records = [
            make(1, Some("/archive/beam Project"), 1, 900),
            make(2, None, 1, 900),
            background,
            make(4, path, 0, 900),
            make(5, path, 1, 10),
            make(6, path, 1, 900),
            make(7, path, 1, 900),
        ];
        let retained = || {
            records.iter().map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
        };
        let filters = BlockFilters {
            directory: crate::directory_filter::DirectoryFilter::parse("Beam Project"),
            ..Default::default()
        };
        assert!(has_metadata_filters(&filters));
        assert_eq!(matching_record_ids(retained(), "", &filters), [4, 5, 6, 7]);
        // A path match alone does not create command or output text hits.
        assert!(matching_record_ids(retained(), "Beam", &filters).is_empty());
        let filters = BlockFilters {
            bookmarked_only: true,
            exit_codes: crate::exit_code::ExitCodes::parse("1"),
            duration: crate::duration_filter::DurationFilter::parse("500ms.."),
            ..filters
        };
        let mut bookmarks = HashSet::from([1, 2, 3, 4, 5]);
        let scope = CrossBlockSearchScope::All;
        assert_eq!(
            bookmarked_empty_reason(retained(), &bookmarks, scope, &filters, ""),
            Some(BookmarkedEmptyReason::MetadataMismatch)
        );
        bookmarks.insert(7);
        assert_eq!(
            matching_record_ids_with_bookmarks(retained(), "needle", &filters, &bookmarks),
            [7]
        );
        let hits = metadata_filter_hits_with_bookmarks(retained(), scope, 1, &filters, &bookmarks);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].block_id, 7);
        assert_eq!(hits[0].cwd.as_deref(), path);
    }

    #[test]
    fn directory_scan_charges_excluded_paths_and_shares_matching_paths() {
        let block = |id, path| {
            serde_json::from_value::<BlockData>(serde_json::json!({
                "id":id, "prompt":"", "cmd":"needle", "cwd":path,
                "output":"needle\nneedle", "estimated_height":20, "line_count":2
            }))
            .unwrap()
        };
        let excluded = block(1, "/x".repeat(50));
        let target = block(2, "/work/project".to_owned());
        let records = [
            BackendRecordRef::Block(&excluded),
            BackendRecordRef::Block(&target),
        ];
        let filters = BlockFilters {
            directory: crate::directory_filter::DirectoryFilter::parse("project"),
            ..Default::default()
        };
        let budget = |remaining_bytes| FindScanBudget {
            remaining_bytes,
            time_limit: Duration::MAX,
            ..FindScanBudget::for_cross_block()
        };
        let bookmarks = HashSet::new();
        let scope = CrossBlockSearchScope::All;
        let (hits, resume) = metadata_filter_hits_with_budget(
            records,
            scope,
            1,
            &filters,
            &bookmarks,
            &mut budget(32),
            None,
        );
        assert!(hits.is_empty());
        assert_eq!(resume.unwrap().record_index, 1);
        let re = regex::Regex::new("needle").unwrap();
        let query = || PatternSearchQuery {
            re: &re,
            options: CrossBlockSearchOptions::default(),
            scope,
            max_hits: 3,
            filters: &filters,
            bookmarks: &bookmarks,
        };
        let (hits, resume) =
            pattern_search_hits_with_budget(records, query(), &mut budget(32), None);
        assert!(hits.is_empty());
        assert_eq!(resume.as_ref().unwrap().record_index, 1);
        let (hits, end) =
            pattern_search_hits_with_budget(records, query(), &mut budget(64), resume.as_ref());
        assert!(end.is_none());
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].cwd.as_deref(), Some("/work/project"));
        assert!(hits.iter().all(|hit| hit.block_id == 2
            && std::sync::Arc::ptr_eq(hits[0].cwd.as_ref().unwrap(), hit.cwd.as_ref().unwrap())));
    }

    #[test]
    fn duration_filters_use_authoritative_timing_before_the_result_limit() {
        use super::super::CompletionProvenance;
        let make = |id, provenance, started, duration| {
            let mut item = metadata_record(id, "needle".to_owned(), Some(7));
            item.completion_provenance = provenance;
            item.start_mark_seen = started;
            item.duration_ms = duration;
            item
        };
        let records = [
            make(1, CompletionProvenance::BoundaryInferred, true, Some(1_250)),
            make(2, CompletionProvenance::ShellReported, false, Some(1_250)),
            make(3, CompletionProvenance::ShellReported, true, None),
            make(4, CompletionProvenance::ShellReported, true, Some(999)),
            make(
                5,
                CompletionProvenance::JournalRecovered,
                false,
                Some(1_500),
            ),
            make(6, CompletionProvenance::ShellReported, true, Some(1_000)),
        ];
        let retained = || {
            records.iter().map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
        };
        let filters = BlockFilters {
            duration: crate::duration_filter::DurationFilter::parse("..1.5s"),
            slow_only: true,
            slow_threshold_ms: 1_000,
            exit_codes: crate::exit_code::ExitCodes::parse("7"),
            ..Default::default()
        };
        assert_eq!(matching_record_ids(retained(), "needle", &filters), [5, 6]);
        let hits = metadata_filter_hits(retained(), CrossBlockSearchScope::Command, 1, &filters);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].block_id, hits[0].duration_ms), (5, Some(1_500)));
        let unfiltered = metadata_filter_hits(
            retained(),
            CrossBlockSearchScope::Command,
            6,
            &BlockFilters::default(),
        );
        assert_eq!(unfiltered.len(), 6);
        assert!(unfiltered[..3].iter().all(|hit| hit.duration_ms.is_none()));
        let zero = BlockFilters {
            duration: crate::duration_filter::DurationFilter::parse("..0"),
            ..Default::default()
        };
        assert!(!duration_matches(None, &zero));
        assert!(duration_matches(Some(0), &zero));
    }

    #[test]
    fn duration_is_irrelevant_without_duration_predicates() {
        assert!(duration_matches(None, &BlockFilters::default()));
    }

    #[test]
    fn background_classification_is_backend_neutral_and_ignores_raw_failure_status() {
        let block = BlockData {
            id: 1,
            prompt: String::new(),
            cmd: " \t".to_string(),
            cmd_markup: None,
            output: "block background".to_string(),
            exit_code: Some(7),
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::Unknown.into(),
            start_mark_seen: false,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(2_000),
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let metadata = CompletedCommandRecord {
            id: 2,
            // Metadata's explicit bit is authoritative even for a defensive
            // contradictory fixture; search must not relabel it from text.
            cmd: "legacy payload".to_string(),
            exit_code: Some(9),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(2_000),
            cwd: None,
            is_background: true,
            completion_provenance: super::super::CompletionProvenance::Unknown,
            command_source: super::super::CommandTextSource::Screen,
            start_mark_seen: false,
        };
        let records = [
            BackendRecordRef::Block(&block),
            BackendRecordRef::Metadata {
                record: &metadata,
                snapshot: None,
            },
        ];
        let background = BlockFilters {
            background_only: true,
            ..Default::default()
        };
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        let exact = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("7"),
            ..Default::default()
        };
        let slow_background = BlockFilters {
            slow_only: true,
            slow_threshold_ms: 1_000,
            background_only: true,
            ..Default::default()
        };
        let bounded_background = BlockFilters {
            duration: crate::duration_filter::DurationFilter::parse("1..3s"),
            background_only: true,
            ..Default::default()
        };

        for record in records {
            assert!(record.is_background());
            assert_eq!(record.command(), "");
            assert_eq!(record.exit_code(), None);
            assert_eq!(record.duration_ms(), None);
            assert!(record_matches_filters(record, &background));
            assert!(!record_matches_filters(record, &failed));
            assert!(!record_matches_filters(record, &exact));
            assert!(!record_matches_filters(record, &slow_background));
            assert!(!record_matches_filters(record, &bounded_background));
        }

        let retained = ZoneOutputSnapshot {
            plain: "\nactual background output".to_string(),
            truncated: false,
        };
        let metadata_record = || {
            [BackendRecordRef::Metadata {
                record: &metadata,
                snapshot: Some(&retained),
            }]
        };
        assert!(metadata_filter_hits(
            metadata_record(),
            CrossBlockSearchScope::Command,
            1,
            &background,
        )
        .is_empty());
        let hits = metadata_filter_hits(
            metadata_record(),
            CrossBlockSearchScope::All,
            1,
            &background,
        );
        assert_eq!(hits.len(), 1);
        assert!(hits[0].is_output);
        assert_eq!(hits[0].line_text, "actual background output");
        assert_eq!(hits[0].cmd_preview, "");
        assert_eq!(hits[0].exit_code, None);
        assert_eq!(hits[0].duration_ms, None);
    }

    #[test]
    fn explicit_foreground_metadata_identity_survives_an_empty_legacy_command() {
        let metadata = CompletedCommandRecord {
            id: 8,
            // The explicit Unified identity is authoritative in this direction
            // too: missing legacy command text must not erase a real lifecycle.
            cmd: String::new(),
            exit_code: Some(7),
            start_time_ms: Some(10),
            end_time_ms: Some(2_010),
            duration_ms: Some(2_000),
            cwd: Some("/srv/legacy".to_string()),
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained = ZoneOutputSnapshot {
            plain: "\nlegacy foreground output".to_string(),
            truncated: false,
        };
        let record = BackendRecordRef::Metadata {
            record: &metadata,
            snapshot: Some(&retained),
        };
        let background = BlockFilters {
            background_only: true,
            ..Default::default()
        };
        let exact = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("7"),
            ..Default::default()
        };
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        let slow = BlockFilters {
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };

        assert!(!record.is_background());
        assert_eq!(record.command(), "");
        assert_eq!(record.exit_code(), Some(7));
        assert_eq!(record.duration_ms(), Some(2_000));
        assert!(!record_matches_filters(record, &background));
        assert!(record_matches_filters(record, &exact));
        assert!(record_matches_filters(record, &failed));
        assert!(record_matches_filters(record, &slow));

        assert!(
            metadata_filter_hits([record], CrossBlockSearchScope::Command, 1, &failed,).is_empty()
        );
        for scope in [CrossBlockSearchScope::All, CrossBlockSearchScope::Output] {
            let hits = metadata_filter_hits([record], scope, 1, &failed);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].block_id, 8);
            assert!(hits[0].is_output);
            assert_eq!(hits[0].line_no, 2);
            assert_eq!(hits[0].line_text, "legacy foreground output");
            assert_eq!(hits[0].cmd_preview, "");
            assert_eq!(hits[0].exit_code, Some(7));
            assert_eq!(hits[0].duration_ms, Some(2_000));
            assert_eq!(hits[0].cwd.as_deref(), Some("/srv/legacy"));
        }
    }

    #[test]
    fn metadata_command_hits_never_resolve_unneeded_output() {
        for scope in [CrossBlockSearchScope::Command, CrossBlockSearchScope::All] {
            assert_eq!(
                metadata_filter_line(
                    "\u{2003}\n命令 🙂",
                    || panic!("output must stay unobserved"),
                    scope
                ),
                Some((false, 2, "命令 🙂")),
            );
        }
        assert_eq!(
            metadata_filter_line(
                " \t\n",
                || panic!("Command scope never reads output"),
                CrossBlockSearchScope::Command
            ),
            None,
        );
    }

    #[test]
    fn metadata_output_fallback_retains_lines_unicode_and_missing_text() {
        for scope in [CrossBlockSearchScope::All, CrossBlockSearchScope::Output] {
            assert_eq!(
                metadata_filter_line(" \t\n", || Some("\r\n\u{2003}\n输出 🙂\nnext"), scope),
                Some((true, 3, "输出 🙂")),
            );
            for output in [None, Some(""), Some(" \t\r\n\u{2003}")] {
                assert_eq!(metadata_filter_line("", || output, scope), None);
            }
        }
        assert_eq!(
            metadata_filter_line("command", || Some("output"), CrossBlockSearchScope::Output),
            Some((true, 1, "output")),
        );
    }

    #[test]
    fn metadata_filters_return_stable_ids_and_unresolved_targets_fail_closed() {
        let metadata = [
            CompletedCommandRecord {
                id: 91,
                cmd: "false".to_string(),
                exit_code: Some(1),
                start_time_ms: None,
                end_time_ms: None,
                duration_ms: Some(50),
                cwd: None,
                is_background: false,
                completion_provenance: super::super::CompletionProvenance::ShellReported,
                start_mark_seen: true,
                command_source: crate::block_view::CommandTextSource::Screen,
            },
            CompletedCommandRecord {
                id: 7,
                cmd: "sleep 2".to_string(),
                exit_code: Some(0),
                start_time_ms: None,
                end_time_ms: None,
                duration_ms: Some(2_000),
                cwd: None,
                is_background: false,
                completion_provenance: super::super::CompletionProvenance::ShellReported,
                start_mark_seen: true,
                command_source: crate::block_view::CommandTextSource::Screen,
            },
        ];
        let records = || {
            metadata.iter().map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
        };
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        let slow = BlockFilters {
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };

        assert_eq!(matching_record_ids(records(), "", &failed), [91]);
        assert_eq!(matching_record_ids(records(), "", &slow), [7]);
        assert_eq!(
            unresolved_record_target_result(records(), 91),
            RecordNavigationResult::LocationUnavailable
        );
        assert_eq!(
            unresolved_record_target_result(records(), 999),
            RecordNavigationResult::NoMatchingRecord
        );
    }

    #[test]
    fn cross_block_metadata_filters_compose_before_the_result_cap() {
        let record = |id, exit_code, duration_ms| CompletedCommandRecord {
            id,
            cmd: "needle".to_string(),
            exit_code,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms,
            cwd: Some("/tmp".to_string()),
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let metadata = [
            record(1, Some(0), Some(2_000)),
            record(2, Some(7), Some(20)),
            record(3, Some(9), Some(2_000)),
        ];
        let filters = BlockFilters {
            failed_only: true,
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };

        let records = || {
            metadata.iter().map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
        };
        let hits = metadata_filter_hits(records(), CrossBlockSearchScope::All, 1, &filters);
        assert_eq!(
            hits.iter().map(|hit| hit.block_id).collect::<Vec<_>>(),
            [3],
            "ineligible records cannot spend a one-hit search budget"
        );
        let hit = &hits[0];
        assert_eq!(hit.block_id, 3);
        assert_eq!(hit.line_text, "needle");
        assert_eq!(hit.exit_code, Some(9));
        assert_eq!(hit.duration_ms, Some(2_000));
        assert_eq!(hit.cwd.as_deref(), Some("/tmp"));
        assert!(
            metadata_filter_hits(records(), CrossBlockSearchScope::Output, 1, &filters).is_empty()
        );
    }

    #[test]
    fn bookmarked_filter_is_backend_neutral_and_composes_before_scope_and_cap() {
        let block = BlockData {
            id: 1,
            prompt: String::new(),
            cmd: "needle block".to_string(),
            cmd_markup: None,
            output: "block output".to_string(),
            exit_code: Some(7),
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(2_000),
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let metadata = CompletedCommandRecord {
            id: 2,
            cmd: "needle unified".to_string(),
            exit_code: Some(9),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(3_000),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let background = BlockData {
            id: 3,
            prompt: String::new(),
            cmd: String::new(),
            cmd_markup: None,
            output: "background needle".to_string(),
            exit_code: None,
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::Unknown.into(),
            start_mark_seen: false,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let records = || {
            [
                BackendRecordRef::Block(&block),
                BackendRecordRef::Metadata {
                    record: &metadata,
                    snapshot: None,
                },
                BackendRecordRef::Block(&background),
            ]
        };
        let bookmarks = HashSet::from([2, 3]);
        let failed_slow = BlockFilters {
            bookmarked_only: true,
            failed_only: true,
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };

        let empty_hits = metadata_filter_hits_with_bookmarks(
            records(),
            CrossBlockSearchScope::All,
            1,
            &failed_slow,
            &bookmarks,
        );
        assert_eq!(
            empty_hits
                .iter()
                .map(|hit| hit.block_id)
                .collect::<Vec<_>>(),
            [2]
        );
        assert_eq!(
            matching_record_ids_with_bookmarks(records(), "needle", &failed_slow, &bookmarks),
            [2],
            "the same AND filter applies to non-empty queries"
        );

        // Both foreground commands are now bookmarked. Their status must
        // still be checked before the first row consumes the one-hit cap.
        let exact = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("9"),
            ..failed_slow.clone()
        };
        let hits = metadata_filter_hits_with_bookmarks(
            records(),
            CrossBlockSearchScope::Command,
            1,
            &exact,
            &HashSet::from([1, 2, 3]),
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].block_id, 2);

        let multiple = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("0,8-10"),
            ..failed_slow.clone()
        };
        let all_marked = HashSet::from([1, 2, 3]);
        assert_eq!(
            matching_record_ids_with_bookmarks(records(), "needle", &multiple, &all_marked),
            [2]
        );

        let bookmarked_background = BlockFilters {
            bookmarked_only: true,
            background_only: true,
            ..Default::default()
        };
        let output_hits = metadata_filter_hits_with_bookmarks(
            records(),
            CrossBlockSearchScope::Output,
            1,
            &bookmarked_background,
            &bookmarks,
        );
        assert_eq!(
            output_hits
                .iter()
                .map(|hit| hit.block_id)
                .collect::<Vec<_>>(),
            [3]
        );
        assert!(metadata_filter_hits_with_bookmarks(
            records(),
            CrossBlockSearchScope::Command,
            10,
            &bookmarked_background,
            &bookmarks,
        )
        .is_empty());

        assert_eq!(
            bookmarked_empty_reason(
                records(),
                &HashSet::new(),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "",
            ),
            Some(BookmarkedEmptyReason::NoRetainedBookmarks)
        );
        assert_eq!(
            bookmarked_empty_reason(
                records(),
                &HashSet::from([2]),
                CrossBlockSearchScope::All,
                &bookmarked_background,
                "",
            ),
            Some(BookmarkedEmptyReason::MetadataMismatch)
        );
        assert_eq!(
            bookmarked_empty_reason(
                records(),
                &HashSet::from([2]),
                CrossBlockSearchScope::Output,
                &failed_slow,
                "",
            ),
            Some(BookmarkedEmptyReason::NoRetainedTextInScope)
        );
        assert_eq!(
            bookmarked_empty_reason(
                records(),
                &HashSet::from([2]),
                CrossBlockSearchScope::Command,
                &failed_slow,
                "absent",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch)
        );
        assert_eq!(
            BookmarkedEmptyReason::NoRetainedBookmarks.status(),
            "No bookmarked blocks in retained history."
        );
        assert_eq!(
            BookmarkedEmptyReason::MetadataMismatch.status(),
            "No bookmarked blocks match all selected filters."
        );
        assert_eq!(
            BookmarkedEmptyReason::NoRetainedTextInScope.status(),
            "No bookmarked blocks with retained text in this scope."
        );
        assert_eq!(
            BookmarkedEmptyReason::QueryMismatch.status(),
            "No matches in bookmarked blocks."
        );
    }

    /// Empty Bookmarked query with an eligible scoped record is a browser, not
    /// a miss — the caller only uses this helper after zero hits, so this
    /// branch must stay `None` rather than inventing QueryMismatch copy.
    #[test]
    fn bookmarked_empty_reason_stays_none_for_empty_query_with_scoped_text() {
        let record = CompletedCommandRecord {
            id: 2,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let records = [BackendRecordRef::Metadata {
            record: &record,
            snapshot: None,
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([2]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "",
            ),
            None,
            "eligible scoped text with an empty query is a browser, not a miss"
        );
    }

    /// Empty query under Command/Output with stale extras beside a live
    /// scoped bookmark stays a browser (`None`) — never invent QueryMismatch
    /// or collapse to NoRetainedBookmarks (All-scope empty-query already pinned).
    #[test]
    fn bookmarked_empty_reason_stays_none_for_empty_query_under_command_and_output_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        assert_eq!(
            bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::Command, &filters, "",),
            None,
            "stale extras must not turn an empty Command-scope query into a miss"
        );
        assert_eq!(
            bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::Output, &filters, "",),
            None,
            "stale extras must not turn an empty Output-scope query into a miss"
        );
    }

    /// Empty query under All with stale extras beside a live scoped bookmark
    /// stays a browser (`None`) — never invent QueryMismatch or collapse to
    /// NoRetainedBookmarks (Command/Output empty+stale already pinned).
    #[test]
    fn bookmarked_empty_reason_stays_none_for_empty_query_under_all_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        assert_eq!(
            bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::All, &filters, "",),
            None,
            "stale extras must not turn an empty All-scope query into a miss"
        );
    }

    /// Whitespace-only query under Command/Output with stale extras beside a
    /// live scoped bookmark is still a miss (`QueryMismatch`) — `is_empty` is
    /// false for `" \t "`, so this must not collapse to the empty-query browser
    /// (`None`) or to NoRetainedBookmarks.
    #[test]
    fn bookmarked_empty_reason_keeps_whitespace_query_mismatch_under_command_and_output_with_stale()
    {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &ids,
                CrossBlockSearchScope::Command,
                &filters,
                " \t ",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "whitespace-only Command-scope query must stay a mismatch beside stale"
        );
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &ids,
                CrossBlockSearchScope::Output,
                &filters,
                " \t ",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "whitespace-only Output-scope query must stay a mismatch beside stale"
        );
    }

    /// Whitespace-only query under All with stale extras beside a live scoped
    /// bookmark is still a miss (`QueryMismatch`) — `is_empty` is false for
    /// `" \t "`, so this must not collapse to the empty-query browser (`None`)
    /// or to NoRetainedBookmarks (Command/Output whitespace+stale already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_whitespace_query_mismatch_under_all_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        assert_eq!(
            bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::All, &filters, " \t ",),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "whitespace-only All-scope query must stay a mismatch beside stale"
        );
    }

    /// NBSP / ZWSP-only queries are non-empty (`is_empty` is false) but match
    /// no retained scoped text — still `QueryMismatch` under Command/Output
    /// with stale extras, never the empty-query browser or NoRetainedBookmarks
    /// (ASCII whitespace `" \t "` already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_nbsp_zwsp_query_mismatch_under_command_and_output_with_stale()
    {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{00a0}", "\u{200b}"] {
            assert_eq!(
                bookmarked_empty_reason(
                    records,
                    &ids,
                    CrossBlockSearchScope::Command,
                    &filters,
                    query,
                ),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} Command-scope must stay a mismatch beside stale"
            );
            assert_eq!(
                bookmarked_empty_reason(
                    records,
                    &ids,
                    CrossBlockSearchScope::Output,
                    &filters,
                    query,
                ),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} Output-scope must stay a mismatch beside stale"
            );
        }
    }

    /// Word-joiner / figure-space / soft-hyphen / bidi-embedding-only queries
    /// are non-empty but match no retained scoped text — still `QueryMismatch`
    /// under Command/Output with stale extras (NBSP/ZWSP already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_wj_figure_bidi_query_mismatch_under_command_and_output_with_stale(
    ) {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{2060}", "\u{2007}", "\u{00ad}", "\u{202a}", "\u{202e}"] {
            assert_eq!(
                bookmarked_empty_reason(
                    records,
                    &ids,
                    CrossBlockSearchScope::Command,
                    &filters,
                    query,
                ),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} Command-scope must stay a mismatch beside stale"
            );
            assert_eq!(
                bookmarked_empty_reason(
                    records,
                    &ids,
                    CrossBlockSearchScope::Output,
                    &filters,
                    query,
                ),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} Output-scope must stay a mismatch beside stale"
            );
        }
    }

    /// NBSP / ZWSP-only queries under All with stale extras beside a live
    /// scoped bookmark stay `QueryMismatch` — same non-empty miss contract as
    /// Command/Output (ASCII whitespace All already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_nbsp_zwsp_query_mismatch_under_all_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{00a0}", "\u{200b}"] {
            assert_eq!(
                bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::All, &filters, query,),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} All-scope must stay a mismatch beside stale"
            );
        }
    }

    /// Word-joiner / figure-space / soft-hyphen / bidi-embedding-only queries
    /// under All with stale extras stay `QueryMismatch` beside NBSP/ZWSP.
    #[test]
    fn bookmarked_empty_reason_keeps_wj_figure_bidi_query_mismatch_under_all_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{2060}", "\u{2007}", "\u{00ad}", "\u{202a}", "\u{202e}"] {
            assert_eq!(
                bookmarked_empty_reason(records, &ids, CrossBlockSearchScope::All, &filters, query,),
                Some(BookmarkedEmptyReason::QueryMismatch),
                "{query:?} All-scope must stay a mismatch beside stale"
            );
        }
    }

    /// ZWNJ / ZWJ / LRM / RLM / ALM-only queries are non-empty but match no
    /// retained scoped text — still `QueryMismatch` under Command/Output/All
    /// with stale extras (WJ/figure/bidi already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_zwnj_zwj_marks_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{200c}", "\u{200d}", "\u{200e}", "\u{200f}", "\u{061c}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Hangul filler / Braille blank / ideographic / Ogham-space-only queries
    /// are non-empty but match no retained scoped text — still `QueryMismatch`
    /// under Command/Output/All with stale extras (marks/WJ already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_hangul_braille_ideo_ogham_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{115f}", "\u{3164}", "\u{2800}", "\u{3000}", "\u{1680}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Mongolian FVS/MVS / VS / Khmer inherent / CGJ-only queries are non-empty
    /// but match no retained scoped text — still `QueryMismatch` under
    /// Command/Output/All with stale extras (Hangul/ideo/Ogham already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_fvs_mvs_vs_khmer_cgj_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{180b}", "\u{180e}", "\u{fe00}", "\u{17b4}", "\u{034f}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Closer mid-range VS / Mongolian Todo soft-hyphen-only queries are
    /// non-empty but match no retained scoped text — still `QueryMismatch`
    /// under Command/Output/All with stale extras (FVS/Khmer already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_fe03_todo_soft_hyphen_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{fe03}", "\u{fe0b}", "\u{1806}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Inner mid-range VS / Mongolian syllable-boundary-only queries are
    /// non-empty but match no retained scoped text — still `QueryMismatch`
    /// under Command/Output/All with stale extras (FE03/Todo already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_fe04_syllable_boundary_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{fe04}", "\u{fe0a}", "\u{1807}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Nesting mid-range VS / Mongolian Manchu-comma-only queries are
    /// non-empty but match no retained scoped text — still `QueryMismatch`
    /// under Command/Output/All with stale extras (FE04/syllable already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_fe05_manchu_comma_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{fe05}", "\u{fe09}", "\u{1808}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_fe06_manchu_full_stop_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{fe06}", "\u{fe08}", "\u{1809}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_fe07_birga_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{fe07}", "\u{1800}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_1801_ellipsis_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{1801}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_1802_comma_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{1802}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }
    #[test]
    fn bookmarked_empty_reason_keeps_1803_full_stop_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{1803}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_1804_colon_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{1804}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    #[test]
    fn bookmarked_empty_reason_keeps_1805_four_dots_query_mismatch_with_stale() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        for query in ["\u{1805}"] {
            for scope in [
                CrossBlockSearchScope::Command,
                CrossBlockSearchScope::Output,
                CrossBlockSearchScope::All,
            ] {
                assert_eq!(
                    bookmarked_empty_reason(records, &ids, scope, &filters, query),
                    Some(BookmarkedEmptyReason::QueryMismatch),
                    "{query:?} {scope:?} must stay a mismatch beside stale"
                );
            }
        }
    }

    /// Bookmark ids that survived from a previous retention window but are
    /// absent from the current records list are missing retained identity, not
    /// a metadata or query miss.
    #[test]
    fn bookmarked_empty_reason_treats_stale_bookmark_ids_as_no_retained() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: None,
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([99]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "",
            ),
            Some(BookmarkedEmptyReason::NoRetainedBookmarks)
        );
    }

    /// Stale ids beside a live bookmark must not collapse the empty-reason to
    /// NoRetainedBookmarks — continue/rebuild status still keys off the live
    /// retained identity (empty query stays a browser).
    #[test]
    fn bookmarked_empty_reason_ignores_stale_ids_when_a_live_bookmark_remains() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: None,
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99, 100]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "",
            ),
            None,
            "live bookmark + scoped text with empty query stays a browser"
        );
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "nope",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "stale extras must not mask a live query miss"
        );
    }

    /// Stale ids beside a live bookmark that fails metadata filters must still
    /// surface MetadataMismatch — never collapse to NoRetainedBookmarks.
    #[test]
    fn bookmarked_empty_reason_keeps_metadata_mismatch_when_stale_ids_remain() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: None,
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99, 100]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    background_only: true,
                    ..Default::default()
                },
                "",
            ),
            Some(BookmarkedEmptyReason::MetadataMismatch),
            "stale extras must not mask a live metadata miss"
        );
    }

    /// Stale ids beside a live bookmark that has command text but no output
    /// must still surface NoRetainedTextInScope under Output scope — never
    /// collapse to NoRetainedBookmarks or invent QueryMismatch.
    #[test]
    fn bookmarked_empty_reason_keeps_no_retained_text_when_stale_ids_remain() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: None,
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99, 100]),
                CrossBlockSearchScope::Output,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "retained",
            ),
            Some(BookmarkedEmptyReason::NoRetainedTextInScope),
            "stale extras must not mask a live Output-scope text miss"
        );
    }

    /// Stale ids beside a live bookmark that has output but no meaningful
    /// command text must still surface NoRetainedTextInScope under Command
    /// scope — never collapse to NoRetainedBookmarks or invent QueryMismatch.
    #[test]
    fn bookmarked_empty_reason_keeps_command_scope_no_text_when_stale_ids_remain() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "   \n\t  ".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99, 100]),
                CrossBlockSearchScope::Command,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "noise",
            ),
            Some(BookmarkedEmptyReason::NoRetainedTextInScope),
            "stale extras must not mask a live Command-scope text miss"
        );
    }

    /// Stale ids beside a live bookmark that has neither meaningful command nor
    /// output must still surface NoRetainedTextInScope under All scope — never
    /// collapse to NoRetainedBookmarks or invent QueryMismatch.
    #[test]
    fn bookmarked_empty_reason_keeps_all_scope_no_text_when_stale_ids_remain() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "   \n\t  ".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let blank_output = ZoneOutputSnapshot {
            plain: " \n\t\n ".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&blank_output),
        }];
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &HashSet::from([1, 99, 100]),
                CrossBlockSearchScope::All,
                &BlockFilters {
                    bookmarked_only: true,
                    ..Default::default()
                },
                "noise",
            ),
            Some(BookmarkedEmptyReason::NoRetainedTextInScope),
            "stale extras must not mask a live All-scope text miss"
        );
    }

    /// Stale ids beside a live bookmark whose scoped text misses the query must
    /// still surface QueryMismatch under Command and Output scopes — never
    /// collapse to NoRetainedBookmarks (All-scope query miss already pinned).
    #[test]
    fn bookmarked_empty_reason_keeps_command_and_output_query_mismatch_when_stale_ids_remain() {
        let retained = CompletedCommandRecord {
            id: 1,
            cmd: "echo retained".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: Some(20),
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "noise line\n".to_string(),
            truncated: false,
        };
        let records = [BackendRecordRef::Metadata {
            record: &retained,
            snapshot: Some(&retained_output),
        }];
        let ids = HashSet::from([1, 99, 100]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..Default::default()
        };
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &ids,
                CrossBlockSearchScope::Command,
                &filters,
                "nope",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "stale extras must not mask a live Command-scope query miss"
        );
        assert_eq!(
            bookmarked_empty_reason(
                records,
                &ids,
                CrossBlockSearchScope::Output,
                &filters,
                "nope",
            ),
            Some(BookmarkedEmptyReason::QueryMismatch),
            "stale extras must not mask a live Output-scope query miss"
        );
    }

    #[test]
    fn background_filter_composes_before_cap_and_uses_only_real_scoped_text() {
        let record = |id, cmd: &str, duration_ms, is_background| CompletedCommandRecord {
            id,
            cmd: cmd.to_string(),
            exit_code: None,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms,
            cwd: None,
            is_background,
            completion_provenance: super::super::CompletionProvenance::Unknown,
            start_mark_seen: !is_background,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let metadata = [
            record(1, "foreground one", Some(2_000), false),
            record(2, "foreground two", Some(20), false),
            record(3, "", None, true),
            record(4, "", None, true),
        ];
        let foreground_output = ZoneOutputSnapshot {
            plain: "foreground output".to_string(),
            truncated: false,
        };
        let second_foreground_output = ZoneOutputSnapshot {
            plain: "second foreground output".to_string(),
            truncated: false,
        };
        let retained_output = ZoneOutputSnapshot {
            plain: "\nretained background".to_string(),
            truncated: false,
        };
        let records = || {
            [
                BackendRecordRef::Metadata {
                    record: &metadata[0],
                    snapshot: Some(&foreground_output),
                },
                BackendRecordRef::Metadata {
                    record: &metadata[1],
                    snapshot: Some(&second_foreground_output),
                },
                BackendRecordRef::Metadata {
                    record: &metadata[2],
                    snapshot: None,
                },
                BackendRecordRef::Metadata {
                    record: &metadata[3],
                    snapshot: Some(&retained_output),
                },
            ]
            .into_iter()
        };
        let filters = BlockFilters {
            background_only: true,
            ..Default::default()
        };

        for scope in [CrossBlockSearchScope::All, CrossBlockSearchScope::Output] {
            let hits = metadata_filter_hits(records(), scope, 1, &filters);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].block_id, 4);
            assert!(hits[0].is_output);
            assert_eq!(hits[0].line_no, 2);
            assert_eq!(hits[0].line_text, "retained background");
        }
        assert!(
            metadata_filter_hits(records(), CrossBlockSearchScope::Command, 10, &filters)
                .is_empty()
        );
        assert!(metadata_filter_hits(
            [BackendRecordRef::Metadata {
                record: &metadata[2],
                snapshot: None,
            }],
            CrossBlockSearchScope::All,
            10,
            &filters,
        )
        .is_empty());

        let block = BlockData {
            id: 5,
            prompt: String::new(),
            cmd: String::new(),
            cmd_markup: None,
            output: "retained block background".to_string(),
            exit_code: None,
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::Unknown.into(),
            start_mark_seen: false,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let block_record = || [BackendRecordRef::Block(&block)];
        let hits = metadata_filter_hits(block_record(), CrossBlockSearchScope::All, 1, &filters);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].is_output);
        assert_eq!(hits[0].line_text, "retained block background");
        let command_hits =
            metadata_filter_hits(block_record(), CrossBlockSearchScope::Command, 1, &filters);
        assert!(command_hits.is_empty());

        let background_and_slow = BlockFilters {
            background_only: true,
            slow_only: true,
            slow_threshold_ms: 1_000,
            ..Default::default()
        };
        assert!(metadata_filter_hits(
            block_record(),
            CrossBlockSearchScope::All,
            1,
            &background_and_slow,
        )
        .is_empty());
    }

    /// A retained snapshot makes a metadata record searchable by its output;
    /// budget eviction demotes the same record to command-only matching, and
    /// navigation falls back from the snapshot view to the honest notice.
    #[test]
    fn metadata_records_match_by_snapshot_output_until_it_is_evicted() {
        let record = |id: u64, cmd: &str| CompletedCommandRecord {
            id,
            cmd: cmd.to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let with_snapshot = record(1, "cargo test");
        let evicted = record(2, "rg needle src");
        let snapshot = ZoneOutputSnapshot {
            plain: "error: found needle in haystack".to_string(),
            truncated: false,
        };
        let records = || {
            [
                BackendRecordRef::Metadata {
                    record: &with_snapshot,
                    snapshot: Some(&snapshot),
                },
                BackendRecordRef::Metadata {
                    record: &evicted,
                    snapshot: None,
                },
            ]
            .into_iter()
        };

        assert_eq!(
            matching_record_ids(records(), "needle", &BlockFilters::default()),
            [1, 2],
            "id 1 matches by snapshot output, id 2 by command only"
        );
        assert_eq!(
            matching_record_ids(records(), "haystack", &BlockFilters::default()),
            [1],
            "the evicted record no longer matches by output content"
        );

        assert_eq!(
            unresolved_record_target_result(records(), 1),
            RecordNavigationResult::SnapshotView { record_id: 1 }
        );
        assert_eq!(
            unresolved_record_target_result(records(), 2),
            RecordNavigationResult::LocationUnavailable
        );
    }

    #[test]
    fn batched_jumpability_preserves_only_retained_snapshot_fallbacks() {
        let with_snapshot = CompletedCommandRecord {
            id: 1,
            cmd: "cargo test".to_string(),
            exit_code: Some(0),
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            start_mark_seen: true,
            command_source: crate::block_view::CommandTextSource::Screen,
        };
        let evicted = CompletedCommandRecord {
            id: 2,
            cmd: "rg needle src".to_string(),
            ..with_snapshot.clone()
        };
        let snapshot = ZoneOutputSnapshot {
            plain: "retained output".to_string(),
            truncated: false,
        };
        let records = [
            BackendRecordRef::Metadata {
                record: &with_snapshot,
                snapshot: Some(&snapshot),
            },
            BackendRecordRef::Metadata {
                record: &evicted,
                snapshot: None,
            },
        ];
        let candidates = HashSet::from([(1, false), (1, true), (2, true), (9, false)]);
        let mut jumpable = HashSet::new();

        add_snapshot_jump_fallbacks(records, &candidates, &mut jumpable);

        assert_eq!(jumpable, HashSet::from([(1, false), (1, true)]));
    }

    #[test]
    fn snapshot_view_truncation_note_states_the_per_zone_bound() {
        let view = RecordSnapshotView {
            cmd: "cat big.log".to_string(),
            exit_code: Some(0),
            duration_ms: None,
            is_background: false,
            output: "tail".to_string(),
            truncated: true,
        };
        assert_eq!(
            view.truncation_note().as_deref(),
            Some("Output truncated to the last 64 KiB.")
        );
        assert_eq!(
            RecordSnapshotView {
                truncated: false,
                ..view
            }
            .truncation_note(),
            None
        );
    }

    /// The snapshot view's header states the record's own outcome; an
    /// unreported status must never read as a success.
    #[test]
    fn snapshot_view_status_line_states_the_recorded_outcome() {
        let view = |exit_code, duration_ms, is_background| RecordSnapshotView {
            cmd: "cargo test".to_string(),
            exit_code,
            duration_ms,
            is_background,
            output: "ok".to_string(),
            truncated: false,
        };
        assert_eq!(
            view(Some(0), Some(1_500), false).status_line(),
            "Exit code 0 · 1.5s"
        );
        assert_eq!(
            view(None, None, false).status_line(),
            "Exit code unknown (the shell reported none)"
        );
        assert_eq!(
            view(None, Some(250), true).status_line(),
            "Background output · 250ms"
        );
    }

    #[test]
    fn outcome_filters_ignore_raw_status_on_background_output() {
        let exact = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("7"),
            ..Default::default()
        };
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };

        assert!(!outcome_matches_filters("", Some(7), &exact));
        assert!(!outcome_matches_filters("\t ", Some(7), &failed));
        assert!(outcome_matches_filters("false", Some(7), &exact));
        assert!(outcome_matches_filters("false", Some(7), &failed));
    }

    #[test]
    fn a_suspended_or_interrupted_command_is_not_in_the_failed_filter() {
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        let exact = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("148"),
            ..Default::default()
        };
        for code in [130, 141, 143, 148] {
            assert!(!outcome_matches_filters("codex", Some(code), &failed));
        }
        // The code itself is still searchable.
        assert!(outcome_matches_filters("codex", Some(148), &exact));
        assert!(outcome_matches_filters("codex", Some(1), &failed));
    }

    #[test]
    fn command_without_a_reported_status_matches_neither_exit_filter() {
        let exact_success = BlockFilters {
            exit_codes: crate::exit_code::ExitCodes::parse("0"),
            ..Default::default()
        };
        let failed = BlockFilters {
            failed_only: true,
            ..Default::default()
        };

        assert!(!outcome_matches_filters("cargo test", None, &exact_success));
        assert!(!outcome_matches_filters("cargo test", None, &failed));
    }

    #[test]
    fn snippet_passes_through_short_line() {
        assert_eq!(snippet("hello world"), "hello world");
    }

    #[test]
    fn snippet_truncates_long_line_with_ellipsis() {
        let long: String = "a".repeat(500);
        let out = snippet(&long);
        assert!(out.ends_with('…'));
        assert_eq!(out.chars().filter(|&c| c == 'a').count(), 240);
    }

    #[test]
    fn snippet_truncates_cjk_and_emoji_on_char_boundaries() {
        for line in [
            format!("a{}", "界".repeat(240)),
            format!("a{}", "🙂".repeat(240)),
        ] {
            let out = snippet(&line);
            assert!(out.ends_with('…'));
            assert_eq!(out.chars().count(), 241);
            assert_eq!(
                out.chars().take(240).collect::<String>(),
                line.chars().take(240).collect::<String>()
            );
        }
    }

    #[test]
    fn command_preview_bounds_long_first_line_before_hits_clone_it() {
        let command = format!("{}\nignored second line", "x".repeat(256 * 1024));
        let preview = command_preview(&command);

        assert_eq!(preview.chars().count(), 241);
        assert!(preview.ends_with('…'));
        assert!(!preview.contains("ignored second line"));
    }

    fn metadata_record(id: u64, cmd: String, exit_code: Option<i32>) -> CompletedCommandRecord {
        CompletedCommandRecord {
            id,
            cmd,
            exit_code,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            is_background: false,
            completion_provenance: super::super::CompletionProvenance::ShellReported,
            command_source: super::super::CommandTextSource::Screen,
            start_mark_seen: true,
        }
    }

    fn copy_hits(record: BackendRecordRef<'_>) -> Vec<super::CrossBlockHit> {
        copy_hits_from([record])
    }

    fn copy_hits_from<'a>(
        records: impl IntoIterator<Item = BackendRecordRef<'a>>,
    ) -> Vec<super::CrossBlockHit> {
        let re = regex::Regex::new("needle").unwrap();
        let (hits, resume) = pattern_search_hits_with_budget(
            records,
            PatternSearchQuery {
                re: &re,
                options: CrossBlockSearchOptions::default(),
                scope: CrossBlockSearchScope::All,
                max_hits: 500,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut FindScanBudget {
                time_limit: Duration::MAX,
                ..FindScanBudget::for_cross_block()
            },
            None,
        );
        assert!(resume.is_none());
        hits
    }

    #[test]
    fn matching_lines_copy_each_row_once_and_keep_repeated_rows_in_result_order() {
        use super::matching_lines_text;
        use crate::block_view::{BackendRecords, UnifiedZoneStore};
        let mut store = UnifiedZoneStore::new();
        let full_line = format!("\t{}needle needle  ", "界".repeat(300));
        store
            .records
            .push_back(metadata_record(8, "needle".into(), Some(0)));
        store
            .records
            .push_back(metadata_record(2, "other".into(), Some(1)));
        for (id, plain) in [
            (8, format!("ignored\r\n{full_line}\r\nneedle\r\n")),
            (2, "needle last".into()),
        ] {
            store.insert_snapshot(
                id,
                ZoneOutputSnapshot {
                    plain,
                    truncated: false,
                },
            );
        }
        let store = std::cell::RefCell::new(store);
        let hits = {
            let records = BackendRecords::Metadata(store.borrow());
            let hits = copy_hits_from(records.iter());
            assert_eq!(hits.len(), 4);
            assert_ne!(hits[1].line_text, full_line);
            assert_eq!(
                matching_lines_text(&records, &hits).unwrap(),
                format!("needle\n{full_line}\nneedle\nneedle last")
            );
            assert!(matching_lines_text(&records, &[]).is_err());
            let mut browse = hits.clone();
            browse[3].matched_line = None;
            assert!(matching_lines_text(&records, &browse).is_err());
            hits
        };
        // The first three matches are still available, but the full copy
        // cannot quietly omit the evicted snapshot or reuse its preview.
        store.borrow_mut().remove_snapshot(2);
        let copy = |rows: &[super::CrossBlockHit]| {
            matching_lines_text(&BackendRecords::Metadata(store.borrow()), rows)
        };
        assert!(copy(&hits[..3]).is_ok());
        assert_eq!(copy(&hits), Err(super::MATCH_CHANGED));
        store.borrow_mut().records.rotate_left(1);
        assert_eq!(copy(&hits[..1]), Err(super::MATCH_CHANGED));
    }

    #[test]
    fn matching_lines_count_utf8_and_separators_before_copying_and_never_cut_a_line() {
        use super::{matching_lines_text, MATCH_COPY_LIMIT};
        use crate::block_view::BackendRecords;
        let prefix = "needle界\nneedle";
        let at_limit = format!("{prefix}{}", "x".repeat(MATCH_COPY_LIMIT - prefix.len()));
        for (output, valid) in [
            (at_limit.clone(), true),
            (at_limit + "x", false),
            ("needle\nneedle\u{202e}unsafe".to_owned(), false),
            ("needle\nneedle\0tail".to_owned(), false),
        ] {
            let block: BlockData = serde_json::from_value(serde_json::json!({
                "id": 12, "cmd": "test", "prompt": "", "output": output,
                "estimated_height": 20, "line_count": 2
            }))
            .unwrap();
            let blocks = std::cell::RefCell::new(std::collections::VecDeque::from([block]));
            let records = BackendRecords::Blocks(blocks.borrow());
            let hits = copy_hits_from(records.iter());
            assert_eq!(hits.len(), 2);
            assert!(matching_lines_text(&records, &hits[..1]).is_ok());
            let result = matching_lines_text(&records, &hits);
            assert_eq!(result.is_ok(), valid);
            if valid {
                assert_eq!(result.unwrap(), output);
            } else if output.len() > MATCH_COPY_LIMIT {
                assert!(matching_lines_text(&records, &hits[1..]).is_ok());
                assert!(result.unwrap_err().contains("64 KiB"));
            }
        }
    }

    #[test]
    fn match_copy_reads_the_whole_retained_line_and_verifies_hidden_text() {
        let line = format!("\t前缀 {} {}  ", "x".repeat(512), "needle".repeat(500));
        let mut record = metadata_record(7, format!("first\r\n{line}\r\nlast"), Some(0));
        fn command(record: &CompletedCommandRecord) -> BackendRecordRef<'_> {
            BackendRecordRef::Metadata {
                record,
                snapshot: None,
            }
        }
        let hits = copy_hits(command(&record));
        assert_eq!(hits.len(), 1, "one row even for 500 occurrences");
        let hit = &hits[0];
        let location = hit.matched_line.as_ref().unwrap();
        assert_eq!(hit.line_no, 2);
        assert!(location.clipped());
        assert_ne!(hit.line_text, line);
        assert_eq!(location.resolve(command(&record), hit).unwrap(), line);
        record.cmd = record.cmd.replacen('x', "y", 1);
        assert_eq!(copy_hits(command(&record))[0].line_text, hit.line_text);
        assert!(location.resolve(command(&record), hit).is_err());
        record.cmd = format!("first\r\n{line}extra");
        assert!(location.resolve(command(&record), hit).is_err());
        record.cmd = format!("first\r\n{line}");
        record.command_source = super::super::CommandTextSource::ScreenAfterTruncation;
        assert!(location.resolve(command(&record), hit).is_err());
    }

    #[test]
    fn match_copy_refuses_a_cut_first_line_but_keeps_complete_background_lines() {
        let mut record = metadata_record(7, "needle".into(), None);
        record.is_background = true;
        let snapshot = ZoneOutputSnapshot {
            plain: "needle from a cut\r\n  needle 界\t \r\nend".into(),
            truncated: true,
        };
        let output = BackendRecordRef::Metadata {
            record: &record,
            snapshot: Some(&snapshot),
        };
        let hits = copy_hits(output);
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|hit| hit.is_output));
        let first = &hits[0];
        assert!(first
            .matched_line
            .as_ref()
            .unwrap()
            .resolve(output, first)
            .is_err());
        let second = &hits[1];
        let location = second.matched_line.as_ref().unwrap();
        assert_eq!(location.resolve(output, second).unwrap(), "  needle 界\t ");
        let evicted = BackendRecordRef::Metadata {
            record: &record,
            snapshot: None,
        };
        assert!(location.resolve(evicted, second).is_err());
        let other = metadata_record(8, "needle".into(), None);
        let rotated = BackendRecordRef::Metadata {
            record: &other,
            snapshot: Some(&snapshot),
        };
        assert!(location.resolve(rotated, second).is_err());
        assert!(
            super::metadata_filter_hit(output, CrossBlockSearchScope::All)
                .unwrap()
                .matched_line
                .is_none()
        );
    }

    #[test]
    fn match_copy_rejects_unsafe_or_oversized_lines_without_shortening_them() {
        let at_limit = format!("needle{}", "界".repeat((super::MATCH_COPY_LIMIT - 7) / 3)) + "x";
        assert_eq!(at_limit.len(), super::MATCH_COPY_LIMIT);
        for (line, expected) in [
            (at_limit.clone(), true),
            (at_limit + "x", false),
            ("needle\u{202e}hidden".to_string(), false),
            ("needle\u{fff9}hidden".to_string(), false),
            ("needle\x00suffix".to_string(), false),
            ("needle\rhidden".to_string(), false),
        ] {
            let record = metadata_record(7, line, Some(0));
            let record = BackendRecordRef::Metadata {
                record: &record,
                snapshot: None,
            };
            let hits = copy_hits(record);
            let hit = &hits[0];
            let copied = hit.matched_line.as_ref().unwrap().resolve(record, hit);
            assert_eq!(copied.is_ok(), expected);
            if let Ok(text) = copied {
                assert_eq!(text, record.command());
            }
        }
    }

    #[test]
    fn metadata_filter_browse_reports_scan_incomplete_when_budget_stops() {
        let record = metadata_record(1, "x".repeat(9 * 1024 * 1024), Some(7));
        let filters = BlockFilters {
            failed_only: true,
            ..Default::default()
        };
        let records = [BackendRecordRef::Metadata {
            record: &record,
            snapshot: None,
        }];
        let mut budget = FindScanBudget::for_cross_block();
        let (_, resume) = metadata_filter_hits_with_budget(
            records.iter().copied(),
            CrossBlockSearchScope::All,
            10,
            &filters,
            &HashSet::new(),
            &mut budget,
            None,
        );
        assert!(resume.is_some());
    }

    #[test]
    fn cross_block_pattern_search_reports_scan_incomplete_when_budget_stops() {
        let record = metadata_record(
            1,
            format!("needle\n{}", "x".repeat(9 * 1024 * 1024)),
            Some(0),
        );
        let records = [BackendRecordRef::Metadata {
            record: &record,
            snapshot: None,
        }];
        let mut budget = FindScanBudget::for_cross_block();
        budget.consume_bytes(CROSS_BLOCK_SCAN_BYTE_LIMIT - 1);
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let mut scan_incomplete = false;
        for record in records.iter().copied() {
            for line in record.command().lines() {
                if budget.exhausted() {
                    scan_incomplete = true;
                    break;
                }
                budget.consume_bytes(line.len());
                let _matches = cross_block_match_count(&re, line, options.whole_word);
            }
            if scan_incomplete {
                break;
            }
        }
        assert!(scan_incomplete);
    }

    #[test]
    fn cross_block_hit_cap_does_not_imply_scan_incomplete() {
        let records: Vec<CompletedCommandRecord> = (0..3)
            .map(|id| metadata_record(id, format!("needle-{id}"), Some(0)))
            .collect();
        let backend_records: Vec<BackendRecordRef<'_>> = records
            .iter()
            .map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
            .collect();
        // Only the hit cap should stop this scan, even under scheduler stalls.
        let mut budget = FindScanBudget {
            time_limit: Duration::MAX,
            ..FindScanBudget::for_cross_block()
        };
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let mut hits = 0usize;
        let max_hits = 2usize;
        let mut scan_incomplete = false;
        for record in backend_records.iter().copied() {
            if hits >= max_hits {
                break;
            }
            for line in record.command().lines() {
                if hits >= max_hits {
                    break;
                }
                if budget.exhausted() {
                    scan_incomplete = true;
                    break;
                }
                budget.consume_bytes(line.len());
                hits += cross_block_match_count(&re, line, options.whole_word);
            }
            if scan_incomplete {
                break;
            }
        }
        assert_eq!(hits, max_hits);
        assert!(
            !scan_incomplete,
            "stopping at max_hits must not mark the palette scan incomplete"
        );
    }

    #[test]
    fn cross_block_pattern_search_shares_hit_cap_across_command_and_output() {
        let block = BlockData {
            id: 1,
            prompt: String::new(),
            cmd: "needle-cmd".to_string(),
            cmd_markup: None,
            output: "needle-out".to_string(),
            exit_code: Some(0),
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let backend_record = BackendRecordRef::Block(&block);
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let (hits, resume) = pattern_search_hits_with_budget(
            [backend_record],
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::All,
                max_hits: 1,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut FindScanBudget::for_cross_block(),
            None,
        );
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].is_output);
        assert!(
            resume.is_none(),
            "hit cap alone must not leave a resume cursor"
        );
    }

    #[test]
    fn cross_block_pattern_search_excluded_records_consume_scan_budget() {
        let records: Vec<CompletedCommandRecord> = (0..3)
            .map(|id| metadata_record(id, format!("needle-{id}-{}", "x".repeat(64)), Some(0)))
            .collect();
        let backend_records: Vec<BackendRecordRef<'_>> = records
            .iter()
            .map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
            .collect();
        // Only the last record is bookmarked; the first two are excluded but
        // must still spend the scan budget.
        let bookmarks = HashSet::from([2u64]);
        let filters = BlockFilters {
            bookmarked_only: true,
            ..BlockFilters::default()
        };
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let mut scan_budget = FindScanBudget {
            remaining_bytes: 100,
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (hits, resume) = pattern_search_hits_with_budget(
            backend_records.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::All,
                max_hits: 8,
                filters: &filters,
                bookmarks: &bookmarks,
            },
            &mut scan_budget,
            None,
        );
        assert!(
            hits.is_empty(),
            "budget must stop on excluded records before the bookmarked match"
        );
        assert!(
            resume.is_some(),
            "excluded records must spend the scan budget so truncation is disclosed"
        );
    }

    #[test]
    fn metadata_filter_hit_cap_does_not_imply_scan_incomplete() {
        let records: Vec<CompletedCommandRecord> = (0..4)
            .map(|id| metadata_record(id, format!("needle-{id}"), Some(0)))
            .collect();
        let backend_records: Vec<BackendRecordRef<'_>> = records
            .iter()
            .map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
            .collect();
        let (hits, resume) = metadata_filter_hits_with_budget(
            backend_records,
            CrossBlockSearchScope::Command,
            2,
            &BlockFilters::default(),
            &HashSet::new(),
            &mut FindScanBudget::for_cross_block(),
            None,
        );
        assert_eq!(hits.len(), 2);
        assert!(
            resume.is_none(),
            "metadata filter hit cap must not set scan_incomplete"
        );
    }

    #[test]
    fn pattern_search_idle_slices_resume_from_budget_cursor() {
        // Three short records: a tight byte budget stops after the first hit;
        // the next slice must pick up at the resume cursor and find the rest.
        let records: Vec<CompletedCommandRecord> = (0..3)
            .map(|id| metadata_record(id, format!("needle-{id}"), Some(0)))
            .collect();
        let backend_records: Vec<BackendRecordRef<'_>> = records
            .iter()
            .map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
            .collect();
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let mut first_budget = FindScanBudget {
            remaining_bytes: 8,
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (first_hits, first_resume) = pattern_search_hits_with_budget(
            backend_records.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::Command,
                max_hits: 8,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut first_budget,
            None,
        );
        assert_eq!(first_hits.len(), 1);
        assert_eq!(first_hits[0].block_id, 0);
        let resume = first_resume.expect("budget must stop with a resume cursor");
        assert_eq!(resume.record_index, 1);

        let mut second_budget = FindScanBudget {
            remaining_bytes: 1024,
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (rest_hits, rest_resume) = pattern_search_hits_with_budget(
            backend_records.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::Command,
                max_hits: 8,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut second_budget,
            Some(&resume),
        );
        assert!(rest_resume.is_none());
        assert_eq!(rest_hits.len(), 2);
        assert_eq!(rest_hits[0].block_id, 1);
        assert_eq!(rest_hits[1].block_id, 2);
    }

    #[test]
    fn metadata_browse_idle_slices_resume_from_budget_cursor() {
        let records: Vec<CompletedCommandRecord> = (0..3)
            .map(|id| metadata_record(id, format!("cmd-{id}"), Some(1)))
            .collect();
        let backend_records: Vec<BackendRecordRef<'_>> = records
            .iter()
            .map(|record| BackendRecordRef::Metadata {
                record,
                snapshot: None,
            })
            .collect();
        let filters = BlockFilters {
            failed_only: true,
            ..BlockFilters::default()
        };
        let mut first_budget = FindScanBudget {
            remaining_bytes: 5,
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (first_hits, first_resume) = metadata_filter_hits_with_budget(
            backend_records.iter().copied(),
            CrossBlockSearchScope::Command,
            8,
            &filters,
            &HashSet::new(),
            &mut first_budget,
            None,
        );
        assert_eq!(first_hits.len(), 1);
        let resume = first_resume.expect("budget must stop with a resume cursor");
        assert_eq!(resume.record_index, 1);

        let browse = |resume, remaining_bytes, time_limit| {
            metadata_filter_hits_with_budget(
                backend_records.iter().copied(),
                CrossBlockSearchScope::Command,
                8,
                &filters,
                &HashSet::new(),
                &mut FindScanBudget {
                    remaining_bytes,
                    started: Instant::now(),
                    time_limit,
                },
                resume,
            )
        };
        // A fresh scan can yield before the very first record. Resuming at
        // that same zero index must be distinguishable from starting fresh.
        let (none, initial) = browse(None, 1024, Duration::ZERO);
        assert!(none.is_empty());
        assert_eq!(initial.as_ref().unwrap().record_index, 0);
        let (none, stopped) = browse(initial.as_ref(), 0, Duration::ZERO);
        assert!(none.is_empty());
        assert_eq!(stopped, initial);
        let (delayed_hits, next) = browse(initial.as_ref(), 1024, Duration::ZERO);
        assert_eq!(delayed_hits, first_hits);
        assert_eq!(next.as_ref(), Some(&resume));

        let (rest_hits, rest_resume) = browse(Some(&resume), 1024, Duration::from_secs(5));
        assert!(rest_resume.is_none());
        assert_eq!(first_hits.len() + rest_hits.len(), 3);
    }

    #[test]
    fn cross_block_search_continue_respects_search_generation() {
        // Structural cancel contract used by the dialog idle continuation:
        // a bumped generation must drop a pending resume without applying it.
        assert!(cross_block_search_continue_is_current(7, 7, true));
        assert!(!cross_block_search_continue_is_current(7, 8, true));
        assert!(!cross_block_search_continue_is_current(7, 7, false));
        // schedule_rebuild uses wrapping_add; the idle slice must still cancel.
        let scheduled = 0_u64;
        assert!(!cross_block_search_continue_is_current(
            scheduled,
            scheduled.wrapping_add(1),
            true
        ));
        assert!(!cross_block_search_continue_is_current(u64::MAX, 0, true));
        // Scheduled ahead of live (speculative gen / rewound live) cancels.
        assert!(!cross_block_search_continue_is_current(5, 4, true));
        // Same ahead/rewind cancel without a resume still drops the idle slice.
        assert!(!cross_block_search_continue_is_current(5, 4, false));
        // Wrapping MAX→0 bump with a finished cursor cancels like any empty resume.
        assert!(!cross_block_search_continue_is_current(u64::MAX, 0, false));
        // Gen-0 finished walk (no resume) cancels like any empty cursor.
        assert!(!cross_block_search_continue_is_current(0, 0, false));
        // Round 127: live wrapping ahead of scheduled (0 vs MAX) cancels with a
        // resume — reverse of the MAX→0 schedule bump (pairs core cancel edge).
        assert!(!cross_block_search_continue_is_current(0, u64::MAX, true));
        // Same reverse-wrap cancel without a resume still drops the idle slice.
        assert!(!cross_block_search_continue_is_current(0, u64::MAX, false));
        // Finished walk at the wrap generation itself (MAX,MAX,no resume) —
        // pairs core cancel edge catch-up beside MAX→0 schedule bump.
        assert!(!cross_block_search_continue_is_current(
            u64::MAX,
            u64::MAX,
            false
        ));
        // Near-wrap bump (MAX-1→MAX) cancels with a resume — non-wrapping
        // sibling of the MAX→0 schedule bump (pairs core cancel edge).
        let near_wrap = u64::MAX.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_wrap, near_wrap, true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_wrap,
            u64::MAX,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_wrap,
            u64::MAX,
            false
        ));
        assert!(cross_block_search_continue_is_current(
            u64::MAX,
            u64::MAX,
            true
        ));
        // Scheduled ahead at the near-wrap boundary (MAX vs MAX-1) cancels —
        // pairs core cancel edge beside the MAX-1→MAX bump.
        assert!(!cross_block_search_continue_is_current(
            u64::MAX,
            near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            u64::MAX,
            near_wrap,
            false
        ));
        // Finished walk at the near-wrap generation itself (MAX-1,MAX-1,no
        // resume) cancels like MAX,MAX finished — beside the MAX-1→MAX bump.
        assert!(!cross_block_search_continue_is_current(
            near_wrap, near_wrap, false
        ));
        // Near-near-wrap bump (MAX-2→MAX-1) cancels with a resume — one step
        // earlier than the MAX-1→MAX sibling (pairs core cancel edge).
        let near_near_wrap = near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_wrap,
            near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_wrap,
            near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_wrap,
            near_wrap,
            false
        ));
        assert!(!cross_block_search_continue_is_current(
            near_wrap,
            near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_wrap,
            near_near_wrap,
            false
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_wrap,
            near_near_wrap,
            false
        ));
        // Near-near-near-wrap bump (MAX-3→MAX-2) cancels with a resume — one
        // step earlier than the MAX-2→MAX-1 sibling.
        let near_near_near_wrap = near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-wrap boundary (MAX-2 vs MAX-3).
        assert!(!cross_block_search_continue_is_current(
            near_near_wrap,
            near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_wrap,
            near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_near_wrap,
            false
        ));
        // Near-near-near-near-wrap bump (MAX-4→MAX-3) cancels with a resume —
        // one step earlier than the MAX-3→MAX-2 sibling.
        let near_near_near_near_wrap = near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-wrap boundary (MAX-3 vs MAX-4).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_wrap,
            near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_near_wrap,
            false
        ));
        // Near-near-near-near-near-wrap bump (MAX-5→MAX-4) cancels with a
        // resume — one step earlier than the MAX-4→MAX-3 sibling.
        let near_near_near_near_near_wrap = near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-wrap boundary
        // (MAX-4 vs MAX-5).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            false
        ));
        // Near-near-near-near-near-near-wrap bump (MAX-6→MAX-5) cancels with a
        // resume — one step earlier than the MAX-5→MAX-4 sibling.
        let near_near_near_near_near_near_wrap = near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-wrap boundary
        // (MAX-5 vs MAX-6).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            false
        ));

        // Near-near-near-near-near-near-near-wrap bump (MAX-7→MAX-6) cancels with a
        // resume — one step earlier than the MAX-6→MAX-5 sibling.
        let near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-wrap boundary
        // (MAX-6 vs MAX-7).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            false
        ));

        // Near-near-near-near-near-near-near-near-wrap bump (MAX-8→MAX-7) cancels with a
        // resume — one step earlier than the MAX-7→MAX-6 sibling.
        let near_near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-near-wrap boundary
        // (MAX-7 vs MAX-8).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            false
        ));

        // Near-near-near-near-near-near-near-near-near-wrap bump (MAX-9→MAX-8) cancels with a
        // resume — one step earlier than the MAX-8→MAX-7 sibling.
        let near_near_near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-near-near-wrap boundary
        // (MAX-8 vs MAX-9).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            false
        ));

        // Near-near-near-near-near-near-near-near-near-near-wrap bump (MAX-10→MAX-9) cancels with a
        // resume — one step earlier than the MAX-9→MAX-8 sibling.
        let near_near_near_near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-near-near-near-wrap boundary
        // (MAX-9 vs MAX-10).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Near-near-near-near-near-near-near-near-near-near-near-wrap bump (MAX-11→MAX-10) cancels with a
        // resume — one step earlier than the MAX-10→MAX-9 sibling.
        let near_near_near_near_near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-near-near-near-near-wrap boundary
        // (MAX-10 vs MAX-11).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Near-near-near-near-near-near-near-near-near-near-near-near-wrap bump (MAX-12→MAX-11) cancels with a
        // resume — one step earlier than the MAX-11→MAX-10 sibling.
        let near_near_near_near_near_near_near_near_near_near_near_near_wrap =
            near_near_near_near_near_near_near_near_near_near_near_wrap.wrapping_sub(1);
        assert!(cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Scheduled ahead at the near-near-near-near-near-near-near-near-near-near-near-near-wrap boundary
        // (MAX-11 vs MAX-12).
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            true
        ));
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
        // Finished walk at the near-near-near-near-near-near-near-near-near-near-near-near-wrap generation itself.
        assert!(!cross_block_search_continue_is_current(
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            near_near_near_near_near_near_near_near_near_near_near_near_wrap,
            false
        ));
    }

    #[test]
    fn pattern_search_mid_record_resume_keeps_occurrence_and_skips_filter_gate() {
        // One multi-line command: a tight budget stops mid-command with a
        // mid-record cursor; the next slice must resume at that line and keep
        // the occurrence counter aligned for VTE jump stepping.
        let block = BlockData {
            id: 1,
            prompt: String::new(),
            cmd: "needle-a\nnoise\nneedle-b".to_string(),
            cmd_markup: None,
            output: String::new(),
            exit_code: Some(1),
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 1,
            line_count: 3,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let backend = [BackendRecordRef::Block(&block)];
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        let mut first_budget = FindScanBudget {
            remaining_bytes: "needle-a".len(),
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (first_hits, first_resume) = pattern_search_hits_with_budget(
            backend.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::Command,
                max_hits: 8,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut first_budget,
            None,
        );
        assert_eq!(first_hits.len(), 1);
        assert_eq!(first_hits[0].line_no, 1);
        assert_eq!(first_hits[0].occurrence, 0);
        let resume = first_resume.expect("budget must stop mid-record");
        assert_eq!(resume.record_index, 0);
        let mid = resume.mid.as_ref().expect("mid-command stop sets mid");
        assert!(!mid.on_output);
        assert_eq!(mid.next_line, 1);
        assert_eq!(mid.occurrence, 1, "one match already counted on line 1");

        // bookmarked_only with empty bookmarks would exclude this record on a
        // fresh start; mid-record resume must skip that gate.
        let filters = BlockFilters {
            bookmarked_only: true,
            ..BlockFilters::default()
        };
        let mut second_budget = FindScanBudget {
            remaining_bytes: 1024,
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (rest_hits, rest_resume) = pattern_search_hits_with_budget(
            backend.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::Command,
                max_hits: 8,
                filters: &filters,
                bookmarks: &HashSet::new(),
            },
            &mut second_budget,
            Some(&resume),
        );
        assert!(rest_resume.is_none());
        assert_eq!(rest_hits.len(), 1, "mid-resume skips filter gate");
        assert_eq!(rest_hits[0].line_no, 3);
        assert_eq!(rest_hits[0].occurrence, 1);
    }

    #[test]
    fn pattern_search_mid_record_resume_continues_on_output_surface() {
        let block = BlockData {
            id: 9,
            prompt: String::new(),
            cmd: "echo".to_string(),
            cmd_markup: None,
            output: "out-a\nneedle-out\nout-b".to_string(),
            exit_code: Some(0),
            lifecycle_schema: crate::block_view::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 1,
            line_count: 3,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        };
        let backend = [BackendRecordRef::Block(&block)];
        let re = regex::Regex::new("needle").unwrap();
        let options = CrossBlockSearchOptions::default();
        // Spend the whole command surface, then stop before the output needle.
        let mut first_budget = FindScanBudget {
            remaining_bytes: "echo".len() + "out-a".len(),
            started: Instant::now(),
            time_limit: Duration::from_secs(5),
        };
        let (first_hits, first_resume) = pattern_search_hits_with_budget(
            backend.iter().copied(),
            PatternSearchQuery {
                re: &re,
                options,
                scope: CrossBlockSearchScope::All,
                max_hits: 8,
                filters: &BlockFilters::default(),
                bookmarks: &HashSet::new(),
            },
            &mut first_budget,
            None,
        );
        assert!(first_hits.is_empty());
        let resume = first_resume.expect("budget stops on output surface");
        assert_eq!(resume.record_index, 0);
        let mid = resume.mid.as_ref().expect("output mid cursor");
        assert!(mid.on_output);
        assert_eq!(mid.next_line, 1);
        assert_eq!(mid.occurrence, 0);

        let resume_with = |remaining_bytes, time_limit| {
            pattern_search_hits_with_budget(
                backend.iter().copied(),
                PatternSearchQuery {
                    re: &re,
                    options,
                    scope: CrossBlockSearchScope::All,
                    max_hits: 8,
                    filters: &BlockFilters::default(),
                    bookmarks: &HashSet::new(),
                },
                &mut FindScanBudget {
                    remaining_bytes,
                    started: Instant::now(),
                    time_limit,
                },
                Some(&resume),
            )
        };
        let (empty, stopped) = resume_with(0, Duration::ZERO);
        assert!(empty.is_empty());
        assert_eq!(stopped.as_ref(), Some(&resume));

        // Even when locating the saved row exhausts the time slice, the
        // next idle callback must not repeat this same cursor forever.
        let (delayed_hits, delayed_resume) = resume_with(1024, Duration::ZERO);
        let next = delayed_resume.unwrap().mid.unwrap();
        assert!(next.on_output);
        assert_eq!((next.next_line, next.occurrence), (2, 1));

        let (rest_hits, rest_resume) = resume_with(1024, Duration::from_secs(5));
        assert_eq!(delayed_hits, rest_hits);
        assert!(rest_resume.is_none());
        assert_eq!(rest_hits.len(), 1);
        assert!(rest_hits[0].is_output);
        assert_eq!(rest_hits[0].line_no, 2);
        assert_eq!(rest_hits[0].occurrence, 0);
    }

    /// After the core lift, the local alias must stay generic over anvil's
    /// palette hit row, including its local copy and navigation data.
    #[test]
    fn cross_block_search_report_alias_stays_hit_generic_after_lift() {
        use super::{CrossBlockHit, CrossBlockSearchReport};
        use jterm_core::cross_block_search::CrossBlockSearchCursor;

        let hit = CrossBlockHit {
            block_id: 1,
            is_output: false,
            line_no: 1,
            line_text: "cargo test".into(),
            matched_line: None,
            cmd_preview: "cargo test".into(),
            exit_code: Some(0),
            duration_ms: Some(12),
            cwd: Some("/tmp".into()),
            occurrence: 0,
        };
        // Anvil-only palette columns must remain on the local hit.
        assert!(hit.exit_code.is_some());
        assert!(hit.duration_ms.is_some());
        assert!(hit.cwd.is_some());

        let finished = CrossBlockSearchReport::finished(vec![hit.clone()]);
        assert!(!finished.scan_incomplete);
        assert!(finished.resume.is_none());
        assert_eq!(finished.hits.len(), 1);

        let resume = CrossBlockSearchCursor {
            record_index: 4,
            mid: None,
        };
        let stopped = CrossBlockSearchReport::budget_stopped(vec![hit], resume.clone());
        assert!(stopped.scan_incomplete);
        assert_eq!(stopped.resume, Some(resume));
    }
}
