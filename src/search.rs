//! Relm4 component for find-in-terminal controls.

use relm4::gtk;
use relm4::gtk::gdk::{Key, ModifierType};
use relm4::gtk::prelude::*;
use relm4::prelude::*;
use std::rc::Weak;

/// Only the Find entry owns these shortcuts. Leave modified function keys
/// and input method events to the normal GTK dispatch path.
fn find_f3_reverse(key: Key, state: ModifierType) -> Option<bool> {
    let other = ModifierType::CONTROL_MASK
        | ModifierType::ALT_MASK
        | ModifierType::SUPER_MASK
        | ModifierType::META_MASK
        | ModifierType::HYPER_MASK;
    (key == Key::F3 && !state.intersects(other)).then_some(state.contains(ModifierType::SHIFT_MASK))
}

#[test]
fn search_entry_f3_respects_direction_and_leaves_other_keys_alone() {
    assert_eq!(find_f3_reverse(Key::F3, ModifierType::empty()), Some(false));
    assert_eq!(
        find_f3_reverse(Key::F3, ModifierType::SHIFT_MASK | ModifierType::LOCK_MASK),
        Some(true)
    );
    for modifier in [
        ModifierType::CONTROL_MASK,
        ModifierType::ALT_MASK,
        ModifierType::META_MASK,
        ModifierType::SUPER_MASK,
        ModifierType::HYPER_MASK,
    ] {
        assert_eq!(find_f3_reverse(Key::F3, modifier), None);
        assert_eq!(
            find_f3_reverse(Key::F3, modifier | ModifierType::SHIFT_MASK),
            None
        );
    }
    assert_eq!(find_f3_reverse(Key::Return, ModifierType::empty()), None);
    assert_eq!(find_f3_reverse(Key::a, ModifierType::empty()), None);
}

/// Find-bar text larger than this is rejected before VTE regex compilation
/// or the block find scan ever sees it.
pub(crate) const SEARCH_QUERY_BYTE_LIMIT: usize = 8 * 1024;

/// The oversized-query rejection shared by both search backends: the backend
/// clears its own highlights and shows this status instead of compiling a
/// regex or scanning blocks with the oversized query.
pub(crate) fn oversize_query_status(query: &str) -> Option<SearchStatus> {
    (query.len() > SEARCH_QUERY_BYTE_LIMIT).then(|| {
        SearchStatus::Error(format!(
            "Query too long ({} KiB limit)",
            SEARCH_QUERY_BYTE_LIMIT / 1024
        ))
    })
}

/// `/pattern/` with a non-empty inner pattern is regex. Bare `/`, `//`, and
/// an unclosed `/foo` stay literal, including the slashes.
pub(crate) fn parse_find_query(text: &str) -> (String, bool) {
    if let Some(inner) = text
        .strip_prefix('/')
        .and_then(|rest| rest.strip_suffix('/'))
    {
        if !inner.is_empty() {
            return (inner.to_string(), true);
        }
    }
    (text.to_string(), false)
}

/// Backend-neutral state for the window search bar. `Searching` is a short
/// UI-only transition while a pane computes its answer; terminal backends
/// return `Idle`, `Results`, or `Error` through `VteOutput::SearchStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchStatus {
    #[default]
    Idle,
    Searching,
    Results {
        current: usize,
        total: usize,
        /// The backend scanned a bounded suffix or used a different regex
        /// engine to estimate the native result set. `total` is marked as
        /// inexact in the presentation.
        truncated: bool,
    },
    Error(String),
}

impl SearchStatus {
    pub(crate) fn results(current: usize, total: usize) -> Self {
        Self::Results {
            current: current.min(total),
            total,
            truncated: false,
        }
    }

    pub(crate) fn partial_results(current: usize, reported_total: usize) -> Self {
        Self::Results {
            current,
            total: reported_total.max(usize::from(current > 0)),
            truncated: true,
        }
    }

