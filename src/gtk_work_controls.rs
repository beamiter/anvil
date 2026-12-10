//! Native Anvil and Forge work-card controls.
use super::{gtk, work_dock::WorkDock, work_wake::WakeSender, State};
use crate::eva_task_attention;
use companion_host::{
    self as host,
    proactivity::{ProactivityAction, ProactivityStatus, ProactivityView},
    provider::{CloudMode, ConnectionPhase, ModelRole, ModelView},
    work_card::{self, reply_parts, ReplyPart},
};
use gtk::prelude::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

fn label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.);
    label.set_wrap(true);
    label.set_max_width_chars(42);
    label
}

fn selected_role(roles: &[ModelView], choice: &gtk::DropDown) -> ModelRole {
    roles
        .get(choice.selected() as usize)
        .map_or(ModelRole::Work, |model| model.role)
}

pub(super) struct OwnerDiagnosticsControls {
    panel: gtk::Box,
    details: gtk::Expander,
    status: gtk::Label,
    locate: gtk::Button,
    result: gtk::Label,
}

impl OwnerDiagnosticsControls {
    pub fn attach(parent: &gtk::Box, window: &gtk::Window, state: &Rc<RefCell<State>>) -> Self {
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        panel.set_visible(false);
        let status = label();
        panel.append(&status);

        let details = gtk::Expander::new(Some("Previous Eva window"));
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let locate = gtk::Button::with_label("Locate previous window");
        let result = label();
        result.set_selectable(true);
        actions.append(&locate);
        actions.append(&result);
        details.set_child(Some(&actions));
        panel.append(&details);
        parent.append(&panel);

        let state = Rc::downgrade(state);
        let window = window.downgrade();
        let result_label = result.clone();
        locate.connect_clicked(move |button| {
            if !window.upgrade().is_some_and(|window| window.is_active()) {
                return;
            }
            let Some(state) = state.upgrade() else { return };
            let Ok(mut state) = state.try_borrow_mut() else {
                return;
            };
            if state.client.locate_previous_owner().is_ok() {
                button.set_sensitive(false);
            }
            if let Some(view) = state.client.owner_diagnostics() {
                let text = view.location_text();
                result_label.set_text(text.as_deref().unwrap_or_default());
                result_label.set_visible(text.is_some());
            }
        });

        Self {
            panel,
            details,
            status,
            locate,
            result,
        }
    }

    pub fn refresh(&self, view: Option<&host::owner_diagnostics::View>, focused: bool) {
        self.panel.set_visible(view.is_some());
        let Some(view) = view else {
            if self.details.is_expanded() {
                self.details.set_expanded(false);
            }
            return;
        };
        if self.status.text().as_str() != view.status() {
            self.status.set_text(view.status());
        }
        self.locate.set_visible(view.locator_available());
        self.locate.set_sensitive(focused && view.can_locate());
        let text = view.location_text();
        if self.result.text().as_str() != text.as_deref().unwrap_or_default() {
            self.result.set_text(text.as_deref().unwrap_or_default());
        }
        self.result.set_visible(text.is_some());
    }
}

#[derive(Clone)]
pub(super) struct Composer {
    pub view: gtk::TextView,
    preedit: Rc<Cell<bool>>,
    ctrl_enter: Rc<Cell<bool>>,
}

