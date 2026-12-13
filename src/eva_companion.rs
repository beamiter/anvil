use relm4::gtk;
#[path = "gtk_close.rs"]
mod close_rules;
#[path = "gtk_expression_stage.rs"]
mod expression_stage;
#[path = "gtk_latency_trace.rs"]
mod latency_trace;
#[path = "eva_companion_scope.rs"]
mod scope_rules;
#[cfg(target_os = "linux")]
#[path = "gtk_wayland_owner.rs"]
mod wayland_owner;
#[path = "gtk_work_controls.rs"]
mod work_controls;
#[path = "gtk_work_dock.rs"]
mod work_dock;
#[path = "gtk_work_materials.rs"]
mod work_materials;
#[path = "gtk_work_plans.rs"]
mod work_plans;
#[path = "gtk_work_wake.rs"]
mod work_wake;
#[path = "gtk_x11_owner.rs"]
mod x11_owner;
// One window-owned shared body. No PTY, output text, history or audio access.
use crate::eva_task_attention;
use companion_host::{self as host, atlas, Presence, Rect, Request};
use gtk::prelude::*;
use jterm_core::agent_workspace::WorkspaceRow;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

/// An approved Eva handoff for this window's own task composer. It carries no
/// execution authority: the user still creates (and later starts) the task.
#[derive(Clone, Debug)]
pub(crate) struct EvaHandoff {
    pub operation_id: String,
    pub title: String,
    pub goal: String,
}
pub(crate) type HandoffSink = Rc<dyn Fn(EvaHandoff)>;
pub(crate) type AttentionSink = Rc<dyn Fn(eva_task_attention::Item)>;
pub(crate) type ProjectNavigationSink = Rc<dyn Fn(ProjectNavigation)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectNavigation {
    current: host::ContextRef,
    origin: host::ContextRef,
}

impl ProjectNavigation {
    pub(crate) fn pane_id(&self) -> &str {
        &self.origin.pane_id
    }
}

struct ProjectReset {
    context: host::ContextRef,
    deadline: Option<Instant>,
    inspected: bool,
}

impl ProjectReset {
    fn new(context: host::ContextRef) -> Self {
        Self {
            context,
            deadline: Some(Instant::now() + Duration::from_secs(5)),
            inspected: false,
        }
    }

    fn inspect_if_due(&mut self, now: Instant) -> Option<host::ContextRef> {
        if self.deadline.is_none_or(|deadline| now < deadline) {
            return None;
        }
        if self.inspected {
            self.deadline = None;
            return None;
        }
        self.inspected = true;
        self.deadline = Some(now + Duration::from_secs(5));
        Some(self.context.clone())
    }

    fn status(&self) -> &'static str {
        if self.deadline.is_none() {
            "Eva could not confirm the new conversation. Reconnect before sending."
        } else if self.inspected {
            "Checking the new conversation…"
        } else {
            "Waiting for Eva to confirm the new conversation…"
        }
    }
}