    /// Advance a conventional VTE search cursor after the native backend says
    /// it found a match. VTE exposes success/failure but not its match index,
    /// so the adapter keeps this tiny wrap-around counter beside the regex.
    pub(crate) fn stepped(&self, delta: isize, found: bool) -> Self {
        let Self::Results {
            current,
            total,
            truncated,
        } = self
        else {
            return self.clone();
        };
        if !found || *total == 0 {
            return self.clone();
        }
        let current = if *truncated {
            if *current == 0 {
                0
            } else if delta < 0 {
                current.saturating_sub(1)
            } else if *current < *total {
                *current + 1
            } else {
                // Once navigation passes the reported range, VTE may or may
                // not have wrapped inside uncounted or cross-engine matches.
                0
            }
        } else if *current == 0 {
            if delta < 0 {
                *total
            } else {
                1
            }
        } else {
            ((*current as isize - 1 + delta).rem_euclid(*total as isize) + 1) as usize
        };
        Self::Results {
            current,
            total: *total,
            truncated: *truncated,
        }
    }
}

/// Keep compiler diagnostics useful in a one-line status area. Rust's regex
/// error includes the complete pattern and a caret on separate lines; the last
/// line is the concise reason users need.
pub(crate) fn invalid_regex_message(error: impl std::fmt::Display) -> String {
    let rendered = error.to_string();
    let last_line = rendered
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("invalid pattern");
    let detail = last_line.strip_prefix("error: ").unwrap_or(last_line);
    format!("Invalid regex: {detail}")
}

#[derive(Debug)]
pub(crate) enum SearchMsg {
    Toggle,
    /// Reveal Find from another workspace and restore its backend query.
    Open(Option<(u64, Weak<crate::block_view::TermView>)>),
    /// Refocus a mapped pane's Find bar, opening it if needed.
    FocusFromPane,
    ReplayAfterReveal(u64),
    RepaintAfterReveal(u64, u64),
    CancelReveal(u64),
    Changed(String),
    /// `Aa` in the find bar: match the query's exact case.
    CaseSensitive(bool),
    /// The visible terminal changed while the find bar may still be open.
    /// Rebind the current query to the new pane instead of displaying the
    /// previous pane's result count.
    ActivePaneChanged,
    Status(SearchStatus),
    Next,
    Previous,
    Close,
}

#[derive(Debug)]
pub(crate) enum SearchOutput {
    Changed { query: String, case_sensitive: bool },
    RepaintAfterReveal(u64),
    Next,
    Previous,
    Closed { restore_terminal_focus: bool },
}

pub(crate) struct SearchModel {
    case_sensitive: bool,
    submitted: Option<(String, bool)>,
    open_generation: u64,
    remap_steps: Option<Vec<SearchOutput>>,
    repaint_after_remap: bool,
}

#[relm4::component(pub(crate))]
impl Component for SearchModel {
    type Init = ();
    type Input = SearchMsg;
    type Output = SearchOutput;
    type CommandOutput = ();

