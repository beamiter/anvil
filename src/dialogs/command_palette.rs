//! Relm4 command-palette component backed by a factory list.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::factory::{DynamicIndex, FactoryComponent, FactorySender, FactoryVecDeque};
use relm4::gtk;
use relm4::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::{forward_opening_key, scroll_row_into_view};
use crate::keybindings::{Action, KeybindingMap};
use crate::list_paging::ListMove;
use crate::palette::{self as palette_data, Accept, Entry, PaletteMode, Query};
use crate::workflows::Workflow;

// Even without max-length, GtkEntryBuffer silently clips pastes at 65,534
// bytes and can back up three more bytes to a UTF-8 boundary. Check the raw
// text before trimming spaces or prefixes could turn it into a valid query.
const MAX_FILTER_BYTES: usize = 65_530;

fn filter_query(raw: &str, mode: PaletteMode) -> Option<Query> {
    (raw.len() <= MAX_FILTER_BYTES).then(|| Query::parse(raw, mode))
}

fn history_copy_shortcut(key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType};
    matches!(key, Key::c | Key::C)
        && state & gtk::accelerator_get_default_mod_mask()
            == ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK
}

fn history_copy_enabled(bindings: &KeybindingMap) -> bool {
    use gtk::gdk::{Key, ModifierType};
    // A remapped shortcut may have opened the palette. Its auto-repeat
    // must never place the newly selected history item on the clipboard.
    let chord = crate::keybindings::chord_from_gdk(
        Key::C,
        ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
    );
    chord.and_then(|chord| bindings.lookup(&chord)) == Some(Action::Copy)
}

fn history_directory_shortcut(
    key: gtk::gdk::Key,
    state: gtk::gdk::ModifierType,
    bindings: &KeybindingMap,
) -> bool {
    use gtk::gdk::{Key, ModifierType};
    matches!(key, Key::d | Key::D)
        && state & gtk::accelerator_get_default_mod_mask() == ModifierType::ALT_MASK
        && crate::keybindings::chord_from_gdk(key, state)
            .is_some_and(|chord| bindings.lookup(&chord).is_none())
}

fn reset_copy_hint(button: &gtk::Button, bindings: &KeybindingMap) {
    button.remove_css_class("dialog-copied-feedback");
    button.set_label(if history_copy_enabled(bindings) {
        "Ctrl+Shift+C  Copy"
    } else {
        "Copy command"
    });
}

#[derive(Debug)]
struct PaletteRowInit {
    entry: Entry,
    generation: u64,
    query_revision: Rc<Cell<u64>>,
}

#[derive(Debug)]
struct PaletteRow {
    generation: u64,
    query_revision: Rc<Cell<u64>>,
    label: String,
    sublabel: Option<String>,
    right: Option<String>,
    row_class: &'static str,
    accept: Accept,
}

#[derive(Debug)]
enum PaletteRowOutput {
    Activate(u64, u64, Accept),
}

#[relm4::factory]
impl FactoryComponent for PaletteRow {
    type Init = PaletteRowInit;
    type Input = ();
    type Output = PaletteRowOutput;
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        root = adw::ActionRow {
            set_title: &escape_markup(&self.label),
            set_subtitle: &escape_markup(self.sublabel.as_deref().unwrap_or("")),
            set_activatable: self.accept.is_available(),
            add_css_class: self.row_class,
            connect_activated[sender, accept = self.accept.clone(), generation = self.generation, revision = self.query_revision.clone()] => move |_| {
                let _ = sender.output(PaletteRowOutput::Activate(generation, revision.get(), accept.clone()));
            },

            add_suffix = &gtk::Label {
                set_label: self.right.as_deref().unwrap_or(""),
                set_visible: self.right.is_some(),
                set_valign: gtk::Align::Center,
                add_css_class: "dim-label",
                add_css_class: "palette-shortcut",
            },
        }
    }

    fn init_model(entry: Self::Init, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        let row_class = match &entry.entry.accept {
            Accept::Action(_) | Accept::SetWallpaper(_) | Accept::Unavailable => {
                "palette-row-action"
            }
            Accept::TypeCommand(command) if !command.is_empty() => "palette-row-history",
            Accept::TypeCommand(_) | Accept::AskAi(_) => "palette-row-ai",
            Accept::RunWorkflow(_) => "palette-row-workflow",
        };
        Self {
            generation: entry.generation,
            query_revision: entry.query_revision,
            label: entry.entry.label,
            sublabel: entry.entry.sublabel,
            right: entry.entry.right,
            row_class,
            accept: entry.entry.accept,
        }
    }
}

pub(crate) struct PaletteInit {
    pub(crate) safe_mode: bool,
    pub(crate) parent: gtk::Window,
    pub(crate) keybindings: Rc<RefCell<KeybindingMap>>,
    pub(crate) workflows: Rc<RefCell<Vec<Workflow>>>,
    pub(crate) current_wallpaper: Rc<dyn Fn() -> crate::welcome_scene::WelcomeTheme>,
}

#[derive(Debug)]
pub(crate) enum PaletteMsg {
    Toggle {
        workflow_target: Option<u64>,
        mode: PaletteMode,
        history_path: Option<PathBuf>,
        /// Current Block commands, already newest-first. The component merges
        /// these into its persisted snapshot only when the dialog opens.
        live_history: Vec<String>,
    },
    Search(u64),
    /// The shared workflow cache was replaced in the app model. Rebuild only
    /// when this dialog is still presented; a closed palette will consume the
    /// same cache the next time it opens.
    WorkflowsChanged,
    KeybindingsChanged,
    /// The configured history source changed or was disabled.
    HistoryPathChanged,
    /// A bounded command-history snapshot produced for one particular dialog
    /// opening. The generation prevents a slow read from populating a later
    /// opening after Close/reopen.
    HistorySnapshotReady {
        generation: u64,
        result: Result<Vec<palette_data::HistoryItem>, String>,
    },
    Activate(u64, u64, Accept),
    Move(u64, ListMove),
    AcceptSelected(u64, u64),
    CopyDirectory {
        generation: u64,
        revision: u64,
    },
    CopySelected {
        generation: u64,
        revision: u64,
        shortcut: bool,
    },
    SheetReady(u64),
    Close(u64),
    Closed(u64),
}

#[derive(Debug)]
pub(crate) enum PaletteOutput {
    Action(Action),
    SetWallpaper(crate::welcome_scene::WelcomeTheme),
    OpenCliTab(Action, Option<u64>),
    QuickSelect(Option<u64>),
    CopyCurrentDirectory(Option<u64>),
    CopyHistoryDirectory(String, Option<u64>),
    AsciiOrganismHello(Option<u64>),
    InspectAsciiOrganism(Option<u64>),
    SetVteCompanionExpanded(Option<u64>, bool),
    TypeCommand(String, Option<u64>),
    AskAi(String),
    RunWorkflow(PathBuf, Option<u64>),
}

#[derive(Debug, Default)]
struct PaletteOpeningGeneration {
    sequence: u64,
    active: Rc<Cell<Option<u64>>>,
}

impl PaletteOpeningGeneration {
    fn open(&mut self) -> u64 {
        // Reusing 1 after overflow is safe in practice: retaining a worker
        // across 2^64 distinct dialog openings is physically impossible.
        self.sequence = self.sequence.checked_add(1).unwrap_or(1);
        self.active.set(Some(self.sequence));
        self.sequence
    }

    fn close(&mut self) {
        self.active.set(None);
    }

    fn accepts(&self, generation: u64) -> bool {
        self.active.get() == Some(generation)
    }

    fn active(&self) -> Option<u64> {
        self.active.get()
    }
}

#[derive(Debug)]
struct HistoryLoadRequest {
    generation: u64,
    history_path: Option<PathBuf>,
    live_history: Vec<String>,
}

#[derive(Debug, Default)]
struct HistoryLoadState {
    in_flight: Option<u64>,
    pending: Option<HistoryLoadRequest>,
    cancelled: Arc<AtomicBool>,
}

struct HistoryLoadCompletion {
    recognized: bool,
    next: Option<HistoryLoadRequest>,
}

impl HistoryLoadState {
    /// Admit a request immediately when idle, otherwise retain only the most
    /// recent opening. The caller must spawn every request returned here.
    fn submit(&mut self, request: HistoryLoadRequest) -> Option<HistoryLoadRequest> {
        if self.in_flight.is_some() {
            self.pending = Some(request);
            None
        } else {
            self.in_flight = Some(request.generation);
            Some(request)
        }
    }

    /// Release the completed worker and admit only the latest request when it
    /// still belongs to the active dialog opening.
    fn complete(
        &mut self,
        generation: u64,
        active_generation: Option<u64>,
    ) -> HistoryLoadCompletion {
        if self.in_flight != Some(generation) {
            return HistoryLoadCompletion {
                recognized: false,
                next: None,
            };
        }

        self.in_flight = None;
        let next = self
            .pending
            .take()
            .filter(|request| Some(request.generation) == active_generation);
        if let Some(request) = next.as_ref() {
            self.in_flight = Some(request.generation);
        }
        HistoryLoadCompletion {
            recognized: true,
            next,
        }
    }

    fn spawn_failed(&mut self, generation: u64) {
        if self.in_flight == Some(generation) {
            self.in_flight = None;
        }
    }

    fn close(&mut self) {
        self.pending = None;
        if self.in_flight.is_some() {
            // A reopening must never revive the old worker's token.
            std::mem::take(&mut self.cancelled).store(true, Ordering::Release);
        }
    }
}

// libadwaita 1.5 schedules a sheet open on the second tick of *every*
// map, even when reusing an already visible child. An earlier force_close
// can emit closed and then leave an orphaned sheet covering the terminal.
#[derive(Default)]
enum Sheet {
    #[default]
    Ready,
    Mapping,
    Closing(Option<PaletteOutput>),
}

impl Sheet {
    fn cancel_action(sheet: &Cell<Self>) {
        sheet.set(match sheet.take() {
            Self::Closing(_) => Self::Closing(None),
            other => other,
        });
    }
}