/// What the task UI did with a handoff.
pub(crate) enum HandoffReport {
    Opened,
    Closed,
    Unavailable(&'static str),
    Created(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellStatus {
    Running,
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShellFact {
    sequence: u64,
    status: ShellStatus,
}

#[derive(Default)]
struct ShellLifecycle {
    sequence: u64,
    latest: Option<ShellFact>,
    exhausted: bool,
}

impl ShellLifecycle {
    fn start(&mut self) -> Option<ShellFact> {
        if self.exhausted {
            return None;
        }
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.exhausted = true;
            self.latest = None;
            return None;
        };
        self.sequence = sequence;
        let fact = ShellFact {
            sequence,
            status: ShellStatus::Running,
        };
        self.latest = Some(fact);
        Some(fact)
    }

    fn finish(&mut self, exit_code: Option<i32>, shell_reported: bool) -> Option<ShellFact> {
        let mut fact = self
            .latest
            .filter(|fact| fact.status == ShellStatus::Running)?;
        fact.status = match (shell_reported, exit_code) {
            (true, Some(0)) => ShellStatus::Succeeded,
            (true, Some(_)) => ShellStatus::Failed,
            _ => ShellStatus::Unknown,
        };
        self.latest = Some(fact);
        Some(fact)
    }
}

struct ShellPane {
    widget: gtk::glib::WeakRef<gtk::Widget>,
    lifecycle: Rc<RefCell<ShellLifecycle>>,
    reported: Option<ShellFact>,
}

const MAX_SHELL_PANES: usize = 128;

fn shell_task_id(host: &str, pane: &str, sequence: u64) -> String {
    format!("gtk-shell:{host}:{pane}:{sequence}")
}

fn active_shell_fact(
    pane: &str,
    current: Option<&str>,
    mapped: bool,
    fact: Option<ShellFact>,
    reported: Option<ShellFact>,
) -> Option<ShellFact> {
    // Once this command run has been observed, keep reporting its result
    // while the user works in another pane. A hidden new run stays private.
    let observed_run = fact.zip(reported).is_some_and(|(fact, reported)| {
        fact.sequence == reported.sequence && reported.status == ShellStatus::Running
    });
    if (mapped && current == Some(pane)) || observed_run {
        fact
    } else {
        None
    }
}

fn focus_blocks_body(
    entry: bool,
    text_view: bool,
    terminal: bool,
    editable: bool,
    idle_composer: bool,
) -> bool {
    if entry {
        return true;
    }
    if !text_view {
        return false;
    }
    (!terminal || editable) && !idle_composer
}

fn focused_widget_blocks_body(widget: &gtk::Widget, idle_composer: bool) -> bool {
    #[cfg(anvil_shared_terminal)]
    let terminal = jterm_gtk_view::is_terminal_text_view(widget);
    #[cfg(not(anvil_shared_terminal))]
    let terminal = false;
    focus_blocks_body(
        widget.is::<gtk::Entry>(),
        widget.is::<gtk::TextView>(),
        terminal,
        widget
            .downcast_ref::<gtk::TextView>()
            .is_some_and(|view| view.is_editable()),
        idle_composer,
    )
}

const SELECTION_QUESTION: &str = "Explain the selected terminal text.";

struct SelectionReviewRequest {
    context: host::ContextRef,
    source_event_id: String,
    question: &'static str,
}

#[derive(Clone, PartialEq, Eq)]
struct RetryScope {
    context: host::ContextRef,
    conversation_id: String,
}

#[derive(Default)]
struct DialogueRetry {
    conversation: Option<RetryScope>,
    eligible_turn: Option<String>,
    failed_turn: Option<String>,
    draft: Option<RetryScope>,
    resetting: bool,
    importing: bool,
    selection_granted: bool,
    selection_pending: Option<String>,
}

impl DialogueRetry {
    fn invalidate_conversation(&mut self) {
        self.conversation = None;
        self.clear_turn();
        self.resetting = false;
        self.importing = false;
        self.selection_granted = false;
        self.selection_pending = None;
        // Keep the draft's binding until the composer clears or stashes it.
    }

    fn begin_reset(&mut self) {
        self.selection_granted = false;
        self.selection_pending = None;
        self.clear_turn();
        self.resetting = true;
    }

    fn begin_import(&mut self) {
        self.clear_turn();
        self.importing = true;
    }

    fn end_import(&mut self) {
        self.importing = false;
    }

    fn submitted(&mut self, turn_id: &str) {
        self.failed_turn = None;
        self.eligible_turn = (!self.importing).then(|| turn_id.to_owned());
    }

    fn clear_turn(&mut self) {
        self.eligible_turn = None;
        self.failed_turn = None;
    }

    fn observe_conversation(
        &mut self,
        context: &host::ContextRef,
        conversation_id: &str,
        turn_id: Option<&str>,
        selection_granted: bool,
    ) -> bool {
        if self.importing {
            return false;
        }
        let scope = RetryScope {
            context: context.clone(),
            conversation_id: conversation_id.to_owned(),
        };
        let replaced = self
            .conversation
            .as_ref()
            .is_some_and(|previous| previous != &scope);
        let exact_turn = turn_id.is_some() && turn_id == self.eligible_turn.as_deref();
        if self.resetting {
            // A coalesced status can carry the first new turn instead of the
            // reset acknowledgement. A previously submitted turn was cleared
            // when reset started and cannot establish the replacement.
            if turn_id.is_some() && !exact_turn || self.conversation.as_ref() == Some(&scope) {
                return false;
            }
            self.resetting = false;
        }
        if replaced && !exact_turn {
            self.clear_turn();
        }
        self.conversation = Some(scope);
        if selection_granted && exact_turn && self.selection_pending.as_deref() == turn_id {
            self.selection_granted = true;
            self.selection_pending = None;
        }
        exact_turn
    }

    fn finished(&mut self, turn_id: &str, editable: bool) {
        if self.eligible_turn.as_deref() == Some(turn_id) {
            self.eligible_turn = None;
            self.failed_turn = editable.then(|| turn_id.to_owned());
        }
    }

    fn current_scope(&self, current: Option<&host::ContextRef>) -> Option<&RetryScope> {
        self.conversation
            .as_ref()
            .filter(|scope| !self.resetting && !self.importing && current == Some(&scope.context))
    }

    fn failed_input<'a>(
        &'a self,
        current: Option<&host::ContextRef>,
        save: &'a host::DialogueSave,
    ) -> Option<(&'a RetryScope, &'a str)> {
        let scope = self
            .current_scope(current)
            .filter(|_| !self.selection_granted)?;
        let id = self.failed_turn.as_deref()?;
        let input = save.editable_failure_input_in(id, &scope.context, &scope.conversation_id)?;
        Some((scope, input))
    }
}

struct State {
    client: host::SharedHost,
    x11_owner: x11_owner::Pin,
    plans: host::plan_work_card::PlanWorkCard,
    plan_draft: Option<host::plan_draft::PlanDraft>,
    materials: work_materials::Materials,
    wake: work_wake::WakeSender,
    handoff_sink: Option<HandoffSink>,
    attention_sink: Option<AttentionSink>,
    project_navigation_sink: Option<ProjectNavigationSink>,
    project_switch: host::conversation_switch::ProjectConversationSwitch,
    project_navigation: Option<ProjectNavigation>,
    project_reset: Option<ProjectReset>,
    attention_rows: Vec<(WorkspaceRow, Option<String>)>,
    attention_revision: u64,
    generation: u64,
    last_task: Option<(String, u64, host::TaskStatus)>,
    shell_panes: std::collections::HashMap<String, ShellPane>,
    active_turn: Option<(String, host::ContextRef)>,
    materials_turn: Option<String>,
    history_source_turn: Option<(String, host::ContextRef)>,
    card_menu: gtk::glib::WeakRef<gtk::ToggleButton>,
    card_dock: std::rc::Weak<work_dock::WorkDock>,
    terminal_grid: Option<work_dock::Grid>,
    card_input: gtk::glib::WeakRef<gtk::TextView>,
    card_selection: gtk::glib::WeakRef<gtk::Button>,
    card_needs_you: gtk::glib::WeakRef<gtk::Expander>,
    dialogue_save: host::DialogueSave,
    dialogue_retry: DialogueRetry,
    history_rendered: u64,
    voice_text_rendered: u64,
    notices_rendered: u64,
    proposals_rendered: u64,
    pending_displayed: Option<String>,
    body: gtk::glib::WeakRef<gtk::Label>,
    close: close_rules::CloseIntent,
    close_work: Option<Box<dyn Fn() -> bool>>,
    on_close_poll: Option<Box<dyn Fn()>>,
    on_close_ready: Option<Rc<dyn Fn(u64)>>,
    on_close_cancel: Option<Box<dyn FnOnce()>>,
    cancel_key: host::CancelKeyLease,
    close_focus: gtk::glib::WeakRef<gtk::Widget>,
    pressed_keys: std::collections::HashSet<u32>,
    admission_generation: u64,
    current_context: Option<host::ContextRef>,
    reconnect_card_context: Option<host::ContextRef>,
    context_serial: u64,
    pending_recall: bool,
    selection_request: Option<SelectionReviewRequest>,
    selection_review: Option<host::SelectionEvidence>,
    memory_context: Option<host::ContextRef>,
    memory_review: Option<(host::ContextRef, host::MemoryReview)>,
    memory_typed_request: Option<(
        host::ContextRef,
        host::MemoryChange,
        host::MemoryManagementKind,
    )>,
    memory_entry_kind: Option<host::MemoryManagementKind>,
    memory_entry: Option<host::MemoryEntry>,
    memory_details: gtk::glib::WeakRef<gtk::Label>,
    memory_source_row: RefCell<Option<host::MemoryManagementEntry>>,
    memory_source_button: gtk::glib::WeakRef<gtk::Button>,
    memory_source_status: gtk::glib::WeakRef<gtk::Label>,
    memory_source_text: gtk::glib::WeakRef<gtk::TextView>,
    memory_source_scroll: gtk::glib::WeakRef<gtk::ScrolledWindow>,
    memory_source_signature: RefCell<String>,
    memory_next: Option<i64>,
    managed_scope: Option<host::MemoryScope>,
    scope_request: Option<(host::ContextRef, host::MemoryScope)>,
    scope_review: Option<(host::ContextRef, host::MemoryScope, String, String)>,
    task_scopes: Vec<host::TaskScopeInfo>,
    next_task_scope: Option<String>,
    memory_scopes: Vec<host::MemoryScope>,
    next_memory_scope: Option<String>,
    assigned_projects: std::collections::BTreeMap<String, (Option<String>, String)>,
    listed_scope: Option<host::MemoryScope>,
    skin: atlas::Skin,
    motion: atlas::Motion,
    started: Instant,
    last_poll: Instant,
    last_resident_pose: Option<(atlas::Pose, Option<host::TaskStatus>)>,
    next: Option<Instant>,
    input_until: Instant,
    selecting: bool,
    blocked: bool,
    geometry: (i32, i32, bool, i32, i32, i32, i32),
    last_exclusions: Vec<Rect>,
    compact: bool,
    high_contrast: bool,
    on_light: bool,
    frame: Option<atlas::Frame>,
    compact_frame: Option<atlas::Frame>,
    compact_art_markup: String,
    compact_large_markup: String,
    compact_large: bool,
    compact_animated: bool,
    resident_visible: bool,
    resident_owner: Option<(u64, u64, u64, u64, u64)>,
    resident_style: Option<(atlas::Skin, atlas::Motion, bool, bool)>,
    full_markup: String,
    compact_markup: String,
    compact_work_markup: String,
    compact_work: bool,
    pango_serial: u32,
    pango_context_id: usize,
    revision: u64,
    latency: Option<latency_trace::Trace>,
    pending_frames: crate::gtk_presentation::PendingFrames<FrameDomain>,
    presentation_retry: crate::gtk_presentation::PresentationRetry,
    frame_sequence: crate::gtk_presentation::FrameSequence<FrameDomain>,
    #[cfg(target_os = "linux")]
    wayland_owner: wayland_owner::Registration,
    frame_clock_binding: Option<FrameClockBinding>,
    surface_lease: crate::gtk_presentation::SurfaceLease<gtk::gdk::Surface>,
}

#[derive(Clone, PartialEq)]
struct FrameDomain {
    clock: gtk::gdk::FrameClock,
    surface: gtk::gdk::Surface,
}

struct FrameClockBinding {
    domain: FrameDomain,
    before: Option<gtk::glib::SignalHandlerId>,
    after: Option<gtk::glib::SignalHandlerId>,
}

impl Drop for FrameClockBinding {
    fn drop(&mut self) {
        if let Some(id) = self.before.take() {
            self.domain.clock.disconnect(id);
        }
        if let Some(id) = self.after.take() {
            self.domain.clock.disconnect(id);
        }
    }
}

fn refresh_frame_clock(state: &Rc<RefCell<State>>, overlay: &gtk::Overlay, body: &gtk::Label) {
    let mut domain = overlay
        .is_mapped()
        .then(|| {
            Some(FrameDomain {
                clock: overlay.frame_clock()?,
                surface: overlay
                    .native()?
                    .surface()
                    .filter(|surface| !surface.is_destroyed())?,
            })
        })
        .flatten();
    let Ok(mut s) = state.try_borrow_mut() else {
        return;
    };
    if !s.x11_owner.source_matches() {
        s.client.abandon_native_surface();
        hide_current_resident(&mut s);
        domain = None;
    }
    if !s.frame_sequence.select(domain.clone()) {
        return;
    }
    s.pending_frames.clear();
    s.presentation_retry = crate::gtk_presentation::PresentationRetry::default();
    #[cfg(target_os = "linux")]
    s.wayland_owner.clear();
    s.frame_clock_binding = None;
    s.geometry.0 = -1;
    s.geometry.1 = -1;
    hide_current_resident(&mut s);
    let Some(domain) = domain else {
        log::debug!(target: "eva_native_host", "GTK native clock detached; no retirement receipt inferred");
        return;
    };
    drop(s);
    let weak = Rc::downgrade(state);
    let surface = domain.surface.downgrade();
    let realized_geometry = overlay.downgrade();
    let before = domain.clock.connect_before_paint(move |clock| {
        let (Some(state), Some(surface)) = (weak.upgrade(), surface.upgrade()) else { return; };
        if surface.is_destroyed() { return; }
        let Ok(mut s) = state.try_borrow_mut() else { return; };
        if realized_geometry.upgrade().is_some_and(|overlay| {
            (overlay.width(), overlay.height()) != (s.geometry.0, s.geometry.1)
        }) {
            s.wake.notify();
        }
        let domain = FrameDomain { clock: clock.clone(), surface };
        if let Some(stamp) = s.frame_sequence.begin(&domain, clock.frame_counter()) {
            s.client.begin_frame(stamp.serial());
            log::debug!(target: "eva_native_host", "GTK frame began frame={} serial={} native_generation={}", clock.frame_counter(), stamp.serial(), stamp.generation());
        }
    });
    let weak = Rc::downgrade(state);
    let surface = domain.surface.downgrade();
    let weak_body = body.downgrade();
    let after = domain.clock.connect_after_paint(move |clock| {
        let (Some(state), Some(surface), Some(body)) = (weak.upgrade(), surface.upgrade(), weak_body.upgrade()) else { return; };
        if surface.is_destroyed() { return; }
        let Ok(mut s) = state.try_borrow_mut() else { return; };
        let domain = FrameDomain { clock: clock.clone(), surface };
        if let Some(trace) = &s.latency {
            trace.after_paint(clock, &domain.surface);
        }
        let mapped = body.is_mapped() && body.native().and_then(|native| native.surface()).as_ref() == Some(&domain.surface);
        if mapped {
            let Some(token) = s.client.gate.token().cloned() else { return; };
            if !s.surface_lease.record_body(token, domain.surface.clone()) { return; }
        } else if !s.client.gate.pending_retirement_boundary().is_some_and(|(token, _)| s.surface_lease.can_clear(token, &domain.surface)) {
            return;
        }
        let Some(stamp) = s.frame_sequence.after_paint(&domain, clock.frame_counter()) else { return; };
        if let Some(frame) = crate::gtk_presentation::CapturedFrame::capture(stamp, mapped, &s.client.gate) {
            if s.pending_frames.record(domain, frame.clone()) {
                s.wake.notify();
                if frame.is_retirement() {
                    log::debug!(target: "eva_native_host", "GTK clearance submitted frame={}", frame.frame());
                }
                log::debug!(target: "eva_native_host", "GTK frame captured {frame:?}");
            }
        }
    });
    log::debug!(target: "eva_native_host", "GTK native clock bound surface={:p} clock={:p}", domain.surface.as_ptr(), domain.clock.as_ptr());
    state.borrow_mut().frame_clock_binding = Some(FrameClockBinding {
        domain,
        before: Some(before),
        after: Some(after),
    });
    overlay.queue_draw();
}

/// Called exactly once per GUI, never from pane construction or paint.
pub(crate) fn install(window: &gtk::Window, overlay: &gtk::Overlay, app: &str) {
    install_with_handoffs(window, overlay, app, None, None, None)
}
/// Like `install`, for a window whose app can open its own task composer for
/// an approved Eva handoff.
pub(crate) fn install_with_handoffs(
    window: &gtk::Window,
    overlay: &gtk::Overlay,
    app: &str,
    handoff_sink: Option<HandoffSink>,
    attention_sink: Option<AttentionSink>,
    project_navigation_sink: Option<ProjectNavigationSink>,
) {
    if !shared_mode_requested() {
        return;
    }
    if handoff_sink.is_some() && x11_owner::requested(window) {
        let app = app.to_owned();
        x11_owner::when_mapped(window, overlay, move |window, overlay, claim| {
            install_bound(
                window,
                overlay,
                &app,
                handoff_sink,
                attention_sink,
                project_navigation_sink,
                claim,
            );
        });
        return;
    }
    install_bound(
        window,
        overlay,
        app,
        handoff_sink,
        attention_sink,
        project_navigation_sink,
        None,
    );
}

fn install_bound(
    window: &gtk::Window,
    overlay: &gtk::Overlay,
    app: &str,
    handoff_sink: Option<HandoffSink>,
    attention_sink: Option<AttentionSink>,
    project_navigation_sink: Option<ProjectNavigationSink>,
    native_x11: Option<x11_owner::Claim>,
) {
    if !shared_mode_requested() {
        return;
    }
    let body = gtk::Label::new(None);
    body.add_css_class("eva-companion-body");
    body.set_halign(gtk::Align::Start);
    body.set_valign(gtk::Align::Start);
    body.set_margin_top(0);
    body.set_margin_start(0);
    body.set_xalign(0.);
    body.set_yalign(0.);
    body.set_can_target(false);
    body.set_focusable(false);
    body.set_visible(false);
    let clip = crate::eva_companion_clip::BodyClip::new(&body);
    overlay.add_overlay(&clip);
    overlay.set_measure_overlay(&clip, false);
    overlay.set_clip_overlay(&clip, true);
    let (wake, wake_receiver) = work_wake::channel();
    let transport_wake = wake.clone();
    let native_x11_window = native_x11.as_ref().map(x11_owner::Claim::xid);
    let state = Rc::new(RefCell::new(State {
        wake: wake.clone(),
        plans: Default::default(),
        plan_draft: None,
        materials: Default::default(),
        // Only a window that can open its task composer asks for handoffs.
        client: if handoff_sink.is_some() {
            if let Some(window_xid) = native_x11_window {
                host::SharedHost::from_env_delegating_with_x11(
                    app,
                    host::RetirementCapability::NativePresented,
                    Some(window_xid),
                    move || transport_wake.notify(),
                )
            } else {
                host::SharedHost::from_env_delegating(
                    app,
                    host::RetirementCapability::NativePresented,
                    move || transport_wake.notify(),
                )
            }
        } else {
            host::SharedHost::from_env(
                app,
                host::RetirementCapability::NativePresented,
                move || transport_wake.notify(),
            )
        },
        x11_owner: x11_owner::Pin::new(native_x11),
        handoff_sink,
        attention_sink,
        project_navigation_sink,
        project_switch: Default::default(),
        project_navigation: None,
        project_reset: None,
        attention_rows: Vec::new(),
        attention_revision: 0,
        generation: 0,
        last_task: None,
        shell_panes: std::collections::HashMap::new(),
        active_turn: None,
        materials_turn: None,
        history_source_turn: None,
        card_menu: gtk::glib::WeakRef::new(),
        card_dock: std::rc::Weak::new(),
        terminal_grid: None,
        card_input: gtk::glib::WeakRef::new(),
        card_selection: gtk::glib::WeakRef::new(),
        card_needs_you: gtk::glib::WeakRef::new(),
        dialogue_save: Default::default(),
        dialogue_retry: Default::default(),
        history_rendered: 0,
        voice_text_rendered: 0,
        notices_rendered: 0,
        proposals_rendered: 0,
        pending_displayed: None,
        body: body.downgrade(),
        close: close_rules::CloseIntent::default(),
        close_work: None,
        on_close_poll: None,
        on_close_ready: None,
        on_close_cancel: None,
        cancel_key: host::CancelKeyLease::default(),
        close_focus: gtk::glib::WeakRef::new(),
        pressed_keys: std::collections::HashSet::new(),
        admission_generation: 0,
        current_context: None,
        reconnect_card_context: None,
        context_serial: 0,
        pending_recall: false,
        selection_request: None,
        selection_review: None,
        memory_context: None,
        memory_review: None,
        memory_typed_request: None,
        memory_entry_kind: None,
        memory_entry: None,
        memory_details: gtk::glib::WeakRef::new(),
        memory_source_row: RefCell::new(None),
        memory_source_button: gtk::glib::WeakRef::new(),
        memory_source_status: gtk::glib::WeakRef::new(),
        memory_source_text: gtk::glib::WeakRef::new(),
        memory_source_scroll: gtk::glib::WeakRef::new(),
        memory_source_signature: RefCell::new(String::new()),
        memory_next: None,
        managed_scope: None,
        scope_request: None,
        scope_review: None,
        task_scopes: Vec::new(),
        next_task_scope: None,
        memory_scopes: Vec::new(),
        next_memory_scope: None,
        assigned_projects: Default::default(),
        listed_scope: None,
        skin: std::env::var("EVA_COMPANION_SKIN")
            .ok()
            .and_then(|s| atlas::Skin::from_key(&s))
            .unwrap_or(atlas::Skin::Cat),
        motion: if app == "anvil" {
            atlas::Motion::Static
        } else {
            atlas::Motion::Calm
        },
        started: Instant::now(),
        last_poll: Instant::now(),
        last_resident_pose: None,
        next: None,
        input_until: Instant::now(),
        selecting: false,
        blocked: false,
        geometry: (0, 0, false, 0, 0, 0, 0),
        last_exclusions: Vec::new(),
        compact: false,
        high_contrast: false,
        on_light: false,
        frame: None,
        compact_frame: None,
        compact_art_markup: String::new(),
        compact_large_markup: String::new(),
        compact_large: false,
        compact_animated: false,
        resident_visible: false,
        resident_owner: None,
        resident_style: None,
        full_markup: String::new(),
        compact_markup: String::new(),
        compact_work_markup: String::new(),
        compact_work: false,
        pango_serial: 0,
        pango_context_id: 0,
        revision: 0,
        latency: latency_trace::Trace::requested(),
        pending_frames: crate::gtk_presentation::PendingFrames::default(),
        presentation_retry: crate::gtk_presentation::PresentationRetry::default(),
        frame_sequence: crate::gtk_presentation::FrameSequence::default(),
        frame_clock_binding: None,
        surface_lease: crate::gtk_presentation::SurfaceLease::default(),
        #[cfg(target_os = "linux")]
        wayland_owner: Default::default(),
    }));
    {
        let weak = Rc::downgrade(&state);
        window.connect_focus_widget_notify(move |window| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            sync_focused_terminal(window, &state);
        });
    }
    HOSTS.with(|hosts| {
        let mut h = hosts.borrow_mut();
        h.retain(|(w, s)| w.upgrade().is_some() && s.upgrade().is_some());
        h.push((window.downgrade(), Rc::downgrade(&state)));
    });
    // A keyboard-accessible entry shares the host's single body.
    let menu = gtk::ToggleButton::builder()
        .label("Eva")
        .valign(gtk::Align::Center)
        .build();
    menu.add_css_class("eva-companion-dock");
    menu.set_tooltip_text(Some("Open Eva companion"));
    let notice_menu = menu.downgrade();
    let controls = gtk::Box::new(gtk::Orientation::Vertical, 6);
    controls.add_css_class("eva-companion-card");
    let dock = work_dock::WorkDock::install(window, overlay, &menu, &controls, wake.clone());
    let status = gtk::Label::new(Some("Eva connecting — shared body hidden"));
    status.set_wrap(true);
    status.set_max_width_chars(42);
    controls.append(&status);
    let expression_stage =
        expression_stage::Stage::attach(&controls, window, overlay, &clip, &state);
    let owner_diagnostics =
        work_controls::OwnerDiagnosticsControls::attach(&controls, window, &state);
    let ask_controls = gtk::Box::new(gtk::Orientation::Vertical, 6);
    controls.append(&ask_controls);
    // Proactive notice (negotiated `cognition_notice_v1` only). Its offer is a
    // label: nothing here runs it.
    let notice_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    notice_box.add_css_class("eva-companion-notice");
    notice_box.set_visible(false);
    let notice_label = gtk::Label::new(None);
    notice_label.set_wrap(true);
    notice_label.set_max_width_chars(42);
    notice_label.set_selectable(true);
    notice_label.set_xalign(0.);
    notice_box.append(&notice_label);
    let notice_dismiss = gtk::Button::with_label("Dismiss notice");
    {
        let state = state.clone();
        notice_dismiss.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            if let Some(id) = s.client.notices.latest().map(|n| n.notice_id.clone()) {
                s.client.dismiss_notice(&id);
            }
        });
    }
    notice_box.append(&notice_dismiss);
    controls.append(&notice_box);
    // Eva's proposals (negotiated `cognition_proposal_v1`): the exact change is
    // shown and nothing happens unless the user approves it here.
    let proposal_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    proposal_box.add_css_class("eva-companion-proposal");
    proposal_box.set_visible(false);
    let proposal_label = gtk::Label::new(None);
    proposal_label.set_wrap(true);
    proposal_label.set_max_width_chars(42);
    proposal_label.set_selectable(true);
    proposal_label.set_xalign(0.);
    proposal_box.append(&proposal_label);
    let proposal_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let proposal_approve = gtk::Button::with_label("Approve");
    for (title, approve) in [("Approve", true), ("Decline", false)] {
        let button = if approve {
            proposal_approve.clone()
        } else {
            gtk::Button::with_label(title)
        };
        let state = state.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            if let Some(id) = s.client.proposals.latest().map(|p| p.proposal_id.clone()) {
                if approve {
                    if s.plans.manages_proposal(&id) || s.client.proposals.is_plan_bound(&id) {
                        return;
                    }
                    s.client.approve_proposal(&id);
                } else {
                    s.client.decline_proposal(&id);
                }
            }
        });
        proposal_row.append(&button);
    }
    proposal_box.append(&proposal_row);
    controls.append(&proposal_box);
    let mut attention = work_controls::AttentionControls::attach(&controls);
    let watch_task = gtk::Button::with_label("Tell me when this task finishes");
    watch_task.set_sensitive(false);
    let goals_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let proposal_status = gtk::Label::new(None);
    proposal_status.set_wrap(true);
    proposal_status.set_max_width_chars(42);
    proposal_status.set_xalign(0.);
    {
        let state = state.clone();
        let proposal_status = proposal_status.clone();
        watch_task.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(context) = s.current_context.clone() else {
                proposal_status.set_text("Eva has no current pane context yet.");
                return;
            };
            if let Err(reason) = s.client.watch_task(&context) {
                proposal_status.set_text(reason);
            }
        });
    }
    controls.append(&watch_task);
    controls.append(&goals_box);
    let plan_state = Rc::downgrade(&state);
    let plan_pane = work_plans::PlanPane::attach(
        &controls,
        Rc::new(move |revision, action| {
            let state = plan_state.upgrade().ok_or("Eva is no longer available.")?;
            let mut state = state.borrow_mut();
            let context = state
                .current_context
                .clone()
                .filter(|context| context.revision == revision)
                .ok_or("The project context changed. Refresh its plans.")?;
            let State {
                client,
                plans,
                wake,
                ..
            } = &mut *state;
            plans.begin(client, context, action)?;
            wake.notify();
            Ok(())
        }),
    );
    {
        let state = Rc::downgrade(&state);
        plan_pane.set_draft_action(Rc::new(move |revision, goal| {
            let state = state.upgrade().ok_or("Eva is no longer available.")?;
            let mut s = state.borrow_mut();
            let context = s
                .current_context
                .clone()
                .filter(|c| c.revision == revision && c.project_id.is_some())
                .ok_or("Refresh the current project before drafting.")?;
            if s.dialogue_retry.selection_granted || s.dialogue_retry.selection_pending.is_some() {
                return Err("Choose Stop using selected material before drafting a plan.".into());
            }
            if s.selection_review.is_some() || s.dialogue_retry.draft.is_some() {
                return Err(
                    "Clear selected material and edited-message drafts before drafting a plan."
                        .into(),
                );
            }
            if !s
                .plans
                .view(&s.client, &context)
                .is_some_and(|v| v.loaded && !v.pending)
            {
                return Err("Load the current project plans before drafting.".into());
            }
            let prompt = host::plan_draft::prompt(
                &goal,
                jterm_core::review_input::contains_noncontrol_visual_spoofing,
            )?;
            s.send_dialogue_input(host::provider::ModelRole::default(), &prompt, None, true)
                .map_err(str::to_owned)?;
            let (turn, exact) = s
                .active_turn
                .clone()
                .ok_or("Eva did not admit the draft.")?;
            if exact != context {
                return Err("The project scope changed.".into());
            }
            s.plan_draft = Some(host::plan_draft::PlanDraft::pending(context, turn));
            s.wake.notify();
            Ok(())
        }));
    }

    controls.append(&proposal_status);
    let management_panel = gtk::Expander::new(Some("Memory and appearance"));
    let management = gtk::Box::new(gtk::Orientation::Vertical, 6);
    management_panel.set_child(Some(&management));
    controls.append(&management_panel);
    let diagnostics = gtk::Expander::new(Some("Companion diagnostics"));
    let residence_detail = gtk::Label::new(None);
    residence_detail.set_wrap(true);
    residence_detail.set_xalign(0.);
    residence_detail.set_selectable(true);
    diagnostics.set_child(Some(&residence_detail));
    management.append(&diagnostics);
    let proactivity = work_controls::ProactivityControls::attach(&management, &state);
    for (title, request) in [
        (
            "Follow me",
            Request::Presence {
                mode: Presence::FollowMe,
            },
        ),
        (
            "Stay here",
            Request::Presence {
                mode: Presence::StayHere,
            },
        ),
        (
            "Hide",
            Request::Presence {
                mode: Presence::Hidden,
            },
        ),
        ("Recall Eva", Request::Recall),
    ] {
        let button = gtk::Button::with_label(title);
        let state = state.clone();
        let dock = Rc::downgrade(&dock);
        button.connect_clicked(move |_| {
            if matches!(request, Request::Recall) {
                {
                    let mut s = state.borrow_mut();
                    s.pending_recall = true;
                    s.input_until = Instant::now();
                    s.selecting = false;
                }
                if let Some(dock) = dock.upgrade() {
                    dock.close();
                }
            } else {
                state.borrow_mut().client.send(request.clone());
            }
        });
        management.append(&button);
    }
    let applying = Rc::new(std::cell::Cell::new(false));
    let skin = gtk::DropDown::from_strings(&atlas::Skin::ALL.map(|s| s.name()));
    skin.set_selected(state.borrow().skin as u32);
    skin.set_tooltip_text(Some("Eva appearance — same identity"));
    {
        let state = state.clone();
        let applying = applying.clone();
        skin.connect_selected_notify(move |s| {
            if applying.get() {
                return;
            }
            let mut st = state.borrow_mut();
            if let Some(s) = atlas::Skin::ALL.get(s.selected() as usize) {
                let motion = motion_key(st.motion).to_owned();
                st.client.send(Request::Appearance {
                    skin: s.key().into(),
                    motion,
                });
                st.next = Some(Instant::now());
                st.wake.notify();
            }
        });
    }
    management.append(&skin);
    let motion = gtk::DropDown::from_strings(&["Full motion", "Calm motion", "Static"]);
    motion.set_selected(if app == "anvil" { 2 } else { 1 });
    motion.set_tooltip_text(Some(
        "Motion; desktop reduced-motion preference always wins",
    ));
    {
        let state = state.clone();
        let applying = applying.clone();
        motion.connect_selected_notify(move |m| {
            if applying.get() {
                return;
            }
            let mut st = state.borrow_mut();
            st.motion = match m.selected() {
                0 => atlas::Motion::Full,
                1 => atlas::Motion::Calm,
                _ => atlas::Motion::Static,
            };
            let skin = st.skin.key().to_owned();
            let motion = motion_key(st.motion).to_owned();
            st.client.send(Request::Appearance { skin, motion });
            st.next = Some(Instant::now());
            st.wake.notify();
        });
    }
    management.append(&motion);
    let contrast = gtk::CheckButton::with_label("High contrast ASCII");
    {
        let state = state.clone();
        contrast.connect_toggled(move |c| {
            let mut s = state.borrow_mut();
            s.high_contrast = c.is_active();
            s.next = Some(Instant::now());
            s.wake.notify();
        });
    }
    management.append(&contrast);
    let dialogue = work_controls::ReplyView::attach(&ask_controls, wake.clone());
    let materials_pane = work_materials::Pane::attach(&ask_controls, &state);
    let earlier = gtk::Label::new(None);
    earlier.set_wrap(true);
    earlier.set_max_width_chars(42);
    earlier.set_xalign(0.);
    ask_controls.append(&earlier);
    let provider_controls =
        work_controls::ProviderControls::attach(&ask_controls, &management, &state);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let input = work_controls::Composer::attach(&row, &management);
    if let Some(trace) = state.borrow().latency.clone() {
        let hidden = trace.clone();
        body.connect_unmap(move |_| hidden.observe_motion(latency_trace::Motion::Hidden));
        let click = trace.clone();
        menu.connect_toggled(move |entry| {
            if entry.is_active() {
                click.mark(latency_trace::Metric::Click, 1, entry);
            }
        });
        input
            .view
            .connect_map(move |view| trace.mark(latency_trace::Metric::CardOpened, 1, view));
    }
    {
        let state = Rc::downgrade(&state);
        let dock = Rc::downgrade(&dock);
        menu.connect_toggled(move |entry| {
            if !entry.is_active() {
                if let Some(state) = state.upgrade() {
                    if let Ok(mut state) = state.try_borrow_mut() {
                        let State {
                            materials, client, ..
                        } = &mut *state;
                        materials.clear(client);
                    }
                }
                return;
            }
            let (Some(state), Some(dock)) = (state.upgrade(), dock.upgrade()) else {
                return;
            };
            let grid = match state.try_borrow() {
                Ok(state) => state.terminal_grid.clone(),
                Err(_) => return,
            };
            // The native toolbar can lay out the card immediately. The
            // coalesced wake still handles transport and presentation receipts.
            dock.refresh(grid.as_ref());
        });
    }
    let send = gtk::Button::with_label("Send");
    send.set_valign(gtk::Align::Start);
    row.append(&send);
    ask_controls.append(&row);
    {
        let state = state.clone();
        let dialogue = dialogue.clone();
        let provider_controls = provider_controls.clone();
        input.on_submit(&send, move |view| {
            let buffer = view.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
            let result =
                state
                    .borrow_mut()
                    .send_dialogue(provider_controls.role(), text.as_str(), None);
            match result {
                Ok(()) => {
                    buffer.set_text("");
                    provider_controls.reset_role();
                    dialogue.set_status(host::work_card::DialogueStatus::PREPARING.text);
                }
                Err(reason) => dialogue.set_status(reason),
            }
        });
    }

    let read_selection = gtk::Button::with_label("Review selected terminal text");
    let selection_details = gtk::Expander::new(Some("Selected text"));
    selection_details.set_visible(false);
    let selection_controls = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let selection_label = gtk::Label::new(None);
    selection_label.set_wrap(true);
    selection_label.set_max_width_chars(42);
    selection_label.set_selectable(true);
    selection_label.set_xalign(0.);
    selection_controls.append(&selection_label);
    let send_selection = gtk::Button::with_label("Send and analyze once");
    let grant_selection = gtk::Button::with_label("Send and use for 30 minutes");
    send_selection.set_sensitive(false);
    grant_selection.set_sensitive(false);
    {
        let state = state.clone();
        let overlay = overlay.downgrade();
        let window = window.downgrade();
        let label = selection_label.clone();
        let details = selection_details.clone();
        let send_selection = send_selection.clone();
        let grant_selection = grant_selection.clone();
        read_selection.connect_clicked(move |_| {
            let (Some(overlay), Some(window)) = (overlay.upgrade(), window.upgrade()) else {
                return;
            };
            details.set_visible(true);
            details.set_expanded(true);
            let mut s = state.borrow_mut();
            s.selection_request = None;
            s.selection_review = None;
            send_selection.set_sensitive(false);
            grant_selection.set_sensitive(false);
            if !s.client.gate.admits_work_card() {
                label.set_text("Eva is connecting.");
                return;
            }
            let Some((pane_id, text)) = capture_one_selection(overlay.upcast_ref()) else {
                label.set_text("Select up to 4096 bytes in one visible local terminal pane.");
                return;
            };
            s.request_selection_review(
                &window,
                pane_id,
                text,
                uuid::Uuid::new_v4().to_string(),
                SELECTION_QUESTION,
            );
            label.set_text("Preparing the text for your review.");
        });
    }
    for (button, reusable) in [(&send_selection, false), (&grant_selection, true)] {
        let input = input.clone();
        let state = state.clone();
        let dialogue = dialogue.clone();
        let provider_controls = provider_controls.clone();
        let details = selection_details.clone();
        let label = selection_label.clone();
        let send_selection = send_selection.clone();
        let grant_selection = grant_selection.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(evidence) = s.selection_review.clone() else {
                label.set_text("Review a selection first.");
                return;
            };
            let input_text = input.text();
            let text = if input_text.trim().is_empty() {
                s.selection_request
                    .as_ref()
                    .map_or(SELECTION_QUESTION, |review| review.question)
            } else {
                input_text.as_str()
            };
            match s.send_dialogue(provider_controls.role(), text, Some((evidence, reusable))) {
                Ok(()) => {
                    s.selection_request = None;
                    s.selection_review = None;
                    send_selection.set_sensitive(false);
                    grant_selection.set_sensitive(false);
                    label.set_text("");
                    details.set_visible(false);
                    input.set_text("");
                    provider_controls.reset_role();
                    dialogue.set_status(host::work_card::DialogueStatus::PREPARING.text);
                }
                Err(reason) => label.set_text(reason),
            }
        });
        selection_controls.append(button);
    }
    selection_details.set_child(Some(&selection_controls));
    ask_controls.append(&read_selection);
    ask_controls.append(&selection_details);

    let cancel = gtk::Button::with_label("Stop reply");
    cancel.set_sensitive(false);
    {
        let state = state.clone();
        cancel.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            if let Some((turn_id, context)) = s.active_turn.clone() {
                if let Some(draft) = s.plan_draft.as_mut() {
                    draft.cancel(&context, &turn_id);
                }
                s.history_source_turn = None;
                s.client.send(Request::DialogueCancel { turn_id });
            }
        });
    }
    ask_controls.append(&cancel);

    let edit_failed = gtk::Button::with_label("Edit and resend");
    edit_failed.set_visible(false);
    edit_failed.set_focus_on_click(false);
    input.enable_when_empty(&edit_failed);
    {
        let state = state.clone();
        let input = input.clone();
        let dialogue = dialogue.clone();
        let dock = Rc::downgrade(&dock);
        edit_failed.connect_clicked(move |_| {
            if !dock.upgrade().is_some_and(|dock| dock.is_open()) {
                return;
            }
            if !input.can_fill() {
                dialogue.set_status(
                    "Finish or clear the current draft before editing the failed message.",
                );
                return;
            }
            let text = {
                let mut s = state.borrow_mut();
                let Some((scope, text)) = s.failed_input_to_edit() else {
                    return;
                };
                let text = text.to_owned();
                s.dialogue_retry.draft = Some(scope.clone());
                text
            };
            input.set_text(&text);
            input.view.grab_focus();
            dialogue.set_status("Edit your message, then choose Send.");
        });
    }
    ask_controls.append(&edit_failed);

    let project_choices = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let return_project = gtk::Button::with_label("Continue original conversation");
    let start_project = gtk::Button::with_label("Start conversation in this project");
    let project_status = gtk::Label::new(None);
    project_status.set_xalign(0.0);
    project_status.set_wrap(true);
    project_status.set_max_width_chars(42);
    project_choices.append(&return_project);
    project_choices.append(&start_project);
    project_choices.append(&project_status);
    project_choices.set_visible(false);
    ask_controls.append(&project_choices);
    {
        let state = state.clone();
        let window = window.downgrade();
        let dock = Rc::downgrade(&dock);
        return_project.connect_clicked(move |_| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let navigation = state.borrow_mut().begin_project_return(&window);
            if let Some((sink, request)) = navigation {
                if let Some(dock) = dock.upgrade() {
                    dock.uncover_for_terminal_navigation();
                }
                sink(request);
            }
        });
    }

    let conversation = gtk::Expander::new(Some("Conversation and sources"));
    conversation.set_visible(false);
    let conversation_controls = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let sources = gtk::Label::new(None);
    sources.set_wrap(true);
    sources.set_max_width_chars(42);
    sources.set_xalign(0.);
    conversation_controls.append(&sources);
    let source_count = gtk::Label::new(None);
    source_count.set_xalign(0.);
    source_count.set_visible(false);
    conversation_controls.append(&source_count);
    let compacted_count = gtk::Label::new(None);
    compacted_count.set_xalign(0.);
    compacted_count.set_visible(false);
    conversation_controls.append(&compacted_count);
    let source_list = gtk::Expander::new(Some("Earlier exchanges used"));
    source_list.set_visible(false);
    let source_text = gtk::Label::new(None);
    source_text.set_xalign(0.);
    source_text.set_wrap(true);
    source_text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    source_text.set_max_width_chars(42);
    source_text.set_selectable(true);
    let source_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(200)
        .propagate_natural_height(true)
        .child(&source_text)
        .build();
    source_list.set_child(Some(&source_scroll));
    conversation_controls.append(&source_list);
    let memory_sources = work_controls::MemorySources::attach(&conversation_controls, &state);
    {
        let state = state.clone();
        let input = input.clone();
        let memory_sources = memory_sources.clone();
        start_project.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(context) = s.current_context.clone() else {
                return;
            };
            if !s.client.gate.admits_work_card()
                || !s.client.gate.conversation_supported()
                || s.dialogue_retry.current_scope(Some(&context)).is_none()
                || !s.project_switch.start_here(&context)
            {
                return;
            }
            s.project_reset = Some(ProjectReset::new(context.clone()));
            let clear_retry_draft = s.reset_local_conversation();
            s.client.send(Request::ConversationControl {
                context,
                action: host::ConversationAction::New,
            });
            drop(s);
            memory_sources.reset();
            if clear_retry_draft {
                input.set_text("");
            }
        });
    }
    for (label, action) in [
        ("New conversation", host::ConversationAction::New),
        ("Pause recent messages", host::ConversationAction::Pause),
        ("Resume recent messages", host::ConversationAction::Resume),
        ("Clear recent messages", host::ConversationAction::Clear),
        (
            "Stop using selected material",
            host::ConversationAction::RevokeSelection,
        ),
    ] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        let memory_sources = memory_sources.clone();
        let input = input.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            if let Some(context) = s
                .current_context
                .clone()
                .filter(|_| s.client.gate.conversation_supported())
            {
                let mut clear_retry_draft = false;
                if matches!(
                    action,
                    host::ConversationAction::New | host::ConversationAction::Clear
                ) {
                    memory_sources.reset();
                    clear_retry_draft = s.reset_local_conversation();
                }
                s.history_source_turn = None;
                s.client
                    .send(Request::ConversationControl { context, action });
                if action == host::ConversationAction::RevokeSelection
                    && s.client.gate.admits_work_card()
                {
                    s.dialogue_retry.selection_granted = false;
                    s.dialogue_retry.selection_pending = None;
                }
                drop(s);
                if clear_retry_draft {
                    input.set_text("");
                }
            }
        });
        conversation_controls.append(&button);
    }
    let transfer_controls = work_controls::TransferControls::attach(&conversation_controls, &state);
    conversation.set_child(Some(&conversation_controls));
    ask_controls.append(&conversation);
    let history_panel = gtk::Expander::new(Some("Conversation history"));
    let history_controls_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let history = history_controls(&history_controls_box, &state);
    history_panel.set_child(Some(&history_controls_box));
    ask_controls.append(&history_panel);
    let memory = memory_controls(&management, &state);
    dock.set_input(&input.view);
    {
        let mut s = state.borrow_mut();
        s.card_menu.set(Some(&menu));
        s.card_dock = Rc::downgrade(&dock);
        s.card_input.set(Some(&input.view));
        s.card_selection.set(Some(&read_selection));
        s.card_needs_you.set(Some(&attention.section));
    }
    // Participate in the real toolbar allocation. An overlay at the window's
    // top-right covered mode/settings controls and inherited no chrome colors.
    if let Some(toolbar) = companion_toolbar(window.upcast_ref()) {
        toolbar.append(&menu);
    } else {
        menu.set_halign(gtk::Align::End);
        menu.set_valign(gtk::Align::Start);
        menu.set_margin_top(48);
        menu.set_margin_end(16);
        overlay.add_overlay(&menu);
        overlay.set_measure_overlay(&menu, false);
        // Both frontends assemble their final window tree after install().
        // Reparent before ordinary interaction once that native toolbar exists.
        let weak_window = window.downgrade();
        let weak_overlay = overlay.downgrade();
        let weak_menu = menu.downgrade();
        gtk::glib::idle_add_local_once(move || {
            let (Some(window), Some(overlay), Some(menu)) = (
                weak_window.upgrade(),
                weak_overlay.upgrade(),
                weak_menu.upgrade(),
            ) else {
                return;
            };
            if let Some(toolbar) = companion_toolbar(window.upcast_ref()) {
                overlay.remove_overlay(&menu);
                menu.set_margin_top(0);
                menu.set_margin_end(0);
                menu.set_valign(gtk::Align::Center);
                toolbar.append(&menu);
            }
        });
    }
    let close_bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    close_bar.set_halign(gtk::Align::Center);
    close_bar.set_valign(gtk::Align::Start);
    close_bar.add_css_class("eva-companion-card");
    close_bar.add_css_class("card");
    close_bar.append(&gtk::Label::new(Some(
        "Closing window — waiting for Eva to leave",
    )));
    let keep = gtk::Button::with_label("Keep window open");
    {
        let state = state.clone();
        keep.connect_clicked(move |_| {
            let (focus, revision) = {
                let mut s = state.borrow_mut();
                if !s.close.waiting() {
                    return;
                }
                let saved = (s.close_focus.clone(), s.close.revision());
                s.cancel_close();
                saved
            };
            restore_close_focus(&state, focus, revision);
        });
    }
    close_bar.append(&keep);
    close_bar.set_visible(false);
    overlay.add_overlay(&close_bar);
    overlay.set_measure_overlay(&close_bar, false);
    let expression_updates = expression_stage.clone();
    let expression_deadline = expression_stage.clone();
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let state = state.clone();
        keys.connect_key_pressed(move |_, key, code, _| {
            if expression_stage.is_active() {
                if key == gtk::gdk::Key::Escape {
                    let mut s = state.borrow_mut();
                    let repeat = !s.pressed_keys.insert(code);
                    let action = s.cancel_key.press(true, repeat);
                    drop(s);
                    if action == host::CancelKeyAction::Cancel {
                        expression_stage.close(true);
                    }
                    return gtk::glib::Propagation::Stop;
                }
                return if expression_stage.allows_activation(key) {
                    gtk::glib::Propagation::Proceed
                } else {
                    gtk::glib::Propagation::Stop
                };
            }
            let mut s = state.borrow_mut();
            let was_closing = s.close.waiting();
            let repeat = !s.pressed_keys.insert(code);
            let busy = was_closing && s.close_work.as_ref().is_some_and(|probe| probe());
            if s.close.should_cancel_for_work(busy) {
                s.cancel_close();
            }
            if key == gtk::gdk::Key::Escape {
                let available = s.close.waiting() && !busy;
                match s.cancel_key.press(available, repeat) {
                    host::CancelKeyAction::Cancel => {
                        let focus = s.close_focus.clone();
                        let revision = s.close.revision();
                        s.cancel_close();
                        drop(s);
                        restore_close_focus(&state, focus, revision);
                        return gtk::glib::Propagation::Stop;
                    }
                    host::CancelKeyAction::Suppress => return gtk::glib::Propagation::Stop,
                    host::CancelKeyAction::Pass => {}
                }
            } else {
                s.cancel_key.other_input();
            }
            // New native input revokes GUI-exit permission while continuing
            // through the original terminal/control. Clearance stays intact.
            if s.close.waiting() {
                s.cancel_close();
            }
            let now = Instant::now();
            let new_burst = now >= s.input_until;
            s.input_until = now + Duration::from_secs(3);
            // Only the transition displaces the body. The armed main-loop
            // deadline already rechecks the latest timestamp after a burst.
            if new_burst || was_closing {
                let selecting = s.selecting;
                s.client.send(Request::Input {
                    active: true,
                    selecting,
                });
                hide_current_resident(&mut s);
                s.wake.notify();
            }
            gtk::glib::Propagation::Proceed
        });
    }
    {
        let state = state.clone();
        let window = window.downgrade();
        keys.connect_key_released(move |_, key, code, _| {
            let mut s = state.borrow_mut();
            s.pressed_keys.remove(&code);
            if key == gtk::gdk::Key::Escape {
                s.cancel_key
                    .release(window.upgrade().is_some_and(|w| w.is_active()));
            }
        });
    }
    window.add_controller(keys);
    let clicks = gtk::GestureClick::new();
    clicks.set_button(0);
    clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let state = state.clone();
        clicks.connect_pressed(move |_, _, _, _| {
            let mut state = state.borrow_mut();
            state.selecting = true;
            hide_current_resident(&mut state);
            state.wake.notify();
        });
    }
    {
        let state = state.clone();
        clicks.connect_released(move |_, _, _, _| {
            let mut s = state.borrow_mut();
            s.selecting = false;
            s.input_until = Instant::now() + Duration::from_secs(3);
            s.wake.notify();
        });
    }
    window.add_controller(clicks);
    {
        let state = state.clone();
        window.connect_is_active_notify(move |w| {
            let mut s = state.borrow_mut();
            if !w.is_active() {
                s.cancel_key.focus_lost();
                s.pressed_keys.clear();
            }
            s.client.send(Request::Focus {
                focused: w.is_active(),
            });
            s.wake.notify();
        });
    }
    // Each mapped native surface gets its own signal binding. Missing clocks
    // are retried by the normal poll; neither map nor a poll acknowledges paint.
    for mapped in [true, false] {
        let state = Rc::downgrade(&state);
        let body = body.downgrade();
        let changed = move |overlay: &gtk::Overlay| {
            if let (Some(state), Some(body)) = (state.upgrade(), body.upgrade()) {
                refresh_frame_clock(&state, overlay, &body);
                state.borrow().wake.notify();
            }
        };
        if mapped {
            overlay.connect_map(changed);
        } else {
            overlay.connect_unmap(changed);
        }
    }
    let mut full_layout = body.create_pango_layout(None);
    let mut compact_layout = body.create_pango_layout(None);
    let mut compact_work_layout = body.create_pango_layout(None);
    let mut compact_art_layout = body.create_pango_layout(None);
    let mut compact_large_layout = body.create_pango_layout(None);
    let mut menu_tooltip = "Open Eva companion".to_owned();
    let window = window.downgrade();
    let overlay = overlay.downgrade();
    let body = body.downgrade();
    let mut withdrawal_generation = 0;
    let mut caption_rendered = None;
    let mut inspected_context = None;
    let mut rendered_context: Option<host::ContextRef> = None;
    let mut rendered_plan_key = None;
    let mut displayed_conversation: Option<String> = None;
    let mut displayed_sources = None;
    let clear_source_preview = {
        let source_count = source_count.clone();
        let compacted_count = compacted_count.clone();
        let source_list = source_list.clone();
        let source_text = source_text.clone();
        move || {
            source_count.set_visible(false);
            compacted_count.set_text("");
            compacted_count.set_tooltip_text(None);
            compacted_count.set_visible(false);
            source_list.set_visible(false);
            source_list.set_expanded(false);
            source_text.set_text("");
        }
    };
    let mut drafts = std::collections::VecDeque::new();
    let deadline_state = state.clone();
    let step = move || {
        let (Some(window), Some(overlay), Some(body)) =
            (window.upgrade(), overlay.upgrade(), body.upgrade())
        else {
            return gtk::glib::ControlFlow::Break;
        };
        refresh_frame_clock(&state, &overlay, &body);
        let grid = state.borrow().terminal_grid.clone();
        dock.refresh(grid.as_ref());
        let mut s = state.borrow_mut();
        let now = Instant::now();
        if now.duration_since(s.last_poll) > Duration::from_secs(2) {
            // Sample the current phase after a pause. A still-visible owner
            // keeps its gesture epoch instead of replaying frame zero.
            s.next = Some(now);
        }
        s.last_poll = now;
        let frames = s.pending_frames.take();
        for (origin, frame) in frames {
            if !s.frame_sequence.accepts(&origin, frame.stamp())
                || !frame.is_current(&s.client.gate)
            {
                continue;
            }
            if let Some(t) = origin.clock.timings(frame.frame()) {
                if presentation_evidence(t.is_complete(), t.presentation_time()) {
                    if frame.prepare(&mut s.client.gate) {
                        log::debug!(target: "eva_native_host", "GTK presentation receipt frame={} presentation_time={} retirement={} serial={} native_generation={} surface={:p} clock={:p} token={:?}", frame.frame(), t.presentation_time(), frame.is_retirement(), frame.serial(), frame.stamp().generation(), origin.surface.as_ptr(), origin.clock.as_ptr(), s.client.gate.possible_body_token());
                        s.client.frame_presented(frame.serial());
                    }
                } else if !t.is_complete() {
                    s.pending_frames.record(origin, frame);
                } else {
                    log::debug!(target: "eva_native_host", "GTK completed timing has no presentation evidence frame={}", frame.frame());
                }
            } else {
                log::debug!(target: "eva_native_host", "GTK timing unavailable frame={}", frame.frame());
            }
        }
        let prior_body = if log::log_enabled!(target: "eva_native_host", log::Level::Debug) {
            s.client.gate.possible_body_token().cloned()
        } else {
            None
        };
        let native_source_valid = s.x11_owner.source_matches();
        let was_admitted = s.client.gate.admits_work_card();
        let changed = if native_source_valid {
            s.client.poll()
        } else {
            hide_current_resident(&mut s);
            s.client.abandon_native_surface()
        };
        {
            let State {
                surface_lease,
                client,
                ..
            } = &mut *s;
            surface_lease.refresh(&client.gate);
        }
        #[cfg(target_os = "linux")]
        {
            let State {
                client,
                frame_clock_binding,
                surface_lease,
                wayland_owner,
                ..
            } = &mut *s;
            let native = window.surface().filter(|native| {
                window.is_mapped()
                    && overlay.is_mapped()
                    && frame_clock_binding
                        .as_ref()
                        .is_some_and(|binding| binding.domain.surface == *native)
                    && client
                        .gate
                        .token()
                        .is_some_and(|token| surface_lease.can_paint(token, native))
            });
            wayland_owner.update(client, native.as_ref(), now);
        }
        if changed {
            log::debug!(target: "eva_native_host", "GTK state observed frame={} token={:?} retirement={:?} connection={} admission={}", overlay.frame_clock().map(|c| c.frame_counter()).unwrap_or(-1), s.client.gate.token(), s.client.gate.pending_retirement_boundary(), s.client.gate.connection_generation(), s.client.gate.admission_generation());
        }
        if let Some(token) = prior_body.filter(|token| s.client.gate.retirement_accepted(token)) {
            log::debug!(target: "eva_native_host", "GTK retirement acknowledged token={token:?}");
        }
        if changed && s.client.gate.pending_retirement() {
            log::debug!(target: "eva_native_host", "GTK retirement awaiting native presentation boundary={:?}", s.client.gate.pending_retirement_boundary());
        }
        provider_controls.refresh(&s);
        owner_diagnostics.refresh(s.client.owner_diagnostics(), window.is_active());
        proactivity.refresh(&s);
        if was_admitted && !s.client.gate.has_connection() {
            s.reconnect_card_context = s.current_context.clone().filter(|context| {
                native_source_valid
                    && s.matches_mapped_local_pane(context, &window)
                    && s.assigned_project(context) == context.project_id.as_deref()
            });
        }
        let withdrawn = s.client.work_card_withdrawal_generation();
        if withdrawal_generation != withdrawn {
            withdrawal_generation = withdrawn;
            if s.client.gate.has_connection() {
                // A withdrawal on a live connection is not a transport restart.
                s.reconnect_card_context = None;
            }
            {
                let State {
                    materials, client, ..
                } = &mut *s;
                materials.clear(client);
            }
            s.plans = Default::default();
            s.plan_draft = None;
            s.active_turn = None;
            s.history_source_turn = None;
            s.pending_displayed = None;
            s.selection_request = None;
            s.selection_review = None;
            s.dialogue_save.clear();
            s.dialogue_retry = DialogueRetry::default();
            s.clear_project_conversations();
            input.set_text("");
            dialogue.clear();
            earlier.set_text("");
            cancel.set_sensitive(false);
            selection_details.set_visible(false);
            selection_label.set_text("");
            send_selection.set_sensitive(false);
            grant_selection.set_sensitive(false);
            sources.set_text("");
            inspected_context = None;
            rendered_context = None;
            displayed_conversation = None;
            drafts.clear();
            transfer_controls.clear();
            memory_sources.reset();
        }
        let ready = s.client.gate.admits_work_card();
        if !ready || s.client.gate.admission_generation() != s.admission_generation {
            s.history_source_turn = None;
            s.dialogue_retry.invalidate_conversation();
        }
        send.set_sensitive(
            ready
                && s.active_turn.is_none()
                && s.project_switch.return_deadline().is_none()
                && s.project_reset.is_none(),
        );
        let has_conversation = s.client.gate.conversation_supported();
        conversation.set_visible(has_conversation);
        grant_selection.set_visible(has_conversation);
        let current = s.current_context.clone();
        {
            let busy = s.active_turn.is_some()
                || s.project_switch.return_deadline().is_some()
                || s.project_reset.is_some();
            let wake = s.wake.clone();
            let State {
                client, materials, ..
            } = &mut *s;
            if let Some(sent) = materials.poll(client, current.as_ref(), busy, wake) {
                s.pending_displayed = None;
                s.history_source_turn = Some((sent.id.clone(), sent.context.clone()));
                s.materials_turn = Some(sent.id.clone());
                s.active_turn = Some((sent.id.clone(), sent.context.clone()));
                s.dialogue_save.begin(&sent.id, &sent.context, &sent.text);
                s.dialogue_retry.draft = None;
                s.dialogue_retry.submitted(&sent.id);
                dialogue.set_status(host::work_card::DialogueStatus::PREPARING.text);
            }
            materials_pane.render(&s.materials, current.as_ref(), busy);
        }
        s.project_switch.expire(now);
        if s.project_switch.return_deadline().is_none() {
            s.project_navigation = None;
        }
        if let Some(context) = s
            .project_reset
            .as_mut()
            .and_then(|reset| reset.inspect_if_due(now))
        {
            if ready && has_conversation && current.as_ref() == Some(&context) {
                s.client.send(Request::ConversationControl {
                    context,
                    action: host::ConversationAction::Inspect,
                });
            }
        }
        if rendered_context != current {
            if s.history_source_turn
                .as_ref()
                .is_some_and(|(_, origin)| current.as_ref() != Some(origin))
            {
                s.history_source_turn = None;
            }
            if let Some(previous) = rendered_context.take() {
                let draft = input.text();
                let is_retry_draft = s.dialogue_retry.draft.take().is_some();
                if !draft.is_empty() && !is_retry_draft {
                    if drafts.len() == 24 {
                        drafts.pop_front();
                    }
                    drafts.push_back((previous, draft));
                }
                input.set_text("");
                dialogue.clear();
                earlier.set_text("");
                sources.set_text("");
                s.pending_displayed = None;
                selection_details.set_visible(false);
                selection_label.set_text("");
                send_selection.set_sensitive(false);
                grant_selection.set_sensitive(false);
            }
            if let Some(context) = current.as_ref() {
                if let Some(index) = drafts
                    .iter()
                    .position(|(key, _)| scope_rules::same_origin(key, context))
                {
                    if let Some((_, draft)) = drafts.remove(index) {
                        input.set_text(draft.as_str());
                    }
                }
            }
            rendered_context = current.clone();
            displayed_conversation = None;
            transfer_controls.clear();
            memory_sources.reset();
        }
        if transfer_controls.refresh(&mut s) {
            displayed_conversation = None;
            s.history_source_turn = None;
            memory_sources.reset();
            s.dialogue_save.clear();
            s.dialogue_retry = DialogueRetry::default();
            dialogue.clear();
            earlier.set_text("");
            input.set_text("");
        }
        memory_sources.refresh(&s, now);
        if has_conversation
            && (dock.is_open() || s.project_switch.return_deadline().is_some())
            && inspected_context != current
        {
            inspected_context = current.clone();
            if let Some(context) = current {
                s.client.send(Request::ConversationControl {
                    context,
                    action: host::ConversationAction::Inspect,
                });
            }
        }
        if let Some(host::Reply::ConversationContext {
            context,
            conversation_id,
            paused,
            selection_expires_in_ms,
            turn_id,
            used_turn_ids,
            used_turns,
            used_compacted_turn_ids,
            ..
        }) = s.client.take_conversation()
        {
            if s.current_context.as_ref() == Some(&context) {
                let confirms_turn = s.dialogue_retry.observe_conversation(
                    &context,
                    &conversation_id,
                    turn_id.as_deref(),
                    selection_expires_in_ms.is_some(),
                );
                if let Some(turn_id) = turn_id.as_deref().filter(|_| confirms_turn) {
                    s.dialogue_save
                        .confirm_conversation(turn_id, &context, &conversation_id);
                }
                if s.dialogue_retry
                    .current_scope(Some(&context))
                    .is_some_and(|scope| scope.conversation_id == conversation_id)
                {
                    s.project_switch.acknowledge(&context, &conversation_id);
                    if s.project_reset
                        .as_ref()
                        .is_some_and(|reset| reset.context == context)
                    {
                        s.project_reset = None;
                    }
                }
                if displayed_conversation
                    .as_ref()
                    .is_some_and(|known| known != &conversation_id)
                {
                    if !confirms_turn {
                        s.plan_draft = None;
                        s.active_turn = None;
                        s.history_source_turn = None;
                        s.dialogue_save.clear();
                    }
                    s.pending_displayed = None;
                    dialogue.clear();
                    earlier.set_text("");
                    if s.dialogue_retry.draft.take().is_some() {
                        input.set_text("");
                    }
                }
                displayed_conversation = Some(conversation_id);
                let project = context.project_id.as_deref().unwrap_or("Current pane");
                let history = if paused {
                    "Recent messages paused"
                } else {
                    "Recent messages allowed"
                };
                let details = selection_expires_in_ms.map_or_else(String::new, |ms| {
                    format!("\nSelected text expires in {} min.", ms.div_ceil(60_000))
                });
                sources.set_text(&format!("{project} · {history}{details}"));
                let is_active = s
                    .history_source_turn
                    .as_ref()
                    .is_some_and(|(id, origin)| turn_id.as_ref() == Some(id) && origin == &context);
                if turn_id.is_none() || is_active {
                    displayed_sources = None;
                    clear_source_preview();
                }
                if is_active && !paused && !used_compacted_turn_ids.is_empty() {
                    compacted_count.set_text(&format!(
                        "Earlier exchanges compacted: {}",
                        used_compacted_turn_ids.len()
                    ));
                    compacted_count.set_tooltip_text(Some(&used_compacted_turn_ids.join("\n")));
                    compacted_count.set_visible(true);
                    displayed_sources = turn_id.clone();
                }
                if is_active && !paused && !used_turn_ids.is_empty() {
                    // SharedHost supplies text only after validating the negotiated turn IDs.
                    let has_sources = !used_turns.is_empty();
                    if has_sources {
                        let exchanges = used_turns
                            .iter()
                            .enumerate()
                            .map(|(index, entry)| {
                                format!(
                                    "Exchange {}\nYou\n{}\nEva\n{}",
                                    index + 1,
                                    entry.user,
                                    entry.assistant
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        source_list.set_label(Some(&format!(
                            "Earlier exchanges used ({})",
                            used_turns.len()
                        )));
                        source_text.set_text(&exchanges);
                    } else {
                        source_count
                            .set_text(&format!("Earlier exchanges used: {}", used_turn_ids.len()));
                    }
                    source_count.set_visible(!has_sources);
                    source_list.set_visible(has_sources);
                    displayed_sources = turn_id;
                }
            }
        }
        while let Some(host::Reply::Dialogue {
            turn_id,
            context,
            status: reply_status,
            reply,
        }) = s.client.take_dialogue()
        {
            let status = host::work_card::DialogueStatus::from_wire(&reply_status);
            let model_turn = s
                .plan_draft
                .as_ref()
                .is_some_and(|d| d.matches(&context, &turn_id));
            let exact_current = s.current_context.as_ref() == Some(&context)
                && s.active_turn.as_ref() == Some(&(turn_id.clone(), context.clone()));
            let model_summary = if model_turn && exact_current && !status.pending() {
                s.plan_draft.as_mut().and_then(|d| {
                    d.finish(
                        &context,
                        &turn_id,
                        if reply_status == "generated" {
                            reply.as_deref()
                        } else {
                            None
                        },
                        jterm_core::review_input::contains_noncontrol_visual_spoofing,
                    )
                })
            } else {
                None
            };
            if !model_turn {
                s.dialogue_save
                    .observe(&turn_id, &context, &reply_status, reply.as_deref());
            }
            if s.active_turn.as_ref() == Some(&(turn_id.clone(), context.clone())) {
                let in_current_scope = s.current_context.as_ref() == Some(&context);
                if in_current_scope {
                    dialogue.set_status(status.text);
                    if status.state == host::work_card::DialogueState::Cancelled {
                        if let Some(trace) = &s.latency {
                            trace.mark(latency_trace::Metric::Cancel, 1, dialogue.status_widget());
                        }
                    }
                    if model_turn {
                        if let Some(summary) = model_summary {
                            dialogue.receive(summary);
                        }
                    } else if let Some(reply) = reply.as_deref() {
                        dialogue.receive(reply);
                        s.pending_displayed = Some(turn_id.clone());
                    }
                } else if !status.pending() {
                    earlier.set_text("A reply is available in conversation history.");
                    dialogue.clear();
                }
                if !status.pending() {
                    let editable = !model_turn
                        && s.materials_turn.as_ref() != Some(&turn_id)
                        && in_current_scope
                        && s.dialogue_retry
                            .current_scope(Some(&context))
                            .is_some_and(|scope| {
                                s.dialogue_save
                                    .editable_failure_input_in(
                                        &turn_id,
                                        &context,
                                        &scope.conversation_id,
                                    )
                                    .is_some()
                            });
                    s.dialogue_retry.finished(&turn_id, editable);
                    if reply.is_none() {
                        s.history_source_turn = None;
                    }
                    s.active_turn = None;
                }
            }
        }
        let expected_source = s.history_source_turn.as_ref().map(|(id, _)| id);
        if displayed_sources.is_some() && displayed_sources.as_ref() != expected_source {
            displayed_sources = None;
            clear_source_preview();
        }
        cancel.set_sensitive(s.active_turn.is_some());
        edit_failed.set_visible(dock.is_open() && s.failed_input_to_edit().is_some());
        let project_offer = ready
            && has_conversation
            && s.project_navigation_sink.is_some()
            && s.current_context
                .as_ref()
                .is_some_and(|context| s.project_switch.previous(context).is_some());
        let project_feedback = s
            .project_reset
            .as_ref()
            .map(ProjectReset::status)
            .or_else(|| s.project_switch.status());
        return_project.set_visible(project_offer);
        start_project.set_visible(project_offer);
        start_project.set_sensitive(
            s.dialogue_retry
                .current_scope(s.current_context.as_ref())
                .is_some(),
        );
        project_status.set_text(project_feedback.unwrap_or(""));
        project_status.set_visible(project_feedback.is_some());
        project_choices.set_visible(
            ready && has_conversation && (project_offer || project_feedback.is_some()),
        );
        if dialogue.latest_is_mapped() && window.is_mapped() {
            if let Some(turn_id) = s.pending_displayed.take() {
                s.client.send(Request::DialogueDisplayed { turn_id });
            }
        }
        {
            let current = s.current_context.clone();
            s.client.history.context_changed(current.as_ref());
            let revision = s.client.history.revision();
            if revision != s.history_rendered {
                s.history_rendered = revision;
                history.render(&s.client.history, current.as_ref());
            }
            let revision = s.client.voice_text.revision();
            if revision != s.voice_text_rendered {
                s.voice_text_rendered = revision;
                memory.voice_status.set_text(s.client.voice_text.status());
            }
            let revision = s.client.notices.revision();
            if revision != s.notices_rendered {
                s.notices_rendered = revision;
                let latest = s.client.notices.latest();
                notice_box.set_visible(latest.is_some());
                notice_label.set_text(&latest.map(host::notice::card_text).unwrap_or_default());
            }
            let attention_count = attention.refresh(&s, &state, &dock);
            if caption_rendered != Some((attention_count, revision)) {
                let attention_changed = caption_rendered.is_none_or(|old| old.0 != attention_count);
                caption_rendered = Some((attention_count, revision));
                if let Some(menu) = notice_menu.upgrade() {
                    let latest = s.client.notices.latest();
                    let mut caption = "Eva".to_owned();
                    let mut tooltip = "Open Eva companion".to_owned();
                    if attention_count > 0 {
                        caption.push_str(&format!(" {attention_count}"));
                        tooltip.push_str(&format!(" · {attention_count} need your attention"));
                    }
                    if let Some(notice) = latest {
                        caption.push_str(" •");
                        tooltip.push_str(&format!(" · {}", host::notice::headline(notice)));
                    }
                    menu.set_label(&caption);
                    if attention_changed {
                        if let Some(trace) = &s.latency {
                            trace.mark(
                                latency_trace::Metric::LocalFact,
                                attention_count as u64,
                                &menu,
                            );
                        }
                    }
                    menu_tooltip = tooltip;
                    menu.set_tooltip_text(Some(&menu_tooltip));
                }
            }
            // Acknowledge only what was actually on screen.
            if notice_label.is_mapped() && window.is_mapped() {
                if let Some(id) = s.client.notices.latest().map(|n| n.notice_id.clone()) {
                    s.client.notice_displayed(&id);
                }
            }
            while let Some(handoff) = s.client.take_handoff() {
                match s.handoff_sink.clone() {
                    // Deferred: the task UI reports back into this state.
                    Some(sink) => {
                        let handoff = EvaHandoff {
                            operation_id: handoff.operation_id,
                            title: handoff.title,
                            goal: handoff.goal,
                        };
                        gtk::glib::idle_add_local_once(move || sink(handoff));
                    }
                    None => s
                        .client
                        .handoff_unavailable(&handoff.operation_id, "no_task_composer"),
                }
            }
            watch_task.set_sensitive(
                s.client.gate.proposals_supported()
                    && s.current_context
                        .as_ref()
                        .is_some_and(|c| c.task_id.is_some()),
            );
            let revision = s.client.proposals.revision();
            if revision != s.proposals_rendered {
                s.proposals_rendered = revision;
                let latest = s.client.proposals.latest();
                proposal_box.set_visible(latest.is_some());
                proposal_label.set_text(&latest.map(host::proposal::card_text).unwrap_or_default());
                proposal_status.set_text(s.client.proposals.status());
                while let Some(child) = goals_box.first_child() {
                    goals_box.remove(&child);
                }
                for goal in s.client.proposals.goals() {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let line = gtk::Label::new(Some(&host::proposal::goal_line(goal)));
                    line.set_wrap(true);
                    line.set_xalign(0.);
                    line.set_hexpand(true);
                    let stop = gtk::Button::with_label("Stop");
                    let state = state.clone();
                    let goal_id = goal.goal_id.clone();
                    stop.connect_clicked(move |_| state.borrow_mut().client.cancel_goal(&goal_id));
                    row.append(&line);
                    row.append(&stop);
                    goals_box.append(&row);
                }
            }
        }

        while let Some(reply) = s.client.take_context_access() {
            let host::Reply::ContextAccessReview { evidence } = reply else {
                let State {
                    client, materials, ..
                } = &mut *s;
                materials.receive(client, reply);
                continue;
            };
            if s.selection_request.as_ref().is_some_and(|request| {
                request.context == evidence.context
                    && request.source_event_id == evidence.source_event_id
            }) {
                let project = evidence
                    .context
                    .project_id
                    .as_deref()
                    .unwrap_or("Current pane");
                selection_label.set_text(&format!(
                    "{project} · {} bytes\n\n{}",
                    evidence.text.len(),
                    evidence.text
                ));
                s.selection_review = Some(evidence);
                selection_details.set_visible(true);
                selection_details.set_expanded(true);
                send_selection.set_sensitive(true);
                grant_selection.set_sensitive(true);
            }
        }
        while let Some(reply) = s.client.take_memory() {
            match reply {
                host::Reply::MemoryScopes { scopes, next_after } => {
                    let names: Vec<String> = scopes.iter().map(|s| format!("{:?}", s)).collect();
                    memory.persisted.set_model(Some(&gtk::StringList::new(
                        &names.iter().map(String::as_str).collect::<Vec<_>>(),
                    )));
                    s.memory_scopes = scopes;
                    s.next_memory_scope = next_after;
                }
                host::Reply::TaskScopes { scopes, next_after } => {
                    let names: Vec<String> = scopes
                        .iter()
                        .map(|i| {
                            format!(
                                "Task {} · project {} · owner {}",
                                i.task_id,
                                i.project_id.as_deref().unwrap_or("none"),
                                i.owner_host_id
                            )
                        })
                        .collect();
                    memory.discovered.set_model(Some(&gtk::StringList::new(
                        &names.iter().map(String::as_str).collect::<Vec<_>>(),
                    )));
                    s.task_scopes = scopes;
                    s.next_task_scope = next_after;
                }
                host::Reply::MemoryScopeReview {
                    context,
                    scope,
                    review_id,
                    digest,
                } => {
                    if scope_rules::accepts_review(
                        s.current_context.as_ref(),
                        s.scope_request.as_ref(),
                        &context,
                        &scope,
                    ) {
                        memory.scope_status.set_text(&format!("Review management-only access to {:?}\nOrigin {} / {} · revision {}\nDigest {}\nAllows inspect/edit/delete/clear. Never adopts this task or permits model retrieval.", scope, context.host_id, context.pane_id, context.revision, digest));
                        s.scope_review = Some((context, scope, review_id, digest));
                        memory.scope_approve.set_sensitive(true);
                    }
                }
                host::Reply::MemoryReview { context, review } => {
                    if s.memory_context.as_ref() == Some(&context)
                        && s.current_context.as_ref() == Some(&context)
                        && s.memory_typed_request.is_none()
                    {
                        s.clear_memory_details();
                        memory.status.set_text(&format!(
                            "Review exact change · source {} / {}\n{}\nDigest {}",
                            context.host_id,
                            context.pane_id,
                            host::work_card::memory_review_text(&review),
                            review.digest
                        ));
                        s.memory_review = Some((context, review));
                        memory.approve.set_sensitive(true);
                    }
                }
                host::Reply::MemoryTypedReview {
                    context,
                    kind,
                    review,
                } => {
                    if s.current_context.as_ref() == Some(&context)
                        && s.memory_context.as_ref() == Some(&context)
                        && scope_rules::accepts_typed_memory_review(
                            s.current_context.as_ref(),
                            s.memory_typed_request.as_ref(),
                            &context,
                            kind,
                            &review,
                        )
                    {
                        s.clear_memory_details();
                        memory.status.set_text(&format!(
                            "Review exact change · source {} / {}\n{}\nDigest {}",
                            context.host_id,
                            context.pane_id,
                            host::work_card::typed_memory_review_text(kind, &review),
                            review.digest
                        ));
                        s.memory_review = Some((context, review));
                        memory.approve.set_sensitive(true);
                    }
                }
                host::Reply::MemoryResult {
                    review_id,
                    status: result,
                } if (review_id.is_none() && s.memory_review.is_none())
                    || s.memory_review
                        .as_ref()
                        .is_some_and(|(_, r)| Some(r.id) == review_id) =>
                {
                    memory
                        .status
                        .set_text(&format!("Memory result: {}", result));
                    s.clear_memory_details();
                    memory.approve.set_sensitive(false);
                    s.memory_review = None;
                    s.memory_typed_request = None;
                }
                reply => {
                    let Some(page) = host::work_card::memory_management_page(reply) else {
                        continue;
                    };
                    if s.memory_context.as_ref() == Some(&page.context)
                        && s.current_context.as_ref() == Some(&page.context)
                        && s.listed_scope.as_ref() == Some(&page.scope)
                    {
                        memory.approve.set_sensitive(false);
                        s.memory_next = page.next_before_id;
                        s.memory_entry_kind = None;
                        s.memory_entry = page.entries.into_iter().next().map(|row| {
                            s.memory_entry_kind =
                                row.metadata.as_ref().map(|metadata| metadata.kind);
                            memory.kind.set_selected(
                                MEMORY_KINDS
                                    .iter()
                                    .position(|kind| Some(*kind) == s.memory_entry_kind)
                                    .unwrap_or(0) as u32,
                            );
                            memory
                                .details
                                .set_text(&host::work_card::memory_detail_lines(&row).join("\n"));
                            memory.details.set_visible(true);
                            *s.memory_source_row.borrow_mut() = Some(row.clone());
                            row.entry
                        });
                        if let Some(entry) = &s.memory_entry {
                            memory.status.set_text(&format!(
                                "Memory {} · {:?} · revision {} · consent {} · writes paused {}\n{} = {}",
                                entry.id, entry.scope, entry.revision, entry.consent_status,
                                page.paused, entry.key, entry.value,
                            ));
                            memory.key.set_text(&entry.key);
                            memory.value.set_text(&entry.value);
                        } else {
                            s.clear_memory_details();
                            memory.status.set_text("No memory entries in this scope.");
                        }
                    }
                }
            }
        }
        let generation = s.client.gate.connection_generation();
        let admission = s.client.gate.admission_generation();
        if generation != s.generation || admission != s.admission_generation {
            s.generation = generation;
            s.admission_generation = admission;
            s.geometry = (0, 0, false, 0, 0, 0, 0);
            s.last_exclusions.clear();
            s.last_task = None;
            for pane in s.shell_panes.values_mut() {
                pane.reported = None;
            }
            s.current_context = None;
            s.plans = Default::default();
            s.plan_draft = None;
            s.dialogue_save.clear();
            s.clear_project_conversations();
            let focused_pane = focused_context_pane(&window);
            let restored = if ready {
                s.reconnect_card_context.take().filter(|context| {
                    scope_rules::may_resume_after_reconnect(
                        &context.pane_id,
                        focused_pane.as_deref(),
                        window.is_active(),
                    ) && s.matches_mapped_local_pane(context, &window)
                })
            } else {
                None
            };
            if let Some(context) = restored {
                // GTK focus may be outside a terminal or in another window
                // during re-admission. The actual owned pane is still live.
                if let Some(project) = &context.project_id {
                    s.assign_project(&context, project.clone());
                }
                s.register_context(context);
            } else if let Some(pane_id) =
                focused_pane.filter(|pane| !s.defer_context_focus(pane, &window))
            {
                let task_id = s.shell_task_id(&pane_id, &window);
                let context = host::ContextRef {
                    host_id: s.client.gate.host_id().into(),
                    pane_id,
                    task_id,
                    project_id: None,
                    revision: 0,
                };
                s.register_context(context);
            }
            s.invalidate_memory_management();
            s.memory_review = None;
            s.memory_typed_request = None;
            s.selection_request = None;
            s.selection_review = None;
            selection_details.set_visible(false);
            send_selection.set_sensitive(false);
            grant_selection.set_sensitive(false);
            s.memory_context = None;
            s.memory_entry = None;
            memory.approve.set_sensitive(false);
            s.client.send(Request::Input {
                active: true,
                selecting: false,
            });
            s.blocked = true;
        }
        s.sync_shell_panes(&window);
        if s.plan_draft.as_ref().is_some_and(|d| {
            s.current_context
                .as_ref()
                .is_none_or(|c| d.view(c).is_none())
        }) || !s.client.gate.admits_work_card()
        {
            s.plan_draft = None;
        }
        plan_pane.render_model(
            s.current_context.as_ref(),
            s.plan_draft
                .as_ref()
                .and_then(|d| s.current_context.as_ref().and_then(|c| d.view(c)))
                .cloned(),
            s.active_turn.is_some() || !s.client.gate.admits_work_card(),
        );

        {
            let State {
                client,
                plans,
                current_context,
                ..
            } = &mut *s;
            plans.drain(client, current_context.as_ref(), now);
            let key = (
                client.gate.admits_work_card(),
                current_context.clone(),
                plans.deadline(),
                client.proposals.revision(),
                plans.memory_report_source_revision(),
            );
            if changed || rendered_plan_key.as_ref() != Some(&key) {
                let view = current_context
                    .as_ref()
                    .and_then(|context| plans.view(client, context));
                plan_pane.render(current_context.as_ref(), view);
                rendered_plan_key = Some(key);
            }
            let standalone = client.proposals.latest().is_some_and(|proposal| {
                !client.proposals.is_plan_bound(&proposal.proposal_id)
                    && !plans.manages_proposal(&proposal.proposal_id)
            });
            proposal_approve.set_sensitive(standalone);
        }
        s.render_memory_report_source();
        if changed {
            s.skin = atlas::Skin::from_key(s.client.gate.skin()).unwrap_or(atlas::Skin::Cat);
            s.motion = match s.client.gate.motion() {
                "full" => atlas::Motion::Full,
                "static" => atlas::Motion::Static,
                _ => atlas::Motion::Calm,
            };
        }
        applying.set(true);
        skin.set_selected(s.skin as u32);
        motion.set_selected(match s.motion {
            atlas::Motion::Full => 0,
            atlas::Motion::Calm => 1,
            atlas::Motion::Static => 2,
        });
        applying.set(false);
        let detail = s
            .client
            .gate
            .operation_error()
            .unwrap_or(s.client.gate.status());
        residence_detail.set_text(detail);
        status.set_text(match detail {
            "residence: safe_geometry_required" => "Eva is ready in the work card.",
            "Eva moving — awaiting cleared frame" => {
                "Eva is waiting for the original window to release it."
            }
            "Eva connected — awaiting residence" | "Eva · waiting" => "Eva is connected.",
            _ => detail,
        });
        let busy = s.close_work.as_ref().is_some_and(|probe| probe());
        if s.close.should_cancel_for_work(busy) {
            log::debug!(target: "eva_native_host", "GTK close cancelled by new terminal work");
            s.cancel_close();
        }
        if let Some(poll) = &s.on_close_poll {
            // The app checks its live pane set, including panes added after
            // the close request. Reuse this source while withdrawal is active.
            poll();
        }
        close_bar.set_visible(s.close.waiting());
        let accepted = s.ready_to_close();
        if let Some(revision) = s.close.queue_completion(accepted) {
            let state = Rc::downgrade(&state);
            gtk::glib::idle_add_local_once(move || {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let ready = {
                    let mut s = state.borrow_mut();
                    if !s.close.completion_current(revision) {
                        return;
                    }
                    if !s.ready_to_close() {
                        s.close.retry_completion(revision);
                        return;
                    }
                    let busy = s.close_work.as_ref().is_some_and(|probe| probe());
                    if s.close.should_cancel_for_work(busy) {
                        s.cancel_close();
                        return;
                    }
                    s.on_close_ready.clone()
                };
                // Reentering the application's ordinary guards must not keep
                // the State RefCell borrowed or trust an obsolete callback.
                if let Some(ready) = ready {
                    ready(revision);
                }
            });
        }

        let motion_limit = if gtk::Settings::default()
            .is_some_and(|settings| !settings.is_gtk_enable_animations())
        {
            atlas::Motion::Static
        } else if s.motion == atlas::Motion::Full
            && (s.client.gate.quiet() || s.client.gate.night())
        {
            atlas::Motion::Calm
        } else {
            s.motion
        };
        expression_updates.restrict_motion(motion_limit);
        let Some(known_pose) = atlas::Pose::from_key(s.client.gate.pose()) else {
            body.set_visible(false);
            status.set_text("Eva hidden — unsupported pose");
            s.next = None;
            s.frame = None;
            s.compact_frame = None;
            s.resident_visible = false;
            body.set_tooltip_text(None);
            body.update_property(&[gtk::accessible::Property::Label("")]);
            s.last_resident_pose = None;
            if let Some(menu) = notice_menu.upgrade() {
                menu.set_tooltip_text(Some(&menu_tooltip));
                menu.update_property(&[gtk::accessible::Property::Label(&menu_tooltip)]);
            }
            return gtk::glib::ControlFlow::Continue;
        };
        let work_pose = s.client.gate.work_pose();
        let previous_work_pose = s.last_resident_pose.and_then(|(_, work)| work);
        let pose_changed = {
            let State {
                last_resident_pose,
                started,
                ..
            } = &mut *s;
            update_resident_clock(last_resident_pose, started, known_pose, work_pose, now)
        };
        if pose_changed {
            s.next = Some(now);
        }
        let owner = s.client.gate.token().map(|token| {
            (
                s.client.gate.connection_generation(),
                s.client.gate.admission_generation(),
                token.incarnation,
                token.epoch,
                s.current_context
                    .as_ref()
                    .map_or(0, |context| context.revision),
            )
        });
        let owner_changed = {
            let State {
                resident_owner,
                resident_visible,
                started,
                next,
                ..
            } = &mut *s;
            update_resident_owner(resident_owner, resident_visible, started, next, owner, now)
        };
        let animation_due = s.latency.is_some()
            && !changed
            && !pose_changed
            && !owner_changed
            && s.resident_visible
            && s.next.is_some_and(|t| now >= t);
        let mut request = atlas::Request::new(s.skin, known_pose);
        request.motion = motion_limit;
        request.elapsed_ms = now.duration_since(s.started).as_millis() as u64;
        request.reduced_motion =
            gtk::Settings::default().is_some_and(|settings| !settings.is_gtk_enable_animations());
        let style = (
            s.skin,
            request.motion,
            request.reduced_motion,
            s.high_contrast,
        );
        let style_changed = s.resident_style != Some(style);
        s.resident_style = Some(style);
        let semantic_changed = pose_changed || owner_changed || style_changed;
        let due = s.next.is_some_and(|deadline| now >= deadline);
        let active = s.resident_visible && !expression_updates.is_active();
        // Inactive fixed grids retain measured bounds. Only visible artwork
        // advances its sampler and frame deadline.
        let mut sampled = (s.frame.is_none(), s.compact_frame.is_none());
        if active && (semantic_changed || due) {
            sampled.0 |= !s.compact_animated;
            sampled.1 |= s.compact_animated;
        }
        let mut paint_changed = sampled.0 || sampled.1 || semantic_changed;
        if paint_changed {
            refresh_resident_body(
                &mut s,
                request,
                work_pose,
                (
                    &full_layout,
                    &compact_art_layout,
                    &compact_layout,
                    &compact_work_layout,
                    &compact_large_layout,
                ),
                sampled,
                semantic_changed,
            );
        }
        let context = body.pango_context();
        let context_id = context.as_ptr() as usize;
        if context_id != s.pango_context_id {
            full_layout = body.create_pango_layout(None);
            compact_layout = body.create_pango_layout(None);
            compact_work_layout = body.create_pango_layout(None);
            compact_art_layout = body.create_pango_layout(None);
            compact_large_layout = body.create_pango_layout(None);
            compact_large_layout.set_markup(&s.compact_large_markup);
            compact_art_layout.set_markup(&s.compact_art_markup);
            full_layout.set_markup(&s.full_markup);
            compact_layout.set_markup(&s.compact_markup);
            compact_work_layout.set_markup(&s.compact_work_markup);
            s.pango_context_id = context_id;
        }
        let serial = context.serial();
        if serial != s.pango_serial {
            full_layout.context_changed();
            compact_layout.context_changed();
            compact_work_layout.context_changed();
            compact_art_layout.context_changed();
            compact_large_layout.context_changed();
            s.pango_serial = serial;
        }
        let full_size = measured_extent(&full_layout);
        let compact_size = measured_extent(&compact_layout);
        let compact_work_size = measured_extent(&compact_work_layout);
        let compact_art_size = measured_extent(&compact_art_layout);
        let compact_large_size = padded_extent(measured_extent(&compact_large_layout), 8);
        let size = (overlay.width(), overlay.height());
        let dock_open = dock.is_open();
        let dock_bounds = dock.body_exclusion();
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        let idle_composer = dock_bounds.is_some()
            && input.can_fill()
            && focus.as_ref() == Some(input.view.upcast_ref::<gtk::Widget>());
        let editable = focus
            .as_ref()
            .is_some_and(|widget| focused_widget_blocks_body(widget, idle_composer));
        let (protected, mut exclusions) = protections(overlay.upcast_ref(), &overlay);
        let dock_region_full = dock_bounds.is_some() && exclusions.len() >= host::MAX_REGIONS;
        if let Some(bounds) = dock_bounds.as_ref().filter(|_| !dock_region_full) {
            exclusions.push(Rect {
                x: f64::from(bounds.x()) - 8.,
                y: f64::from(bounds.y()) - 8.,
                width: f64::from(bounds.width()) + 16.,
                height: f64::from(bounds.height()) + 16.,
            });
        }
        let modal = dock_open
            && gtk::Window::list_toplevels().iter().any(|widget| {
                widget.downcast_ref::<gtk::Window>().is_some_and(|dialog| {
                    dialog.is_mapped()
                        && dialog.is_modal()
                        && dialog.transient_for().as_ref() == Some(&window)
                })
            });
        let surface_conflict = s.client.gate.possible_body_token().is_some_and(|token| {
            s.frame_clock_binding
                .as_ref()
                .is_some_and(|binding| !s.surface_lease.can_paint(token, &binding.domain.surface))
        });
        let blocked = !native_source_valid
            || s.client.gate.withdrawal_pending()
            || surface_conflict
            || protected
            || s.selecting
            || now < s.input_until
            || editable
            || (dock_open && !window.is_active())
            || modal
            || (dock_open && dock_bounds.is_none())
            || dock_region_full;
        if blocked != s.blocked {
            s.blocked = blocked;
            let selecting = s.selecting;
            s.client.send(Request::Input {
                active: blocked,
                selecting,
            });
        }
        let placement = if !blocked && window.is_mapped() && overlay.is_mapped() {
            let preferred = resident_body_placement(
                size,
                &exclusions,
                full_size,
                [compact_large_size, compact_art_size],
                compact_size,
                compact_work_size,
                work_pose.is_some(),
            );
            let previous = task_cue_continues(
                previous_work_pose,
                work_pose,
                s.resident_visible && body.is_visible() && body.is_mapped(),
                owner_changed,
                s.pending_recall,
            )
            .then(|| {
                (
                    Rect {
                        x: s.geometry.3 as f64,
                        y: s.geometry.4 as f64,
                        width: s.geometry.5 as f64,
                        height: s.geometry.6 as f64,
                    },
                    s.compact,
                    s.compact_work,
                    s.compact_animated,
                    s.compact_large,
                )
            });
            retain_task_placement(
                size,
                &exclusions,
                [
                    full_size,
                    compact_large_size,
                    compact_art_size,
                    compact_work_size,
                    compact_size,
                ],
                previous,
                preferred,
            )
        } else {
            None
        };
        if size != (s.geometry.0, s.geometry.1) || exclusions != s.last_exclusions {
            log::debug!(target: "eva_native_geometry", "viewport={size:?} grids={:?} blocked={blocked} regions={} placement={placement:?} exclusions={exclusions:?}", [full_size, compact_large_size, compact_art_size, compact_work_size, compact_size], exclusions.len());
        }
        let safe = placement.is_some();
        let (candidate, compact, compact_work, compact_animated, compact_large) = placement
            .unwrap_or((
                Rect {
                    x: 0.,
                    y: 0.,
                    width: 1.,
                    height: 1.,
                },
                false,
                false,
                false,
                false,
            ));
        let on_light = safe && light_surface(overlay.upcast_ref(), &overlay, candidate);
        if on_light != s.on_light {
            s.on_light = on_light;
            refresh_resident_body(
                &mut s,
                request,
                work_pose,
                (
                    &full_layout,
                    &compact_art_layout,
                    &compact_layout,
                    &compact_work_layout,
                    &compact_large_layout,
                ),
                (false, false),
                true,
            );
            paint_changed = true;
        }
        let layout = (
            size.0,
            size.1,
            safe,
            candidate.x as i32,
            candidate.y as i32,
            candidate.width as i32,
            candidate.height as i32,
        );
        let mode_changed = s.compact != compact
            || s.compact_work != compact_work
            || s.compact_animated != compact_animated
            || s.compact_large != compact_large;
        if mode_changed {
            s.compact = compact;
            s.compact_work = compact_work;
            s.compact_animated = compact_animated;
            s.compact_large = compact_large;
        }
        clip.set_margin_start(candidate.x.max(0.) as i32);
        clip.set_margin_top(candidate.y.max(0.) as i32);
        clip.set_inset(if compact_large { 8 } else { 0 });
        clip.set_bounds(
            candidate.width.ceil() as i32,
            candidate.height.ceil() as i32,
        );
        if layout != s.geometry || exclusions != s.last_exclusions {
            s.last_exclusions = exclusions.clone();
            s.geometry = layout;
            s.revision += 1;
            let revision = s.revision;
            let viewport = Rect {
                x: 0.,
                y: 0.,
                width: size.0.max(1) as f64,
                height: size.1.max(1) as f64,
            };
            let candidates = if safe { vec![candidate] } else { vec![] };
            s.client.send(Request::Geometry {
                revision,
                viewport,
                candidates,
                exclusions,
            });
            s.client.send(Request::Focus {
                focused: window.is_active(),
            });
        }
        if s.pending_recall && safe && !dock.is_open() {
            s.client.send(Request::Recall);
            s.pending_recall = false;
        }
        let visible = safe && s.client.gate.token().is_some() && !expression_updates.is_active();
        if !visible {
            hide_resident_body(&mut s, &body, notice_menu.upgrade().as_ref(), &menu_tooltip);
            s.queue_presentation_probe(&overlay, false, now);
            return gtk::glib::ControlFlow::Continue;
        }
        let Some(surface) = s
            .frame_clock_binding
            .as_ref()
            .map(|binding| binding.domain.surface.clone())
        else {
            hide_resident_body(&mut s, &body, notice_menu.upgrade().as_ref(), &menu_tooltip);
            return gtk::glib::ControlFlow::Continue;
        };
        let Some(token) = s.client.gate.token().cloned() else {
            hide_resident_body(&mut s, &body, notice_menu.upgrade().as_ref(), &menu_tooltip);
            return gtk::glib::ControlFlow::Continue;
        };
        if !s.surface_lease.record_body(token, surface) {
            hide_resident_body(&mut s, &body, notice_menu.upgrade().as_ref(), &menu_tooltip);
            return gtk::glib::ControlFlow::Continue;
        }
        let was_visible = s.resident_visible && body.is_visible();
        let activated = activate_resident_clock(&mut s.started, was_visible, now);
        if activated {
            if request.elapsed_ms != 0 {
                sampled = (false, false);
            }
            request.elapsed_ms = 0;
        }
        let selected = (!compact_animated, compact_animated);
        let refresh_selected = (activated || mode_changed)
            && ((selected.0 && !sampled.0) || (selected.1 && !sampled.1));
        if refresh_selected {
            refresh_resident_body(
                &mut s,
                request,
                work_pose,
                (
                    &full_layout,
                    &compact_art_layout,
                    &compact_layout,
                    &compact_work_layout,
                    &compact_large_layout,
                ),
                selected,
                false,
            );
            sampled.0 |= selected.0;
            sampled.1 |= selected.1;
            paint_changed = true;
        }
        s.resident_visible = true;
        if (selected.0 && sampled.0) || (selected.1 && sampled.1) {
            s.next = resident_deadline(
                s.frame.as_ref(),
                s.compact_frame.as_ref(),
                compact,
                compact_animated,
                now,
            );
        } else if compact && !compact_animated {
            s.next = None;
        }
        if let Some(menu) = notice_menu.upgrade() {
            let frame = if compact_animated {
                s.compact_frame.as_ref()
            } else {
                s.frame.as_ref()
            };
            let tooltip = resident_tooltip(
                &menu_tooltip,
                frame.map(|frame| frame.accessible_label.as_str()),
            );
            if menu.tooltip_text().as_deref() != Some(tooltip.as_str()) {
                menu.set_tooltip_text(Some(&tooltip));
                menu.update_property(&[gtk::accessible::Property::Label(&tooltip)]);
            }
        }
        if paint_changed || !body.is_visible() || mode_changed {
            let text = if compact_large {
                &s.compact_large_markup
            } else if compact_animated {
                &s.compact_art_markup
            } else if compact_work {
                &s.compact_work_markup
            } else if compact {
                &s.compact_markup
            } else {
                &s.full_markup
            };
            if body.label() != *text {
                if animation_due && body.is_mapped() && !mode_changed {
                    if let Some(trace) = &s.latency {
                        trace.animation_submitted();
                    }
                }
                body.set_markup(text);
            }
            let frame = if compact_animated {
                s.compact_frame.as_ref()
            } else {
                s.frame.as_ref()
            };
            if let Some(frame) = frame {
                body.set_tooltip_text(Some(&frame.accessible_label));
                body.update_property(&[gtk::accessible::Property::Label(&frame.accessible_label)]);
            }
            body.set_visible(true);
        }
        if body.is_mapped() {
            if let Some(trace) = &s.latency {
                let static_motion = s.motion == atlas::Motion::Static
                    || gtk::Settings::default().is_some_and(|v| !v.is_gtk_enable_animations());
                trace.observe_motion(if static_motion {
                    latency_trace::Motion::Static
                } else {
                    latency_trace::Motion::Animated
                });
            }
        }
        s.queue_presentation_probe(&overlay, true, now);
        gtk::glib::ControlFlow::Continue
    };
    let next = move || {
        let state = deadline_state.borrow();
        let now = Instant::now();
        // A quiet reconciliation covers layout changes without a native event.
        // Rendering and authority checks use their own earlier deadlines.
        let mut deadline = now + Duration::from_millis(450);
        for near in [
            state.next.filter(|_| !expression_deadline.is_active()),
            #[cfg(target_os = "linux")]
            state.wayland_owner.retry_at(),
            (state.input_until > now).then_some(state.input_until),
            state.presentation_retry.deadline().filter(|at| *at > now),
            state
                .project_switch
                .return_deadline()
                .filter(|at| *at > now),
            state
                .project_reset
                .as_ref()
                .and_then(|reset| reset.deadline)
                .filter(|at| *at > now),
            state.plans.deadline(),
            state.materials.deadline(),
            (!state.pending_frames.is_empty()).then(|| now + Duration::from_millis(25)),
            state
                .close
                .waiting()
                .then(|| now + Duration::from_millis(50)),
        ]
        .into_iter()
        .flatten()
        {
            deadline = deadline.min(near);
        }
        deadline
    };
    work_wake::install(wake, wake_receiver, step, next);
}

#[cfg(test)]
use crate::eva_companion_paint::markup;

fn refresh_resident_body(
    state: &mut State,
    request: atlas::Request,
    work: Option<host::TaskStatus>,
    layouts: (
        &gtk::pango::Layout,
        &gtk::pango::Layout,
        &gtk::pango::Layout,
        &gtk::pango::Layout,
        &gtk::pango::Layout,
    ),
    sample: (bool, bool),
    repaint: bool,
) {
    let local_calm_idle = state.client.gate.local_calm_idle();
    if sample.0 {
        state.frame = host::expressions::sample_body(request, work, false, local_calm_idle);
    }
    if sample.1 {
        state.compact_frame = host::expressions::sample_body(request, work, true, local_calm_idle);
    }
    if sample.0 || repaint {
        if let Some(frame) = state.frame.as_ref() {
            let next = crate::eva_companion_paint::markup_on_surface(
                frame,
                state.skin,
                state.high_contrast,
                state.on_light,
            );
            if state.full_markup != next {
                layouts.0.set_markup(&next);
                state.full_markup = next;
            }
        }
    }
    if sample.1 || repaint {
        if let Some(frame) = state.compact_frame.as_ref() {
            let next = crate::eva_companion_paint::markup_on_surface(
                frame,
                state.skin,
                state.high_contrast,
                state.on_light,
            );
            if state.compact_art_markup != next {
                layouts.1.set_markup(&next);
                state.compact_art_markup = next;
            }
            let larger = crate::eva_companion_paint::markup_on_surface_at_size(
                frame,
                state.skin,
                state.high_contrast,
                state.on_light,
                9000,
            );
            if state.compact_large_markup != larger {
                layouts.4.set_markup(&larger);
                state.compact_large_markup = larger;
            }
        }
    }
    if repaint || state.compact_markup.is_empty() {
        let sketch = compact_body_markup(state.skin, None, state.high_contrast, state.on_light);
        let sketch_work =
            compact_body_markup(state.skin, work, state.high_contrast, state.on_light);
        for (current, next, layout) in [
            (&mut state.compact_markup, sketch, layouts.2),
            (&mut state.compact_work_markup, sketch_work, layouts.3),
        ] {
            if *current != next {
                layout.set_markup(&next);
                *current = next;
            }
        }
    }
}

fn update_resident_owner(
    previous: &mut Option<(u64, u64, u64, u64, u64)>,
    visible: &mut bool,
    started: &mut Instant,
    deadline: &mut Option<Instant>,
    owner: Option<(u64, u64, u64, u64, u64)>,
    now: Instant,
) -> bool {
    if *previous == owner {
        return false;
    }
    *previous = owner;
    stop_resident_clock(visible, deadline);
    *started = now;
    true
}

fn activate_resident_clock(started: &mut Instant, was_visible: bool, now: Instant) -> bool {
    if was_visible {
        return false;
    }
    *started = now;
    true
}

fn resident_deadline(
    full: Option<&atlas::Frame>,
    compact: Option<&atlas::Frame>,
    small: bool,
    animated: bool,
    now: Instant,
) -> Option<Instant> {
    let frame = if animated {
        compact
    } else if small {
        None
    } else {
        full
    };
    frame
        .and_then(|frame| frame.next_frame_in_ms)
        .map(|ms| now + Duration::from_millis(ms.max(1)))
}

fn hide_current_resident(state: &mut State) {
    state.resident_visible = false;
    state.next = None;
    let menu = state.card_menu.upgrade();
    let tooltip = menu
        .as_ref()
        .and_then(|menu| menu.tooltip_text())
        .map(|tooltip| {
            tooltip
                .lines()
                .next()
                .unwrap_or("Open Eva companion")
                .to_owned()
        })
        .unwrap_or_else(|| "Open Eva companion".to_owned());
    if let Some(body) = state.body.upgrade() {
        hide_resident_body(state, &body, menu.as_ref(), &tooltip);
    }
}

fn stop_resident_clock(visible: &mut bool, deadline: &mut Option<Instant>) {
    *visible = false;
    *deadline = None;
}

fn clear_resident_readout(body: &gtk::Label, menu: Option<&gtk::ToggleButton>, tooltip: &str) {
    let had_description = body.is_visible() || body.tooltip_text().is_some();
    body.set_visible(false);
    if had_description {
        body.set_tooltip_text(None);
        body.update_property(&[gtk::accessible::Property::Label("")]);
    }
    if let Some(menu) = menu {
        if menu.tooltip_text().as_deref() != Some(tooltip) {
            menu.set_tooltip_text(Some(tooltip));
            menu.update_property(&[gtk::accessible::Property::Label(tooltip)]);
        }
    }
}

fn hide_resident_body(
    state: &mut State,
    body: &gtk::Label,
    menu: Option<&gtk::ToggleButton>,
    tooltip: &str,
) {
    stop_resident_clock(&mut state.resident_visible, &mut state.next);
    clear_resident_readout(body, menu, tooltip);
}

fn padded_extent(size: (i32, i32), inset: i32) -> (i32, i32) {
    let padding = inset.max(0).saturating_mul(2);
    (
        size.0.saturating_add(padding),
        size.1.saturating_add(padding),
    )
}

fn resident_body_placement(
    size: (i32, i32),
    exclusions: &[Rect],
    full: (i32, i32),
    compact_art: [(i32, i32); 2],
    sketch: (i32, i32),
    sketch_work: (i32, i32),
    has_work: bool,
) -> Option<(Rect, bool, bool, bool, bool)> {
    let mut attempted = Vec::with_capacity(5);
    for (dimensions, small, work, animated, large) in [
        (full, false, false, false, false),
        (compact_art[0], true, false, true, true),
        (compact_art[1], true, false, true, false),
        (sketch_work, true, has_work, false, false),
        (sketch, true, false, false, false),
    ] {
        if attempted.contains(&dimensions) {
            continue;
        }
        attempted.push(dimensions);
        if let Some(bounds) = safe_size(size, exclusions, dimensions) {
            return Some((bounds, small, work, animated, large));
        }
    }
    None
}
fn task_cue_continues(
    previous: Option<host::TaskStatus>,
    current: Option<host::TaskStatus>,
    visible: bool,
    owner_changed: bool,
    recalling: bool,
) -> bool {
    previous.is_some() && current.is_some() && visible && !owner_changed && !recalling
}

fn retain_task_placement(
    size: (i32, i32),
    exclusions: &[Rect],
    dimensions: [(i32, i32); 5],
    previous: Option<(Rect, bool, bool, bool, bool)>,
    preferred: Option<(Rect, bool, bool, bool, bool)>,
) -> Option<(Rect, bool, bool, bool, bool)> {
    let preferred = preferred?;
    let Some((anchor, small, work, animated, large)) = previous else {
        return Some(preferred);
    };
    let tier = match (small, work, animated, large) {
        (false, false, false, false) => 0,
        (true, false, true, true) => 1,
        (true, false, true, false) => 2,
        (true, true, false, false) => 3,
        (true, false, false, false) => 4,
        _ => return Some(preferred),
    };
    // A plain sketch must give way to a representation with a visible task cue.
    if tier == 4 && (!preferred.1 || preferred.2 || preferred.3) {
        return Some(preferred);
    }
    let (width, height) = dimensions[tier];
    let bounds = Rect {
        x: anchor.x,
        y: anchor.y,
        width: width as f64,
        height: height as f64,
    };
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: size.0 as f64,
        height: size.1 as f64,
    };
    if viewport.valid()
        && bounds.valid()
        && viewport.contains(bounds)
        && exclusions.len() <= host::MAX_REGIONS
        && exclusions
            .iter()
            .all(|region| region.valid() && !region.overlaps(bounds))
    {
        Some((bounds, small, work, animated, large))
    } else {
        Some(preferred)
    }
}
fn update_resident_clock(
    previous: &mut Option<(atlas::Pose, Option<host::TaskStatus>)>,
    started: &mut Instant,
    pose: atlas::Pose,
    work: Option<host::TaskStatus>,
    now: Instant,
) -> bool {
    let identity = Some((pose, work));
    if *previous == identity {
        return false;
    }
    *previous = identity;
    *started = now;
    true
}

fn compact_body_markup(
    skin: atlas::Skin,
    work: Option<host::TaskStatus>,
    high_contrast: bool,
    light: bool,
) -> String {
    let [r, g, b] = crate::eva_companion_paint::surface_color(
        skin.palette(high_contrast).color(atlas::Ink::Outline),
        high_contrast,
        light,
    );
    let mut text = skin.original_sketch().to_owned();
    if let Some(work) = work {
        text.push('\n');
        text.push_str(host::expressions::work_label(work));
    }
    format!("<span font_family=\"monospace\" size=\"9000\" foreground=\"#{r:02x}{g:02x}{b:02x}\">{}</span>", gtk::glib::markup_escape_text(&text))
}

fn resident_placement(
    size: (i32, i32),
    exclusions: &[Rect],
    full: (i32, i32),
    compact: (i32, i32),
    compact_work: (i32, i32),
    has_work: bool,
) -> Option<(Rect, bool, bool)> {
    let mut attempted = Vec::with_capacity(3);
    for (dimensions, small, work) in [
        (full, false, false),
        (compact_work, true, has_work),
        (compact, true, false),
    ] {
        if attempted.contains(&dimensions) {
            continue;
        }
        attempted.push(dimensions);
        if let Some(bounds) = safe_size(size, exclusions, dimensions) {
            return Some((bounds, small, work));
        }
    }
    None
}

fn resident_tooltip(base: &str, description: Option<&str>) -> String {
    match description.filter(|description| !description.is_empty() && !base.contains(description)) {
        Some(description) => format!("{base}\n{description}"),
        None => base.to_owned(),
    }
}

#[cfg(test)]
#[path = "gtk_clock_fixture.rs"]
mod clock_fixture;

fn motion_key(m: atlas::Motion) -> &'static str {
    match m {
        atlas::Motion::Full => "full",
        atlas::Motion::Calm => "calm",
        atlas::Motion::Static => "static",
    }
}