    view! {
        root = gtk::SearchBar {
            set_search_mode: false,

            #[wrap(Some)]
            set_child = &gtk::FlowBox {
                set_selection_mode: gtk::SelectionMode::None,
                set_activate_on_single_click: false,
                set_min_children_per_line: 1,
                set_max_children_per_line: 2,
                set_column_spacing: 6,
                set_row_spacing: 2,
                set_margin_start: 8,
                set_margin_end: 8,
                set_margin_top: 4,
                set_margin_bottom: 4,

                gtk::FlowBoxChild {
                    set_focusable: false,
                    #[wrap(Some)]
                    #[name(entry)]
                    set_child = &gtk::SearchEntry {
                        set_placeholder_text: Some("Find… (/regex/ for regex)"),
                        set_hexpand: true,
                        set_width_chars: 16,
                        update_property: &[
                            gtk::accessible::Property::Label("Find in terminal output"),
                        ],
                        connect_search_changed[sender] => move |entry| {
                            sender.input(SearchMsg::Changed(entry.text().to_string()));
                        },
                        connect_activate[sender, find_input] => move |_| {
                            if !find_input.composing() {
                                sender.input(SearchMsg::Next);
                            }
                        },

                        add_controller = gtk::EventControllerKey {
                            set_propagation_phase: gtk::PropagationPhase::Capture,
                            connect_key_pressed[sender, find_input] => move |_, key, _, state| {
                                if find_input.composing() {
                                    return gtk::glib::Propagation::Proceed;
                                }
                                if let Some(reverse) = find_f3_reverse(key, state) {
                                    sender.input(if reverse { SearchMsg::Previous } else { SearchMsg::Next });
                                    gtk::glib::Propagation::Stop
                                } else if matches!(key, Key::Return | Key::KP_Enter)
                                    && state.contains(ModifierType::SHIFT_MASK)
                                {
                                    sender.input(SearchMsg::Previous);
                                    gtk::glib::Propagation::Stop
                                } else {
                                    gtk::glib::Propagation::Proceed
                                }
                            },
                        },
                    },
                },

                gtk::FlowBoxChild {
                    set_focusable: false,
                    #[wrap(Some)]
                    set_child = &gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 6,

                        #[name(regex_mode)]
                        gtk::Label {
                            set_text: "regex",
                            set_visible: false,
                            add_css_class: "dim-label",
                            set_tooltip_text: Some("Wrapped in /slashes/: this query is a regular expression"),
                            update_property: &[
                                gtk::accessible::Property::Label("Regular expression mode"),
                            ],
                        },

                        #[name(case_mode)]
                        gtk::ToggleButton {
                            set_label: "Aa",
                            set_focus_on_click: false,
                            add_css_class: "flat",
                            set_tooltip_text: Some("Match case"),
                            update_property: &[
                                gtk::accessible::Property::Label("Match case"),
                            ],
                            connect_toggled[sender] => move |button| {
                                sender.input(SearchMsg::CaseSensitive(button.is_active()));
                            },
                        },

                        #[name(status_label)]
                        gtk::Label {
                            set_width_chars: 6,
                            set_max_width_chars: 24,
                            set_hexpand: true,
                            set_ellipsize: gtk::pango::EllipsizeMode::End,
                            set_xalign: 1.0,
                            add_css_class: "dim-label",
                        },

                        #[name(previous_button)]
                        gtk::Button {
                            set_icon_name: "go-up-symbolic",
                            set_focus_on_click: false,
                            set_tooltip_text: Some("Previous match (Shift+Enter or Shift+F3)"),
                            set_sensitive: false,
                            add_css_class: "flat",
                            update_property: &[
                                gtk::accessible::Property::Label("Previous match"),
                                gtk::accessible::Property::KeyShortcuts("Shift+Enter Shift+F3"),
                            ],
                            connect_clicked[sender, find_input] => move |_| {
                                if !find_input.resume_preedit() {
                                    sender.input(SearchMsg::Previous);
                                }
                            },
                        },

                        #[name(next_button)]
                        gtk::Button {
                            set_icon_name: "go-down-symbolic",
                            set_focus_on_click: false,
                            set_tooltip_text: Some("Next match (Enter or F3)"),
                            set_sensitive: false,
                            add_css_class: "flat",
                            update_property: &[
                                gtk::accessible::Property::Label("Next match"),
                                gtk::accessible::Property::KeyShortcuts("Enter F3"),
                            ],
                            connect_clicked[sender, find_input] => move |_| {
                                if !find_input.resume_preedit() {
                                    sender.input(SearchMsg::Next);
                                }
                            },
                        },

                        gtk::Button {
                            set_icon_name: "window-close-symbolic",
                            set_focus_on_click: false,
                            set_tooltip_text: Some("Close search (Escape)"),
                            add_css_class: "flat",
                            update_property: &[
                                gtk::accessible::Property::Label("Close search"),
                                gtk::accessible::Property::KeyShortcuts("Escape"),
                            ],
                            connect_clicked => SearchMsg::Close,
                        },
                    },
                },
            },

            add_controller = gtk::EventControllerKey {
                set_propagation_phase: gtk::PropagationPhase::Capture,
                connect_key_pressed[sender, find_input] => move |_, key, _, _| {
                    if key == gtk::gdk::Key::Escape && !find_input.composing() {
                        sender.input(SearchMsg::Close);
                        gtk::glib::Propagation::Stop
                    } else {
                        gtk::glib::Propagation::Proceed
                    }
                },
            },
        }
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Self {
            case_sensitive: false,
            submitted: None,
            open_generation: 0,
            remap_steps: None,
            repaint_after_remap: false,
        };
        let search_root = root.clone();
        let find_input = crate::find_input::FindInput::default();
        let widgets = view_output!();
        find_input.bind(&widgets.entry);
        search_root.set_visible(search_root.is_search_mode());
        search_root.connect_search_mode_enabled_notify(|bar| bar.set_visible(bar.is_search_mode()));
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match msg {
            SearchMsg::FocusFromPane if root.is_search_mode() => {
                // A different pane already rebinds through ActivePaneChanged.
                widgets.entry.grab_focus();
                if self.submitted.is_none()
                    && self.remap_steps.is_none()
                    && !widgets.entry.text().is_empty()
                {
                    apply_status(widgets, &SearchStatus::Searching);
                    replay_after_reveal(root, sender, self.open_generation, None);
                }
            }
            SearchMsg::Toggle
            | SearchMsg::Open(_)
            | SearchMsg::FocusFromPane
            | SearchMsg::Close => {
                let open = matches!(msg, SearchMsg::Open(_) | SearchMsg::FocusFromPane)
                    || (matches!(msg, SearchMsg::Toggle) && !root.is_search_mode());
                let target = match msg {
                    SearchMsg::Open(target) => target,
                    _ => None,
                };
                self.open_generation = self.open_generation.wrapping_add(1);
                self.submitted = None;
                self.remap_steps = target.as_ref().map(|_| Vec::new());
                self.repaint_after_remap = false;
                if open {
                    root.set_search_mode(true);
                    widgets.entry.grab_focus();
                    let query = widgets.entry.text().to_string();
                    sync_regex_mode(widgets, &query);
                    if !query.is_empty() {
                        apply_status(widgets, &SearchStatus::Searching);
                    }
                    if !query.is_empty() || target.is_some() {
                        replay_after_reveal(root, sender, self.open_generation, target);
                    }
                } else {
                    let restore_terminal_focus = search_has_focus(root);
                    apply_status(widgets, &SearchStatus::Idle);
                    root.set_search_mode(false);
                    let _ = sender.output(SearchOutput::Closed {
                        restore_terminal_focus,
                    });
                }
            }
            SearchMsg::ReplayAfterReveal(generation) => {
                if generation == self.open_generation
                    && root.is_search_mode()
                    && self.submitted.is_none()
                {
                    let steps = self.remap_steps.take();
                    self.repaint_after_remap = steps.is_some();
                    let steps = steps.unwrap_or_default();
                    let query = widgets.entry.text().to_string();
                    if !query.is_empty() || !steps.is_empty() {
                        self.submitted = Some((query.clone(), self.case_sensitive));
                        emit_changed(&sender, query, self.case_sensitive);
                    }
                    for step in steps {
                        let _ = sender.output(step);
                    }
                }
            }
            SearchMsg::RepaintAfterReveal(generation, target) => {
                if generation == self.open_generation
                    && self.repaint_after_remap
                    && root.is_search_mode()
                    && search_has_focus(root)
                {
                    let _ = sender.output(SearchOutput::RepaintAfterReveal(target));
                }
            }
            SearchMsg::CancelReveal(generation) => {
                if generation == self.open_generation && self.remap_steps.take().is_some() {
                    apply_status(widgets, &SearchStatus::Idle);
                }
            }
            SearchMsg::Changed(query) => {
                // GtkSearchEntry emits search-changed after its own delay.
                // Closing this bar retains the entry, so a queued change must
                // not reinstall highlights after SearchOutput::Closed.
                if !root.is_search_mode()
                    || query != widgets.entry.text().as_str()
                    || (self.remap_steps.is_none()
                        && !submit_query(&mut self.submitted, &query, self.case_sensitive))
                {
                    return;
                }
                sync_regex_mode(widgets, &query);
                apply_status(
                    widgets,
                    if query.is_empty() {
                        &SearchStatus::Idle
                    } else {
                        &SearchStatus::Searching
                    },
                );
                if self.remap_steps.is_none() {
                    self.repaint_after_remap = false;
                    emit_changed(&sender, query, self.case_sensitive);
                }
            }
            SearchMsg::CaseSensitive(case_sensitive) => {
                if self.case_sensitive == case_sensitive {
                    return;
                }
                self.case_sensitive = case_sensitive;
                self.repaint_after_remap = false;
                // A queued toggle can arrive after Close. Retain the option
                // for reopening, but never restart a hidden backend search.
                if !root.is_search_mode() {
                    return;
                }
                let query = widgets.entry.text().to_string();
                if !query.is_empty() && self.remap_steps.is_none() {
                    apply_status(widgets, &SearchStatus::Searching);
                    self.submitted = Some((query.clone(), case_sensitive));
                    emit_changed(&sender, query, case_sensitive);
                }
            }
            SearchMsg::ActivePaneChanged => {
                self.repaint_after_remap = false;
                if self.remap_steps.take().is_some() {
                    self.open_generation = self.open_generation.wrapping_add(1);
                }
                self.submitted = None;
                let query = widgets.entry.text().to_string();
                let (status, replay) = pane_transition(root.is_search_mode(), &query);
                sync_regex_mode(widgets, &query);
                apply_status(widgets, &status);
                if let Some(query) = replay {
                    self.submitted = Some((query.clone(), self.case_sensitive));
                    emit_changed(&sender, query, self.case_sensitive);
                }
            }
            SearchMsg::Status(status) => {
                if root.is_search_mode() && self.remap_steps.is_none() {
                    apply_status(widgets, &status);
                }
            }
            SearchMsg::Next | SearchMsg::Previous => {
                if root.is_search_mode() {
                    let output = if matches!(msg, SearchMsg::Next) {
                        SearchOutput::Next
                    } else {
                        SearchOutput::Previous
                    };
                    if let Some(steps) = self.remap_steps.as_mut() {
                        steps.push(output);
                        return;
                    }
                    self.repaint_after_remap = false;
                    // Enter and Shift+Enter can precede GTK's delayed search-changed.
                    // Flush the visible query before navigation, then ignore its
                    // eventual duplicate notification so it cannot reset the hit.
                    let query = widgets.entry.text().to_string();
                    if submit_query(&mut self.submitted, &query, self.case_sensitive) {
                        sync_regex_mode(widgets, &query);
                        apply_status(widgets, &SearchStatus::Searching);
                        emit_changed(&sender, query, self.case_sensitive);
                    }
                    let _ = sender.output(output);
                }
            }
        }
    }
}