pub(crate) struct PaletteModel {
    safe_mode: bool,
    parent: gtk::Window,
    keybindings: Rc<RefCell<KeybindingMap>>,
    workflows: Rc<RefCell<Vec<Workflow>>>,
    current_wallpaper: Rc<dyn Fn() -> crate::welcome_scene::WelcomeTheme>,
    mode: PaletteMode,
    history_snapshot: Vec<palette_data::HistoryItem>,
    history_opened_at: Option<u64>,
    opening: PaletteOpeningGeneration,
    sheet: Rc<Cell<Sheet>>,
    filter_input: crate::find_input::FindInput,
    workflow_target: Option<u64>,
    history_load: HistoryLoadState,
    // Confirmation follows pending search results for the same edit. A
    // delayed rebuild selecting its first row must not cancel that Enter.
    query_revision: Rc<Cell<u64>>,
    // A queued copy must still refer to the same selection and filter.
    copy_revision: Rc<Cell<u64>>,
    query: String,
    rows: FactoryVecDeque<PaletteRow>,
}

#[relm4::component(pub(crate))]
impl Component for PaletteModel {
    type Init = PaletteInit;
    type Input = PaletteMsg;
    type Output = PaletteOutput;
    type CommandOutput = ();

    view! {
        root = adw::Dialog {
            add_css_class: "workspace-dialog",
            set_title: "Palette",
            set_content_width: 560,
            set_content_height: 520,
            connect_closed[sender, generation = model.opening.active.clone(), sheet = model.sheet.clone()] => move |_| {
                // The native sheet can stay mapped and focused while a queued
                // Return, activation or copy is already ahead of Closed.
                sheet.set(Sheet::Ready);
                if let Some(generation) = generation.take() {
                    sender.input(PaletteMsg::Closed(generation));
                }
            },

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {},

                #[wrap(Some)]
                set_content = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    #[name(filter_entry)]
                    gtk::SearchEntry {
                        set_hexpand: true,
                        set_margin_all: 12,
                        set_tooltip_text: Some("@ history · @! saved failures · @= or @!= for case-sensitive command text\nwithin:7d older:24h · Alt+D copies the selected recorded directory\nFilter each command’s latest saved run by status (@exit:1,101,126-127) or folder (@目录：项目, case-sensitive).\nCombine in either order, e.g. @cwd:\"my project\" exit:101 =cargo test"),
                        connect_search_changed[sender, generation = model.opening.active.clone()] => move |_| {
                            if let Some(generation) = generation.get() {
                                sender.input(PaletteMsg::Search(generation));
                            }
                        },
                    },

                    #[name(history_status)]
                    gtk::Label {
                        set_visible: false,
                        set_xalign: 0.0,
                        set_wrap: true,
                        set_margin_start: 12,
                        set_margin_end: 12,
                        set_margin_bottom: 6,
                        add_css_class: "dim-label",
                    },

                    #[name(empty_state)]
                    gtk::Label {
                        set_visible: false,
                        set_halign: gtk::Align::Center,
                        set_valign: gtk::Align::Center,
                        set_vexpand: true,
                        set_wrap: true,
                        set_justify: gtk::Justification::Center,
                        add_css_class: "dim-label",
                        add_css_class: "dialog-empty-state",
                    },

                    #[name(list_scroll)]
                    gtk::ScrolledWindow {
                        set_hexpand: true,
                        set_vexpand: true,

                        #[local_ref]
                        list_box -> gtk::ListBox {
                            set_selection_mode: gtk::SelectionMode::Single,
                            add_css_class: "boxed-list",
                            set_margin_start: 12,
                            set_margin_end: 12,
                            set_margin_bottom: 12,
                        },
                    },

                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 10,
                        add_css_class: "dialog-footer-hints",

                        gtk::Label {
                            set_label: "↑↓ Navigate  ·  ↵ Select  ·  Alt+D History directory  ·  Esc Close",
                            set_hexpand: true,
                            set_xalign: 0.0,
                        },

                        #[name(count_label)]
                        gtk::Label {
                            set_xalign: 1.0,
                            add_css_class: "dialog-count",
                        },

                        #[name(prefix_hint)]
                        gtk::Label {
                            set_label: "> cmd  @ hist  : flow  ? AI",
                            set_xalign: 1.0,
                        },

                        #[name(copy_command)]
                        gtk::Button {
                            set_visible: false,
                            set_focus_on_click: false,
                            set_focusable: false,
                            set_tooltip_text: Some("Copy the full command without inserting it"),
                            connect_clicked[sender, generation = model.opening.active.clone(), revision = model.copy_revision.clone()] => move |_| {
                                if let Some(generation) = generation.get() {
                                    sender.input(PaletteMsg::CopySelected {
                                        generation, revision: revision.get(), shortcut: false,
                                    });
                                }
                            },
                        },
                    },
                },
            },

            add_controller = gtk::EventControllerKey {
                set_name: Some("anvil-palette-keyboard"),
                set_propagation_phase: gtk::PropagationPhase::Capture,
                connect_key_pressed[sender, generation = model.opening.active.clone(), keybindings = model.keybindings.clone(), filter_input = model.filter_input.clone(), revision = model.copy_revision.clone(), query_revision = model.query_revision.clone(), sheet = model.sheet.clone()] => move |controller, key, _, state| {
                    let Some(generation) = generation.get() else {
                        if key == gtk::gdk::Key::Escape {
                            Sheet::cancel_action(&sheet);
                        }
                        return gtk::glib::Propagation::Proceed;
                    };
                    // Return, Escape and navigation belong to the input method
                    // while choosing a candidate, even during the opening ticks.
                    if filter_input.composing() {
                        return forward_opening_key(controller).into();
                    }
                    use gtk::gdk::{Key, ModifierType};
                    let close_shortcut = crate::keybindings::chord_from_gdk(key, state)
                        .is_some_and(|chord| {
                            keybindings.borrow().lookup(&chord) == Some(Action::ToggleCommandPalette)
                        });
                    let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
                        && !state.intersects(
                            ModifierType::SHIFT_MASK
                                | ModifierType::ALT_MASK
                                | ModifierType::SUPER_MASK,
                        );
                    let message = match key {
                        Key::Escape => Some(PaletteMsg::Close(generation)),
                        _ if close_shortcut => Some(PaletteMsg::Close(generation)),
                        _ if history_directory_shortcut(key,state,&keybindings.borrow()) => Some(PaletteMsg::CopyDirectory {generation,revision:revision.get()}),
                        _ if history_copy_shortcut(key, state) && history_copy_enabled(&keybindings.borrow()) => Some(PaletteMsg::CopySelected {
                            generation, revision: revision.get(), shortcut: true,
                        }),
                        Key::Return | Key::KP_Enter => Some(PaletteMsg::AcceptSelected(generation, query_revision.get())),
                        Key::Down | Key::KP_Down => Some(PaletteMsg::Move(generation, ListMove::Down)),
                        Key::Up | Key::KP_Up => Some(PaletteMsg::Move(generation, ListMove::Up)),
                        Key::Page_Down | Key::KP_Page_Down => Some(PaletteMsg::Move(generation, ListMove::PageDown)),
                        Key::Page_Up | Key::KP_Page_Up => Some(PaletteMsg::Move(generation, ListMove::PageUp)),
                        Key::n | Key::N if ctrl_only => Some(PaletteMsg::Move(generation, ListMove::Down)),
                        Key::p | Key::P if ctrl_only => Some(PaletteMsg::Move(generation, ListMove::Up)),
                        Key::Home | Key::KP_Home if ctrl_only => Some(PaletteMsg::Move(generation, ListMove::First)),
                        Key::End | Key::KP_End if ctrl_only => Some(PaletteMsg::Move(generation, ListMove::Last)),
                        _ => None,
                    };
                    if let Some(message) = message {
                        sender.input(message);
                        gtk::glib::Propagation::Stop
                    } else {
                        forward_opening_key(controller).into()
                    }
                },
                connect_key_released[generation = model.opening.active.clone()] => move |controller, _, _, _| {
                    if generation.get().is_some() {
                        forward_opening_key(controller);
                    }
                },
            },
        }
    }

    fn init(
        init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let rows =
            FactoryVecDeque::builder()
                .launch_default()
                .forward(sender.input_sender(), |output| match output {
                    PaletteRowOutput::Activate(generation, revision, accept) => {
                        PaletteMsg::Activate(generation, revision, accept)
                    }
                });
        let model = Self {
            safe_mode: init.safe_mode,
            parent: init.parent,
            keybindings: init.keybindings,
            workflows: init.workflows,
            current_wallpaper: init.current_wallpaper,
            mode: PaletteMode::All,
            history_snapshot: Vec::new(),
            history_opened_at: None,
            opening: PaletteOpeningGeneration::default(),
            sheet: Rc::default(),
            filter_input: crate::find_input::FindInput::default(),
            workflow_target: None,
            history_load: HistoryLoadState::default(),
            query_revision: Rc::default(),
            copy_revision: Rc::default(),
            query: String::new(),
            rows,
        };
        let list_box = model.rows.widget();
        crate::enter_ownership::install_widget(&root);
        let widgets = view_output!();
        model.filter_input.bind(&widgets.filter_entry);
        let revision = model.copy_revision.clone();
        let copy = widgets.copy_command.clone();
        let bindings = model.keybindings.clone();
        let sheet = model.sheet.clone();
        let invalidate = move || {
            Sheet::cancel_action(&sheet);
            revision.set(revision.get().wrapping_add(1));
            if copy.has_css_class("dialog-copied-feedback") {
                reset_copy_hint(&copy, &bindings.borrow());
            }
        };
        widgets.filter_entry.connect_changed({
            let query_revision = model.query_revision.clone();
            let invalidate = invalidate.clone();
            move |_| {
                query_revision.set(query_revision.get().wrapping_add(1));
                invalidate();
            }
        });
        widgets.list_box.connect_row_selected({
            let copy = widgets.copy_command.clone();
            let prefixes = widgets.prefix_hint.clone();
            move |_, row| {
                invalidate();
                let history = row.is_some_and(|row| row.has_css_class("palette-row-history"));
                copy.set_visible(history);
                prefixes.set_visible(!history);
            }
        });
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        let generation = match &msg {
            PaletteMsg::Activate(generation, revision, _)
            | PaletteMsg::AcceptSelected(generation, revision) => {
                // The GTK signal and this queued update can straddle an edit.
                // A later valid query must never inherit an earlier action.
                if *revision != self.query_revision.get() {
                    return;
                }
                Some(*generation)
            }
            PaletteMsg::Search(generation)
            | PaletteMsg::Move(generation, _)
            | PaletteMsg::CopySelected { generation, .. }
            | PaletteMsg::CopyDirectory { generation, .. }
            | PaletteMsg::Close(generation) => Some(*generation),
            _ => None,
        };
        if generation.is_some_and(|generation| !self.opening.accepts(generation)) {
            return;
        }
        match msg {
            PaletteMsg::Toggle {
                workflow_target,
                mode,
                history_path,
                live_history,
            } => {
                // AdwDialog returns focus at the start of the closing animation,
                // but stays parented until the final frame. Present it again if
                // the user reopens during that interval, before more keys arrive.
                if self.opening.active().is_some() {
                    self.close_opening(widgets);
                    self.close_sheet(root, &sender, None);
                    return;
                }
                // Native close may have revoked the opening synchronously,
                // with its cleanup message still behind this reopen.
                self.history_load.close();
                let generation = self.opening.open();
                reset_copy_hint(&widgets.copy_command, &self.keybindings.borrow());
                self.workflow_target = workflow_target;
                self.history_opened_at = palette_data::history_age::now_ms();
                self.mode = mode;
                // History is pane/path specific. Do not briefly expose a stale
                // prior opening while its replacement loads; actions and the
                // workflow cache are enough to present the palette immediately.
                self.history_snapshot.clear();
                self.query.clear();
                root.set_title(title(mode));
                widgets
                    .filter_entry
                    .set_placeholder_text(Some(placeholder(mode)));
                widgets.filter_entry.set_text("");
                let load_history = history_path.is_some() || !live_history.is_empty();
                widgets.history_status.set_label("Loading command history…");
                widgets.history_status.set_visible(load_history);
                self.rebuild_rows();
                self.select_first(widgets);
                let already_mapped = root.is_mapped();
                root.present(Some(&self.parent));
                if !already_mapped || !matches!(self.sheet.take(), Sheet::Ready) {
                    // Register after present, so the native opening tick runs
                    // first. Reopening supersedes any previous delayed action.
                    self.sheet.set(Sheet::Mapping);
                    let sender = sender.clone();
                    let first = Cell::new(true);
                    root.add_tick_callback(move |_, _| {
                        if first.replace(false) {
                            return gtk::glib::ControlFlow::Continue;
                        }
                        sender.input(PaletteMsg::SheetReady(generation));
                        gtk::glib::ControlFlow::Break
                    });
                }
                // During an interrupted close the sheet is already mapped.
                // Leave focus inside GtkText in that case. Calling set_focus
                // would immediately move it to the non-editing wrapper.
                if widgets.filter_entry.grab_focus() && !already_mapped {
                    // The window remembers SearchEntry's internal GtkText.
                    // AdwDialog grabs focus again when the sheet opens. Aim
                    // that grab at SearchEntry, whose focus implementation
                    // preserves the query and selection typed during mapping.
                    root.set_focus(Some(&widgets.filter_entry));
                }

                if !load_history {
                    return;
                }
                let request = HistoryLoadRequest {
                    generation,
                    history_path,
                    live_history,
                };
                if let Some(request) = self.history_load.submit(request) {
                    self.spawn_admitted_history_load(request, &sender, widgets);
                }
            }
            PaletteMsg::SheetReady(generation) => {
                // Logical close invalidates the active generation immediately.
                // Only complete a native close for that same, unreopened sheet.
                if self.opening.sequence == generation {
                    if let Sheet::Closing(output) = self.sheet.take() {
                        self.close_sheet(root, &sender, output);
                    }
                }
            }
            PaletteMsg::Search(_) => self.refresh_filter(widgets),
            PaletteMsg::KeybindingsChanged => {
                self.copy_revision
                    .set(self.copy_revision.get().wrapping_add(1));
                reset_copy_hint(&widgets.copy_command, &self.keybindings.borrow());
            }
            PaletteMsg::HistoryPathChanged => {
                // Invalidate signals and queued loads before touching GTK.
                // A running read still owns its slot until completion, but
                // its generation can no longer publish the old history.
                let was_open = self.opening.active().is_some();
                self.close_opening(widgets);
                self.rows.guard().clear();
                self.query.clear();
                widgets.filter_entry.set_text("");
                if was_open {
                    self.close_sheet(root, &sender, None);
                } else {
                    Sheet::cancel_action(&self.sheet);
                }
            }
            PaletteMsg::WorkflowsChanged => {
                Sheet::cancel_action(&self.sheet);
                if root.parent().is_some() && query_uses_workflows(&self.query, self.mode) {
                    self.rebuild_preserving_selection(widgets);
                }
            }
            PaletteMsg::HistorySnapshotReady { generation, result } => {
                let completion = self
                    .history_load
                    .complete(generation, self.opening.active());
                if !completion.recognized {
                    return;
                }

                if self.opening.accepts(generation) && root.parent().is_some() {
                    match result {
                        Ok(snapshot) => {
                            // Do not destroy and recreate the entire command list
                            // while the dialog is mapping if history cannot
                            // change any of the rows the user is typing into.
                            let refresh = history_affects_rows(
                                &self.query,
                                self.mode,
                                self.history_snapshot.len(),
                                snapshot.len(),
                            );
                            self.history_snapshot = snapshot;
                            widgets.history_status.set_visible(false);
                            if refresh {
                                self.rebuild_preserving_selection(widgets);
                            } else if self.rows.is_empty() {
                                // A successful empty snapshot ends the loading
                                // message without changing the result list.
                                self.sync_empty_state(widgets);
                            }
                        }
                        Err(error) => {
                            log::error!("palette history worker failed: {error}");
                            widgets.history_status.set_label(
                                "Command history could not be loaded; actions and workflows remain available.",
                            );
                            widgets.history_status.set_visible(true);
                        }
                    }
                }

                if let Some(request) = completion.next {
                    self.spawn_admitted_history_load(request, &sender, widgets);
                }
            }
            PaletteMsg::Activate(_, _, accept) => {
                // A click can move focus off a composing editor. Also discard
                // activations queued by a row removed during a delayed search.
                if self.filter_input.resume_preedit() {
                    return;
                }
                self.refresh_filter(widgets);
                if self.rows.iter().any(|row| row.accept == accept) {
                    self.accept(accept, &sender, root, widgets);
                }
            }
            PaletteMsg::Move(_, delta) => {
                self.refresh_filter(widgets);
                let len = self.rows.len() as i32;
                if len == 0 {
                    return;
                }
                let current = widgets
                    .list_box
                    .selected_row()
                    .map(|row| row.index())
                    .unwrap_or(0);
                let next = delta.target(
                    len as usize,
                    current as usize,
                    || widgets.list_scroll.vadjustment().page_size(),
                    |i| {
                        let r = widgets
                            .list_box
                            .row_at_index(i as i32)?
                            .compute_bounds(&widgets.list_box)?;
                        Some((f64::from(r.y()), f64::from(r.height())))
                    },
                );
                if let Some(row) = widgets.list_box.row_at_index(next as i32) {
                    widgets.list_box.select_row(Some(&row));
                    scroll_row_into_view(&widgets.list_scroll, &widgets.list_box, &row);
                }
            }
            PaletteMsg::CopyDirectory { revision, .. } => {
                if revision != self.copy_revision.get()
                    || self.filter_input.resume_preedit()
                    || widgets.history_status.is_visible()
                    || self.query != widgets.filter_entry.text().as_str()
                    || !root.is_mapped()
                {
                    return;
                }
                let query = Query::parse_at(&self.query, self.mode, self.history_opened_at);
                if !query.mode.history_only() {
                    return;
                }
                let directory = widgets
                    .list_box
                    .selected_row()
                    .and_then(|row| self.rows.get(row.index() as usize))
                    .and_then(|row| {
                        palette_data::HistoryItem::directory_for_copy(
                            &self.history_snapshot,
                            &row.accept,
                        )
                    });
                let _ = sender.output(PaletteOutput::CopyHistoryDirectory(
                    directory.unwrap_or_default(),
                    self.workflow_target,
                ));
            }
            PaletteMsg::CopySelected {
                revision, shortcut, ..
            } => {
                if revision == self.copy_revision.get()
                    && (!shortcut || history_copy_enabled(&self.keybindings.borrow()))
                    && !self.filter_input.resume_preedit()
                {
                    // A delayed edit may select a different first match. Show
                    // it first and let the user explicitly copy that result.
                    if self.query == widgets.filter_entry.text().as_str() {
                        self.copy_history_command(widgets, root);
                    } else {
                        self.refresh_filter(widgets);
                    }
                }
            }
            PaletteMsg::AcceptSelected(_, _) => {
                // Return can also come from a row that took focus while the
                // editor still owns an unfinished candidate.
                if self.filter_input.resume_preedit() {
                    return;
                }
                self.refresh_filter(widgets);
                let Some(row) = widgets.list_box.selected_row() else {
                    return;
                };
                let Some(row) = self.rows.get(row.index() as usize) else {
                    return;
                };
                let accept = row.accept.clone();
                self.accept(accept, &sender, root, widgets);
            }
            PaletteMsg::Close(_) => {
                self.close_opening(widgets);
                self.close_sheet(root, &sender, None);
            }
            PaletteMsg::Closed(generation) => {
                if self.opening.sequence == generation {
                    self.close_opening(widgets);
                }
            }
        }
    }
}

