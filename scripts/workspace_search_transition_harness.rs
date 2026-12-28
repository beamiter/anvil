#![allow(dead_code)]
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    marker::PhantomData,
    rc::Rc,
};
// @tab_scope
// @tab_navigation
// @pane_layout
extern crate self as log;
#[macro_export]
macro_rules! error { ($($arg:tt)*) => { let _ = format!($($arg)*); }; }
#[derive(Debug, PartialEq)]
enum VteInput {
    SearchClear,
    GrabFocus,
}
#[derive(Debug, PartialEq)]
enum Event {
    Terminal(u64, VteInput),
    Surface(String),
    Retained(Vec<u64>),
    HistorySaveQueued(u64),
    Replay,
    OpenFind,
    ToggleFind,
    Removed(u64),
    Quit,
}
type Events = Rc<RefCell<Vec<Event>>>;
struct Terminal {
    id: u64,
    events: Events,
    draft: String,
}
impl Terminal {
    fn term_view(&self) -> Option<&Self> {
        Some(self)
    }

    fn save_history_before_close(&self) {
        self.events
            .borrow_mut()
            .push(Event::HistorySaveQueued(self.id));
    }

    fn emit(&self, input: VteInput) {
        self.events
            .borrow_mut()
            .push(Event::Terminal(self.id, input));
    }
}
mod search {
    pub enum SearchMsg {
        ActivePaneChanged,
        Open(Option<()>),
        Toggle,
    }
    // @changed
}
struct Search {
    events: Events,
}
impl Search {
    fn emit(&self, msg: search::SearchMsg) {
        self.events.borrow_mut().push(match msg {
            search::SearchMsg::ActivePaneChanged => Event::Replay,
            search::SearchMsg::Open(_) => Event::OpenFind,
            search::SearchMsg::Toggle => Event::ToggleFind,
        });
    }

    fn widget(&self) -> gtk::Widget {
        gtk::Widget(gtk::FIND_BAR)
    }
}
mod gtk {
    use std::cell::RefCell;

    pub const FIND_BAR: u64 = 100;
    pub const FIND_ENTRY: u64 = 101;

    thread_local! {
        static HIDDEN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    }

    pub fn set_hidden(ids: &[u64]) {
        HIDDEN.with_borrow_mut(|hidden| *hidden = ids.to_vec());
    }

    pub mod prelude {
        pub trait RootExt {
            fn focus(&self) -> Option<super::Widget>;
        }

        impl RootExt for crate::Window {
            fn focus(&self) -> Option<super::Widget> {
                self.focus.clone()
            }
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct Widget(pub u64);
    impl Widget {
        pub fn is_mapped(&self) -> bool {
            !HIDDEN.with_borrow(|hidden| hidden.contains(&self.0))
        }
        pub fn parent(&self) -> Option<Self> {
            (self.0 == FIND_ENTRY).then_some(Self(FIND_BAR))
        }
        pub fn upcast_ref(&self) -> &Self {
            self
        }
        pub fn upcast<T>(self) -> T
        where
            T: From<Self>,
        {
            T::from(self)
        }
        pub fn compute_bounds(&self, _: &Self) -> Option<Bounds> {
            Some(Bounds(self.0 as f32 * 100.0))
        }
    }
    pub struct Bounds(f32);
    impl Bounds {
        pub fn x(&self) -> f32 {
            self.0
        }
        pub fn y(&self) -> f32 {
            0.0
        }
        pub fn width(&self) -> f32 {
            80.0
        }
        pub fn height(&self) -> f32 {
            80.0
        }
    }
}
// @focus_tree
// The native editor owns its asynchronous close confirmation. Model that
// external boundary while executing the unchanged workspace methods below.
mod vim9_ide {
    use super::gtk;
    use std::cell::RefCell;

    thread_local! {
        static OPEN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
        static REQUESTED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    }

    pub fn configure(open: &[u64]) {
        OPEN.with_borrow_mut(|widgets| *widgets = open.to_vec());
        REQUESTED.with_borrow_mut(Vec::clear);
    }

    pub fn request_embedded_close(widget: &gtk::Widget) -> bool {
        REQUESTED.with_borrow_mut(|widgets| widgets.push(widget.0));
        OPEN.with_borrow(|widgets| widgets.contains(&widget.0))
    }