fn search_has_focus(bar: &gtk::SearchBar) -> bool {
    bar.root()
        .and_then(|root| root.focus())
        .is_some_and(|focus| focus.is_ancestor(bar))
}

fn replay_after_reveal(
    root: &gtk::SearchBar,
    sender: ComponentSender<SearchModel>,
    generation: u64,
    target: Option<(u64, Weak<crate::block_view::TermView>)>,
) {
    let revealer = root.first_child().and_downcast::<gtk::Revealer>();
    let previous_grid = std::cell::Cell::new(None);
    let replay_grid = std::cell::Cell::new(None);
    let began = std::time::Instant::now();
    // GtkSearchBar grows over several frames. Give the terminal one more
    // layout tick after the reveal ends before capturing the Find grid.
    root.add_tick_callback(move |bar, _| {
        if !bar.is_search_mode() {
            return gtk::glib::ControlFlow::Break;
        }
        let revealed = revealer
            .as_ref()
            .is_none_or(gtk::Revealer::is_child_revealed);
        let grid = if let Some((_, target)) = target.as_ref() {
            let Some(view) = target.upgrade().filter(|_| search_has_focus(bar)) else {
                sender.input(SearchMsg::CancelReveal(generation));
                return gtk::glib::ControlFlow::Break;
            };
            if began.elapsed() > std::time::Duration::from_secs(2) {
                if replay_grid.get().is_none() {
                    sender.input(SearchMsg::CancelReveal(generation));
                }
                return gtk::glib::ControlFlow::Break;
            }
            revealed
                .then(|| view.published_find_reveal_grid())
                .flatten()
        } else {
            revealed.then_some((0, 0))
        };
        if previous_grid.replace(grid) == grid && grid.is_some() && replay_grid.get() != grid {
            let old = replay_grid.replace(grid);
            if old.is_none() {
                sender.input(SearchMsg::ReplayAfterReveal(generation));
                if target.is_none() {
                    return gtk::glib::ControlFlow::Break;
                }
            } else if let Some((pane_id, _)) = target.as_ref() {
                sender.input(SearchMsg::RepaintAfterReveal(generation, *pane_id));
            }
        }
        gtk::glib::ControlFlow::Continue
    });
}