impl Composer {
    pub fn attach(row: &gtk::Box, settings: &gtk::Box) -> Self {
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .left_margin(6)
            .right_margin(6)
            .top_margin(4)
            .bottom_margin(4)
            .build();
        view.add_css_class("eva-message-input");
        view.update_property(&[gtk::accessible::Property::Label("Message Eva")]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(54)
            .max_content_height(150)
            .propagate_natural_height(true)
            .hexpand(true)
            .child(&view)
            .build();
        row.append(&scroll);
        let preedit = Rc::new(Cell::new(false));
        let pending = preedit.clone();
        view.connect_preedit_changed(move |_, text| pending.set(!text.is_empty()));
        let ctrl_enter = Rc::new(Cell::new(false));
        let shortcut = gtk::CheckButton::with_label("Require Ctrl+Enter to send");
        let mode = ctrl_enter.clone();
        shortcut.connect_toggled(move |shortcut| mode.set(shortcut.is_active()));
        settings.prepend(&shortcut);
        Self {
            view,
            preedit,
            ctrl_enter,
        }
    }

    pub fn text(&self) -> gtk::glib::GString {
        let buffer = self.view.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), true)
    }

    pub fn set_text(&self, text: &str) {
        self.view.buffer().set_text(text);
    }

    pub fn can_fill(&self) -> bool {
        !self.preedit.get() && self.view.buffer().char_count() == 0
    }

    pub fn enable_when_empty(&self, button: &gtk::Button) {
        button.set_sensitive(self.can_fill());
        let changed = button.downgrade();
        let preedit = self.preedit.clone();
        self.view.buffer().connect_changed(move |buffer| {
            if let Some(button) = changed.upgrade() {
                button.set_sensitive(!preedit.get() && buffer.char_count() == 0);
            }
        });
        let changed = button.downgrade();
        self.view.connect_preedit_changed(move |view, text| {
            if let Some(button) = changed.upgrade() {
                button.set_sensitive(text.is_empty() && view.buffer().char_count() == 0);
            }
        });
    }

    pub fn on_submit(&self, send: &gtk::Button, submit: impl Fn(&gtk::TextView) + 'static) {
        let submit = Rc::new(submit);
        let view = self.view.downgrade();
        let pending = self.preedit.clone();
        let clicked = submit.clone();
        send.connect_clicked(move |_| {
            if let Some(view) = view.upgrade().filter(|_| !pending.get()) {
                clicked(&view);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let view = self.view.downgrade();
        let pending = self.preedit.clone();
        let mode = self.ctrl_enter.clone();
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            use gtk::gdk::{Key, ModifierType};
            let enter = matches!(key, Key::Return | Key::KP_Enter);
            let composed = pending.get();
            let modifier = modifiers.intersection(
                ModifierType::SHIFT_MASK
                    | ModifierType::CONTROL_MASK
                    | ModifierType::ALT_MASK
                    | ModifierType::SUPER_MASK
                    | ModifierType::META_MASK,
            );
            let wanted = if mode.get() {
                ModifierType::CONTROL_MASK
            } else {
                ModifierType::empty()
            };
            let sends = enter && modifier == wanted;
            if !(sends || composed && key == Key::Escape) {
                return gtk::glib::Propagation::Proceed;
            }
            let Some(view) = view.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            if let Some(event) = controller.current_event() {
                // Give the native input method first refusal on the real GDK
                // event. Confirming a candidate never emits a dialogue turn.
                let handled = view.im_context_filter_keypress(event);
                if sends && !composed && !handled {
                    submit(&view);
                }
            }
            gtk::glib::Propagation::Stop
        });
        self.view.add_controller(keys);
    }
}

#[derive(Clone)]
pub(super) struct ReplyView(Rc<ReplyWidgets>);

struct ReplyWidgets {
    status: gtk::Label,
    scroll: gtk::ScrolledWindow,
    document: gtk::Box,
    latest: gtk::Button,
    pending: RefCell<Option<String>>,
}

impl ReplyView {
    pub fn attach(parent: &gtk::Box, wake: WakeSender) -> Self {
        let status = label();
        status.set_text("Ask Eva");
        let document = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .min_content_height(112)
            .max_content_height(245)
            .visible(false)
            .child(&document)
            .build();
        let latest = gtk::Button::with_label("Return to latest reply");
        latest.set_halign(gtk::Align::Start);
        latest.set_visible(false);
        parent.append(&status);
        parent.append(&scroll);
        parent.append(&latest);
        let widgets = Rc::new(ReplyWidgets {
            status,
            scroll,
            document,
            latest,
            pending: RefCell::new(None),
        });
        let weak = Rc::downgrade(&widgets);
        widgets.latest.connect_clicked(move |_| {
            if let Some(widgets) = weak.upgrade() {
                let pending = widgets.pending.borrow_mut().take();
                if let Some(text) = pending {
                    widgets.show(&text);
                    wake.notify();
                }
            }
        });
        Self(widgets)
    }