    pub fn requested() -> Vec<u64> {
        REQUESTED.with_borrow(Clone::clone)
    }
}
struct Pane {
    id: u64,
    task_session_id: Option<String>,
    hosted: bool,
    terminal: Terminal,
}
impl Pane {
    fn widget(&self) -> gtk::Widget {
        gtk::Widget(self.id)
    }
    fn child_cleanup(&self) -> Option<u64> {
        Some(self.id)
    }
}
// Process handles are an external boundary. Record the exact identities and
// their ordering relative to destruction; no operating-system child is spawned.
struct Window {
    events: Events,
    focus: Option<gtk::Widget>,
}
impl Window {
    fn upcast_ref(&self) -> &Self {
        self
    }
}
mod gtk_process {
    pub fn retain_children(window: &super::Window, children: Vec<u64>) {
        window
            .events
            .borrow_mut()
            .push(super::Event::Retained(children));
    }
}
struct Remote {
    pane_id: u64,
}
struct ZoomState {
    pane_widget: gtk::Widget,
}
struct Tab {
    pinned: bool,
    bell: bool,
    activity: bool,
    holder: gtk::Widget,
    id: u64,
    active_pane: usize,
    panes: Vec<Pane>,
    visual_order: Option<Vec<usize>>,
    zoom: Option<ZoomState>,
    remote: Option<Remote>,
}
fn visual_pane_order(tab: &Tab) -> Vec<usize> {
    tab.visual_order
        .clone()
        .unwrap_or_else(|| (0..tab.panes.len()).collect())
}
fn detach_leaf_and_promote(holder: &gtk::Widget, _: &gtk::Widget) -> Option<()> {
    (holder.0 != u64::MAX).then_some(())
}
fn detach_hidden_zoom_leaf(_: &mut Option<ZoomState>, _: &gtk::Widget) -> Option<()> {
    Some(())
}
fn is_hosted_validation_view(pane: &Pane) -> bool {
    pane.hosted
}
#[derive(Default)]
struct TaskManager {
    closed: Vec<String>,
}
impl TaskManager {
    fn handle_terminal_session_closed(&mut self, session: &str) {
        self.closed.push(session.into());
    }
}
struct Agent {
    bound_tab: u64,
    bound_pane: u64,
}
struct ComponentSender<T>(PhantomData<T>);
struct Stack {
    events: Events,
}
impl Stack {
    fn set_visible_child_name(&self, _: &str) {}
    fn remove(&self, holder: &gtk::Widget) {
        self.events.borrow_mut().push(Event::Removed(holder.0));
    }
}
struct WorkspaceStack {
    visible: RefCell<String>,
    events: Events,
}
impl WorkspaceStack {
    fn visible_child_name(&self) -> Option<String> {
        Some(self.visible.borrow().clone())
    }