/// Deduplicate only within the current open pane. Closing or changing panes
/// clears this key, so reopening must still install the query in that backend.
fn submit_query(submitted: &mut Option<(String, bool)>, query: &str, case_sensitive: bool) -> bool {
    if submitted
        .as_ref()
        .is_some_and(|(previous, case)| previous == query && *case == case_sensitive)
    {
        return false;
    }
    *submitted = Some((query.to_string(), case_sensitive));
    true
}

fn sync_regex_mode(widgets: &SearchModelWidgets, query: &str) {
    widgets.regex_mode.set_visible(parse_find_query(query).1);
}

fn emit_changed(sender: &ComponentSender<SearchModel>, query: String, case_sensitive: bool) {
    let _ = sender.output(SearchOutput::Changed {
        query,
        case_sensitive,
    });
}

/// Decide how the search component follows a newly active pane. Keeping this
/// transition independent of GTK makes the lifecycle contract testable: an
/// open bar always replays its query (including an empty query, which clears a
/// pane), while a closed bar only forgets stale presentation state.
fn pane_transition(search_open: bool, query: &str) -> (SearchStatus, Option<String>) {
    if !search_open {
        return (SearchStatus::Idle, None);
    }
    let status = if query.is_empty() {
        SearchStatus::Idle
    } else {
        SearchStatus::Searching
    };
    (status, Some(query.to_string()))
}