type HostRegistration = (
    gtk::glib::WeakRef<gtk::Window>,
    std::rc::Weak<RefCell<State>>,
);

thread_local! {
    static HOSTS: RefCell<Vec<HostRegistration>> = const { RefCell::new(Vec::new()) };
}
fn with_state(window: &gtk::Window, f: impl FnOnce(&mut State)) {
    if let Some(state) = registered_state(window) {
        let mut state = state.borrow_mut();
        f(&mut state);
        state.wake.notify();
    }
}

fn sync_focused_terminal(window: &gtk::Window, state: &Rc<RefCell<State>>) {
    let Some(pane) = focused_context_pane(window) else {
        return;
    };
    let Ok(mut s) = state.try_borrow_mut() else {
        // Clearing old reply widgets can move GTK focus during an IPC update.
        // Read the actual native focus after that update releases the state.
        let window = window.downgrade();
        let state = Rc::downgrade(state);
        gtk::glib::idle_add_local_once(move || {
            if let (Some(window), Some(state)) = (window.upgrade(), state.upgrade()) {
                sync_focused_terminal(&window, &state);
            }
        });
        return;
    };
    if s.defer_context_focus(&pane, window) {
        return;
    }
    let task_id = s.shell_task_id(&pane, window);
    if s.current_context
        .as_ref()
        .is_some_and(|c| c.pane_id == pane && c.task_id == task_id)
    {
        return;
    }
    let context = host::ContextRef {
        host_id: s.client.gate.host_id().into(),
        pane_id: pane,
        task_id,
        project_id: None,
        revision: 0,
    };
    s.register_context(context);
}