    pub fn clear(&self) {
        self.0.pending.borrow_mut().take();
        self.set_status("Ask Eva");
        self.0.show("");
    }

    pub fn status_widget(&self) -> &gtk::Label {
        &self.0.status
    }

    pub fn set_status(&self, status: &str) {
        self.0.status.set_text(status);
    }

    pub fn receive(&self, text: &str) {
        let reading = self.0.scroll.vadjustment().value() > 12.
            || self
                .0
                .document
                .root()
                .and_downcast::<gtk::Window>()
                .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
                .is_some_and(|focus| focus.is_ancestor(&self.0.document));
        if reading || self.0.pending.borrow().is_some() {
            self.0.pending.replace(Some(text.to_owned()));
            self.0.latest.set_visible(true);
        } else {
            self.0.show(text);
        }
    }

    pub fn latest_is_mapped(&self) -> bool {
        self.0.scroll.is_mapped() && self.0.pending.borrow().is_none()
    }
}

impl ReplyWidgets {
    fn show(&self, text: &str) {
        let focus_latest = self.latest.has_focus();
        while let Some(child) = self.document.first_child() {
            self.document.remove(&child);
        }
        for part in reply_parts(text) {
            let line = label();
            line.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            line.set_selectable(true);
            line.set_focusable(false);
            match part {
                ReplyPart::Text(text) => {
                    line.set_text(text.trim_matches('\n'));
                    self.document.append(&line);
                }
                ReplyPart::Code(code) => {
                    let block = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    let copy = gtk::Button::with_label("Copy code");
                    copy.set_halign(gtk::Align::Start);
                    let source = code.to_owned();
                    copy.connect_clicked(move |button| {
                        button.display().clipboard().set_text(&source)
                    });
                    line.add_css_class("monospace");
                    line.set_text(code);
                    block.append(&line);
                    block.append(&copy);
                    let expander = gtk::Expander::new(Some("Code block"));
                    expander.set_expanded(code.lines().count() <= 8 && code.len() <= 600);
                    expander.set_child(Some(&block));
                    self.document.append(&expander);
                }
            }
        }
        self.scroll.set_visible(!text.is_empty());
        self.scroll.vadjustment().set_value(0.);
        self.latest.set_visible(false);
        if focus_latest {
            self.scroll.grab_focus();
        }
    }
}

pub(super) struct ProactivityControls {
    section: gtk::Box,
    focus: gtk::Button,
    task: gtk::Button,
    status: gtk::Label,
    rendered: RefCell<Option<(bool, Option<ProactivityView>)>>,
}