/// Stable pane identities are the ownership boundary for backend search state.
pub(crate) fn active_pane_changed(previous: Option<u64>, next: Option<u64>) -> bool {
    previous != next
}

#[derive(Debug, PartialEq, Eq)]
struct SearchPresentation {
    text: String,
    /// Longer explanation for hover and assistive tech. Empty means reuse
    /// `text`, which is already the whole story (exact counts, errors).
    tooltip: String,
    error: bool,
    navigable: bool,
}

const TRUNCATED_COUNT_HINT: &str = "Counted from a bounded scrollback snapshot or a regex engine different from VTE. Native search may have more matches.";
const UNKNOWN_ORDINAL_HINT: &str =
    "This hit is outside the counted range, so its position is unknown.";

fn presentation(status: &SearchStatus) -> SearchPresentation {
    match status {
        SearchStatus::Idle => SearchPresentation {
            text: String::new(),
            tooltip: String::new(),
            error: false,
            navigable: false,
        },
        SearchStatus::Searching => SearchPresentation {
            text: "Searching…".to_string(),
            tooltip: String::new(),
            error: false,
            navigable: false,
        },
        SearchStatus::Results {
            total: 0,
            truncated: false,
            ..
        } => SearchPresentation {
            text: "No results".to_string(),
            tooltip: String::new(),
            error: false,
            navigable: false,
        },
        SearchStatus::Results {
            current,
            total,
            truncated: true,
        } => {
            let text = if *current == 0 {
                format!("? of {total}+")
            } else {
                format!("{current} of {total}+")
            };
            let tooltip = if *current == 0 {
                format!("{UNKNOWN_ORDINAL_HINT} {TRUNCATED_COUNT_HINT}")
            } else {
                TRUNCATED_COUNT_HINT.to_string()
            };
            SearchPresentation {
                text,
                tooltip,
                error: false,
                navigable: *total > 0,
            }
        }
        SearchStatus::Results {
            current,
            total,
            truncated: false,
        } => SearchPresentation {
            text: format!("{current} of {total}"),
            tooltip: String::new(),
            error: false,
            navigable: true,
        },
        SearchStatus::Error(error) => SearchPresentation {
            text: error.clone(),
            tooltip: String::new(),
            error: true,
            navigable: false,
        },
    }
}