    fn set_visible_child_name(&self, name: &str) {
        *self.visible.borrow_mut() = name.to_owned();
        self.events
            .borrow_mut()
            .push(Event::Surface(name.to_owned()));
    }
}
struct DragCoordinator;
impl DragCoordinator {
    fn invalidate_hover(&self) {}
}
struct AppModel {
    window: Window,
    stack: Stack,
    workspace_stack: WorkspaceStack,
    tasks_panel_visible: Cell<bool>,
    ai_panel_visible: Cell<bool>,
    tabs: Vec<Tab>,
    tab_navigation: tab_navigation::TabNavigation,
    tab_filter: String,
    strip_refreshes: Vec<(bool, usize)>,
    tab_drag_origin: Option<(u64, u64, u64)>,
    tab_drag_coordinator: DragCoordinator,
    hidden_tabs: Vec<u64>,
    active: usize,
    search: Search,
    pending_split_spawns: HashMap<u64, (u64, u64)>,
    active_agent: RefCell<Option<Agent>>,
    pending_validation_pins: HashMap<u64, ()>,
    task_manager: TaskManager,
    panel_syncs: Vec<Option<u64>>,
    retitled: Vec<u64>,
}
// @index
impl AppModel {
    // @methods
    fn workspace_find_view(&self) -> Option<()> {
        None
    }
    fn active_pane_id(&self) -> Option<u64> {
        self.tabs
            .get(self.active)?
            .panes
            .get(self.tabs[self.active].active_pane)
            .map(|p| p.id)
    }
    fn active_terminal(&self) -> Option<&Terminal> {
        let t = self.tabs.get(self.active)?;
        Some(&t.panes.get(t.active_pane)?.terminal)
    }
    fn begin_organism_focus_transfer(&self, _: Option<u64>, _: bool) -> bool {
        true
    }
    fn finish_organism_focus_transfer(&self, _: bool) {}
    fn refresh_active_pane_headers(&self) {}
    fn refresh_pane_headers(&self, _: usize) {}
    // Session bindings belong to the Agent controller, which this search fixture stubs.
    fn forget_agent_session_pane(&mut self, _: u64) {}
    fn close_command_suggestion_for_pane(&self, _: u64) {}
    fn close_command_correction_for_pane(&self, _: u64) {}
    fn agent_close(&self) {}
    fn toggle_pane_zoom_for(&self, _: usize) {}
    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
    fn sync_organism_focus(&self) {}
    fn announce_task_transitions(&self) {}
    fn sync_tasks_panel(&mut self) {
        self.panel_syncs.push(self.active_pane_id());
    }
    fn retitle_tab_from_active_pane(&mut self, ti: usize, _: &ComponentSender<Self>) {
        let tab = &self.tabs[ti];
        self.retitled.push(tab.panes[tab.active_pane].id);
    }
    fn force_quit(&self, _: &ComponentSender<Self>) {
        self.search.events.borrow_mut().push(Event::Quit);
    }
    fn file_tree_goto_current_cwd(&self, _: &ComponentSender<Self>) {}
    fn show_toast(&self, _: &str) {}
    fn refresh_tab_strip(&mut self, persist: bool) {
        let panes = self.tabs.get(self.active).map_or(0, |tab| tab.panes.len());
        self.strip_refreshes.push((persist, panes));
        self.tab_navigation.refresh(
            self.tabs.get(self.active).map(|tab| tab.id),
            self.tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| !self.hidden_tabs.contains(&tab.id))
                .map(|(index, tab)| (index, tab.id)),
        );
    }
    fn refresh_bottom_bar(&self) {}
}
fn model() -> (AppModel, Events) {
    vim9_ide::configure(&[]);
    gtk::set_hidden(&[]);
    let events = Events::default();
    let panes = (1..=3)
        .map(|id| Pane {
            id,
            hosted: false,
            task_session_id: None,
            terminal: Terminal {
                id,
                events: events.clone(),
                draft: format!("draft {id}"),
            },
        })
        .collect();
    (
        AppModel {
            window: Window {
                events: events.clone(),
                focus: None,
            },
            stack: Stack {
                events: events.clone(),
            },
            workspace_stack: WorkspaceStack {
                visible: RefCell::new("terminal".into()),
                events: events.clone(),
            },
            tasks_panel_visible: Cell::new(false),
            ai_panel_visible: Cell::new(false),
            tab_navigation: Default::default(),
            tab_filter: String::new(),
            strip_refreshes: Vec::new(),
            tab_drag_origin: None,
            tab_drag_coordinator: DragCoordinator,
            hidden_tabs: Vec::new(),
            tabs: vec![Tab {
                pinned: false,
                bell: false,
                activity: false,
                holder: gtk::Widget(0),
                id: 10,
                active_pane: 0,
                panes,
                visual_order: None,
                zoom: None,
                remote: None,
            }],
            active: 0,
            search: Search {
                events: events.clone(),
            },
            pending_split_spawns: HashMap::new(),
            active_agent: RefCell::new(None),
            pending_validation_pins: HashMap::new(),
            task_manager: TaskManager::default(),
            panel_syncs: Vec::new(),
            retitled: Vec::new(),
        },
        events,
    )
}
fn expected(old: u64, new: u64) -> Vec<Event> {
    vec![
        Event::Terminal(old, VteInput::SearchClear),
        Event::Replay,
        Event::Terminal(new, VteInput::GrabFocus),
    ]
}
#[test]
fn cycle_clears_original_before_replaying_on_selected_pane() {
    let (mut m, e) = model();
    m.cycle_pane_focus(1);
    assert_eq!(*e.borrow(), expected(1, 2));
    assert_eq!(m.active_pane_id(), Some(2));
    // The asynchronous PaneFocused notification observes the already committed
    // destination: it cannot repair a missing transition in this method.
    assert!(!search::active_pane_changed(m.active_pane_id(), Some(2)));
    assert_eq!(m.tabs[0].panes[0].terminal.draft, "draft 1");
    assert_eq!(m.tabs[0].panes[1].terminal.draft, "draft 2");
    e.borrow_mut().clear();
    m.cycle_pane_focus(-1);
    assert_eq!(*e.borrow(), expected(2, 1));
}
#[test]
fn identity_stable_cycle_does_not_clear_or_replay() {
    let (mut m, e) = model();
    m.cycle_pane_focus(3);
    assert_eq!(*e.borrow(), vec![Event::Terminal(1, VteInput::GrabFocus)]);
}
#[cfg(visible_pane_cycle)]
#[test]
fn keyboard_cycle_follows_visual_order_and_skips_hidden_panes() {
    let (mut m, e) = model();
    m.tabs[0].visual_order = Some(vec![0, 2, 1]);
    m.cycle_visible_pane_focus(1);
    assert_eq!(*e.borrow(), expected(1, 3));
    e.borrow_mut().clear();
    gtk::set_hidden(&[1, 2]);
    m.cycle_visible_pane_focus(1);
    m.cycle_visible_pane_focus(-1);
    assert_eq!(m.active_pane_id(), Some(3));
    assert!(e.borrow().is_empty());
}
#[test]
fn closing_active_split_replays_after_removal() {
    let (mut m, e) = model();
    m.close_pane(1, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(1, VteInput::SearchClear),
            Event::Retained(vec![1]),
            Event::HistorySaveQueued(1),
            Event::Replay,
            Event::Terminal(2, VteInput::GrabFocus),
        ]
    );
    assert_eq!(m.active_pane_id(), Some(2));
    assert_eq!(m.tabs[0].panes[0].terminal.draft, "draft 2");
}
#[test]
fn closing_selected_leaf_follows_the_next_header_then_previous_at_the_end() {
    for (order, selected, expected) in [(vec![0, 2, 1], 0, 3), (vec![1, 0, 2], 2, 1)] {
        let (mut m, e) = model();
        m.tabs[0].visual_order = Some(order);
        m.tabs[0].active_pane = selected;
        m.close_pane(selected as u64 + 1, &ComponentSender(PhantomData));
        assert_eq!(m.active_pane_id(), Some(expected));
        assert_eq!(m.retitled, [expected]);
        assert_eq!(
            e.borrow().last(),
            Some(&Event::Terminal(expected, VteInput::GrabFocus))
        );
    }
}
#[test]
fn closing_a_local_task_split_releases_only_its_own_binding() {
    let (mut m, _) = model();
    m.tabs[0].panes[1].task_session_id = Some("local".into());
    m.tabs[0].panes[2].task_session_id = Some("hosted".into());
    m.tabs[0].panes[2].hosted = true;
    m.pending_validation_pins.insert(2, ());
    m.pending_validation_pins.insert(1, ());
    m.close_pane(2, &ComponentSender(PhantomData));
    m.close_pane(3, &ComponentSender(PhantomData));
    assert_eq!(m.task_manager.closed, ["local"]);
    assert!(m.pending_validation_pins.contains_key(&1));
    assert!(!m.pending_validation_pins.contains_key(&2));
    assert_eq!(m.active_pane_id(), Some(1));
    assert!(m.retitled.is_empty());
}
#[test]
fn closing_inactive_split_does_not_clear_search() {
    let (mut m, e) = model();
    m.close_pane(2, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Retained(vec![2]),
            Event::HistorySaveQueued(2),
            Event::Terminal(1, VteInput::GrabFocus)
        ]
    );
}
#[test]
fn closing_inactive_split_preserves_focus_outside_panes() {
    let (mut m, e) = model();
    m.window.focus = Some(gtk::Widget(gtk::FIND_ENTRY));
    m.close_pane(2, &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(1));
    assert_eq!(m.window.focus, Some(gtk::Widget(gtk::FIND_ENTRY)));
    assert_eq!(
        *e.borrow(),
        vec![Event::Retained(vec![2]), Event::HistorySaveQueued(2)]
    );
}
#[test]
fn pane_filters_refresh_after_close_and_rollback_without_taking_find_focus() {
    for (query, expected) in [
        ("panes:2", vec![(false, 2), (false, 1)]),
        ("title:panes:2", vec![]),
    ] {
        let (mut m, events) = model();
        m.tab_filter = query.into();
        m.window.focus = Some(gtk::Widget(gtk::FIND_ENTRY));
        m.close_pane(3, &ComponentSender(PhantomData));
        assert!(m.rollback_failed_split(2, 10, 1));
        assert_eq!(m.strip_refreshes, expected, "{query}");
        assert_eq!(m.active_pane_id(), Some(1));
        assert_eq!(m.window.focus, Some(gtk::Widget(gtk::FIND_ENTRY)));
        assert_eq!(
            *events.borrow(),
            vec![Event::Retained(vec![3]), Event::HistorySaveQueued(3)]
        );
    }
}
#[test]
fn closing_hidden_zoomed_split_leaves_the_visible_pane_and_focus_untouched() {
    let (mut m, e) = model();
    let pane_widget = m.tabs[0].panes[0].widget();
    m.window.focus = Some(pane_widget.clone());
    m.tabs[0].zoom = Some(ZoomState { pane_widget });
    m.close_pane(2, &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(1));
    assert!(m.tabs[0].zoom.is_some());
    assert_eq!(
        *e.borrow(),
        vec![Event::Retained(vec![2]), Event::HistorySaveQueued(2)]
    );
}
#[test]
fn embedded_editor_close_preserves_pane_and_search_until_confirmation() {
    let (mut m, e) = model();
    m.pending_split_spawns.insert(1, (10, 1));
    vim9_ide::configure(&[1]);
    m.close_pane(1, &ComponentSender(PhantomData));
    assert_eq!(vim9_ide::requested(), vec![1]);
    assert_eq!(m.active_pane_id(), Some(1));
    assert_eq!(m.tabs[0].panes.len(), 3);
    assert_eq!(m.pending_split_spawns.get(&1), Some(&(10, 1)));
    assert_eq!(m.tabs[0].panes[0].terminal.draft, "draft 1");
    assert!(e.borrow().is_empty());
}
#[test]
fn failed_detachment_restores_original_search() {
    let (mut m, e) = model();
    m.tabs[0].holder = gtk::Widget(u64::MAX);
    m.tabs[0].panes[0].task_session_id = Some("running".into());
    m.pending_validation_pins.insert(1, ());
    m.close_pane(1, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(1, VteInput::SearchClear),
            Event::Retained(vec![1]),
            Event::Replay
        ]
    );
    assert_eq!(m.active_pane_id(), Some(1));
    assert!(m.pending_validation_pins.contains_key(&1));
    assert!(m.task_manager.closed.is_empty());
    assert!(m.retitled.is_empty());
}
#[test]
fn failed_split_rollback_rebinds_surviving_source() {
    let (mut m, e) = model();
    m.tabs[0].active_pane = 1;
    assert!(m.rollback_failed_split(2, 10, 1));
    assert_eq!(*e.borrow(), expected(2, 1));
    assert_eq!(m.active_pane_id(), Some(1));
}
#[test]
fn inactive_failed_split_preserves_search_owner() {
    let (mut m, e) = model();
    assert!(m.rollback_failed_split(2, 10, 1));
    assert!(e.borrow().is_empty());
}