fn registered_state(window: &gtk::Window) -> Option<Rc<RefCell<State>>> {
    HOSTS.with(|hosts| {
        hosts.borrow().iter().find_map(|(registered, state)| {
            if registered.upgrade().as_ref() == Some(window) {
                state.upgrade()
            } else {
                None
            }
        })
    })
}

pub(crate) fn set_attention_rows(window: &gtk::Window, rows: Vec<(WorkspaceRow, Option<String>)>) {
    if let Some(state) = registered_state(window) {
        let mut state = state.borrow_mut();
        if state.attention_rows != rows {
            state.attention_rows = rows;
            state.attention_revision = state.attention_revision.wrapping_add(1);
            state.wake.notify();
        }
    }
}

pub(crate) fn attention_current(window: &gtk::Window, item: &eva_task_attention::Item) -> bool {
    registered_state(window).is_some_and(|state| state.borrow().attention_current(item))
}

pub(crate) fn project_navigation_current(
    window: &gtk::Window,
    request: &ProjectNavigation,
) -> bool {
    registered_state(window).is_some_and(|state| {
        let state = state.borrow();
        state.client.gate.admits_work_card()
            && state.current_context.as_ref() == Some(&request.current)
            && state.project_navigation.as_ref() == Some(request)
            && state
                .project_switch
                .return_deadline()
                .is_some_and(|deadline| Instant::now() < deadline)
            && state.project_origin_available(window, &request.origin)
    })
}