impl ProactivityControls {
    pub fn attach(parent: &gtk::Box, state: &Rc<RefCell<State>>) -> Self {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 4);
        section.set_visible(false);
        let focus = gtk::Button::with_label("Focus for two hours");
        let task = gtk::Button::with_label("Pause suggestions for this task");
        let status = label();
        for (button, for_task) in [(&focus, false), (&task, true)] {
            let state = Rc::downgrade(state);
            let status = status.clone();
            button.connect_clicked(move |_| {
                let Some(state) = state.upgrade() else { return };
                let mut state = state.borrow_mut();
                let Some(context) = state.current_context.clone() else {
                    return;
                };
                let Some(view) = state.client.proactivity(&context) else {
                    return;
                };
                let action = if for_task {
                    if view.task_remaining_ms.is_some() {
                        ProactivityAction::ResumeTask
                    } else {
                        ProactivityAction::PauseTask
                    }
                } else if view.focus_remaining_ms.is_some() {
                    ProactivityAction::EndFocus
                } else {
                    ProactivityAction::FocusTwoHours
                };
                if let Err(error) = state.client.control_proactivity(&context, action) {
                    status.set_text(error);
                }
            });
        }
        section.append(&focus);
        section.append(&task);
        section.append(&status);
        parent.append(&section);
        Self {
            section,
            focus,
            task,
            status,
            rendered: RefCell::new(None),
        }
    }

    pub fn refresh(&self, state: &State) {
        let supported = state.client.gate.proactivity_supported();
        let view = state
            .current_context
            .as_ref()
            .and_then(|context| state.client.proactivity(context));
        if self
            .rendered
            .borrow()
            .as_ref()
            .is_some_and(|(visible, previous)| *visible == supported && previous.as_ref() == view)
        {
            return;
        }
        self.rendered.replace(Some((supported, view.cloned())));
        self.section.set_visible(supported);
        let focused = view.is_some_and(|view| view.focus_remaining_ms.is_some());
        let task_paused = view.is_some_and(|view| view.task_remaining_ms.is_some());
        let task_available = view.is_some_and(|view| view.task_available);
        self.focus.set_sensitive(
            view.is_some_and(|view| view.status != ProactivityStatus::DesktopUnusable),
        );
        self.focus.set_label(if focused {
            "End two-hour focus"
        } else {
            "Focus for two hours"
        });
        self.task.set_sensitive(task_available);
        self.task.set_label(if task_paused {
            "Resume suggestions for this task"
        } else {
            "Pause suggestions for this task"
        });
        self.status.set_text(match view.map(|view| view.status) {
            Some(ProactivityStatus::Ready) if focused => {
                "Proactive suggestions are paused during focus."
            }
            Some(ProactivityStatus::Ready) if task_paused => {
                "Proactive suggestions for this task are paused."
            }
            Some(ProactivityStatus::TaskUnavailable) => {
                "Select an available task to pause its suggestions."
            }
            Some(ProactivityStatus::LimitReached) => {
                "Too many tasks already have suggestions paused."
            }
            Some(ProactivityStatus::DesktopUnusable) => "Unlock the desktop to change suggestions.",
            Some(ProactivityStatus::StaleContext) => "The task or window context changed.",
            _ => "",
        });
    }
}

pub(super) struct AttentionControls {
    pub section: gtk::Expander,
    rows: gtk::Box,
    rendered: Option<(u64, Option<host::ContextRef>)>,
    items: Option<Vec<eva_task_attention::Item>>,
}

impl AttentionControls {
    pub fn attach(parent: &gtk::Box) -> Self {
        let section = gtk::Expander::new(Some("Needs your attention"));
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 3);
        section.set_child(Some(&rows));
        parent.append(&section);
        Self {
            section,
            rows,
            rendered: None,
            items: None,
        }
    }

    pub fn refresh(
        &mut self,
        state: &State,
        host: &Rc<RefCell<State>>,
        dock: &Rc<WorkDock>,
    ) -> usize {
        let context = state.current_context.as_ref();
        if self.rendered.as_ref().is_some_and(|(revision, rendered)| {
            *revision == state.attention_revision && rendered.as_ref() == context
        }) {
            return self.items.as_ref().map_or(0, Vec::len);
        }
        self.rendered = Some((state.attention_revision, context.cloned()));
        let items = eva_task_attention::ordered(
            state
                .attention_rows
                .iter()
                .filter_map(|(row, project)| {
                    eva_task_attention::for_row(row, context, project.as_deref())
                })
                .collect(),
        );
        let count = items.len();
        if self.items.as_ref().is_some_and(|previous| {
            previous.len() == count
                && previous
                    .iter()
                    .zip(&items)
                    .all(|(a, b)| a.same_destination(b))
        }) {
            return count;
        }
        let heading = if items.is_empty() {
            "Needs your attention".into()
        } else {
            format!("Needs your attention ({})", items.len())
        };
        self.section.set_label(Some(&heading));
        while let Some(child) = self.rows.first_child() {
            self.rows.remove(&child);
        }
        if items.is_empty() {
            let empty = label();
            empty.set_text("No tasks need your attention here.");
            self.rows.append(&empty);
        }
        for item in &items {
            let item = item.clone();
            let button = gtk::Button::new();
            let summary = label();
            summary.set_text(&format!("{}\n{}", item.title, item.reason.label()));
            button.set_child(Some(&summary));
            let dock = Rc::downgrade(dock);
            let host = Rc::downgrade(host);
            button.connect_clicked(move |_| {
                let Some(host) = host.upgrade() else { return };
                let navigation = {
                    let state = host.borrow();
                    if state.attention_current(&item) {
                        state.attention_sink.clone()
                    } else {
                        None
                    }
                };
                if let Some(navigate) = navigation {
                    if let Some(dock) = dock.upgrade() {
                        dock.close();
                    }
                    navigate(item.clone());
                }
            });
            self.rows.append(&button);
        }
        self.items = Some(items);
        count
    }
}