#[test]
fn directional_focus_replays_on_new_pane() {
    let (mut m, e) = model();
    m.focus_pane_directional(Direction::Right);
    assert_eq!(*e.borrow(), expected(1, 2));
    assert_eq!(m.active_pane_id(), Some(2));
    e.borrow_mut().clear();
    m.focus_pane_directional(Direction::Up);
    assert!(e.borrow().is_empty());
}

fn tabs_model() -> (AppModel, Events) {
    let (mut m, e) = model();
    m.tabs = (1..=3)
        .map(|n| Tab {
            pinned: false,
            id: n * 10,
            holder: gtk::Widget(n * 10),
            active_pane: 1,
            bell: false,
            activity: false,
            zoom: None,
            remote: None,
            visual_order: None,
            panes: (0..2)
                .map(|i| {
                    let id = n * 10 + i;
                    Pane {
                        id,
                        hosted: false,
                        task_session_id: None,
                        terminal: Terminal {
                            id,
                            events: e.clone(),
                            draft: format!("draft {id}"),
                        },
                    }
                })
                .collect(),
        })
        .collect();
    (m, e)
}
#[test]
fn last_used_tab_with_no_previous_visit_leaves_the_terminal_untouched() {
    let (mut m, events) = tabs_model();
    let sender = ComponentSender(PhantomData);
    m.select_tab(20, &sender);
    events.borrow_mut().clear();
    m.switch_to_last_used_tab(&sender);
    assert_eq!(m.active_pane_id(), Some(21));
    assert!(events.borrow().is_empty());
}
#[test]
fn last_used_tab_round_trip_keeps_pane_focus_after_reordering_and_preview() {
    let (mut m, _) = tabs_model();
    let sender = ComponentSender(PhantomData);
    m.select_tab(10, &sender);
    m.select_tab(30, &sender);
    m.cycle_pane_focus(1);
    assert_eq!(m.active_pane_id(), Some(30));
    m.reorder_tab(30, 0, &sender);
    m.tab_drag_origin = Some((30, 30, 7));
    m.select_tab(20, &sender);
    assert_eq!(m.tab_navigation.last_used(), None);
    m.finish_tab_drag(30, 6, &sender);
    assert_eq!(m.active_pane_id(), Some(21));
    m.finish_tab_drag(30, 7, &sender);
    m.switch_to_last_used_tab(&sender);
    assert_eq!(m.active_pane_id(), Some(11));
    m.switch_to_last_used_tab(&sender);
    assert_eq!(m.active_pane_id(), Some(30));
}
#[test]
fn closing_drag_source_commits_surviving_preview_without_waiting_for_drag_end() {
    for batch in [false, true] {
        let (mut m, _) = tabs_model();
        let sender = ComponentSender(PhantomData);
        m.select_tab(10, &sender);
        m.select_tab(30, &sender);
        m.tab_drag_origin = Some((30, 30, 7));
        m.select_tab(20, &sender);
        if batch {
            m.close_tabs(vec![30], &sender);
        } else {
            m.close_tab(30, &sender);
        }
        assert!(m.tab_drag_origin.is_none());
        assert_eq!(m.active_pane_id(), Some(21));
        m.switch_to_last_used_tab(&sender);
        m.finish_tab_drag(30, 7, &sender);
        assert_eq!(m.active_pane_id(), Some(11));
        assert_eq!(m.tab_navigation.last_used(), Some(20));
    }
}
#[test]
fn closing_preview_never_records_the_temporary_neighbour() {
    for batch in [false, true] {
        let (mut m, _) = tabs_model();
        let sender = ComponentSender(PhantomData);
        m.select_tab(20, &sender);
        m.select_tab(10, &sender);
        m.tab_drag_origin = Some((10, 10, 7));
        m.select_tab(20, &sender);
        if batch {
            m.close_tabs(vec![20], &sender);
        } else {
            m.close_tab(20, &sender);
        }
        assert_eq!(m.active_pane_id(), Some(31));
        m.finish_tab_drag(10, 7, &sender);
        m.switch_to_last_used_tab(&sender);
        assert_eq!(m.active_pane_id(), Some(11));
        assert_eq!(m.tab_navigation.last_used(), None);
    }
}
#[test]
fn last_used_tab_skips_closed_tabs_and_preserves_an_editor_veto() {
    let (mut m, _) = tabs_model();
    let sender = ComponentSender(PhantomData);
    for id in [10, 20, 30] {
        m.select_tab(id, &sender);
    }
    vim9_ide::configure(&[20]);
    m.close_tabs(vec![20], &sender);
    assert_eq!(m.tab_navigation.last_used(), Some(20));
    vim9_ide::configure(&[]);
    m.close_tab(20, &sender);
    m.switch_to_last_used_tab(&sender);
    assert_eq!(m.active_pane_id(), Some(11));
    m.close_tabs(vec![10], &sender);
    assert_eq!(m.active_pane_id(), Some(31));
    assert_eq!(m.tab_navigation.last_used(), None);
}
#[test]
fn tab_shortcuts_follow_filtered_rows_without_stealing_find_focus() {
    let (mut m, events) = tabs_model();
    let sender = ComponentSender(PhantomData);
    for id in [10, 20, 30] {
        m.select_tab(id, &sender);
    }
    m.hidden_tabs.push(20);
    m.rebuild_tab_strip(&sender);
    m.window.focus = Some(gtk::Widget(gtk::FIND_ENTRY));
    events.borrow_mut().clear();
    m.switch_to_last_used_tab(&sender);
    assert_eq!(m.active_pane_id(), Some(11));
    m.switch_tab(1, &sender);
    assert_eq!(m.active_pane_id(), Some(31));
    assert!(!events
        .borrow()
        .iter()
        .any(|e| matches!(e, Event::Terminal(_, VteInput::GrabFocus))));
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| **e == Event::Replay)
            .count(),
        2
    );
}
#[test]
fn new_shells_and_detached_panes_stay_outside_the_pinned_group() {
    let (mut m, _) = tabs_model();
    let ordinary = m.tabs.pop().unwrap();
    m.tabs[0].pinned = true;
    m.tabs[1].pinned = true;
    m.insert_tab_after_active(ordinary);
    assert_eq!(
        m.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
        [10, 20, 30]
    );
    assert_eq!(m.active_pane_id(), Some(11));

    let detached = m.tabs.pop().unwrap();
    m.tabs[1].pinned = false;
    m.active = 1;
    m.insert_unpinned_tab(0, detached);
    assert_eq!(
        m.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
        [10, 30, 20]
    );
    assert_eq!(m.active_pane_id(), Some(21));
}
#[test]
fn closing_selected_first_tab_clears_destroyed_owner_and_replays_once() {
    let (mut m, e) = tabs_model();
    m.tabs[0].panes[1].task_session_id = Some("active".into());
    m.close_tab(10, &ComponentSender(PhantomData));
    assert_eq!(m.task_manager.closed, ["active"]);
    assert_eq!(m.active_pane_id(), Some(21));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(11, VteInput::SearchClear),
            Event::HistorySaveQueued(10),
            Event::HistorySaveQueued(11),
            Event::Retained(vec![10, 11]),
            Event::Removed(10),
            Event::Terminal(21, VteInput::GrabFocus),
            Event::Replay
        ]
    );
}
#[test]
fn closing_the_selected_tab_preserves_focus_in_the_files_editor() {
    for close_batch in [false, true] {
        let (mut m, e) = tabs_model();
        let files_editor = gtk::Widget(102);
        m.window.focus = Some(files_editor.clone());
        let sender = ComponentSender(PhantomData);
        if close_batch {
            m.close_tabs(vec![10, 30], &sender);
        } else {
            m.close_tab(10, &sender);
        }
        assert_eq!(m.active_pane_id(), Some(21));
        assert_eq!(m.window.focus, Some(files_editor));
        assert!(matches!(e.borrow().last(), Some(Event::Replay)));
        assert!(!e
            .borrow()
            .iter()
            .any(|event| { matches!(event, Event::Terminal(_, VteInput::GrabFocus)) }));
    }
}
#[test]
fn embedded_editor_close_preserves_tab_and_search_until_confirmation() {
    let (mut m, e) = tabs_model();
    vim9_ide::configure(&[10]);
    m.close_tab(10, &ComponentSender(PhantomData));
    assert_eq!(vim9_ide::requested(), vec![10]);
    assert_eq!(m.active_pane_id(), Some(11));
    assert_eq!(m.tabs.len(), 3);
    assert!(e.borrow().is_empty());
}
#[test]
fn closing_selected_last_tab_uses_previous_pane_identity() {
    let (mut m, e) = tabs_model();
    m.active = 2;
    m.close_tab(30, &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(21));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(31, VteInput::SearchClear),
            Event::HistorySaveQueued(30),
            Event::HistorySaveQueued(31),
            Event::Retained(vec![30, 31]),
            Event::Removed(30),
            Event::Terminal(21, VteInput::GrabFocus),
            Event::Replay
        ]
    );
}
#[test]
fn background_tab_close_preserves_focus_and_search() {
    let (mut m, e) = tabs_model();
    m.active = 1;
    m.close_tab(10, &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(21));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::HistorySaveQueued(10),
            Event::HistorySaveQueued(11),
            Event::Retained(vec![10, 11]),
            Event::Removed(10),
        ]
    );
}
#[test]
fn batch_selected_close_replays_only_once_after_all_removals() {
    let (mut m, e) = tabs_model();
    m.tasks_panel_visible.set(true);
    m.tabs[0].panes[0].task_session_id = Some("first".into());
    m.tabs[1].panes[1].task_session_id = Some("second".into());
    m.tabs[2].panes[0].task_session_id = Some("remaining".into());
    m.close_tabs(vec![10, 20, 10], &ComponentSender(PhantomData));
    assert_eq!(m.task_manager.closed, ["first", "second"]);
    assert_eq!(m.panel_syncs, [Some(31)]);
    assert_eq!(m.active_pane_id(), Some(31));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(11, VteInput::SearchClear),
            Event::HistorySaveQueued(10),
            Event::HistorySaveQueued(11),
            Event::Retained(vec![10, 11]),
            Event::Removed(10),
            Event::HistorySaveQueued(20),
            Event::HistorySaveQueued(21),
            Event::Retained(vec![20, 21]),
            Event::Removed(20),
            Event::Terminal(31, VteInput::GrabFocus),
            Event::Replay
        ]
    );
}
#[test]
fn batch_close_requests_each_selected_editor_before_any_workspace_mutation() {
    let (mut m, e) = tabs_model();
    vim9_ide::configure(&[10, 20]);
    m.tabs[0].panes[1].task_session_id = Some("pending".into());
    m.pending_validation_pins.insert(11, ());
    m.close_tabs(vec![10, 20, 99], &ComponentSender(PhantomData));
    assert!(m.pending_validation_pins.contains_key(&11));
    assert!(m.task_manager.closed.is_empty());
    assert_eq!(vim9_ide::requested(), vec![10, 20]);
    assert_eq!(m.active_pane_id(), Some(11));
    assert_eq!(m.tabs.len(), 3);
    assert!(e.borrow().is_empty());
}
#[test]
fn batch_background_close_does_not_replay_or_grab_focus() {
    let (mut m, e) = tabs_model();
    m.active = 1;
    m.close_tabs(vec![10, 30], &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(21));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::HistorySaveQueued(10),
            Event::HistorySaveQueued(11),
            Event::Retained(vec![10, 11]),
            Event::Removed(10),
            Event::HistorySaveQueued(30),
            Event::HistorySaveQueued(31),
            Event::Retained(vec![30, 31]),
            Event::Removed(30),
        ]
    );
}
#[test]
fn closing_last_tab_does_not_replay_to_missing_destination() {
    let (mut m, e) = tabs_model();
    m.tabs.truncate(1);
    m.close_tab(10, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Terminal(11, VteInput::SearchClear),
            Event::HistorySaveQueued(10),
            Event::HistorySaveQueued(11),
            Event::Retained(vec![10, 11]),
            Event::Removed(10),
            Event::Quit
        ]
    );
}
#[test]
fn normal_tab_selection_clears_exact_original_controller() {
    let (mut m, e) = tabs_model();
    m.select_tab(30, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Surface("terminal".into()),
            Event::Terminal(11, VteInput::SearchClear),
            Event::Terminal(31, VteInput::GrabFocus),
            Event::Replay
        ]
    );
    e.borrow_mut().clear();
    m.select_tab(30, &ComponentSender(PhantomData));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Surface("terminal".into()),
            Event::Terminal(31, VteInput::GrabFocus)
        ]
    );
}