pub(crate) fn project_navigation_failed(window: &gtk::Window, request: &ProjectNavigation) {
    with_state(window, |state| {
        if state.project_navigation.as_ref() == Some(request) {
            state.project_switch.unavailable();
            state.project_navigation = None;
        }
    });
}

impl State {
    fn attention_current(&self, item: &eva_task_attention::Item) -> bool {
        self.attention_rows.iter().any(|(row, project)| {
            row.facts.task_id == Some(item.task_id)
                && eva_task_attention::for_row(
                    row,
                    self.current_context.as_ref(),
                    project.as_deref(),
                )
                .is_some_and(|current| current.same_destination(item))
        })
    }
}

pub(crate) fn attention_project(task: &jterm_core::agent_task::AgentTask) -> Option<String> {
    #[cfg(feature = "eva-handoff-recovery")]
    {
        task.eva_handoff
            .as_ref()
            .and_then(|binding| binding.project_id.clone())
    }
    #[cfg(not(feature = "eva-handoff-recovery"))]
    {
        let _ = task;
        None
    }
}
pub(crate) fn observe_terminal_grid(window: &gtk::Window, pane: Option<(gtk::Widget, u16)>) {
    let Some(state) = registered_state(window) else {
        return;
    };
    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    let measurement = pane.and_then(|(pane, columns)| work_dock::Grid::observe(&pane, columns));
    let changed = match (&state.terminal_grid, &measurement) {
        (Some(old), Some(new)) => !old.same_measurement(new),
        (None, None) => false,
        _ => true,
    };
    if changed {
        state.terminal_grid = measurement;
        if state
            .card_menu
            .upgrade()
            .is_some_and(|menu| menu.is_active())
        {
            state.wake.notify();
        }
    }
}

pub(crate) enum WorkCardEntry {
    Ask,
    ExplainSelection,
    NeedsYou,
}

pub(crate) fn pause_cloud(window: &gtk::Window) {
    with_state(window, |state| {
        let _ = state
            .client
            .set_cloud_mode(host::provider::CloudMode::Local);
    });
}

pub(crate) fn open_work_card(window: &gtk::Window, entry: WorkCardEntry) {
    with_state(window, |s| {
        let menu = s.card_menu.clone();
        let dock = s.card_dock.clone();
        let grid = s.terminal_grid.clone();
        let input = s.card_input.clone();
        let selection = s.card_selection.clone();
        let needs_you = s.card_needs_you.clone();
        // Let the command palette finish releasing its keyboard grab first.
        gtk::glib::idle_add_local_once(move || {
            let (Some(menu), Some(dock)) = (menu.upgrade(), dock.upgrade()) else {
                return;
            };
            // Review the native terminal before the work card can claim the
            // primary selection through a focusable text label.
            if matches!(entry, WorkCardEntry::ExplainSelection) {
                if let Some(selection) = selection.upgrade() {
                    selection.emit_clicked();
                }
            }
            menu.set_active(true);
            dock.refresh(grid.as_ref());
            match entry {
                WorkCardEntry::Ask => {
                    if let Some(input) = input.upgrade() {
                        input.grab_focus();
                    }
                }
                WorkCardEntry::NeedsYou => {
                    if let Some(needs_you) = needs_you.upgrade() {
                        needs_you.set_expanded(true);
                        needs_you.grab_focus();
                    }
                }
                WorkCardEntry::ExplainSelection => {}
            }
        });
    });
}

pub(crate) fn review_workspace_materials(
    window: &gtk::Window,
    id: jterm_core::agent_workspace::ConversationId,
    revision: u64,
    selected: Rc<dyn Fn() -> bool>,
) {
    with_state(window, |state| {
        let Some(context) = state.current_context.clone() else {
            return;
        };
        if state.active_turn.is_some()
            || state.project_reset.is_some()
            || state.project_switch.return_deadline().is_some()
        {
            state.materials.status = "Wait for the current Eva reply or project change.".into();
            return;
        }
        let wake = state.wake.clone();
        let State {
            materials, client, ..
        } = state;
        materials.begin(client, context, id, revision, selected, wake);
    });
    open_work_card(window, WorkCardEntry::Ask);
}

pub(crate) fn can_review_failed_command(pane: &gtk::Widget) -> bool {
    pane.is_mapped()
        && native_pane_id(pane).is_some()
        && shell_window(pane)
            .and_then(|window| registered_state(&window))
            .is_some_and(|state| {
                state.try_borrow().is_ok_and(|state| {
                    state.client.gate.admits_work_card() && state.active_turn.is_none()
                })
            })
}

pub(crate) fn review_failed_command(pane: &gtk::Widget, source: uuid::Uuid, text: String) {
    let pane = pane.downgrade();
    // The finished block's popover releases its focus grab before the card opens.
    gtk::glib::idle_add_local_once(move || {
        let Some(pane) = pane.upgrade().filter(can_review_failed_command) else {
            return;
        };
        let (Some(window), Some(pane_id)) = (shell_window(&pane), native_pane_id(&pane)) else {
            return;
        };
        let Some(state) = registered_state(&window) else {
            return;
        };
        let (menu, dock, grid) = {
            let mut state = state.borrow_mut();
            state.request_selection_review(
                &window,
                pane_id,
                text,
                source.to_string(),
                host::work_card::FAILED_COMMAND_QUESTION,
            );
            (
                state.card_menu.upgrade(),
                state.card_dock.upgrade(),
                state.terminal_grid.clone(),
            )
        };
        if let (Some(menu), Some(dock)) = (menu, dock) {
            menu.set_active(true);
            dock.refresh(grid.as_ref());
        }
    });
}

/// Report what the task UI did with an Eva handoff.
pub(crate) fn report_handoff(window: &gtk::Window, operation_id: &str, report: HandoffReport) {
    with_state(window, |s| match report {
        HandoffReport::Opened => s.client.handoff_opened(operation_id),
        HandoffReport::Closed => s.client.handoff_closed(operation_id),
        HandoffReport::Unavailable(reason) => s.client.handoff_unavailable(operation_id, reason),
        HandoffReport::Created(task_id) => s.client.handoff_created(operation_id, &task_id),
    });
}

#[cfg(feature = "eva-handoff-recovery")]
pub(crate) fn handoff_binding(
    window: &gtk::Window,
    operation_id: &str,
) -> Option<jterm_core::agent_task::EvaTaskBinding> {
    let mut binding = None;
    with_state(window, |state| {
        binding = state.client.handoffs.origin(operation_id).map(|context| {
            jterm_core::agent_task::EvaTaskBinding {
                operation_id: operation_id.into(),
                origin_host_id: context.host_id.clone(),
                project_id: context.project_id.clone(),
                origin_revision: context.revision,
            }
        });
    });
    binding
}
fn agent_state(status: jterm_core::agent_task::TaskStatus) -> host::AgentTaskState {
    use jterm_core::agent_task::TaskStatus as T;
    match status {
        T::Created => host::AgentTaskState::Created,
        T::Starting => host::AgentTaskState::Starting,
        T::Working => host::AgentTaskState::Working,
        T::WaitingForApproval => host::AgentTaskState::WaitingForApproval,
        T::WaitingForHuman => host::AgentTaskState::WaitingForHuman,
        T::ReadyForReview => host::AgentTaskState::ReadyForReview,
        T::Completed => host::AgentTaskState::Completed,
        T::Failed => host::AgentTaskState::Failed,
        T::Cancelled => host::AgentTaskState::Cancelled,
        T::Archived => host::AgentTaskState::Archived,
    }
}
fn agent_report_state(
    status: jterm_core::agent_task::TaskStatus,
    interrupted: bool,
) -> Option<host::AgentTaskState> {
    (!interrupted).then(|| agent_state(status))
}

fn observed_task_status(
    status: jterm_core::agent_task::TaskStatus,
    interrupted: bool,
) -> host::TaskStatus {
    if interrupted {
        host::TaskStatus::Unknown
    } else {
        task_status(status)
    }
}

fn agent_validation(status: jterm_core::agent_task::TaskValidationStatus) -> host::AgentValidation {
    use jterm_core::agent_task::TaskValidationStatus as V;
    match status {
        V::NotRun => host::AgentValidation::NotRun,
        V::Running => host::AgentValidation::Running,
        V::Passed => host::AgentValidation::Passed,
        V::Failed => host::AgentValidation::Failed,
        V::Inconclusive => host::AgentValidation::Inconclusive,
        V::Cancelled => host::AgentValidation::Cancelled,
    }
}
/// Report the lifecycle of tasks created from Eva handoffs, as the task
/// runtime has them. Only linked tasks are sent, and only when they change.
pub(crate) fn report_agent_tasks(
    window: &gtk::Window,
    tasks: &jterm_core::agent_task::TaskManager,
    runtime: &jterm_core::agent_task::AgentRuntimeManager,
    interrupted: impl Fn(jterm_core::agent_task::TaskId) -> bool,
) {
    with_state(window, |s| {
        let linked: Vec<String> = s
            .client
            .handoffs
            .linked_tasks()
            .map(str::to_owned)
            .collect();
        for id in linked {
            if let Some(task) = tasks.tasks().iter().find(|t| t.id.to_string() == id) {
                let interrupted = interrupted(task.id);
                if let Some(state) = agent_report_state(task.status, interrupted) {
                    s.client.agent_task_status(
                        &id,
                        state,
                        agent_validation(task.validation.status),
                    );
                    if !interrupted {
                        if let Some(progress) = runtime.hosted_native_task_progress(task.id) {
                            s.client.agent_task_progress(
                                &id,
                                &progress.runtime_epoch.to_string(),
                                progress.cursor.epoch.get(),
                                progress.cursor.sequence,
                            );
                        }
                    }
                }
            }
        }
    });
}
/// Only identifiers, revision and actual task receipt state cross IPC.
pub(crate) fn observe_task(
    window: &gtk::Window,
    task: Option<&jterm_core::agent_task::AgentTask>,
    interrupted: bool,
) {
    let Some(task) = task else {
        HOSTS.with(|hosts| {
            for (w, s) in hosts.borrow().iter() {
                if w.upgrade().as_ref() == Some(window) {
                    if let Some(s) = s.upgrade() {
                        let mut s = s.borrow_mut();
                        if s.last_task.take().is_some() {
                            let context = host::ContextRef {
                                host_id: s.client.gate.host_id().into(),
                                pane_id: "companion-card".into(),
                                task_id: None,
                                project_id: None,
                                revision: 0,
                            };
                            s.register_context(context);
                        }
                    }
                }
            }
        });
        return;
    };
    let status = observed_task_status(task.status, interrupted);
    HOSTS.with(|hosts| {
        for (w, s) in hosts.borrow().iter() {
            if w.upgrade().as_ref() == Some(window) {
                if let Some(s) = s.upgrade() {
                    let mut s = s.borrow_mut();
                    let key = (task.id.to_string(), task.updated_at_ms, status);
                    if s.last_task.as_ref() != Some(&key) {
                        let task_changed = s.last_task.as_ref().is_none_or(|old| old.0 != key.0);
                        s.last_task = Some(key.clone());
                        if task_changed {
                            let context = host::ContextRef {
                                host_id: s.client.gate.host_id().into(),
                                pane_id: "task-card".into(),
                                task_id: Some(key.0.clone()),
                                project_id: None,
                                revision: 0,
                            };
                            s.register_context(context);
                            s.memory_review = None;
                            s.memory_typed_request = None;
                            s.memory_context = None;
                        }
                        s.client.send(Request::TaskObservation {
                            task_id: key.0,
                            context_revision: key.1,
                            status,
                        });
                    }
                }
            }
        }
    });
}

fn clip_intersection(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    let width = right - left;
    let height = bottom - top;
    (width > 0. && height > 0.).then_some(Rect {
        x: left,
        y: top,
        width,
        height,
    })
}

fn widget_bounds(widget: &gtk::Widget, overlay: &gtk::Overlay, clip: Option<Rect>) -> Option<Rect> {
    let bounds = widget.compute_bounds(overlay)?;
    let rect = Rect {
        x: bounds.x() as f64,
        y: bounds.y() as f64,
        width: bounds.width() as f64,
        height: bounds.height() as f64,
    };
    if !rect.valid() {
        return None;
    }
    match clip {
        Some(c) => clip_intersection(rect, c),
        None => Some(rect),
    }
}

/// Conservative metadata-only native exclusion scan. Never reads label/text contents.
fn protections(root: &gtk::Widget, overlay: &gtk::Overlay) -> (bool, Vec<Rect>) {
    #[cfg(anvil_legacy_renderer)]
    use vte4::prelude::TerminalExt;
    let root_clip = (overlay.width() > 0 && overlay.height() > 0).then_some(Rect {
        x: 0.,
        y: 0.,
        width: overlay.width() as f64,
        height: overlay.height() as f64,
    });
    let mut pending = vec![(root.clone(), root_clip, false)];
    let mut exclusions = Vec::new();
    let mut blocked = false;
    let mut visited = 0;
    while let Some((w, clip, excluded)) = pending.pop() {
        visited += 1;
        if visited > 2048 {
            log::debug!(target: "eva_native_geometry", "native exclusion traversal bound reached: {visited}");
            return (true, Vec::new());
        }
        if !w.is_mapped() {
            continue;
        }
        // The known work surface is checked by WorkDock and contributes one
        // exact panel exclusion, including its controls and empty background.
        if w.has_css_class("eva-companion-body") || w.has_css_class("eva-work-surface") {
            continue;
        }
        blocked |= w.has_css_class("eva-remote-surface")
            || w.has_css_class("block-selection-active")
            || w.has_css_class("block-alt-screen")
            || w.has_css_class("command-review-standalone")
            || w.has_css_class("command-review-body");
        #[cfg(anvil_shared_terminal)]
        let shared_terminal = jterm_gtk_view::is_terminal_text_view(&w);
        #[cfg(not(anvil_shared_terminal))]
        let shared_terminal = false;
        if shared_terminal {
            blocked |= w
                .downcast_ref::<gtk::TextView>()
                .is_some_and(|view| view.buffer().has_selection());
        }
        #[cfg(anvil_legacy_renderer)]
        let legacy_terminal = if let Some(vte) = w.downcast_ref::<vte4::Terminal>() {
            blocked |= vte.has_selection();
            true
        } else {
            false
        };
        #[cfg(not(anvil_legacy_renderer))]
        let legacy_terminal = false;
        let terminal_surface = shared_terminal || legacy_terminal;
        let clips = w.overflow() == gtk::Overflow::Hidden
            || w.is::<gtk::ScrolledWindow>()
            || w.is::<gtk::Viewport>();
        let next_clip = if clips {
            match widget_bounds(&w, overlay, clip) {
                Some(clipped) => Some(clipped),
                None => continue,
            }
        } else {
            clip
        };
        if w.has_css_class("workspace-navigation") || w.has_css_class("reference-navigation") {
            if let Some(bounds) = widget_bounds(&w, overlay, next_clip) {
                exclusions.push(Rect {
                    x: bounds.x + (bounds.width - 6.).max(0.),
                    y: bounds.y,
                    width: bounds.width.min(6.),
                    height: bounds.height,
                });
                if exclusions.len() > host::MAX_REGIONS {
                    log::debug!(target: "eva_native_geometry", "native exclusion region bound reached: {}", exclusions.len());
                    return (true, Vec::new());
                }
            }
        }
        // Navigation owns a large empty background. Protect its actual controls
        // and content below, so that background can host the one shared body.
        let chrome = [
            "reference-inspector",
            "workspace-inspector",
            "reference-rail",
            "workspace-rail",
            "reference-toolbar",
            "workspace-titlebar",
            "workspace-navigation-footer",
            "reference-navigation-status",
        ]
        .iter()
        .any(|class| w.has_css_class(class));
        let card = w.has_css_class("block-finished") || w.has_css_class("developer-command-card");
        if !excluded
            && (chrome
                || card
                || terminal_surface
                || w.is::<gtk::Label>()
                || w.is::<gtk::Entry>()
                || w.is::<gtk::TextView>()
                || w.is::<gtk::Button>()
                || w.is::<gtk::Scrollbar>()
                || w.is::<gtk::Separator>()
                || w.has_css_class("file-tree")
                || w.is::<gtk::ListView>()
                || w.is::<gtk::ColumnView>())
        {
            if let Some(r) = widget_bounds(&w, overlay, next_clip) {
                exclusions.push(Rect {
                    x: r.x - 8.,
                    y: r.y - 8.,
                    width: r.width + 16.,
                    height: r.height + 16.,
                });
                if exclusions.len() > host::MAX_REGIONS {
                    log::debug!(target: "eva_native_geometry", "native exclusion region bound reached: {}", exclusions.len());
                    return (true, Vec::new());
                }
            }
        }
        if chrome || terminal_surface || w.is::<gtk::Button>() {
            continue;
        }
        let child_excluded = excluded || card;
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            pending.push((c, next_clip, child_excluded));
        }
    }
    (blocked, exclusions)
}