fn preserved_selection_index<'a>(
    selected: Option<&Accept>,
    rows: impl Iterator<Item = &'a Accept>,
) -> Option<usize> {
    let selected = selected?;
    rows.enumerate()
        .find_map(|(index, accept)| (accept == selected).then_some(index))
}

impl PaletteModel {
    fn copy_history_command(&self, widgets: &PaletteModelWidgets, root: &adw::Dialog) {
        let button = &widgets.copy_command;
        if !root.is_mapped()
            || !button.is_mapped()
            || widgets.history_status.is_visible()
            || !gtk::prelude::RootExt::focus(&self.parent)
                .is_some_and(|focus| focus.is_ancestor(root))
        {
            return;
        }
        let Some(selected) = widgets
            .list_box
            .selected_row()
            .filter(|row| row.is_mapped())
        else {
            return;
        };
        let Some(row) = self.rows.get(selected.index() as usize) else {
            return;
        };
        let Some(command) =
            palette_data::HistoryItem::command_for_copy(&self.history_snapshot, &row.accept)
        else {
            return;
        };
        button.clipboard().set_text(command);
        button.announce(
            "Command copied",
            gtk::AccessibleAnnouncementPriority::Medium,
        );
        if !button.has_css_class("dialog-copied-feedback") {
            let normal = button.label().unwrap_or_default();
            button.set_label("Copied");
            button.add_css_class("dialog-copied-feedback");
            let button = button.downgrade();
            let revision = self.copy_revision.clone();
            let copied = revision.get();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                if let Some(button) = button.upgrade().filter(|_| revision.get() == copied) {
                    button.set_label(&normal);
                    button.remove_css_class("dialog-copied-feedback");
                }
            });
        }
    }

    fn spawn_admitted_history_load(
        &mut self,
        request: HistoryLoadRequest,
        sender: &ComponentSender<Self>,
        widgets: &PaletteModelWidgets,
    ) {
        let generation = request.generation;
        if let Err(error) = spawn_history_snapshot_load(
            sender.clone(),
            request,
            self.history_load.cancelled.clone(),
        ) {
            self.history_load.spawn_failed(generation);
            let error = crate::review_input::safe_inline_display(&error.to_string(), 1024);
            log::warn!("could not start palette history worker: {error}");
            if self.opening.accepts(generation) {
                widgets.history_status.set_label(&format!(
                    "Command history could not load in the background; actions and workflows remain available. {error}"
                ));
                widgets.history_status.set_visible(true);
            }
        }
    }

    // On a keyboard action, apply any text still waiting on the delayed
    // search signal. Ignore its subsequent refresh so navigation stays put.
    fn refresh_filter(&mut self, widgets: &PaletteModelWidgets) {
        let query = widgets.filter_entry.text();
        if self.query == query.as_str() {
            return;
        }
        self.query = query.to_string();
        self.rebuild_rows();
        self.select_first(widgets);
    }

    fn rebuild_rows(&mut self) {
        let Some(generation) = self.opening.active() else {
            return;
        };
        let Some(mut query) = filter_query(&self.query, self.mode) else {
            self.rows.guard().clear();
            return;
        };
        query.opened_at = self.history_opened_at;
        let mut entries = palette_data::gather(
            &query,
            &self.keybindings.borrow(),
            &self.history_snapshot,
            &self.workflows.borrow(),
            200,
        );
        palette_data::mark_current_wallpaper(&mut entries, (self.current_wallpaper)());
        let mut rows = self.rows.guard();
        rows.clear();
        for mut entry in entries {
            if self.safe_mode && matches!(entry.accept, Accept::SetWallpaper(_)) {
                entry.accept = Accept::Unavailable;
                entry.sublabel = Some("Wallpaper changes are unavailable in safe mode".into());
            }
            if self.safe_mode
                && matches!(&entry.accept, Accept::Action(action) if !action.available_in_safe_mode())
            {
                continue;
            }
            rows.push_back(PaletteRowInit {
                entry,
                generation,
                query_revision: self.query_revision.clone(),
            });
        }
    }

    fn rebuild_preserving_selection(&mut self, widgets: &PaletteModelWidgets) {
        let selected = widgets.list_box.selected_row().and_then(|row| {
            self.rows
                .get(row.index() as usize)
                .map(|row| row.accept.clone())
        });
        self.rebuild_rows();
        let index =
            preserved_selection_index(selected.as_ref(), self.rows.iter().map(|row| &row.accept));
        if let Some(row) = index.and_then(|index| widgets.list_box.row_at_index(index as i32)) {
            self.sync_empty_state(widgets);
            widgets.list_box.select_row(Some(&row));
            scroll_row_into_view(&widgets.list_scroll, &widgets.list_box, &row);
        } else {
            self.select_first(widgets);
        }
    }

    fn sync_empty_state(&self, widgets: &PaletteModelWidgets) {
        let count = self.rows.len();
        let empty = count == 0;
        let mut show_empty = empty;
        if empty && self.query.len() > MAX_FILTER_BYTES {
            widgets.empty_state.set_label(&format!(
                "Filter too long. Shorten it to {MAX_FILTER_BYTES} UTF-8 bytes or fewer."
            ));
        } else if empty {
            let query = Query::parse_at(&self.query, self.mode, self.history_opened_at);
            if query.mode.history_only() {
                show_empty = !widgets.history_status.is_visible();
            }
            widgets.empty_state.set_label(match query.mode {
                PaletteMode::LiteralHistory if query.text.is_empty() => {
                    "Enter case-sensitive command text after @="
                }
                PaletteMode::LiteralHistory => "No history commands contain this exact text",
                PaletteMode::LiteralFailedHistory if query.text.is_empty() => {
                    "Enter case-sensitive command text after @!= to search saved failures"
                }
                PaletteMode::LiteralFailedHistory => "No failed commands in saved history contain this exact text",
                PaletteMode::FailedHistory if query.text.is_empty() => {
                    "No failed commands in saved history"
                }
                PaletteMode::FailedHistory => "No matching failed commands in saved history",
                PaletteMode::InvalidExitHistory => "Use exit codes from 0 to 255 without spaces, e.g. @exit:1,101,126-127 (max 64 characters)",
                PaletteMode::InvalidAgeHistory => palette_data::history_age::HINT,
                PaletteMode::InvalidCwdHistory => "Enter a folder after @cwd: or @目录： and quote spaces, e.g. @cwd:\"my project\" cargo",
                PaletteMode::DuplicateHistoryFilter => "Use each filter once, e.g. @cwd:project exit:1,101 =cargo test",
                PaletteMode::FilteredHistory { literal: true, .. } if query.text.is_empty() => {
                    "Enter case-sensitive command text after ="
                }
                PaletteMode::FilteredHistory { codes: Some(_), .. } if query.cwd.is_some() => "No matching saved commands. Check the exit codes and directory case.",
                PaletteMode::FilteredHistory { codes: Some(_), .. } => "No saved commands match the requested exit codes",
                PaletteMode::FilteredHistory { .. } => "No matching saved commands. Check the directory’s spelling and case.",
                _ => {
                    "No matches — try > commands, @ history, @! failures, @= exact text, @!= exact text in failures, : workflows, or ? AI"
                }
            });
        }
        widgets.empty_state.set_visible(show_empty);
        widgets.list_scroll.set_visible(!empty);
        widgets.count_label.set_label(&match count {
            0 => "0 results".to_string(),
            1 => "1 result".to_string(),
            n => format!("{n} results"),
        });
    }

    fn select_first(&self, widgets: &PaletteModelWidgets) {
        self.sync_empty_state(widgets);
        let first = widgets.list_box.row_at_index(0);
        widgets.list_box.select_row(first.as_ref());
        widgets
            .list_scroll
            .vadjustment()
            .set_value(widgets.list_scroll.vadjustment().lower());
    }

    fn close_opening(&mut self, widgets: &PaletteModelWidgets) {
        self.opening.close();
        self.history_load.close();
        self.history_snapshot.clear();
        self.workflow_target = None;
        widgets.history_status.set_visible(false);
    }

    fn close_sheet(
        &self,
        root: &adw::Dialog,
        sender: &ComponentSender<Self>,
        output: Option<PaletteOutput>,
    ) {
        if !matches!(self.sheet.take(), Sheet::Ready) {
            self.sheet.set(Sheet::Closing(output));
            return;
        }
        root.force_close();
        if let Some(output) = output {
            let _ = sender.output(output);
        }
    }

    fn accept(
        &mut self,
        accept: Accept,
        sender: &ComponentSender<Self>,
        root: &adw::Dialog,
        widgets: &PaletteModelWidgets,
    ) {
        if !accept.is_available() {
            return;
        }
        if self.safe_mode && matches!(accept, Accept::SetWallpaper(_)) {
            return;
        }
        let workflow_target = self.workflow_target;
        let output = match accept {
            Accept::Action(
                action @ (Action::OpenCodexCli
                | Action::OpenAgyCli
                | Action::ResumeCodexCli
                | Action::ResumeAgyCli),
            ) => PaletteOutput::OpenCliTab(action, workflow_target),
            Accept::Action(Action::QuickSelect) => PaletteOutput::QuickSelect(workflow_target),
            Accept::Action(Action::CopyCurrentDirectory) => {
                PaletteOutput::CopyCurrentDirectory(workflow_target)
            }
            Accept::Action(Action::AsciiOrganismHello) => {
                PaletteOutput::AsciiOrganismHello(workflow_target)
            }
            Accept::Action(Action::InspectAsciiOrganism) => {
                PaletteOutput::InspectAsciiOrganism(workflow_target)
            }
            Accept::Action(Action::ExpandVteCompanion) => {
                PaletteOutput::SetVteCompanionExpanded(workflow_target, true)
            }
            Accept::Action(Action::CollapseVteCompanion) => {
                PaletteOutput::SetVteCompanionExpanded(workflow_target, false)
            }
            Accept::Action(action) => PaletteOutput::Action(action),
            Accept::SetWallpaper(theme) => PaletteOutput::SetWallpaper(theme),
            Accept::Unavailable => return,
            Accept::TypeCommand(command) => {
                PaletteOutput::TypeCommand(command.to_string(), workflow_target)
            }
            Accept::AskAi(query) => PaletteOutput::AskAi(query),
            Accept::RunWorkflow(path) => PaletteOutput::RunWorkflow(path, workflow_target),
        };
        if matches!(output, PaletteOutput::OpenCliTab(..)) {
            // No draft is inserted. Keep repeats of the confirming key out
            // of the new PTY without claiming a future press if the release
            // arrived before this queued palette action.
            crate::enter_ownership::claim_pressed();
        } else {
            crate::enter_ownership::claim_held();
        }
        self.close_opening(widgets);
        self.close_sheet(root, sender, Some(output));
    }
}