#[derive(Clone)]
pub(super) struct MemorySources {
    task: gtk::CheckButton,
    project: gtk::CheckButton,
    global: gtk::CheckButton,
    apply: gtk::Button,
    pause: gtk::Button,
    expires: Rc<Cell<Option<Instant>>>,
}

impl MemorySources {
    pub fn attach(parent: &gtk::Box, state: &Rc<RefCell<State>>) -> Self {
        let expander = gtk::Expander::new(Some("Memory sources for this conversation"));
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let note = label();
        note.set_text("Allow Eva to use saved memories in this conversation for up to 30 minutes.");
        controls.append(&note);
        let sources = Self {
            task: gtk::CheckButton::with_label("Current task memories"),
            project: gtk::CheckButton::with_label("Current project memories"),
            global: gtk::CheckButton::with_label("Global memories"),
            apply: gtk::Button::with_label("Apply memory sources"),
            pause: gtk::Button::with_label("Pause memory retrieval"),
            expires: Rc::new(Cell::new(None)),
        };
        controls.append(&sources.task);
        controls.append(&sources.project);
        controls.append(&sources.global);
        controls.append(&sources.apply);
        controls.append(&sources.pause);
        for (button, pause) in [(&sources.apply, false), (&sources.pause, true)] {
            let sources = sources.clone();
            let state = Rc::downgrade(state);
            button.connect_clicked(move |_| {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let mut state = state.borrow_mut();
                let Some(context) = state
                    .current_context
                    .clone()
                    .filter(|_| state.client.gate.admits_work_card())
                else {
                    return;
                };
                if pause {
                    sources.reset();
                }
                let mut scopes = Vec::new();
                if sources.task.is_active() {
                    scopes.extend(context.task_id.iter().cloned().map(host::MemoryScope::Task));
                }
                if sources.project.is_active() {
                    scopes.extend(
                        context
                            .project_id
                            .iter()
                            .cloned()
                            .map(host::MemoryScope::Project),
                    );
                }
                if sources.global.is_active() {
                    scopes.push(host::MemoryScope::Global);
                }
                sources.expires.set(
                    (!scopes.is_empty()).then(|| Instant::now() + Duration::from_secs(30 * 60)),
                );
                state
                    .client
                    .send(host::Request::MemoryUse { context, scopes });
            });
        }
        expander.set_child(Some(&controls));
        parent.append(&expander);
        sources
    }

    pub fn reset(&self) {
        self.expires.set(None);
        for choice in [&self.task, &self.project, &self.global] {
            choice.set_active(false);
        }
    }

