//! Persistent repair widgets. They stage explicit actions, never Git or RPC.
use crate::agent_task::TaskId;
use crate::agent_task_ui::{RepairConfirmationToken, TaskPanelAction};
use gtk::prelude::*;
use jterm_core::agent_workspace::{
    NativeRepairReceipt, NativeRepairResolutionOutcome, NativeRepairResolutionReview,
    NativeRepairReview,
};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub(crate) struct RepairSync {
    pub can_review: bool,
    pub candidates: Vec<(TaskId, String)>,
    pub review: Option<NativeRepairReview>,
    pub pending_operation: Option<String>,
    pub resolution: Option<NativeRepairResolutionReview>,
    pub receipt: Option<NativeRepairReceipt>,
    pub busy: bool,
    pub error: Option<String>,
}
impl From<jterm_core::agent_task::HostedRepairView> for RepairSync {
    fn from(view: jterm_core::agent_task::HostedRepairView) -> Self {
        Self {
            can_review: view.can_review,
            candidates: view.candidates,
            review: view.review,
            pending_operation: view.pending_operation,
            resolution: view.resolution,
            receipt: view.receipt,
            busy: view.busy,
            error: view.error,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirmation {
    Apply(TaskId, String),
    Resolve(TaskId, String),
}
#[derive(Default)]
struct State {
    target: Option<TaskId>,
    source: Option<TaskId>,
    candidates: Vec<(TaskId, String)>,
    can_review: bool,
    busy: bool,
    pending: bool,
    confirmation: Option<Confirmation>,
    queued: Option<RepairConfirmationToken>,
    text: String,
}
impl State {
    fn retire(&mut self) {
        if let Some(token) = self.queued.take() {
            token.retire();
        }
    }
}
type ActionCallback = Rc<RefCell<Box<dyn Fn(TaskPanelAction)>>>;

#[derive(Clone)]
pub(crate) struct RepairControls {
    pub root: gtk::Expander,
    source: gtk::DropDown,
    source_label: gtk::Label,
    review: gtk::Button,
    inspect_pending: gtk::Button,
    text: gtk::TextView,
    preview: gtk::ScrolledWindow,
    status: gtk::Label,
    consent: gtk::CheckButton,
    apply: gtk::Button,
    resolve: gtk::Button,
    state: Rc<RefCell<State>>,
    synchronizing: Rc<Cell<bool>>,
    callback: ActionCallback,
}
fn task_id(id: &jterm_core::agent_workspace::ConversationId) -> Option<TaskId> {
    let parts: [String; 3] = serde_json::from_str(id.0.strip_prefix("jterm:task:v1:")?).ok()?;
    serde_json::from_value(serde_json::Value::String(parts[2].clone())).ok()
}
impl RepairControls {
    pub fn new() -> Self {
        let root = gtk::Expander::new(Some("Reviewed repair"));
        root.set_visible(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let source = gtk::DropDown::from_strings(&["Choose an accepted repair task"]);
        let source_label = gtk::Label::new(Some("Accepted repair task"));
        source_label.set_xalign(0.0);
        source_label.set_mnemonic_widget(Some(&source));
        source.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
            source_label.upcast_ref()
        ])]);
        body.append(&source_label);
        source.set_hexpand(true);
        source.set_tooltip_text(Some("Choose an accepted repair task"));
        source.update_property(&[gtk::accessible::Property::Label("Accepted repair task")]);
        let review = gtk::Button::with_label("Review selected repair");
        row.append(&source);
        row.append(&review);
        body.append(&row);
        let inspect_pending = gtk::Button::with_label("Review interrupted repair");
        body.append(&inspect_pending);
        let text = gtk::TextView::new();
        text.set_editable(false);
        text.set_cursor_visible(false);
        text.set_monospace(true);
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_height(160)
            .max_content_height(320)
            .propagate_natural_height(true)
            .child(&text)
            .build();
        body.append(&scroll);
        let status = gtk::Label::new(None);
        status.set_wrap(true);
        status.set_xalign(0.0);
        status.set_selectable(true);
        body.append(&status);
        let consent = gtk::CheckButton::with_label("I reviewed the displayed repair evidence");
        body.append(&consent);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let apply = gtk::Button::with_label("Apply reviewed repair");
        let resolve = gtk::Button::with_label("Confirm observed repair outcome");
        actions.append(&apply);
        actions.append(&resolve);
        body.append(&actions);
        root.set_child(Some(&body));
        let controls = Self {
            root,
            source,
            source_label,
            review,
            inspect_pending,
            text,
            preview: scroll,
            status,
            consent,
            apply,
            resolve,
            state: Rc::new(RefCell::new(State::default())),
            synchronizing: Rc::new(Cell::new(false)),
            callback: Rc::new(RefCell::new(Box::new(|_| {}))),
        };
        controls.connect();
        controls
    }
    pub fn connect_action(&self, callback: impl Fn(TaskPanelAction) + 'static) {
        *self.callback.borrow_mut() = Box::new(callback);
    }
    fn connect(&self) {
        let c = self.clone();
        self.source.connect_selected_notify(move |source| {
            if c.synchronizing.get() {
                return;
            }
            let selected = c
                .state
                .borrow()
                .candidates
                .get(source.selected().wrapping_sub(1) as usize)
                .map(|(id, _)| *id);
            {
                let mut state = c.state.borrow_mut();
                state.retire();
                state.source = selected;
                state.confirmation = None;
            }
            c.consent.set_active(false);
            c.apply.set_sensitive(false);
            c.resolve.set_sensitive(false);
            c.text.buffer().set_text("");
            c.preview.set_visible(false);
            c.status
                .set_label("Review the selected repair task before applying it.");
            let state = c.state.borrow();
            c.review.set_sensitive(
                state.can_review && !state.busy && !state.pending && selected.is_some(),
            );
        });
        let c = self.clone();
        self.consent.connect_toggled(move |button| {
            let state = c.state.borrow();
            let allowed = button.is_active() && !state.busy;
            c.apply.set_sensitive(
                allowed && matches!(state.confirmation, Some(Confirmation::Apply(..))),
            );
            c.resolve.set_sensitive(
                allowed && matches!(state.confirmation, Some(Confirmation::Resolve(..))),
            );
        });
        let c = self.clone();
        self.review.connect_clicked(move |button| {
            if !button.is_sensitive() {
                return;
            }
            let action = {
                let mut state = c.state.borrow_mut();
                state.retire();
                state.confirmation = None;
                state
                    .target
                    .zip(state.source)
                    .map(|(target, source)| TaskPanelAction::ReviewRepair(target, source))
            };
            c.consent.set_active(false);
            if let Some(action) = action {
                (c.callback.borrow())(action);
            }
        });
        let c = self.clone();
        self.inspect_pending.connect_clicked(move |button| {
            if !button.is_sensitive() {
                return;
            }
            let target = {
                let mut state = c.state.borrow_mut();
                state.retire();
                state.confirmation = None;
                state.target
            };
            c.consent.set_active(false);
            if let Some(target) = target {
                (c.callback.borrow())(TaskPanelAction::ReviewRepairResolution(target));
            }
        });
        for (button, resolving) in [(&self.apply, false), (&self.resolve, true)] {
            let c = self.clone();
            button.connect_clicked(move |button| {
                if !button.is_sensitive() || !c.consent.is_active() {
                    return;
                }
                let action = {
                    let mut state = c.state.borrow_mut();
                    state.retire();
                    let token = RepairConfirmationToken::new();
                    let action = match state.confirmation.clone() {
                        Some(Confirmation::Apply(target, digest)) if !resolving => {
                            Some(TaskPanelAction::ApplyRepair(target, digest, token.clone()))
                        }
                        Some(Confirmation::Resolve(target, digest)) if resolving => Some(
                            TaskPanelAction::ResolveRepair(target, digest, token.clone()),
                        ),
                        _ => None,
                    };
                    if action.is_some() {
                        state.queued = Some(token);
                    }
                    action
                };
                c.consent.set_active(false);
                if let Some(action) = action {
                    (c.callback.borrow())(action);
                }
            });
        }
    }
    pub fn sync(&self, target: Option<TaskId>, view: Option<&RepairSync>) {
        let visible = view.is_some_and(|v| {
            v.can_review
                || v.busy
                || v.pending_operation.is_some()
                || v.review.is_some()
                || v.resolution.is_some()
                || v.receipt.is_some()
                || v.error.is_some()
        });
        if visible && !self.root.is_visible() {
            self.root.set_expanded(true);
        }
        self.root.set_visible(visible);
        let candidates = view.map(|v| v.candidates.clone()).unwrap_or_default();
        let (changed, source) = {
            let state = self.state.borrow();
            let source = if state.target == target {
                state
                    .source
                    .filter(|id| candidates.iter().any(|(candidate, _)| candidate == id))
            } else {
                None
            };
            (
                state.target != target || state.candidates != candidates,
                source,
            )
        };
        if changed {
            self.synchronizing.set(true);
            let labels: Vec<&str> = std::iter::once("Choose an accepted repair task")
                .chain(candidates.iter().map(|(_, label)| label.as_str()))
                .collect();
            self.source.set_model(Some(&gtk::StringList::new(&labels)));
            let position = source
                .and_then(|id| {
                    candidates
                        .iter()
                        .position(|(candidate, _)| *candidate == id)
                })
                .map(|i| i as u32 + 1)
                .unwrap_or(0);
            self.source.set_selected(position);
            self.synchronizing.set(false);
        }
        let busy = view.is_some_and(|v| v.busy);
        let pending = view.is_some_and(|v| v.pending_operation.is_some());
        let mut text = String::new();
        let mut confirmation = None;
        if let (Some(target), Some(view)) = (target, view) {
            if let Some(operation) = &view.pending_operation {
                text=format!("Interrupted repair {operation}\nReviewing or confirming this outcome never repeats the Git operation.\n");
                if let Some(resolution) = &view.resolution {
                    if resolution.receipt.operation == *operation
                        && task_id(&resolution.receipt.evidence.target) == Some(target)
                    {
                        let outcome = match resolution.outcome {
                            NativeRepairResolutionOutcome::Applied => {
                                "The reviewed repair is present."
                            }
                            NativeRepairResolutionOutcome::NotApplied => {
                                "The original failed worktree is unchanged."
                            }
                        };
                        text.push_str(&format!(
                            "{outcome}\nObserved commit: {}\nFingerprint: {}\nReview digest: {}",
                            resolution.observed_head,
                            resolution.observed_fingerprint,
                            resolution.digest
                        ));
                        let final_receipt = view.receipt.as_ref().is_some_and(|r| {
                            r.operation == *operation && (r.applied || r.resolved_unapplied)
                        });
                        if !final_receipt && view.error.is_none() {
                            confirmation =
                                Some(Confirmation::Resolve(target, resolution.digest.clone()));
                        }
                    }
                }
            } else if let Some(review) = &view.review {
                if source.is_some()
                    && task_id(&review.evidence.target) == Some(target)
                    && task_id(&review.evidence.source) == source
                {
                    text=format!("Target commit: {}\nRepair commit: {}\nTarget fingerprint: {}\nRepair fingerprint: {}\nReview digest: {}\n\n{}",review.evidence.target_head,review.evidence.repair_head,review.evidence.target_fingerprint,review.evidence.source_fingerprint,review.digest,review.diff);
                    let consumed = view
                        .receipt
                        .as_ref()
                        .is_some_and(|r| r.digest == review.digest);
                    if view.can_review && !consumed && view.error.is_none() {
                        confirmation = Some(Confirmation::Apply(target, review.digest.clone()));
                    }
                }
            }
            if let Some(receipt) = &view.receipt {
                let outcome = if receipt.applied {
                    "Repair applied. Run fresh validation before accepting the task."
                } else if receipt.resolved_unapplied {
                    "Confirmed that the repair was not applied. Review the original failed validation."
                } else {
                    "Repair outcome is unconfirmed. Review the interrupted repair before doing more work."
                };
                text.push_str(&format!("\n\n{outcome}\nOperation: {}", receipt.operation));
            }
        }
        let reset = {
            let mut state = self.state.borrow_mut();
            let reset = state.target != target
                || state.source != source
                || state.confirmation != confirmation
                || state.text != text
                || busy
                || view.is_some_and(|v| v.error.is_some());
            if reset {
                state.retire();
            }
            state.target = target;
            state.source = source;
            state.candidates = candidates;
            state.can_review = view.is_some_and(|v| v.can_review);
            state.busy = busy;
            state.pending = pending;
            state.confirmation = confirmation;
            state.text = text.clone();
            reset
        };
        if reset {
            self.consent.set_active(false);
        }
        self.preview.set_visible(!text.is_empty());
        if self
            .text
            .buffer()
            .text(
                &self.text.buffer().start_iter(),
                &self.text.buffer().end_iter(),
                false,
            )
            .as_str()
            != text
        {
            self.text.buffer().set_text(&text);
        }
        self.status
            .set_label(view.and_then(|v| v.error.as_deref()).unwrap_or(if busy {
                "Waiting for the Workspace result. No action will be retried automatically."
            } else {
                ""
            }));
        self.source.set_visible(!pending);
        self.source_label.set_visible(!pending);
        self.review.set_visible(!pending);
        self.source.set_sensitive(!busy);
        self.review.set_sensitive(
            view.is_some_and(|v| v.can_review) && source.is_some() && !busy && !pending,
        );
        self.inspect_pending.set_visible(pending);
        self.inspect_pending.set_sensitive(pending && !busy);
        self.apply.set_visible(!pending);
        self.resolve.set_visible(pending);
        self.consent
            .set_sensitive(!busy && self.state.borrow().confirmation.is_some());
        self.consent.set_label(Some(if pending {
            "I reviewed the displayed interrupted repair outcome"
        } else {
            "I reviewed the displayed source and target commits"
        }));
        let accepted = self.consent.is_active() && !busy;
        self.apply.set_sensitive(
            accepted
                && matches!(
                    self.state.borrow().confirmation,
                    Some(Confirmation::Apply(..))
                ),
        );
        self.resolve.set_sensitive(
            accepted
                && matches!(
                    self.state.borrow().confirmation,
                    Some(Confirmation::Resolve(..))
                ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::agent_workspace::{ConversationId, NativeRepairEvidence};
    fn conversation(id: TaskId) -> ConversationId {
        ConversationId(format!(
            "jterm:task:v1:{}",
            serde_json::json!(["host", "fixture", id.to_string()])
        ))
    }
    fn evidence(target: TaskId, source: TaskId) -> NativeRepairEvidence {
        NativeRepairEvidence {
            target: conversation(target),
            source: conversation(source),
            target_sequence: 1,
            source_sequence: 2,
            target_incarnation: "target".into(),
            source_incarnation: "source".into(),
            target_head: "a".repeat(40),
            repair_head: "b".repeat(40),
            target_fingerprint: format!("sha256:{}", "a".repeat(64)),
            source_fingerprint: format!("sha256:{}", "b".repeat(64)),
            target_validation_run_id: "failed".into(),
            source_validation_run_id: "passed".into(),
            target_validation_attempt: 1,
            source_validation_attempt: 1,
        }
    }
    #[test]
    #[ignore = "requires a native GTK display"]
    fn reviewed_repair_widgets_require_explicit_source_and_retire_queued_consent() {
        gtk::init().expect("GTK display");
        let target = TaskId::new();
        let source = TaskId::new();
        let controls = RepairControls::new();
        let actions = Rc::new(RefCell::new(Vec::new()));
        let sink = actions.clone();
        controls.connect_action(move |action| sink.borrow_mut().push(action));
        let mut view = RepairSync {
            can_review: true,
            candidates: vec![(source, "Accepted repair".into())],
            review: None,
            pending_operation: None,
            resolution: None,
            receipt: None,
            busy: false,
            error: None,
        };
        controls.sync(Some(target), Some(&view));
        assert_eq!(controls.source.selected(), 0);
        let selected = controls
            .source
            .selected_item()
            .unwrap()
            .downcast::<gtk::StringObject>()
            .unwrap();
        assert_eq!(selected.string(), "Choose an accepted repair task");
        assert_eq!(controls.source_label.label(), "Accepted repair task");
        assert!(!controls.review.is_sensitive());
        assert!(actions.borrow().is_empty());
        controls.source.set_selected(1);
        assert!(controls.review.is_sensitive());
        controls.review.emit_clicked();
        assert!(
            matches!(actions.borrow().last(),Some(TaskPanelAction::ReviewRepair(t,s)) if *t==target&&*s==source)
        );
        view.review = Some(NativeRepairReview {
            evidence: evidence(target, source),
            digest: "a".repeat(64),
            diff: "reviewed diff".into(),
        });
        controls.sync(Some(target), Some(&view));
        assert!(!controls.apply.is_sensitive());
        controls.consent.set_active(true);
        assert!(controls.apply.is_sensitive());
        controls.apply.emit_clicked();
        let queued = match actions.borrow().last().unwrap() {
            TaskPanelAction::ApplyRepair(_, _, token) => token.clone(),
            _ => panic!("apply action missing"),
        };
        controls.source.set_selected(0);
        assert!(!queued.claim());
        assert!(!controls.consent.is_active());
        controls.source.set_selected(1);
        controls.sync(Some(target), Some(&view));
        controls.consent.set_active(true);
        view.review.as_mut().unwrap().digest = "b".repeat(64);
        controls.sync(Some(target), Some(&view));
        assert!(!controls.consent.is_active() && !controls.apply.is_sensitive());
        assert_eq!(
            actions.borrow().len(),
            2,
            "selection or refresh sent an automatic action"
        );
        view.can_review = false;
        view.candidates.clear();
        view.review = None;
        view.pending_operation = Some("pending".into());
        controls.sync(Some(target), Some(&view));
        assert!(controls.inspect_pending.is_visible() && controls.inspect_pending.is_sensitive());
        assert!(!controls.source.is_visible());
        controls.inspect_pending.emit_clicked();
        assert!(
            matches!(actions.borrow().last(),Some(TaskPanelAction::ReviewRepairResolution(t)) if *t==target)
        );
        view.resolution = Some(NativeRepairResolutionReview {
            receipt: NativeRepairReceipt {
                operation: "pending".into(),
                evidence: evidence(target, source),
                digest: "original".into(),
                applied: false,
                resolved_unapplied: false,
                resolution_digest: None,
            },
            observed_head: "a".repeat(40),
            observed_fingerprint: "original".into(),
            current_incarnation: "recovered".into(),
            current_sequence: 4,
            outcome: NativeRepairResolutionOutcome::NotApplied,
            digest: "c".repeat(64),
        });
        controls.sync(Some(target), Some(&view));
        assert!(!controls.resolve.is_sensitive());
        controls.consent.set_active(true);
        controls.resolve.emit_clicked();
        let queued = match actions.borrow().last().unwrap() {
            TaskPanelAction::ResolveRepair(_, _, token) => token.clone(),
            _ => panic!("resolve action missing"),
        };
        view.resolution.as_mut().unwrap().digest = "d".repeat(64);
        controls.sync(Some(target), Some(&view));
        assert!(!queued.claim());
        assert!(!controls.consent.is_active());
        controls.sync(None, None);
        assert!(!controls.root.is_visible());
    }
}