fn spawn_history_snapshot_load(
    sender: ComponentSender<PaletteModel>,
    request: HistoryLoadRequest,
    cancelled: Arc<AtomicBool>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("anvil-palette-history".to_string())
        .spawn(move || {
            let HistoryLoadRequest {
                generation,
                history_path,
                live_history,
            } = request;
            let result = std::panic::catch_unwind(|| {
                palette_data::load_history_snapshot(
                    history_path.as_deref(),
                    &live_history,
                    &cancelled,
                )
            })
            .map_err(|_| "command-history loader panicked".to_string());
            sender.input(PaletteMsg::HistorySnapshotReady { generation, result });
        })
        .map(|_| ())
}

fn title(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::All => "Palette",
        PaletteMode::Commands => "Command Palette",
        PaletteMode::History
        | PaletteMode::LiteralHistory
        | PaletteMode::FilteredHistory { .. }
        | PaletteMode::InvalidCwdHistory
        | PaletteMode::InvalidAgeHistory
        | PaletteMode::DuplicateHistoryFilter
        | PaletteMode::InvalidExitHistory => "History",
        PaletteMode::FailedHistory | PaletteMode::LiteralFailedHistory => "Failed commands",
        PaletteMode::Ai => "Ask AI",
        PaletteMode::Workflows => "Workflows",
    }
}