fn companion_toolbar(root: &gtk::Widget) -> Option<gtk::Box> {
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        if widget.has_css_class("reference-toolbar") || widget.has_css_class("workspace-titlebar") {
            if let Ok(toolbar) = widget.clone().downcast::<gtk::Box>() {
                return Some(toolbar);
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
    }
    None
}

fn light_surface(root: &gtk::Widget, overlay: &gtk::Overlay, body: Rect) -> bool {
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        if !widget.is_mapped() {
            continue;
        }
        if widget.has_css_class("chat-mode") || widget.has_css_class("term-chat-root") {
            if let Some(r) = widget.compute_bounds(overlay) {
                if (Rect {
                    x: r.x() as f64,
                    y: r.y() as f64,
                    width: r.width() as f64,
                    height: r.height() as f64,
                })
                .contains(body)
                {
                    return true;
                }
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
    }
    false
}

fn task_status(value: jterm_core::agent_task::TaskStatus) -> host::TaskStatus {
    use jterm_core::agent_task::TaskStatus as T;
    match value {
        T::Starting | T::Working => host::TaskStatus::Running,
        T::WaitingForApproval | T::WaitingForHuman | T::ReadyForReview => {
            host::TaskStatus::NeedsReview
        }
        T::Completed => host::TaskStatus::Succeeded,
        T::Failed => host::TaskStatus::Failed,
        _ => host::TaskStatus::Unknown,
    }
}
fn presentation_evidence(complete: bool, presentation_time: i64) -> bool {
    complete && presentation_time > 0
}

static SHARED_MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
pub(crate) fn configure(enabled: bool) {
    let _ = SHARED_MODE.set(enabled || host::shared_mode_requested());
}
pub(crate) fn shared_mode_requested() -> bool {
    *SHARED_MODE.get_or_init(host::shared_mode_requested)
}

fn safe_edge(
    size: (i32, i32),
    exclusions: &[Rect],
    full: (i32, i32),
    compact: (i32, i32),
) -> Option<(Rect, bool)> {
    safe_size(size, exclusions, full)
        .map(|bounds| (bounds, false))
        .or_else(|| {
            (full != compact)
                .then(|| safe_size(size, exclusions, compact))
                .flatten()
                .map(|bounds| (bounds, true))
        })
}

fn safe_size(size: (i32, i32), exclusions: &[Rect], dimensions: (i32, i32)) -> Option<Rect> {
    let viewport = Rect {
        x: 0.,
        y: 0.,
        width: size.0 as f64,
        height: size.1 as f64,
    };
    let (width, height) = (dimensions.0 as f64, dimensions.1 as f64);
    if !viewport.valid()
        || width <= 0.
        || height <= 0.
        || width > viewport.width
        || height > viewport.height
        || exclusions.len() > host::MAX_REGIONS
        || exclusions.iter().any(|region| !region.valid())
    {
        return None;
    }
    // Retain the roomy preferred positions. If they fail, try exact integer
    // boundaries of the already-inflated exclusions, without reducing them.
    for padded in [true, false] {
        let mut xs = Vec::with_capacity(exclusions.len() * 2 + 2);
        let mut ys = Vec::with_capacity(exclusions.len() * 2 + 2);
        if padded {
            xs.extend([24., (viewport.width - width - 24.).floor()]);
            ys.extend([80., (viewport.height - height - 86.).floor()]);
        } else {
            xs.extend([0., (viewport.width - width).floor()]);
            ys.extend([0., (viewport.height - height).floor()]);
        }
        let gap = if padded { 12. } else { 0. };
        for exclusion in exclusions {
            xs.extend([
                (exclusion.x - width - gap).floor(),
                (exclusion.x + exclusion.width + gap).ceil(),
            ]);
            ys.extend([
                (exclusion.y - height - gap).floor(),
                (exclusion.y + exclusion.height + gap).ceil(),
            ]);
        }
        xs.retain(|x| *x >= 0. && *x + width <= viewport.width);
        ys.retain(|y| *y >= 0. && *y + height <= viewport.height);
        xs.sort_by(|a, b| b.total_cmp(a));
        ys.sort_by(|a, b| b.total_cmp(a));
        xs.dedup();
        ys.dedup();
        for y in &ys {
            for x in &xs {
                let bounds = Rect {
                    x: *x,
                    y: *y,
                    width,
                    height,
                };
                if viewport.contains(bounds)
                    && !exclusions.iter().any(|region| region.overlaps(bounds))
                {
                    return Some(bounds);
                }
            }
        }
    }
    None
}

const MEMORY_KINDS: [host::MemoryManagementKind; 5] = [
    host::MemoryManagementKind::Note,
    host::MemoryManagementKind::Preference,
    host::MemoryManagementKind::ProjectKnowledge,
    host::MemoryManagementKind::Experience,
    host::MemoryManagementKind::Procedure,
];

struct MemoryUi {
    status: gtk::Label,
    details: gtk::Label,
    key: gtk::Entry,
    value: gtk::Entry,
    kind: gtk::DropDown,
    approve: gtk::Button,
    discovered: gtk::DropDown,
    persisted: gtk::DropDown,
    scope_status: gtk::Label,
    scope_approve: gtk::Button,
    voice_status: gtk::Label,
}
fn memory_controls(controls: &gtk::Box, state: &Rc<RefCell<State>>) -> MemoryUi {
    let group = gtk::Expander::new(Some("Memory · inspect / propose / review"));
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 5);
    group.set_child(Some(&panel));
    controls.append(&group);
    let status = gtk::Label::new(Some(
        "Nothing is saved until you review and approve the exact change.",
    ));
    status.set_wrap(true);
    status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status.set_halign(gtk::Align::Start);
    status.set_max_width_chars(42);
    status.set_selectable(true);
    panel.append(&status);
    let details = gtk::Label::new(None);
    details.set_xalign(0.0);
    details.set_wrap(true);
    details.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    details.set_max_width_chars(42);
    details.set_selectable(true);
    details.set_visible(false);
    panel.append(&details);
    state.borrow().memory_details.set(Some(&details));
    let source_button = gtk::Button::with_label("Open accessible report source");
    source_button.set_visible(false);
    source_button.set_tooltip_text(Some("Reads only a report already retained for this pane. Memory provenance grants no report access."));
    let source_status = gtk::Label::new(None);
    source_status.set_wrap(true);
    source_status.set_xalign(0.0);
    source_status.set_selectable(true);
    let source_text = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .build();
    source_text.update_property(&[gtk::accessible::Property::Label(
        "Memory report source contents",
    )]);
    let source_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(160)
        .max_content_height(320)
        .propagate_natural_height(true)
        .child(&source_text)
        .visible(false)
        .build();
    panel.append(&source_button);
    panel.append(&source_status);
    panel.append(&source_scroll);
    {
        let s = state.borrow();
        s.memory_source_button.set(Some(&source_button));
        s.memory_source_status.set(Some(&source_status));
        s.memory_source_text.set(Some(&source_text));
        s.memory_source_scroll.set(Some(&source_scroll));
    }
    {
        let state = state.clone();
        source_button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(row) = s.selected_memory_report_row() else {
                return;
            };
            let Some(context) = s.current_context.clone() else {
                return;
            };
            let State { plans, client, .. } = &mut *s;
            let result = plans.open_memory_report_source(client, &context, &row, Instant::now());
            s.render_memory_report_source();
            if let Err(message) = result {
                if let Some(status) = s.memory_source_status.upgrade() {
                    status.set_text(&message);
                }
            }
        });
    }

    let scope = gtk::DropDown::from_strings(&[
        "Current selected task",
        "Current pane project (explicit assignment)",
        "Global scope (explicit)",
    ]);
    panel.append(&scope);
    let project = gtk::Entry::builder()
        .placeholder_text("Named project scope ID (no directory access)")
        .max_length(128)
        .build();
    project.update_property(&[gtk::accessible::Property::Label("Eva project scope ID")]);
    panel.append(&project);
    let assign = gtk::Button::with_label("Assign named project to current pane context");
    panel.append(&assign);
    let project_note = gtk::Label::new(Some("No automatic directory access. Assignment is local to this pane context; no automatic model memory retrieval."));
    project_note.set_wrap(true);
    panel.append(&project_note);
    {
        let state = state.clone();
        let project = project.clone();
        let note = project_note.clone();
        assign.connect_clicked(move |_| {
            let id=project.text().trim().to_owned();
            if !host::valid_scope(&host::MemoryScope::Project(id.clone())) { note.set_text("Enter a valid nonempty project identifier (maximum 128 bytes)."); return; }
            let mut s=state.borrow_mut();
            let Some(mut context)=s.current_context.clone().filter(|c|uuid::Uuid::parse_str(&c.pane_id).is_ok() || (c.pane_id=="task-card" && c.task_id.as_ref().is_some_and(|id|uuid::Uuid::parse_str(id).is_ok())))else{note.set_text("Select the intended task or focus its local terminal pane, then assign its named project here.");return;};
            if context.task_id.is_some() && context.project_id.as_ref().is_some_and(|old|old!=&id){note.set_text("This context already has a different project. Switch context or use archived management instead of silent reassignment.");return;}
            s.assign_project(&context, id.clone());
            context.project_id=Some(id.clone());
            let context=s.register_context(context);
            note.set_text(&format!("Assigned project {} to pane {} · task {:?}. No directory access; no automatic model retrieval.",id,context.pane_id,context.task_id));
        });
    }
    let registered = gtk::Button::with_label("Use discovered registered project for current task");
    panel.append(&registered);
    {
        let state = state.clone();
        let note = project_note.clone();
        registered.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let mut context = active_memory_context(&mut s);
            let Some(project) = s
                .task_scopes
                .iter()
                .find(|item| Some(&item.task_id) == context.task_id.as_ref())
                .and_then(|item| item.project_id.clone())
            else {
                note.set_text("Discover scopes first. Current context has no registered project.");
                return;
            };
            s.assign_project(&context, project.clone());
            context.project_id = Some(project.clone());
            s.register_context(context);
            note.set_text(&format!(
                "Using registered project {}. No directory access or automatic model retrieval.",
                project
            ));
        });
    }
    let archive = gtk::Expander::new(Some("Manage archived task / project scopes"));
    let archive_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
    archive.set_child(Some(&archive_panel));
    panel.append(&archive);
    let scope_status = gtk::Label::new(Some(
        "Management only: never takes over a task or adds model context.",
    ));
    scope_status.set_wrap(true);
    scope_status.set_selectable(true);
    archive_panel.append(&scope_status);
    for (label, more) in [
        ("Discover registered task/project scopes", false),
        ("Next scopes", true),
    ] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let after = if more {
                s.next_task_scope.clone()
            } else {
                None
            };
            if more && after.is_none() {
                return;
            }
            s.client.send(Request::TaskScopes { after });
        });
        archive_panel.append(&button);
    }
    for (label, more) in [
        ("Discover persisted memory scopes", false),
        ("Next persisted scopes", true),
    ] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let after = if more {
                s.next_memory_scope.clone()
            } else {
                None
            };
            if more && after.is_none() {
                return;
            }
            s.client.send(Request::MemoryScopes { after });
        });
        archive_panel.append(&button);
    }
    let persisted = gtk::DropDown::from_strings(&[]);
    archive_panel.append(&persisted);
    let review_persisted = gtk::Button::with_label("Review selected persisted scope access");
    archive_panel.append(&review_persisted);
    {
        let state = state.clone();
        let persisted = persisted.clone();
        let status = scope_status.clone();
        review_persisted.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(scope) = s.memory_scopes.get(persisted.selected() as usize).cloned() else {
                return;
            };
            let context = active_memory_context(&mut s);
            s.scope_review = None;
            s.scope_request = Some((context.clone(), scope.clone()));
            s.client
                .send(Request::MemoryScopeReviewRequested { context, scope });
            status.set_text("Waiting for exact persisted-scope review; no access approved yet.");
        });
    }
    let discovered = gtk::DropDown::from_strings(&[]);
    archive_panel.append(&discovered);
    let archive_id = gtk::Entry::builder()
        .placeholder_text("Exact archived scope ID")
        .max_length(128)
        .build();
    archive_panel.append(&archive_id);
    let archive_project = gtk::CheckButton::with_label("Project scope (otherwise task)");
    archive_panel.append(&archive_project);
    for (label, from_list) in [
        ("Review discovered scope access", true),
        ("Review typed scope access", false),
    ] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        let discovered = discovered.clone();
        let archive_id = archive_id.clone();
        let archive_project = archive_project.clone();
        let status = scope_status.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let project = archive_project.is_active();
            let id = if from_list {
                let Some(item) = s.task_scopes.get(discovered.selected() as usize) else {
                    return;
                };
                if project {
                    let Some(id) = item.project_id.clone() else {
                        status.set_text("This registered task has no project scope.");
                        return;
                    };
                    id
                } else {
                    item.task_id.clone()
                }
            } else {
                archive_id.text().trim().to_owned()
            };
            let scope = if project {
                host::MemoryScope::Project(id)
            } else {
                host::MemoryScope::Task(id)
            };
            if !host::valid_scope(&scope) {
                status.set_text("Invalid scope identifier.");
                return;
            }
            let context = active_memory_context(&mut s);
            s.scope_review = None;
            s.scope_request = Some((context.clone(), scope.clone()));
            s.client
                .send(Request::MemoryScopeReviewRequested { context, scope });
            status.set_text("Waiting for exact scope review; no access approved yet.");
        });
        archive_panel.append(&button);
    }
    let scope_approve = gtk::Button::with_label("Approve exactly this management scope");
    scope_approve.set_sensitive(false);
    archive_panel.append(&scope_approve);
    {
        let state = state.clone();
        let status = scope_status.clone();
        scope_approve.connect_clicked(move |button| {
            let mut s=state.borrow_mut(); let Some((context,scope,review_id,digest))=s.scope_review.take()else{return;};
            button.set_sensitive(false);
            if !scope_rules::accepts_review(s.current_context.as_ref(),s.scope_request.as_ref(),&context,&scope) {status.set_text("Context changed. Review access again.");return;}
            s.client.send(Request::MemoryScopeApprove{context:context.clone(),review_id,digest});
            s.clear_memory_details();
            s.managed_scope=Some(scope.clone()); s.memory_review=None;s.memory_typed_request=None; s.memory_entry=None; s.memory_next=None; s.memory_context=Some(context.clone()); s.listed_scope=Some(scope.clone());
            s.client.send(Request::MemoryList{context,scope:scope.clone(),query:String::new(),before_id:None});
            status.set_text(&format!("Managing {:?} only. View/save/edit/delete/clear below target this scope, never the active task.",scope));
        });
    }
    let return_current = gtk::Button::with_label("Dismiss review / return to current scope");
    archive_panel.append(&return_current);
    {
        let state = state.clone();
        let status = scope_status.clone();
        let approve = scope_approve.clone();
        return_current.connect_clicked(move |_| {
            state.borrow_mut().invalidate_memory_management();
            approve.set_sensitive(false);
            status.set_text("Current scope restored. No archived scope selected.");
        });
    }
    {
        let state = state.clone();
        scope.connect_selected_notify(move |_| {
            state.borrow_mut().invalidate_memory_management();
        });
    }

    let key = gtk::Entry::builder()
        .placeholder_text("Memory key, e.g. prefer_quiet")
        .max_length(128)
        .build();
    key.update_property(&[gtk::accessible::Property::Label("Memory key")]);
    panel.append(&key);
    let value = gtk::Entry::builder()
        .placeholder_text("Memory value / edited value")
        .max_length(8192)
        .build();
    value.update_property(&[gtk::accessible::Property::Label("Memory value")]);
    panel.append(&value);
    let kind = gtk::DropDown::from_strings(&MEMORY_KINDS.map(host::work_card::memory_kind_label));
    kind.update_property(&[gtk::accessible::Property::Label("Memory kind")]);
    panel.append(&kind);
    let selected_scope: Rc<dyn Fn() -> Option<host::MemoryScope>> = {
        let scope = scope.clone();
        let state = state.clone();
        Rc::new(move || {
            if let Some(managed) = state.borrow().managed_scope.clone() {
                return Some(managed);
            }
            match scope.selected() {
                1 => state
                    .borrow()
                    .current_context
                    .as_ref()
                    .and_then(|c| c.project_id.clone())
                    .map(host::MemoryScope::Project),
                2 => Some(host::MemoryScope::Global),
                0 => state
                    .borrow()
                    .last_task
                    .as_ref()
                    .map(|(id, _, _)| host::MemoryScope::Task(id.clone())),
                _ => None,
            }
        })
    };

    let confidence = gtk::Entry::builder()
        .placeholder_text("Confidence 0–1000 (empty clears)")
        .max_length(4)
        .build();
    confidence.update_property(&[gtk::accessible::Property::Label(
        "Memory confidence from 0 to 1000",
    )]);
    panel.append(&confidence);
    let half_life = gtk::Entry::builder()
        .placeholder_text("Confidence half-life in days (optional)")
        .max_length(12)
        .build();
    half_life.update_property(&[gtk::accessible::Property::Label(
        "Confidence half-life in days",
    )]);
    panel.append(&half_life);
    let assess = gtk::Button::with_label("Review confidence of shown entry");
    panel.append(&assess);
    {
        let state = state.clone();
        let get = selected_scope.clone();
        let status = status.clone();
        assess.connect_clicked(move |_| {
            let Some(scope) = get() else {
                status.set_text("Choose the memory scope and view its entry first.");
                return;
            };
            let mut s = state.borrow_mut();
            if !s.client.gate.memory_confidence_supported() {
                status.set_text("This coordinator does not support memory confidence reviews.");
                return;
            }
            let Some(entry) = s.memory_entry.as_ref().filter(|entry| entry.scope == scope) else {
                status.set_text("View the entry in this scope before assessing it.");
                return;
            };
            let change = match host::work_card::memory_confidence_change(
                entry,
                &confidence.text(),
                &half_life.text(),
            ) {
                Ok(change) => change,
                Err(reason) => {
                    status.set_text(reason);
                    return;
                }
            };
            let context = memory_context(&mut s, &scope);
            s.memory_review = None;
            s.memory_typed_request = None;
            s.memory_context = Some(context.clone());
            s.client.send(Request::MemoryPropose { context, change });
        });
    }

    for (label, next) in [("View memory", false), ("Next memory entry", true)] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        let get = selected_scope.clone();
        let status = status.clone();
        button.connect_clicked(move |_|{let Some(scope)=get()else{status.set_text("Select a real task, assign a named project to this pane, or explicitly choose Global.");return;};let mut s=state.borrow_mut();let context=memory_context(&mut s,&scope);s.memory_review=None;s.memory_typed_request=None;s.memory_context=Some(context.clone());s.listed_scope=Some(scope.clone());let before_id=if next{s.memory_next}else{None};s.client.send(Request::MemoryList{context,scope,query:String::new(),before_id});});
        panel.append(&button);
    }
    let propose = gtk::Button::with_label("Review save / edit");
    {
        let state = state.clone();
        let get = selected_scope.clone();
        let key = key.clone();
        let value = value.clone();
        let kind = kind.clone();
        let status = status.clone();
        propose.connect_clicked(move |_| {
            let Some(scope) = get() else {
                status.set_text("Choose an explicit valid scope first.");
                return;
            };
            let key = key.text().to_string();
            let value = value.text().to_string();
            if !host::identifier(&key) || value.is_empty() || value.len() > 8192 {
                status.set_text("A valid key and 1–8192 byte value are required.");
                return;
            }
            let mut s = state.borrow_mut();
            let context = memory_context(&mut s, &scope);
            s.memory_review = None;
            s.memory_typed_request = None;
            s.memory_context = Some(context.clone());
            let existing = s
                .memory_entry
                .as_ref()
                .filter(|entry| entry.key == key && entry.scope == scope);
            let Some(kind) = MEMORY_KINDS.get(kind.selected() as usize).copied() else {
                return;
            };
            let typed = kind != host::MemoryManagementKind::Note
                || (existing.is_some()
                    && s.memory_entry_kind
                        .is_some_and(|kind| kind != host::MemoryManagementKind::Note));
            if typed && !s.client.gate.memory_typed_supported() {
                status.set_text("Update the Eva coordinator to review this memory kind.");
                return;
            }
            let change = host::MemoryChange::Put {
                scope,
                key,
                value,
                source_event_id: uuid::Uuid::new_v4().to_string(),
                expected_revision: existing.map(|entry| entry.revision),
                expires_at: existing.and_then(|entry| entry.expires_at),
            };
            if typed {
                s.memory_typed_request = Some((context.clone(), change.clone(), kind));
                s.client.send(Request::MemoryProposeTyped {
                    context,
                    change,
                    kind,
                });
            } else {
                s.client.send(Request::MemoryPropose { context, change });
            }
        });
    }
    panel.append(&propose);
    let save_exchange = gtk::Button::with_label("Review saving this exchange");
    {
        let state = state.clone();
        let get = selected_scope.clone();
        let status = status.clone();
        save_exchange.connect_clicked(move |_| {
            let Some(scope) = get() else {
                status.set_text("Choose the current task/project or explicitly choose Global.");
                return;
            };
            let mut s = state.borrow_mut();
            let Some(context) = s.current_context.clone() else {
                return;
            };
            let Some(turn) = s.dialogue_save.turn_id().map(str::to_owned) else {
                status.set_text("Wait for a complete reply before saving this exchange.");
                return;
            };
            match s.dialogue_save.proposal(&turn, &context, scope) {
                Ok(change) => {
                    s.memory_review = None;
                    s.memory_typed_request = None;
                    s.memory_context = Some(context.clone());
                    s.client.send(Request::MemoryPropose { context, change });
                    status.set_text(
                        "Review the full exchange and scope below. Nothing has been saved yet.",
                    );
                }
                Err(reason) => status.set_text(reason),
            }
        });
    }
    panel.append(&save_exchange);
    // Eva's spoken replies stay only briefly in Eva's memory. The coordinator
    // verifies the text against the recorded reply; the normal review below
    // still decides whether anything is saved.
    let voice_status = gtk::Label::new(Some(
        "Eva keeps recent spoken replies only briefly in memory. Nothing is saved unless you review it here.",
    ));
    voice_status.set_wrap(true);
    voice_status.set_max_width_chars(42);
    voice_status.set_xalign(0.0);
    let save_voice = gtk::Button::with_label("Review saving Eva's last spoken reply");
    {
        let state = state.clone();
        let get = selected_scope.clone();
        let voice_status = voice_status.clone();
        save_voice.connect_clicked(move |_| {
            let Some(scope) = get() else {
                voice_status
                    .set_text("Choose the current task/project or explicitly choose Global.");
                return;
            };
            let mut s = state.borrow_mut();
            let Some(context) = s.current_context.clone() else {
                voice_status.set_text("Focus a terminal pane first.");
                return;
            };
            s.memory_review = None;
            s.memory_typed_request = None;
            s.memory_context = Some(context.clone());
            if let Err(reason) = s.client.request_voice_text_review(&context, scope) {
                voice_status.set_text(reason);
            }
        });
    }
    let forget_voice = gtk::Button::with_label("Forget Eva's retained spoken text");
    {
        let state = state.clone();
        let voice_status = voice_status.clone();
        forget_voice.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let Some(context) = s.current_context.clone() else {
                voice_status.set_text("Focus a terminal pane first.");
                return;
            };
            if let Err(reason) = s.client.forget_voice_text(&context) {
                voice_status.set_text(reason);
            }
        });
    }
    panel.append(&save_voice);
    panel.append(&forget_voice);
    panel.append(&voice_status);
    for (label, clear) in [
        ("Review delete shown entry", false),
        ("Review clear this scope", true),
    ] {
        let button = gtk::Button::with_label(label);
        let state = state.clone();
        let get = selected_scope.clone();
        let status = status.clone();
        button.connect_clicked(move |_| {
            let Some(scope) = get() else {
                return;
            };
            let mut s = state.borrow_mut();
            let context = memory_context(&mut s, &scope);
            let change = if clear {
                host::MemoryChange::Clear { scope }
            } else {
                let Some(e) = s.memory_entry.as_ref().filter(|e| e.scope == scope) else {
                    status.set_text("View the entry in this scope before deleting.");
                    return;
                };
                host::MemoryChange::Delete {
                    id: e.id,
                    expected_revision: e.revision,
                }
            };
            s.memory_review = None;
            s.memory_typed_request = None;
            s.memory_context = Some(context.clone());
            s.client.send(Request::MemoryPropose { context, change });
        });
        panel.append(&button);
    }
    let approve = gtk::Button::with_label("Approve exactly the displayed change");
    approve.set_sensitive(false);
    {
        let state = state.clone();
        approve.connect_clicked(move |button| {
            let mut s = state.borrow_mut();
            if let Some((context, review)) = s.memory_review.clone() {
                if s.current_context.as_ref() != Some(&context) {
                    s.memory_review = None;
                    s.memory_typed_request = None;
                    button.set_sensitive(false);
                    return;
                }
                s.client.send(Request::MemoryApprove {
                    context,
                    review_id: review.id,
                    digest: review.digest,
                });
                button.set_sensitive(false);
            }
        });
    }
    panel.append(&approve);
    let cancel = gtk::Button::with_label("Cancel memory change");
    {
        let state = state.clone();
        let approve = approve.clone();
        cancel.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            s.memory_typed_request = None;
            if let Some((_, review)) = s.memory_review.take() {
                s.client.send(Request::MemoryCancel {
                    review_id: review.id,
                });
            }
            approve.set_sensitive(false);
        });
    }
    panel.append(&cancel);
    let pause = gtk::CheckButton::with_label("Pause memory writes");
    {
        let state = state.clone();
        pause.connect_toggled(move |p| {
            state.borrow_mut().client.send(Request::MemoryPause {
                paused: p.is_active(),
            })
        });
    }
    panel.append(&pause);
    MemoryUi {
        status,
        details,
        key,
        value,
        kind,
        approve,
        discovered,
        persisted,
        scope_status,
        scope_approve,
        voice_status,
    }
}
struct HistoryUi {
    status: gtk::Label,
    content: gtk::Label,
    area: gtk::ScrolledWindow,
    older: gtk::Button,
}
impl HistoryUi {
    fn render(&self, view: &host::history::HistoryView, viewer: Option<&host::ContextRef>) {
        if !view.status().is_empty() {
            self.status.set_text(view.status());
        }
        self.content.set_text(&view.text(viewer));
        self.area.set_visible(!view.entries().is_empty());
        self.older.set_sensitive(view.can_load_older());
    }
}
/// Static, read-only history. Loading never moves focus or adds an avatar.
fn history_controls(controls: &gtk::Box, state: &Rc<RefCell<State>>) -> HistoryUi {
    let group = gtk::Expander::new(Some("Conversation history · read-only"));
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let scope = gtk::DropDown::from_strings(&host::history::SCOPES.map(host::history::scope_label));
    scope.set_tooltip_text(Some(
        "Eva dialogue only. Terminal output and voice transcripts are never included.",
    ));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let load = gtk::Button::with_label("Load history");
    let older = gtk::Button::with_label("Older");
    older.set_sensitive(false);
    let status = gtk::Label::new(Some("Nothing is loaded until you choose Load history."));
    status.set_wrap(true);
    status.set_max_width_chars(42);
    status.set_xalign(0.0);
    let content = gtk::Label::new(None);
    content.set_wrap(true);
    content.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    content.set_selectable(true);
    content.set_max_width_chars(42);
    content.set_xalign(0.0);
    // A fixed, readable area: wrapped labels under nested scrolling do not
    // reliably report their natural height.
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(220)
        .max_content_height(320)
        .child(&content)
        .visible(false)
        .build();
    {
        let state = state.clone();
        scope.connect_selected_notify(move |scope| {
            if let Some(scope) = host::history::SCOPES.get(scope.selected() as usize) {
                state.borrow_mut().client.history.set_scope(*scope);
            }
        });
    }
    for (button, older_page) in [(&load, false), (&older, true)] {
        let state = state.clone();
        let status = status.clone();
        button.connect_clicked(move |_| {
            let mut s = state.borrow_mut();
            let context = s
                .current_context
                .clone()
                .unwrap_or_else(|| host::ContextRef {
                    host_id: s.client.gate.host_id().into(),
                    pane_id: "companion-card".into(),
                    task_id: None,
                    project_id: None,
                    revision: s.revision,
                });
            let context = s.register_context(context);
            if let Err(message) = s.client.request_history(&context, older_page) {
                status.set_text(message);
            }
        });
        buttons.append(button);
    }
    panel.append(&scope);
    panel.append(&buttons);
    panel.append(&status);
    panel.append(&scroll);
    group.set_child(Some(&panel));
    controls.append(&group);
    HistoryUi {
        status,
        content,
        area: scroll,
        older,
    }
}
fn active_memory_context(s: &mut State) -> host::ContextRef {
    let context = s
        .current_context
        .clone()
        .unwrap_or_else(|| host::ContextRef {
            host_id: s.client.gate.host_id().to_owned(),
            pane_id: "companion-card".into(),
            task_id: s.last_task.as_ref().map(|t| t.0.clone()),
            project_id: None,
            revision: 0,
        });
    s.register_context(context)
}
fn memory_context(s: &mut State, scope: &host::MemoryScope) -> host::ContextRef {
    // Archived management NEVER adopts its target as active task/project.
    if s.managed_scope.is_none() {
        if let host::MemoryScope::Task(id) = scope {
            if s.last_task.as_ref().is_some_and(|t| &t.0 == id)
                && s.current_context
                    .as_ref()
                    .is_none_or(|c| c.task_id.as_ref() != Some(id))
            {
                let context = host::ContextRef {
                    host_id: s.client.gate.host_id().into(),
                    pane_id: "task-card".into(),
                    task_id: Some(id.clone()),
                    project_id: None,
                    revision: 0,
                };
                return s.register_context(context);
            }
        }
    }
    active_memory_context(s)
}

/// Stable per-widget UUID, not paths or terminal contents. Recreated panes never reuse authority.
pub(crate) fn tag_pane(widget: &impl IsA<gtk::Widget>) {
    if !widget
        .css_classes()
        .iter()
        .any(|c| c.starts_with("eva-pane-id-"))
    {
        widget.add_css_class(&format!("eva-pane-id-{}", uuid::Uuid::new_v4()));
    }
}
/// Observe only the existing accepted foreground-shell lifecycle. The payload
/// stays in the GUI: IPC receives opaque pane/sequence IDs and result enums.
pub(crate) fn observe_shell_view(view: &Rc<crate::block_view::TermView>) {
    let widget = view.widget();
    if !shared_mode_requested() || widget.has_css_class("eva-shell-observer") {
        return;
    }
    widget.add_css_class("eva-shell-observer");
    let lifecycle = Rc::new(RefCell::new(ShellLifecycle::default()));
    {
        let lifecycle = lifecycle.clone();
        widget.connect_map(move |widget| publish_shell_view(widget, &lifecycle));
    }
    {
        let weak = widget.downgrade();
        let lifecycle = lifecycle.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(move |_| {
            if let Some(widget) = weak.upgrade() {
                publish_shell_view(&widget, &lifecycle);
            }
        });
        widget.add_controller(focus);
    }
    {
        let weak = widget.downgrade();
        let lifecycle = lifecycle.clone();
        view.connect_command_started(move |_| {
            let Some(widget) = weak.upgrade() else {
                return;
            };
            if has_remote_ancestor(&widget) {
                return;
            }
            let _ = lifecycle.borrow_mut().start();
            publish_shell_view(&widget, &lifecycle);
        });
    }
    {
        let weak = widget.downgrade();
        let lifecycle = lifecycle.clone();
        view.connect_command_finished(move |event| {
            let Some(widget) = weak.upgrade() else {
                return;
            };
            if has_remote_ancestor(&widget) {
                return;
            }
            let _ = lifecycle.borrow_mut().finish(
                event.exit_code,
                event.completion_provenance
                    == crate::block_view::CompletionProvenance::ShellReported,
            );
            publish_shell_view(&widget, &lifecycle);
        });
    }
    publish_shell_view(&widget, &lifecycle);
}

fn shell_window(widget: &gtk::Widget) -> Option<gtk::Window> {
    widget.root()?.downcast::<gtk::Window>().ok()
}

fn publish_shell_view(widget: &gtk::Widget, lifecycle: &Rc<RefCell<ShellLifecycle>>) {
    let (Some(window), Some(pane)) = (shell_window(widget), native_pane_id(widget)) else {
        return;
    };
    let state = HOSTS.with(|hosts| {
        hosts.borrow().iter().find_map(|(host, state)| {
            (host.upgrade().as_ref() == Some(&window))
                .then(|| state.upgrade())
                .flatten()
        })
    });
    let Some(state) = state else {
        return;
    };
    // Map/focus notifications can be synchronous with GTK layout. The local
    // lifecycle remains available for the regular poll if this state is busy.
    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    state.sync_shell_panes(&window);
    if let Some(existing) = state.shell_panes.get(&pane) {
        if existing.widget.upgrade().as_ref() != Some(widget) {
            return;
        }
    } else {
        if state.shell_panes.len() >= MAX_SHELL_PANES {
            return;
        }
        state.shell_panes.insert(
            pane,
            ShellPane {
                widget: widget.downgrade(),
                lifecycle: lifecycle.clone(),
                reported: None,
            },
        );
    }
    state.sync_shell_panes(&window);
}