    pub fn refresh(&self, state: &State, now: Instant) {
        if self.expires.get().is_some_and(|deadline| deadline <= now) {
            self.reset();
        }
        let context = state
            .current_context
            .as_ref()
            .filter(|_| state.client.gate.admits_work_card());
        self.task
            .set_sensitive(context.is_some_and(|context| context.task_id.is_some()));
        self.project
            .set_sensitive(context.is_some_and(|context| context.project_id.is_some()));
        self.global.set_sensitive(context.is_some());
        self.apply.set_sensitive(context.is_some());
        self.pause.set_sensitive(context.is_some());
    }
}

#[derive(Clone)]
pub(super) struct ProviderControls {
    chooser: gtk::Box,
    roles: Rc<RefCell<Vec<ModelView>>>,
    choice: gtk::DropDown,
    settings: gtk::Expander,
    status: gtk::Label,
    check_status: gtk::Label,
    pause: gtk::Button,
    demand: gtk::Button,
    limited: gtk::Button,
    credential: gtk::Button,
    verify: gtk::Button,
    last_revision: Rc<Cell<Option<u64>>>,
}

impl ProviderControls {
    pub fn attach(dialogue: &gtk::Box, management: &gtk::Box, host: &Rc<RefCell<State>>) -> Self {
        let chooser = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let choice = gtk::DropDown::from_strings(&[]);
        choice.set_tooltip_text(Some("Choose a model for this reply"));
        let price = label();
        chooser.append(&choice);
        chooser.append(&price);
        chooser.set_visible(false);
        dialogue.append(&chooser);

        let settings = gtk::Expander::new(Some("Model, fees and connection"));
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let status = label();
        let check_status = label();
        rows.append(&status);
        let pause = gtk::Button::with_label("Pause cloud");
        let demand = gtk::Button::with_label("Use cloud on demand");
        let limited = gtk::Button::with_label("Allow limited suggestions");
        for (button, mode) in [
            (&pause, CloudMode::Local),
            (&demand, CloudMode::OnDemand),
            (&limited, CloudMode::Limited),
        ] {
            let host = Rc::downgrade(host);
            let status = check_status.clone();
            button.connect_clicked(move |_| {
                if let Some(host) = host.upgrade() {
                    if let Err(error) = host.borrow_mut().client.set_cloud_mode(mode) {
                        status.set_text(error);
                    }
                }
            });
            rows.append(button);
        }
        let credential = gtk::Button::with_label("Check credential locally");
        let verify = gtk::Button::with_label("Test connection · up to $0.01");
        let roles = Rc::new(RefCell::new(Vec::<ModelView>::new()));
        for (button, live) in [(&credential, false), (&verify, true)] {
            let host = Rc::downgrade(host);
            let roles = roles.clone();
            let choice = choice.downgrade();
            let status = check_status.clone();
            button.connect_clicked(move |_| {
                if let (Some(host), Some(choice)) = (host.upgrade(), choice.upgrade()) {
                    let role = selected_role(&roles.borrow(), &choice);
                    if let Err(error) = host.borrow_mut().client.check_provider(role, live) {
                        status.set_text(error);
                    }
                }
            });
            rows.append(button);
        }
        rows.append(&check_status);
        settings.set_child(Some(&rows));
        settings.set_visible(false);
        management.append(&settings);
        {
            let host = Rc::downgrade(host);
            settings.connect_expanded_notify(move |settings| {
                if settings.is_expanded() {
                    if let Some(host) = host.upgrade() {
                        host.borrow_mut().client.inspect_provider();
                    }
                }
            });
        }
        {
            let roles = roles.clone();
            choice.connect_selected_notify(move |choice| {
                let caption = roles
                    .borrow()
                    .get(choice.selected() as usize)
                    .map(work_card::model_label);
                price.set_text(caption.as_deref().unwrap_or(""));
            });
        }
        Self {
            chooser,
            roles,
            choice,
            settings,
            status,
            check_status,
            pause,
            demand,
            limited,
            credential,
            verify,
            last_revision: Default::default(),
        }
    }

    pub fn role(&self) -> ModelRole {
        selected_role(&self.roles.borrow(), &self.choice)
    }

    pub fn reset_role(&self) {
        self.select(ModelRole::Work);
    }