fn history_affects_rows(query: &str, mode: PaletteMode, old: usize, new: usize) -> bool {
    if old == 0 && new == 0 {
        return false;
    }
    filter_query(query, mode)
        .is_some_and(|query| query.mode == PaletteMode::All || query.mode.history_only())
}

fn query_uses_workflows(query: &str, default_mode: PaletteMode) -> bool {
    filter_query(query, default_mode)
        .is_some_and(|query| matches!(query.mode, PaletteMode::All | PaletteMode::Workflows))
}

fn placeholder(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::All => "Search everything…  (> commands, @ history, : workflows, ? AI)",
        PaletteMode::Commands => "Search commands…  (@ history, : workflows, ? AI)",
        PaletteMode::History => "Search history…  (within:24h, older:7d, cwd:project exit:101)",
        PaletteMode::LiteralHistory => "Find exact text in commands…",
        PaletteMode::FailedHistory => "Search failed commands in saved history…",
        PaletteMode::LiteralFailedHistory => "Find exact text in failed commands…",
        PaletteMode::FilteredHistory { .. }
        | PaletteMode::InvalidExitHistory
        | PaletteMode::InvalidAgeHistory
        | PaletteMode::InvalidCwdHistory
        | PaletteMode::DuplicateHistoryFilter => "Filter saved commands by directory or exit code…",
        PaletteMode::Ai => "Describe what you want…",
        PaletteMode::Workflows => "Search workflows…  (> commands, @ history)",
    }
}

fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
pub(crate) fn exercise_companion_presentation_palette(
    parent: &gtk::Window,
    terminal: &gtk::Widget,
    current_target: Rc<Cell<Option<u64>>>,
    apply: Rc<dyn Fn(Option<u64>, bool)>,
    expanded: Rc<dyn Fn() -> bool>,
    settle: &impl Fn(std::time::Duration),
) {
    use std::time::Duration;
    let outputs = Rc::new(RefCell::new(Vec::new()));
    let palette = PaletteModel::builder()
        .launch(PaletteInit {
            safe_mode: false,
            parent: parent.clone(),
            keybindings: Rc::new(RefCell::new(KeybindingMap::from_defaults())),
            workflows: Rc::new(RefCell::new(Vec::new())),
            current_wallpaper: Rc::new(|| crate::welcome_scene::WelcomeTheme::Winter),
        })
        .connect_receiver({
            let outputs = outputs.clone();
            move |_, output| {
                if let PaletteOutput::SetVteCompanionExpanded(target, desired) = output {
                    outputs.borrow_mut().push((target, desired));
                    apply(target, desired);
                } else {
                    panic!("unexpected palette output");
                }
            }
        });
    let wait_for = |stage: &str, deadline: std::time::Instant, ready: &dyn Fn() -> bool| {
        while !ready() && std::time::Instant::now() < deadline {
            settle(Duration::from_millis(10));
        }
        assert!(ready(), "palette native stage did not settle: {stage}");
    };
    let toggle = || {
        palette.emit(PaletteMsg::Toggle {
            workflow_target: Some(42),
            mode: PaletteMode::All,
            history_path: None,
            live_history: Vec::new(),
        });
    };
    let open = || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        assert!(terminal.grab_focus());
        toggle();
        // AdwDialog opens and grabs focus on a later frame, after mapping.
        // Wait for the actual filter descendant before sending a real key.
        let filter_ready = || {
            palette.widget().is_mapped()
                && palette.widget().parent().is_some()
                && gtk::prelude::RootExt::focus(parent).is_some_and(|focus| {
                    let widgets = palette.widgets();
                    focus == *widgets.filter_entry.upcast_ref::<gtk::Widget>()
                        || focus.is_ancestor(&widgets.filter_entry)
                })
        };
        wait_for("filter ready", deadline, &filter_ready);
        // Type before the sheet has settled. A second grab on GtkText
        // would select the prefix and the next character would erase it.
        {
            let widgets = palette.widgets();
            widgets.filter_entry.set_text("codex");
            widgets.filter_entry.set_position(-1);
        }
        // Toggle explicitly focuses the filter before AdwDialog's second map
        // tick opens the sheet. Two actual after-paint frames occur after those
        // update-phase ticks, unlike mapped/focus alone or a fixed sleep.
        struct PaintObserver {
            clock: gtk::gdk::FrameClock,
            handler: Option<gtk::glib::SignalHandlerId>,
        }
        impl Drop for PaintObserver {
            fn drop(&mut self) {
                if let Some(handler) = self.handler.take() {
                    self.clock.disconnect(handler);
                }
            }
        }
        let clock = palette.widget().frame_clock().expect("mapped dialog clock");
        let paints = Rc::new(Cell::new(0u32));
        let handler = clock.connect_after_paint({
            let paints = paints.clone();
            move |_| paints.set(paints.get().saturating_add(1))
        });
        let observer = PaintObserver {
            clock,
            handler: Some(handler),
        };
        while paints.get() < 2 && std::time::Instant::now() < deadline {
            palette.widget().queue_draw();
            settle(Duration::from_millis(10));
        }
        drop(observer);
        assert!(
            paints.get() >= 2,
            "dialog did not complete two native paints"
        );
        assert!(filter_ready(), "dialog lost filter focus before the key");
        let widgets = palette.widgets();
        assert_eq!(widgets.filter_entry.text().as_str(), "codex");
        assert_eq!(widgets.filter_entry.position(), 5);
        assert!(widgets.filter_entry.selection_bounds().is_none());
    };
    let key = |keyval: u32| {
        let controllers = palette.widget().observe_controllers();
        let controller = (0..controllers.n_items())
            .find_map(|index| {
                controllers
                    .item(index)
                    .and_then(|c| c.downcast::<gtk::EventControllerKey>().ok())
                    .filter(|c| c.name().as_deref() == Some("anvil-palette-keyboard"))
            })
            .expect("production palette key controller");
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[&keyval, &0u32, &gtk::gdk::ModifierType::empty()]
        ));
        wait_for(
            "closed and terminal focus restored",
            std::time::Instant::now() + Duration::from_secs(3),
            &|| {
                !palette.widget().is_mapped()
                    && palette.widget().parent().is_none()
                    && gtk::prelude::RootExt::focus(parent)
                        .is_some_and(|focus| focus == *terminal || focus.is_ancestor(terminal))
            },
        );
    };
    open();
    // Queue close and reopen without allowing an animation frame in between.
    // The old query must disappear and the new filter must own typing.
    toggle();
    toggle();
    wait_for(
        "reopened during close",
        std::time::Instant::now() + Duration::from_secs(3),
        &|| {
            let widgets = palette.widgets();
            palette.widget().is_mapped()
                && widgets.filter_entry.text().is_empty()
                && gtk::prelude::RootExt::focus(parent)
                    .is_some_and(|focus| focus.is_ancestor(&widgets.filter_entry))
        },
    );
    palette
        .widgets()
        .filter_entry
        .set_text("Expand VTE neutral companion");
    key(0xff0d); // Actual production Return handler, including delayed search.
    assert_eq!(&*outputs.borrow(), &[(Some(42), true)]);
    assert!(
        expanded(),
        "force_close must return native focus before the accepted action"
    );
    assert!(gtk::prelude::RootExt::focus(parent)
        .is_some_and(|focus| focus == *terminal || focus.is_ancestor(terminal)));
    open();
    palette
        .widgets()
        .filter_entry
        .set_text("Collapse VTE neutral companion");
    key(0xff1b); // Escape cancels without changing presentation.
    assert!(expanded());
    assert_eq!(outputs.borrow().len(), 1);
    open();
    palette
        .widgets()
        .filter_entry
        .set_text("Collapse VTE neutral companion");
    current_target.set(Some(99));
    key(0xff0d);
    assert_eq!(outputs.borrow().last(), Some(&(Some(42), false)));
    assert!(expanded(), "old opening target cannot change the new pane");
    current_target.set(Some(42));
    open();
    palette
        .widgets()
        .filter_entry
        .set_text("Collapse VTE neutral companion");
    key(0xff0d);
    assert!(!expanded());
    drop(palette);
}

#[cfg(test)]
mod tests {
    use super::{HistoryLoadRequest, HistoryLoadState, PaletteOpeningGeneration};

    #[test]
    fn filter_limit_checks_raw_bytes_before_parsing_any_palette_mode() {
        use super::*;

        for prefix in [
            "",
            ">",
            ":",
            "?",
            "@",
            "@!",
            "@=",
            "@!=",
            "@exit:0 ",
            "@退出码：101 =",
            "@cwd:project ",
            "@目录：“my project” =",
            "@cwd:\"my project\" exit:1,101 =",
            "@退出码：1 目录：项目 ",
        ] {
            let raw = format!(
                "{prefix}{}界",
                " ".repeat(MAX_FILTER_BYTES - prefix.len() - "界".len())
            );
            assert_eq!(filter_query(&raw, PaletteMode::All).unwrap().text, "界");
            let overlong = format!("{raw}x");
            assert!(filter_query(&overlong, PaletteMode::All).is_none());
            assert!(!query_uses_workflows(&overlong, PaletteMode::All));
            assert!(!history_affects_rows(&overlong, PaletteMode::All, 0, 2));
        }
    }