fn has_remote_ancestor(widget: &gtk::Widget) -> bool {
    let mut next = Some(widget.clone());
    while let Some(w) = next {
        if w.has_css_class("eva-remote-surface") {
            return true;
        }
        next = w.parent();
    }
    false
}
pub(crate) fn native_pane_id(widget: &gtk::Widget) -> Option<String> {
    let mut next = Some(widget.clone());
    let mut result = None;
    while let Some(w) = next {
        if w.has_css_class("eva-remote-surface") || w.has_css_class("eva-companion-card") {
            return None;
        }
        if let Some(id) = w
            .css_classes()
            .iter()
            .find_map(|c| c.strip_prefix("eva-pane-id-").map(str::to_owned))
        {
            result = Some(id);
        }
        next = w.parent();
    }
    result
}

fn focused_context_pane(window: &gtk::Window) -> Option<String> {
    let focus = gtk::prelude::GtkWindowExt::focus(window).filter(|focus| focus.is_mapped())?;
    if has_remote_ancestor(&focus) {
        Some("remote-unavailable".to_owned())
    } else {
        native_pane_id(&focus)
    }
}

/// Explicit button-only selection read. No output fetch occurs in the frame loop.
fn capture_one_selection(root: &gtk::Widget) -> Option<(String, String)> {
    #[cfg(anvil_legacy_renderer)]
    use vte4::prelude::TerminalExt;
    let mut pending = vec![root.clone()];
    let mut found = None;
    let mut visited = 0;
    while let Some(w) = pending.pop() {
        visited += 1;
        if visited > 2048 {
            return None;
        }
        if !w.is_mapped() || w.has_css_class("eva-remote-surface") {
            continue;
        }
        #[cfg(anvil_shared_terminal)]
        let selection = jterm_gtk_view::terminal_view_selection(&w);
        #[cfg(not(anvil_shared_terminal))]
        let selection = None;
        #[cfg(anvil_legacy_renderer)]
        let selection = if let Some(vte) = w.downcast_ref::<vte4::Terminal>() {
            vte.has_selection()
                .then(|| {
                    vte.text_selected(vte4::Format::Text)
                        .map(|text| text.to_string())
                })
                .flatten()
        } else {
            selection
        };
        if let Some(text) = selection {
            if found.is_some() || text.is_empty() || text.len() > 4096 {
                return None;
            }
            found = Some((native_pane_id(&w)?, text));
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            pending.push(c);
        }
    }
    found
}
impl State {
    fn queue_presentation_probe(
        &mut self,
        overlay: &gtk::Overlay,
        body_visible: bool,
        now: Instant,
    ) {
        let gate = &self.client.gate;
        let eligible = self.frame_clock_binding.as_ref().is_some_and(|binding| {
            body_visible
                || gate
                    .pending_retirement_boundary()
                    .is_some_and(|(token, _)| {
                        self.surface_lease.can_clear(token, &binding.domain.surface)
                    })
        });
        if !eligible {
            self.presentation_retry = crate::gtk_presentation::PresentationRetry::default();
        } else if self
            .presentation_retry
            .should_probe(gate, body_visible, now)
        {
            overlay.queue_draw();
        }
    }

    fn prune_shell_panes(&mut self, window: &gtk::Window) -> Vec<String> {
        let mut removed = Vec::new();
        self.shell_panes.retain(|pane, entry| {
            let valid = entry.widget.upgrade().is_some_and(|widget| {
                shell_window(&widget).as_ref() == Some(window)
                    && native_pane_id(&widget).as_ref() == Some(pane)
            });
            if !valid {
                removed.push(pane.clone());
            }
            valid
        });
        removed
    }

    fn shell_task_id(&self, pane: &str, window: &gtk::Window) -> Option<String> {
        if !self.shell_panes.get(pane)?.widget.upgrade()?.is_mapped() {
            return None;
        }
        self.retained_shell_task_id(pane, window)
    }

    fn retained_shell_task_id(&self, pane: &str, window: &gtk::Window) -> Option<String> {
        let entry = self.shell_panes.get(pane)?;
        let widget = entry.widget.upgrade()?;
        if shell_window(&widget).as_ref() != Some(window)
            || native_pane_id(&widget).as_deref() != Some(pane)
        {
            return None;
        }
        entry
            .lifecycle
            .borrow()
            .latest
            .map(|fact| shell_task_id(self.client.gate.host_id(), pane, fact.sequence))
    }

    fn matches_mapped_local_pane(&self, context: &host::ContextRef, window: &gtk::Window) -> bool {
        context.host_id == self.client.gate.host_id()
            && self
                .shell_panes
                .get(&context.pane_id)
                .and_then(|pane| pane.widget.upgrade())
                .is_some_and(|widget| {
                    widget.is_mapped()
                        && shell_window(&widget).as_ref() == Some(window)
                        && native_pane_id(&widget).as_deref() == Some(context.pane_id.as_str())
                })
            && self.shell_task_id(&context.pane_id, window) == context.task_id
    }

    fn defer_context_focus(&self, pane: &str, window: &gtk::Window) -> bool {
        let window_active = window.is_active();
        let reconnecting = !self.client.gate.admits_work_card()
            && self
                .reconnect_card_context
                .as_ref()
                .is_some_and(|remembered| {
                    scope_rules::may_resume_after_reconnect(
                        &remembered.pane_id,
                        Some(pane),
                        window_active,
                    )
                });
        // GTK keeps a focus widget in inactive windows. An old terminal focus
        // must not immediately overwrite a restored, still-owned project scope.
        reconnecting
            || (!window_active
                && self.current_context.as_ref().is_some_and(|context| {
                    context.project_id.is_some()
                        && context.pane_id != pane
                        && self.matches_mapped_local_pane(context, window)
                }))
    }

    fn sync_shell_panes(&mut self, window: &gtk::Window) {
        let removed = self.prune_shell_panes(window);
        for pane in &removed {
            self.assigned_projects.remove(pane);
        }
        let pane =
            focused_context_pane(window).filter(|pane| !self.defer_context_focus(pane, window));
        if let Some(pane) = pane {
            let task_id = self.shell_task_id(&pane, window);
            if !self
                .current_context
                .as_ref()
                .is_some_and(|context| context.pane_id == pane && context.task_id == task_id)
            {
                self.register_context(host::ContextRef {
                    host_id: self.client.gate.host_id().into(),
                    pane_id: pane,
                    task_id,
                    project_id: None,
                    revision: 0,
                });
            }
        } else if self
            .current_context
            .as_ref()
            .is_some_and(|context| removed.contains(&context.pane_id))
        {
            self.register_context(host::ContextRef {
                host_id: self.client.gate.host_id().into(),
                pane_id: "companion-card".into(),
                task_id: None,
                project_id: None,
                revision: 0,
            });
        }
        let current = self
            .current_context
            .as_ref()
            .map(|context| context.pane_id.clone());
        let mut updates = Vec::new();
        for (pane, entry) in &mut self.shell_panes {
            let mapped = entry
                .widget
                .upgrade()
                .is_some_and(|widget| widget.is_mapped());
            let latest = active_shell_fact(
                pane,
                current.as_deref(),
                mapped,
                entry.lifecycle.borrow().latest,
                entry.reported,
            );
            if let Some(fact) = latest.filter(|fact| entry.reported != Some(*fact)) {
                entry.reported = Some(fact);
                updates.push((pane.clone(), fact));
            }
        }
        for (pane, fact) in updates {
            let status = match fact.status {
                ShellStatus::Running => host::TaskStatus::Running,
                ShellStatus::Succeeded => host::TaskStatus::Succeeded,
                ShellStatus::Failed => host::TaskStatus::Failed,
                ShellStatus::Unknown => host::TaskStatus::Unknown,
            };
            self.client.send(Request::TaskObservation {
                task_id: shell_task_id(self.client.gate.host_id(), &pane, fact.sequence),
                context_revision: fact.sequence,
                status,
            });
        }
    }
    fn ready_to_close(&self) -> bool {
        self.client.gate.withdrawal_accepted()
            || (!self.client.gate.has_connection()
                && self.client.gate.possible_body_token().is_none())
    }
    fn commit_close_if_ready(&mut self) -> bool {
        let ready = self.ready_to_close();
        if !self.close.commit(ready) {
            return false;
        }
        self.close_work = None;
        self.on_close_poll = None;
        self.on_close_cancel = None;
        self.on_close_ready = None;
        true
    }
    fn cancel_close(&mut self) {
        if !self.close.cancel() {
            return;
        }
        self.on_close_ready = None;
        self.on_close_poll = None;
        self.close_work = None;
        self.client.cancel_withdrawal();
        log::debug!(target: "eva_native_host", "GTK close cancelled; original retirement continues");
        if let Some(cancel) = self.on_close_cancel.take() {
            cancel();
        }
    }
    fn failed_input_to_edit(&self) -> Option<(&RetryScope, &str)> {
        if !self.client.gate.admits_work_card()
            || self.active_turn.is_some()
            || self.project_switch.return_deadline().is_some()
            || self.project_reset.is_some()
            || self.selection_request.is_some()
            || self.selection_review.is_some()
        {
            return None;
        }
        self.dialogue_retry
            .failed_input(self.current_context.as_ref(), &self.dialogue_save)
    }

    fn assign_project(&mut self, context: &host::ContextRef, project: String) {
        if self.assigned_projects.len() >= 128
            && !self.assigned_projects.contains_key(&context.pane_id)
        {
            self.assigned_projects.pop_first();
        }
        self.assigned_projects
            .insert(context.pane_id.clone(), (context.task_id.clone(), project));
    }

    fn assigned_project(&self, context: &host::ContextRef) -> Option<&str> {
        self.assigned_projects
            .get(&context.pane_id)
            .filter(|(task, _)| task == &context.task_id)
            .map(|(_, project)| project.as_str())
    }

    fn clear_project_conversations(&mut self) {
        self.project_switch.clear();
        self.project_navigation = None;
        self.project_reset = None;
        self.assigned_projects.clear();
    }

    fn project_origin_available(&self, window: &gtk::Window, origin: &host::ContextRef) -> bool {
        origin.host_id == self.client.gate.host_id()
            && uuid::Uuid::parse_str(&origin.pane_id).is_ok()
            && origin.project_id.as_deref().is_some()
            && self.assigned_project(origin) == origin.project_id.as_deref()
            && self.retained_shell_task_id(&origin.pane_id, window) == origin.task_id
    }

    fn begin_project_return(
        &mut self,
        window: &gtk::Window,
    ) -> Option<(ProjectNavigationSink, ProjectNavigation)> {
        if !self.client.gate.admits_work_card() || !self.client.gate.conversation_supported() {
            return None;
        }
        let sink = self.project_navigation_sink.clone()?;
        let current = self.current_context.clone()?;
        let origin = self.project_switch.begin_return(&current)?;
        self.wake.notify();
        if !self.project_origin_available(window, &origin) {
            self.project_switch.unavailable();
            return None;
        }
        let request = ProjectNavigation { current, origin };
        self.project_navigation = Some(request.clone());
        Some((sink, request))
    }

    fn reset_local_conversation(&mut self) -> bool {
        self.plan_draft = None;
        self.materials.clear(&mut self.client);
        self.dialogue_retry.begin_reset();
        self.history_source_turn = None;
        self.dialogue_retry.draft.take().is_some()
    }

    fn send_dialogue(
        &mut self,
        role: host::provider::ModelRole,
        text: &str,
        selection: Option<(host::SelectionEvidence, bool)>,
    ) -> Result<(), &'static str> {
        self.send_dialogue_input(role, text, selection, false)
    }

    fn send_dialogue_input(
        &mut self,
        role: host::provider::ModelRole,
        text: &str,
        selection: Option<(host::SelectionEvidence, bool)>,
        model_draft: bool,
    ) -> Result<(), &'static str> {
        if !self.client.gate.admits_work_card() {
            return Err("Eva is connecting.");
        }
        if self.active_turn.is_some() {
            return Err("Wait for the current reply or stop it first.");
        }
        if self.project_switch.return_deadline().is_some() || self.project_reset.is_some() {
            return Err("Wait for Eva to confirm the project conversation.");
        }
        if text.trim().is_empty() {
            return Err("Enter a message for Eva.");
        }
        if text.len() > 8192 {
            return Err("Shorten the message to 8192 bytes.");
        }
        if let Some(scope) = self.dialogue_retry.draft.as_ref() {
            if self
                .dialogue_retry
                .current_scope(self.current_context.as_ref())
                != Some(scope)
            {
                return Err("This draft belongs to an earlier Eva conversation.");
            }
            if selection.is_some() || self.dialogue_retry.selection_granted {
                return Err("Send the edited message without selected material.");
            }
        }
        if let Some((evidence, reusable)) = selection.as_ref() {
            if self.current_context.as_ref() != Some(&evidence.context) {
                return Err("The pane changed. Review the selection again.");
            }
            if *reusable && !self.client.gate.conversation_supported() {
                return Err("Only one-time access is available.");
            }
        }
        self.plan_draft = None;
        let context = active_memory_context(self);
        let turn_id = uuid::Uuid::new_v4().to_string();
        let approved_selection = selection.as_ref().map(|(evidence, _)| evidence.clone());
        let dialogue = self.client.provider_card.dialogue(
            role,
            turn_id.clone(),
            context.clone(),
            text.to_owned(),
            approved_selection,
        )?;
        if let Some((evidence, reusable)) = selection {
            let context = evidence.context;
            let consent_id = evidence.consent_id;
            let request = if reusable {
                self.dialogue_retry.selection_pending = Some(turn_id.clone());
                Request::ConversationSelectionGrant {
                    context,
                    consent_id,
                }
            } else {
                Request::ContextAccessGranted {
                    context,
                    consent_id,
                }
            };
            self.client.send(request);
        }
        self.materials.clear(&mut self.client);
        self.materials_turn = None;
        self.pending_displayed = None;
        self.history_source_turn = Some((turn_id.clone(), context.clone()));
        self.active_turn = Some((turn_id.clone(), context.clone()));
        if !model_draft {
            self.dialogue_save.begin(&turn_id, &context, text);
        }
        self.dialogue_retry.draft = None;
        if model_draft {
            self.dialogue_retry.clear_turn();
            self.history_source_turn = None;
        } else {
            self.dialogue_retry.submitted(&turn_id);
        }
        self.client.send(dialogue);
        Ok(())
    }

    fn selected_memory_report_row(&self) -> Option<host::MemoryManagementEntry> {
        let context = self.current_context.as_ref()?;
        if self.memory_context.as_ref() != Some(context) || !self.client.gate.admits_work_card() {
            return None;
        }
        let row = self.memory_source_row.borrow().clone()?;
        let entry = self.memory_entry.as_ref()?;
        (entry.id == row.entry.id
            && entry.revision == row.entry.revision
            && self.listed_scope.as_ref() == Some(&row.entry.scope)
            && self
                .memory_details
                .upgrade()
                .is_some_and(|label| label.is_visible()))
        .then_some(row)
    }
    fn render_memory_report_source(&self) {
        let row = self.selected_memory_report_row();
        let context = self.current_context.as_ref();
        let can_open = context.zip(row.as_ref()).is_some_and(|(ctx, row)| {
            self.plans
                .can_open_memory_report_source(&self.client, ctx, row)
        });
        let busy = context
            .and_then(|context| self.plans.view(&self.client, context))
            .is_some_and(|view| view.pending);
        let signature = serde_json::to_string(&(
            context,
            row.as_ref().map(|row| (row.entry.id, row.entry.revision)),
            self.plans.memory_report_source_revision(),
            can_open,
            busy,
        ))
        .expect("memory source render identity");
        if *self.memory_source_signature.borrow() == signature {
            return;
        }
        *self.memory_source_signature.borrow_mut() = signature;
        if let Some(button) = self.memory_source_button.upgrade() {
            button.set_visible(can_open);
            button.set_sensitive(can_open && !busy);
        }
        let view = context
            .zip(row.as_ref())
            .and_then(|(ctx, row)| self.plans.memory_report_source_view(&self.client, ctx, row));
        if let Some(status) = self.memory_source_status.upgrade() {
            status.set_text(view.map_or("", |view| view.status.as_str()));
        }
        if let Some(text) = self.memory_source_text.upgrade() {
            text.buffer()
                .set_text(view.and_then(|view| view.text.as_deref()).unwrap_or(""));
        }
        if let Some(scroll) = self.memory_source_scroll.upgrade() {
            scroll.set_visible(view.is_some_and(|view| view.text.is_some()));
        }
    }
    fn clear_memory_details(&self) {
        self.memory_source_row.borrow_mut().take();
        self.memory_source_signature.borrow_mut().clear();
        if let Some(button) = self.memory_source_button.upgrade() {
            button.set_visible(false);
            button.set_sensitive(false);
        }
        if let Some(status) = self.memory_source_status.upgrade() {
            status.set_text("");
        }
        if let Some(text) = self.memory_source_text.upgrade() {
            text.buffer().set_text("");
        }
        if let Some(scroll) = self.memory_source_scroll.upgrade() {
            scroll.set_visible(false);
        }

        if let Some(details) = self
            .memory_details
            .upgrade()
            .filter(|label| label.is_visible())
        {
            details.set_visible(false);
            details.set_text("");
        }
    }

    fn invalidate_memory_management(&mut self) {
        self.clear_memory_details();
        self.managed_scope = None;
        self.scope_request = None;
        self.scope_review = None;
        self.memory_review = None;
        self.memory_typed_request = None;
        self.memory_context = None;
        self.memory_entry = None;
        self.memory_next = None;
        self.listed_scope = None;
    }

    fn request_selection_review(
        &mut self,
        window: &gtk::Window,
        pane_id: String,
        text: String,
        source_event_id: String,
        question: &'static str,
    ) {
        let context = self
            .current_context
            .as_ref()
            .filter(|context| context.pane_id == pane_id)
            .cloned()
            .unwrap_or_else(|| host::ContextRef {
                host_id: self.client.gate.host_id().into(),
                task_id: self.shell_task_id(&pane_id, window),
                pane_id,
                project_id: None,
                revision: 0,
            });
        let context = self.register_context(context);
        self.selection_review = None;
        self.selection_request = Some(SelectionReviewRequest {
            context: context.clone(),
            source_event_id: source_event_id.clone(),
            question,
        });
        let captured_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.client.send(Request::ContextAccessRequested {
            context,
            text,
            source_event_id,
            captured_at_ms,
        });
    }

    fn register_context(&mut self, mut context: host::ContextRef) -> host::ContextRef {
        self.reconnect_card_context = None;
        if self
            .assigned_projects
            .get(&context.pane_id)
            .is_some_and(|(task, _)| task != &context.task_id)
        {
            self.assigned_projects.remove(&context.pane_id);
        }
        if let Some(project) = self.assigned_project(&context) {
            context.project_id = Some(project.to_owned());
        }
        let changed = self
            .current_context
            .as_ref()
            .is_none_or(|old| !scope_rules::same_origin(old, &context));
        if changed {
            self.materials.clear(&mut self.client);
            self.plans = Default::default();
            self.plan_draft = None;
            self.invalidate_memory_management();
            self.dialogue_retry.invalidate_conversation();
            self.project_reset = None;
            self.selection_request = None;
            self.selection_review = None;
        }
        if let Some(old) = &self.current_context {
            if old.host_id == context.host_id
                && old.pane_id == context.pane_id
                && old.task_id == context.task_id
                && old.project_id == context.project_id
            {
                context.revision = old.revision;
            } else {
                self.context_serial += 1;
                context.revision = self.context_serial;
            }
        } else {
            self.context_serial += 1;
            context.revision = self.context_serial;
        }
        self.current_context = Some(context.clone());
        self.project_switch.observe_context(Some(&context));
        self.wake.notify();
        self.client.send(Request::ContextObserved {
            context: context.clone(),
        });
        context
    }
}

fn measured_extent(layout: &gtk::pango::Layout) -> (i32, i32) {
    let (ink, logical) = layout.pixel_extents();
    (
        (ink.x() + ink.width())
            .max(logical.x() + logical.width())
            .max(1)
            + 2,
        (ink.y() + ink.height())
            .max(logical.y() + logical.height())
            .max(1)
            + 2,
    )
}

pub(crate) fn owns_keyboard(window: &gtk::Window) -> bool {
    let mut focus = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(w) = focus {
        if w.has_css_class("eva-companion-card") {
            return true;
        }
        focus = w.parent();
    }
    false
}

/// Called only after the app's existing unsaved/process guards accept close.
/// A possible body requires native retirement and negotiated WithdrawalReady.
/// Without a possible body, a disconnected control channel cannot hold the
/// window open. Withdraw still suppresses later admission during child cleanup.
/// Requests during resumption stay serialized on the same host.
pub(crate) fn defer_close(
    window: &gtk::Window,
    guarded: bool,
    work: impl Fn() -> bool + 'static,
    on_poll: impl Fn() + 'static,
    on_ready: impl Fn(u64) + 'static,
    on_cancel: impl FnOnce() + 'static,
) -> bool {
    HOSTS.with(|hosts| {
        for (w, s) in hosts.borrow().iter() {
            if w.upgrade().as_ref() != Some(window) { continue; }
            let Some(s) = s.upgrade() else { continue; };
            let mut s = s.borrow_mut();
            let busy = work();
            let original_work = s.close_work.as_ref().is_some_and(|probe| probe());
            if s.close.should_cancel_for_work(busy || original_work) {
                s.cancel_close();
                return true;
            }
            if s.commit_close_if_ready() { return false; }
            // An explicitly confirmed VTE close may have an unverified prompt
            // but no actual work. Protect work that appears after that point.
            let guarded = guarded || !busy;
            if s.close.begin(guarded) {
                s.close_focus.set(gtk::prelude::GtkWindowExt::focus(window).as_ref());
                s.close_work = Some(Box::new(work));
                s.on_close_poll = guarded.then(|| Box::new(on_poll) as Box<dyn Fn()>);
                s.on_close_ready = Some(Rc::new(on_ready));
                s.on_close_cancel = Some(Box::new(on_cancel));
                hide_current_resident(&mut s);
                s.client.send(Request::Withdraw);
                let current_work = s.close_work.as_ref().is_some_and(|probe| probe());
                if s.close.should_cancel_for_work(current_work) {
                    s.cancel_close();
                    return true;
                }
                if s.commit_close_if_ready() { return false; }
                log::debug!(target: "eva_native_host", "GTK negotiated close started guarded={guarded}");
            }
            return true;
        }
        false
    })
}

/// The model additionally observes its current full pane set, including panes
/// created after the close began. A completed job never rearms GUI exit.
pub(crate) fn observe_close_work(window: &gtk::Window, busy: bool) {
    HOSTS.with(|hosts| {
        for (w, s) in hosts.borrow().iter() {
            if w.upgrade().as_ref() == Some(window) {
                if let Some(s) = s.upgrade() {
                    let mut s = s.borrow_mut();
                    if s.close.should_cancel_for_work(busy) {
                        s.cancel_close();
                    }
                }
            }
        }
    });
}

pub(crate) fn close_waiting(window: &gtk::Window) -> bool {
    HOSTS.with(|hosts| {
        hosts.borrow().iter().any(|(w, s)| {
            w.upgrade().as_ref() == Some(window)
                && s.upgrade().is_some_and(|s| s.borrow().close.waiting())
        })
    })
}

pub(crate) fn close_callback_current(window: &gtk::Window, revision: u64) -> bool {
    HOSTS.with(|hosts| {
        hosts.borrow().iter().any(|(w, s)| {
            w.upgrade().as_ref() == Some(window)
                && s.upgrade().is_some_and(|s| {
                    let s = s.borrow();
                    s.close.completion_current(revision) && s.ready_to_close()
                })
        })
    })
}