    fn select(&self, role: ModelRole) {
        let index = self
            .roles
            .borrow()
            .iter()
            .position(|route| route.role == role);
        if let Some(index) = index {
            self.choice.set_selected(index as u32);
        }
    }

    pub fn refresh(&self, state: &State) {
        let provider = &state.client.provider_card;
        if self.last_revision.get() == Some(provider.revision()) {
            return;
        }
        self.last_revision.set(Some(provider.revision()));
        let view = provider.view();
        self.settings.set_visible(view.is_some());
        self.chooser
            .set_visible(view.is_some_and(|v| v.mode != CloudMode::Local && v.models.len() > 1));
        let Some(view) = view else {
            self.reset_role();
            return;
        };
        if *self.roles.borrow() != view.models {
            let role = self.role();
            self.roles.replace(view.models.clone());
            let labels: Vec<_> = view
                .models
                .iter()
                .map(|route| work_card::role_label(route.role))
                .collect();
            self.choice.set_model(Some(&gtk::StringList::new(&labels)));
            self.reset_role();
            self.select(role);
        }
        if !self.chooser.is_visible() {
            self.reset_role();
        }
        self.status.set_text(&work_card::provider_summary(view));
        let checking = provider
            .test()
            .is_some_and(|test| test.phase == ConnectionPhase::Checking);
        self.check_status.set_text(
            &provider
                .test()
                .map(work_card::connection_summary)
                .unwrap_or_default(),
        );
        self.credential
            .set_sensitive(!checking && view.credential_source.is_some());
        self.verify
            .set_sensitive(!checking && view.mode != CloudMode::Local);
        self.pause.set_visible(view.mode != CloudMode::Local);
        self.demand.set_visible(
            view.maximum_mode >= CloudMode::OnDemand && view.mode != CloudMode::OnDemand,
        );
        self.limited.set_visible(
            view.maximum_mode >= CloudMode::Limited && view.mode != CloudMode::Limited,
        );
    }
}

pub(super) struct TransferControls {
    panel: gtk::Expander,
    project_scope: gtk::Label,
    status: gtk::Label,
    code: gtk::Entry,
    model: Rc<RefCell<work_card::ConversationTransferView>>,
    copy_pending: Rc<Cell<bool>>,
}