    #[test]
    #[ignore = "requires a private GTK display"]
    fn composition_and_pending_filters_cannot_activate_stale_results() {
        use super::*;
        use gtk::gdk::{Key, ModifierType as Mods};
        use std::time::{Duration, Instant};

        #[track_caller]
        fn wait(ready: &dyn Fn() -> bool) {
            let stop = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < stop, "palette did not settle");
                if !gtk::glib::MainContext::default().iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        adw::init().unwrap();
        let parent = adw::Window::builder()
            .default_width(800)
            .default_height(600)
            .build();
        parent.present();
        let outputs = Rc::new(RefCell::new(Vec::new()));
        let bindings = Rc::new(RefCell::new(KeybindingMap::from_defaults()));
        let palette = PaletteModel::builder()
            .launch(PaletteInit {
                safe_mode: false,
                parent: parent.clone().upcast(),
                keybindings: bindings.clone(),
                workflows: Rc::new(RefCell::new(Vec::new())),
                current_wallpaper: Rc::new(|| crate::welcome_scene::WelcomeTheme::Winter),
            })
            .connect_receiver({
                let outputs = outputs.clone();
                move |_, output| outputs.borrow_mut().push(output)
            });
        palette.emit(PaletteMsg::Toggle {
            workflow_target: Some(42),
            mode: PaletteMode::Commands,
            history_path: None,
            live_history: Vec::new(),
        });
        let filter = palette.widgets().filter_entry.clone();
        let list = palette.widgets().list_box.clone();
        let copy = palette.widgets().copy_command.clone();
        let text = filter.delegate().and_downcast::<gtk::Text>().unwrap();
        wait(&|| text.is_mapped() && text.is_focus() && list.selected_row().is_some());
        let controllers = palette.widget().observe_controllers();
        let controller = (0..controllers.n_items())
            .find_map(|i| {
                controllers
                    .item(i)
                    .and_downcast::<gtk::EventControllerKey>()
                    .filter(|c| c.name().as_deref() == Some("anvil-palette-keyboard"))
            })
            .unwrap();
        let press = |key: Key, mods: Mods| {
            controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods])
        };
        let clipboard = || {
            gtk::glib::MainContext::default()
                .block_on(parent.clipboard().read_text_future())
                .unwrap()
                .unwrap()
        };
        let copy_mods = Mods::CONTROL_MASK | Mods::SHIFT_MASK;
        parent.clipboard().set_text("untouched");
        assert!(!copy.is_visible());
        assert!(press(Key::C, copy_mods));
        text.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        for key in [
            gtk::gdk::Key::Return,
            gtk::gdk::Key::KP_Enter,
            gtk::gdk::Key::Escape,
            gtk::gdk::Key::Up,
            gtk::gdk::Key::Down,
        ] {
            assert!(!controller.emit_by_name::<bool>(
                "key-pressed",
                &[&key, &0u32, &gtk::gdk::ModifierType::empty()],
            ));
        }
        let row = list
            .selected_row()
            .unwrap()
            .downcast::<adw::ActionRow>()
            .unwrap();
        assert!(row.grab_focus());
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Return,
                &0u32,
                &gtk::gdk::ModifierType::empty()
            ],
        ));
        wait(&|| text.is_focus());
        assert!(outputs.borrow().is_empty());
        assert!(row.grab_focus());
        row.emit_by_name::<()>("activated", &[]);
        wait(&|| text.is_focus());
        text.emit_by_name::<()>("preedit-changed", &[&""]);
        // Click before the delayed search signal. The old action must not
        // execute, and the newly rendered row must still accept activation.
        filter.set_text("快速提取");
        row.emit_by_name::<()>("activated", &[]);
        wait(&|| list.selected_row().is_some_and(|new| new != row));
        assert!(outputs.borrow().is_empty());
        list.selected_row()
            .unwrap()
            .emit_by_name::<()>("activated", &[]);
        wait(&|| !outputs.borrow().is_empty());
        assert!(matches!(
            outputs.borrow().as_slice(),
            [PaletteOutput::QuickSelect(Some(42))]
        ));
        assert_eq!(clipboard(), "untouched");

        // Reopen on another pane. An empty literal query must not recall
        // anything. Enter after a new query can only insert the matching text.
        wait(&|| palette.widget().parent().is_none());
        let long = format!("printf '<&>' {} --完整", "界".repeat(4096));
        palette.emit(PaletteMsg::Toggle {
            workflow_target: Some(43),
            mode: PaletteMode::History,
            history_path: None,
            live_history: vec![
                "git  status".into(),
                "git status --short".into(),
                long.clone(),
            ],
        });
        wait(&|| text.is_mapped() && text.is_focus());
        filter.set_text("@!");
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("No failed commands")
                && !widgets.history_status.is_visible()
                && list.selected_row().is_none()
        });
        filter.set_text("@=");
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("@=")
                && !widgets.history_status.is_visible()
                && list.selected_row().is_none()
        });
        filter.set_text("@=git status");
        wait(&|| list.selected_row().is_some() && list.row_at_index(1).is_none());
        assert!(copy.is_visible());

        // The native buffer can drop the suffix and leave a valid literal
        // match. Even before search-changed, no action may use that prefix.
        let stale = list.selected_row().unwrap();
        let oversized = format!(
            "@={}git statusNO-MATCH",
            " ".repeat(65_534 - "@=git status".len())
        );
        parent.clipboard().set_text(&oversized);
        filter.select_region(0, -1);
        text.emit_paste_clipboard();
        wait(&|| filter.text().len() > MAX_FILTER_BYTES);
        parent.clipboard().set_text("untouched");
        assert!(press(Key::Return, Mods::empty()));
        stale.emit_by_name::<()>("activated", &[]);
        copy.emit_clicked();
        assert!(press(Key::C, copy_mods));
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("Filter too long")
                && !copy.is_visible()
                && list.row_at_index(0).is_none()
                && list.selected_row().is_none()
        });
        assert_eq!(clipboard(), "untouched");
        assert_eq!(outputs.borrow().len(), 1);
        // Don't yield (even to a clipboard read) between the invalid Enter
        // and this valid replacement. The queued key must not insert it.
        assert!(press(Key::KP_Enter, Mods::empty()));
        filter.set_text("@=git status");
        wait(&|| list.selected_row().is_some() && copy.is_visible());
        assert!(!palette.widgets().empty_state.is_visible());
        assert!(palette.model().opening.active().is_some());

        // A row signal also crosses a queue. Even when the same command
        // matches both queries, an intervening edit cancels the click.
        list.selected_row()
            .unwrap()
            .emit_by_name::<()>("activated", &[]);
        filter.set_text("@=--short");
        wait(&|| palette.model().query == "@=--short");
        assert!(palette.model().opening.active().is_some());
        assert_eq!(outputs.borrow().len(), 1);

        // A copy in the delay between editing and search-changed can use
        // neither the old selection nor the unseen replacement.
        filter.set_text("@=--完整");
        assert!(press(Key::C, copy_mods));
        wait(&|| {
            list.selected_row()
                .and_downcast::<adw::ActionRow>()
                .is_some_and(|row| row.title().contains(" … ") && row.title().ends_with("--完整"))
        });
        assert_eq!(clipboard(), "untouched");
        text.emit_by_name::<()>("preedit-changed", &[&"zhong"]);
        assert!(!press(Key::C, copy_mods));
        assert!(list.selected_row().unwrap().grab_focus());
        copy.emit_clicked();
        wait(&|| text.is_focus());
        assert_eq!(clipboard(), "untouched");
        text.emit_by_name::<()>("preedit-changed", &[&""]);
        filter.select_region(4, 6);
        assert!(!press(Key::c, Mods::CONTROL_MASK));
        text.emit_copy_clipboard();
        assert_eq!(clipboard(), "完整");
        assert!(!press(Key::C, copy_mods | Mods::ALT_MASK));
        assert!(press(Key::C, copy_mods | Mods::LOCK_MASK));
        wait(&|| copy.label().as_deref() == Some("Copied"));
        assert_eq!(clipboard(), long);
        assert!(text.is_focus());
        assert_eq!(filter.selection_bounds(), Some((4, 6)));
        assert_eq!(filter.text(), "@=--完整");
        assert_eq!(outputs.borrow().len(), 1);
        // A fresh Return should apply the current edit immediately. The
        // previous selection disappearing is not another query edit.
        filter.set_text("@=git status");
        assert!(press(Key::Return, Mods::empty()));
        list.unselect_all();
        assert!(copy.label().unwrap().contains("Ctrl+Shift+C"));
        wait(&|| outputs.borrow().len() >= 2);
        assert!(matches!(
            outputs.borrow().as_slice(),
            [PaletteOutput::QuickSelect(Some(42)), PaletteOutput::TypeCommand(command, Some(43))]
                if command == "git status --short"
        ));

        // A saved failure can have the same text as a live command. Retire
        // both the row and its activation when the history source changes.
        wait(&|| palette.widget().parent().is_none());
        let path = std::env::temp_dir().join(format!("palette-{}.jsonl", uuid::Uuid::new_v4()));
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                serde_json::json!({"command": "cargo test --release", "exit_code": 101, "cwd": "/work/my project"}),
                serde_json::json!({"command": "cargo check", "exit_code": 0, "cwd": "/work/other"}),
                serde_json::json!({"command": long, "exit_code": 3}),
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let open_failures = |target, query: &str| {
            palette.emit(PaletteMsg::Toggle {
                workflow_target: Some(target),
                mode: PaletteMode::Commands,
                history_path: Some(path.clone()),
                live_history: vec!["cargo test --release".into(), "cargo build".into()],
            });
            wait(&|| text.is_mapped() && text.is_focus());
            filter.set_text(query);
            wait(&|| {
                list.selected_row()
                    .and_downcast::<adw::ActionRow>()
                    .is_some_and(|row| {
                        row.title() == "cargo test --release"
                            && row.subtitle().is_some_and(|s| s.contains("exit 101"))
                    })
                    && list.row_at_index(1).is_none()
            });
        };
        open_failures(43, "@!cargo");
        // Neither the old fuzzy match nor a successful command can be
        // recalled while switching to a more restrictive literal search.
        filter.set_text("@!=");
        assert!(press(Key::C, copy_mods));
        assert!(press(Key::Return, Mods::empty()));
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("@!=")
                && !copy.is_visible()
                && list.selected_row().is_none()
        });
        filter.set_text("@!=cargo check");
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("No failed commands")
                && widgets.empty_state.label().contains("exact text")
                && list.selected_row().is_none()
        });
        assert_eq!(clipboard(), long);
        assert_eq!(outputs.borrow().len(), 2);
        filter.set_text("@退出码：0 =cargo check");
        wait(&|| {
            list.selected_row()
                .and_downcast::<adw::ActionRow>()
                .is_some_and(|row| {
                    row.title() == "cargo check"
                        && row.subtitle().is_some_and(|s| s.contains("exit 0"))
                })
                && list.row_at_index(1).is_none()
        });
        // While the delayed search signal is pending, invalid input cannot
        // use the selected zero-status row or a clipped three-digit prefix.
        filter.set_text("@exit:1010");
        assert!(press(Key::C, copy_mods));
        assert!(press(Key::Return, Mods::empty()));
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("0 to 255")
                && !copy.is_visible()
                && list.selected_row().is_none()
        });
        assert_eq!(clipboard(), long);
        assert_eq!(outputs.borrow().len(), 2);
        filter.set_text("@目录：“my project” =cargo");
        wait(&|| {
            list.selected_row()
                .and_downcast::<adw::ActionRow>()
                .is_some_and(|row| {
                    row.title() == "cargo test --release"
                        && row.subtitle().is_some_and(|s| s.contains("my project"))
                })
                && list.row_at_index(1).is_none()
        });
        filter.set_text("@cwd:\"my project");
        assert!(press(Key::C, copy_mods));
        assert!(press(Key::Return, Mods::empty()));
        wait(&|| {
            let widgets = palette.widgets();
            widgets.empty_state.is_visible()
                && widgets.empty_state.label().contains("@cwd:")
                && list.selected_row().is_none()
                && !copy.is_visible()
        });
        assert_eq!(clipboard(), long);
        assert_eq!(outputs.borrow().len(), 2);
        // Even during the debounce, invalidating either filter must prevent
        // copying or activating the selected row from the last valid pair.
        for (invalid, hint) in [
            ("@cwd:\"my project\" exit:1010", "0 to 255"),
            ("@exit:101 目录：“my project", "@cwd:"),
            ("@cwd:\"my project\" exit:101 退出码：1", "each filter once"),
        ] {
            filter.set_text("@cwd:\"my project\" exit:1,101 =cargo test");
            wait(&|| {
                list.selected_row()
                    .and_downcast::<adw::ActionRow>()
                    .is_some_and(|row| row.title() == "cargo test --release")
                    && copy.is_visible()
            });
            filter.set_text(invalid);
            assert!(press(Key::C, copy_mods));
            assert!(press(Key::Return, Mods::empty()));
            wait(&|| {
                let widgets = palette.widgets();
                widgets.empty_state.is_visible()
                    && widgets.empty_state.label().contains(hint)
                    && list.selected_row().is_none()
                    && !copy.is_visible()
            });
            assert_eq!(clipboard(), long);
            assert_eq!(outputs.borrow().len(), 2);
        }
        filter.set_text("@退出码：0 目录：other cargo");
        wait(&|| {
            list.selected_row()
                .and_downcast::<adw::ActionRow>()
                .is_some_and(|row| {
                    row.title() == "cargo check"
                        && row.subtitle().is_some_and(|s| s.contains("exit 0"))
                })
                && list.row_at_index(1).is_none()
        });
        assert!(press(Key::C, copy_mods));
        wait(&|| clipboard() == "cargo check");
        assert_eq!(outputs.borrow().len(), 2);
        parent.clipboard().set_text("before literal failure");
        filter.set_text("@!=--完整");
        wait(&|| {
            list.selected_row()
                .and_downcast::<adw::ActionRow>()
                .is_some_and(|row| {
                    row.title().contains(" … ")
                        && row.title().ends_with("--完整")
                        && row.subtitle().is_some_and(|s| s.contains("exit 3"))
                })
        });
        assert!(press(Key::C, copy_mods));
        wait(&|| copy.label().as_deref() == Some("Copied"));
        assert_eq!(clipboard(), long);
        assert!(text.is_focus());
        assert_eq!(outputs.borrow().len(), 2);

        // Close from the native header after opening ticks complete, but
        // before queued keyboard input can run. Focus can linger in the
        // old sheet even after the native dialog reports it has closed.
        filter.set_text("@!=cargo test");
        wait(&|| {
            let model = palette.model();
            let state = model.sheet.take();
            let ready = matches!(state, Sheet::Ready);
            model.sheet.set(state);
            ready
                && list
                    .selected_row()
                    .and_downcast::<adw::ActionRow>()
                    .is_some_and(|row| row.title() == "cargo test --release")
        });
        assert!(press(Key::C, copy_mods));
        assert!(press(Key::Return, Mods::empty()));
        palette.widget().force_close();
        wait(&|| palette.widget().parent().is_none());
        assert_eq!(clipboard(), long);
        assert_eq!(outputs.borrow().len(), 2);
        open_failures(44, "@exit:101 =cargo");
        let stale = list.selected_row().unwrap();
        palette.emit(PaletteMsg::HistoryPathChanged);
        assert!(press(Key::c, copy_mods));
        wait(&|| palette.widget().parent().is_none());
        assert!(filter.text().is_empty() && list.row_at_index(0).is_none());
        assert_eq!(clipboard(), long);
        assert!(!press(Key::C, copy_mods));
        palette.emit(PaletteMsg::HistoryPathChanged);
        open_failures(45, "@!=cargo test");
        std::fs::remove_file(path).unwrap();
        stale.emit_by_name::<()>("activated", &[]);
        // A repeated palette-opening key must not copy anything. A hot
        // remap must also invalidate a keyboard copy still in the queue.
        assert!(press(Key::C, copy_mods));
        for action in [
            "open_history_palette",
            "open_palette",
            "open_workflows",
            "toggle_command_palette",
        ] {
            let table = format!("copy = false\n{action} = \"Ctrl+Shift+C\"")
                .parse::<toml::Table>()
                .unwrap();
            *bindings.borrow_mut() = KeybindingMap::from_user_overrides(&table).unwrap();
            assert!(!history_copy_enabled(&bindings.borrow()));
        }
        *bindings.borrow_mut() =
            KeybindingMap::from_user_overrides(&"copy = false".parse::<toml::Table>().unwrap())
                .unwrap();
        palette.emit(PaletteMsg::KeybindingsChanged);
        wait(&|| copy.label().as_deref() == Some("Copy command"));
        assert!(!press(Key::C, copy_mods));
        assert_eq!(clipboard(), long);
        copy.emit_clicked();
        wait(&|| copy.label().as_deref() == Some("Copied"));
        assert_eq!(clipboard(), "cargo test --release");
        assert!(text.is_focus());
        assert_eq!(outputs.borrow().len(), 2);
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Return,
                &0u32,
                &gtk::gdk::ModifierType::empty()
            ],
        ));
        wait(&|| outputs.borrow().len() >= 3);
        assert!(matches!(
            outputs.borrow().as_slice(),
            [_, _, PaletteOutput::TypeCommand(command, Some(45))] if command == "cargo test --release"
        ));
        wait(&|| palette.widget().parent().is_none());

        // Race the initial native sheet ticks on a reused dialog. A source
        // revocation before the native close must discard any pending action.
        for revoke in [true, false] {
            palette.emit(PaletteMsg::Toggle {
                workflow_target: Some(46),
                mode: PaletteMode::Commands,
                history_path: None,
                live_history: Vec::new(),
            });
            wait(&|| palette.model().opening.active().is_some());
            filter.set_text("快速提取");
            assert!(press(Key::Return, Mods::empty()));
            if revoke {
                palette.emit(PaletteMsg::HistoryPathChanged);
            }
            wait(&|| palette.widget().parent().is_none());
            if revoke {
                assert_eq!(outputs.borrow().len(), 3);
            } else {
                assert!(matches!(
                    outputs.borrow().as_slice(),
                    [_, _, _, PaletteOutput::QuickSelect(Some(46))]
                ));
            }
        }
        parent.close();
    }

    #[test]
    #[ignore = "requires DISPLAY; run on its own GTK main thread"]
    fn opening_editor_selects_to_bounds_and_routes_clipboard_once() {
        use gtk::gdk::{Key, ModifierType};
        use gtk::prelude::*;
        use relm4::gtk;

        gtk::init().unwrap();
        let entry = gtk::Text::new();
        let ctrl = ModifierType::CONTROL_MASK;
        let shift = ModifierType::SHIFT_MASK;
        let edit = |key, state| crate::dialogs::apply_opening_edit(&entry, key, state);
        entry.set_text("中 codex");
        for (key, bounds) in [(Key::Home, (0, 2)), (Key::End, (2, 7))] {
            entry.set_position(2);
            assert!(edit(key, ctrl | shift));
            assert_eq!(entry.selection_bounds(), Some(bounds));
            assert!(!edit(key, ctrl));
        }
        let plain = ModifierType::empty();
        entry.set_text("中 codex");
        entry.set_position(-1);
        assert!(edit(Key::KP_Left, plain));
        assert_eq!(entry.position(), 6);
        assert!(edit(Key::KP_Right, plain));
        assert_eq!(entry.position(), 7);
        assert!(edit(Key::KP_Left, ctrl | shift));
        assert_eq!(entry.selection_bounds(), Some((2, 7)));
        assert!(edit(Key::KP_Home, plain));
        assert_eq!(entry.position(), 0);
        assert!(edit(Key::KP_Delete, plain));
        assert_eq!(entry.text().as_str(), " codex");
        assert!(edit(Key::KP_End, plain));
        assert_eq!(entry.position(), 6);
        assert!(!edit(Key::KP_4, plain));
        assert!(!edit(Key::KP_Left, ModifierType::ALT_MASK));
        assert!(!edit(Key::KP_Home, ctrl));
        assert!(!edit(Key::KP_Insert, plain));
        assert!(!edit(Key::z, plain));
        assert!(edit(Key::z, ctrl));
        assert_eq!(entry.text().as_str(), "中 codex");
        assert!(edit(Key::Z, ctrl | shift));
        assert_eq!(entry.text().as_str(), " codex");
        // Observe the native actions without reading or writing the clipboard.
        for (key, signal) in [
            (Key::c, "copy-clipboard"),
            (Key::x, "cut-clipboard"),
            (Key::v, "paste-clipboard"),
        ] {
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = calls.clone();
            entry.connect_local(signal, false, move |args| {
                count.set(count.get() + 1);
                args[0]
                    .get::<gtk::Text>()
                    .unwrap()
                    .stop_signal_emission_by_name(signal);
                None
            });
            assert!(!edit(key, ctrl | shift));
            assert!(!edit(key, ModifierType::ALT_MASK));
            assert!(edit(key, ctrl));
            assert_eq!(calls.get(), 1);
            let (modifier, keys) = match key {
                Key::c => (ctrl, [Key::Insert, Key::KP_Insert]),
                Key::x => (shift, [Key::Delete, Key::KP_Delete]),
                _ => (shift, [Key::Insert, Key::KP_Insert]),
            };
            for shortcut in keys {
                assert!(edit(shortcut, modifier));
            }
            assert_eq!(calls.get(), 3);
        }
    }

    #[test]
    fn palette_factory_messages_remain_send_safe() {
        fn assert_send<T: Send>() {}
        assert_send::<super::PaletteRowOutput>();
        assert_send::<super::PaletteMsg>();
        assert_send::<super::PaletteOutput>();
    }

    #[test]
    fn queued_palette_actions_keep_the_signal_time_opening() {
        let mut opening = PaletteOpeningGeneration::default();
        let signal_generation = opening.active.clone();
        let first = opening.open();
        let queued = signal_generation.get().unwrap();
        assert_eq!(queued, first);
        opening.close();
        assert_eq!(signal_generation.get(), None);
        let second = opening.open();
        assert!(!opening.accepts(queued));
        assert!(opening.accepts(second));
        assert_eq!(signal_generation.get(), Some(second));
    }

    #[test]
    fn palette_rows_and_native_actions_gate_before_selection_or_close() {
        let source = include_str!("command_palette.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        assert!(source.contains("generation = self.generation"));
        assert!(source
            .contains("PaletteRowOutput::Activate(generation, revision.get(), accept.clone())"));
        assert!(source.contains("PaletteMsg::Activate(generation, revision, accept)"));
        assert!(source.contains("query_revision: self.query_revision.clone()"));
        // Check the signal owners individually. A captured key release can
        // forward an early edit but must never target a closed dialog.
        for signal in [
            "connect_closed[",
            "connect_search_changed[",
            "connect_key_pressed[",
            "connect_key_released[",
        ] {
            let handler = source.split_once(signal).unwrap().1;
            let (captures, body) = handler.split_once("] =>").unwrap();
            assert!(
                captures.contains("generation = model.opening.active.clone()"),
                "{signal}"
            );
            let body = body.split_once("},").unwrap().0;
            if signal == "connect_closed[" {
                assert!(
                    body.find("generation.take()").unwrap() < body.find("sender.input(").unwrap()
                );
            } else {
                assert!(body.contains("generation.get()"), "{signal}");
            }
            if signal == "connect_key_released[" {
                assert!(
                    body.find("if generation.get().is_some()").unwrap()
                        < body.find("forward_opening_key(controller)").unwrap()
                );
            }
        }
        for message in [
            "sender.input(PaletteMsg::Search(generation))",
            "AcceptSelected(generation, query_revision.get())",
            "Move(generation,",
            "Close(generation)",
            "Closed(generation)",
        ] {
            assert!(source.contains(message), "{message}");
        }
        let update = source.split("    fn update_with_view(").nth(1).unwrap();
        assert!(
            update.find("!self.opening.accepts(generation)").unwrap()
                < update.find("match msg {").unwrap()
        );
    }

    #[test]
    fn every_palette_close_path_clears_history_and_target_synchronously() {
        let source = include_str!("command_palette.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        assert_eq!(source.matches("self.close_opening(widgets)").count(), 5);
        let cleanup = source
            .split("    fn close_opening(")
            .nth(1)
            .unwrap()
            .split("    fn accept(")
            .next()
            .unwrap();
        for clear in [
            "self.opening.close()",
            "self.history_load.close()",
            "self.history_snapshot.clear()",
            "self.workflow_target = None",
            "widgets.history_status.set_visible(false)",
        ] {
            assert!(cleanup.contains(clear), "{clear}");
        }
        let accept = source.split("    fn accept(").nth(1).unwrap();
        assert!(
            accept
                .find("let workflow_target = self.workflow_target")
                .unwrap()
                < accept.find("self.close_opening(widgets)").unwrap()
        );
        assert!(accept.contains("PaletteOutput::RunWorkflow(path, workflow_target)"));
        assert!(accept.contains("PaletteOutput::OpenCliTab(action, workflow_target)"));
    }

    #[test]
    fn history_load_skips_unchanged_empty_and_unrelated_command_lists() {
        use super::{history_affects_rows, PaletteMode};
        assert!(!history_affects_rows("", PaletteMode::All, 0, 0));
        assert!(!history_affects_rows("> codex", PaletteMode::All, 0, 3));
        assert!(!history_affects_rows("agy", PaletteMode::Commands, 0, 3));
        assert!(history_affects_rows("@ agy", PaletteMode::Commands, 0, 3));
        assert!(history_affects_rows("@!cargo", PaletteMode::Commands, 0, 3));
        assert!(history_affects_rows("@exit:0", PaletteMode::All, 0, 3));
        assert!(history_affects_rows(
            "exit:0 目录：work",
            PaletteMode::History,
            0,
            3
        ));
        assert!(history_affects_rows(
            "@cwd:work cargo",
            PaletteMode::All,
            0,
            3
        ));
        assert!(history_affects_rows(
            "目录：项目",
            PaletteMode::History,
            0,
            3
        ));
        assert!(history_affects_rows(
            "退出码：130",
            PaletteMode::History,
            0,
            3
        ));
        assert!(history_affects_rows(
            "@!=cargo test",
            PaletteMode::Workflows,
            0,
            3
        ));
        assert!(!history_affects_rows("@!", PaletteMode::History, 0, 0));
        assert!(history_affects_rows(
            "@=git status",
            PaletteMode::Commands,
            0,
            3
        ));
        assert!(history_affects_rows("codex", PaletteMode::All, 1, 0));
        assert!(history_affects_rows("", PaletteMode::History, 2, 2));
    }

    #[test]
    fn workflow_reload_follows_the_effective_query_mode() {
        use super::{query_uses_workflows, PaletteMode};
        assert!(query_uses_workflows(": deploy", PaletteMode::History));
        assert!(query_uses_workflows("  : build", PaletteMode::Commands));
        assert!(query_uses_workflows("deploy", PaletteMode::Workflows));
        assert!(query_uses_workflows("", PaletteMode::All));
        assert!(!query_uses_workflows("@ history", PaletteMode::All));
        assert!(!query_uses_workflows("@=:deploy", PaletteMode::Workflows));
        assert!(!query_uses_workflows("@!:deploy", PaletteMode::Workflows));
        assert!(!query_uses_workflows(
            "@exit:1 :deploy",
            PaletteMode::Workflows
        ));
        assert!(!query_uses_workflows("@exit:", PaletteMode::All));
        assert!(!query_uses_workflows("@!=:deploy", PaletteMode::Workflows));
        assert!(!query_uses_workflows("> commands", PaletteMode::Workflows));
        assert!(!query_uses_workflows("? request", PaletteMode::All));
    }

    #[test]
    fn keyboard_actions_refresh_model_and_rows_before_resolving_selection() {
        // This checks the Relm handler wiring without constructing GTK widgets.
        // It does not claim native event-loop or factory-widget integration.
        let source = include_str!("command_palette.rs");
        let refresh = source
            .split_once("    fn refresh_filter(")
            .unwrap()
            .1
            .split_once("    fn rebuild_rows(")
            .unwrap()
            .0;
        let input = refresh.find("widgets.filter_entry.text()").unwrap();
        let unchanged = refresh.find("self.query == query.as_str()").unwrap();
        let model = refresh.find("self.query = query.to_string();").unwrap();
        let rows = refresh.find("self.rebuild_rows();").unwrap();
        assert!(input < unchanged && unchanged < model && model < rows);

        for (start, end, action) in [
            (
                "PaletteMsg::Move(_, delta) => {",
                "PaletteMsg::AcceptSelected(_, _) => {",
                "widgets.list_box.select_row(",
            ),
            (
                "PaletteMsg::AcceptSelected(_, _) => {",
                "PaletteMsg::Close(_) => {",
                "self.accept(accept,",
            ),
        ] {
            let arm = source
                .split_once(start)
                .unwrap()
                .1
                .split_once(end)
                .unwrap()
                .0;
            let refresh = arm.find("self.refresh_filter(widgets)").unwrap();
            let selection = arm.find(".selected_row()").unwrap();
            let action = arm.find(action).unwrap();
            assert!(refresh < selection && selection < action, "{start}");
        }
    }

    fn history_request(generation: u64) -> HistoryLoadRequest {
        HistoryLoadRequest {
            generation,
            history_path: None,
            live_history: vec![format!("command-{generation}")],
        }
    }

    #[test]
    fn history_result_is_admitted_only_for_the_current_opening() {
        let mut opening = PaletteOpeningGeneration::default();
        let first = opening.open();
        assert!(opening.accepts(first));

        let second = opening.open();
        assert_ne!(first, second);
        assert!(!opening.accepts(first));
        assert!(opening.accepts(second));
    }

    #[test]
    fn close_and_reopen_discard_a_late_history_result() {
        let mut opening = PaletteOpeningGeneration::default();
        let closed = opening.open();
        opening.close();
        assert!(!opening.accepts(closed));

        let reopened = opening.open();
        assert!(!opening.accepts(closed));
        assert!(opening.accepts(reopened));
    }

    #[test]
    fn history_loader_is_single_flight_and_close_clears_pending() {
        let mut loads = HistoryLoadState::default();
        let first = loads.submit(history_request(1)).unwrap();
        let admitted = loads.cancelled.clone();
        assert_eq!(first.generation, 1);
        assert_eq!(loads.in_flight, Some(1));

        assert!(loads.submit(history_request(2)).is_none());
        assert_eq!(loads.in_flight, Some(1));
        assert_eq!(loads.pending.as_ref().unwrap().generation, 2);

        loads.close();
        assert!(loads.pending.is_none());
        assert!(admitted.load(std::sync::atomic::Ordering::Acquire));
        assert!(!loads.cancelled.load(std::sync::atomic::Ordering::Acquire));
        let completion = loads.complete(1, None);
        assert!(completion.recognized);
        assert!(completion.next.is_none());
        assert!(loads.in_flight.is_none());
    }

    #[test]
    fn history_loader_pending_request_is_latest_wins() {
        let mut loads = HistoryLoadState::default();
        assert!(loads.submit(history_request(10)).is_some());
        assert!(loads.submit(history_request(11)).is_none());
        assert!(loads.submit(history_request(12)).is_none());
        assert_eq!(loads.in_flight, Some(10));
        assert_eq!(loads.pending.as_ref().unwrap().generation, 12);

        let completion = loads.complete(10, Some(12));
        assert!(completion.recognized);
        assert_eq!(completion.next.unwrap().generation, 12);
        assert_eq!(loads.in_flight, Some(12));
        assert!(loads.pending.is_none());
    }
    #[test]
    fn async_palette_refresh_preserves_action_identity_instead_of_row_position() {
        use super::{preserved_selection_index, Accept};
        let selected = Accept::TypeCommand("cargo test".into());
        let reordered = [Accept::TypeCommand("git status".into()), selected.clone()];
        assert_eq!(
            preserved_selection_index(Some(&selected), reordered.iter()),
            Some(1)
        );
        assert_eq!(
            preserved_selection_index(Some(&selected), reordered[..1].iter()),
            None
        );
        assert_eq!(preserved_selection_index(None, reordered.iter()), None);
        let workflow = Accept::RunWorkflow(std::path::PathBuf::from("/a/build.toml"));
        let replaced = [Accept::RunWorkflow(std::path::PathBuf::from(
            "/b/build.toml",
        ))];
        assert_eq!(
            preserved_selection_index(Some(&workflow), replaced.iter()),
            None
        );
    }
}