#[test]
fn switching_tabs_rebinds_search_without_grabbing_the_focused_entry() {
    let (mut m, e) = tabs_model();
    m.window.focus = Some(gtk::Widget(gtk::FIND_ENTRY));
    m.select_tab(30, &ComponentSender(PhantomData));
    assert_eq!(m.active_pane_id(), Some(31));
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Surface("terminal".into()),
            Event::Terminal(11, VteInput::SearchClear),
            Event::Replay
        ]
    );
}

#[test]
fn selecting_a_terminal_reveals_the_center_before_transferring_focus() {
    for previous in ["chats", "tasks"] {
        let (mut m, e) = tabs_model();
        *m.workspace_stack.visible.borrow_mut() = previous.into();
        m.ai_panel_visible.set(previous == "chats");
        m.tasks_panel_visible.set(previous == "tasks");
        m.select_tab(30, &ComponentSender(PhantomData));
        assert_eq!(m.workspace_stack.visible.borrow().as_str(), "terminal");
        assert!(!m.ai_panel_visible.get());
        assert!(!m.tasks_panel_visible.get());
        assert_eq!(m.active_pane_id(), Some(31));
        assert_eq!(
            *e.borrow(),
            vec![
                Event::Surface("terminal".into()),
                Event::Terminal(11, VteInput::SearchClear),
                Event::Terminal(31, VteInput::GrabFocus),
                Event::Replay,
            ]
        );
        for pane in m.tabs.iter().flat_map(|tab| &tab.panes) {
            assert_eq!(pane.terminal.draft, format!("draft {}", pane.id));
        }
    }
}