fn apply_status(widgets: &SearchModelWidgets, status: &SearchStatus) {
    let presentation = presentation(status);
    widgets.status_label.set_label(&presentation.text);
    let hover = if presentation.tooltip.is_empty() {
        (!presentation.text.is_empty()).then_some(presentation.text.as_str())
    } else {
        Some(presentation.tooltip.as_str())
    };
    widgets.status_label.set_tooltip_text(hover);
    if let Some(description) = hover {
        widgets
            .status_label
            .update_property(&[gtk::accessible::Property::Description(description)]);
    }
    if presentation.error {
        widgets.status_label.add_css_class("error");
        widgets.status_label.remove_css_class("dim-label");
    } else {
        widgets.status_label.remove_css_class("error");
        widgets.status_label.add_css_class("dim-label");
    }
    widgets
        .previous_button
        .set_sensitive(presentation.navigable);
    widgets.next_button.set_sensitive(presentation.navigable);
}

#[cfg(test)]
mod tests {
    use super::{
        active_pane_changed, invalid_regex_message, oversize_query_status, pane_transition,
        parse_find_query, presentation, submit_query, SearchPresentation, SearchStatus,
        SEARCH_QUERY_BYTE_LIMIT,
    };

    #[test]
    fn immediate_navigation_flushes_once_without_late_reset() {
        let mut submitted = None;
        assert!(submit_query(&mut submitted, "old", false));
        assert!(submit_query(&mut submitted, "new", false));
        assert!(!submit_query(&mut submitted, "new", false));
        assert!(submit_query(&mut submitted, "new", true));
        assert!(!submit_query(&mut submitted, "new", true));
        assert!(submit_query(&mut submitted, "", true));
    }

    #[test]
    fn reopened_or_rebound_search_reinstalls_unchanged_query() {
        let mut submitted = Some(("needle".to_string(), false));
        assert!(!submit_query(&mut submitted, "needle", false));
        submitted = None;
        assert!(submit_query(&mut submitted, "needle", false));
    }

    #[test]
    fn oversized_queries_are_rejected_before_the_backends() {
        let within = "x".repeat(SEARCH_QUERY_BYTE_LIMIT);
        assert!(oversize_query_status(&within).is_none());
        let beyond = "x".repeat(SEARCH_QUERY_BYTE_LIMIT + 1);
        match oversize_query_status(&beyond) {
            Some(SearchStatus::Error(message)) => {
                assert_eq!(message, "Query too long (8 KiB limit)")
            }
            other => panic!("expected an oversized-query error status, got {other:?}"),
        }
    }