fn restore_close_focus(
    state: &Rc<RefCell<State>>,
    focus: gtk::glib::WeakRef<gtk::Widget>,
    revision: u64,
) {
    let state = Rc::downgrade(state);
    gtk::glib::idle_add_local_once(move || {
        let Some(state) = state.upgrade() else {
            return;
        };
        if !state.borrow().close.cancelled_current(revision) {
            return;
        }
        // Focus notification reenters State; release its borrow first.
        if let Some(focus) = focus
            .upgrade()
            .filter(|w| w.is_mapped() && w.is_sensitive())
        {
            focus.grab_focus();
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn selection_grant_requires_its_exact_ordinary_send_and_never_clears_on_old_reply() {
        let context = host::ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 4,
        };
        let mut retry = DialogueRetry::default();
        retry.submitted("grant-turn");
        retry.selection_pending = Some("grant-turn".into());
        retry.observe_conversation(&context, "conversation", Some("older"), true);
        assert!(!retry.selection_granted);
        assert!(retry.selection_pending.is_some());
        retry.observe_conversation(&context, "conversation", Some("grant-turn"), false);
        assert!(retry.selection_pending.is_some());
        retry.observe_conversation(&context, "conversation", Some("grant-turn"), true);
        assert!(retry.selection_granted);
        assert!(retry.selection_pending.is_none());
        retry.observe_conversation(&context, "conversation", None, false);
        assert!(retry.selection_granted);
        retry.begin_reset();
        assert!(!retry.selection_granted);
        assert!(retry.selection_pending.is_none());
    }

    use super::*;
    #[test]
    fn read_only_registered_terminal_focus_is_not_an_editor() {
        assert!(!focus_blocks_body(false, true, true, false, false));
        assert!(focus_blocks_body(false, true, true, true, false));
        assert!(focus_blocks_body(false, true, false, false, false));
        assert!(focus_blocks_body(false, true, false, true, false));
        assert!(focus_blocks_body(true, false, true, false, false));
        assert!(!focus_blocks_body(false, false, false, false, false));
    }

    #[test]
    fn idle_eva_composer_is_the_only_editable_focus_exception() {
        assert!(!focus_blocks_body(false, true, false, true, true));
        assert!(focus_blocks_body(false, true, false, true, false));
        assert!(focus_blocks_body(true, false, false, true, true));
        assert!(focus_blocks_body(false, true, true, true, false));
    }

    #[test]
    fn shell_facts_require_start_and_report_only_real_exit_outcomes() {
        let mut shell = ShellLifecycle::default();
        assert_eq!(shell.finish(Some(0), true), None);
        let started = shell.start().unwrap();
        assert_eq!(started.status, ShellStatus::Running);
        let finished = shell.finish(Some(0), true).unwrap();
        assert_eq!(finished.sequence, started.sequence);
        assert_eq!(finished.status, ShellStatus::Succeeded);
        assert_eq!(shell.finish(Some(7), true), None);
        assert_eq!(shell.latest, Some(finished));
        assert!(shell.start().unwrap().sequence > started.sequence);
        assert_eq!(
            shell.finish(Some(7), true).unwrap().status,
            ShellStatus::Failed
        );
        let _ = shell.start();
        assert_eq!(
            shell.finish(Some(0), false).unwrap().status,
            ShellStatus::Unknown
        );
        let _ = shell.start();
        assert_eq!(
            shell.finish(None, true).unwrap().status,
            ShellStatus::Unknown
        );
    }

    #[test]
    fn watched_shell_run_finishes_after_switching_panes_without_observing_new_hidden_runs() {
        let mut shell = ShellLifecycle::default();
        let running = shell.start().unwrap();
        let finished = shell.finish(Some(0), true).unwrap();
        assert_eq!(
            active_shell_fact("build", Some("notes"), false, shell.latest, Some(running)),
            Some(finished)
        );
        assert_eq!(
            active_shell_fact("build", Some("notes"), false, shell.latest, None),
            None
        );
        let _ = shell.start();
        assert_eq!(
            active_shell_fact("build", Some("notes"), false, shell.latest, Some(running)),
            None
        );
    }

    #[test]
    fn pane_shell_results_survive_other_pane_completion_without_identity_reuse() {
        let mut a = ShellLifecycle::default();
        let mut b = ShellLifecycle::default();
        let _ = a.start();
        let _ = b.start();
        let b_fact = b.finish(Some(1), true).unwrap();
        let _ = a.finish(Some(0), true);
        assert_eq!(b.latest, Some(b_fact));
        assert_eq!(
            active_shell_fact("A", Some("B"), true, a.latest, None),
            None
        );
        assert_eq!(
            active_shell_fact("B", Some("B"), true, b.latest, None),
            Some(b_fact)
        );
        assert_eq!(
            active_shell_fact("B", Some("B"), false, b.latest, None),
            None
        );
        assert_ne!(shell_task_id("host", "A", 1), shell_task_id("host", "B", 1));
        assert_ne!(
            shell_task_id("host", "B", 1),
            shell_task_id("other", "B", 1)
        );
        drop(a);
        assert_eq!(b.latest, Some(b_fact));
        b.sequence = u64::MAX;
        assert_eq!(b.start(), None);
        assert_eq!(b.latest, None);
        assert_eq!(b.start(), None);
    }

    #[test]
    fn task_anchor_continuity_requires_the_same_visible_owner_and_real_cues() {
        use host::TaskStatus::{Running, Succeeded};
        assert!(task_cue_continues(
            Some(Running),
            Some(Succeeded),
            true,
            false,
            false
        ));
        assert!(!task_cue_continues(None, Some(Running), true, false, false));
        assert!(!task_cue_continues(Some(Running), None, true, false, false));
        assert!(!task_cue_continues(
            Some(Running),
            Some(Succeeded),
            false,
            false,
            false
        ));
        assert!(!task_cue_continues(
            Some(Running),
            Some(Succeeded),
            true,
            true,
            false
        ));
        assert!(!task_cue_continues(
            Some(Running),
            Some(Succeeded),
            true,
            false,
            true
        ));
    }

    #[test]
    fn task_anchor_keeps_a_safe_compact_result_instead_of_upgrading_and_jumping() {
        let old = (
            Rect {
                x: 20.,
                y: 100.,
                width: 90.,
                height: 66.,
            },
            true,
            false,
            true,
            false,
        );
        let full = (
            Rect {
                x: 400.,
                y: 200.,
                width: 222.,
                height: 236.,
            },
            false,
            false,
            false,
            false,
        );
        let sizes = [(222, 236), (131, 100), (90, 66), (52, 57), (52, 43)];
        assert_eq!(
            retain_task_placement((800, 600), &[], sizes, Some(old), Some(full)),
            Some(old)
        );
        assert_eq!(
            retain_task_placement((800, 600), &[], sizes, None, Some(full)),
            Some(full)
        );
        assert!(retain_task_placement((800, 600), &[], sizes, Some(old), None).is_none());
    }

    #[test]
    fn task_anchor_remeasures_the_marker_and_rejects_changed_exclusions_or_viewports() {
        let old = (
            Rect {
                x: 20.,
                y: 100.,
                width: 90.,
                height: 66.,
            },
            true,
            false,
            true,
            false,
        );
        let full = (
            Rect {
                x: 400.,
                y: 200.,
                width: 222.,
                height: 236.,
            },
            false,
            false,
            false,
            false,
        );
        let sizes = [(222, 236), (131, 100), (120, 100), (52, 57), (52, 43)];
        let held = retain_task_placement((800, 600), &[], sizes, Some(old), Some(full)).unwrap();
        assert_eq!(
            (held.0.x, held.0.y, held.0.width, held.0.height),
            (20., 100., 120., 100.)
        );
        let new_control = Rect {
            x: 110.,
            y: 100.,
            width: 30.,
            height: 100.,
        };
        assert!(!new_control.overlaps(old.0));
        assert_eq!(
            retain_task_placement((800, 600), &[new_control], sizes, Some(old), Some(full)),
            Some(full)
        );
        let label = (
            Rect {
                x: 0.,
                y: 0.,
                width: 52.,
                height: 57.,
            },
            true,
            true,
            false,
            false,
        );
        assert_eq!(
            retain_task_placement((100, 250), &[], sizes, Some(old), Some(label)),
            Some(label)
        );
    }

    #[test]
    fn task_anchor_plain_sketch_yields_to_a_visible_task_marker() {
        let old = (
            Rect {
                x: 20.,
                y: 100.,
                width: 52.,
                height: 43.,
            },
            true,
            false,
            false,
            false,
        );
        let full = (
            Rect {
                x: 400.,
                y: 200.,
                width: 222.,
                height: 236.,
            },
            false,
            false,
            false,
            false,
        );
        let sizes = [(222, 236), (131, 100), (90, 66), (52, 57), (52, 43)];
        assert_eq!(
            retain_task_placement((800, 600), &[], sizes, Some(old), Some(full)),
            Some(full)
        );
        let moved = (
            Rect {
                x: 500.,
                y: 200.,
                width: 52.,
                height: 43.,
            },
            true,
            false,
            false,
            false,
        );
        assert_eq!(
            retain_task_placement((800, 600), &[], sizes, Some(old), Some(moved)),
            Some(old)
        );
    }
    #[test]
    fn compact_art_has_priority_and_preserves_the_measured_sketch_fallbacks() {
        let choose = |size| {
            resident_body_placement(
                size,
                &[],
                (400, 250),
                [(200, 100), (160, 70)],
                (80, 40),
                (100, 55),
                true,
            )
            .unwrap()
        };
        let (_, small, work, animated, large) = choose((800, 600));
        assert!(!small && !work && !animated && !large);
        let (_, small, work, animated, large) = choose((300, 300));
        assert!(small && !work && animated && large);
        let (_, small, work, animated, large) = choose((190, 180));
        assert!(small && !work && animated && !large);
        let (_, small, work, animated, large) = choose((130, 135));
        assert!(small && work && !animated && !large);
        let (_, small, work, animated, large) = choose((90, 120));
        assert!(small && !work && !animated && !large);
        assert_eq!(padded_extent((100, 50), 8), (116, 66));
        let blocked = Rect {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 600.,
        };
        assert!(resident_body_placement(
            (800, 600),
            &[blocked],
            (400, 250),
            [(200, 100), (160, 70)],
            (80, 40),
            (100, 55),
            true
        )
        .is_none());
    }
    #[test]
    fn resident_owner_and_visibility_rebase_but_resizing_keeps_elapsed_time() {
        let now = Instant::now();
        let mut started = now;
        let mut previous = None;
        let mut visible = false;
        let mut deadline = Some(now + Duration::from_secs(1));
        let owner = Some((1, 2, 3, 4, 5));
        assert!(update_resident_owner(
            &mut previous,
            &mut visible,
            &mut started,
            &mut deadline,
            owner,
            now
        ));
        assert!(activate_resident_clock(&mut started, visible, now));
        visible = true;
        let later = now + Duration::from_millis(500);
        assert!(!update_resident_owner(
            &mut previous,
            &mut visible,
            &mut started,
            &mut deadline,
            owner,
            later
        ));
        assert!(!activate_resident_clock(&mut started, visible, later));
        assert_eq!(started, now);
        deadline = Some(later + Duration::from_secs(1));
        assert!(update_resident_owner(
            &mut previous,
            &mut visible,
            &mut started,
            &mut deadline,
            Some((1, 2, 3, 6, 5)),
            later
        ));
        assert!(!visible);
        assert!(deadline.is_none());
        assert_eq!(started, later);
        assert!(activate_resident_clock(
            &mut started,
            false,
            later + Duration::from_millis(500)
        ));
        assert_eq!(started, later + Duration::from_millis(500));
        deadline = Some(later + Duration::from_secs(1));
        assert!(update_resident_owner(
            &mut previous,
            &mut visible,
            &mut started,
            &mut deadline,
            None,
            later
        ));
        assert!(!visible);
        assert!(deadline.is_none());
    }

    #[test]
    fn only_the_visible_art_frame_sets_the_resident_deadline() {
        let request = atlas::Request::new(atlas::Skin::Cat, atlas::Pose::LookAt);
        let mut full =
            host::expressions::sample_resident(request, Some(host::TaskStatus::Running)).unwrap();
        let mut compact =
            host::expressions::sample_compact(request, Some(host::TaskStatus::Running)).unwrap();
        let now = Instant::now();
        full.next_frame_in_ms = Some(300);
        compact.next_frame_in_ms = Some(900);
        assert_eq!(
            resident_deadline(Some(&full), Some(&compact), false, false, now),
            Some(now + Duration::from_millis(300))
        );
        assert_eq!(
            resident_deadline(Some(&full), Some(&compact), true, true, now),
            Some(now + Duration::from_millis(900))
        );
        assert!(resident_deadline(Some(&full), Some(&compact), true, false, now).is_none());
        compact.next_frame_in_ms = None;
        assert!(resident_deadline(Some(&full), Some(&compact), true, true, now).is_none());
    }

    #[test]
    fn resident_clock_restarts_for_task_kind_even_when_the_pose_is_unchanged() {
        let now = Instant::now();
        let mut previous = None;
        let mut started = now;
        assert!(update_resident_clock(
            &mut previous,
            &mut started,
            atlas::Pose::LookAt,
            Some(host::TaskStatus::Running),
            now
        ));
        let later = now + Duration::from_millis(300);
        assert!(!update_resident_clock(
            &mut previous,
            &mut started,
            atlas::Pose::LookAt,
            Some(host::TaskStatus::Running),
            later
        ));
        assert_eq!(started, now);
        assert!(update_resident_clock(
            &mut previous,
            &mut started,
            atlas::Pose::LookAt,
            Some(host::TaskStatus::NeedsReview),
            later
        ));
        assert_eq!(started, later);
        assert!(update_resident_clock(
            &mut previous,
            &mut started,
            atlas::Pose::LookAt,
            None,
            later
        ));
    }

    #[test]
    fn resident_task_cues_keep_authoritative_labels_and_native_markup() {
        for skin in atlas::Skin::ALL {
            for (work, pose) in [
                (host::TaskStatus::Running, atlas::Pose::LookAt),
                (host::TaskStatus::NeedsReview, atlas::Pose::LookAt),
                (host::TaskStatus::Failed, atlas::Pose::GuardFailure),
                (host::TaskStatus::Succeeded, atlas::Pose::CelebrateBriefly),
            ] {
                for motion in [
                    atlas::Motion::Full,
                    atlas::Motion::Calm,
                    atlas::Motion::Static,
                ] {
                    let mut request = atlas::Request::new(skin, pose);
                    request.motion = motion;
                    let frame = host::expressions::sample_resident(request, Some(work)).unwrap();
                    let compact_frame =
                        host::expressions::sample_compact(request, Some(work)).unwrap();
                    assert_eq!(
                        (compact_frame.width, compact_frame.height),
                        (
                            host::expressions::COMPACT_COLS,
                            host::expressions::COMPACT_ROWS
                        )
                    );
                    assert!(compact_frame
                        .accessible_label
                        .contains(host::expressions::work_label(work)));
                    let compact_markup = markup(&compact_frame, skin, false);
                    let (_, compact_text, _) =
                        gtk::pango::parse_markup(&compact_markup, '\0').unwrap();
                    assert_eq!(compact_text.as_str(), compact_frame.lines().join("\n"));
                    assert!(compact_frame.cells.iter().all(|cell| cell.glyph.is_ascii()));
                    if motion == atlas::Motion::Static {
                        assert!(compact_frame.next_frame_in_ms.is_none());
                    }
                    assert!(frame
                        .accessible_label
                        .contains(host::expressions::work_label(work)));
                    let markup = markup(&frame, skin, false);
                    let (_, text, _) = gtk::pango::parse_markup(&markup, '\0').unwrap();
                    assert_eq!(text.as_str(), frame.lines().join("\n"));
                    assert!(frame.cells.iter().all(|cell| cell.glyph.is_ascii()));
                    if motion == atlas::Motion::Static {
                        assert!(frame.next_frame_in_ms.is_none());
                        request.elapsed_ms = 1_200;
                        assert_eq!(
                            frame.cells,
                            host::expressions::sample_resident(request, Some(work))
                                .unwrap()
                                .cells
                        );
                    } else if motion == atlas::Motion::Full && work == host::TaskStatus::Running {
                        request.elapsed_ms = frame.next_frame_in_ms.unwrap();
                        let next = host::expressions::sample_resident(request, Some(work)).unwrap();
                        assert_ne!(frame.cells, next.cells);
                        assert_eq!(frame.accessible_label, next.accessible_label);
                    }
                }
                let compact = compact_body_markup(skin, Some(work), false, false);
                let (_, text, _) = gtk::pango::parse_markup(&compact, '\0').unwrap();
                assert_eq!(
                    text.as_str(),
                    format!(
                        "{}\n{}",
                        skin.original_sketch(),
                        host::expressions::work_label(work)
                    )
                );
            }
        }
        let request = atlas::Request::new(atlas::Skin::Cat, atlas::Pose::LookAt);
        assert_ne!(
            host::expressions::sample_resident(request, Some(host::TaskStatus::Running))
                .unwrap()
                .cells,
            host::expressions::sample_resident(request, Some(host::TaskStatus::NeedsReview))
                .unwrap()
                .cells
        );
        assert_eq!(
            host::expressions::sample_resident(request, None)
                .unwrap()
                .cells,
            host::expressions::sample_live(request).unwrap().cells
        );
        assert!(!host::expressions::sample_resident(request, None)
            .unwrap()
            .accessible_label
            .contains(host::expressions::work_label(host::TaskStatus::Running)));
    }

    #[test]
    fn resident_tooltip_preserves_attention_priority_without_repeating_its_description() {
        let base = "Open Eva companion · 2 need your attention";
        let description = "Eva · 任务运行中";
        let tooltip = resident_tooltip(base, Some(description));
        assert_eq!(tooltip, format!("{base}\n{description}"));
        assert_eq!(resident_tooltip(&tooltip, Some(description)), tooltip);
        assert_eq!(resident_tooltip(base, None), base);
        assert_eq!(resident_tooltip(base, Some("")), base);
    }

    #[test]
    #[ignore = "requires native GTK display; run explicitly in native matrix"]
    fn hidden_or_unfit_resident_clears_readouts_and_animation_without_changing_content() {
        gtk::init().unwrap();
        let body = gtk::Label::new(Some("old resident artwork"));
        let menu = gtk::ToggleButton::with_label("Eva 2");
        let base = "Open Eva companion · 2 need your attention";
        body.set_visible(true);
        body.set_tooltip_text(Some("old owner · task running"));
        menu.set_tooltip_text(Some(&format!("{base}\nold owner · task running")));
        let mut visible = true;
        let mut deadline = Some(Instant::now() + Duration::from_millis(80));
        let exclusion = Rect {
            x: 0.,
            y: 0.,
            width: 300.,
            height: 240.,
        };
        assert!(resident_body_placement(
            (300, 240),
            &[exclusion],
            (400, 250),
            [(200, 100), (160, 70)],
            (80, 40),
            (100, 55),
            true
        )
        .is_none());
        stop_resident_clock(&mut visible, &mut deadline);
        clear_resident_readout(&body, Some(&menu), base);
        assert!(!visible && deadline.is_none());
        assert!(!body.is_visible());
        assert!(body.tooltip_text().is_none());
        assert_eq!(menu.tooltip_text().as_deref(), Some(base));
        assert_eq!(menu.label().as_deref(), Some("Eva 2"));
        assert_eq!(body.label().as_str(), "old resident artwork");
    }

    #[test]
    #[ignore = "requires native GTK display; run explicitly in native matrix"]
    fn compact_task_status_uses_measured_bounds_and_falls_back_without_overlap() {
        gtk::init().unwrap();
        let body = gtk::Label::new(None);
        let plain = body.create_pango_layout(None);
        let labeled = body.create_pango_layout(None);
        for skin in atlas::Skin::ALL {
            plain.set_markup(&compact_body_markup(skin, None, false, false));
            labeled.set_markup(&compact_body_markup(
                skin,
                Some(host::TaskStatus::Running),
                false,
                false,
            ));
            let plain_size = measured_extent(&plain);
            let labeled_size = measured_extent(&labeled);
            assert!(labeled_size.1 > plain_size.1);
            let roomy = (plain_size.0.max(labeled_size.0) + 48, labeled_size.1 + 166);
            let (bounds, compact, with_status) =
                resident_placement(roomy, &[], (9_999, 9_999), plain_size, labeled_size, true)
                    .unwrap();
            assert!(compact && with_status);
            assert_eq!((bounds.width as i32, bounds.height as i32), labeled_size);
            let tight = (plain_size.0 + 48, plain_size.1 + 80);
            let toolbar = Rect {
                x: 0.,
                y: 0.,
                width: tight.0 as f64,
                height: 80.,
            };
            let (bounds, compact, with_status) = resident_placement(
                tight,
                &[toolbar],
                (9_999, 9_999),
                plain_size,
                labeled_size,
                true,
            )
            .unwrap();
            assert!(compact && !with_status);
            assert_eq!((bounds.width as i32, bounds.height as i32), plain_size);
            let exclusion = Rect {
                x: 0.,
                y: 0.,
                width: roomy.0 as f64,
                height: roomy.1 as f64,
            };
            assert!(resident_placement(
                roomy,
                &[exclusion],
                (9_999, 9_999),
                plain_size,
                labeled_size,
                true
            )
            .is_none());
        }
    }
    #[test]
    fn every_skin_pose_is_colored_and_escaped_without_emoji() {
        for skin in atlas::Skin::ALL {
            for pose in atlas::Pose::ALL {
                let f = atlas::sample(atlas::Request::new(skin, pose)).unwrap();
                let m = markup(&f, skin, false);
                let (_, text, _) = gtk::pango::parse_markup(&m, '\0').unwrap();
                assert_eq!(text.as_str(), f.lines().join("\n"));
                assert!(m.starts_with("<span font_family=\"monospace\""));
                assert!(m.contains("foreground=\"#"));
                assert!(!m.contains("<3"));
                assert_eq!(f.cells.len(), f.width * f.height);
                assert!(f.cells.iter().all(|c| c.glyph.is_ascii()));
            }
        }
    }
    #[test]
    fn exact_integer_edges_find_a_safe_slot_without_shrinking_protection() {
        let exclusions = [
            Rect {
                x: 0.,
                y: 0.,
                width: 150.,
                height: 100.25,
            },
            Rect {
                x: 0.,
                y: 161.75,
                width: 150.,
                height: 8.25,
            },
        ];
        let bounds = safe_size((150, 170), &exclusions, (120, 60)).unwrap();
        assert_eq!(bounds.y, 101.);
        assert!(bounds.x.fract() == 0. && bounds.y.fract() == 0.);
        assert!(exclusions.iter().all(|region| !region.overlaps(bounds)));
        assert!(Rect {
            x: 0.,
            y: 0.,
            width: 150.,
            height: 170.
        }
        .contains(bounds));
        let excessive = vec![exclusions[0]; host::MAX_REGIONS + 1];
        assert!(safe_size((150, 170), &excessive, (120, 60)).is_none());
    }

    #[test]
    fn candidate_edges_agree_with_exhaustive_integer_placement() {
        for x in [0., 1.25, 3.5] {
            for y in [0., 1.25, 3.5] {
                for width in [1., 2.5] {
                    for height in [1., 2.5] {
                        let exclusions = [Rect {
                            x,
                            y,
                            width,
                            height,
                        }];
                        for dimensions in [(1, 1), (2, 3), (3, 2)] {
                            let expected = (0..=7 - dimensions.1).any(|top| {
                                (0..=8 - dimensions.0).any(|left| {
                                    !exclusions[0].overlaps(Rect {
                                        x: left as f64,
                                        y: top as f64,
                                        width: dimensions.0 as f64,
                                        height: dimensions.1 as f64,
                                    })
                                })
                            });
                            let actual = safe_size((8, 7), &exclusions, dimensions);
                            assert_eq!(actual.is_some(), expected, "{exclusions:?} {dimensions:?}");
                            if let Some(bounds) = actual {
                                assert!(!exclusions[0].overlaps(bounds));
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn safe_edges_hide_when_fully_excluded_and_compact_when_narrow() {
        assert!(safe_edge(
            (800, 600),
            &[Rect {
                x: 0.,
                y: 0.,
                width: 800.,
                height: 600.
            }],
            (280, 264),
            (100, 72)
        )
        .is_none());
        assert!(safe_edge((220, 240), &[], (280, 264), (100, 72)).unwrap().1);
        assert!(!safe_edge((800, 600), &[], (280, 264), (100, 72)).unwrap().1);
    }
    #[test]
    fn companion_uses_canvas_gap_without_covering_inspector_or_output() {
        let exclusions = [
            Rect {
                x: 0.,
                y: 0.,
                width: 300.,
                height: 1000.,
            },
            Rect {
                x: 1360.,
                y: 0.,
                width: 312.,
                height: 1000.,
            },
            Rect {
                x: 300.,
                y: 0.,
                width: 1060.,
                height: 220.,
            },
            Rect {
                x: 300.,
                y: 840.,
                width: 1060.,
                height: 160.,
            },
        ];
        let (body, compact) = safe_edge((1672, 1000), &exclusions, (240, 242), (120, 121)).unwrap();
        assert!(!compact);
        assert!(body.x >= 300. && body.y >= 220.);
        assert!(body.x + body.width <= 1360. && body.y + body.height <= 840.);
        assert!(exclusions.iter().all(|r| !r.overlaps(body)));
    }

    #[test]
    #[ignore = "requires native GTK display; run explicitly in native matrix"]
    fn padded_compact_clip_measures_and_allocates_the_real_label() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        window.set_default_size(500, 300);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        let body = gtk::Label::new(None);
        body.set_xalign(0.);
        body.set_yalign(0.);
        let clip = crate::eva_companion_clip::BodyClip::new(&body);
        clip.set_inset(8);
        overlay.add_overlay(&clip);
        overlay.set_measure_overlay(&clip, false);
        let layout = body.create_pango_layout(None);
        let mut request = atlas::Request::new(atlas::Skin::Cat, atlas::Pose::LookAt);
        request.motion = atlas::Motion::Full;
        let mut expected = (0, 0);
        for elapsed in [0, 1200, 2400] {
            request.elapsed_ms = elapsed;
            let frame = host::expressions::sample_compact(request, Some(host::TaskStatus::Running))
                .unwrap();
            let markup = crate::eva_companion_paint::markup_on_surface_at_size(
                &frame,
                atlas::Skin::Cat,
                false,
                false,
                9000,
            );
            layout.set_markup(&markup);
            let extent = measured_extent(&layout);
            if elapsed == 0 {
                expected = extent;
            } else {
                assert_eq!(extent, expected);
            }
            let padded = padded_extent(extent, 8);
            clip.set_bounds(padded.0, padded.1);
            body.set_markup(&markup);
            window.set_child(Some(&overlay));
            window.present();
            let deadline = Instant::now() + Duration::from_millis(80);
            while Instant::now() < deadline {
                while gtk::glib::MainContext::default().pending() {
                    gtk::glib::MainContext::default().iteration(false);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let bounds = body.compute_bounds(&clip).unwrap();
            assert_eq!((bounds.x(), bounds.y()), (8., 8.));
            assert_eq!((body.width(), body.height()), extent);
            assert_eq!((clip.width(), clip.height()), padded);
            assert!(!clip.can_target() && !clip.is_focusable());
            assert_eq!(body.label().as_str(), markup);
        }
        window.close();
    }

    #[test]
    #[ignore = "requires native GTK display; run explicitly in native matrix"]
    fn navigation_background_hosts_body_without_covering_controls() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        window.set_default_size(900, 700);
        let overlay = gtk::Overlay::new();
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let navigation = gtk::Box::new(gtk::Orientation::Vertical, 0);
        navigation.set_width_request(280);
        let control = gtk::Button::with_label("Select workspace");
        navigation.append(&control);
        let gap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        gap.set_vexpand(true);
        navigation.append(&gap);
        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        navigation.append(&separator);
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        footer.set_height_request(50);
        footer.append(&gtk::Label::new(Some("Local session")));
        navigation.append(&footer);
        root.append(&navigation);
        let terminal = gtk::TextView::new();
        terminal.set_hexpand(true);
        terminal.set_vexpand(true);
        root.append(&terminal);
        overlay.set_child(Some(&root));
        window.set_child(Some(&overlay));
        window.present();
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            while gtk::glib::MainContext::default().pending() {
                gtk::glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        for class in ["reference-navigation", "workspace-navigation"] {
            navigation.add_css_class(class);
            let footer_class = if class == "reference-navigation" {
                "reference-navigation-status"
            } else {
                "workspace-navigation-footer"
            };
            footer.add_css_class(footer_class);
            let (blocked, exclusions) = protections(overlay.upcast_ref(), &overlay);
            assert!(!blocked);
            let (body, _) = safe_edge(
                (overlay.width(), overlay.height()),
                &exclusions,
                (200, 242),
                (100, 121),
            )
            .expect("empty navigation background admits the shared body");
            let bounds = widget_bounds(navigation.upcast_ref(), &overlay, None).unwrap();
            assert!(bounds.contains(body));
            assert!(body.x + body.width <= bounds.x + bounds.width - 18.);
            assert!(!widget_bounds(footer.upcast_ref(), &overlay, None)
                .unwrap()
                .overlaps(body));
            assert!(!widget_bounds(separator.upcast_ref(), &overlay, None)
                .unwrap()
                .overlaps(body));
            let control = widget_bounds(control.upcast_ref(), &overlay, None).unwrap();
            assert!(!control.overlaps(body));
            let terminal = widget_bounds(terminal.upcast_ref(), &overlay, None).unwrap();
            assert!(!terminal.overlaps(body));
            navigation.remove_css_class(class);
            footer.remove_css_class(footer_class);
        }
        window.close();
    }
    #[test]
    fn only_actual_receipts_map_to_success() {
        use jterm_core::agent_task::TaskStatus as T;
        assert_eq!(
            task_status(T::ReadyForReview),
            host::TaskStatus::NeedsReview
        );
        assert_eq!(task_status(T::Completed), host::TaskStatus::Succeeded);
        assert_eq!(task_status(T::Cancelled), host::TaskStatus::Unknown);
    }
    #[test]
    fn native_proof_rejects_submission_without_presentation() {
        assert!(!presentation_evidence(false, 42));
        assert!(!presentation_evidence(true, 0));
        assert!(presentation_evidence(true, 42));
    }
    /// Requires a real GTK display; intentionally not silently mocked by CI.
    #[test]
    #[ignore = "requires native GTK display; run explicitly in native matrix"]
    fn shared_body_is_non_layout_and_pointer_transparent() {
        gtk::init().unwrap();
        let overlay = gtk::Overlay::new();
        let body = gtk::Label::new(Some("Eva"));
        body.set_can_target(false);
        overlay.add_overlay(&body);
        overlay.set_measure_overlay(&body, false);
        assert!(!overlay.is_measure_overlay(&body));
        assert!(!body.can_target());
    }
}

#[cfg(test)]
mod interrupted_outcome_tests {
    use super::*;
    #[test]
    fn interrupted_outcome_report_keeps_ordinary_failures() {
        use jterm_core::agent_task::TaskStatus as S;
        assert_eq!(
            agent_report_state(S::Failed, false),
            Some(host::AgentTaskState::Failed)
        );
        assert_eq!(agent_report_state(S::Failed, true), None);
        assert_eq!(
            observed_task_status(S::Failed, false),
            host::TaskStatus::Failed
        );
        assert_eq!(
            observed_task_status(S::Failed, true),
            host::TaskStatus::Unknown
        );
        assert_eq!(
            observed_task_status(S::Completed, false),
            host::TaskStatus::Succeeded
        );
    }
}