#[test]
fn returning_to_the_same_terminal_reveals_it_without_replaying_search() {
    let (mut m, e) = tabs_model();
    *m.workspace_stack.visible.borrow_mut() = "chats".into();
    m.ai_panel_visible.set(true);
    m.select_tab(10, &ComponentSender(PhantomData));
    assert_eq!(m.workspace_stack.visible.borrow().as_str(), "terminal");
    assert!(!m.ai_panel_visible.get());
    assert!(!m.tasks_panel_visible.get());
    assert_eq!(
        *e.borrow(),
        vec![
            Event::Surface("terminal".into()),
            Event::Terminal(11, VteInput::GrabFocus),
        ]
    );
}

#[test]
fn find_opens_after_revealing_the_terminal_from_tasks_or_chats() {
    for previous in ["tasks", "chats"] {
        let (mut m, e) = tabs_model();
        *m.workspace_stack.visible.borrow_mut() = previous.into();
        m.ai_panel_visible.set(previous == "chats");
        m.tasks_panel_visible.set(previous == "tasks");
        let pane = m.active_pane_id();

        m.toggle_search();

        assert_eq!(m.active_pane_id(), pane);
        assert!(!m.ai_panel_visible.get());
        assert!(!m.tasks_panel_visible.get());
        assert_eq!(
            *e.borrow(),
            vec![Event::Surface("terminal".into()), Event::OpenFind]
        );

        e.borrow_mut().clear();
        m.toggle_search();
        assert_eq!(*e.borrow(), vec![Event::ToggleFind]);
    }
}

#[test]
fn closing_background_terminals_preserves_the_native_surface() {
    for previous in ["chats", "tasks"] {
        let (mut m, e) = tabs_model();
        *m.workspace_stack.visible.borrow_mut() = previous.into();
        m.ai_panel_visible.set(previous == "chats");
        m.tasks_panel_visible.set(previous == "tasks");
        m.close_tab(30, &ComponentSender(PhantomData));
        assert_eq!(m.workspace_stack.visible.borrow().as_str(), previous);
        assert_eq!(m.ai_panel_visible.get(), previous == "chats");
        assert_eq!(m.tasks_panel_visible.get(), previous == "tasks");
        assert_eq!(
            *e.borrow(),
            vec![
                Event::HistorySaveQueued(30),
                Event::HistorySaveQueued(31),
                Event::Retained(vec![30, 31]),
                Event::Removed(30),
            ]
        );
    }
}