    #[test]
    fn slash_wrapped_find_text_is_regex_and_everything_else_is_literal() {
        assert_eq!(parse_find_query("/a+/"), ("a+".to_string(), true));
        assert_eq!(parse_find_query("a+"), ("a+".to_string(), false));
        assert_eq!(parse_find_query("/a+"), ("/a+".to_string(), false));
        assert_eq!(parse_find_query("//"), ("//".to_string(), false));
        assert_eq!(parse_find_query("/"), ("/".to_string(), false));
        assert_eq!(parse_find_query("///"), ("/".to_string(), true));
    }

    #[test]
    fn status_presentation_distinguishes_progress_empty_matches_and_errors() {
        assert_eq!(
            presentation(&SearchStatus::Idle),
            SearchPresentation {
                text: String::new(),
                tooltip: String::new(),
                error: false,
                navigable: false,
            }
        );
        assert_eq!(presentation(&SearchStatus::Searching).text, "Searching…");
        assert_eq!(
            presentation(&SearchStatus::results(0, 0)).text,
            "No results"
        );
        let matches = presentation(&SearchStatus::results(3, 18));
        assert_eq!(matches.text, "3 of 18");
        assert!(matches.tooltip.is_empty());
        assert!(matches.navigable);
        let partial = presentation(&SearchStatus::partial_results(3, 200));
        assert_eq!(partial.text, "3 of 200+");
        assert!(partial.tooltip.contains("bounded scrollback"));
        assert!(partial.navigable);
        let unknown_zero = presentation(&SearchStatus::partial_results(0, 0));
        assert_eq!(unknown_zero.text, "? of 0+");
        assert!(unknown_zero.tooltip.contains("position is unknown"));
        assert!(!unknown_zero.navigable);

        let error = presentation(&SearchStatus::Error("Invalid regex: unclosed group".into()));
        assert!(error.error);
        assert!(!error.navigable);
    }

    #[test]
    fn native_cursor_steps_wrap_and_ignore_failed_navigation() {
        let first = SearchStatus::results(1, 3);
        assert_eq!(first.stepped(1, true), SearchStatus::results(2, 3));
        assert_eq!(
            SearchStatus::results(3, 3).stepped(1, true),
            SearchStatus::results(1, 3)
        );
        assert_eq!(
            SearchStatus::results(1, 3).stepped(-1, true),
            SearchStatus::results(3, 3)
        );
        assert_eq!(first.stepped(1, false), first);
        assert_eq!(
            SearchStatus::results(0, 3).stepped(-1, true),
            SearchStatus::results(3, 3)
        );

        let partial = SearchStatus::partial_results(1, 200);
        assert_eq!(
            partial.stepped(1, true),
            SearchStatus::partial_results(2, 200)
        );
        // Moving previous from the first known match wraps somewhere beyond
        // the bounded count, so its exact ordinal becomes explicitly unknown.
        assert_eq!(
            partial.stepped(-1, true),
            SearchStatus::partial_results(0, 200)
        );
        assert_eq!(
            SearchStatus::partial_results(200, 200).stepped(1, true),
            SearchStatus::partial_results(0, 200)
        );
    }

    #[test]
    fn regex_diagnostic_is_collapsed_to_one_actionable_line() {
        let message = invalid_regex_message("regex parse error:\n  (\n  ^\nerror: unclosed group");
        assert_eq!(message, "Invalid regex: unclosed group");
        assert!(!message.contains('\n'));
    }

    #[test]
    fn pane_transition_replays_only_an_open_search() {
        assert_eq!(
            pane_transition(true, "needle"),
            (SearchStatus::Searching, Some("needle".to_string()))
        );
        assert_eq!(
            pane_transition(true, ""),
            (SearchStatus::Idle, Some(String::new()))
        );
        assert_eq!(pane_transition(false, "needle"), (SearchStatus::Idle, None));
        assert!(!active_pane_changed(Some(7), Some(7)));
        assert!(active_pane_changed(Some(7), Some(8)));
        assert!(active_pane_changed(None, Some(8)));
    }
}