impl TransferControls {
    pub fn attach(parent: &gtk::Box, state: &Rc<RefCell<State>>) -> Self {
        let panel = gtk::Expander::new(Some("Continue in another window"));
        panel.set_visible(false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let instructions = label();
        instructions.set_text("Choose the same project ID in both windows, then copy a code here and continue in the other window.");
        content.append(&instructions);
        let project_scope = label();
        content.append(&project_scope);
        let project = gtk::Entry::builder()
            .placeholder_text("Shared project ID")
            .max_length(128)
            .build();
        project.update_property(&[gtk::accessible::Property::Label("Continuation project ID")]);
        let assign = gtk::Button::with_label("Use project scope");
        content.append(&project);
        content.append(&assign);
        let status = label();
        let code = gtk::Entry::builder()
            .placeholder_text("Paste a continuation code")
            .visibility(false)
            .max_length(128)
            .build();
        let copy = gtk::Button::with_label("Copy continuation code");
        let import = gtk::Button::with_label("Continue here");
        let revoke = gtk::Button::with_label("Revoke code");
        import.set_sensitive(false);
        content.append(&copy);
        content.append(&code);
        content.append(&import);
        content.append(&revoke);
        content.append(&status);
        panel.set_child(Some(&content));
        parent.append(&panel);
        {
            let state = Rc::downgrade(state);
            let status = status.clone();
            assign.connect_clicked(move |_| {
                let Some(state) = state.upgrade() else { return };
                let id = project.text().trim().to_owned();
                if !host::valid_scope(&host::MemoryScope::Project(id.clone())) {
                    status.set_text("Enter a valid project ID of up to 128 bytes.");
                    return;
                }
                let mut state = state.borrow_mut();
                let Some(mut context) = state.current_context.clone().filter(|context| {
                    uuid::Uuid::parse_str(&context.pane_id).is_ok()
                        || (context.pane_id == "task-card"
                            && context.task_id.as_ref().is_some_and(|task| uuid::Uuid::parse_str(task).is_ok()))
                }) else {
                    status.set_text("Focus the local terminal pane before choosing its project.");
                    return;
                };
                if context.task_id.is_some()
                    && context.project_id.as_ref().is_some_and(|project| project != &id)
                {
                    status.set_text("This task already belongs to another project. Choose a pane in the intended project.");
                    return;
                }
                state.assign_project(&context, id.clone());
                context.project_id = Some(id);
                state.register_context(context);
                status.set_text("Project assigned. Choose this project in the other window before continuing.");
            });
        }
        let model = Rc::new(RefCell::new(work_card::ConversationTransferView::default()));
        let copy_pending = Rc::new(Cell::new(false));
        for (button, exporting) in [(&copy, true), (&revoke, false)] {
            let state = Rc::downgrade(state);
            let copy_pending = copy_pending.clone();
            button.connect_clicked(move |_| {
                if let Some(state) = state.upgrade() {
                    let mut state = state.borrow_mut();
                    if let Some(context) = state.current_context.clone() {
                        copy_pending.set(exporting);
                        let request = if exporting {
                            host::Request::ConversationTransferExport { context }
                        } else {
                            host::Request::ConversationTransferRevoke { context }
                        };
                        state.client.send(request);
                    }
                }
            });
        }
        {
            let model = model.clone();
            let button = import.clone();
            code.connect_changed(move |entry| {
                let mut model = model.borrow_mut();
                model.set_input(entry.text().as_str());
                button.set_sensitive(model.can_import());
            });
        }
        {
            let state = Rc::downgrade(state);
            let model = model.clone();
            let code = code.downgrade();
            import.connect_clicked(move |_| {
                let (Some(state), Some(code)) = (state.upgrade(), code.upgrade()) else {
                    return;
                };
                let mut state = state.borrow_mut();
                let Some(context) = state.current_context.clone() else {
                    return;
                };
                let request = model.borrow_mut().import(context);
                if let Some(request) = request {
                    code.set_text("");
                    state.dialogue_retry.begin_import();
                    if state.dialogue_retry.draft.take().is_some() {
                        if let Some(input) = state.card_input.upgrade() {
                            input.buffer().set_text("");
                        }
                    }
                    state.client.send(request);
                }
            });
        }
        Self {
            panel,
            project_scope,
            status,
            code,
            model,
            copy_pending,
        }
    }

    pub fn clear(&self) {
        self.model.borrow_mut().clear();
        self.copy_pending.set(false);
        self.code.set_text("");
        self.status.set_text("");
    }

    pub fn refresh(&self, state: &mut State) -> bool {
        self.panel
            .set_visible(state.client.gate.conversation_transfer_supported());
        self.project_scope
            .set_text(&state.current_context.as_ref().map_or_else(
                || "Focus a local terminal pane to choose its project.".to_owned(),
                |context| {
                    context.project_id.as_ref().map_or_else(
                        || "Current pane has no project assigned.".to_owned(),
                        |project| format!("Current project: {project}"),
                    )
                },
            ));
        let Some(reply) = state.client.take_conversation_transfer() else {
            return false;
        };
        if let host::Reply::ConversationTransfer { context, .. } = &reply {
            if state.current_context.as_ref() == Some(context) {
                state.dialogue_retry.end_import();
            }
        }
        let mut model = self.model.borrow_mut();
        let moved = model.observe(reply, state.current_context.as_ref());
        if self.copy_pending.replace(false) {
            if let Some(code) = model.code() {
                self.panel.clipboard().set_text(code);
            }
        }
        self.status.set_text(model.status());
        moved
    }
}
